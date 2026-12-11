//! FFmpeg 管理命令 / FFmpeg management commands
//!
//! 查询 FFmpeg 下载/安装进度、探测 system 与 tools 目录中的 FFmpeg 组件，
//! 以及手动触发 tools 目录的 FFmpeg 下载安装。语义对应 server 模式下的
//! `/api/ffmpeg/*` HTTP 路由。
//!
//! Queries FFmpeg download/install progress, probes the FFmpeg components on
//! the system PATH and in the tools directory, and manually triggers a
//! tools-directory FFmpeg download/install. Semantics mirror the
//! `/api/ffmpeg/*` HTTP routes in server mode.

use super::CmdResult;
use crate::state::DesktopState;
use std::sync::Arc;
use tauri::State;

/// 查询当前 FFmpeg 下载/安装进度（与 `GET /api/ffmpeg/status` 等价，
/// SSE `ffmpeg-progress` 事件断线重连后前端用本命令恢复状态）。
///
/// Query the current FFmpeg download/install progress (equivalent to
/// `GET /api/ffmpeg/status`); the frontend uses this to restore state after an
/// SSE `ffmpeg-progress` reconnect.
///
/// Params：
/// - `state` (`State<'_, DesktopState>`)：桌面端全局状态 / Desktop global state
#[tauri::command]
pub async fn get_ffmpeg_status(state: State<'_, DesktopState>) -> CmdResult<serde_json::Value> {
	let progress = stripchat_recorder_lib::ffmpeg::download::current_progress(&state.app_state);
	serde_json::to_value(progress).map_err(|e| e.to_string())
}

/// 探测 system（PATH）与 tools 目录中 ffmpeg/ffprobe/ffplay 的存在情况与
/// ffmpeg 版本（与 `GET /api/ffmpeg/locations` 等价，"FFmpeg 首选项"向导用）。
/// 探测会对找到的 ffmpeg 运行 `-version`（拉起子进程），放到 blocking 线程执行。
///
/// Probe ffmpeg/ffprobe/ffplay presence plus the ffmpeg version on the system
/// PATH and in the tools directory (equivalent to `GET /api/ffmpeg/locations`,
/// used by the FFmpeg preference wizard). The probe runs `-version` on each
/// found ffmpeg (spawns child processes), so it runs on a blocking thread.
#[tauri::command]
pub async fn get_ffmpeg_locations() -> CmdResult<serde_json::Value> {
	let locations = tokio::task::spawn_blocking(stripchat_recorder_lib::ffmpeg::ffmpeg_locations)
		.await
		.map_err(|e| e.to_string())?;
	serde_json::to_value(locations).map_err(|e| e.to_string())
}

/// 手动触发 tools 目录的 FFmpeg 下载安装（"FFmpeg 首选项"向导的"下载"
/// 按钮，等价于 `POST /api/ffmpeg/download`）。立即返回：下载在后台进行，
/// 进度经 `ffmpeg-progress` 事件广播。首选项为系统环境变量或平台不支持
/// 下载时为 no-op。
///
/// Manually trigger a tools-directory FFmpeg download/install (the FFmpeg
/// preference wizard's Download button; equivalent to
/// `POST /api/ffmpeg/download`). Returns immediately: the download runs in
/// the background with progress over the `ffmpeg-progress` event. No-op when
/// the preference is the system PATH or the platform can't download.
/// `platform`/`variant` 是可选的构建选择（平台轨 × 变体后缀），缺省自动解析。
/// `platform`/`variant` are the optional build selection (platform track ×
/// variant suffix); auto-resolved when absent.
///
/// Params：
/// - `state` (`State<'_, DesktopState>`)：桌面端全局状态 / Desktop global state
/// - `platform` (`Option<String>`)：平台轨（可选，缺省自动解析）/
///   Platform track (optional; auto-resolved when absent)
/// - `variant` (`Option<String>`)：变体后缀（可选，缺省自动解析）/
///   Variant suffix (optional; auto-resolved when absent)
#[tauri::command]
pub async fn download_ffmpeg(
	state: State<'_, DesktopState>,
	platform: Option<String>,
	variant: Option<String>,
) -> CmdResult<()> {
	stripchat_recorder_lib::ffmpeg::download::spawn_manual_install(
		Arc::clone(&state.app_state),
		Arc::clone(&state.emitter),
		stripchat_recorder_lib::ffmpeg::download::FFmpegDownloadChoice { platform, variant },
	);
	Ok(())
}
