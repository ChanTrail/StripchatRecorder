//! 封面图压缩 / Cover image compression
//!
//! 当封面图超过 Discord 附件 10MB 上限时，调用 ffmpeg 逐步降低 JPEG 质量，
//! 生成满足上限的临时压缩图。
//!
//! When the cover image exceeds Discord's 10 MB attachment limit, ffmpeg is invoked
//! with progressively lower JPEG quality to produce a temporary compressed copy that fits.

use pp_utils::tmp_dir;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// 若封面图超过 Discord 的 10MB 限制，用 ffmpeg 逐步降低质量压缩到限制以内。
/// If the cover image exceeds Discord's 10 MB limit, compress it with ffmpeg
/// by progressively lowering quality until it fits.
///
/// 返回 `Ok(None)` 表示无需压缩；`Ok(Some(path))` 为压缩后的临时文件路径。
/// Returns `Ok(None)` when no compression is needed; `Ok(Some(path))` is the compressed temp file.
///
/// Params：
/// - `img` (`&Path`)：原始封面图路径 / Path of the original cover image
pub(crate) fn resize_cover_for_discord(img: &Path) -> Result<Option<PathBuf>, String> {
	/// Discord 附件大小上限（10MB） / Discord attachment size limit (10 MB)
	const MAX_BYTES: u64 = 10 * 1024 * 1024;

	let file_size = fs::metadata(img).map(|m| m.len()).unwrap_or(0);
	if file_size < MAX_BYTES {
		return Ok(None); // 无需处理 / no action needed
	}

	let stem = img.file_stem().and_then(|s| s.to_str()).unwrap_or("cover");
	let out_path = tmp_dir().join(format!("{}_dc_resized.jpg", stem));

	// 逐步降低 JPEG 质量（ffmpeg -q:v 越大质量越低）直到文件小于 10MB
	// Progressively lower JPEG quality until the file is under 10 MB
	for &q in &["5", "10", "15", "20", "25", "31"] {
		let status = Command::new(pp_utils::ffmpeg_program())
			.args(["-y", "-i"])
			.arg(img)
			.args(["-q:v", q])
			.arg(&out_path)
			.stdout(Stdio::null())
			.stderr(Stdio::null())
			.status()
			.map_err(|e| format!("ffmpeg not found: {}", e))?;

		if !status.success() {
			return Err("ffmpeg failed to compress cover image for Discord".to_string());
		}

		if fs::metadata(&out_path).map(|m| m.len()).unwrap_or(u64::MAX) < MAX_BYTES {
			return Ok(Some(out_path));
		}
	}

	Err("cover image exceeds Discord 10 MB limit even after compression".to_string())
}
