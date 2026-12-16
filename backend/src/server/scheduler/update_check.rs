//! 版本更新检查调度器 / Version Update Check Scheduler
//!
//! 启动后立即检查一次，之后每 24 小时检查一次；发现新版本时按进程生命周期去重并
//! 推送带跳转动作的通知。
//!
//! Checks once immediately after launch and then every 24 hours; newly discovered
//! versions are deduplicated per process lifetime and pushed as notifications with
//! a navigation action.

use crate::config::app_state::AppState;
use crate::core::emitter::Emitter;
use crate::core::notifications::NotificationLevel;
use std::sync::Arc;

/// 启动版本更新检查调度器（启动即执行第一次，之后每 24 小时检查一次），Server 与 Desktop 共用。
///
/// 发现新版本时推送 Info 通知，携带 `view_update` action 供前端跳转关于页。
/// 防重复逻辑：记录上次已通知的版本号，同一版本在进程生命周期内只通知一次。
/// Docker 环境下仍然通知（提示用户更新镜像），非 Docker 环境同样通知（提示下载）。
/// 检查失败时静默处理，不写入错误通知，等待下次周期自动重试。
///
/// Start the version update check scheduler (runs right at launch, then every 24 h), shared by
/// Server and Desktop.
///
/// Pushes an Info notification with a `view_update` action for the frontend to navigate
/// to the About page when a new version is found.
/// Dedup: only notifies once per version per process lifetime.
/// Silently ignores check failures and retries on the next cycle.
///
/// Params：
/// - `app_state` (`Arc<AppState>`)：共享应用状态（读取代理与预发布设置、写入通知） /
///   Shared application state (reads proxy/prerelease settings and writes notifications)
/// - `emitter` (`Arc<dyn Emitter>`)：事件发射器 / Event emitter
pub fn start_update_check(app_state: Arc<AppState>, emitter: Arc<dyn Emitter>) {
	tokio::spawn(async move {
		// 首轮立即执行：主流程初始化在 start_all 调用点前已完成 /
		// First pass runs immediately: main-flow init is complete before
		// start_all is invoked

		// 记录本次进程已通知过的版本，避免每 24 小时重复弹同一版本的通知
		// Track the last notified version to avoid repeated notifications for the same version
		let mut last_notified_version: Option<String> = None;

		loop {
			let settings = app_state.get_settings();
			let proxy_url =
				crate::update::resolve_github_proxy(settings.community_proxy_url.as_deref());
			let check_prerelease = crate::update::is_beta_version() || settings.check_prerelease;

			// asset_kind 在此仅决定 download_url 匹配规则，本任务只比较版本号，
			// 不使用下载链接，传 Server 即可
			// asset_kind only controls download_url matching; this task compares
			// versions only and never uses the download link, so Server is fine
			match crate::update::fetch_latest_release(
				proxy_url.as_deref(),
				check_prerelease,
				crate::update::AssetKind::Server,
				settings.community_mirror_url.as_deref(),
			)
			.await
			{
				Ok(release) => {
					let current = crate::update::APP_VERSION;
					let latest = &release.latest_version;

					// 语义化版本比较：latest > current 才推通知
					// Semantic version comparison: only notify when latest > current
					if crate::update::semver_gt(latest, current)
						&& last_notified_version.as_deref() != Some(latest.as_str())
					{
						tracing::info!(
							"{}",
							crate::tl!(
								"scheduler.updateAvailable",
								latest = latest,
								current = current
							)
						);

						let is_docker = crate::update::is_docker();
						let (message, key) = if is_docker {
							(
								format!(
									"New version v{} available — update the Docker image to upgrade.",
									latest
								),
								"notifications.backend.updateAvailableDocker",
							)
						} else {
							(
								format!(
									"New version v{} available — go to the About page to download.",
									latest
								),
								"notifications.backend.updateAvailable",
							)
						};
						let mut args = std::collections::HashMap::new();
						args.insert("version".to_string(), serde_json::json!(latest));

						app_state.notification_store.emit_i18n_with_action(
							&emitter,
							NotificationLevel::Info,
							"update_check",
							message,
							key,
							Some(args),
							Some(crate::core::notifications::NotificationAction {
								action_type: "view_update".to_string(),
								targets: vec![latest.clone()],
							}),
						);

						last_notified_version = Some(latest.clone());
					} else {
						tracing::debug!(
							"{}",
							crate::tl!("scheduler.updateUpToDate", current = current)
						);
					}
				}
				Err(e) => {
					// 静默处理，等下次周期重试
					// Silently ignore; retry next cycle
					tracing::debug!(
						"{}",
						crate::tl!("scheduler.updateCheckFailed", error = format!("{:?}", e))
					);
				}
			}

			// 每 24 小时检查一次 / Check every 24 hours
			tokio::time::sleep(tokio::time::Duration::from_secs(24 * 3600)).await;
		}
	});
}
