//! Mouflon 密钥命令 / Mouflon key commands
//!
//! Mouflon 密钥存储的查询、增删，以及从 Worker 同步；变更后推送
//! `mouflon-keys-updated` 事件。语义对应 server 模式下的 Mouflon 密钥 HTTP 路由。
//!
//! Listing, adding and removing entries in the Mouflon key store, plus syncing
//! from the Worker; changes emit `mouflon-keys-updated`. Semantics mirror the
//! Mouflon key HTTP routes in server mode.

use super::{CmdResult, map_err};
use crate::state::DesktopState;
use tauri::State;

use stripchat_recorder_lib::core::emitter::EmitterExt;

/// 列出 Mouflon 密钥存储 / List the Mouflon key store
///
/// Params：
/// - `state` (`State<'_, DesktopState>`)：桌面端全局状态 / Desktop global state
#[tauri::command]
pub async fn list_mouflon_keys(state: State<'_, DesktopState>) -> CmdResult<serde_json::Value> {
	Ok(serde_json::to_value(state.app_state.get_mouflon_keys_store()).unwrap())
}

/// 添加 Mouflon 密钥，并推送 `mouflon-keys-updated` 事件。
///
/// Add a Mouflon key and emit `mouflon-keys-updated`.
///
/// Params：
/// - `pkey` (`String`)：密钥标识 pkey / The pkey identifier
/// - `pdkey` (`Option<String>`)：对应的 pdkey（可选）/ Matching pdkey (optional)
/// - `keystream` (`Option<String>`)：对应的 keystream（可选）/ Matching keystream (optional)
/// - `state` (`State<'_, DesktopState>`)：桌面端全局状态 / Desktop global state
#[tauri::command]
pub async fn add_mouflon_key(
	pkey: String,
	pdkey: Option<String>,
	keystream: Option<String>,
	state: State<'_, DesktopState>,
) -> CmdResult<serde_json::Value> {
	state
		.app_state
		.add_mouflon_key(&pkey, pdkey.as_deref(), keystream.as_deref())
		.map_err(map_err)?;
	state.emitter.emit(
		"mouflon-keys-updated",
		&state.app_state.get_mouflon_keys_store(),
	);
	Ok(serde_json::json!({ "ok": true }))
}

/// 删除指定 pkey 的 Mouflon 密钥，并推送 `mouflon-keys-updated` 事件。
///
/// Remove the Mouflon key with the given pkey and emit `mouflon-keys-updated`.
///
/// Params：
/// - `pkey` (`String`)：要删除的密钥标识 pkey / The pkey identifier to remove
/// - `state` (`State<'_, DesktopState>`)：桌面端全局状态 / Desktop global state
#[tauri::command]
pub async fn remove_mouflon_key(
	pkey: String,
	state: State<'_, DesktopState>,
) -> CmdResult<serde_json::Value> {
	state.app_state.remove_mouflon_key(&pkey).map_err(map_err)?;
	state.emitter.emit(
		"mouflon-keys-updated",
		&state.app_state.get_mouflon_keys_store(),
	);
	Ok(serde_json::json!({ "ok": true }))
}

/// 从设置中配置的 Worker（`mouflon_sync_url`）同步 Mouflon 密钥；有更新时推送
/// `mouflon-keys-updated` 事件，返回是否有更新。
///
/// Sync Mouflon keys from the Worker configured in settings
/// (`mouflon_sync_url`); emits `mouflon-keys-updated` when anything changed
/// and returns whether it did.
///
/// Params：
/// - `state` (`State<'_, DesktopState>`)：桌面端全局状态 / Desktop global state
#[tauri::command]
pub async fn sync_mouflon_keys(state: State<'_, DesktopState>) -> CmdResult<serde_json::Value> {
	let settings = state.app_state.get_settings();
	let url = settings
		.mouflon_sync_url
		.as_deref()
		.filter(|u| !u.is_empty())
		.ok_or("未配置 mouflon_sync_url")?
		.to_string();
	let token = settings.mouflon_sync_token.clone();
	let updated = state
		.app_state
		.sync_mouflon_keys_from_worker(&url, token.as_deref())
		.await
		.map_err(map_err)?;
	if updated {
		state.emitter.emit(
			"mouflon-keys-updated",
			&state.app_state.get_mouflon_keys_store(),
		);
	}
	Ok(serde_json::json!({ "updated": updated }))
}
