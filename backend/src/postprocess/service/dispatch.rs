//! 后处理派发器：进程内唯一实例，把待派发队列中的工作项按并发许可分发给执行线程。
//! Post-processing dispatcher: the single per-process instance handing pending work
//! items out to execution threads according to concurrency permits.
//!
//! ## 设计 / Design
//!
//! - **触发零线程成本**：`run_postprocess_for_path` 只做 claim + 入队便返回；
//!   本派发器是唯一会派生执行线程的地方，且只有非阻塞拿到许可才派生——
//!   执行线程数永远 ≤ 许可上限，大批量重新触发（启动扫描发现大量陈旧录制）
//!   不会占满 tokio blocking 池而饿死程序内其他 `spawn_blocking` 工作。
//! - **FIFO 公平**：扫描按 `started_at` 升序触发，派发顺序与之严格一致
//!   （旧实现里各任务线程竞争许可，顺序不确定）。
//! - **取消及时**：`cancel` 唤醒派发器后，排队中的被取消任务在下一轮清扫中
//!   立即移除并释放 claim（删除录制流程依赖 claim 的及时释放）。
//! - **唤醒来源**：入队、执行结束（许可释放）、并发上限调整、取消请求；
//!   另有 500ms 超时兜底，任何唤醒丢失最多延迟半秒自愈。
//!
//! - **Zero-cost queueing**: `run_postprocess_for_path` only claims and enqueues before
//!   returning; this dispatcher is the only place spawning execution threads, and only
//!   after acquiring a permit non-blockingly — execution threads never exceed the permit
//!   ceiling, so mass re-triggers (a startup scan finding many stale recordings) cannot
//!   fill the tokio blocking pool and starve other `spawn_blocking` work.
//! - **FIFO fairness**: scans trigger in `started_at` ascending order and the dispatch
//!   order matches it exactly (in the old design task threads raced for permits and
//!   the order was non-deterministic).
//! - **Prompt cancellation**: once `cancel` wakes the dispatcher, cancelled tasks still
//!   queued are swept out on the next round and their claims released immediately
//!   (the recording-deletion flow depends on timely claim release).
//! - **Wake sources**: enqueue, execution end (permit release), concurrency-ceiling
//!   adjustments and cancel requests; a 500 ms timeout fallback self-heals any lost
//!   wake-up within half a second.

use crate::config::app_state::AppState;
use crate::postprocess::queue::{PendingWork, SyncPermit};
use std::sync::Arc;
use std::time::Duration;

/// 派发器等待唤醒的超时兜底：所有唤醒源都丢失时最多延迟这么长自愈。
/// Timeout fallback for the dispatcher's wake wait: if every wake source is lost,
/// the loop self-heals within at most this long.
const WAKE_FALLBACK: Duration = Duration::from_millis(500);

/// 确保后处理派发器已启动（幂等，进程内单例）。
///
/// 采用懒启动：首次有工作项入队时才 spawn 派发任务，全程无后处理时零成本。
/// 需要在 tokio 运行时上下文中调用；无上下文时（不应发生于生产路径——所有触发点
/// 都在运行时内）复位启动标志并记录错误，后续触发会重试。
///
/// Ensure the post-processing dispatcher is started (idempotent, per-process singleton).
///
/// Started lazily: the dispatch task is spawned only when the first work item is
/// enqueued, costing nothing when post-processing is never used. Must be called from
/// within a tokio runtime context; without one (should never happen in production —
/// every trigger path runs inside the runtime) the start flag is reset and an error
/// logged, so a later trigger retries.
///
/// Params：
/// - `state` (`&Arc<AppState>`)：全局状态 / Global state
pub fn ensure_dispatcher_started(state: &Arc<AppState>) {
	if !state.pp_queue.try_claim_dispatcher_start() {
		return;
	}
	if tokio::runtime::Handle::try_current().is_err() {
		// 复位标志让后续触发重试 / Reset the flag so a later trigger retries
		state.pp_queue.release_dispatcher_claim();
		tracing::error!(
			"postprocess dispatcher spawn failed: no tokio runtime context; will retry on next trigger"
		);
		return;
	}
	let state = Arc::clone(state);
	tokio::spawn(async move {
		dispatcher_loop(state).await;
	});
}

/// 派发器主循环：清扫已取消的排队任务 → 按许可派发执行 → 等待唤醒。
/// The dispatcher main loop: sweep cancelled queued tasks → dispatch by permit → wait for wake.
///
/// Params：
/// - `state` (`Arc<AppState>`)：全局状态 / Global state
async fn dispatcher_loop(state: Arc<AppState>) {
	let queue = Arc::clone(&state.pp_queue);
	loop {
		// 1. 清扫所有已取消的排队任务：取消可能命中队列任意位置，不能只查队首
		// Sweep ALL cancelled queued tasks: cancellation can hit any position in the
		// queue, not just the front
		for work in queue.drain_cancelled_pending() {
			finalize_cancelled(work);
		}

		// 2. 非阻塞竞争许可，拿到才派生执行线程（单消费者，队列操作无竞争）
		// Compete for permits non-blockingly, spawning execution threads only when
		// acquired (single consumer — no contention on queue operations)
		loop {
			if queue.front_pending_key().is_none() {
				break;
			}
			let Some(permit) = queue.try_acquire_permit() else {
				break;
			};
			let Some(work) = queue.pop_pending_front() else {
				// 单消费者下理论不可达；防御性归还许可
				// Unreachable with a single consumer; defensively return the permit
				drop(permit);
				break;
			};
			let state_exec = Arc::clone(&state);
			let queue_exec = Arc::clone(&queue);
			tokio::task::spawn_blocking(move || {
				execute_work(work, permit, &state_exec);
				// 许可已随 execute_work 返回释放，唤醒派发器分发后续排队任务
				// The permit was released when execute_work returned; wake the
				// dispatcher to hand out subsequent queued tasks
				queue_exec.notify_dispatcher();
			});
		}

		// 3. 等待唤醒。Notify 会存放一次唤醒许可，"检查后入睡前"的唤醒不会丢失；
		// 超时兜底覆盖一切漏唤醒
		// Wait for a wake. Notify stores one wake permit, so a wake issued between the
		// check and the sleep is not lost; the timeout fallback covers any missed wake
		let _ = tokio::time::timeout(WAKE_FALLBACK, queue.dispatcher_notified()).await;
	}
}

/// 排队任务被取消时的收尾：写回 pp_error（避免 meta 卡在 pp_waiting 被扫描当作陈旧
/// 任务反复重新触发），随后 drop 工作项——claim 守卫的 Drop 会清理任务记录、
/// 取消标志与录制占用，与执行启动前取消的语义完全一致。
/// Finalize a queued task that was cancelled: persist pp_error (so meta doesn't stay
/// stuck at pp_waiting and get endlessly re-triggered as "stale" by scans), then drop
/// the work item — the claim guard's Drop removes the task record, the cancel flag and
/// the recording occupancy, exactly matching cancel-before-execution-start semantics.
///
/// Params：
/// - `work` (`PendingWork`)：被取消的工作项 / The cancelled work item
fn finalize_cancelled(work: PendingWork) {
	crate::recording::meta::set_status(&work.video_path, "pp_error");
	drop(work);
}

/// 在 blocking 线程上执行一个工作项：claim 随工作项存活至流水线结束，
/// 许可持有到收尾完成后释放。
/// Execute one work item on a blocking thread: the claim stays alive with the item
/// until the pipeline ends; the permit is held until finalization completes.
///
/// Params：
/// - `work` (`PendingWork`)：待执行的工作项 / The work item to execute
/// - `permit` (`SyncPermit`)：派发器预取的并发许可 / Concurrency permit pre-acquired by the dispatcher
/// - `state` (`&Arc<AppState>`)：全局状态 / Global state
fn execute_work(work: PendingWork, permit: SyncPermit, state: &Arc<AppState>) {
	let PendingWork {
		initial_path,
		video_path,
		pipeline,
		emitter,
		claim,
		path_key: _,
		recording_key,
	} = work;
	// 绑定到局部变量使其存活整个执行期，函数退出（含 panic 展开）时释放
	// Bind to a local so it lives for the entire execution; released when this
	// function exits (including panic unwinding)
	let _claim = claim;
	super::execute::run_postprocess_inner(
		&initial_path,
		&video_path,
		&pipeline,
		&emitter,
		&recording_key,
		state,
		permit,
	);
}
