//! 待后处理列表按录制身份去重 / Deduplicate the pending list by recording identity
//!
//! session_dir 与其合并文件共用同一份 meta，扫描可能把两者都加入待后处理列表；
//! 这里按 `recording_key` 只保留一条。
//!
//! A session_dir and its merged file share one meta, so the scan may queue both; this
//! keeps a single entry per `recording_key`.

use super::super::store::read_meta;
use std::path::{Path, PathBuf};

/// 按录制身份去重：同一录制（session_dir 与合并文件共用一个 meta）只保留一条，
/// 优先保留 meta.video_path 与自身相同的那条，否则保留第一条。
/// Deduplicate by recording identity: keep one entry per recording (session_dir and merged
/// file share one meta), preferring the one whose meta.video_path equals itself, else the first.
///
/// 就地改写列表，保持各录制首次出现的相对顺序。
/// Rewrites the list in place, keeping each recording's first-seen relative order.
///
/// Params：
/// - `pp_pending` (`&mut Vec<PathBuf>`)：扫描收集到的待后处理路径列表 /
///   Pending post-processing paths collected by the scan
pub(super) fn dedup_by_recording(pp_pending: &mut Vec<PathBuf>) {
	let mut chosen: Vec<(String, PathBuf)> = Vec::new();
	for p in pp_pending.drain(..) {
		let key = crate::postprocess::queue::recording_key(&p);
		let matches_meta = || {
			read_meta(&p)
				.and_then(|m| m.video_path)
				.is_some_and(|vp| Path::new(&vp) == p.as_path())
		};
		match chosen.iter().position(|(k, _)| *k == key) {
			Some(idx) => {
				let existing = &chosen[idx].1;
				let existing_matches = read_meta(existing)
					.and_then(|m| m.video_path)
					.is_some_and(|vp| Path::new(&vp) == existing.as_path());
				if !existing_matches && matches_meta() {
					chosen[idx].1 = p;
				}
			}
			None => chosen.push((key, p)),
		}
	}
	*pp_pending = chosen.into_iter().map(|(_, p)| p).collect();
}
