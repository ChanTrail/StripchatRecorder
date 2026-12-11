//! session_dir（含分片的目录）条目的扫描处理 / Scan handling for session_dir entries
//!
//! session_dir 现行为 .m4s（fMP4）分片目录，旧会话可能残留 .ts——两者都算分片目录。
//! 处理规则与视频文件分支一致：录制身份解析与占位、meta 缺失创建、损坏重建、
//! 陈旧状态重新触发、可推断字段修复；区别在于入口额外检查活跃录制锁，
//! 且大小/时间戳推断按目录进行。
//!
//! A session_dir currently holds .m4s (fMP4) segments; legacy sessions may still hold
//! .ts — both count as segment dirs. Handling mirrors the video-file branch: recording
//! identity resolution and reservation, missing-meta creation, corrupt-meta rebuild,
//! stale-status re-triggering, and inferrable-field repair; the differences are the
//! extra live-recording lock check at entry and directory-based size/timestamp
//! inference.

use super::super::model::{META_VERSION, resolve_meta_path};
use super::super::store::{read_meta, write_meta};
use super::active::is_genuinely_active;
use super::create::new_pp_waiting_meta;
use super::repair::repair_meta;
use std::path::{Path, PathBuf};

/// 处理一个 session_dir 条目：按需创建/重建/修复其 meta，并在需要重新触发后处理时
/// 把路径加入 `pp_pending`。
///
/// Handle one session_dir entry: create/rebuild/repair its meta as needed, and push
/// the path onto `pp_pending` when post-processing must be (re-)triggered.
///
/// Params：
/// - `path` (`&Path`)：session_dir 路径（调用方已确认目录内含 .m4s/.ts 分片） /
///   session_dir path (caller has verified it contains .m4s/.ts segments)
/// - `pp_pending` (`&mut Vec<PathBuf>`)：待（重新）触发后处理的路径收集列表 /
///   Collector of paths needing post-processing (re-)triggered
/// - `state` (`&crate::config::app_state::AppState`)：应用状态（pp_queue 占位与追踪） /
///   Application state (pp_queue reservation and tracking)
/// - `recorder` (`&crate::recording::recorder::RecorderManager`)：录制管理器（活跃状态判定） /
///   Recorder manager (genuine-activity determination)
/// - `retry_pp_error` (`bool`)：是否重试 pp_error 状态（仅启动扫描为 true） /
///   Whether to retry pp_error entries (true only for the startup scan)
pub(super) fn process_dir(
	path: &Path,
	pp_pending: &mut Vec<PathBuf>,
	state: &crate::config::app_state::AppState,
	recorder: &crate::recording::recorder::RecorderManager,
	retry_pp_error: bool,
) {
	// session_dir 若被当前进程的活跃录制会话锁定，直接跳过——
	// 不检查也不重建其 meta，避免与录制循环写入 meta 产生竞争。
	//
	// Skip if the session_dir is locked by a live recording session on this process —
	// don't inspect or rebuild its meta at all, avoiding a race with the recording
	// loop's own meta writes.
	// 处于录制结束 → 后处理接手的交接状态时同样跳过。
	// Also skip while in the recording-ended → post-processing handoff state.
	if recorder.is_file_locked(path) || recorder.is_pending_handoff(path) {
		return;
	}

	// 实时解析录制身份并占位，持有到本函数结束（同视频文件分支，A3/A4）
	// Resolve the recording identity live and reserve it until the end of this function
	// (same as the video file branch, A3/A4)
	let Some(meta_path) = resolve_meta_path(path) else {
		return;
	};
	let key = meta_path.to_string_lossy().to_string();
	let Some(_reservation) = state.pp_queue.try_reserve(&key) else {
		return;
	};
	// 占位后复查：目录可能已被合并后删除 / Re-check after reserving: dir may be gone after merge
	if !path.exists() {
		return;
	}
	// 时间戳推断使用目录名（含 '.' 用户名的 session_dir 不被截断）
	// Timestamp inference uses the directory name (session_dirs of dotted usernames
	// aren't truncated)
	let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
	if !meta_path.exists() {
		// meta 缺失：创建 pp_waiting 状态，加入待后处理列表。
		// segment_merge 会自行判断输入是目录（此处）还是文件并相应处理。
		// Meta missing: create pp_waiting status, add to pending list.
		// segment_merge decides on its own whether the input is a directory (here) or a
		// file and handles it accordingly.
		let meta = new_pp_waiting_meta(path, name);
		write_meta(path, &meta);
		tracing::info!(
			"{}",
			crate::tl!("meta.scanCreatedSessionDir", path = path.display())
		);
		pp_pending.push(path.to_path_buf());
	} else if meta_path.exists() && read_meta(path).is_none() {
		// meta 文件存在但 JSON 损坏 → 重建并加入待后处理列表
		// Meta file exists but JSON is corrupt → rebuild and add to pending list
		tracing::warn!(
			"{}",
			crate::tl!("meta.scanCorruptSessionDir", path = path.display())
		);
		let meta = new_pp_waiting_meta(path, name);
		write_meta(path, &meta);
		pp_pending.push(path.to_path_buf());
	} else if let Some(meta) = read_meta(path) {
		// 真实活跃状态跳过（is_file_locked 已在函数入口检查过 recording，
		// 这里只需处理 pp_waiting/pp_running 的 is_tracked 判断）；
		// 陈旧状态需要重新触发后处理，而不是继续等待
		// Genuinely active states are skipped (recording via is_file_locked was
		// already checked at function entry; here we only need pp_waiting/pp_running's
		// is_tracked check); stale states need to be re-triggered, not left waiting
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
					"meta.scanStaleSessionDir",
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
				crate::tl!("meta.scanRetrySessionDir", path = path.display())
			);
			pp_pending.push(path.to_path_buf());
			return;
		}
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
					crate::tl!("meta.scanRepairedSessionDir", path = path.display())
				);
				write_meta(path, &repaired);
			}
			None => {
				// status 非法，无法推断 → 重建为 pp_waiting，触发后处理
				// Invalid status, cannot infer → rebuild as pp_waiting, trigger pp
				tracing::warn!(
					"{}",
					crate::tl!("meta.scanUnrepairableSessionDir", path = path.display())
				);
				write_meta(path, &new_pp_waiting_meta(path, name));
				pp_pending.push(path.to_path_buf());
			}
		}
	}
}
