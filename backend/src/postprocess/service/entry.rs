//! 后处理公开入口：录制身份原子 claim、入队与重复触发/删除拦截。
//! Public post-processing entry: atomic recording-identity claim, enqueueing,
//! and duplicate-trigger/removal interception.
//!
//! 本模块只负责"触发"阶段：以录制身份（meta 路径）原子 claim，同一录制已有
//! 任务排队或执行时直接跳过；遇到维护扫描占位时短暂等待其释放。claim 成功后
//! 入队并委托 [`super::execute::run_postprocess_inner`] 执行流水线本体。
//!
//! This module only handles the "trigger" phase: it atomically claims by
//! recording identity (meta path), skipping outright when a task for the same
//! recording is already queued or running, and briefly waiting out maintenance-scan
//! reservations. Once claimed, the task is enqueued and execution is delegated to
//! [`super::execute::run_postprocess_inner`].

use crate::config::app_state::AppState;
use crate::core::emitter::{Emitter, EmitterExt};
use crate::postprocess::pipeline::PipelineConfig;
use crate::postprocess::queue::ClaimRejected;
use std::sync::Arc;

// 流水线执行本体位于兄弟模块 `execute`
// The pipeline execution body lives in the sibling module `execute`
use super::execute::run_postprocess_inner;

// ─── 公开入口 / Public Entry Point ───────────────────────────────────────────

/// 公开的后处理入口（供录制完成后自动触发使用）。
/// 将任务加入等待队列后调用内部实现。
///
/// Public post-processing entry point (used for automatic triggering after recording completes).
/// Enqueues the task and then calls the inner implementation.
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
	// A maintenance-scan reservation only lasts milliseconds: on a reservation, wait briefly
	// for it to be released (up to 5 s) so recording-end, rotation or manual triggers aren't
	// swallowed; recordings being deleted and duplicate triggers are skipped outright.
	let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
	let _claim = loop {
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

	run_postprocess_inner(initial_path, video_path, pipeline, emitter, &key, state);
}
