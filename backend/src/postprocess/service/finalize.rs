//! 流水线收尾：结果合并、pp_execution 重建、视频探测补写、完成事件与失败通知。
//! Pipeline finalization: result merging, pp_execution rebuild, video probe
//! backfill, done event and failure notification.
//!
//! 本模块的 [`finalize_run`] 提取自原 `run_postprocess_inner` 尾部
//! （`run_pipeline` 返回之后的全部逻辑），函数体代码逐字不变，
//! 仅将原先可直接访问的外层局部变量改为显式参数传入。
//!
//! This module's [`finalize_run`] is extracted from the tail of the original
//! `run_postprocess_inner` (everything after `run_pipeline` returns); the body
//! is verbatim, with the previously enclosing-function locals now passed in as
//! explicit parameters.

use crate::config::app_state::AppState;
use crate::core::emitter::{Emitter, EmitterExt};
use crate::postprocess::pipeline::{NodeResult, PipelineConfig};
use crate::recording::meta::PpExecutionEntry;
use std::sync::Arc;

// 历史结果合并逻辑见 `service::incremental`
// The merge-with-previous-results logic lives in `service::incremental`
use super::incremental::merge_with_prev_results;

/// 流水线执行完毕后的收尾实现（同步，在 `run_postprocess_inner` 末尾调用）。
///
/// 流程：
/// 1. 合并本次结果与上次已成功且未变更的结果，确定最终状态
/// 2. 若实际存活路径不存在（视频被模块删除），清理 meta 并提前返回
/// 3. 用 merged_results 重建最终的 pp_execution 并写入最终状态
/// 4. 无条件补写视频时长/分辨率（若尚未写入）
/// 5. 失败时推送通知，最后发出 `postprocess-done` 事件
///
/// Finalization implementation after the pipeline finishes (synchronous,
/// called at the end of `run_postprocess_inner`).
///
/// Params：
/// - `results`（`Vec<NodeResult>`）：本次 DAG 执行的节点结果 / Node results of this DAG run
/// - `prev_execution`（`&[PpExecutionEntry]`）：meta 中上次后处理的执行记录 / Previous pp_execution entries from meta
/// - `pipeline`（`&PipelineConfig`）：本次执行使用的完整流水线 / The full pipeline used for this run
/// - `dirty_nodes`（`&std::collections::HashSet<String>`）：本次判定为"脏"、已重新执行的节点集合 / Nodes marked dirty and re-executed this run
/// - `video_path`（`&std::path::Path`）：关联的视频文件路径（用于 meta 文件定位）/ Associated video file path (for meta file location)
/// - `recording_key`（`&str`）：录制身份键（claim 时使用的 meta 路径）/ Recording identity key (meta path used for the claim)
/// - `path_str`（`&str`）：队列键（入队时的 video_path 字符串，不随 SSE 路径切换）/ Queue key (enqueue-time video_path string; does not follow SSE path switches)
/// - `path_str_ref`（`&std::sync::Mutex<String>`）：SSE 事件 path 字段的当前值（segment_merge 成功后已更新）/ Current SSE event path value (updated after segment_merge succeeds)
/// - `emitter`（`&Arc<dyn Emitter>`）：事件发射器 / Event emitter
/// - `state`（`&Arc<AppState>`）：全局应用状态 / Global application state
#[allow(clippy::too_many_arguments)]
pub(super) fn finalize_run(
	results: Vec<NodeResult>,
	prev_execution: &[PpExecutionEntry],
	pipeline: &PipelineConfig,
	dirty_nodes: &std::collections::HashSet<String>,
	video_path: &std::path::Path,
	recording_key: &str,
	path_str: &str,
	path_str_ref: &std::sync::Mutex<String>,
	emitter: &Arc<dyn Emitter>,
	state: &Arc<AppState>,
) {
	state.pp_queue.clear_cancel_flag(path_str);

	// 合并本次结果与上次已成功且未变更的结果，确定最终状态
	// Merge new results with previously succeeded, unchanged results to determine final status
	let merged_results = merge_with_prev_results(results, prev_execution, pipeline, dirty_nodes);
	let all_ok = merged_results.iter().all(|r| r.is_success());

	// 先提取 segment_merge 输出路径（若有），再判断文件是否真正被删除
	// Extract segment_merge output path first (if any), then check if the file was truly deleted
	let merge_output: Option<std::path::PathBuf> = merged_results
		.iter()
		.find(|r| {
			(r.module_id == crate::postprocess::pipeline::SEGMENT_MERGE_MODULE_ID) && r.is_success()
		})
		.and_then(|r| r.outputs.first().cloned());

	// 确定"实际存活路径"：segment_merge 有输出时用输出路径，否则用原始 video_path
	// Determine the "surviving path": use segment_merge output if available, else original video_path
	let surviving_path = merge_output.as_deref().unwrap_or(video_path);

	// 若实际存活路径不存在，说明视频被某个模块（如 filter_short）删除，清理 meta 并退出
	// If the surviving path doesn't exist, the video was deleted by a module (e.g. filter_short)
	if !surviving_path.exists() {
		// 用原始 video_path 定位 meta（stem 相同）/ Use original video_path to locate meta (same stem)
		crate::recording::meta::delete_meta(video_path);
		state.pp_queue.remove(path_str);
		emitter.emit(
			"postprocess-done",
			&serde_json::json!({
				"path": path_str,
				"success": true,
				"message": "Pipeline ended: input was removed by a module",
			}),
		);
		return;
	}

	// 读取当前 meta 中本次实际执行的条目（on_node_start/on_node_done 写入的）
	// Read the pp_execution entries written during this run (by on_node_start/on_node_done)
	let current_execution: Vec<PpExecutionEntry> = crate::recording::meta::read_meta(video_path)
		.and_then(|m| m.pp_execution)
		.unwrap_or_default();

	// 用 merged_results 重建最终的 pp_execution，确保每次后处理后记录都是干净的：
	// - 本次实际执行的节点：从 current_execution 中取对应条目（含 started_at/finished_at/outputs）
	// - 被跳过的节点（上次已成功）：从 prev_execution 中取对应条目
	// 只保留 merged_results 中出现的节点，丢弃历史遗留的旧条目。
	//
	// Rebuild final pp_execution from merged_results so each re-run produces a clean record:
	// - Nodes executed this run: take their entries from current_execution (with timestamps/outputs)
	// - Skipped nodes (succeeded previously): take their entries from prev_execution
	// Only keep nodes present in merged_results; discard stale entries from previous runs.
	let final_execution: Vec<PpExecutionEntry> = merged_results
		.iter()
		.filter_map(|r| {
			// 优先取本次执行的条目 / Prefer the entry from this run
			if let Some(entry) = current_execution
				.iter()
				.rfind(|e| e.effective_id() == r.effective_id)
			{
				return Some(entry.clone());
			}
			// 回退到上次成功的条目（被跳过的节点），按 effective_id 匹配。
			// Fall back to the previously succeeded entry (skipped nodes),
			// matched by effective_id.
			prev_execution
				.iter()
				.find(|e| e.effective_id() == r.effective_id)
				.cloned()
		})
		.collect();

	let final_status = if all_ok { "finish" } else { "pp_error" };
	crate::recording::meta::set_pp_done(video_path, final_status, final_execution.clone());

	// segment_merge 产生的输出与 session_dir 的 stem 相同，meta 文件名不变，无需迁移。
	// segment_merge output has the same stem as the session_dir — meta filename is unchanged, no migration needed.

	// 无条件补写视频时长/分辨率（若尚未写入）：不依赖本次 segment_merge 是否真的执行过。
	//
	// 之前的实现把 ffprobe 探测放在 on_node_done 的 segment_merge 分支里，只有该节点
	// 本次真正跑过才会触发；但重新后处理一个"segment_merge 已成功且配置未变"的历史
	// 视频时，compute_dirty_nodes 会把 segment_merge 标记为非 dirty，
	// build_effective_pipeline 直接把它从本次要执行的节点列表中过滤掉，
	// on_node_done 根本不会为它调用——导致这两个字段永远停留在 null，
	// 无论重新触发多少次后处理都补不上。
	//
	// 这里改为在流水线整个跑完之后、按 surviving_path 是否已存在探测结果统一检查
	// 一次：只要 meta 里这两个字段任一为 None，且 surviving_path 是一个真实存在的
	// 视频文件（而非目录——若流水线尚未跑到 segment_merge，surviving_path 仍是原始
	// session_dir，ffprobe 对目录必然失败，get_video_duration/get_video_resolution
	// 内部的 Command 调用会静默返回 None，不会报错也不会误写），就补一次 ffprobe。
	// 已有值时不重新探测，避免徒增磁盘 IO。
	//
	// Unconditionally backfill video duration/resolution (if not already set) —
	// independent of whether this run's segment_merge actually executed.
	//
	// The previous implementation put the ffprobe probing inside on_node_done's segment_merge
	// branch, which only fires when that node genuinely runs this time. But re-processing
	// a historical video whose segment_merge "already succeeded with unchanged config" causes
	// compute_dirty_nodes to mark segment_merge as not dirty, and build_effective_pipeline
	// filters it out of this run's node list entirely — on_node_done is never called for
	// it, leaving these two fields permanently null no matter how many times
	// post-processing is re-triggered.
	// This is now checked once after the whole pipeline finishes, based on whether
	// surviving_path already has probed values in meta: as long as either field is still
	// None and surviving_path is a real video file (not a directory — if the pipeline never
	// reached segment_merge, surviving_path is still the original session_dir; ffprobe on a
	// directory simply fails and the get_video_duration/get_video_resolution helpers'
	// internal Command calls silently return None, without erroring or writing anything
	// wrong), a single ffprobe backfill pass runs. Fields already set are left untouched to
	// avoid redundant disk I/O.
	if surviving_path.is_file()
		&& let Some(mut meta) = crate::recording::meta::read_meta(video_path)
		&& (meta.video_duration_secs.is_none() || meta.video_resolution.is_none())
	{
		meta.video_duration_secs = meta
			.video_duration_secs
			.or_else(|| crate::recording::ffmpeg_util::get_video_duration(surviving_path));
		meta.video_resolution = meta
			.video_resolution
			.or_else(|| crate::recording::ffmpeg_util::get_video_resolution(surviving_path));
		crate::recording::meta::write_meta(video_path, &meta);
	}

	state.pp_queue.finish(path_str, all_ok);
	// `postprocess-done` 的 path 字段必须用 path_str_ref 的最终值，而不是本函数
	// 开头就固定下来的 path_str。
	//
	// 当流水线从 TS 分片目录开始执行时，segment_merge 成功后会把 path_str_ref 更新为
	// 合并后的视频文件路径（`postprocess-meta-update` 事件全程用的都是这个会变化
	// 的值），但 path_str 从函数开始到结束始终是最初传入的 video_path（分片目录）
	// 不变。前端在收到第一个"新路径"的 postprocess-meta-update 时会尝试把
	// ppStatus/ppProgress 从旧路径迁移到新路径，但迁移只有在 `files.value` 已经
	// 不包含旧路径时才会触发——如果此时页面缓存的文件列表还没来得及刷新（仍包含
	// 旧的分片目录路径），迁移就会被跳过。这种情况下若 `postprocess-done` 仍然
	// 上报旧路径，就会把 "done" 状态写到一个再也没人读取的 key 上（页面显示的
	// 那一行早已用新路径渲染），导致进度列永久卡在最后一次 meta 快照（模块已全部
	// 完成但因为没有正在运行的节点，被误渲染成"处理中 0%"），必须手动刷新页面
	// 重新从 meta 加载 ppStatus 才能恢复。改成用 path_str_ref 的最终值，保证
	// "任务完成" 信号总是发到与 `postprocess-meta-update` 相同的 key 上。
	//
	// `postprocess-done`'s path field must use path_str_ref's final value, not
	// path_str which was fixed at the start of this function.
	//
	// When the pipeline starts from a TS segment directory, path_str_ref gets updated
	// to the merged video file path once segment_merge succeeds (postprocess-meta-update
	// uses this evolving value throughout), but path_str stays as the originally
	// passed-in video_path (the segment directory) for the entire function. The
	// frontend tries to migrate ppStatus/ppProgress from the old path to the new one
	// upon the first "new path" postprocess-meta-update event, but that migration only
	// fires if `files.value` no longer contains the old path — if the cached file list
	// hasn't been refreshed yet at that moment (still contains the old segment
	// directory path), migration is skipped. In that case, if `postprocess-done` still
	// reports the old path, it writes the "done" status to a key nobody reads anymore
	// (the row on screen has long since rendered under the new path), leaving the
	// progress column permanently stuck on the last meta snapshot (all nodes finished,
	// but with no running node it gets misrendered as "processing 0%") until a manual
	// page refresh reloads ppStatus fresh from meta. Using path_str_ref's final value
	// ensures the "task done" signal always lands on the same key as
	// `postprocess-meta-update`.
	let final_path_str = path_str_ref.lock().unwrap().clone();

	// 后处理失败时写入通知，让用户在通知面板看到报错。
	// 用户主动删除录制导致的取消不算失败，不推送通知；手动点取消的行为不变。
	// Push a notification on failure so the user sees it in the notification panel.
	// A cancellation caused by the user deleting the recording isn't a failure and gets no
	// notification; manually clicking cancel behaves as before.
	if !all_ok && !state.pp_queue.is_removal_requested(recording_key) {
		let file_name = std::path::Path::new(&final_path_str)
			.file_name()
			.map(|n| n.to_string_lossy().into_owned())
			.unwrap_or_else(|| final_path_str.clone());
		// 从 merged_results 里收集所有失败节点的错误信息
		// Collect error messages from all failed nodes in merged_results
		let errors: Vec<String> = merged_results
			.iter()
			.filter(|r| !r.is_success())
			.map(|r| format!("{}: {}", r.module_id, r.message))
			.collect();
		let error_detail = errors.join("; ");
		let message = format!("{} 后处理失败：{}", file_name, error_detail);
		let mut args = std::collections::HashMap::new();
		args.insert("name".to_string(), serde_json::json!(file_name));
		args.insert("detail".to_string(), serde_json::json!(error_detail));
		state.notification_store.emit_i18n(
			emitter.as_ref(),
			crate::core::notifications::NotificationLevel::Error,
			"postprocess",
			message,
			"notifications.backend.ppFailed",
			Some(args),
		);
	}

	emitter.emit(
		"postprocess-done",
		&serde_json::json!({
			"path": final_path_str,
			"success": all_ok,
			"pp_execution": final_execution,
			"video_path": merge_output.as_ref().map(|p| p.to_string_lossy().to_string()),
		}),
	);
}
