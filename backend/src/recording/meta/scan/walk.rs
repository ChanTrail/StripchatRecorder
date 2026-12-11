//! 目录遍历与条目分类分发 / Directory walking and entry classification
//!
//! 递归遍历输出目录：跳过隐藏条目，把视频文件交给 [`super::video`]、把含分片的
//! session_dir 交给 [`super::session`]，普通子目录递归深入；session_dir 不递归内部。
//! 本模块只做遍历与分类，具体的 meta 创建/修复/重建逻辑在各条目处理模块中。
//!
//! Recursively walks the output directory: hidden entries are skipped, video files go
//! to [`super::video`], segment-containing session_dirs go to [`super::session`], and
//! plain subdirectories are recursed into; session_dirs themselves are not recursed.
//! This module only walks and classifies — the actual meta create/repair/rebuild logic
//! lives in the per-entry handling modules.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// 递归扫描一个目录，逐条目分发处理并收集需要（重新）触发后处理的路径。
///
/// 条目分类规则：
/// - 文件名以 `.` 开头 → 跳过（隐藏条目）
/// - 视频文件（mp4/mkv/ts/avi/mov）→ [`super::video::process_file`]
/// - 含 .m4s/.ts 分片的目录（session_dir）→ [`super::session::process_dir`]，不递归内部
/// - 其他普通子目录 → 递归扫描
/// - 其余（非视频文件、非目录条目）→ 跳过
///
/// Recursively scan one directory, dispatching each entry and collecting paths that
/// need post-processing (re-)triggered.
///
/// Entry classification:
/// - names starting with `.` → skipped (hidden entries)
/// - video files (mp4/mkv/ts/avi/mov) → [`super::video::process_file`]
/// - directories containing .m4s/.ts segments (session_dirs) →
///   [`super::session::process_dir`], not recursed into
/// - other plain subdirectories → scanned recursively
/// - everything else (non-video files, non-dir entries) → skipped
///
/// Params：
/// - `dir` (`&Path`)：本次扫描的目录 / Directory scanned in this pass
/// - `pp_pending` (`&mut Vec<PathBuf>`)：待（重新）触发后处理的路径收集列表 /
///   Collector of paths needing post-processing (re-)triggered
/// - `state` (`&crate::config::app_state::AppState`)：应用状态（pp_queue 占位与追踪） /
///   Application state (pp_queue reservation and tracking)
/// - `recorder` (`&crate::recording::recorder::RecorderManager`)：录制管理器（活跃状态判定） /
///   Recorder manager (genuine-activity determination)
/// - `retry_pp_error` (`bool`)：是否重试 pp_error 状态（仅启动扫描为 true） /
///   Whether to retry pp_error entries (true only for the startup scan)
/// - `owned_elsewhere` (`&HashSet<PathBuf>`)：已归属其他 meta 的视频路径快照 /
///   Snapshot of video paths owned by other metas
pub(super) fn scan_and_ensure_meta(
	dir: &Path,
	pp_pending: &mut Vec<PathBuf>,
	state: &crate::config::app_state::AppState,
	recorder: &crate::recording::recorder::RecorderManager,
	retry_pp_error: bool,
	owned_elsewhere: &HashSet<PathBuf>,
) {
	let entries = match std::fs::read_dir(dir) {
		Ok(e) => e,
		Err(_) => return,
	};

	for entry in entries.flatten() {
		let path = entry.path();
		let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
		if name.starts_with('.') {
			continue;
		}

		// ── 独立视频文件 / Standalone video files ─────────────────────────────
		if path.is_file() {
			let ext = path
				.extension()
				.and_then(|e| e.to_str())
				.map(|s| s.to_ascii_lowercase());
			if !matches!(
				ext.as_deref(),
				Some("mp4") | Some("mkv") | Some("ts") | Some("avi") | Some("mov")
			) {
				continue;
			}
			super::video::process_file(
				&path,
				pp_pending,
				state,
				recorder,
				retry_pp_error,
				owned_elsewhere,
			);
			continue; // 视频文件处理完毕，不走目录分支 / done with file branch
		}

		if !path.is_dir() {
			continue;
		}

		// ── session_dir（含分片的目录）：现行为 .m4s（fMP4），旧会话可能
		// 残留 .ts——两者都算分片目录。
		// ── session_dir (a dir containing segments): currently .m4s
		// (fMP4); legacy sessions may still hold .ts — both count.
		if has_segment_files(&path) {
			super::session::process_dir(&path, pp_pending, state, recorder, retry_pp_error);
			// session_dir 不递归内部 / Don't recurse inside session_dir
			continue;
		}

		// ── 普通子目录，递归扫描 / Regular subdirectory, recurse ──────────────
		scan_and_ensure_meta(
			&path,
			pp_pending,
			state,
			recorder,
			retry_pp_error,
			owned_elsewhere,
		);
	}
}

/// 判断目录内是否直接含有 .m4s 或 .ts 分片文件（即该目录是否为 session_dir）。
///
/// 只检查目录的第一层条目，任一条目扩展名匹配即返回 true；读取失败视为不含分片。
///
/// Determine whether a directory directly contains .m4s or .ts segment files (i.e.
/// whether it is a session_dir).
///
/// Only the directory's first level is inspected; returns true on the first matching
/// extension; read failures count as "no segments".
///
/// Params：
/// - `path` (`&Path`)：待检查的目录路径 / Directory path to inspect
fn has_segment_files(path: &Path) -> bool {
	std::fs::read_dir(path)
		.map(|mut e| {
			e.any(|f| {
				f.ok()
					.map(|f| {
						matches!(
							f.path().extension().and_then(|x| x.to_str()),
							Some("m4s") | Some("ts")
						)
					})
					.unwrap_or(false)
			})
		})
		.unwrap_or(false)
}
