//! 已验证模块输出提取 / Verified module-output extraction
//!
//! 从 meta 记录的后处理执行结果中挑出当前仍存在于磁盘上的非视频输出，
//! 供录制列表接口向前端提供可信的预览/图片路径。
//! Extracts non-video outputs that still exist on disk from the post-processing
//! execution records in meta, giving the recording-list API trustworthy preview/image
//! paths for the frontend.

use super::pp::{PpExecCode, PpExecutionEntry};
use std::path::Path;

/// 视频文件扩展名列表（用于从模块输出路径中挑出"非视频"的预览图/图片路径）。
/// List of video file extensions (used to pick out "non-video" preview image paths
/// from a module's output paths).
const VIDEO_EXTENSIONS: &[&str] = &["mp4", "mkv", "ts", "avi", "mov"];

/// 从 `pp_execution` 中提取"已验证存在于磁盘上"的模块输出路径，按 module_id 建立映射。
///
/// 前端（`frontend/`）是纯 HTTP 客户端，没有文件系统访问权限，无法自行判断某个
/// 路径当前是否真实存在于磁盘上——因此这一验证必须在后端完成，作为录制列表接口
/// （`list_recordings_inner`）返回数据的一部分，而不是让前端仅凭 meta 中记录的
/// 路径字符串就断定预览图可用。
///
/// 纳入条件（两者都满足）：
/// 1. 节点执行结果码为 `"ok"`（唯一表示真正产出了有效输出的结果码；`done` 表示无
///    输出即终止、`error`/`cancelled` 表示失败、`skipped` 表示未执行）
/// 2. 该输出路径指向的文件**此刻仍然存在**——排除已被后续操作（如 cleanup 模块
///    清理预览图、用户手动删除、磁盘清理工具误删等）删除的陈旧记录
///
/// Extract module output paths that are "verified to currently exist on disk" from
/// `pp_execution`, keyed by module_id.
///
/// The frontend (`frontend/`) is a pure HTTP client with no filesystem access, so it
/// cannot determine on its own whether a given path currently exists on disk — this
/// verification must happen on the backend, as part of the data returned by the
/// recording list endpoint (`list_recordings_inner`), rather than the frontend assuming
/// a preview is available just because meta records a path string for it.
///
/// Inclusion requires both:
/// 1. The node's result code is `"ok"` (the only code indicating genuine valid output;
///    `done` means no output/pipeline terminated, `error`/`cancelled` mean failure,
///    `skipped` means not executed)
/// 2. The file at that output path **currently still exists** — excluding stale records
///    for files removed by a later operation (cleanup module removing the preview,
///    manual user deletion, an external disk-cleanup tool, etc.)
pub fn extract_verified_module_outputs(
	pp_execution: Option<&[PpExecutionEntry]>,
) -> std::collections::HashMap<String, String> {
	let mut result = std::collections::HashMap::new();
	for entry in pp_execution.into_iter().flatten() {
		if entry.result.as_ref().map(|r| &r.code) != Some(&PpExecCode::Ok) {
			continue;
		}
		let non_video = entry.outputs.iter().flatten().find(|p| {
			let lower = p.to_ascii_lowercase();
			!VIDEO_EXTENSIONS
				.iter()
				.any(|ext| lower.ends_with(&format!(".{}", ext)))
		});
		if let Some(path) = non_video
			&& Path::new(path).is_file()
		{
			result.insert(entry.module_id.clone(), path.clone());
		}
	}
	result
}
