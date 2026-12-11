//! 后处理流水线配置命令 / Post-processing pipeline config commands
//!
//! 读取与保存后处理流水线配置；保存后推送 `pipeline-updated` 事件。
//! 语义对应 server 模式下的流水线 HTTP 路由。
//!
//! Reads and saves the post-processing pipeline config; saving emits
//! `pipeline-updated`. Semantics mirror the pipeline HTTP routes in server mode.

use super::{CmdResult, map_err};
use crate::state::DesktopState;
use tauri::State;

use stripchat_recorder_lib::{core::emitter::EmitterExt, postprocess::pipeline::PipelineConfig};

/// 获取后处理流水线配置 / Get the post-processing pipeline config
///
/// Params：
/// - `state` (`State<'_, DesktopState>`)：桌面端全局状态 / Desktop global state
#[tauri::command]
pub async fn get_pipeline(state: State<'_, DesktopState>) -> CmdResult<PipelineConfig> {
	Ok(state.app_state.get_pipeline())
}

/// 保存后处理流水线配置，并推送 `pipeline-updated` 事件。
///
/// Save the post-processing pipeline config and emit `pipeline-updated`.
///
/// Params：
/// - `pipeline` (`PipelineConfig`)：新的流水线配置 / The new pipeline config
/// - `state` (`State<'_, DesktopState>`)：桌面端全局状态 / Desktop global state
#[tauri::command]
pub async fn save_pipeline(
	pipeline: PipelineConfig,
	state: State<'_, DesktopState>,
) -> CmdResult<serde_json::Value> {
	state.app_state.update_pipeline(pipeline).map_err(map_err)?;
	state
		.emitter
		.emit("pipeline-updated", &state.app_state.get_pipeline());
	Ok(serde_json::json!({ "ok": true }))
}
