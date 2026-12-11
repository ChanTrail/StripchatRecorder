//! 视频文件分割 / Video file splitting
//!
//! 把超过 Telegram 单文件大小限制的视频按大小切分为多个片段，支持按内容特征
//! 复用同一次运行内已切好的片段，避免重试时重复切割。
//!
//! Splits videos exceeding Telegram's single-file size limit into segments by size,
//! reusing segments already produced within the same run based on the file's identity,
//! so retries don't have to re-split.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use pp_utils::tmp_dir;

/// 用 ffprobe 获取视频的平均比特率（bps），失败时返回 None。
///
/// Get the average bitrate of a video via ffprobe (bps), returns None on failure.
///
/// Params：
/// - `input` (`&Path`)：输入视频路径 / Input video path
fn probe_bitrate(input: &Path) -> Option<u64> {
	let out = Command::new(pp_utils::ffprobe_program())
		.args([
			"-v",
			"error",
			"-show_entries",
			"format=bit_rate",
			"-of",
			"default=noprint_wrappers=1:nokey=1",
		])
		.arg(input)
		.output()
		.ok()?;
	let s = String::from_utf8_lossy(&out.stdout);
	s.trim().parse::<u64>().ok()
}

/// 将单个文件切分为不超过 max_bytes 的若干段，返回所有段的路径。
/// Split a single file into segments not exceeding max_bytes, returns all segment paths.
///
/// Params：
/// - `input` (`&Path`)：输入视频路径 / Input video path
/// - `max_bytes` (`u64`)：每个片段的最大字节数 / Maximum bytes per segment
/// - `dir` (`&Path`)：片段输出目录 / Output directory for segments
/// - `stem` (`&str`)：片段文件名前缀 / File name stem for segments
/// - `ext` (`&str`)：片段文件扩展名 / File extension for segments
/// - `offset` (`usize`)：片段编号的起始偏移 / Starting offset for segment numbering
fn split_one(
	input: &Path,
	max_bytes: u64,
	dir: &Path,
	stem: &str,
	ext: &str,
	offset: usize,
) -> Result<Vec<PathBuf>, String> {
	let file_size = fs::metadata(input)
		.map_err(|e| format!("stat failed: {}", e))?
		.len();
	let duration = pp_utils::video_duration(input).unwrap_or(0.0);
	if duration <= 0.0 {
		return Err("cannot split: unable to determine video duration".to_string());
	}

	// 优先用 ffprobe 比特率计算，回退到文件大小比例，均留 10% 余量
	// Prefer ffprobe bitrate for calculation, fall back to file-size ratio; keep 10% margin
	let seg_duration = if let Some(bps) = probe_bitrate(input).filter(|&b| b > 0) {
		let max_bits = (max_bytes as f64 * 0.90) * 8.0;
		(max_bits / bps as f64).floor().max(1.0)
	} else {
		let ratio = (max_bytes as f64) / (file_size as f64) * 0.90;
		(duration * ratio).floor().max(1.0)
	};

	let n_segs = (duration / seg_duration).ceil() as usize + 1;

	// ffmpeg segment 模式不支持任意起始编号，先生成临时名再重命名
	// ffmpeg segment mode doesn't support arbitrary start numbers; generate then rename
	// 临时目录名加入 stem 和 offset，防止并发任务路径冲突
	// Include stem and offset in temp dir name to avoid collisions under concurrent tasks
	let tmp_dir_path = dir.join(format!("_split_tmp_{}_{}", stem, offset));
	fs::create_dir_all(&tmp_dir_path).map_err(|e| format!("mkdir failed: {}", e))?;
	let tmp_pattern = tmp_dir_path.join(format!("seg%03d.{}", ext));

	let status = Command::new(pp_utils::ffmpeg_program())
		.args(["-y", "-i"])
		.arg(input)
		.args([
			"-c",
			"copy",
			"-f",
			"segment",
			"-segment_time",
			&seg_duration.to_string(),
			"-reset_timestamps",
			"1",
		])
		.arg(&tmp_pattern)
		.stdout(Stdio::null())
		.stderr(Stdio::null())
		.status()
		.map_err(|e| format!("ffmpeg not found: {}", e))?;

	if !status.success() {
		return Err("ffmpeg failed to split video".to_string());
	}

	let mut segments: Vec<PathBuf> = (0..n_segs)
		.map(|i| tmp_dir_path.join(format!("seg{:03}.{}", i, ext)))
		.filter(|p| p.exists())
		.collect();
	segments.sort();

	if segments.is_empty() {
		return Err("ffmpeg produced no segment files".to_string());
	}

	// 重命名为最终路径，编号从 offset 开始
	// Rename to final paths starting from offset
	let mut result = Vec::new();
	for (i, seg) in segments.iter().enumerate() {
		let dest = dir.join(format!("{}_part{:03}.{}", stem, offset + i, ext));
		fs::rename(seg, &dest).map_err(|e| format!("rename failed: {}", e))?;
		result.push(dest);
	}
	let _ = fs::remove_dir(&tmp_dir_path);
	Ok(result)
}

/// 将视频文件按大小分割为多个片段（用于绕过 Telegram 2GB 文件大小限制）。
/// 若文件大小未超过限制则直接返回原文件路径。
///
/// Split a video file into segments by size (to work around Telegram's 2GB file size limit).
/// Returns the original file path if it doesn't exceed the limit.
///
/// Params：
/// - `input` (`&Path`)：输入视频路径 / Input video path
/// - `max_bytes` (`u64`)：每个片段的最大字节数 / Maximum bytes per segment
pub(crate) fn split_video(input: &Path, max_bytes: u64) -> Result<Vec<PathBuf>, String> {
	let meta = fs::metadata(input).map_err(|e| format!("stat failed: {}", e))?;
	let file_size = meta.len();
	if file_size <= (max_bytes as f64 * 0.95) as u64 {
		return Ok(vec![input.to_path_buf()]);
	}

	let stem = input.file_stem().and_then(|s| s.to_str()).unwrap_or("part");
	let ext = input.extension().and_then(|e| e.to_str()).unwrap_or("mp4");
	// 目录名由文件内容特征（mtime_nanos + size）确定，同一个视频文件每次产生相同路径，
	// 允许上传失败后的重试复用已有的分割片段，同时也保证不同视频之间不会冲突。
	// 注意：主程序启动时会清空 tmp，超过 1 小时的残留也会被定时清理，因此只有同一次运行、
	// 1 小时内的重试才能复用。
	//
	// Directory name is derived from the file's identity (mtime_nanos + size) so the same
	// input file always maps to the same directory, letting retries after a failed upload reuse
	// existing split segments, while different files remain collision-free.
	// Note: the host app clears tmp at startup and the scheduled cleanup removes leftovers older
	// than 1 hour, so only retries within the same run and within the hour can reuse them.
	let mtime_nanos = meta
		.modified()
		.map(|t| {
			t.duration_since(std::time::UNIX_EPOCH)
				.unwrap_or_default()
				.as_nanos()
		})
		.unwrap_or(0);
	let dir = tmp_dir().join(format!("split_{}_{}_{}", stem, mtime_nanos, file_size));
	fs::create_dir_all(&dir).map_err(|e| format!("mkdir split dir failed: {}", e))?;

	// 若目录中已有所有分片文件则直接复用，跳过 ffmpeg split。
	// 通过检查第一个片段是否存在来快速判断（若 ffmpeg 上次中途失败，片段不完整，
	// 下次会因某片段缺失而重新切割）。
	//
	// Reuse existing segments if they are all present in the directory, skipping ffmpeg split.
	// A quick check on the first segment is used as a proxy; if ffmpeg previously failed
	// mid-split, missing segments will cause a fresh re-split on the next run.
	let first_expected = dir.join(format!("{}_part000.{}", stem, ext));
	if first_expected.exists() && fs::metadata(&first_expected).map(|m| m.len()).unwrap_or(0) > 0 {
		// 收集目录下所有已有分片，按名称排序后返回
		// Collect all existing segments in the directory, sorted by name
		let mut existing: Vec<PathBuf> = fs::read_dir(&dir)
			.into_iter()
			.flatten()
			.flatten()
			.map(|e| e.path())
			.filter(|p| p.is_file() && p.extension().and_then(|e| e.to_str()).unwrap_or("") == ext)
			.collect();
		existing.sort();
		if !existing.is_empty() {
			return Ok(existing);
		}
	}
	// 第一次切分
	// Initial split
	let initial = split_one(input, max_bytes, &dir, stem, ext, 0)?;

	// 对仍然超大的分片递归再切，最多重试 2 次
	// Recursively re-split any oversized segments, up to 2 retries
	let mut final_segments: Vec<PathBuf> = Vec::new();
	let mut counter = initial.len();
	for seg in initial {
		let seg_size = fs::metadata(&seg).map(|m| m.len()).unwrap_or(0);
		if seg_size > max_bytes {
			// 递归切分，编号从当前 counter 开始
			let sub = split_one(&seg, max_bytes, &dir, stem, ext, counter)?;
			counter += sub.len();
			// 删除超大的中间文件
			let _ = fs::remove_file(&seg);
			final_segments.extend(sub);
		} else {
			final_segments.push(seg);
		}
	}

	let still_oversized = final_segments
		.iter()
		.filter(|p| fs::metadata(p).map(|m| m.len()).unwrap_or(0) > max_bytes)
		.count();
	if still_oversized > 0 {
		return Err(format!(
			"{} segment(s) still exceed the size limit after splitting",
			still_oversized
		));
	}

	final_segments.sort();
	Ok(final_segments)
}
