//! 输出目录维护调度器 / Output-Directory Maintenance Scheduler
//!
//! 统一承担启动时与周期性的输出目录维护入口，实际扫描与修复逻辑由
//! `crate::recording::meta::schedule_meta_version_check` 执行。
//!
//! Provides the unified startup and periodic output-directory maintenance entry;
//! the actual scan and repair logic is executed by
//! `crate::recording::meta::schedule_meta_version_check`.

use crate::config::app_state::AppState;
use crate::core::emitter::Emitter;
use std::sync::Arc;

/// 启动输出目录维护调度器（启动即执行一次，之后每 5 分钟执行）。
///
/// 这是程序启动时和周期性维护共用的唯一入口：清理空目录、
/// 重建缺失/损坏的 meta（含 segment_merge 自定义输出目录）、对因进程重启而遗留的
/// 陈旧 pp_waiting/pp_running 录制（含未合并的 session_dir）以及遗漏的后处理任务重新触发。
/// 程序启动时不再需要单独执行一遍——启动即执行的第一遍已覆盖启动时检查的需求。
/// 维护单实例运行（上一次未结束时跳过本次）；触发的后处理在后台执行，不阻塞维护流程。
///
/// 本任务同时承担旧版 meta 的一次性迁移（扁平布局 → 按主播子目录、截断文件名修正）。
/// 迁移是同步文件 IO（大库存量下需读取全部 meta），放在启动关键路径上会推迟
/// HTTP 监听/主窗口显示，因此在本后台任务链的最前端执行：同一任务链内"迁移 → 首扫"
/// 的顺序天然得到保证，同时不再阻塞启动。其余在迁移完成前就可能读取 meta 的组件
/// （孤立 meta 清理、录制列表 API）经分析均为良性并发：孤立清理只删除 `video_path`
/// 已不存在的 meta（判断与 meta 存放位置无关），录制列表的枚举本就兼容旧版扁平文件。
///
/// Start the output-directory maintenance scheduler (runs once right at launch, then every 5 minutes).
/// It is the single entry shared by startup and periodic maintenance: remove empty dirs, rebuild
/// missing/corrupt meta, and re-trigger stale or missed post-processing (including unmerged
/// session_dirs). Maintenance is single-instance (a run is skipped while the previous one is
/// still in progress); triggered post-processing runs in the background without blocking it.
///
/// This task also carries the one-shot migration of legacy meta files (flat layout →
/// per-streamer subdirectories, truncated file-name fixes). Migration is synchronous file
/// IO (reading every meta with a large library) and would delay the HTTP listener / main
/// window if it ran on the startup critical path, so it executes at the front of this
/// background task chain instead: the "migrate → first scan" ordering is inherently
/// guaranteed within the chain, while startup is no longer blocked. Components that may
/// read metas before the migration finishes (orphaned-meta cleanup, the recording list
/// API) are benign by analysis: the orphan cleanup only deletes metas whose `video_path`
/// no longer exists (a decision independent of where the meta is stored), and the
/// recording list enumeration is already tolerant of legacy flat files.
///
/// Params：
/// - `app_state` (`Arc<AppState>`)：共享应用状态 / Shared application state
/// - `emitter` (`Arc<dyn Emitter>`)：事件发射器 / Event emitter
/// - `recorder` (`Arc<crate::recording::recorder::RecorderManager>`)：录制管理器 / Recorder manager
pub fn start_output_dir_maintenance(
	app_state: Arc<AppState>,
	emitter: Arc<dyn Emitter>,
	recorder: Arc<crate::recording::recorder::RecorderManager>,
) {
	tokio::spawn(async move {
		// 先在本任务链最前端执行一次性 meta 迁移（同步文件 IO 放入 spawn_blocking，
		// 不占用 runtime worker），完成后再进入首次扫描——顺序约束"迁移必须先于
		// 首次扫描"由同一任务链内的执行顺序天然保证。
		// Run the one-shot meta migrations first at the front of this task chain
		// (synchronous file IO inside spawn_blocking, off the runtime workers), then
		// proceed to the first scan — the "migrations must precede the first scan"
		// ordering constraint is inherently guaranteed by the chain's execution order.
		let migration_state = Arc::clone(&app_state);
		let migration_emitter = Arc::clone(&emitter);
		let _ = tokio::task::spawn_blocking(move || {
			run_legacy_meta_migrations(&migration_state, &migration_emitter);
		})
		.await;

		// 首轮立即执行：主流程初始化在 start_all 调用点前已完成 /
		// First pass runs immediately: main-flow init is complete before
		// start_all is invoked
		crate::recording::meta::schedule_meta_version_check(app_state, emitter, recorder, 300)
			.await;
	});
}

/// 执行全部旧版 meta 一次性迁移：扁平布局迁移（发通知）与截断文件名修正（仅日志）。
///
/// 同步文件 IO，调用方须在 `spawn_blocking` 中执行。迁移之间相互独立，顺序执行即可；
/// 两个迁移函数本身幂等，且截断迁移完成后会写入标记文件跳过之后的启动。
///
/// Run every legacy one-shot meta migration: the flat-layout migration (with a
/// notification) and the truncated file-name fix (logs only).
///
/// Synchronous file IO — callers must run this inside `spawn_blocking`. The migrations
/// are independent of each other and run sequentially; both are idempotent, and the
/// truncated-stem migration writes a completion marker that skips later startups.
///
/// Params：
/// - `app_state` (`&Arc<AppState>`)：共享应用状态（写入通知） /
///   Shared application state (writes notifications)
/// - `emitter` (`&Arc<dyn Emitter>`)：事件发射器 / Event emitter
fn run_legacy_meta_migrations(app_state: &Arc<AppState>, emitter: &Arc<dyn Emitter>) {
	// 扁平 meta → 按主播子目录 / Flat meta files → per-streamer subdirectories
	let count = crate::recording::meta::migrate_flat_meta_files();
	if count > 0 {
		use std::collections::HashMap;
		let mut args = HashMap::new();
		args.insert("count".to_string(), serde_json::json!(count));
		app_state.notification_store.emit_i18n(
			emitter.as_ref(),
			crate::core::notifications::NotificationLevel::Info,
			"startup",
			format!(
				"Migrated {} legacy meta file(s) to per-streamer subdirectory layout.",
				count
			),
			"notifications.backend.metaMigrated",
			Some(args),
		);
	}
	// 修正旧 stem 规则截断文件名的 meta（含 '.' 用户名，B16），只记日志不发通知
	// Fix meta files whose names were truncated by the old stem rule (usernames with '.',
	// B16); logs only, no notification
	crate::recording::meta::migrate_truncated_stem_meta_files();
}
