//! ffprobe 视频探测 / ffprobe video probing
//!
//! 通过 ffprobe 读取视频文件的时长与分辨率；探测期间持有 ffmpeg 使用中守卫，
//! 阻止自动更新替换二进制。
//!
//! Reads a video file's duration and resolution via ffprobe, holding the ffmpeg
//! in-use guard during probing so auto-update won't swap the binary.

use crate::core::no_window::NoWindowExt;
use std::process::{Command, Stdio};

/// 使用 ffprobe 获取视频文件的时长（秒）。
/// Get the duration of a video file in seconds using ffprobe.
///
/// Params：
/// - `path` (`&std::path::Path`)：待探测的视频文件路径 / Path of the video file to probe
pub fn get_video_duration(path: &std::path::Path) -> Option<u64> {
	let _ffmpeg_guard = crate::ffmpeg::in_use();
	let output = Command::new(crate::ffmpeg::ffprobe_program())
		.args([
			"-v",
			"error",
			"-show_entries",
			"format=duration",
			"-of",
			"default=noprint_wrappers=1:nokey=1",
		])
		.arg(path)
		.stdout(Stdio::piped())
		.stderr(Stdio::null())
		.no_window()
		.output()
		.ok()?;

	let s = String::from_utf8_lossy(&output.stdout);
	s.trim().parse::<f64>().ok().map(|d| d as u64)
}

/// 使用 ffprobe 获取视频文件的分辨率（如 "1920x1080"）。
/// Get the resolution of a video file (e.g. "1920x1080") using ffprobe.
///
/// Params：
/// - `path` (`&std::path::Path`)：待探测的视频文件路径 / Path of the video file to probe
pub fn get_video_resolution(path: &std::path::Path) -> Option<String> {
	let _ffmpeg_guard = crate::ffmpeg::in_use();
	let output = Command::new(crate::ffmpeg::ffprobe_program())
		.args([
			"-v",
			"error",
			"-select_streams",
			"v:0",
			"-show_entries",
			"stream=width,height",
			"-of",
			"csv=s=x:p=0",
		])
		.arg(path)
		.stdout(Stdio::piped())
		.stderr(Stdio::null())
		.no_window()
		.output()
		.ok()?;

	let s = String::from_utf8_lossy(&output.stdout);
	let trimmed = s.trim();
	// 格式为 "WxH"，过滤无效值（含 0 的结果） / Format is "WxH"; filter out invalid results (containing 0)
	if trimmed.is_empty() || trimmed == "x" || trimmed.starts_with('x') || trimmed.ends_with('x') {
		return None;
	}
	let parts: Vec<&str> = trimmed.split('x').collect();
	if parts.len() == 2
		&& parts
			.iter()
			.all(|p| p.parse::<u32>().map(|v| v > 0).unwrap_or(false))
	{
		Some(trimmed.to_string())
	} else {
		None
	}
}
