//! 批量添加主播的共享流程 / Shared batch-add-streamers flow
//!
//! Server 路由与 Desktop 命令的统一实现（此前两端各自实现，Desktop 版存在多处
//! 行为缺失：进度事件 payload 缺字段、缺少 CGF 排班拉取、每成功一个就触发一次
//! 全量轮询造成限流风险、用 `get_stream_info` 代替 `verify_user_exists` 导致
//! 验证语义不一致）。提取后两端均为薄壳，行为差异在结构上不可能再产生。
//!
//! 流程（与原 Server 实现一致）：
//! 1. 规范化输入：trim + lowercase + 去重 + 过滤空串，全空报错；
//! 2. 单次构建 API，JoinSet 全量并发 `verify_user_exists` 验证；
//! 3. 每完成一个立即处理：已存在计 skipped、加入成功计 success 并发
//!    `streamer-added`、后台拉取 CGF 排班（失败静默）；随后发送完整 payload 的
//!    `streamer-batch-progress`（done/total/username/ok/skipped/error）；
//! 4. 全部完成后统一触发**一次**全量轮询（而非每个主播一次，避免并发限流）。
//!
//! Unified implementation for the server route and the desktop command (previously
//! implemented separately, with multiple behavioral gaps on the desktop side: the
//! progress-event payload missed fields, the CGF schedule fetch was absent, each
//! success spawned its own full poll — a rate-limit risk — and `get_stream_info`
//! was used instead of `verify_user_exists`, diverging validation semantics).
//! After extraction both ends are thin shells and behavioral divergence is
//! structurally impossible.
//!
//! Flow (identical to the original server implementation):
//! 1. normalize input: trim + lowercase + dedup + drop empties, error when all empty;
//! 2. build the API once, verify with `verify_user_exists` fully concurrently via JoinSet;
//! 3. process each completion immediately: already-tracked counts as skipped;
//!    successful adds count as success, emit `streamer-added` and fetch the CGF
//!    schedule in the background (failures silent); then emit `streamer-batch-progress`
//!    with the full payload (done/total/username/ok/skipped/error);
//! 4. after all verifications, trigger exactly **one** full poll (instead of one per
//!    streamer, avoiding concurrent rate limiting).

use crate::config::app_state::AppState;
use crate::core::emitter::{Emitter, EmitterExt};
use crate::core::error::AppError;
use crate::platform::monitor::StatusMonitor;
use crate::platform::stripchat::StripchatApi;
use std::sync::Arc;

/// 批量添加结果统计 / Batch-add result counts
#[derive(Debug, Clone, Copy, serde::Serialize)]
pub struct AddStreamersOutcome {
	/// 规范化后参与验证的总数 / Total entries verified after normalization
	pub total: usize,
	/// 新增成功数 / Successfully added
	pub success: usize,
	/// 已存在跳过数 / Skipped as already tracked
	pub skipped: usize,
	/// 验证或添加失败数 / Failed verification or addition
	pub failed: usize,
}

/// 批量添加主播（共享流程，细节见模块文档）。
///
/// 进度事件在处理过程中异步发出；全量轮询在返回前已 spawn 但不等待其完成。
///
/// Batch-add streamers (shared flow; see module docs for details).
///
/// Progress events are emitted as processing proceeds; the full poll is spawned
/// before returning but not awaited.
///
/// Params：
/// - `app_state` (`&Arc<AppState>`)：共享应用状态 / Shared application state
/// - `monitor` (`&Arc<StatusMonitor>`)：状态监控器（完成后统一轮询）/ Status monitor (single poll after completion)
/// - `emitter` (`&Arc<dyn Emitter>`)：事件发射器 / Event emitter
/// - `usernames` (`Vec<String>`)：原始用户名列表（未规范化）/ Raw usernames (not yet normalized)
pub async fn add_streamers_flow(
	app_state: &Arc<AppState>,
	monitor: &Arc<StatusMonitor>,
	emitter: &Arc<dyn Emitter>,
	usernames: Vec<String>,
) -> Result<AddStreamersOutcome, AppError> {
	// 去重、清理、过滤空值 / Deduplicate, trim, filter blanks
	let mut seen = std::collections::HashSet::new();
	let usernames: Vec<String> = usernames
		.into_iter()
		.map(|u| u.trim().to_lowercase())
		.filter(|u| !u.is_empty() && seen.insert(u.clone()))
		.collect();

	if usernames.is_empty() {
		return Err(AppError::Other("用户名不能为空".into()));
	}

	let total = usernames.len();
	let settings = app_state.get_settings();
	let api = Arc::new(StripchatApi::new_api_only(
		settings.api_proxy_url.as_deref(),
		settings.cdn_proxy_url.as_deref(),
		settings.sc_mirror_url.as_deref(),
		Some(settings.sc_mirror_scheme.as_str()),
		settings.ech_enabled,
	)?);

	// 全量并发：所有请求同时发出，边完成边处理，最快速度
	// Full concurrency: all requests sent at once, processed as they complete for maximum speed
	let mut tasks = tokio::task::JoinSet::new();
	for username in &usernames {
		let api = Arc::clone(&api);
		let username = username.clone();
		tasks.spawn(async move {
			let result = api.verify_user_exists(&username).await;
			(username, result)
		});
	}

	let mut success = 0usize;
	let mut skipped = 0usize;
	let mut failed = 0usize;
	let mut done = 0usize;

	// 每完成一个验证立即处理并推送进度事件，无需等待其他请求
	// Process and emit progress for each result as soon as it completes
	while let Some(res) = tasks.join_next().await {
		let Ok((username, verify_result)) = res else {
			continue;
		};

		let (ok, skipped_entry, error_msg) = match verify_result {
			Ok(model_id) => match app_state.add_streamer(&username, Some(model_id)) {
				Ok(()) => {
					emitter.emit(
						"streamer-added",
						&serde_json::json!({ "username": username }),
					);
					// 首次添加成功后在后台异步拉取 camgirlfinder schedule，
					// 与后续的状态轮询并行，不阻塞当前响应。
					// 拉取失败（网络/CGF 无此主播）时静默忽略，不影响录制功能。
					//
					// After a successful first-add, fetch the CGF schedule in the
					// background in parallel with the upcoming status poll.
					// Failures (network error or account absent in CGF) are
					// silently ignored — schedule data is best-effort only.
					{
						let app_state = Arc::clone(app_state);
						let uname = username.clone();
						let proxy = app_state.get_settings().cgf_proxy_url;
						tokio::spawn(async move {
							if let Some(sched) =
								super::cgf_fetch_schedule(&uname, proxy.as_deref()).await
							{
								app_state.set_schedule(&uname, sched);
								tracing::info!(
									"{}",
									crate::tl!("scheduler.cgfRefreshUpdated", username = uname)
								);
							} else {
								tracing::warn!(
									"{}",
									crate::tl!("scheduler.cgfRefreshUnavailable", username = uname)
								);
							}
						});
					}
					success += 1;
					(true, false, None)
				}
				Err(e) if e.to_string().contains("已存在") => {
					// 已存在视为跳过，不计入失败 / Already exists: treat as skipped, not failed
					skipped += 1;
					(true, true, None)
				}
				Err(e) => {
					failed += 1;
					(false, false, Some(e.to_string()))
				}
			},
			Err(e) => {
				failed += 1;
				(false, false, Some(e.to_string()))
			}
		};

		done += 1;
		// 推送进度事件 / Emit progress event
		emitter.emit(
			"streamer-batch-progress",
			&serde_json::json!({
				"done": done,
				"total": total,
				"username": username,
				"ok": ok,
				"skipped": skipped_entry,
				"error": error_msg,
			}),
		);
	}

	// 所有验证和添加完成后，统一触发一次全量状态轮询（而非每个主播单独 spawn），
	// 避免与验证请求并发过多导致 API 限流。
	// After all verifications and additions, trigger a single full poll (instead of per-streamer spawns)
	// to avoid concurrent API rate limiting with the verify requests.
	if success > 0 {
		let emitter = Arc::clone(emitter);
		let monitor = Arc::clone(monitor);
		tokio::spawn(async move {
			monitor.poll_all_with_emitter(&emitter).await;
		});
	}

	Ok(AddStreamersOutcome {
		total,
		success,
		skipped,
		failed,
	})
}
