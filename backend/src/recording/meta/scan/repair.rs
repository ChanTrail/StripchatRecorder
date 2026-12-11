//! meta 可推断字段修复 / Repair of inferrable meta fields
//!
//! 校验已有 meta 的必须字段，并从文件系统补全可推断的缺失字段
//! （`started_at`、`size_bytes`、`video_path`）；status 非法时返回 `None` 交由调用方重建。
//!
//! Validates an existing meta's required fields and fills inferrable missing ones from the
//! filesystem (`started_at`, `size_bytes`, `video_path`); returns `None` on an invalid
//! status so the caller rebuilds the meta.

use super::super::model::{VideoMeta, parse_timestamp_from_stem, recording_stem};
use std::path::Path;

/// meta 完整性检查：验证必须字段是否有效，同时尝试修复可以推断的缺失字段。
///
/// 若字段可以从文件系统推断（如 `started_at` 从文件名、`size_bytes` 从文件大小、
/// `video_path` 从参数路径），则直接补全后返回修复后的 meta；
/// 若字段无法推断且值非法，则返回 `None`（需要完全重建）。
///
/// Validate required fields and attempt to repair inferrable missing fields.
///
/// Fields that can be inferred from the filesystem (e.g. `started_at` from filename,
/// `size_bytes` from file size, `video_path` from the given path) are filled in and
/// the repaired meta is returned.
/// If a field cannot be inferred and its value is invalid, returns `None`
/// (caller should fully rebuild the meta).
///
/// Params：
/// - `meta` (`&VideoMeta`)：从磁盘读取的现有 meta / Existing meta read from disk
/// - `path` (`&Path`)：该 meta 对应的视频文件或 session_dir 路径 /
///   Video file or session_dir path the meta belongs to
pub(super) fn repair_meta(meta: &VideoMeta, path: &Path) -> Option<VideoMeta> {
	let mut m = meta.clone();
	let mut changed = false;

	// status 必须是已知的有效值，无法推断 → 返回 None 触发完全重建
	// status must be a known valid value; cannot be inferred → return None to trigger full rebuild
	if !matches!(
		m.status.as_str(),
		"recording" | "pp_waiting" | "pp_running" | "pp_error" | "finish"
	) {
		return None;
	}

	// started_at 为空时从文件名或文件修改时间推断
	// Infer started_at from filename stem or file modification time when empty
	if m.started_at.trim().is_empty() {
		// 与 meta 路径规则一致的 stem（含 '.' 用户名的 session_dir 不被截断）
		// Stem consistent with the meta path rule (session_dirs of dotted usernames aren't truncated)
		let stem = recording_stem(path).unwrap_or("");
		let inferred = parse_timestamp_from_stem(stem).unwrap_or_else(|| {
			std::fs::metadata(path)
				.ok()
				.and_then(|md| md.modified().ok())
				.map(|t| {
					let dt: chrono::DateTime<chrono::Local> = t.into();
					dt.to_rfc3339()
				})
				.unwrap_or_default()
		});
		m.started_at = inferred;
		changed = true;
	}

	// size_bytes 为 0 时尝试从文件系统读取实际大小
	// Re-read size_bytes from filesystem when it is 0
	if m.size_bytes == 0 {
		let actual = if path.is_dir() {
			std::fs::read_dir(path)
				.map(|e| {
					e.flatten()
						.filter_map(|f| std::fs::metadata(f.path()).ok().map(|md| md.len()))
						.sum()
				})
				.unwrap_or(0)
		} else {
			std::fs::metadata(path).map(|md| md.len()).unwrap_or(0)
		};
		if actual > 0 {
			m.size_bytes = actual;
			changed = true;
		}
	}

	// video_path 缺失时从参数路径补全（write_meta 通常会自动填入，但旧版 meta 可能为空）
	// Fill video_path from the given path when absent (write_meta normally fills it,
	// but older meta files may be missing this field)
	if m.video_path.is_none() {
		m.video_path = Some(path.to_string_lossy().to_string());
		changed = true;
	}

	if changed {
		Some(m)
	} else {
		// 无需改动，返回原始 meta 避免不必要写入
		// No changes needed; return original meta to avoid unnecessary write
		Some(meta.clone())
	}
}
