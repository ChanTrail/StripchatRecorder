//! 录制操作路由 handler / Recording operation route handlers

use crate::core::emitter::EmitterExt;
use crate::server::error::{ApiError, ApiResult};
use crate::server::router::ServerState;
use axum::{
	Json,
	extract::{Query, State as AxumState},
	http::{StatusCode, header},
	response::IntoResponse,
};
use serde::Deserialize;
use std::sync::Arc;

/// 录制文件列表（直接序列化结构体，避免 `serde_json::to_value` 构建中间 DOM 树
/// 再二次序列化的双重开销——大库存量下响应体达数 MB，中间层成本占一半以上）。
/// The recordings list (serializes the structs directly, avoiding the double cost of
/// building an intermediate DOM tree with `serde_json::to_value` and then serializing
/// it again — at large-library scale the response body is several MB and the
/// intermediate layer accounts for over half the cost).
pub async fn list_recordings(
	AxumState(s): AxumState<ServerState>,
) -> Result<impl axum::response::IntoResponse, ApiError> {
	let state = Arc::clone(&s.app_state);
	let recorder = Arc::clone(&s.recorder);
	let cache = Arc::clone(&s.recordings_response_cache);
	// TTL 字节缓存 + 单飞：churn 期间事件驱动的重载会把请求速率推到每秒数次，
	// 每次"全量装配 + 序列化数 MB JSON"重复且相同的开销被缓存吸收；并发请求
	// 在互斥锁上等待并共享一次计算（详见 SerializedResponseCache 文档）。
	// TTL bytes cache + single-flight: during churn, event-driven reloads push the
	// request rate to several per second; the repeated identical cost of
	// "full assembly + serializing multi-MB JSON" is absorbed by the cache, and
	// concurrent requests wait on the mutex and share a single computation
	// (see SerializedResponseCache docs).
	let bytes = tokio::task::spawn_blocking(move || {
		cache.get_or_compute(|| {
			let files = crate::recording::service::list_recordings_inner(&state, &recorder)?;
			serde_json::to_vec(&files).map_err(std::io::Error::other)
		})
	})
	.await
	.map_err(|e| ApiError(e.to_string()))?
	.map_err(|e| ApiError(e.to_string()))?;
	// 字节已是序列化好的 JSON，直接按 application/json 返回，避免二次解析/序列化
	// The bytes are already-serialized JSON — serve them verbatim as
	// application/json, avoiding a second parse/serialize round-trip
	// `Bytes` 实现了 IntoResponse 所需的 Body 转换，克隆句柄零拷贝
	// `Bytes` converts into the response body with zero-copy handle clones
	Ok((
		[(axum::http::header::CONTENT_TYPE, "application/json")],
		bytes,
	))
}

pub async fn get_merging_dirs_handler(
	AxumState(s): AxumState<ServerState>,
) -> ApiResult<serde_json::Value> {
	// 核心逻辑在 lib 层共享实现（含 merged_path/merge_format），两端薄壳。
	// The core logic lives in the shared lib implementation (including
	// merged_path/merge_format); both ends are thin shells.
	let entries = crate::recording::merging_info::get_merging_dirs_info(&s.app_state, &s.recorder);
	Ok(Json(
		serde_json::to_value(entries).unwrap_or_else(|_| serde_json::json!([])),
	))
}

#[derive(Deserialize)]
pub struct PathBody {
	pub path: String,
}

pub async fn delete_recording(
	AxumState(s): AxumState<ServerState>,
	Json(body): Json<PathBody>,
) -> ApiResult<serde_json::Value> {
	let recorder = Arc::clone(&s.recorder);
	let state = Arc::clone(&s.app_state);
	let path = body.path.clone();
	let outcome = tokio::task::spawn_blocking(move || {
		crate::recording::service::delete_recording_inner(&path, &recorder, &state)
	})
	.await
	.map_err(|e| ApiError(e.to_string()))?
	.map_err(ApiError::from)?;
	// 只有本次请求实际删除时才广播；已被其他请求删除时不重复广播，避免其他客户端
	// 误报"已被其他客户端删除"。两种结果都返回成功
	// Broadcast only when this request actually deleted it; when another request already
	// did, don't broadcast again so other clients don't falsely report "deleted by another
	// client". Both outcomes return success
	if outcome == crate::recording::service::DeleteOutcome::Deleted {
		s.emitter.emit(
			"recording-deleted",
			&serde_json::json!({ "path": body.path }),
		);
	}
	Ok(Json(serde_json::json!({ "ok": true })))
}

pub async fn open_recording(Json(body): Json<PathBody>) -> ApiResult<serde_json::Value> {
	Ok(Json(serde_json::json!({ "path": body.path })))
}

pub async fn open_output_dir(AxumState(s): AxumState<ServerState>) -> ApiResult<serde_json::Value> {
	let settings = s.app_state.get_settings();
	Ok(Json(serde_json::json!({ "path": settings.output_dir })))
}

#[derive(Deserialize)]
pub struct FileQuery {
	/// 录制的视频路径（meta 的主键，与 `RecordingFile.path` 一致）
	/// The recording's video path (meta's primary key, matches `RecordingFile.path`)
	pub video_path: String,
	/// 要获取的模块输出所属的 module_id（如 "contact_sheet"）
	/// The module_id whose output is being requested (e.g. "contact_sheet")
	pub module_id: String,
}

/// 提供模块输出文件（如 contact_sheet 生成的预览图）的静态文件服务。
///
/// 不接受任意文件路径作为输入，而是接受 `(video_path, module_id)`，在服务端通过
/// meta 查出该模块此刻真正的、已验证存在的输出路径（与 `RecordingFile.module_outputs`
/// / SSE `postprocess-meta-update.module_outputs` 完全同一套逻辑，见
/// [`crate::recording::meta::extract_verified_module_outputs`]）。
///
/// 这样设计的原因：此前的实现接受任意 `path` 参数，用 `canonicalize` +
/// `starts_with(output_dir)` 校验请求路径必须落在配置的输出目录内——但 segment_merge
/// 等模块支持自定义输出目录参数（`output_dir`），一旦用户配置了与 `settings.output_dir`
/// 不同的合并输出目录，contact_sheet 等下游模块的产物自然也会落在这个自定义目录下，
/// 导致校验以"access denied"失败，预览图无法加载。改为通过 meta 解析而非直接校验
/// 目录边界后，不再关心文件实际存放在哪个目录，只关心它是否是某次录制某个模块
/// 当前真实存在的合法输出——从根源上不受任何自定义输出目录设置的影响。
///
/// Serves a static file for a module's output (e.g. contact_sheet's generated preview
/// image).
///
/// Does not accept an arbitrary file path as input; instead accepts
/// `(video_path, module_id)`, and resolves that module's currently real,
/// verified-to-exist output path server-side via meta (the exact same logic as
/// `RecordingFile.module_outputs` / the SSE `postprocess-meta-update.module_outputs`,
/// see [`crate::recording::meta::extract_verified_module_outputs`]).
///
/// Why this design: the previous implementation accepted an arbitrary `path` parameter
/// and validated it with `canonicalize` + `starts_with(output_dir)`, requiring the
/// requested path to fall within the configured output directory — but modules like
/// segment_merge support a custom output directory param (`output_dir`); once a user
/// configures a merge output directory different from `settings.output_dir`, downstream
/// modules like contact_sheet naturally produce their output under that custom
/// directory too, causing the boundary check to fail with "access denied" and the
/// preview to never load. By resolving through meta instead of validating a directory
/// boundary directly, it no longer matters which directory the file actually lives in —
/// only whether it's a genuinely current, legitimate output of a specific module for a
/// specific recording — which is unaffected by any custom output directory setting.
pub async fn serve_output_file(Query(q): Query<FileQuery>) -> impl IntoResponse {
	// meta 读取、输出验证与整个文件体的读取都是同步 IO——预览图可达 MB 级，
	// 磁盘被后处理占满时在 async worker 上读取会卡住 worker、拖慢全部并发请求，
	// 因此整体移入 blocking 线程
	// The meta read, output verification and the whole file-body read are all
	// synchronous IO — preview images can reach MB scale, and reading them on an
	// async worker while the disk is saturated by post-processing parks the worker
	// and slows every concurrent request, so the whole body moves onto a blocking thread
	tokio::task::spawn_blocking(move || {
		let video_path = std::path::Path::new(&q.video_path);
		let meta = match crate::recording::meta::read_meta(video_path) {
			Some(m) => m,
			None => return (StatusCode::NOT_FOUND, "recording not found").into_response(),
		};
		let outputs =
			crate::recording::meta::extract_verified_module_outputs(meta.pp_execution.as_deref());
		let output_path = match outputs.get(&q.module_id) {
			Some(p) => p.clone(),
			None => return (StatusCode::NOT_FOUND, "module output not found").into_response(),
		};

		let data = match std::fs::read(&output_path) {
			Ok(d) => d,
			Err(_) => return (StatusCode::NOT_FOUND, "file not found").into_response(),
		};

		let ext = std::path::Path::new(&output_path)
			.extension()
			.and_then(|e| e.to_str())
			.unwrap_or("");
		let mime = match ext {
			"webp" => "image/webp",
			"jpg" | "jpeg" => "image/jpeg",
			"png" => "image/png",
			_ => "application/octet-stream",
		};

		([(header::CONTENT_TYPE, mime)], data).into_response()
	})
	.await
	.unwrap_or_else(|_| (StatusCode::INTERNAL_SERVER_ERROR, "task failed").into_response())
}
