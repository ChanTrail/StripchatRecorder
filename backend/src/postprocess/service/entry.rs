//! 后处理公开入口：录制身份原子 claim、入队与重复触发/删除拦截。
//! Public post-processing entry: atomic recording-identity claim, enqueueing,
//! and duplicate-trigger/removal interception.
//!
//! 本模块只负责"触发"阶段：以录制身份（meta 路径）原子 claim，同一录制已有
//! 任务排队或执行时直接跳过；遇到维护扫描占位时短暂等待其释放。claim 成功后
//! 把工作项推入待派发队列便**立即返回**——不阻塞等待许可、不执行流水线。
//! 执行由唯一派发器（[`super::dispatch`]）按并发许可分发到 blocking 线程，
//! 委托 [`super::execute::run_postprocess_inner`] 完成流水线本体。
//!
//! This module only handles the "trigger" phase: it atomically claims by
//! recording identity (meta path), skipping outright when a task for the same
//! recording is already queued or running, and briefly waiting out maintenance-scan
//! reservations. Once claimed, the work item is pushed onto the pending-dispatch
//! queue and the call **returns immediately** — it neither blocks waiting for a
//! permit nor runs the pipeline. Execution is handed out by the single dispatcher
//! ([`super::dispatch`]) onto blocking threads according to concurrency permits,
//! delegating to [`super::execute::run_postprocess_inner`] for the pipeline body.

use crate::config::app_state::AppState;
use crate::core::emitter::{Emitter, EmitterExt};
use crate::postprocess::pipeline::PipelineConfig;
use crate::postprocess::queue::ClaimRejected;
use std::sync::Arc;

// ─── 公开入口 / Public Entry Point ───────────────────────────────────────────

/// 公开的后处理入口（录制完成、维护扫描重触发与手动触发共用）。
/// claim 登记、任务入队后便返回——排队等待与流水线执行由派发器在后台完成，
/// 调用方线程的占用从"排队 + 执行全程"降为微秒级的簿记时间。
///
/// 注意：扫描占位冲突的等待循环最坏 5 秒（极端边缘），调用方仍应在
/// `spawn_blocking` 等阻塞上下文中调用本函数。
///
/// Public post-processing entry point (shared by recording-end, maintenance-scan
/// re-triggers and manual triggers). Returns right after claiming and enqueueing —
/// queue waiting and pipeline execution are completed in the background by the
/// dispatcher, cutting the caller thread's occupation from "queueing + the whole
/// execution" down to microseconds of bookkeeping.
///
/// Note: the scan-reservation wait loop can take up to 5 s in extreme edge cases,
/// so callers should still invoke this from a blocking context like `spawn_blocking`.
///
/// Params：
/// - `initial_path` (`&Path`)：后处理的初始输入路径（通常是 session_dir；若跳过 segment_merge 则为 video_file）/
///   Initial input path for post-processing (usually session_dir; video_file if segment_merge is skipped)
/// - `video_path` (`&Path`)：关联的视频文件路径（用于 meta 文件定位，可能与 initial_path 不同）/
///   Associated video file path (for meta file location; may differ from initial_path)
/// - `pipeline` (`&PipelineConfig`)：流水线配置快照（执行起点会回读最新配置）/
///   Pipeline config snapshot (the latest config is re-read at execution start)
/// - `emitter` (`&Arc<dyn Emitter>`)：事件发射器 / Event emitter
/// - `state` (`&Arc<AppState>`)：全局状态 / Global state
pub fn run_postprocess_for_path(
	// 后处理的初始输入路径（通常是 session_dir；若跳过 segment_merge 则为 video_file）
	// Initial input path for post-processing (usually session_dir; video_file if segment_merge is skipped)
	initial_path: &std::path::Path,
	// 关联的视频文件路径（用于 meta 文件定位，可能与 initial_path 不同）
	// Associated video file path (for meta file location; may differ from initial_path)
	video_path: &std::path::Path,
	pipeline: &PipelineConfig,
	emitter: &Arc<dyn Emitter>,
	state: &Arc<AppState>,
) {
	let path_str = video_path.to_string_lossy().to_string();

	// 以录制身份（meta 路径）原子 claim：同一录制已有任务排队或执行时直接跳过，
	// 不入队、不发事件、不改 meta。_claim 持有到流水线返回，drop 时清理队列记录。
	// Atomically claim by recording identity (meta path): if a task for the same recording
	// is already queued or running, skip without enqueuing, emitting or touching meta.
	// _claim is held until the pipeline returns and cleans up queue records on drop.
	let key = crate::postprocess::queue::recording_key(video_path);
	// 维护扫描的占位只持续毫秒级：遇到占位时短暂等待它释放（最多 5 s），避免录制结束、
	// 轮转或手动触发被吞掉；删除中的录制与重复触发直接跳过。
	// claim 随工作项进入待派发队列，持有至流水线结束或被取消清扫时释放。
	// A maintenance-scan reservation only lasts milliseconds: on a reservation, wait briefly
	// for it to be released (up to 5 s) so recording-end, rotation or manual triggers aren't
	// swallowed; recordings being deleted and duplicate triggers are skipped outright.
	// The claim travels with the work item into the pending queue and is held until the
	// pipeline finishes or the item is swept out by cancellation.
	let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
	let claim = loop {
		match state.pp_queue.try_claim(&key, &path_str) {
			Ok(c) => break c,
			Err(ClaimRejected::Reserved) if std::time::Instant::now() < deadline => {
				std::thread::sleep(std::time::Duration::from_millis(20));
			}
			Err(ClaimRejected::Reserved) => {
				tracing::warn!(
					"{}",
					crate::tl!(
						"postprocess.claimWaitReservationTimeout",
						key = key,
						path = path_str
					)
				);
				return;
			}
			Err(ClaimRejected::RemovalRequested) => {
				tracing::info!(
					"{}",
					crate::tl!(
						"postprocess.triggerSkippedRemoval",
						key = key,
						path = path_str
					)
				);
				return;
			}
			Err(ClaimRejected::AlreadyClaimed) => {
				tracing::info!(
					"{}",
					crate::tl!(
						"postprocess.duplicateTriggerSkipped",
						key = key,
						path = path_str
					)
				);
				return;
			}
		}
	};

	state.pp_queue.enqueue(&path_str);
	emitter.emit(
		"postprocess-waiting",
		&serde_json::json!({ "path": path_str }),
	);

	// 更新元数据文件中的后处理状态 / Update post-processing status in metadata file
	crate::recording::meta::set_status(video_path, "pp_waiting");

	// 工作项入队后立即返回：执行由派发器按许可分发，不为本任务驻留线程。
	// 派发器在入队通知前启动与否都安全——首次循环先执行派发再等待唤醒，
	// 且 Notify 的唤醒许可可存放一次，不存在丢失窗口。
	// Return immediately after enqueueing the work item: execution is handed out by
	// the dispatcher per permit without parking a thread for this task. Starting the
	// dispatcher before or after the enqueue notification is equally safe — its first
	// pass dispatches before waiting, and Notify stores one wake permit, leaving no
	// loss window.
	state
		.pp_queue
		.submit_pending(crate::postprocess::queue::PendingWork {
			initial_path: initial_path.to_path_buf(),
			video_path: video_path.to_path_buf(),
			pipeline: pipeline.clone(),
			emitter: Arc::clone(emitter),
			claim,
			path_key: path_str,
			recording_key: key,
		});
	super::dispatch::ensure_dispatcher_started(state);
}
