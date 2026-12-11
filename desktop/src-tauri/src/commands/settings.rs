//! 设置命令 / Settings commands
//!
//! 读取与保存应用设置；保存时同步处理语言切换（重新加载日志翻译）并推送
//! `settings-updated` 事件。语义对应 server 模式下的设置 HTTP 路由。
//!
//! Reads and saves the application settings; saving also handles language
//! switches (reloading log translations) and emits `settings-updated`.
//! Semantics mirror the settings HTTP routes in server mode.

use super::{CmdResult, map_err};
use crate::state::DesktopState;
use tauri::State;

use stripchat_recorder_lib::{config::app_state::Settings, core::emitter::EmitterExt};

/// 获取当前设置 / Get the current settings
///
/// Params：
/// - `state` (`State<'_, DesktopState>`)：桌面端全局状态 / Desktop global state
#[tauri::command]
pub async fn get_settings(state: State<'_, DesktopState>) -> CmdResult<Settings> {
	Ok(state.app_state.get_settings())
}

/// 保存设置：语言变化时重新加载日志翻译，并推送 `settings-updated` 事件。
///
/// Save settings: reloads log translations when the language changes and
/// emits `settings-updated`.
///
/// Params：
/// - `new_settings` (`Settings`)：新的完整设置 / The new full settings
/// - `state` (`State<'_, DesktopState>`)：桌面端全局状态 / Desktop global state
#[tauri::command]
pub async fn save_settings_cmd(
	new_settings: Settings,
	state: State<'_, DesktopState>,
) -> CmdResult<serde_json::Value> {
	// 与 Server 路由一致：语言变化时重新加载日志翻译
	// Same as the Server route: reload log translations when the language changes
	let old_lang = state.app_state.get_settings().language;
	let new_lang = new_settings.language.clone();
	state
		.app_state
		.update_settings(new_settings)
		.map_err(map_err)?;
	if old_lang != new_lang {
		stripchat_recorder_lib::locale::manager::load_log_translations(&new_lang);
	}
	state
		.emitter
		.emit("settings-updated", &state.app_state.get_settings());
	Ok(serde_json::json!({ "ok": true }))
}
