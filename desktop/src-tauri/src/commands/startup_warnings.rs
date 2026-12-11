//! 启动警告命令（兼容保留）/ Startup warning commands (kept for compatibility)
//!
//! 新架构中启动警告已改由 `maintain_output_dir` 与 `notification_store` 处理，
//! 这里的两个命令仅为保持前端调用兼容：查询始终返回空列表，移除始终成功。
//!
//! In the new architecture startup warnings are handled by
//! `maintain_output_dir` and `notification_store`; the two commands here only
//! keep frontend calls compatible: the query always returns empty lists and
//! the removal always succeeds.

use super::CmdResult;
use crate::state::DesktopState;
use tauri::State;

/// 获取启动警告（兼容保留：始终返回空的 `missing_streamers` 与 `missing_pp_results`）。
///
/// Get startup warnings (kept for compatibility: always returns empty
/// `missing_streamers` and `missing_pp_results`).
///
/// Params：
/// - `_state` (`State<'_, DesktopState>`)：桌面端全局状态（未使用）/
///   Desktop global state (unused)
#[tauri::command]
pub async fn get_startup_warnings(_state: State<'_, DesktopState>) -> CmdResult<serde_json::Value> {
	// 新架构中启动警告已通过 maintain_output_dir 和 notification_store 处理
	// In the new architecture, startup warnings are handled via maintain_output_dir and notification_store
	Ok(serde_json::json!({
		"missing_streamers": [],
		"missing_pp_results": [],
	}))
}

/// 移除缺失的后处理结果（兼容保留：空操作，始终返回成功）。
///
/// Remove missing post-processing results (kept for compatibility: a no-op
/// that always succeeds).
///
/// Params：
/// - `_paths` (`Vec<String>`)：待移除的结果路径（未使用）/ Result paths to remove (unused)
/// - `_state` (`State<'_, DesktopState>`)：桌面端全局状态（未使用）/
///   Desktop global state (unused)
#[tauri::command]
pub async fn remove_missing_pp_results(
	_paths: Vec<String>,
	_state: State<'_, DesktopState>,
) -> CmdResult<serde_json::Value> {
	Ok(serde_json::json!({ "ok": true }))
}
