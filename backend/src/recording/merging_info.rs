//! 合并中/等待合并目录信息的共享查询 / Shared query for merging/waiting-merge directory info
//!
//! Server 路由与 Desktop 命令的统一实现（此前两端各自实现且字段不一致：Server
//! 缺 `merged_path`/`merge_format`，导致 Server 模式下前端的合并追踪展示失效）。
//! 提取后两端均为薄壳。
//!
//! Unified implementation for the server route and the desktop command (previously
//! implemented separately with divergent fields: the server lacked `merged_path` /
//! `merge_format`, breaking the frontend merge-tracking display in server mode).
//! After extraction both ends are thin shells.

use crate::config::app_state::AppState;
use crate::recording::recorder::RecorderManager;
use serde::Serialize;
use std::sync::Arc;

/// 单个合并/等待合并目录的描述 / Descriptor of one merging or waiting-merge directory
#[derive(Debug, Clone, Serialize)]
pub struct MergingDirEntry {
	/// 分片会话目录绝对路径 / Absolute path of the segment session directory
	pub session_dir: String,
	/// 预期的合并产物路径（按 segment_merge 节点 format 推导）/ Expected merged output path (derived from the segment_merge node format)
	pub merged_path: String,
	/// 合并输出格式 / Merge output format
	pub merge_format: String,
	/// 主播用户名（取目录父级名）/ Streamer username (parent directory name)
	pub username: String,
	/// 会话目录名（不含扩展名语义的路径茎）/ Session directory stem
	pub stem: String,
	/// `merging` 进行中 / `waiting` 等待中 / `merging` in progress / `waiting` queued
	pub status: String,
}

/// 查询当前正在合并与等待合并的分片会话目录列表。
///
/// 合并产物路径与格式取自 pipeline 中 segment_merge 节点的 `format` 参数（默认 mkv）。
///
/// Query the segment session directories currently merging or waiting to merge.
///
/// The merged output path and format are taken from the `format` param of the
/// segment_merge pipeline node (default mkv).
///
/// Params：
/// - `app_state` (`&Arc<AppState>`)：共享应用状态（读取 pipeline）/ Shared application state (for the pipeline)
/// - `recorder` (`&Arc<RecorderManager>`)：录制管理器（持有合并目录集合）/ Recorder manager (holds the merge-dir sets)
pub fn get_merging_dirs_info(
	app_state: &Arc<AppState>,
	recorder: &Arc<RecorderManager>,
) -> Vec<MergingDirEntry> {
	// merge_format 字段现在通过 segment_merge pipeline 节点控制，默认 mkv
	// The merge_format field is now controlled by the segment_merge pipeline node, default mkv
	let merge_format = app_state.get_pipeline().segment_merge_format();

	let make_entry = |path: &std::path::Path, status: &str| {
		let path_str = path.to_string_lossy().to_string();
		let stem = path
			.file_name()
			.and_then(|n| n.to_str())
			.unwrap_or("")
			.to_string();
		let username = path
			.parent()
			.and_then(|p| p.file_name())
			.and_then(|n| n.to_str())
			.unwrap_or("unknown")
			.to_string();
		let parent = path
			.parent()
			.map(|p| p.to_string_lossy().to_string())
			.unwrap_or_default();
		let sep = if path_str.contains('\\') { "\\" } else { "/" };
		let merged_path = format!("{}{}{}.{}", parent, sep, stem, merge_format);
		MergingDirEntry {
			session_dir: path_str,
			merged_path,
			merge_format: merge_format.clone(),
			username,
			stem,
			status: status.to_string(),
		}
	};

	let mut result: Vec<MergingDirEntry> = recorder
		.merging_dirs
		.read()
		.iter()
		.map(|p| make_entry(p, "merging"))
		.collect();
	result.extend(
		recorder
			.waiting_merge_dirs
			.read()
			.iter()
			.map(|p| make_entry(p, "waiting")),
	);
	result
}
