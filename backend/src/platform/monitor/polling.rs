//! 轮询循环与单主播轮询子模块：监控主循环、并发轮询与自动录制触发。
//! Polling submodule: monitor loop, concurrent per-streamer polling and
//! auto-recording triggers.
//!
//! 子模块划分 / Submodule layout:
//! - `polling::round`：一轮并发轮询的编排与失效主播合并通知 / per-round concurrent
//!   polling orchestration and the merged dead-streamer notification
//! - `polling::streamer`：单主播轮询（含网络重试）与自动录制触发 / per-streamer
//!   polling (with network retries) and auto-recording triggers

mod round;
mod streamer;

use super::StatusMonitor;
use crate::core::emitter::Emitter;
use std::sync::Arc;
use tokio::sync::mpsc;

impl StatusMonitor {
	/// 监控主循环：延迟 10 秒后轮询一次，然后按配置的间隔周期性轮询。
	/// Monitor main loop: wait 10 s then poll once, then poll periodically at the configured interval.
	pub(super) async fn monitor_loop(
		self: Arc<Self>,
		emitter: Arc<dyn Emitter>,
		mut restart_rx: mpsc::Receiver<()>,
	) {
		// 延迟 10 秒等网络稳定后再发起首次轮询，避免启动瞬间网络不稳导致报错
		// Wait 10 s for network to stabilize before the first poll, avoiding errors on startup
		tokio::time::sleep(tokio::time::Duration::from_secs(10)).await;
		self.poll_all_with_emitter(&emitter).await;

		loop {
			let poll_interval =
				tokio::time::Duration::from_secs(self.state.get_settings().poll_interval_secs);

			tokio::select! {
				_ = restart_rx.recv() => {
					// poll_interval_secs 已变更，立即以新间隔重新开始计时（不立即轮询）
					// poll_interval_secs changed; restart timer with new interval (no immediate poll)
					tracing::info!("{}", crate::tl!("monitor.pollIntervalRestarted"));
					continue;
				}
				_ = tokio::time::sleep(poll_interval) => {
					self.poll_all_with_emitter(&emitter).await;
				}
			}
		}
	}
}
