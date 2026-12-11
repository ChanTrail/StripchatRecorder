//! 视频 meta 持久化模型 / Video meta persistence model
//!
//! 定义写入 `meta/{user}/{stem}.json` 的 `VideoMeta` 及其格式版本常量。
//! Defines `VideoMeta`, persisted as `meta/{user}/{stem}.json`, and its format-version constant.

use super::pp::{PpExecutionEntry, PpNodeProgress};
use serde::{Deserialize, Serialize};

/// 当前 meta 文件格式版本。
/// Current meta file format version.
pub const META_VERSION: u32 = 4;

/// 视频元数据，持久化到 `meta/{stem}.json`。
/// Video metadata persisted to `meta/{stem}.json`.
///
/// `status` 字段记录当前处理阶段：
/// - `"recording"`  — 正在录制
/// - `"pp_waiting"` — 等待后处理
/// - `"pp_running"` — 后处理执行中
/// - `"pp_error"`   — 后处理失败
/// - `"finish"`     — 全部完成
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VideoMeta {
	/// meta 格式版本 / Meta format version
	#[serde(default)]
	pub meta_version: u32,
	/// 当前处理状态 / Current processing status
	pub status: String,
	/// 录制开始时间（RFC 3339）/ Recording start time (RFC 3339)
	pub started_at: String,
	/// 文件大小（字节）/ File size (bytes)
	pub size_bytes: u64,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub video_duration_secs: Option<u64>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub video_resolution: Option<String>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub pp_execution: Option<Vec<PpExecutionEntry>>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub segments_downloaded: Option<u64>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub segments_failed: Option<u64>,
	/// 对应视频文件或 session_dir 的绝对路径（write_meta 自动填入，供孤立清理使用）。
	/// Absolute path of the corresponding video file or session_dir (auto-filled by write_meta,
	/// used for orphaned meta cleanup).
	#[serde(skip_serializing_if = "Option::is_none", default)]
	pub video_path: Option<String>,
	/// 当前正在执行的节点的模块内进度（节点未在执行时为 null）。
	/// 前端应优先读取此字段作为实时进度，而非依赖 SSE 进度事件。
	///
	/// Intra-module progress of the currently executing node (null when no node is running).
	/// Frontend should read this field for real-time progress instead of relying on SSE progress events.
	#[serde(skip_serializing_if = "Option::is_none", default)]
	pub pp_progress: Option<PpNodeProgress>,
}
