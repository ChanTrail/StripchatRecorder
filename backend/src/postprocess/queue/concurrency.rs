//! 并发控制子模块：并发许可上限的设置、负载自适应调整、许可获取与计数查询。
//! Concurrency-control submodule: permit-ceiling configuration, load-adaptive
//! adjustment, permit acquisition and count queries.

use super::{PpQueue, SyncPermit, resolve_concurrency};
use std::sync::atomic::{AtomicBool, Ordering};

impl PpQueue {
	/// 动态更新并发度（来自用户配置变更）。
	///
	/// 同时更新理论上限（`max_permits`），后续的 `adjust_for_load` 调用不会超过此值。
	/// 调用后正在等待的任务会立即以新的许可数重新竞争。
	/// 已持有许可正在运行的任务不受影响，继续运行直至完成。
	///
	/// `n = 0` 表示自动（由 `resolve_concurrency` 映射为 CPU 逻辑核心数，
	/// 与手动上限一致）。
	///
	/// Dynamically update concurrency (from user config change).
	///
	/// Also updates the theoretical upper bound (`max_permits`); subsequent
	/// `adjust_for_load` calls will never exceed this value.
	///
	/// `n = 0` means auto (= logical CPU count × 4, same as the manual cap)
	/// via `resolve_concurrency`.
	///
	/// Params：
	/// - `n` (`usize`)：用户配置的并发数（0 = 自动）/ Configured concurrency (0 = auto)
	pub fn set_concurrency(&self, n: usize) {
		let permits = resolve_concurrency(n);
		self.max_permits.store(permits, Ordering::Relaxed);
		self.adjusted_permits.store(permits, Ordering::Relaxed);
		self.semaphore.set_permits(permits);
		tracing::debug!("{}", crate::tl!("postprocess.concurrencySet", n = permits));
	}

	/// 根据实时系统负载动态调整当前信号量许可数（闭环 AIMD）。
	///
	/// 以 [`adjusted_permits`] 为 AIMD 状态：`assess` 判定压力等级后由
	/// `next_pp_permits` 给出下一步值——危急直接降为 1、高压乘性退避、
	/// 宽裕且槽位占满时加性恢复（步长随逻辑核数缩放）、迟滞带内保持。结果始终落在
	/// `[1, max_permits]` 内，再更新信号量。
	/// 此方法由后台负载监控定时器调用，不影响 `max_permits`（理论上限）。
	///
	/// Dynamically adjust the current semaphore permit count from real-time
	/// system load (closed-loop AIMD).
	///
	/// Uses [`adjusted_permits`] as the AIMD state: `assess` classifies the
	/// pressure level and `next_pp_permits` computes the next value — 1 when
	/// critical, multiplicative backoff when high, additive reclaim (step scales
	/// with logical cores) when comfortable and slots are saturated, hold inside
	/// the hysteresis band.
	/// The result stays within `[1, max_permits]` before updating the
	/// semaphore. Called by the background load monitor timer; does not modify
	/// `max_permits` (the theoretical ceiling).
	///
	/// Params：
	/// - `snapshot` (`&crate::system::load_monitor::LoadSnapshot`)：当前系统负载快照 /
	///   Current system load snapshot
	pub fn adjust_for_load(&self, snapshot: &crate::system::load_monitor::LoadSnapshot) {
		use crate::system::load_monitor::{assess_pp, next_pp_permits};
		let max = self.max_permits.load(Ordering::Relaxed);
		let running = self.running_count.load(Ordering::Relaxed);
		let current = self.adjusted_permits.load(Ordering::Relaxed);
		// pp 以收紧阈值判定：先让路、晚恢复，为不设限的录制与其他程序留余量 /
		// pp uses deliberately tight thresholds: yields first, recovers last —
		// keeping headroom for uncapped recordings and other programs
		let level = assess_pp(snapshot);
		let new_permits = next_pp_permits(level, current, running, max);
		self.adjusted_permits.store(new_permits, Ordering::Relaxed);
		self.semaphore.set_permits(new_permits);
		tracing::debug!(
			"{}",
			crate::tl!(
				"postprocess.ppQueueAdjusted",
				permits = new_permits,
				max = max,
				running = running,
				level = format!("{:?}", level),
				cpu = format!("{:.1}", snapshot.smoothed_cpu_pct),
				mem = format!("{:.1}", snapshot.mem_usage_pct),
				avail = snapshot.mem_available_bytes / 1024 / 1024
			)
		);
	}

	/// 获取并发执行许可（阻塞直至有空闲槽位），并递增运行中计数。
	/// 等待期间 `cancel` 被置位（[`cancel`](Self::cancel) 会同时唤醒等待者）时返回 `None`，
	/// 排队中的任务因此能在取消后及时退出，而不必等到拿到许可。
	///
	/// Acquire a concurrency permit (blocks until a slot is free) and increment the running
	/// count. Returns `None` if `cancel` gets set while waiting ([`cancel`](Self::cancel)
	/// also wakes the waiters), so a queued task exits promptly after cancellation instead
	/// of waiting until it obtains a permit.
	///
	/// Params：
	/// - `cancel` (`&AtomicBool`)：该任务的取消标志 / The task's cancel flag
	pub fn acquire_concurrency_permit(&self, cancel: &AtomicBool) -> Option<SyncPermit> {
		self.semaphore
			.acquire_cancellable(&self.running_count, cancel)
	}

	/// 当前实际正在运行（持有许可）的任务数。精确计数：acquire +1，permit drop -1。
	/// Number of tasks currently running (holding a permit). Exact: acquire +1, drop -1.
	pub fn running_count(&self) -> usize {
		self.running_count.load(Ordering::Relaxed)
	}

	/// 负载自适应后的当前许可上限（受 CPU/内存压力影响，≤ max_permits）。
	/// Current permit ceiling after load-adaptive adjustment (≤ max_permits).
	pub fn adjusted_permits(&self) -> usize {
		self.adjusted_permits.load(Ordering::Relaxed)
	}

	/// 理论上限（用户配置换算后，不受实时负载影响）。
	/// Theoretical upper bound (from user config, unaffected by real-time load).
	pub fn max_permits(&self) -> usize {
		self.max_permits.load(Ordering::Relaxed)
	}

	/// 当前可用许可数（瞬时值，= adjusted_permits - running_count）。
	/// Current available permits (instantaneous, = adjusted_permits - running_count).
	pub fn current_permits(&self) -> usize {
		self.semaphore.current_permits()
	}
}
