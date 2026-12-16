//! 待派发队列子模块：后处理工作项的入队、队首检视/弹出、取消清扫与派发器唤醒。
//! Pending-dispatch submodule: enqueueing post-processing work items, front
//! inspection/pop, cancellation sweeps and dispatcher wake-ups.
//!
//! ## 设计 / Design
//!
//! 触发路径（扫描重新触发、录制结束、手动 API）只做"入队"：工作项进入 FIFO 队列后
//! 立即返回，不为每个任务派生线程。唯一的派发器（见 `postprocess::service::dispatch`）
//! 在拿到并发许可时才为执行任务派生 blocking 线程——排队零线程成本，执行线程数
//! 永远不超过并发许可上限，大批量重新触发（如启动扫描发现大量陈旧录制）不再占满
//! tokio blocking 线程池、饿死程序内其他 `spawn_blocking` 工作。
//!
//! Trigger paths (scan re-triggers, recording end, manual API) only "enqueue": the work
//! item enters the FIFO queue and the call returns immediately without spawning a thread
//! per task. The single dispatcher (see `postprocess::service::dispatch`) spawns a
//! blocking thread for a task only after acquiring a concurrency permit — queueing costs
//! zero threads and the number of execution threads never exceeds the permit ceiling, so
//! mass re-triggers (e.g. a startup scan finding many stale recordings) can no longer
//! fill up the tokio blocking pool and starve every other `spawn_blocking` user.

use super::{PendingWork, PpQueue};
use std::sync::atomic::Ordering;

impl PpQueue {
	/// 将工作项推入待派发队列尾部（FIFO）并唤醒派发器。
	/// Push a work item onto the tail of the pending queue (FIFO) and wake the dispatcher.
	///
	/// Params：
	/// - `work` (`PendingWork`)：待执行的后处理工作项 / The post-processing work item to run
	pub fn submit_pending(&self, work: PendingWork) {
		self.pending.lock().push_back(work);
		self.notify_dispatcher();
	}

	/// 查看队首工作项的队列路径键（不弹出）。
	/// Peek at the queue path key of the front work item without popping it.
	pub fn front_pending_key(&self) -> Option<String> {
		self.pending.lock().front().map(|w| w.path_key.clone())
	}

	/// 弹出队首工作项。
	/// Pop the front work item.
	pub fn pop_pending_front(&self) -> Option<PendingWork> {
		self.pending.lock().pop_front()
	}

	/// 把所有已被请求取消的工作项从队列中移除并返回（供派发器做取消收尾）。
	/// 逐项检查取消标志，顺序保持 FIFO。
	///
	/// Remove all cancellation-requested work items from the queue and return them
	/// (for the dispatcher to perform cancel finalization). Each item's cancel flag is
	/// checked individually; FIFO order is preserved.
	pub fn drain_cancelled_pending(&self) -> Vec<PendingWork> {
		let mut pending = self.pending.lock();
		let mut drained = Vec::new();
		let mut kept = std::collections::VecDeque::with_capacity(pending.len());
		for work in pending.drain(..) {
			if self.is_cancelled(&work.path_key) {
				drained.push(work);
			} else {
				kept.push_back(work);
			}
		}
		*pending = kept;
		drained
	}

	/// 唤醒派发器（非阻塞）。`tokio::sync::Notify` 会存放一次唤醒许可，
	/// 在派发器进入等待前调用的唤醒不会丢失。
	/// Wake the dispatcher (non-blocking). `tokio::sync::Notify` stores a single
	/// wake permit, so a wake-up issued before the dispatcher starts waiting is not lost.
	pub fn notify_dispatcher(&self) {
		self.dispatch_notify.notify_one();
	}

	/// 供派发器等待唤醒通知使用。
	/// Waiter-side access to the wake notification for the dispatcher.
	pub async fn dispatcher_notified(&self) {
		self.dispatch_notify.notified().await;
	}

	/// 待派发队列长度（监控/测试用）。
	/// Length of the pending queue (for monitoring/tests).
	pub fn pending_len(&self) -> usize {
		self.pending.lock().len()
	}

	/// 尝试认领"启动派发器"的权利：第一个把标志从 false 翻转为 true 的调用方
	/// 返回 true（负责 spawn 派发任务），其余调用方返回 false。
	/// 若 spawn 失败（无 tokio 运行时上下文），调用方必须用 [`Self::release_dispatcher_claim`]
	/// 复位标志，否则派发器永远不会启动。
	///
	/// Try to claim the right to start the dispatcher: the first caller flipping the flag
	/// from false to true gets true (and is responsible for spawning the dispatch task);
	/// everyone else gets false. If spawning fails (no tokio runtime context), the caller
	/// must reset the flag with [`Self::release_dispatcher_claim`], otherwise the
	/// dispatcher would never start.
	pub fn try_claim_dispatcher_start(&self) -> bool {
		self.dispatcher_started
			.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
			.is_ok()
	}

	/// 复位派发器启动标志（spawn 失败时调用，见 [`Self::try_claim_dispatcher_start`]）。
	/// Reset the dispatcher-start flag (called when spawning fails,
	/// see [`Self::try_claim_dispatcher_start`]).
	pub fn release_dispatcher_claim(&self) {
		self.dispatcher_started.store(false, Ordering::SeqCst);
	}
}
