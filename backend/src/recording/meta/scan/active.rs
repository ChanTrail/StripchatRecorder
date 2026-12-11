//! 条目状态"真实活跃"判定 / "Genuinely active" determination for entry statuses
//!
//! 区分 meta 中记录的状态是本进程真实在跑的活跃任务，还是进程异常退出遗留的
//! 陈旧状态——只有后者才需要扫描重新触发后处理。视频文件分支与 session_dir
//! 分支共用本判定。
//!
//! Distinguishes statuses backed by a genuinely live task of this process from stale
//! leftovers of an abnormal exit — only the latter should be re-triggered by the scan.
//! Shared by the video-file and session_dir branches.

use super::super::model::recording_stem;
use std::path::Path;

/// 判断某路径当前状态是否"真实活跃"（不应被本次扫描触碰或重新触发）。
///
/// - "recording"：仅当该路径确实被当前进程的活跃录制会话锁定时才算真实活跃
///   （`recorder.is_file_locked`）。若进程崩溃重启，session_dir 的 meta 可能还
///   停留在 "recording"，但已没有任何活跃会话——此时应视为陈旧状态。
/// - "pp_waiting" / "pp_running"：由 pp_queue 管理，用 `is_tracked` 区分
///   真实活跃（本进程内存中确实有记录）与陈旧状态（上次异常退出遗留，无人追踪）。
///
///   注意：pp_queue 追踪的 key 是最初传入 run_postprocess_for_path 的 video_path
///   字符串（session_dir 或原始视频路径）。segment_merge 完成后会在磁盘上生成同名视频
///   文件，scan 此时可能扫描到这个新文件，用新文件路径查 is_tracked 会找不到，
///   因为队列里存的仍是原始路径。因此对 pp_waiting/pp_running，需要额外用
///   meta.video_path（后处理正在使用的权威路径）做兜底查询，两者任一被追踪即视为
///   真实活跃。
///
/// Determine whether a path's current status is "genuinely active" (should not be
/// touched or re-triggered by this scan).
///
/// - "recording": genuinely active only if the path is actually locked by a live
///   recording session (`recorder.is_file_locked`). After a crash/restart, a session_dir's
///   meta may still say "recording" even though no session is actually live — that's stale.
/// - "pp_waiting" / "pp_running": managed by pp_queue; `is_tracked` distinguishes
///   genuinely active (has an in-memory record) from stale (leftover from a previous
///   abnormal exit, untracked).
///
///   Important: the key stored in pp_queue is the video_path string originally passed to
///   run_postprocess_for_path (either a session_dir or the original video file path).
///   After segment_merge completes it creates a same-stem video file on disk, which a
///   concurrent scan may encounter; looking up that new file path via is_tracked returns
///   false because the queue still holds the original path. Therefore, for pp_waiting/
///   pp_running we also fall back to checking meta.video_path (the authoritative path
///   used by the active post-processing task) — the status is genuinely active if either
///   path is tracked.
///
/// 现在的权威判断在条目入口处：扫描在读写每个条目的 meta 前用录制身份
/// （`resolve_meta_path`，即 `recording_key`）调用 `pp_queue.try_reserve`，已被 claim
/// （排队/执行中）的录制占位失败而直接跳过；session_dir 与合并文件共用同一 meta，
/// 因此任一路径都能命中。调用本函数时该条目的占位已成功，说明此刻没有 claim，
/// 所以这里不再查询 `is_recording_active`（否则会被自己的占位命中而误判为活跃）。
/// "recording" 还需把录制结束 → 后处理接手的交接状态（`is_pending_handoff`）视为活跃。
/// 下方基于 is_tracked 的三条启发式仅作兜底保留。
///
/// The authoritative check now happens at each entry: before reading/writing an entry's
/// meta the scan calls `pp_queue.try_reserve` with the recording identity
/// (`resolve_meta_path`, i.e. `recording_key`); a claimed (queued/running) recording fails
/// the reservation and is skipped. A session_dir and its merged file share one meta, so
/// either path hits. When this function runs the entry's reservation has succeeded, meaning
/// there is no claim right now, so `is_recording_active` is no longer queried here (it would
/// match our own reservation and misreport the entry as active). For "recording", the
/// recording-ended → post-processing handoff state (`is_pending_handoff`) also counts as
/// active. The three is_tracked-based heuristics below are kept only as a fallback.
///
/// Params：
/// - `state` (`&crate::config::app_state::AppState`)：应用状态（访问 pp_queue 追踪表） /
///   Application state (accesses the pp_queue tracking table)
/// - `recorder` (`&crate::recording::recorder::RecorderManager`)：录制管理器（判断文件锁与交接状态） /
///   Recorder manager (checks file locks and handoff state)
/// - `path` (`&Path`)：被扫描的视频文件或 session_dir 路径 /
///   Scanned video file or session_dir path
/// - `status` (`&str`)：meta 中记录的当前状态 / Current status recorded in the meta
/// - `meta_video_path` (`Option<&str>`)：meta.video_path（后处理权威路径，兜底查询用） /
///   meta.video_path (authoritative post-processing path, used as fallback lookup)
pub(super) fn is_genuinely_active(
	state: &crate::config::app_state::AppState,
	recorder: &crate::recording::recorder::RecorderManager,
	path: &Path,
	status: &str,
	meta_video_path: Option<&str>,
) -> bool {
	match status {
		"recording" => recorder.is_file_locked(path) || recorder.is_pending_handoff(path),
		"pp_waiting" | "pp_running" => {
			// 兜底：先查当前扫描路径，找不到再用 meta.video_path
			// Fallback: check the scanned path first, then meta.video_path
			if state.pp_queue.is_tracked(&path.to_string_lossy()) {
				return true;
			}
			if let Some(vp) = meta_video_path
				&& state.pp_queue.is_tracked(vp)
			{
				return true;
			}
			// 若扫描的是视频文件（有扩展名），还需检查同名的 session_dir 是否在追踪中。
			// segment_merge 完成前后处理以 session_dir 路径为 key 入队；segment_merge 完成后
			// meta.video_path 已更新为 .mkv，但 pp_queue 里的 key 仍是 session_dir，
			// 若不检查 session_dir，scan 扫到 .mkv 时会误判为陈旧而重复触发后处理。
			//
			// If scanning a video file (has an extension), also check if the corresponding
			// session_dir (same parent and stem, no extension) is tracked.
			// Post-processing is queued with the session_dir path as key; after segment_merge
			// meta.video_path switches to .mkv, but the pp_queue key remains the session_dir.
			// Without this check, scanning a .mkv would be misclassified as stale and
			// trigger a duplicate post-processing run.
			if path.extension().is_some()
				&& let (Some(parent), Some(stem)) = (path.parent(), recording_stem(path))
			{
				let session_dir = parent.join(stem);
				if state.pp_queue.is_tracked(&session_dir.to_string_lossy()) {
					return true;
				}
			}
			false
		}
		_ => false,
	}
}
