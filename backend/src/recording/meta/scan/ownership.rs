//! "已归属其他 meta" 的视频快照 / Snapshot of videos owned by another meta
//!
//! 扫描开始前遍历全部 meta 文件，收集 `video_path` 不归属自身 meta 路径的视频，
//! 供视频文件分支在 meta 缺失时作附加保护（不为其新建 meta、不触发后处理）。
//!
//! Before scanning, walks every meta file and collects videos whose `video_path` does not
//! map back to that meta file itself; the video-file branch uses this as an extra
//! safeguard when the meta is missing (no new meta, no post-processing trigger).

use super::super::model::{VideoMeta, meta_path_for};
use std::collections::HashSet;
use std::path::PathBuf;

/// 收集"已归属其他 meta"的视频路径：某个 meta 的 video_path 推导出的 meta 路径
/// 不是该 meta 自身时（如 split_by_streamer=false 时合并文件落在扁平目录），
/// 该视频已由那份 meta 管理，扫描不应再为它新建 meta 或触发后处理。
///
/// Collect video paths "owned by another meta": when the meta path derived from a meta's
/// video_path isn't that meta file itself (e.g. merged file in a flat dir when
/// split_by_streamer=false), the video is already managed by that meta and the scan must
/// not create a new meta for it or trigger post-processing.
pub(super) fn collect_owned_elsewhere() -> HashSet<PathBuf> {
	let mut owned_elsewhere: HashSet<PathBuf> = HashSet::new();
	for meta_file in super::super::model::list_all_meta_paths() {
		let Ok(content) = std::fs::read_to_string(&meta_file) else {
			continue;
		};
		let Ok(meta) = serde_json::from_str::<VideoMeta>(&content) else {
			continue;
		};
		if let Some(vp) = meta.video_path.as_deref() {
			let vp = PathBuf::from(vp);
			if meta_path_for(&vp).as_deref() != Some(meta_file.as_path()) {
				owned_elsewhere.insert(vp);
			}
		}
	}
	owned_elsewhere
}
