//! 录制文件命令 / Recording file commands
//!
//! 录制文件列表、合并中/等待合并的会话目录查询，以及录制文件删除。
//! 语义对应 server 模式下的录制相关 HTTP 路由。
//!
//! Listing recordings, querying session directories that are merging or
//! waiting to merge, and deleting recordings. Semantics mirror the
//! recording-related HTTP routes in server mode.

use super::{CmdResult, map_err};
use crate::state::DesktopState;
use std::sync::Arc;
use tauri::State;

use stripchat_recorder_lib::core::emitter::EmitterExt;

/// 列出全部录制文件（在 blocking 线程中扫描）。
///
/// List all recordings (scanned on a blocking thread).
///
/// Params：
/// - `state` (`State<'_, DesktopState>`)：桌面端全局状态 / Desktop global state
#[tauri::command]
pub async fn list_recordings(state: State<'_, DesktopState>) -> CmdResult<serde_json::Value> {
	let app_state = Arc::clone(&state.app_state);
	let recorder = Arc::clone(&state.recorder);
	let files = tokio::task::spawn_blocking(move || {
		stripchat_recorder_lib::recording::service::list_recordings_inner(&app_state, &recorder)
	})
	.await
	.map_err(|e| e.to_string())?
	.map_err(|e| e.to_string())?;
	Ok(serde_json::to_value(files).unwrap())
}

/// 列出正在合并（`merging`）与等待合并（`waiting`）的分片会话目录，并附带预期的
/// 合并产物路径与格式（取自 segment_merge 节点的 `format` 参数）。
///
/// List session directories that are merging (`merging`) or waiting to merge
/// (`waiting`), with the expected merged output path and format (taken from the
/// segment_merge node's `format` param).
///
/// Params：
/// - `state` (`State<'_, DesktopState>`)：桌面端全局状态 / Desktop global state
#[tauri::command]
pub async fn get_merging_dirs(state: State<'_, DesktopState>) -> CmdResult<serde_json::Value> {
	let settings = state.app_state.get_settings();
	// merge_format 字段现在通过 segment_merge pipeline 节点控制，默认 mp4
	// The merge_format field is now controlled by the segment_merge pipeline node, default mp4
	let merge_format = {
		let pipeline = state.app_state.get_pipeline();
		pipeline
			.nodes
			.iter()
			.find(|n| {
				n.module_id
					== stripchat_recorder_lib::postprocess::pipeline::SEGMENT_MERGE_MODULE_ID
			})
			.and_then(|n| n.params.get("format"))
			.and_then(|v| v.as_str())
			.unwrap_or("mkv")
			.to_string()
	};

	let make_entry = |path: &std::path::PathBuf, status: &str| {
		let path_str = path.to_string_lossy().to_string();
		let stem = path
			.file_name()
			.and_then(|n| n.to_str())
			.unwrap_or("")
			.to_string();
		let username = path
			.parent()
			.and_then(|p| p.file_name())
			.and_then(|n| n.to_str())
			.unwrap_or("unknown")
			.to_string();
		let parent = path
			.parent()
			.map(|p| p.to_string_lossy().to_string())
			.unwrap_or_default();
		let sep = if path_str.contains('\\') { "\\" } else { "/" };
		let merged_path = format!("{}{}{}.{}", parent, sep, stem, merge_format);
		serde_json::json!({
			"session_dir": path_str,
			"merged_path": merged_path,
			"merge_format": merge_format,
			"username": username,
			"status": status,
		})
	};

	let mut result: Vec<serde_json::Value> = state
		.recorder
		.merging_dirs
		.read()
		.iter()
		.map(|p| make_entry(p, "merging"))
		.collect();
	result.extend(
		state
			.recorder
			.waiting_merge_dirs
			.read()
			.iter()
			.map(|p| make_entry(p, "waiting")),
	);
	let _ = settings;
	Ok(serde_json::json!(result))
}

/// 删除录制文件；仅当本次请求实际删除时才推送 `recording-deleted` 事件。
///
/// Delete a recording; `recording-deleted` is emitted only when this request
/// actually deleted it.
///
/// Params：
/// - `path` (`String`)：录制文件路径 / Recording file path
/// - `state` (`State<'_, DesktopState>`)：桌面端全局状态 / Desktop global state
#[tauri::command]
pub async fn delete_recording(
	path: String,
	state: State<'_, DesktopState>,
) -> CmdResult<serde_json::Value> {
	let recorder = Arc::clone(&state.recorder);
	let app_state = Arc::clone(&state.app_state);
	let path_clone = path.clone();

	let outcome = tokio::task::spawn_blocking(move || {
		stripchat_recorder_lib::recording::service::delete_recording_inner(
			&path_clone,
			&recorder,
			&app_state,
		)
	})
	.await
	.map_err(|e| e.to_string())?
	.map_err(map_err)?;

	// 与 Server 路由一致：只有本次请求实际删除时才广播，已被其他请求删除时不重复广播；
	// 两种结果都返回成功
	// Same as the Server route: broadcast only when this request actually deleted it, not
	// again when another request already did; both outcomes return success
	if outcome == stripchat_recorder_lib::recording::service::DeleteOutcome::Deleted {
		state
			.emitter
			.emit("recording-deleted", &serde_json::json!({ "path": path }));
	}
	Ok(serde_json::json!({ "ok": true }))
}
