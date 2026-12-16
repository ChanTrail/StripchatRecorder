//! 主播相关路由 handler / Streamer-related route handlers

use crate::core::emitter::EmitterExt;
use crate::server::error::{ApiError, ApiResult};
use crate::server::router::ServerState;
use axum::{
	Json,
	extract::{Path, Query, State as AxumState},
};
use serde::Deserialize;
use std::sync::Arc;

pub async fn list_streamers(AxumState(s): AxumState<ServerState>) -> ApiResult<serde_json::Value> {
	let streamers = s.app_state.get_streamers();

	let has_any_status = streamers
		.iter()
		.any(|st| s.monitor.get_status(&st.username).is_some());
	if !has_any_status && !streamers.is_empty() {
		let monitor = Arc::clone(&s.monitor);
		let emitter = Arc::clone(&s.emitter);
		tokio::spawn(async move {
			monitor.poll_all_with_emitter(&emitter).await;
		});
	}

	let result: Vec<serde_json::Value> = streamers
		.into_iter()
		.map(|st| {
			let status = s.monitor.get_status(&st.username);
			serde_json::json!({
				"username": st.username,
				"auto_record": st.auto_record,
				"added_at": st.added_at,
				"is_online": status.as_ref().map(|s| s.is_online).unwrap_or(false),
				"is_recording": s.recorder.is_recording(&st.username),
				"is_recordable": status.as_ref().map(|s| s.is_recordable).unwrap_or(false),
				"status": status.as_ref().map(|s| s.status.clone()).unwrap_or_default(),
				"thumbnail_url": status.and_then(|s| s.thumbnail_url),
			})
		})
		.collect();
	Ok(Json(serde_json::Value::Array(result)))
}

#[derive(Deserialize)]
pub struct AddStreamerBody {
	/// 支持单个用户名（兼容旧调用方）或多个用户名列表。
	/// Accepts a single username (for backward compatibility) or a list.
	pub usernames: Vec<String>,
}

pub async fn add_streamer(
	AxumState(s): AxumState<ServerState>,
	Json(body): Json<AddStreamerBody>,
) -> ApiResult<serde_json::Value> {
	// 核心流程在 lib 层共享实现（`platform::monitor::add_streamers_flow`），
	// Server 路由与 Desktop 命令均为薄壳——行为差异在结构上不可能再产生。
	// The core flow lives in the shared lib implementation
	// (`platform::monitor::add_streamers_flow`); the server route and the desktop
	// command are thin shells — behavioral divergence is structurally impossible.
	let outcome = crate::platform::monitor::add_streamers_flow(
		&s.app_state,
		&s.monitor,
		&s.emitter,
		body.usernames,
	)
	.await
	.map_err(|e| ApiError(e.to_string()))?;

	Ok(Json(serde_json::to_value(outcome).unwrap_or_else(
		|_| serde_json::json!({ "total": 0, "success": 0, "skipped": 0, "failed": 0 }),
	)))
}

pub async fn remove_streamer(
	AxumState(s): AxumState<ServerState>,
	Path(name): Path<String>,
) -> ApiResult<serde_json::Value> {
	if s.recorder.is_recording(&name) {
		s.recorder
			.stop_recording(&name)
			.await
			.map_err(ApiError::from)?;
	}
	let settings = s.app_state.get_settings();

	// 删除该主播的磁盘数据（分片目录、meta 子目录、合并输出）。
	// 历史实现在此同步递归删除——大目录（可能几十 GB）会在 async worker 上阻塞数分钟。
	// 现在统一走 lib 层的异步删除：调用线程只做一次目录枚举（平铺模式）与路径计算，
	// 实际删除在后台线程以 rename-trash 模式执行，响应即时返回；meta 目录被原子
	// rename 后录制立即从列表消失，崩溃残留的 trash 由输出目录维护任务清扫。
	//
	// Remove the streamer's on-disk data (segment directory, meta subdirectory, merged
	// outputs). The historical implementation deleted recursively and synchronously
	// here — large directories (potentially tens of GB) could park an async worker for
	// minutes. This now goes through the shared async deletion in the lib: the calling
	// thread only performs one directory enumeration (flat mode) plus path computation;
	// actual deletion runs on a background thread in rename-trash mode and the response
	// returns immediately. Recordings disappear from the list as soon as the meta
	// directory is atomically renamed; crash leftovers are swept by the output-directory
	// maintenance task.
	let pipeline = s.app_state.get_pipeline();
	let merge_node = pipeline.nodes.iter().find(|n| {
		(n.module_id == crate::postprocess::pipeline::SEGMENT_MERGE_MODULE_ID) && n.enabled
	});
	let merge_output_dir = merge_node.and_then(|node| {
		node.params
			.get("output_dir")
			.and_then(|v| v.as_str())
			.map(|s| s.trim())
			.filter(|s| !s.is_empty())
			.map(std::path::PathBuf::from)
	});
	let split_by_streamer = merge_node
		.and_then(|node| node.params.get("split_by_streamer"))
		.and_then(|v| v.as_bool())
		.unwrap_or(false);
	let merge_format = merge_node
		.and_then(|node| node.params.get("format"))
		.and_then(|v| v.as_str())
		.unwrap_or("mkv");

	let targets = crate::recording::streamer_data::collect_streamer_data_targets(
		std::path::Path::new(&settings.output_dir),
		&crate::recording::meta::meta_dir(),
		merge_output_dir.as_deref(),
		split_by_streamer,
		merge_format,
		&name,
	);
	crate::recording::streamer_data::spawn_streamer_data_deletion(targets, name.clone());

	s.app_state.remove_streamer(&name).map_err(ApiError::from)?;
	// 清除 monitor 内存 dead 集合，避免重新添加同名主播后仍被跳过
	// Clear monitor in-memory dead set so re-adding the same username isn't skipped
	s.monitor.dead_streamers.write().remove(&name);
	s.emitter
		.emit("streamer-removed", &serde_json::json!({ "username": name }));
	Ok(Json(serde_json::json!({ "ok": true })))
}

#[derive(Deserialize)]
pub struct AutoRecordBody {
	pub enabled: bool,
}

pub async fn set_auto_record(
	AxumState(s): AxumState<ServerState>,
	Path(name): Path<String>,
	Json(body): Json<AutoRecordBody>,
) -> ApiResult<serde_json::Value> {
	s.app_state
		.set_auto_record(&name, body.enabled)
		.map_err(ApiError::from)?;
	s.emitter.emit(
		"auto-record-changed",
		&serde_json::json!({ "username": name, "enabled": body.enabled }),
	);
	Ok(Json(serde_json::json!({ "ok": true })))
}

pub async fn start_recording(
	AxumState(s): AxumState<ServerState>,
	Path(name): Path<String>,
) -> ApiResult<serde_json::Value> {
	let playlist_url = if let Some(url) = s.monitor.get_cached_playlist_url(&name) {
		url
	} else {
		let settings = s.app_state.get_settings();
		let api = crate::platform::stripchat::StripchatApi::new_api_only(
			settings.api_proxy_url.as_deref(),
			settings.cdn_proxy_url.as_deref(),
			settings.sc_mirror_url.as_deref(),
			Some(settings.sc_mirror_scheme.as_str()),
			settings.ech_enabled,
		)
		.map_err(ApiError::from)?
		.with_mouflon_keys(s.app_state.get_mouflon_keys())
		.with_resolution_selection(
			settings.preferred_resolution,
			&settings.resolution_preference,
		)
		.with_codec_selection(&settings.preferred_codec);
		let info = api
			.get_stream_info(&name, true, None, false)
			.await
			.map_err(ApiError::from)?;
		info.playlist_url
			.ok_or_else(|| ApiError(format!("Stream offline: {}", name)))?
	};
	let path = s
		.recorder
		.start_recording_with_emitter(&name, &playlist_url, Arc::clone(&s.emitter))
		.await
		.map_err(ApiError::from)?;
	Ok(Json(serde_json::json!({ "path": path })))
}

pub async fn stop_recording(
	AxumState(s): AxumState<ServerState>,
	Path(name): Path<String>,
) -> ApiResult<serde_json::Value> {
	let _ = s.app_state.set_auto_record(&name, false);
	s.emitter.emit(
		"auto-record-changed",
		&serde_json::json!({ "username": name, "enabled": false }),
	);
	s.recorder
		.stop_recording(&name)
		.await
		.map_err(ApiError::from)?;
	Ok(Json(serde_json::json!({ "ok": true })))
}

pub async fn verify_streamer(
	AxumState(s): AxumState<ServerState>,
	Path(name): Path<String>,
) -> ApiResult<serde_json::Value> {
	let settings = s.app_state.get_settings();
	let api = crate::platform::stripchat::StripchatApi::new_api_only(
		settings.api_proxy_url.as_deref(),
		settings.cdn_proxy_url.as_deref(),
		settings.sc_mirror_url.as_deref(),
		Some(settings.sc_mirror_scheme.as_str()),
		settings.ech_enabled,
	)
	.map_err(ApiError::from)?;
	match api.verify_user_exists(&name).await {
		Ok(_) => Ok(Json(serde_json::json!({ "exists": true }))),
		Err(crate::core::error::AppError::UserNotFound(_)) => {
			Ok(Json(serde_json::json!({ "exists": false })))
		}
		Err(e) => Err(ApiError(e.to_string())),
	}
}

/// SC 官方分类列表查询参数 / Query params for the official SC category list
#[derive(Deserialize)]
pub struct ScModelsQuery {
	/// 一级分类 girls|couples|men|trans / Top-level category girls|couples|men|trans
	pub primary_tag: Option<String>,
	/// 二级标签 slug（filterGroupTags）/ Second-level tag slug (filterGroupTags)
	pub tag: Option<String>,
	/// 排序 stripRanking|trending / Sort order stripRanking|trending
	pub sort_by: Option<String>,
	/// 分页偏移 / Pagination offset
	pub offset: Option<u32>,
	/// 每页数量 / Page size
	pub limit: Option<u32>,
	/// 仅带互动玩具（服务端过滤）/ Toyed streamers only (server-side filter)
	pub toy_only: Option<bool>,
}

/// GET /api/sc/models — SC 官方分类浏览列表（供「StripChat」页无限滚动）。
/// StripchatApi::list_models 内部做参数白名单钳制。
///
/// GET /api/sc/models — the official SC category browse list (feeds the
/// StripChat page's infinite scroll). StripchatApi::list_models clamps all
/// params internally.
pub async fn list_sc_models(
	AxumState(s): AxumState<ServerState>,
	Query(q): Query<ScModelsQuery>,
) -> ApiResult<serde_json::Value> {
	let settings = s.app_state.get_settings();
	// 浏览页专用镜像/代理（sc_browse_*），与主 API 设置相互独立
	// Browse-page mirror/proxy (sc_browse_*), independent from the main API settings
	let api = crate::platform::stripchat::StripchatApi::new_for_browse(&settings)
		.map_err(ApiError::from)?;
	let json = api
		.list_models(
			q.primary_tag.as_deref().unwrap_or("girls"),
			q.tag.as_deref(),
			q.sort_by.as_deref().unwrap_or("stripRanking"),
			q.offset.unwrap_or(0),
			q.limit.unwrap_or(40),
			q.toy_only.unwrap_or(false),
		)
		.await
		.map_err(ApiError::from)?;
	Ok(Json(json))
}
