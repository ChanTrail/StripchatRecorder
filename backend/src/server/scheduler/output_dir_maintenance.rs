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
/// Start the output-directory maintenance scheduler (runs once right at launch, then every 5 minutes).
/// It is the single entry shared by startup and periodic maintenance: remove empty dirs, rebuild
/// missing/corrupt meta, and re-trigger stale or missed post-processing (including unmerged
/// session_dirs). Maintenance is single-instance (a run is skipped while the previous one is
/// still in progress); triggered post-processing runs in the background without blocking it.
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
		// 首轮立即执行：主流程初始化在 start_all 调用点前已完成 /
		// First pass runs immediately: main-flow init is complete before
		// start_all is invoked
		crate::recording::meta::schedule_meta_version_check(app_state, emitter, recorder, 300)
			.await;
	});
}
