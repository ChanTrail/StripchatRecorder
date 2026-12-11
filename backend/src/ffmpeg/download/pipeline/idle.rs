//! 自动更新的空闲等待 / Idle Waiting for Auto-Updates
//!
//! 自动更新在替换二进制前等待程序空闲（下载期间可能已有录制/模块拉起了
//! ffmpeg）：忙碌时先广播 `Idle` 进度让前端收起进行中的 toast，然后每 30 秒
//! 轮询；等待期间用户关闭自动更新则中止本次更新。首轮安装（kind=Install）
//! 不经过这里——ffmpeg 缺失时不存在使用中的进程。
//!
//! Wait for idle before an auto-update swaps binaries (a recording or module may
//! have spawned ffmpeg during the download): while busy, first broadcast an
//! `Idle` progress so the frontend dismisses its in-progress toast, then poll
//! every 30 s; aborts this round if the user disables auto-update meanwhile.
//! First installs (kind=Install) never pass through here — with ffmpeg missing,
//! nothing can be using it.

use super::super::IDLE_POLL_INTERVAL;
use super::super::progress::emit_progress;
use crate::config::app_state::AppState;
use crate::core::emitter::Emitter;
use crate::core::error::{AppError, Result};
use crate::ffmpeg::{FFmpegProgress, FFmpegStateStore};
use std::sync::Arc;

/// 自动更新在替换二进制前等待空闲（async 版本）：忙碌时先广播 `Idle` 进度让
/// 前端收起进行中的 toast，然后每 30 秒轮询；等待期间用户关闭自动更新则中止
/// 本次更新。
///
/// Wait for idle before an auto-update swaps binaries (async version): while
/// busy, first broadcast an `Idle` progress so the frontend dismisses its
/// in-progress toast, then poll every 30 s; aborts this round if the user
/// disables auto-update meanwhile.
///
/// Params：
/// - `app_state` (`&AppState`)：应用状态（空闲判定与自动更新设置读取） /
///   Application state (idle check and auto-update setting reads)
/// - `store` (`&FFmpegStateStore`)：进度状态存储 / Progress state store
/// - `emitter` (`&Arc<dyn Emitter>`)：SSE 事件广播器 / SSE event emitter
pub(super) async fn wait_for_idle(
	app_state: &AppState,
	store: &FFmpegStateStore,
	emitter: &Arc<dyn Emitter>,
) -> Result<()> {
	if crate::ffmpeg::is_idle(app_state) {
		return Ok(());
	}
	emit_progress(store, emitter, FFmpegProgress::Idle);
	loop {
		if !app_state.get_settings().ffmpeg_auto_update {
			return Err(AppError::Other(
				"FFmpeg 自动更新已关闭，本次更新取消".to_string(),
			));
		}
		if crate::ffmpeg::is_idle(app_state) {
			return Ok(());
		}
		tokio::time::sleep(IDLE_POLL_INTERVAL).await;
	}
}
