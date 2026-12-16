//! 进度上报（workspace 内的 progress.json 原子写）。
//! Progress reporting (atomic writes to progress.json inside the workspace).
//!
//! 通道选型说明：为什么用文件而不是 stdout 管道——主程序若在下载中途崩溃，
//! 管道缓冲区（Windows 64KB）写满后 updater 会永远阻塞在 write 上形成死锁；
//! 而文件通道对读写双方的生死完全解耦。写入采用「写临时文件 + rename」的
//! 原子替换，读者（主程序，250ms 轮询）要么看到完整旧版本要么完整新版本，
//! 绝无半截 JSON。偶发的写入失败（rename 目标恰好被读者的瞬时打开占用）
//! 无害——下一 tick 自然覆盖。
//!
//! Why a file instead of a stdout pipe: if the main app crashes mid-download,
//! the pipe buffer (64KB on Windows) fills up and the updater would block on
//! write forever — a deadlock. A file channel fully decouples the lifetimes of
//! reader and writer. Writes use the write-temp-then-rename atomic replacement,
//! so the reader (the main app, polling every 250ms) sees either a complete old
//! or a complete new version, never half a JSON. Occasional write failures
//! (the rename target momentarily held open by the reader) are harmless — the
//! next tick simply overwrites.
//!
//! 契约说明：runner 副本永远复制自与主程序同一份安装，读写双方必然同版本，
//! 无需兼容性格式协商。
//! Contract note: the runner copy is always copied from the same installation
//! as the main app, so reader and writer are always the same version — no
//! compatibility negotiation needed.

use std::path::{Path, PathBuf};

use crate::log::Log;
use crate::ulog;

/// 进度文件名（workspace 根下；主程序端按同名读取）/
/// Progress file name (at the workspace root; the main app reads the same name)
pub const PROGRESS_FILE_NAME: &str = "progress.json";

/// 进度写入器：持有目标路径，逐 tick 原子覆盖 /
/// Progress writer: holds the target path, atomically overwritten each tick
pub struct ProgressWriter {
	/// 最终进度文件路径 / Final progress file path
	path: PathBuf,
	/// 原子写用的临时文件路径 / Temp file path for atomic writes
	tmp_path: PathBuf,
}

impl ProgressWriter {
	/// 在 workspace 内创建进度写入器。
	/// Create a progress writer inside the workspace.
	///
	/// Params：
	/// - `workspace` (`&Path`)：更新 workspace 目录 / Update workspace directory
	pub fn new(workspace: &Path) -> Self {
		Self {
			path: workspace.join(PROGRESS_FILE_NAME),
			tmp_path: workspace.join("progress.json.tmp"),
		}
	}

	/// 上报下载进度。
	/// Report download progress.
	///
	/// Params：
	/// - `downloaded` (`u64`)：已下载字节数 / Bytes downloaded so far
	/// - `total` (`u64`)：预期总字节数（0 = 未知，前端降级为不定态进度条）/
	///   Expected total bytes (0 = unknown — the frontend degrades to an
	///   indeterminate bar)
	/// - `log` (`&mut Log`)：日志 / Logger
	pub fn downloading(&self, downloaded: u64, total: u64, speed: u64, log: &mut Log) {
		self.write(
			&format!(
				"{{\"phase\":\"downloading\",\"downloaded\":{},\"total\":{},\"speed\":{}}}",
				downloaded, total, speed
			),
			log,
		);
	}

	/// 上报"解压中"。`extracted`/`total` 为未压缩字节数 /
	/// Report "extracting"; `extracted`/`total` are uncompressed byte counts
	pub fn extracting(&self, extracted: u64, total: u64, log: &mut Log) {
		self.write(
			&format!(
				"{{\"phase\":\"extracting\",\"extracted\":{},\"total\":{}}}",
				extracted, total
			),
			log,
		);
	}

	/// 上报「就绪」——下载与解压全部完成，等待主程序退出交接 /
	/// Report "ready" — download and extraction complete, waiting for the
	/// main app to exit for the handover
	pub fn ready(&self, log: &mut Log) {
		self.write("{\"phase\":\"ready\"}", log);
	}

	/// 上报失败。`message` 会展示给用户，需转义 JSON 特殊字符。
	/// Report failure. `message` is shown to the user, so JSON special
	/// characters must be escaped.
	///
	/// Params：
	/// - `message` (`&str`)：错误说明 / Error description
	/// - `log` (`&mut Log`)：日志 / Logger
	pub fn error(&self, message: &str, log: &mut Log) {
		self.write(
			&format!(
				"{{\"phase\":\"error\",\"message\":\"{}\"}}",
				json_escape(message)
			),
			log,
		);
	}

	/// 原子写入：写 .tmp 后 rename 覆盖。失败仅记日志——进度上报是尽力而为
	/// 的可观测性，绝不应成为更新本身的失败源。
	/// Atomic write: write .tmp then rename over. Failures are only logged —
	/// progress reporting is best-effort observability and must never become
	/// a failure source of the update itself.
	///
	/// Params：
	/// - `json` (`&str`)：完整 JSON 文本 / Complete JSON text
	/// - `log` (`&mut Log`)：日志 / Logger
	fn write(&self, json: &str, log: &mut Log) {
		if let Err(e) = std::fs::write(&self.tmp_path, json) {
			ulog!(log, "WARN: progress write failed: {}", e);
			return;
		}
		if let Err(e) = std::fs::rename(&self.tmp_path, &self.path) {
			ulog!(log, "WARN: progress rename failed: {}", e);
		}
	}
}

/// 最小 JSON 字符串转义（引号、反斜杠、控制字符）/
/// Minimal JSON string escaping (quotes, backslashes, control characters)
///
/// Params：
/// - `s` (`&str`)：原始字符串 / Raw string
fn json_escape(s: &str) -> String {
	let mut out = String::with_capacity(s.len() + 8);
	for c in s.chars() {
		match c {
			'"' => out.push_str("\\\""),
			'\\' => out.push_str("\\\\"),
			'\n' => out.push_str("\\n"),
			'\r' => out.push_str("\\r"),
			'\t' => out.push_str("\\t"),
			c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
			c => out.push(c),
		}
	}
	out
}
