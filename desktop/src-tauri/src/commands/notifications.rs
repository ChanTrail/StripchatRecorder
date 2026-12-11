//! 通知命令 / Notification commands
//!
//! 读取通知列表与数量，以及标记通知已读（空 ids = 全部清除）。
//! 语义对应 server 模式下的 `routes::notifications` HTTP 路由。
//!
//! Reads the notification list and count, and marks notifications as read
//! (empty ids = clear all). Semantics mirror the `routes::notifications` HTTP
//! routes in server mode.

use super::CmdResult;
use crate::state::DesktopState;
use tauri::State;

/// 获取通知列表及其数量（`unread_count`）。
///
/// Get the notification list together with its count (`unread_count`).
///
/// Params：
/// - `state` (`State<'_, DesktopState>`)：桌面端全局状态 / Desktop global state
#[tauri::command]
pub async fn get_notifications(state: State<'_, DesktopState>) -> CmdResult<serde_json::Value> {
	let notifications = state.app_state.notification_store.list();
	let unread = notifications.len();
	Ok(serde_json::json!({
		"notifications": serde_json::to_value(notifications).unwrap(),
		"unread_count": unread,
	}))
}

/// 标记指定通知（或全部）为已读。空 ids = 全部清除，与 backend
/// `routes::notifications::mark_notifications_read` 的分支逻辑保持一致——
/// `NotificationStore::mark_read(&[])` 对空切片是空操作（保留所有元素），
/// 必须显式调用 `clear_all()` 才能真正清空。
///
/// Mark specified (or all) notifications as read. Empty ids = clear all, matching
/// the branch logic in backend's `routes::notifications::mark_notifications_read` —
/// `NotificationStore::mark_read(&[])` is a no-op on an empty slice (keeps everything),
/// so `clear_all()` must be called explicitly to actually clear.
///
/// Params：
/// - `ids` (`Vec<u64>`)：要标记为已读的通知 ID，空 = 全部清除 /
///   Notification IDs to mark as read; empty = clear all
/// - `state` (`State<'_, DesktopState>`)：桌面端全局状态 / Desktop global state
#[tauri::command]
pub async fn mark_notifications_read(
	ids: Vec<u64>,
	state: State<'_, DesktopState>,
) -> CmdResult<serde_json::Value> {
	if ids.is_empty() {
		state.app_state.notification_store.clear_all();
	} else {
		state.app_state.notification_store.mark_read(&ids);
	}
	Ok(serde_json::json!({ "ok": true }))
}
