//! 主播状态监控轮询调度器 / Streamer Status Monitoring Scheduler
//!
//! 负责创建轮询重启通道、注入通知发送端，并启动常驻的主播状态监控循环。
//!
//! Responsible for creating the polling restart channel, injecting notifier senders,
//! and starting the always-on streamer status monitoring loop.

use crate::config::app_state::AppState;
use crate::core::emitter::Emitter;
use crate::platform::monitor::StatusMonitor;
use std::sync::Arc;

/// 启动主播状态监控轮询循环。
///
/// 提前创建 restart channel 并将发送端注入 `AppState` 和 `StatusMonitor`，
/// 保证 `poll_interval_secs` 变更时能够立即通知监控循环重置计时器。
///
/// Start the streamer status monitoring poll loop.
///
/// A restart channel is created upfront and its sender is injected into both
/// `AppState` and `StatusMonitor`, so that changes to `poll_interval_secs`
/// can immediately notify the loop to reset its timer.
///
/// Params：
/// - `app_state` (`Arc<AppState>`)：共享应用状态（注入轮询间隔变更通知发送端） /
///   Shared application state (receives the poll-interval change notifier)
/// - `monitor` (`Arc<StatusMonitor>`)：主播状态监控器 / Streamer status monitor
/// - `emitter` (`Arc<dyn Emitter>`)：事件发射器 / Event emitter
pub fn start_monitor(
	app_state: Arc<AppState>,
	monitor: Arc<StatusMonitor>,
	emitter: Arc<dyn Emitter>,
) {
	let (restart_tx, restart_rx) = tokio::sync::mpsc::channel::<()>(1);
	*app_state.poll_interval_notify_tx.write() = Some(restart_tx.clone());
	*monitor.restart_tx.write() = Some(restart_tx);

	tokio::spawn(async move {
		monitor.start_with_emitter_inner(emitter, restart_rx).await;
	});
}
