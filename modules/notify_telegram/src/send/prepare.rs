//! 媒体准备：封面/视频格式转换与元数据提取 / Media preparation: cover/video conversion
//! and metadata extraction
//!
//! 负责上传前的本地媒体准备工作：
//! 1. 封面图：非 jpg/png 格式先转换为 png，再按 Telegram 尺寸限制等比缩放；
//! 2. 视频：非 mp4/mkv 格式先重封装/转码；
//! 3. 提取每个视频分片的缩略图与时长/宽高元数据。
//!
//! 本模块只做准备，不做任何网络上传；产生的临时文件由调用方在上传完成后清理。
//!
//! Handles all local media preparation before uploading:
//! 1. Cover image: non-jpg/png formats are converted to png first, then proportionally
//!    resized to fit Telegram's dimension limits;
//! 2. Video: non-mp4/mkv formats are remuxed/transcoded first;
//! 3. Extracts thumbnail and duration/dimension metadata for each video part.
//!
//! This module only prepares media and performs no network uploads; temporary files
//! produced here are cleaned up by the caller once the upload finishes.

use std::fs;
use std::path::{Path, PathBuf};

use pp_utils::video_meta;

use crate::media::{
	convert_cover_format, convert_video_format, extract_video_thumbnail, resize_cover_for_telegram,
};

/// 封面图准备结果：格式转换/缩放产物路径与最终有效路径。
///
/// `effective` 指向实际用于上传的封面图路径：优先缩放产物，其次格式转换产物，
/// 最后是原始封面图。`converted`/`resized` 为临时产物，上传完成后由
/// `cleanup_tmp_files` 删除。
///
/// Cover preparation result: format-conversion/resize artifact paths and the final
/// effective path.
///
/// `effective` points to the cover path actually used for uploading: the resize artifact
/// first, then the format-conversion artifact, finally the original cover image.
/// `converted`/`resized` are temporary artifacts deleted by `cleanup_tmp_files` once
/// the upload completes.
pub(crate) struct PreparedCover {
	/// 格式转换产物（非 jpg/png 时才会产生）/ Format-conversion artifact (only for non-jpg/png)
	pub(crate) converted: Option<PathBuf>,
	/// 缩放产物（尺寸/大小超限时才会产生）/ Resize artifact (only when dimensions/size exceed limits)
	pub(crate) resized: Option<PathBuf>,
	/// 最终有效封面图路径 / Final effective cover image path
	pub(crate) effective: Option<PathBuf>,
}

impl PreparedCover {
	/// 删除封面图的格式转换/缩放临时产物（不存在时忽略错误）。
	///
	/// 调用时机由发送路径控制：上传完成后立即调用；若上传/固化失败提前返回，
	/// 临时文件由 main.rs 的统一清理逻辑兜底删除。
	///
	/// Delete the cover's format-conversion/resize temporary artifacts
	/// (errors are ignored when files don't exist).
	///
	/// The call timing is controlled by the send path: invoked immediately after the
	/// upload completes; if the upload/commit fails early, the temporary files are
	/// removed by main.rs's unified cleanup as a fallback.
	pub(crate) fn cleanup_tmp_files(&self) {
		if let Some(ref tmp) = self.converted {
			let _ = fs::remove_file(tmp);
		}
		if let Some(ref tmp) = self.resized {
			let _ = fs::remove_file(tmp);
		}
	}
}

/// 处理封面图：非 jpg/png 格式需先用 ffmpeg 转换，然后检查尺寸限制。
///
/// Handle cover image: non-jpg/png formats need ffmpeg conversion first,
/// then dimension limits are checked.
///
/// Params：
/// - `cover` (`Option<&Path>`)：封面图路径（可空）/ Cover image path (optional)
///
/// # 返回值 / Returns
/// 封面图准备结果；无封面时三个字段均为 None，失败时返回错误。
/// Cover preparation result; all three fields are None without a cover, error on failure.
pub(crate) fn prepare_cover(cover: Option<&Path>) -> Result<PreparedCover, String> {
	if let Some(img) = cover {
		let converted = convert_cover_format(img)?;
		let after_format: &Path = converted.as_deref().unwrap_or(img);
		// 检查并等比缩放封面图以满足 Telegram 尺寸限制
		// Check and proportionally resize cover image to meet Telegram dimension limits
		let resized = resize_cover_for_telegram(after_format)?;
		let effective = resized
			.as_deref()
			.or(Some(after_format))
			.map(Path::to_path_buf);
		Ok(PreparedCover {
			converted,
			resized,
			effective,
		})
	} else {
		Ok(PreparedCover {
			converted: None,
			resized: None,
			effective: None,
		})
	}
}

/// 处理视频文件：非 mp4/mkv 格式需先重封装，重封装失败则转码。
///
/// 仅在 `send_video` 为 true 时逐个分片转换；否则直接使用原始输入路径，
/// 不产生任何转换产物。
///
/// Handle video files: non-mp4/mkv formats need remuxing, falling back to transcoding.
///
/// Conversion per part only happens when `send_video` is true; otherwise the original
/// input path is used directly and no conversion artifacts are produced.
///
/// Params：
/// - `input` (`&Path`)：输入视频路径（不发送视频时作为唯一"分片"）/ Input video path (the sole "part" when video is not sent)
/// - `send_video` (`bool`)：是否同时发送视频文件 / Whether to also send the video file
/// - `video_parts` (`&[PathBuf]`)：视频分片路径列表 / Video part paths
///
/// # 返回值 / Returns
/// `(converted_parts, effective_parts)`：转换产物列表与最终有效分片列表；
/// 失败时返回错误。
/// `(converted_parts, effective_parts)`: conversion artifacts and final effective part
/// paths, or error on failure.
pub(crate) fn prepare_video_parts(
	input: &Path,
	send_video: bool,
	video_parts: &[PathBuf],
) -> Result<(Vec<PathBuf>, Vec<PathBuf>), String> {
	let mut converted_parts: Vec<PathBuf> = Vec::new();
	let effective_parts: Vec<PathBuf> = if send_video {
		let mut parts_out: Vec<PathBuf> = Vec::new();
		for part in video_parts {
			if let Some(tmp) = convert_video_format(part)? {
				converted_parts.push(tmp.clone());
				parts_out.push(tmp);
			} else {
				parts_out.push(part.clone());
			}
		}
		parts_out
	} else {
		vec![input.to_path_buf()]
	};
	Ok((converted_parts, effective_parts))
}

/// 单个视频分片的元数据 / Metadata of a single video part
pub(crate) struct PartMeta {
	/// 缩略图路径（提取失败时为 None）/ Thumbnail path (None when extraction failed)
	pub(crate) thumb_path: Option<PathBuf>,
	/// 时长（秒）/ Duration (seconds)
	pub(crate) duration: f64,
	/// 宽度（像素）/ Width (pixels)
	pub(crate) w: i32,
	/// 高度（像素）/ Height (pixels)
	pub(crate) h: i32,
}

/// 提取每个视频片段的缩略图和元数据。
///
/// 仅在 `send_video` 为 true 时提取；否则返回空列表。缩略图提取失败时静默降级为
/// None（不阻断流程），元数据读取失败时回退为 0 秒时长与 1280x720 的默认尺寸。
///
/// Extract thumbnail and metadata for each video part.
///
/// Extraction only happens when `send_video` is true; otherwise an empty list is
/// returned. Thumbnail extraction failure silently degrades to None (without aborting
/// the flow); metadata reading failure falls back to zero duration and the default
/// 1280x720 dimensions.
///
/// Params：
/// - `send_video` (`bool`)：是否同时发送视频文件 / Whether to also send the video file
/// - `effective_parts` (`&[PathBuf]`)：最终有效视频分片路径列表 / Final effective video part paths
pub(crate) fn extract_part_metas(send_video: bool, effective_parts: &[PathBuf]) -> Vec<PartMeta> {
	if send_video {
		effective_parts
			.iter()
			.map(|p| {
				let thumb_path = extract_video_thumbnail(p).ok();
				let (dur, w, h) = video_meta(p).unwrap_or((0.0, 1280, 720));
				PartMeta {
					thumb_path,
					duration: dur,
					w,
					h,
				}
			})
			.collect()
	} else {
		vec![]
	}
}
