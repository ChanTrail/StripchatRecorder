//! 后台定时任务调度器 / Background Scheduled Task Launchers
//!
//! 该模块汇总了所有需要**周期性运行**或**常驻后台**的任务启动逻辑与其具体实现，
//! 包括主播状态轮询、Mouflon 密钥同步、孤立 meta 文件清理、输出目录维护和
//! FFmpeg 自动更新。
//! `config::app_state` 只负责配置数据结构与持久化，不包含任何定时/周期性逻辑。
//!
//! This module collects all **periodic** or **always-on background** task launchers
//! and their implementations, including streamer status polling, Mouflon key sync,
//! orphaned meta file cleanup, output directory maintenance, and FFmpeg auto-update.
//! `config::app_state` is limited to config data structures and persistence; it contains
//! no scheduled/periodic logic.
//!
//! ## 子模块划分 / Submodule layout
//!
//! 本文件只保留统一组装入口 [`start_all`] 与公共再导出；各任务的具体实现按职责
//! 拆分到以下子模块，外部 API 路径保持 `server::scheduler::*` 不变：
//!
//! This file keeps only the unified assembly entry [`start_all`] and public re-exports;
//! concrete task implementations are split by responsibility into the submodules below,
//! while external API paths remain `server::scheduler::*` unchanged:
//!
//! - `monitor`：主播状态监控轮询 / streamer status monitoring poll loop
//! - `mouflon_sync`：Mouflon Keys 自动同步 / Mouflon Keys auto-sync
//! - `meta_cleanup`：孤立 meta 文件清理 / orphaned meta file cleanup
//! - `output_dir_maintenance`：输出目录维护 / output-directory maintenance
//! - `update_check`：版本更新检查 / version update check
//! - `pp_load_monitor`：后处理并发度负载自适应 / post-processing load-adaptive concurrency
//! - `ffmpeg_update`：FFmpeg 自动更新 / FFmpeg auto-update
//! - `schedule_refresh`：CGF schedule 定时刷新 / CGF schedule periodic refresh
//! - `time`：调度器共享的时间计算辅助 / shared time calculation helper

use crate::config::app_state::AppState;
use crate::core::emitter::Emitter;
use crate::platform::monitor::StatusMonitor;
use std::sync::Arc;

// ─── 子模块 / Submodules ─────────────────────────────────────────────────────

/// FFmpeg 自动更新 / FFmpeg auto-update
mod ffmpeg_update;
/// 孤立 meta 文件清理 / Orphaned meta file cleanup
mod meta_cleanup;
/// 主播状态监控轮询 / Streamer status monitoring poll loop
mod monitor;
/// Mouflon Keys 自动同步 / Mouflon Keys auto-sync
mod mouflon_sync;
/// 输出目录维护 / Output-directory maintenance
mod output_dir_maintenance;
/// 后处理并发度负载自适应 / Post-processing load-adaptive concurrency
mod pp_load_monitor;
/// CGF schedule 定时刷新 / CGF schedule periodic refresh
mod schedule_refresh;
/// 调度器共享的时间计算辅助 / Shared time calculation helper
mod time;
/// 版本更新检查 / Version update check
mod update_check;

// ─── 统一再导出（外部 API 路径保持不变）───────────────────────────────────────
// ─── Unified re-exports (external API paths remain unchanged) ───────────────

pub use ffmpeg_update::start_ffmpeg_update;
pub use meta_cleanup::start_meta_cleanup;
pub use monitor::start_monitor;
pub use mouflon_sync::start_mouflon_sync;
pub use output_dir_maintenance::start_output_dir_maintenance;
pub use pp_load_monitor::start_pp_load_monitor;
pub use schedule_refresh::start_schedule_refresh;
pub use update_check::start_update_check;

/// 统一启动所有后台定时任务，Server（`run_server`）与 Desktop（`setup_app`）都调用本函数，
/// 两端的定时任务集合与首次执行时间完全一致：状态轮询、Mouflon 同步、孤立 meta 清理、
/// 输出目录维护、版本更新检查、负载自适应、CGF schedule 刷新、FFmpeg 自动更新。
/// 各任务首轮均在启动后立即执行（主流程初始化在本函数调用点前已完成，无需延迟等待）。
///
/// 需要请求 Stripchat API 的工作都集中在状态轮询里（离线预览图刷新、model_id 回填都随轮询
/// 进行），共用同一个跨轮复用的 API 客户端和同一个并发上限，不会在启动时另起一批请求。
///
/// Launch all background scheduled tasks. Both Server (`run_server`) and Desktop (`setup_app`)
/// call this, so both ends run exactly the same set of scheduled tasks with the same first-run
/// timing: status polling, Mouflon sync, orphaned meta cleanup, output-dir maintenance, version
/// update check, load-adaptive concurrency, CGF schedule refresh, FFmpeg auto-update.
/// Every task's first pass runs right at launch (main-flow init is complete
/// before this function is invoked — no warm-up delay needed).
///
/// All work that hits the Stripchat API lives in status polling (offline preview refresh and
/// model_id backfill happen as part of polling), sharing one API client reused across rounds and
/// one concurrency cap, so no separate burst of requests starts at launch.
///
/// Params：
/// - `app_state` (`Arc<AppState>`)：共享应用状态 / Shared application state
/// - `monitor` (`Arc<StatusMonitor>`)：主播状态监控器 / Streamer status monitor
/// - `emitter` (`Arc<dyn Emitter>`)：事件发射器 / Event emitter
/// - `recorder` (`Arc<crate::recording::recorder::RecorderManager>`)：录制管理器 / Recorder manager
pub fn start_all(
	app_state: Arc<AppState>,
	monitor: Arc<StatusMonitor>,
	emitter: Arc<dyn Emitter>,
	recorder: Arc<crate::recording::recorder::RecorderManager>,
) {
	start_monitor(
		Arc::clone(&app_state),
		Arc::clone(&monitor),
		Arc::clone(&emitter),
	);
	start_mouflon_sync(Arc::clone(&app_state), Arc::clone(&emitter));
	start_meta_cleanup(Arc::clone(&app_state), Arc::clone(&emitter));
	start_output_dir_maintenance(Arc::clone(&app_state), Arc::clone(&emitter), recorder);
	start_update_check(Arc::clone(&app_state), Arc::clone(&emitter));
	start_pp_load_monitor(Arc::clone(&app_state));
	start_ffmpeg_update(Arc::clone(&app_state), Arc::clone(&emitter));
	start_schedule_refresh(app_state);
}
