//! `pp_waiting` 状态 meta 的创建助手 / Creation helper for `pp_waiting` meta
//!
//! 扫描在 meta 缺失、JSON 损坏或 status 非法无法修复时，都需要重建一份全新的
//! `pp_waiting` meta：`started_at` 从文件名时间戳或文件修改时间推断，
//! `size_bytes` 按视频文件/会话目录分别取文件长度或目录内分片大小之和。
//! 视频文件分支与 session_dir 分支共用本助手，避免六处重复构造。
//!
//! The scan needs to rebuild a fresh `pp_waiting` meta whenever the meta is missing,
//! the JSON is corrupt, or the status is invalid and unrepairable: `started_at` is
//! inferred from the filename timestamp or file modification time, and `size_bytes`
//! is the file length for video files or the sum of segment sizes for session_dirs.
//! Shared by the video-file and session_dir branches, replacing six duplicated
//! construction sites.

use super::super::model::{META_VERSION, VideoMeta, parse_timestamp_from_stem};
use std::path::Path;

/// 从文件系统推断构造一份全新的 `pp_waiting` 状态 meta。
///
/// - `started_at`：优先从 `stem` 中的录制时间戳解析；解析失败时回退到路径的
///   文件修改时间（RFC3339）；两者都失败则为空字符串。
/// - `size_bytes`：路径是目录（session_dir）时取目录内所有分片文件大小之和，
///   是文件时取文件长度；读取失败为 0。
/// - 其余字段均为空初始值；`video_path` 由 `write_meta` 写入时自动填入。
///
/// Build a fresh `pp_waiting` meta inferred from the filesystem.
///
/// - `started_at`: parsed from the recording timestamp in `stem` first; falls back
///   to the path's modification time (RFC3339) when parsing fails; empty string if
///   both fail.
/// - `size_bytes`: sum of all segment file sizes when the path is a directory
///   (session_dir), file length when it is a file; 0 on read failure.
/// - All other fields start empty; `video_path` is filled in automatically by
///   `write_meta` on write.
///
/// Params：
/// - `path` (`&Path`)：视频文件或 session_dir 路径（用于修改时间与大小推断） /
///   Video file or session_dir path (used for modification-time and size inference)
/// - `stem` (`&str`)：用于解析录制时间戳的名称（视频文件为 file_stem，session_dir 为目录名） /
///   Name used to parse the recording timestamp (file_stem for video files, dir name for session_dirs)
pub(super) fn new_pp_waiting_meta(path: &Path, stem: &str) -> VideoMeta {
	// started_at：文件名时间戳优先，修改时间兜底
	// started_at: filename timestamp first, modification time as fallback
	let started_at = parse_timestamp_from_stem(stem).unwrap_or_else(|| {
		std::fs::metadata(path)
			.ok()
			.and_then(|m| m.modified().ok())
			.map(|t| {
				let dt: chrono::DateTime<chrono::Local> = t.into();
				dt.to_rfc3339()
			})
			.unwrap_or_default()
	});
	// size_bytes：目录取分片大小之和，文件取自身长度
	// size_bytes: sum of segment sizes for directories, own length for files
	let size_bytes: u64 = if path.is_dir() {
		std::fs::read_dir(path)
			.map(|e| {
				e.flatten()
					.filter_map(|f| std::fs::metadata(f.path()).ok().map(|m| m.len()))
					.sum()
			})
			.unwrap_or(0)
	} else {
		std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
	};
	VideoMeta {
		meta_version: META_VERSION,
		status: "pp_waiting".to_string(),
		started_at,
		size_bytes,
		video_duration_secs: None,
		video_resolution: None,
		pp_execution: None,
		segments_downloaded: None,
		segments_failed: None,
		video_path: None,
		pp_progress: None,
	}
}
