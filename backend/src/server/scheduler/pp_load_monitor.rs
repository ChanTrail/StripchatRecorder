//! 后处理并发度负载自适应调节器 / Post-Processing Load-Adaptive Regulator
//!
//! 在专用阻塞线程中采样系统负载，并在 async 侧按快照动态调整后处理并发许可。
//!
//! Samples system load on a dedicated blocking thread and dynamically adjusts
//! post-processing concurrency permits on the async side from the snapshots.

use crate::config::app_state::AppState;
use std::sync::Arc;

/// 启动后处理并发度负载自适应调节器。
///
/// 每 5 秒采样一次 CPU 和内存使用率，调用 `PpQueue::adjust_for_load` 在
/// 用户配置的理论上限内动态收缩/扩展并发许可数。
///
/// 采样逻辑（`LoadSampler`）包含 sysinfo 状态，不跨线程共享，因此使用一个
/// 专用的阻塞线程（`std::thread::spawn`）持续运行，通过 channel 把
/// `LoadSnapshot` 发回 async 侧处理。
///
/// Start the post-processing concurrency load-adaptive regulator.
///
/// Samples CPU and memory usage every 5 seconds and calls
/// `PpQueue::adjust_for_load` to dynamically shrink/expand the concurrency
/// permit count within the user-configured theoretical upper bound.
///
/// Sampling logic (`LoadSampler`) holds sysinfo state that is not `Sync`,
/// so it runs on a dedicated blocking thread (`std::thread::spawn`) and sends
/// `LoadSnapshot` values back to the async side via a channel.
///
/// Params：
/// - `app_state` (`Arc<AppState>`)：共享应用状态（访问后处理队列） /
///   Shared application state (accesses the post-processing queue)
pub fn start_pp_load_monitor(app_state: Arc<AppState>) {
	// 采样间隔：5 秒 / Sampling interval: 5 seconds
	const INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);

	let (tx, mut rx) = tokio::sync::mpsc::channel::<crate::system::load_monitor::LoadSnapshot>(4);

	// 阻塞线程：持续采样并将快照发送到 channel
	// Blocking thread: continuously sample and send snapshots to the channel
	std::thread::spawn(move || {
		let mut sampler = crate::system::load_monitor::LoadSampler::new();
		// 首次采样后稍等，让 sysinfo 建立 CPU 基准（至少 200ms）
		// After first sample, wait briefly so sysinfo can establish a CPU baseline (≥ 200ms)
		std::thread::sleep(std::time::Duration::from_millis(500));
		loop {
			let snapshot = sampler.sample();
			if tx.blocking_send(snapshot).is_err() {
				// 接收端已关闭（程序退出），退出采样线程
				// Receiver dropped (program exiting), exit sampling thread
				break;
			}
			std::thread::sleep(INTERVAL);
		}
	});

	// async 侧：接收快照并调整信号量
	// Async side: receive snapshots and adjust semaphore
	tokio::spawn(async move {
		while let Some(snapshot) = rx.recv().await {
			// 调整后处理并发度（AIMD）。录制不设限：实测非密集（占空比 ~2% 的
			// `-c copy` 突发），系统压力统一由 pp 侧先让路吸收。
			// Adjust post-processing concurrency (AIMD). Recordings are uncapped
			// — measured non-intensive (~2% duty-cycle `-c copy` bursts); system
			// pressure is absorbed by pp yielding first.
			app_state.pp_queue.adjust_for_load(&snapshot);
		}
	});
}
