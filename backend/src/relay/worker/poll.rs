//! 清单轮询与分片喂入 / Playlist polling and segment feeding
//!
//! 单轮 HLS 清单拉取、按序号升序下载 fMP4 分片并（前置 init 段）送入 converter
//! stdin 通道；外加喂流卡死后的 playlist URL 重建。失败以 [`PollError`] 区分
//! Transient/Fatal，供在线阶段决定重试刷新还是直接退出。
//!
//! One-round HLS playlist fetching, in-order fMP4 segment downloading and
//! feeding (with the init segment prepended) into the converter stdin channel;
//! plus the playlist URL rebuild after a feed stall. Failures are classified
//! as [`PollError`] Transient/Fatal so the live phase can choose between
//! retry-with-refresh and outright exit.

use crate::config::app_state::AppState;
use crate::core::error::AppError;
use crate::platform::stripchat::StripchatApi;
use crate::recording::hls::parse_playlist;
use std::collections::HashSet;
use std::time::Duration;
use tokio::sync::mpsc;

/// 拉清单/下载分片等网络失败的错误类型。
/// `Transient` 计入连续失败并按既有逻辑刷新 URL；`Fatal` 直接终止 feed_live
/// （转换器死锁等无法靠刷新上游恢复的情形，退出后客户端重连即新会话）。
///
/// Error kinds for playlist/segment fetch failures: `Transient` feeds the
/// consecutive-failure counter and the existing URL-refresh logic; `Fatal` ends
/// feed_live outright (e.g. a wedged converter that no upstream refresh can fix —
/// after exit, a client reconnect spawns a fresh session).
pub(super) enum PollError {
	/// 瞬时失败：计入连续失败计数，走既有 URL 刷新逻辑 /
	/// Transient failure: feeds the consecutive-failure counter and the URL-refresh logic
	Transient(String),
	/// 致命失败：直接终止在线阶段（刷新上游无法恢复的情形）/
	/// Fatal failure: ends the live phase outright (no upstream refresh can recover)
	Fatal(String),
}

impl std::fmt::Display for PollError {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		match self {
			Self::Transient(m) | Self::Fatal(m) => f.write_str(m),
		}
	}
}

/// 单轮清单拉取与分片喂入：拉取并解析 HLS 清单，按序号升序把新分片
/// （前置缓存的 init 段）送入 converter stdin 通道；尾部未发布完的分片留待
/// 下一轮，其余失败分片标记跳过（留缺口），保证 fMP4 tfdt 不倒退。
/// 返回本轮是否有新分片送入。
///
/// One playlist poll round: fetches and parses the HLS playlist, feeds new
/// segments (cached init segment prepended) into the converter stdin channel
/// in ascending sequence order; an unpublished tail segment is left for the
/// next round while other failed segments are marked skipped (leaving a gap),
/// so the fMP4 tfdt never goes backwards.
/// Returns whether any new segment was fed this round.
///
/// Params：
/// - `api` (`&StripchatApi`)：上游 API 客户端 / Upstream API client
/// - `username` (`&str`)：主播用户名（日志用）/ Streamer username (for logging)
/// - `playlist_url` (`&str`)：当前清单 URL / Current playlist URL
/// - `url_prefix` (`&str`)：解析清单相对路径的 URL 前缀 / URL prefix for resolving relative playlist paths
/// - `app_state` (`&AppState`)：应用状态（持久化在线恢复的 keystream） /
///   Application state (persists online-recovered keystreams)
/// - `fmp4_tx` (`&mpsc::Sender<Vec<u8>>`)：converter stdin 喂入通道 / Feeding channel towards converter stdin
/// - `downloaded` (`&mut HashSet<u32>`)：已处理分片序号集合（含跳过标记）/
///   Set of handled segment sequences (including skip marks)
/// - `init_data` (`&mut Option<Vec<u8>>`)：缓存的 init 段字节 / Cached init segment bytes
/// - `cached_init_url` (`&mut Option<String>`)：init 段来源 URL（变更时重新下载）/
///   Source URL of the init segment (re-downloaded on change)
#[allow(clippy::too_many_arguments)]
pub(super) async fn poll_and_feed(
	api: &StripchatApi,
	username: &str,
	playlist_url: &str,
	url_prefix: &str,
	app_state: &AppState,
	fmp4_tx: &mpsc::Sender<Vec<u8>>,
	downloaded: &mut HashSet<u32>,
	init_data: &mut Option<Vec<u8>>,
	cached_init_url: &mut Option<String>,
) -> Result<bool, PollError> {
	let mouflon_keys = api.mouflon_keys();

	let playlist_text = api
		.fetch_playlist(playlist_url)
		.await
		.map_err(|e| PollError::Transient(e.to_string()))?;

	// 未知 pkey 在线恢复：覆盖 `_auto.m3u8` 最近声明但本地缺少可用密钥的
	// pkey；恢复结果立即参与本次解析并持久化，失败不改变原有喂流流程（仍按
	// 既有失败/跳过分片语义处理）。
	// Online recovery of unknown pkeys covers entries recently advertised by
	// `_auto.m3u8` for which local usable key material is missing; recovered
	// results participate in this parse immediately and are persisted. Failure does
	// not alter the existing feed flow (segments still follow the existing
	// failure/skip semantics).
	let mut effective_mouflon_keys = mouflon_keys.clone();
	for recovered in api
		.recover_master_missing_mouflon_keystreams(playlist_url, &playlist_text)
		.await
	{
		match app_state.store_recovered_mouflon_keystream(&recovered.pkey, &recovered.keystream) {
			Ok(true) => {
				effective_mouflon_keys
					.keystreams
					.insert(recovered.pkey.clone(), recovered.keystream.clone());
			}
			Ok(false) => {
				// 持久化判定已有值更合适（例如并发会话先写入了更长 keystream）时，
				// 以最新持久化值为准，避免本轮继续使用冲突结果。
				// When persistence decides an existing value is preferable (for
				// example, another session already wrote a longer keystream), use
				// the latest persisted value instead of the conflicting result.
				let authoritative = app_state
					.get_mouflon_keys()
					.key_stream(&recovered.pkey)
					.unwrap_or_else(|| recovered.keystream.clone());
				effective_mouflon_keys
					.keystreams
					.insert(recovered.pkey.clone(), authoritative);
			}
			Err(error) => {
				// 写盘失败不浪费已经验证过的恢复结果，本轮仍可用它解密；冷却会
				// 防止下一轮立刻重复拉取参照清单。
				// Do not waste an already verified recovery on a save failure; it can
				// still decrypt this round, while the cooldown prevents another
				// immediate reference fetch on the next poll.
				effective_mouflon_keys
					.keystreams
					.insert(recovered.pkey.clone(), recovered.keystream.clone());
				tracing::warn!(
					"{}",
					crate::tl!(
						"stripchat.mouflonKpaPersistFailed",
						pkey = recovered.pkey,
						error = error.to_string()
					)
				);
				continue;
			}
		}
		tracing::info!(
			"{}",
			crate::tl!(
				"stripchat.mouflonKpaRecovered",
				pkey = recovered.pkey,
				referencePkey = recovered.reference_pkey,
				sequence = recovered.sequence,
				bytes = recovered.keystream.len()
			)
		);
	}

	let segments = parse_playlist(&playlist_text, url_prefix, &effective_mouflon_keys)
		.map_err(|e| PollError::Transient(e.to_string()))?;

	let new_init_url: Option<String> = segments.iter().find_map(|s| s.init_url.clone());

	let init_url_path = |u: &str| u.split('?').next().unwrap_or(u).to_string();
	let new_init_path = new_init_url.as_deref().map(init_url_path);
	let cached_path = cached_init_url.as_deref().map(init_url_path);

	if new_init_path.is_some()
		&& new_init_path != cached_path
		&& let Some(ref url) = new_init_url
	{
		match api.download_segment(url).await {
			Ok(data) => {
				*init_data = Some(data);
				*cached_init_url = Some(url.to_string());
			}
			Err(e) => {
				return Err(PollError::Transient(format!(
					"Failed to download init segment: {}",
					e
				)));
			}
		}
	}

	// 清单里最后一条分片的下标：它常常还没发布完（所有 CDN 节点回 404，或只拿到很小的一截）
	// Index of the last segment in the playlist: it is often not fully published yet (every CDN
	// node answers 404, or only a tiny part is available)
	let last_idx = segments.len().saturating_sub(1);

	let mut had_new = false;
	for (idx, seg) in segments.into_iter().enumerate() {
		if downloaded.contains(&seg.sequence) {
			continue;
		}
		let is_tail = idx == last_idx;

		// 分片必须按序号升序送入转换器：序号靠后的先送入、靠前的之后再补，fMP4 的 tfdt 就会
		// 倒退，播放器会倒放或跳回。因此：
		// - 最后一条没发布完：结束本轮，不做标记，下一轮重新拉清单后再按序下载它；
		// - 其余分片失败：标记为已处理，永久跳过（留一个缺口），不再在之后补送。
		//
		// Segments must be fed to the converter in ascending sequence order: feeding a later
		// segment first and an earlier one afterwards makes the fMP4 tfdt go backwards, so players
		// rewind or jump back. Therefore:
		// - the last entry not fully published: end this round without marking it, so it is
		//   downloaded in order after the next playlist fetch;
		// - any other segment that fails: mark it handled and skip it for good (leaving a gap)
		//   rather than feeding it later.
		let seg_bytes = match api.download_segment(&seg.url).await {
			Ok(d) if d.len() > 1000 => d,
			Err(AppError::HttpNotFound(_)) if is_tail => {
				tracing::debug!(
					"{}",
					crate::tl!(
						"relay.liveTailNotPublished",
						seq = seg.sequence,
						username = username
					)
				);
				break;
			}
			Err(e) if is_tail => {
				tracing::warn!(
					"{}",
					crate::tl!(
						"relay.liveSegmentFailed",
						seq = seg.sequence,
						username = username,
						error = e
					)
				);
				break;
			}
			Ok(_) if is_tail => break,
			Ok(_) => {
				tracing::warn!(
					"{}",
					crate::tl!(
						"relay.liveSegmentFailed",
						seq = seg.sequence,
						username = username,
						error = "segment body too small"
					)
				);
				downloaded.insert(seg.sequence);
				continue;
			}
			Err(e) => {
				tracing::warn!(
					"{}",
					crate::tl!(
						"relay.liveSegmentFailed",
						seq = seg.sequence,
						username = username,
						error = e
					)
				);
				downloaded.insert(seg.sequence);
				continue;
			}
		};

		let fmp4 = match init_data.as_deref() {
			Some(init) => {
				let mut v = Vec::with_capacity(init.len() + seg_bytes.len());
				v.extend_from_slice(init);
				v.extend_from_slice(&seg_bytes);
				v
			}
			None => seg_bytes,
		};

		// 转换器停止消费 stdin（ffmpeg 卡死不再读取）时 send 会永久阻塞——
		// 加超时兜底：超时即 Fatal，直接结束 feed_live 让客户端重连进新会话。
		// If the converter stops draining stdin (wedged ffmpeg no longer reading),
		// this send would block forever — bound it; on timeout report Fatal so
		// feed_live ends and the client reconnects into a fresh session.
		match tokio::time::timeout(Duration::from_secs(30), fmp4_tx.send(fmp4)).await {
			Ok(Ok(())) => {}
			Ok(Err(_)) => {
				return Err(PollError::Fatal("converter stdin channel closed".into()));
			}
			Err(_) => {
				return Err(PollError::Fatal("converter stdin send stalled".into()));
			}
		}

		downloaded.insert(seg.sequence);
		had_new = true;
	}

	Ok(had_new)
}

/// 喂流卡死时重建 playlist URL：优先用 model_id 直连 CDN 竞速，
/// 失败则回退完整 API 查询（顺带回填 model_id）。成功返回新 URL，失败返回 None。
///
/// Rebuild the playlist URL after a feed stall: prefer the direct CDN race via
/// model_id, falling back to the full API query (which also backfills model_id).
/// Returns the new URL on success, None otherwise.
///
/// Params：
/// - `api` (`&StripchatApi`)：上游 API 客户端 / Upstream API client
/// - `username` (`&str`)：主播用户名 / Streamer username
/// - `model_id` (`i64`)：主播内部 ID，`0` 表示未知（跳过 CDN 直连，直接走完整 API 查询）/
///   Internal streamer ID; `0` means unknown (skips the direct CDN race for the full API query)
/// - `app_state` (`&AppState`)：共享应用状态（回填 model_id 用）/
///   Shared application state (for model_id backfill)
pub(super) async fn refresh_playlist_url(
	api: &StripchatApi,
	username: &str,
	model_id: i64,
	app_state: &AppState,
) -> Option<String> {
	if model_id != 0
		&& let Ok(url) = api.get_playlist_url(username, model_id).await
	{
		return Some(url);
	}
	let known_mid = if model_id != 0 { Some(model_id) } else { None };
	match api.get_stream_info(username, true, known_mid, false).await {
		Ok(info) => {
			if let Some(mid) = info.model_id {
				app_state.backfill_model_id(username, mid);
			}
			info.playlist_url
		}
		Err(_) => None,
	}
}
