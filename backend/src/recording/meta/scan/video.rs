//! 独立视频文件条目的扫描处理 / Scan handling for standalone video file entries
//!
//! 对扫描到的每个视频文件（mp4/mkv/ts/avi/mov）执行：录制身份解析与占位、
//! meta 缺失创建、损坏重建、陈旧状态重新触发、可推断字段修复。
//! 占位（`try_reserve`）在本函数整个处理期间持有，关闭"检查 claim → write_meta"
//! 之间的竞争窗口。
//!
//! For each scanned video file (mp4/mkv/ts/avi/mov): resolves the recording identity
//! and reserves it, creates missing meta, rebuilds corrupt meta, re-triggers stale
//! statuses, and repairs inferrable fields. The reservation (`try_reserve`) is held
//! for the entire processing, closing the race window between "check claim" and
//! `write_meta`.

use super::super::model::{META_VERSION, resolve_meta_path};
use super::super::store::{read_meta, write_meta};
use super::active::is_genuinely_active;
use super::create::new_pp_waiting_meta;
use super::repair::repair_meta;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// 处理一个独立视频文件条目：按需创建/重建/修复其 meta，并在需要重新触发后处理时
/// 把路径加入 `pp_pending`。
///
/// Handle one standalone video file entry: create/rebuild/repair its meta as needed,
/// and push the path onto `pp_pending` when post-processing must be (re-)triggered.
///
/// Params：
/// - `path` (`&Path`)：视频文件路径（调用方已确认扩展名为视频格式） /
///   Video file path (caller has verified the extension is a video format)
/// - `pp_pending` (`&mut Vec<PathBuf>`)：待（重新）触发后处理的路径收集列表 /
///   Collector of paths needing post-processing (re-)triggered
/// - `state` (`&crate::config::app_state::AppState`)：应用状态（pp_queue 占位与追踪） /
///   Application state (pp_queue reservation and tracking)
/// - `recorder` (`&crate::recording::recorder::RecorderManager`)：录制管理器（活跃状态判定） /
///   Recorder manager (genuine-activity determination)
/// - `retry_pp_error` (`bool`)：是否重试 pp_error 状态（仅启动扫描为 true） /
///   Whether to retry pp_error entries (true only for the startup scan)
/// - `owned_elsewhere` (`&HashSet<PathBuf>`)：已归属其他 meta 的视频路径快照（附加保护） /
///   Snapshot of video paths owned by other metas (extra safeguard)
pub(super) fn process_file(
	path: &Path,
	pp_pending: &mut Vec<PathBuf>,
	state: &crate::config::app_state::AppState,
	recorder: &crate::recording::recorder::RecorderManager,
	retry_pp_error: bool,
	owned_elsewhere: &HashSet<PathBuf>,
) {
	// 实时解析录制身份（归属 meta 路径），与 recording_key(&path) 一致（A4）
	// Resolve the recording identity (owning meta path) live; equals recording_key(&path) (A4)
	let Some(meta_path) = resolve_meta_path(path) else {
		return;
	};
	let key = meta_path.to_string_lossy().to_string();
	// 读写 meta 前占位：已被后处理 claim（排队或执行中）、已有占位或正在删除 → 跳过；
	// 占位持有到本函数结束，关闭"检查 claim → write_meta"之间的窗口（A3）
	// Reserve before touching the meta: skip if claimed by post-processing (queued/running),
	// already reserved, or being removed; the reservation is held until the end of this
	// function, closing the "check claim → write_meta" window (A3)
	let Some(_reservation) = state.pp_queue.try_reserve(&key) else {
		return;
	};
	// 占位后复查：文件可能已被删除或移动 / Re-check after reserving: file may be gone
	if !path.exists() {
		return;
	}
	if !meta_path.exists() {
		// 归属 meta 已经由 resolve_meta_path 实时反查（扁平目录合并文件的 meta 存在时
		// 不会进入此分支，A4）；下面的 owned_elsewhere 快照只作附加保护。
		// 视频已由其他 meta 的 video_path 引用（如扁平输出目录下的合并文件）→ 跳过
		// 同 stem 的录制正在后处理（segment_merge 正写入扁平目录、video_path 尚未切换）→ 同样跳过
		// （is_stem_active 只统计 Claimed，不会被本扫描自己的占位命中）
		//
		// The owning meta has already been looked up live via resolve_meta_path (a flat-dir
		// merged file whose meta exists never reaches this branch, A4); the owned_elsewhere
		// snapshot below is only an extra safeguard.
		// Video already referenced by another meta's video_path (e.g. merged file in
		// a flat output dir) → skip
		// A same-stem recording is being post-processed (segment_merge writing into a flat dir,
		// video_path not switched yet) → skip as well
		// (is_stem_active only counts Claimed entries, so this scan's own reservation
		// doesn't match)
		if owned_elsewhere.contains(path)
			|| path
				.file_stem()
				.is_some_and(|s| state.pp_queue.is_stem_active(s))
		{
			tracing::debug!(
				"{}",
				crate::tl!("meta.scanSkipOwnedVideo", path = path.display())
			);
			return;
		}
		// meta 缺失：创建 pp_waiting 状态，稍后触发后处理
		// Meta missing: create pp_waiting status, trigger post-processing later
		let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
		let meta = new_pp_waiting_meta(path, stem);
		write_meta(path, &meta);
		tracing::info!(
			"{}",
			crate::tl!("meta.scanCreatedVideo", path = path.display())
		);
		pp_pending.push(path.to_path_buf());
	} else if meta_path.exists() && read_meta(path).is_none() {
		// meta 文件存在但解析失败（JSON 损坏）→ 重新创建
		// Meta file exists but failed to parse (corrupt JSON) → recreate
		tracing::warn!(
			"{}",
			crate::tl!("meta.scanCorruptVideo", path = path.display())
		);
		let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
		let meta = new_pp_waiting_meta(path, stem);
		write_meta(path, &meta);
		pp_pending.push(path.to_path_buf());
	} else if let Some(meta) = read_meta(path) {
		// 真实活跃状态跳过；陈旧的 recording/pp_waiting/pp_running（进程重启前遗留，
		// 无人追踪）需要重新触发后处理，而不是继续等待
		// Skip genuinely active states; stale recording/pp_waiting/pp_running (leftover
		// from a previous abnormal exit, untracked) needs to be re-triggered, not left waiting
		if is_genuinely_active(
			state,
			recorder,
			path,
			meta.status.as_str(),
			meta.video_path.as_deref(),
		) {
			return;
		}
		if matches!(
			meta.status.as_str(),
			"recording" | "pp_waiting" | "pp_running"
		) {
			tracing::warn!(
				"{}",
				crate::tl!(
					"meta.scanStaleVideo",
					path = path.display(),
					status = meta.status
				)
			);
			pp_pending.push(path.to_path_buf());
			return;
		}
		// pp_error：上次后处理失败，仅启动时自动重试（定时扫描跳过）
		// pp_error: failed last time; auto-retry only on startup, skip on periodic scan
		if meta.status == "pp_error" && retry_pp_error {
			tracing::info!(
				"{}",
				crate::tl!("meta.scanRetryVideo", path = path.display())
			);
			pp_pending.push(path.to_path_buf());
			return;
		}
		// 尝试修复字段，若无法修复（status 非法）则按缺失 meta 处理（触发后处理）
		// Try to repair fields; if unrepairable (invalid status), treat as missing meta
		match repair_meta(&meta, path) {
			Some(repaired)
				if repaired.meta_version == META_VERSION
					&& repaired.started_at == meta.started_at
					&& repaired.video_path == meta.video_path
					&& repaired.size_bytes == meta.size_bytes =>
			{
				// 无需修改 / No changes needed
			}
			Some(repaired) => {
				tracing::info!(
					"{}",
					crate::tl!("meta.scanRepairedVideo", path = path.display())
				);
				write_meta(path, &repaired);
			}
			None => {
				// status 非法，无法推断 → 重建为 pp_waiting，触发后处理
				// Invalid status, cannot infer → rebuild as pp_waiting, trigger pp
				tracing::warn!(
					"{}",
					crate::tl!("meta.scanUnrepairableVideo", path = path.display())
				);
				let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
				write_meta(path, &new_pp_waiting_meta(path, stem));
				pp_pending.push(path.to_path_buf());
			}
		}
	}
}
