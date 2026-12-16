//! 简易追加式文件日志。
//! Simple append-only file logging.
//!
//! updater 以 windows 子系统运行（无控制台），日志文件是唯一诊断来源。
//! The updater runs with the windows subsystem (no console), so the log file
//! is the only diagnostic source.

use std::fmt::Arguments;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;

/// 追加式日志写入器，初始化失败时优雅降级为静默（更新流程不应因日志失败而中止）/
/// Append-only log writer; degrades to silent no-op when the file can't be opened
/// (the update flow must never abort because of a logging failure)
pub struct Log {
	file: Option<std::fs::File>,
}

impl Log {
	/// 打开（或创建）日志文件。
	/// Open (or create) the log file.
	///
	/// Params：
	/// - `path` (`&Path`)：日志文件路径 / Log file path
	pub fn open(path: &Path) -> Self {
		let file = OpenOptions::new().create(true).append(true).open(path).ok();
		let mut log = Log { file };
		log.line("───────────────────────────");
		log
	}

	/// 写入一行（自动附加毫秒级时间戳）/
	/// Write one line with a millisecond timestamp prefix
	///
	/// Params：
	/// - `msg` (`Arguments<'_>)`：格式化参数 / Format arguments
	pub fn write_fmt(&mut self, msg: Arguments<'_>) {
		if let Some(f) = self.file.as_mut() {
			let _ = writeln!(f, "[{}] {}", timestamp(), msg);
		}
	}

	/// 写入一行纯文本 /
	/// Write one plain-text line
	///
	/// Params：
	/// - `msg` (`&str`)：文本 / Text
	pub fn line(&mut self, msg: &str) {
		self.write_fmt(format_args!("{}", msg));
	}
}

/// 便于调用的宏：log!(log, "text {}", x) /
/// Convenience macro: `log!(log, "text {}", x)`
#[macro_export]
macro_rules! ulog {
	($log:expr, $($arg:tt)*) => {
		$log.write_fmt(format_args!($($arg)*))
	};
}

/// 生成 `YYYY-MM-DD HH:MM:SS.mmm` 形式的本地时间戳（手写，避免 chrono 依赖）/
/// Render a local `YYYY-MM-DD HH:MM:SS.mmm` timestamp (hand-rolled; no chrono dep)
fn timestamp() -> String {
	use std::time::{SystemTime, UNIX_EPOCH};
	let now = SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.unwrap_or_default();
	let secs = now.as_secs();
	let ms = now.subsec_millis();
	// UTC 即可——诊断日志不需要本地时区换算（省掉 tz 依赖与跨平台麻烦）/
	// UTC is fine — diagnostic logs don't need local-time conversion
	let (y, mo, d, h, mi, s) = unix_to_utc(secs);
	format!(
		"{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}Z",
		y, mo, d, h, mi, s, ms
	)
}

/// 将 unix 秒转换为 UTC 年月日时分秒（民用日历算法）/
/// Convert unix seconds to UTC civil date/time components
///
/// Params：
/// - `secs` (`u64`)：unix 时间戳秒数 / Unix timestamp in seconds
fn unix_to_utc(secs: u64) -> (u64, u64, u64, u64, u64, u64) {
	let days = secs / 86400;
	let rem = secs % 86400;
	let (h, mi, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
	// Howard Hinnant 的 civil_from_days 算法 / Howard Hinnant's civil_from_days
	let z = days as i64 + 719468;
	let era = if z >= 0 { z } else { z - 146096 } / 146097;
	let doe = (z - era * 146097) as u64;
	let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
	let y = yoe as i64 + era * 400;
	let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
	let mp = (5 * doy + 2) / 153;
	let d = doy - (153 * mp + 2) / 5 + 1;
	let m = if mp < 10 { mp + 3 } else { mp - 9 };
	let y = if m <= 2 { y + 1 } else { y };
	(y as u64, m, d, h, mi, s)
}
