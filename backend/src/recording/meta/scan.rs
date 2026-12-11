//! Meta 扫描、修复与重建 / Meta Scanning, Repair, and Rebuild
//!
//! 扫描输出目录（及 segment_merge 自定义输出目录），为缺失/损坏/陈旧的 meta 文件
//! 执行创建、修复或重建，并收集需要（重新）触发后处理的路径列表。
//! 不涉及 meta 文件本身的读写原语（见 `super::store`）或调度/清理逻辑
//! （见 `super::maintenance`）。
//!
//! Scans the output directory (and segment_merge's custom output dir) to create, repair,
//! or rebuild meta files that are missing, corrupt, or stale, collecting the list of
//! paths needing post-processing (re-)triggered. Does not implement meta file I/O
//! primitives (see `super::store`) or scheduling/cleanup logic (see `super::maintenance`).
//!
//! ## 子模块划分 / Submodule breakdown
//!
//! - [`ownership`]：扫描前收集"已归属其他 meta"的视频路径快照
//! - [`walk`]：目录递归遍历与条目分类分发
//! - [`video`] / [`session`]：视频文件 / session_dir 条目的创建、修复、重建与重新触发
//! - [`active`]：条目状态"真实活跃"判定（区分活跃任务与陈旧遗留）
//! - [`repair`]：已有 meta 的可推断字段修复
//! - [`create`]：`pp_waiting` 状态 meta 的创建助手
//! - [`dedup`]：待后处理列表按录制身份去重
//! - [`output_dir`]：segment_merge 自定义输出目录提取
//!
//! - [`ownership`]: pre-scan snapshot of video paths "owned by another meta"
//! - [`walk`]: recursive directory walking and entry classification
//! - [`video`] / [`session`]: create/repair/rebuild/re-trigger handling for video file
//!   and session_dir entries
//! - [`active`]: "genuinely active" status determination (live tasks vs stale leftovers)
//! - [`repair`]: repair of inferrable fields on existing metas
//! - [`create`]: creation helper for `pp_waiting` metas
//! - [`dedup`]: deduplication of the pending list by recording identity
//! - [`output_dir`]: extraction of segment_merge's custom output directory

mod active;
mod create;
mod dedup;
mod output_dir;
mod ownership;
mod repair;
mod session;
mod video;
mod walk;

pub use output_dir::segment_merge_output_dir;

use dedup::dedup_by_recording;
use ownership::collect_owned_elsewhere;
use std::path::Path;
use walk::scan_and_ensure_meta;

/// 扫描输出目录（以及可选的额外目录），为所有缺少或版本过旧的 meta 文件执行创建/重建。
///
/// 独立视频文件和 session_dir（含 .ts 分片目录）采用完全一致的处理规则——是否需要
/// 合并交由流水线首节点（segment_merge）自行判断：输入是目录就合并，已经是文件就直传。
/// 本函数只负责判断"是否需要（重新）触发后处理"，不关心输入形态。
///
/// 处理规则（视频文件与 session_dir 通用）：
/// - **meta 缺失或损坏** → 创建 `pp_waiting` 状态的 meta，并加入待后处理列表
/// - **meta 存在但状态陈旧**（`recording`/`pp_waiting`/`pp_running`，且未被本进程追踪，
///   即进程重启前遗留）→ 加入待后处理列表，重新触发流水线
/// - **meta 存在且状态终态**（`finish`/`pp_error`）→ 仅修复可推断字段，不重新触发
/// - **meta 存在但活跃状态被追踪中** → 跳过，不触碰
///
/// `extra_dirs` 传入 segment_merge 模块配置的自定义输出目录。
/// `recorder` 用于判断 session_dir 的 `recording` 状态是否真实活跃
/// （`recorder.is_file_locked`），而非仅凭 meta 中的字符串。
///
/// 返回：需要（重新）触发后处理流水线的路径列表（可能是视频文件，也可能是 session_dir；
/// 调用方直接把该路径同时作为 `initial_path` 和 `video_path` 触发 `run_postprocess_for_path`，
/// 流水线首节点会自行处理合并或直传）。
///
/// Scan the output directory (and optional extra directories) to create/rebuild meta files.
///
/// Standalone video files and session_dirs (directories containing .ts segments) are handled
/// with identical rules — whether merging is needed is decided by the pipeline's first node
/// (segment_merge) itself: merge if the input is a directory, pass through if it's already a file.
/// This function only decides whether post-processing needs to be (re-)triggered, regardless
/// of the input's shape.
///
/// Rules (shared by video files and session_dirs):
/// - **meta missing or corrupt** → create `pp_waiting` meta, add to the pending list
/// - **meta exists but status is stale** (`recording`/`pp_waiting`/`pp_running`, not tracked
///   by this process, i.e. left over from a previous restart) → add to pending, re-trigger
/// - **meta exists with a terminal status** (`finish`/`pp_error`) → repair inferrable fields only
/// - **meta exists and the active status is genuinely tracked** → skip untouched
///
/// `extra_dirs` passes the custom output directory configured in the segment_merge module.
/// `recorder` is used to determine whether a session_dir's `recording` status is genuinely
/// active (`recorder.is_file_locked`), rather than trusting the meta string alone.
///
/// Returns: paths needing post-processing (re-)triggered — either video files or session_dirs;
/// callers pass the path as both `initial_path` and `video_path` to `run_postprocess_for_path`,
/// and the pipeline's first node handles merging or pass-through on its own.
///
/// Params：
/// - `output_dir` (`&Path`)：主输出目录 / Main output directory
/// - `extra_dirs` (`&[&Path]`)：额外扫描目录（segment_merge 自定义输出目录） /
///   Extra directories to scan (segment_merge's custom output dir)
/// - `state` (`&crate::config::app_state::AppState`)：应用状态 / Application state
/// - `recorder` (`&crate::recording::recorder::RecorderManager`)：录制管理器 /
///   Recorder manager
/// - `retry_pp_error` (`bool`)：是否重试 pp_error 状态（仅启动扫描为 true） /
///   Whether to retry pp_error entries (true only for the startup scan)
pub fn ensure_meta_files(
	output_dir: &Path,
	extra_dirs: &[&Path],
	state: &crate::config::app_state::AppState,
	recorder: &crate::recording::recorder::RecorderManager,
	retry_pp_error: bool,
) -> Vec<std::path::PathBuf> {
	let mut pp_pending: Vec<std::path::PathBuf> = Vec::new();

	// 收集"已归属其他 meta"的视频路径快照，供视频文件分支在 meta 缺失时作附加保护
	// （不为其新建 meta、不触发后处理）。
	// Collect the snapshot of video paths "owned by another meta", used by the video-file
	// branch as an extra safeguard when the meta is missing (no new meta, no pp trigger).
	let owned_elsewhere = collect_owned_elsewhere();

	if output_dir.exists() {
		scan_and_ensure_meta(
			output_dir,
			&mut pp_pending,
			state,
			recorder,
			retry_pp_error,
			&owned_elsewhere,
		);
	}
	for dir in extra_dirs {
		if dir.exists() && *dir != output_dir {
			scan_and_ensure_meta(
				dir,
				&mut pp_pending,
				state,
				recorder,
				retry_pp_error,
				&owned_elsewhere,
			);
		}
	}

	// 按录制身份去重：同一录制（session_dir 与合并文件共用一个 meta）只保留一条。
	// Deduplicate by recording identity: keep one entry per recording (session_dir and
	// merged file share one meta).
	dedup_by_recording(&mut pp_pending);

	if !pp_pending.is_empty() {
		tracing::info!(
			"{}",
			crate::tl!("meta.scanPpPending", count = pp_pending.len())
		);
	}

	pp_pending
}
