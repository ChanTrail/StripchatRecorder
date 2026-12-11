//! 孤立 meta 文件清理调度器 / Orphaned Meta File Cleanup Scheduler
//!
//! 启动后立即执行一次清理，之后每小时执行一次，并在清理到孤立文件时写入通知。
//!
//! Runs cleanup once immediately after launch and then every hour, writing a
//! notification when orphaned files are cleaned up.

use crate::config::app_state::AppState;
use crate::core::emitter::Emitter;
use crate::core::notifications::NotificationLevel;
use std::sync::Arc;

/// 启动孤立 meta 文件清理调度器（启动即执行一次，之后每小时执行）。
/// 若清理到孤立文件，写入信息通知。
///
/// Start the orphaned meta file cleanup scheduler (runs once right at launch, then every hour).
/// Pushes an info notification if orphaned files were cleaned up.
///
/// Params：
/// - `app_state` (`Arc<AppState>`)：共享应用状态（写入通知） /
///   Shared application state (writes notifications)
/// - `emitter` (`Arc<dyn Emitter>`)：事件发射器 / Event emitter
pub fn start_meta_cleanup(app_state: Arc<AppState>, emitter: Arc<dyn Emitter>) {
	tokio::spawn(async move {
		// 首轮立即执行：主流程初始化在 start_all 调用点前已完成 /
		// First pass runs immediately: main-flow init is complete before
		// start_all is invoked
		loop {
			let count =
				tokio::task::spawn_blocking(crate::recording::meta::cleanup_orphaned_meta_files)
					.await
					.unwrap_or(0);

			if count > 0 {
				use std::collections::HashMap;
				let mut args = HashMap::new();
				args.insert("count".to_string(), serde_json::json!(count));
				app_state.notification_store.emit_i18n(
					&emitter,
					NotificationLevel::Info,
					"meta_cleanup",
					format!(
						"Cleaned up {} orphaned meta file(s) whose video no longer exists.",
						count
					),
					"notifications.backend.metaCleanup",
					Some(args),
				);
			}

			tokio::time::sleep(tokio::time::Duration::from_secs(3600)).await;
		}
	});
}
