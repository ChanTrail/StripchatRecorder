//! Mouflon Keys 自动同步调度器 / Mouflon Keys Auto-Sync Scheduler
//!
//! 启动时立即同步一次，之后每天本地时间 00:00 同步；配置变更或手动触发时
//! 通过通知通道提前唤醒调度循环。
//!
//! Syncs once at launch and then daily at local 00:00; configuration changes or
//! manual triggers wake the scheduling loop early through a notification channel.

use super::time::secs_until_midnight;
use crate::config::app_state::AppState;
use crate::core::emitter::{Emitter, EmitterExt};
use crate::core::notifications::NotificationLevel;
use std::sync::Arc;

/// 启动 Mouflon Keys 自动同步调度器：启动时立即执行一次，之后每天本地时间 00:00 同步一次。
/// 若 Settings 中未配置 mouflon_sync_url，则静默跳过。
/// 同步失败超出重试上限时写入错误通知。
///
/// Start the Mouflon Keys auto-sync scheduler: run once right at launch, then daily at local 00:00.
/// Silently skips if mouflon_sync_url is not configured in Settings.
/// Pushes an error notification when sync fails after all retries.
///
/// Params：
/// - `state` (`Arc<AppState>`)：共享应用状态（读取设置并执行同步） /
///   Shared application state (reads settings and performs the sync)
/// - `emitter` (`Arc<dyn Emitter>`)：事件发射器 / Event emitter
/// - `notify_rx` (`tokio::sync::mpsc::Receiver<()>`)：立即同步通知接收端 /
///   Immediate-sync notification receiver
async fn schedule_mouflon_sync_inner(
	state: Arc<AppState>,
	emitter: Arc<dyn Emitter>,
	mut notify_rx: tokio::sync::mpsc::Receiver<()>,
) {
	// 失败后的重试间隔（5 分钟），最多重试 3 次
	// Retry interval after failure (5 minutes), up to 3 retries
	const RETRY_INTERVAL: tokio::time::Duration = tokio::time::Duration::from_secs(300);
	const MAX_RETRIES: u32 = 3;

	// 首轮立即执行：`start_all` 被调用时主流程初始化早已完成（run_all 同步
	// 执行完、各组件已构造），无需再延迟等待 web 先起来 /
	// First pass runs immediately: by the time start_all is invoked the main
	// flow is fully initialized (run_all finished synchronously, every
	// component constructed) — no delay needed for the web to come up first
	loop {
		let settings = state.get_settings();
		if let Some(url) = settings
			.mouflon_sync_url
			.as_deref()
			.filter(|u| !u.is_empty())
		{
			let token = settings.mouflon_sync_token.clone();
			let url = url.to_string();
			let mut attempt = 0u32;
			loop {
				match state
					.sync_mouflon_keys_from_worker(&url, token.as_deref())
					.await
				{
					Ok(true) => {
						tracing::info!("{}", crate::tl!("scheduler.mouflonSynced", url = url));
						emitter.emit("mouflon-keys-updated", &state.get_mouflon_keys_store());
						break;
					}
					Ok(false) => {
						tracing::debug!("{}", crate::tl!("scheduler.mouflonUpToDate"));
						break;
					}
					Err(e) => {
						attempt += 1;
						if attempt >= MAX_RETRIES {
							tracing::warn!(
								"{}",
								crate::tl!(
									"scheduler.mouflonSyncFailed",
									retries = attempt,
									error = format!("{:?}", e)
								)
							);
							// 超出重试上限 → 写入错误通知
							// Exceeded retries → push error notification
							{
								use std::collections::HashMap;
								let mut args = HashMap::new();
								args.insert("retries".to_string(), serde_json::json!(MAX_RETRIES));
								args.insert("error".to_string(), serde_json::json!(e.to_string()));
								state.notification_store.emit_i18n(
									&emitter,
									NotificationLevel::Error,
									"mouflon_sync",
									format!(
										"Mouflon key sync failed after {} retries: {}",
										MAX_RETRIES, e
									),
									"notifications.backend.mouflonSyncFailed",
									Some(args),
								);
							}
							break;
						}
						tracing::warn!(
							"{}",
							crate::tl!(
								"scheduler.mouflonSyncRetrying",
								attempt = attempt,
								max = MAX_RETRIES,
								error = format!("{:?}", e),
								secs = RETRY_INTERVAL.as_secs()
							)
						);
						tokio::time::sleep(RETRY_INTERVAL).await;
					}
				}
			}
		}
		// 等待到次日本地时间 0 点，或收到立即同步通知
		// Wait until the next local midnight, or until an immediate sync notification arrives
		tokio::select! {
			_ = tokio::time::sleep(secs_until_midnight()) => {}
			v = notify_rx.recv() => {
				if v.is_none() {
					// 发送端已关闭，退出调度器 / Sender dropped, exit scheduler
					break;
				}
				tracing::info!("{}", crate::tl!("scheduler.mouflonSettingsChanged"));
			}
		}
	}
}

/// 启动 Mouflon 密钥自动同步调度器（启动即执行一次，之后每天本地时间 0 点执行）。
///
/// 将通知发送端注入 `AppState`，使手动触发同步（`/api/mouflon-keys/sync`）
/// 同样能够重置调度器计时器。
///
/// Start the Mouflon key auto-sync scheduler (runs once right at launch, then daily at local midnight).
///
/// The notifier sender is injected into `AppState` so that a manual sync trigger
/// (`/api/mouflon-keys/sync`) can also reset the scheduler timer.
///
/// Params：
/// - `app_state` (`Arc<AppState>`)：共享应用状态（注入立即同步通知发送端） /
///   Shared application state (receives the immediate-sync notifier)
/// - `emitter` (`Arc<dyn Emitter>`)：事件发射器 / Event emitter
pub fn start_mouflon_sync(app_state: Arc<AppState>, emitter: Arc<dyn Emitter>) {
	let (notify_tx, notify_rx) = tokio::sync::mpsc::channel::<()>(1);
	*app_state.mouflon_sync_notify_tx.write() = Some(notify_tx);

	tokio::spawn(async move {
		schedule_mouflon_sync_inner(app_state, emitter, notify_rx).await;
	});
}
