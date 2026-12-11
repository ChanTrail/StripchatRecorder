//! FFmpeg 自动更新调度器 / FFmpeg Auto-Update Scheduler
//!
//! 启动 FFmpeg 自动更新循环；每轮检查与替换逻辑由
//! `crate::ffmpeg::download::auto_update_loop` 执行。
//!
//! Starts the FFmpeg auto-update loop; per-round check and replacement logic is
//! executed by `crate::ffmpeg::download::auto_update_loop`.

use crate::config::app_state::AppState;
use crate::core::emitter::Emitter;
use std::sync::Arc;

/// 启动 FFmpeg 自动更新循环（启动 5 分钟后首轮，之后每小时一轮）。
///
/// 每轮逻辑见 `ffmpeg::download::auto_update_loop`：已选 tools 不齐时广播
/// `ffmpeg-choice-needed` 提醒用户选择构建（不自动安装）；tools 中是本程序
/// 下载的受管副本（带 ffmpeg-build.json 标记）且设置开启时，比对远端校验
/// 文件并在空闲时替换二进制。
///
/// Start the FFmpeg auto-update loop (first round 5 minutes after launch, then
/// every hour).
///
/// See `ffmpeg::download::auto_update_loop` for the per-round logic: an
/// incomplete chosen tools set broadcasts `ffmpeg-choice-needed` reminding the
/// user to pick a build (never auto-installs); when tools holds our managed
/// copy (carrying the ffmpeg-build.json marker) and the setting is on, compare
/// the remote checksum and swap binaries while idle.
///
/// Params：
/// - `app_state` (`Arc<AppState>`)：共享应用状态 / Shared application state
/// - `emitter` (`Arc<dyn Emitter>`)：事件发射器 / Event emitter
pub fn start_ffmpeg_update(app_state: Arc<AppState>, emitter: Arc<dyn Emitter>) {
	tokio::spawn(crate::ffmpeg::download::auto_update_loop(
		app_state, emitter,
	));
}
