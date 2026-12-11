//! 执行期 meta 快照 SSE 推送辅助。
//! Meta snapshot SSE push helper during pipeline execution.
//!
//! 流水线执行期间，节点开始/完成/进度回调都会通过 [`emit_meta_update`]
//! 重新读取 meta 并推送完整快照，让前端无需依赖独立事件字段即可获得完整进度。
//!
//! During pipeline execution, the node start/done/progress callbacks all use
//! [`emit_meta_update`] to re-read meta and push a full snapshot, so the frontend
//! gets the full progress picture without relying on individual event fields.

use crate::core::emitter::Emitter;
use std::sync::Arc;

/// 读取 meta 并通过 SSE 推送快照，让前端无需依赖独立事件字段即可获得完整进度。
///
/// 同时附带 `module_outputs`：从 `meta.pp_execution` 中提取、且已验证路径当前
/// 确实存在于磁盘上的模块输出（如 contact_sheet 预览图），与 `list_recordings`
/// 接口的 `RecordingFile.module_outputs` 使用同一套验证逻辑
/// （[`crate::recording::meta::extract_verified_module_outputs`]）。前端应统一
/// 依据这个已验证字段判断预览图按钮是否显示，无论数据来源于初次加载还是
/// 这里的实时 SSE 快照，都不会出现"路径已记录但文件其实不存在"的情况。
///
/// Read meta and push a snapshot via SSE so the frontend gets the full picture without
/// relying on individual event fields.
///
/// Also includes `module_outputs`: module outputs extracted from `meta.pp_execution`
/// and verified to currently exist on disk (e.g. contact_sheet's preview image),
/// using the exact same verification logic
/// ([`crate::recording::meta::extract_verified_module_outputs`]) as the
/// `list_recordings` endpoint's `RecordingFile.module_outputs`. The frontend should
/// uniformly rely on this verified field to decide whether to show a preview button,
/// so it never shows a stale "path recorded but file doesn't actually exist" state,
/// regardless of whether the data came from the initial load or this real-time SSE
/// snapshot.
pub(super) fn emit_meta_update(
	video_path: &std::path::Path,
	emitter: &Arc<dyn Emitter>,
	path_str: &str,
	old_path: Option<&str>,
) {
	use crate::core::emitter::EmitterExt;
	if let Some(meta) = crate::recording::meta::read_meta(video_path) {
		let module_outputs =
			crate::recording::meta::extract_verified_module_outputs(meta.pp_execution.as_deref());
		emitter.emit(
			"postprocess-meta-update",
			&serde_json::json!({
				"path": path_str,
				"old_path": old_path,
				"meta": meta,
				"module_outputs": module_outputs,
			}),
		);
	}
}
