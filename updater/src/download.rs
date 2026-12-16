//! zip 包下载：`stripchat-dl` 共享引擎的 updater 侧 glue。
//! Package download: the updater-side glue of the shared `stripchat-dl` engine.
//!
//! 引擎本体（probe/分块/续传/重试/滑窗速度）在 `stripchat-dl` crate 中，
//! 与 backend 的 FFmpeg 下载共用同一实现；本模块只做三件事：
//! 1. 选定 updater 专用的续传缓存目录（固定路径——跨次更新尝试的续传
//!    正因此而成立）
//! 2. 把 [`ProgressWriter`]/[`Log`]/主进程存活监视适配为引擎的
//!    [`stripchat_dl::Events`] 回调
//! 3. 透传结局枚举
//!
//! The engine itself (probe/chunking/resume/retry/sliding-window speed) lives
//! in the `stripchat-dl` crate, shared with the backend's FFmpeg download;
//! this module only:
//! 1. Picks the updater-specific resume cache directory (a fixed path —
//!    that is exactly what makes resumability survive whole update attempts)
//! 2. Adapts [`ProgressWriter`]/[`Log`]/main-process liveness watching onto
//!    the engine's [`stripchat_dl::Events`] callbacks
//! 3. Re-exports the outcome enum

use std::path::{Path, PathBuf};

use crate::log::Log;
use crate::progress::ProgressWriter;
use crate::ulog;
use crate::wait::process_alive;

pub use stripchat_dl::Outcome as DownloadOutcome;

/// 缓存目录：固定路径（非 workspace 内）——跨次更新尝试的续传正因此而成立。
/// The cache directory: a fixed path (outside the workspace) — this is exactly
/// what makes resumability survive across whole update attempts.
fn cache_dir() -> PathBuf {
	std::env::temp_dir().join("stripchat-recorder-update-cache")
}

/// 引擎事件适配器：进度帧写 progress.json、日志行进 updater 日志、
/// 主进程死亡判定为中止信号。
/// Engine event adapter: progress frames into progress.json, log lines into
/// the updater log, main-process death as the abort signal.
struct Glue<'a> {
	/// 需要保活监视的主进程号 / Main pid to watch
	watch_pid: u32,
	/// 进度写入器 / Progress writer
	progress: &'a ProgressWriter,
	/// 日志 / Logger
	log: &'a mut Log,
}

impl stripchat_dl::Events for Glue<'_> {
	fn progress(&mut self, downloaded: u64, total: u64, speed: u64) {
		// self.log 在参数位置自动重借用，不转移所有权 /
		// self.log auto-reborrows in argument position without moving
		self.progress
			.downloading(downloaded, total, speed, self.log);
	}

	fn log(&mut self, msg: &str) {
		ulog!(self.log, "{}", msg);
	}

	fn should_abort(&mut self) -> bool {
		let alive = process_alive(self.watch_pid);
		if !alive {
			ulog!(
				self.log,
				"main process {} died mid-download — aborting",
				self.watch_pid
			);
		}
		!alive
	}
}

/// 下载 zip 包到 `dest`：多线程分块 + 断点续传。
/// Download the package zip to `dest`: multi-threaded chunking + resumability.
///
/// Params：
/// - `url` (`&str`)：下载地址 / Download URL
/// - `proxy` (`Option<&str>`)：可选代理 / Optional proxy
/// - `dest` (`&Path`)：最终 zip 输出路径（workspace 内）/
///   Final zip output path (inside the workspace)
/// - `watch_pid` (`u32`)：需要保活监视的主进程号 / Main pid to watch
/// - `sha256` (`Option<&str>`)：期望 sha256（None = 降级不校验）/
///   Expected sha256 (None = degraded, no verification)
/// - `progress` (`&ProgressWriter`)：进度写入器 / Progress writer
/// - `log` (`&mut Log`)：日志 / Logger
pub fn download_zip(
	url: &str,
	proxy: Option<&str>,
	dest: &Path,
	watch_pid: u32,
	sha256: Option<&str>,
	progress: &ProgressWriter,
	log: &mut Log,
) -> DownloadOutcome {
	let mut glue = Glue {
		watch_pid,
		progress,
		log,
	};
	stripchat_dl::download(url, proxy, dest, &cache_dir(), sha256, &mut glue)
}
