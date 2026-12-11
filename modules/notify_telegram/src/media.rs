//! 封面图与视频缩略图处理 / Cover image and video thumbnail processing
//!
//! 负责把封面图缩放/压缩到 Telegram 图片限制以内，以及用 ffmpeg 从视频中提取
//! 预览缩略图；还负责把非 jpg/png 的封面图、非 mp4/mkv 的视频转换为 Telegram
//! 可直接使用的格式。所有产物都写入 `tmp_dir()`，已存在且非空时直接复用。
//!
//! Resizes/compresses cover images to fit Telegram's photo limits and extracts preview
//! thumbnails from videos via ffmpeg; also converts non-jpg/png cover images and
//! non-mp4/mkv videos into formats Telegram can use directly. All artifacts are written
//! to `tmp_dir()` and reused when they already exist and are non-empty.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use pp_utils::{image_dimensions, tmp_dir};

/// 若封面图不满足 Telegram 限制（宽+高 < 10000 且宽高比 < 20:1），则等比缩放。
/// 已缩放时返回 Some(新路径)，无需缩放时返回 None。
/// Resize cover image if it violates Telegram limits (w+h < 10000 and aspect ratio < 20:1).
/// Returns Some(new_path) if resized, None if no resize needed.
///
/// 若目标文件已存在且非空，则跳过 ffmpeg 直接复用。
/// If the target file already exists and is non-empty, reuse it without calling ffmpeg.
///
/// Params：
/// - `img` (`&Path`)：待检查/缩放的封面图路径 / Cover image path to check/resize
pub(crate) fn resize_cover_for_telegram(img: &Path) -> Result<Option<PathBuf>, String> {
	const MAX_PHOTO_BYTES: u64 = 10 * 1024 * 1024; // Telegram 图片大小上限：10 MB / Telegram photo limit: 10 MB

	let (w, h) = match image_dimensions(img) {
		Some(d) => d,
		None => return Ok(None), // 无法获取尺寸，跳过 / Unable to get dimensions, skip
	};

	let file_size = fs::metadata(img).map(|m| m.len()).unwrap_or(0);

	// 检查是否需要缩放 / Check whether resizing is needed
	let sum_ok = (w + h) < 10000;
	let ratio_ok = w.max(h) < h.min(w).saturating_mul(20);
	let size_ok = file_size < MAX_PHOTO_BYTES;
	if sum_ok && ratio_ok && size_ok {
		return Ok(None);
	}

	// 计算目标尺寸：同时满足两个约束
	// 约束1: w' + h' < 10000  => scale <= 9999 / (w+h)
	// 约束2: max(w',h') / min(w',h') < 20  => 宽高比不变，只要原始比例 < 20:1 就满足
	//        若原始比例 >= 20:1，则将长边限制为短边的 19 倍
	// Compute the target size satisfying both constraints
	// Constraint 1: w' + h' < 10000  => scale <= 9999 / (w+h)
	// Constraint 2: max(w',h') / min(w',h') < 20  => aspect ratio is preserved, so it holds
	//               as long as the original ratio is < 20:1
	//               If the original ratio is >= 20:1, clamp the long side to 19x the short side
	let (tw, th) = if !ratio_ok {
		// 先修正宽高比：将长边缩到短边的 19 倍 / Fix the aspect ratio first: shrink the long side to 19x the short side
		if w >= h { (h * 19, h) } else { (w, w * 19) }
	} else {
		(w, h)
	};

	// 再检查 sum 约束 / Then check the sum constraint
	let (tw, th) = if tw + th >= 10000 {
		// 等比缩放使 w'+h' = 9999 / Scale proportionally so that w'+h' = 9999
		let scale = 9999.0 / (tw + th) as f64;
		let nw = ((tw as f64 * scale).floor() as u32).max(1);
		let nh = ((th as f64 * scale).floor() as u32).max(1);
		(nw, nh)
	} else {
		(tw, th)
	};

	let stem = img.file_stem().and_then(|s| s.to_str()).unwrap_or("cover");
	let out_path = tmp_dir().join(format!("{}_tg_resized.jpg", stem));

	// 已存在且非空则直接复用，跳过 ffmpeg
	// Reuse existing non-empty file without calling ffmpeg
	if out_path.exists() && fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0) > 0 {
		return Ok(Some(out_path));
	}

	// 若文件超过 10MB，逐步降低质量直到满足大小限制
	// If file exceeds 10MB, progressively lower quality until size limit is met
	let q_values: &[&str] = if !size_ok {
		&["5", "10", "15", "20", "25", "31"]
	} else {
		&["2"]
	};
	let mut success = false;
	for &q in q_values {
		let status = Command::new(pp_utils::ffmpeg_program())
			.args(["-y", "-i"])
			.arg(img)
			.args(["-vf", &format!("scale={}:{}", tw, th), "-q:v", q])
			.arg(&out_path)
			.stdout(Stdio::null())
			.stderr(Stdio::null())
			.status()
			.map_err(|e| format!("ffmpeg not found: {}", e))?;

		if !status.success() {
			return Err("ffmpeg failed to resize cover image for Telegram".to_string());
		}

		let out_size = fs::metadata(&out_path).map(|m| m.len()).unwrap_or(u64::MAX);
		if out_size < MAX_PHOTO_BYTES {
			success = true;
			break;
		}
	}

	if !success {
		return Err(
			"cover image exceeds Telegram 10MB photo limit even after compression".to_string(),
		);
	}

	Ok(Some(out_path))
}

/// 使用 ffmpeg 从视频中提取第一帧作为缩略图（用于 Telegram 视频消息的预览图）。
/// Extract the first frame from a video as a thumbnail using ffmpeg
/// (used as preview image for Telegram video messages).
///
/// 若目标缩略图文件已存在且非空，则跳过 ffmpeg 直接复用。
/// If the target thumbnail already exists and is non-empty, reuse it without calling ffmpeg.
///
/// Params：
/// - `input` (`&Path`)：输入视频路径 / Input video path
///
/// # 返回值 / Returns
/// 缩略图文件路径，失败时返回错误。
/// Thumbnail file path, or error on failure.
pub(crate) fn extract_video_thumbnail(input: &Path) -> Result<PathBuf, String> {
	let stem = input
		.file_stem()
		.and_then(|s| s.to_str())
		.unwrap_or("recording");
	let thumb_path = tmp_dir().join(format!("{}.tg_thumb.png", stem));

	// 已存在且非空则直接复用，跳过 ffmpeg
	// Reuse existing non-empty thumbnail without calling ffmpeg
	if thumb_path.exists() && fs::metadata(&thumb_path).map(|m| m.len()).unwrap_or(0) > 0 {
		return Ok(thumb_path);
	}

	let status = Command::new(pp_utils::ffmpeg_program())
		.args(["-y", "-i"])
		.arg(input)
		.args(["-frames:v", "1", "-q:v", "2"])
		.arg(&thumb_path)
		.stdout(Stdio::null())
		.stderr(Stdio::null())
		.status()
		.map_err(|e| format!("ffmpeg not found: {}", e))?;
	if !status.success() {
		return Err("ffmpeg failed to extract video thumbnail".to_string());
	}
	if !thumb_path.exists() {
		return Err("video thumbnail file was not created".to_string());
	}
	Ok(thumb_path)
}

/// 非 jpg/png 格式的封面图先用 ffmpeg 转换为 png；已是 jpg/png 时无需转换，返回 None。
///
/// Non-jpg/png cover images are first converted to png with ffmpeg; when the input
/// is already jpg/png no conversion is needed and None is returned.
///
/// 若目标文件已存在且非空，则跳过 ffmpeg 直接复用。
/// If the target file already exists and is non-empty, reuse it without calling ffmpeg.
///
/// Params：
/// - `img` (`&Path`)：原始封面图路径 / Original cover image path
///
/// # 返回值 / Returns
/// 需要转换时返回 Some(转换产物路径)，无需转换时返回 None，失败时返回错误。
/// Some(converted artifact path) when conversion is needed, None otherwise, error on failure.
pub(crate) fn convert_cover_format(img: &Path) -> Result<Option<PathBuf>, String> {
	let ext = img
		.extension()
		.and_then(|e| e.to_str())
		.unwrap_or("")
		.to_lowercase();
	if matches!(ext.as_str(), "jpg" | "jpeg" | "png") {
		return Ok(None);
	}
	let tmp = tmp_dir().join(format!(
		"{}_tg_tmp.png",
		img.file_stem().and_then(|s| s.to_str()).unwrap_or("cover")
	));
	// 已存在且非空则直接复用，跳过 ffmpeg
	// Reuse existing non-empty file without calling ffmpeg
	if !tmp.exists() || fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0) == 0 {
		let status = Command::new(pp_utils::ffmpeg_program())
			.args(["-y", "-i"])
			.arg(img)
			.arg(&tmp)
			.stdout(Stdio::null())
			.stderr(Stdio::null())
			.status()
			.map_err(|e| format!("ffmpeg not found: {}", e))?;
		if !status.success() {
			return Err("ffmpeg failed to convert cover image".to_string());
		}
	}
	Ok(Some(tmp))
}

/// 非 mp4/mkv 格式的视频先尝试无损重封装为 mkv，重封装失败则转码为 H.264 + AAC；
/// 已是 mp4/mkv 时无需转换，返回 None。
///
/// Non-mp4/mkv videos are first remuxed losslessly into mkv, falling back to H.264 + AAC
/// transcoding when remuxing fails; when the input is already mp4/mkv no conversion
/// is needed and None is returned.
///
/// 若目标文件已存在且非空，则跳过 ffmpeg 直接复用。
/// If the target file already exists and is non-empty, reuse it without calling ffmpeg.
///
/// Params：
/// - `part` (`&Path`)：输入视频（分片）路径 / Input video (part) path
///
/// # 返回值 / Returns
/// 需要转换时返回 Some(转换产物路径)，无需转换时返回 None，失败时返回错误。
/// Some(converted artifact path) when conversion is needed, None otherwise, error on failure.
pub(crate) fn convert_video_format(part: &Path) -> Result<Option<PathBuf>, String> {
	let ext = part
		.extension()
		.and_then(|e| e.to_str())
		.unwrap_or("")
		.to_lowercase();
	if ext == "mp4" || ext == "mkv" {
		return Ok(None);
	}
	let tmp = tmp_dir().join(format!(
		"{}_tg_tmp.mkv",
		part.file_stem().and_then(|s| s.to_str()).unwrap_or("video")
	));
	// 已存在且非空则直接复用，跳过 ffmpeg
	// Reuse existing non-empty file without calling ffmpeg
	if !tmp.exists() || fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0) == 0 {
		// 先尝试无损重封装 / Try lossless remux first
		let remux_ok = Command::new(pp_utils::ffmpeg_program())
			.args(["-y", "-i"])
			.arg(part)
			.args(["-c", "copy", "-movflags", "+faststart"])
			.arg(&tmp)
			.stdout(Stdio::null())
			.stderr(Stdio::null())
			.status()
			.map_err(|e| format!("ffmpeg not found: {}", e))?
			.success();
		if !remux_ok {
			// 重封装失败则转码为 H.264 + AAC / Fall back to H.264 + AAC transcoding
			let ok = Command::new(pp_utils::ffmpeg_program())
				.args(["-y", "-i"])
				.arg(part)
				.args([
					"-c:v",
					"libx264",
					"-preset",
					"veryfast",
					"-crf",
					"23",
					"-c:a",
					"aac",
					"-b:a",
					"128k",
					"-movflags",
					"+faststart",
				])
				.arg(&tmp)
				.stdout(Stdio::null())
				.stderr(Stdio::null())
				.status()
				.map_err(|e| format!("ffmpeg not found: {}", e))?
				.success();
			if !ok {
				return Err("ffmpeg failed to convert video to mkv".to_string());
			}
		}
	}
	Ok(Some(tmp))
}
