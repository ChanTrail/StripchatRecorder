//! 纯同步计数信号量子模块：基于 `parking_lot::Mutex` 实现。
//! Pure sync counting-semaphore submodule backed by `parking_lot::Mutex`.
//!
//! 许可只由唯一的派发器（dispatcher）以 [`SyncSemaphore::try_acquire`] 非阻塞获取：
//! 拿不到许可时工作项留在待派发队列里，没有任何线程驻留等待，因此不再需要
//! condvar 阻塞唤醒机制。
//!
//! Permits are only ever acquired non-blocking by the single dispatcher via
//! [`SyncSemaphore::try_acquire`]: when no permit is available the work item simply
//! stays in the pending queue and no thread is parked waiting, so the condvar-based
//! blocking/wakeup machinery is gone.

use parking_lot::Mutex;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// 纯同步计数信号量，基于 `parking_lot::Mutex` 实现。
///
/// Pure sync counting semaphore backed by `parking_lot::Mutex`.
pub(super) struct SyncSemaphore {
	/// 许可上限与当前占用数 / Permit ceiling and current held count
	state: Mutex<SemState>,
}

/// 信号量内部状态：上限与占用数分开记录，调整上限不会影响已发出的许可。
/// Semaphore internal state: ceiling and held count are tracked separately, so changing
/// the ceiling never affects permits already handed out.
struct SemState {
	/// 许可上限 / Permit ceiling
	limit: usize,
	/// 已发出且尚未归还的许可数 / Permits handed out and not yet returned
	in_use: usize,
}

impl SyncSemaphore {
	/// 创建信号量 / Create a semaphore with the given permit ceiling
	///
	/// Params：
	/// - `permits` (`usize`)：初始许可上限 / Initial permit ceiling
	pub(super) fn new(permits: usize) -> Self {
		Self {
			state: Mutex::new(SemState {
				limit: permits,
				in_use: 0,
			}),
		}
	}

	/// 非阻塞尝试获取一个许可（RAII guard 在 drop 时自动归还并递减运行计数）。
	/// 占用数达到上限时返回 `None`，调用方（派发器）把工作项留在队列里等下次唤醒，
	/// 不占线程等待。上限被调低时，已运行的任务不受影响。
	///
	/// Try to acquire a permit without blocking; the returned guard returns the permit
	/// and decrements the running count on drop. Returns `None` when the held count is
	/// at the ceiling — the caller (the dispatcher) leaves the work item in the queue
	/// until the next wake-up instead of parking a thread. Lowering the ceiling never
	/// affects tasks already running.
	///
	/// Params：
	/// - `running` (`&Arc<AtomicUsize>`)：运行中任务计数（获取时 +1，守卫 drop 时 -1）/
	///   Running-task counter (incremented on acquire, decremented when the guard drops)
	pub(super) fn try_acquire(self: &Arc<Self>, running: &Arc<AtomicUsize>) -> Option<SyncPermit> {
		let mut st = self.state.lock();
		if st.in_use >= st.limit {
			return None;
		}
		st.in_use += 1;
		running.fetch_add(1, Ordering::Relaxed);
		Some(SyncPermit {
			sem: Arc::clone(self),
			running: Arc::clone(running),
		})
	}

	/// 归还一个许可。
	/// Return a permit.
	fn release(&self) {
		let mut st = self.state.lock();
		st.in_use = st.in_use.saturating_sub(1);
	}

	/// 设置许可上限（动态调整并发度时调用）。只修改上限、不改占用数，
	/// 因此反复调用不会让可用许可超过 `limit - in_use`。
	///
	/// Set the permit ceiling (called when updating concurrency). Only the ceiling changes,
	/// not the held count, so repeated calls never push available permits above
	/// `limit - in_use`.
	///
	/// Params：
	/// - `permits` (`usize`)：新的许可上限 / New permit ceiling
	pub(super) fn set_permits(&self, permits: usize) {
		self.state.lock().limit = permits;
	}

	/// 返回当前可用许可数快照（= limit - in_use，瞬时值，仅供监控/调试使用）。
	/// Returns a snapshot of the current available permit count
	/// (= limit - in_use, instantaneous, for monitoring/debug only).
	pub(super) fn current_permits(&self) -> usize {
		let st = self.state.lock();
		st.limit.saturating_sub(st.in_use)
	}
}

/// `SyncSemaphore` 的 RAII 许可守卫，drop 时自动归还许可并递减运行中计数。
/// RAII permit guard for `SyncSemaphore`; returns the permit and decrements the running count on drop.
pub struct SyncPermit {
	sem: Arc<SyncSemaphore>,
	running: Arc<std::sync::atomic::AtomicUsize>,
}

impl Drop for SyncPermit {
	fn drop(&mut self) {
		self.sem.release();
		self.running.fetch_sub(1, Ordering::Relaxed);
	}
}
