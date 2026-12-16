//! 后处理任务命令 / Post-processing task commands
//!
//! 对单个或多个文件运行后处理流水线、取消任务以及查询后处理队列。
//! 语义对应 server 模式下的后处理 HTTP 路由。
//!
//! Running the post-processing pipeline on one or more files, cancelling
//! tasks and querying the post-processing queue. Semantics mirror the
//! post-processing HTTP routes in server mode.

use super::CmdResult;
use crate::state::DesktopState;
use std::sync::Arc;
use tauri::State;

/// 对单个文件运行后处理流水线（在后台 blocking 线程中执行）；流水线没有启用的
/// 节点时返回错误。
///
/// Run the post-processing pipeline on a single file (on a background blocking
/// thread); errors when the pipeline has no enabled node.
///
/// Params：
/// - `path` (`String`)：视频文件路径 / Video file path
/// - `state` (`State<'_, DesktopState>`)：桌面端全局状态 / Desktop global state
#[tauri::command]
pub async fn run_postprocess_cmd(
	path: String,
	state: State<'_, DesktopState>,
) -> CmdResult<serde_json::Value> {
	let pipeline = state.app_state.get_pipeline();
	if !pipeline.nodes.iter().any(|n| n.enabled) {
		return Err("后处理流水线为空".to_string());
	}
	let video_path = std::path::PathBuf::from(&path);
	let initial_path =
		stripchat_recorder_lib::postprocess::service::infer_initial_path(&video_path);
	let emitter = Arc::clone(&state.emitter);
	let app_state = Arc::clone(&state.app_state);
	tokio::task::spawn_blocking(move || {
		stripchat_recorder_lib::postprocess::service::run_postprocess_for_path(
			&initial_path,
			&video_path,
			&pipeline,
			&emitter,
			&app_state,
		);
	});
	Ok(serde_json::json!({ "ok": true }))
}

/// 对多个文件批量运行后处理流水线（每个文件各自在后台 blocking 线程中执行）；
/// 流水线没有启用的节点时返回错误。
///
/// Run the post-processing pipeline on multiple files (each on its own
/// background blocking thread); errors when the pipeline has no enabled node.
///
/// Params：
/// - `paths` (`Vec<String>`)：视频文件路径列表 / Video file paths
/// - `state` (`State<'_, DesktopState>`)：桌面端全局状态 / Desktop global state
#[tauri::command]
pub async fn run_postprocess_batch(
	paths: Vec<String>,
	state: State<'_, DesktopState>,
) -> CmdResult<serde_json::Value> {
	let pipeline = state.app_state.get_pipeline();
	if !pipeline.nodes.iter().any(|n| n.enabled) {
		return Err("后处理流水线为空".to_string());
	}
	for path in paths {
		let video_path = std::path::PathBuf::from(&path);
		let initial_path =
			stripchat_recorder_lib::postprocess::service::infer_initial_path(&video_path);
		let emitter = Arc::clone(&state.emitter);
		let app_state = Arc::clone(&state.app_state);
		let pipeline = pipeline.clone();
		tokio::task::spawn_blocking(move || {
			stripchat_recorder_lib::postprocess::service::run_postprocess_for_path(
				&initial_path,
				&video_path,
				&pipeline,
				&emitter,
				&app_state,
			);
		});
	}
	Ok(serde_json::json!({ "ok": true }))
}

/// 取消指定文件的后处理任务 / Cancel the post-processing task of a file
///
/// Params：
/// - `path` (`String`)：视频文件路径 / Video file path
/// - `state` (`State<'_, DesktopState>`)：桌面端全局状态 / Desktop global state
#[tauri::command]
pub async fn cancel_postprocess(
	path: String,
	state: State<'_, DesktopState>,
) -> CmdResult<serde_json::Value> {
	state.app_state.pp_queue.cancel(&path);
	Ok(serde_json::json!({ "ok": true }))
}

/// 获取后处理队列中的全部任务（全量 meta 扫描在 blocking 线程执行）/
/// Get all tasks in the post-processing queue (the full meta scan runs on a blocking thread)
///
/// Params：
/// - `state` (`State<'_, DesktopState>`)：桌面端全局状态 / Desktop global state
#[tauri::command]
pub async fn get_postprocess_tasks(state: State<'_, DesktopState>) -> CmdResult<serde_json::Value> {
	// get_all_tasks 同步读取解析 meta/ 目录下全部文件，大库存量+磁盘繁忙时可达秒级，
	// 不能占用 async worker / get_all_tasks synchronously reads and parses every meta
	// file under meta/ — seconds with a large library on a busy disk; keep it off async workers
	let pp_queue = std::sync::Arc::clone(&state.app_state.pp_queue);
	let tasks = tokio::task::spawn_blocking(move || pp_queue.get_all_tasks())
		.await
		.unwrap_or_default();
	Ok(serde_json::to_value(tasks).unwrap())
}
