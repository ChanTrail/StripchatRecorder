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
pub async fn list_recordings(
	state: State<'_, DesktopState>,
) -> CmdResult<Vec<Arc<stripchat_recorder_lib::recording::service::RecordingFile>>> {
	let app_state = Arc::clone(&state.app_state);
	let recorder = Arc::clone(&state.recorder);
	let files = tokio::task::spawn_blocking(move || {
		stripchat_recorder_lib::recording::service::list_recordings_inner(&app_state, &recorder)
	})
	.await
	.map_err(|e| e.to_string())?
	.map_err(|e| e.to_string())?;
	// 直接返回结构体由 Tauri IPC 一次性序列化，避免 to_value 中间 DOM 的双重开销
	// Return the structs directly for one-pass Tauri IPC serialization, avoiding the
	// double cost of the to_value intermediate DOM
	Ok(files)
}

/// 列出正在合并（`merging`）与等待合并（`waiting`）的分片会话目录（薄壳）：
/// 核心逻辑在 lib 层 `recording::merging_info` 共享实现，与 Server 行为一致。
///
/// List merging (`merging`) and waiting-to-merge (`waiting`) segment session
/// directories (thin shell): the core logic lives in the shared lib implementation
/// `recording::merging_info` and behaves exactly as the server does.
///
/// Params：
/// - `state` (`State<'_, DesktopState>`)：桌面端全局状态 / Desktop global state
#[tauri::command]
pub async fn get_merging_dirs(state: State<'_, DesktopState>) -> CmdResult<serde_json::Value> {
	let entries = stripchat_recorder_lib::recording::merging_info::get_merging_dirs_info(
		&state.app_state,
		&state.recorder,
	);
	serde_json::to_value(entries).map_err(|e| e.to_string())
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
