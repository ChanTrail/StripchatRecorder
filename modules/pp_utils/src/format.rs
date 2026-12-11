//! 文本格式化与录制文件名解析 / Text formatting and recording-name parsing
//!
//! 提供时长、字节数、传输速度的人类可读格式化，以及从录制文件名 stem 解析
//! 主播名和时间戳。
//! Provides human-readable formatting for durations, byte counts and transfer
//! speeds, plus parsing of streamer names and timestamps from recording filename stems.

/// 将秒数格式化为 `HH:MM:SS` 格式的时长字符串。
/// Format seconds as a duration string in `HH:MM:SS` format.
pub fn format_duration(secs: f64) -> String {
	let s = secs as u64;
	format!("{:02}:{:02}:{:02}", s / 3600, (s % 3600) / 60, s % 60)
}

/// 将字节数格式化为人类可读的大小字符串（如 "1.23 GB"）。
/// Format bytes as a human-readable size string (e.g. "1.23 GB").
pub fn format_bytes(bytes: u64) -> String {
	const UNITS: &[&str] = &["B", "KB", "MB", "GB", "TB"];
	let mut val = bytes as f64;
	let mut i = 0;
	while val >= 1024.0 && i < UNITS.len() - 1 {
		val /= 1024.0;
		i += 1;
	}
	format!("{:.2} {}", val, UNITS[i])
}

/// 将每秒字节数格式化为带上传箭头的速度字符串（如 "↑ 1.5 MB/s"）。
/// Format bytes per second as an upload speed string (e.g. "↑ 1.5 MB/s").
pub fn format_speed(bytes_per_sec: f64) -> String {
	if bytes_per_sec >= 1024.0 * 1024.0 {
		format!("↑ {:.1} MB/s", bytes_per_sec / (1024.0 * 1024.0))
	} else if bytes_per_sec >= 1024.0 {
		format!("↑ {:.1} KB/s", bytes_per_sec / 1024.0)
	} else {
		format!("↑ {:.0} B/s", bytes_per_sec)
	}
}

/// 从录制文件名的 stem 中解析主播名和录制时间戳。
/// 文件名格式为 `{model_name}_{YYYYMMDD}_{HHmmss}`。
///
/// Parse the model name and recording timestamp from a recording filename stem.
/// Filename format: `{model_name}_{YYYYMMDD}_{HHmmss}`
///
/// # 返回值 / Returns
/// `(model_name, timestamp_str)` 元组，解析失败时 timestamp 为空字符串。
/// Tuple of `(model_name, timestamp_str)`, timestamp is empty string on parse failure.
pub fn parse_stem(stem: &str) -> (String, String) {
	let parts: Vec<&str> = stem.split('_').collect();
	if parts.len() >= 3 {
		let date = parts[parts.len() - 2];
		let time = parts[parts.len() - 1];
		// 验证日期（8位数字）和时间（6位数字）格式
		// Validate date (8 digits) and time (6 digits) format
		if date.len() == 8
			&& date.chars().all(|c| c.is_ascii_digit())
			&& time.len() == 6
			&& time.chars().all(|c| c.is_ascii_digit())
		{
			let model = parts[..parts.len() - 2].join("_");
			let ts = format!(
				"{}-{}-{} {}:{}:{}",
				&date[..4],
				&date[4..6],
				&date[6..8],
				&time[..2],
				&time[2..4],
				&time[4..6]
			);
			return (model, ts);
		}
	}
	(stem.to_string(), String::new())
}
