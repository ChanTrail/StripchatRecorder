//! 主播管理命令 / Streamer management commands
//!
//! 主播列表的查询、批量添加、移除，自动录制开关，手动开始/停止录制，
//! 用户名校验，以及 StripChat 官方分类浏览列表与"系统播放器打开转发流"。
//! 语义对应 server 模式下的主播相关 HTTP 路由。
//!
//! Listing, batch-adding and removing streamers, toggling auto-record, manual
//! start/stop recording, username verification, plus the official StripChat
//! category browse list and "open relay stream in the system player".
//! Semantics mirror the streamer-related HTTP routes in server mode.

use super::{CmdResult, map_err};
use crate::state::DesktopState;
use std::sync::Arc;
use tauri::State;

use stripchat_recorder_lib::{
	core::{emitter::EmitterExt, error::AppError},
	platform::stripchat::StripchatApi,
};

/// 列出全部主播及其在线/录制状态；尚无任何状态缓存时在后台触发一次全量轮询。
///
/// List all streamers with their online/recording status; when no status has
/// been cached yet, a full poll is triggered in the background.
///
/// Params：
/// - `state` (`State<'_, DesktopState>`)：桌面端全局状态 / Desktop global state
#[tauri::command]
pub async fn list_streamers(state: State<'_, DesktopState>) -> CmdResult<serde_json::Value> {
	let streamers = state.app_state.get_streamers();
	let has_any_status = streamers
		.iter()
		.any(|s| state.monitor.get_status(&s.username).is_some());

	if !has_any_status && !streamers.is_empty() {
		let monitor = Arc::clone(&state.monitor);
		let emitter = Arc::clone(&state.emitter);
		tokio::spawn(async move {
			monitor.poll_all_with_emitter(&emitter).await;
		});
	}

	let result: Vec<serde_json::Value> = streamers
		.into_iter()
		.map(|s| {
			let status = state.monitor.get_status(&s.username);
			serde_json::json!({
				"username": s.username,
				"auto_record": s.auto_record,
				"added_at": s.added_at,
				"is_online": status.as_ref().map(|st| st.is_online).unwrap_or(false),
				"is_recording": state.recorder.is_recording(&s.username),
				"is_recordable": status.as_ref().map(|st| st.is_recordable).unwrap_or(false),
				"status": status.as_ref().map(|st| st.status.clone()).unwrap_or_default(),
				"thumbnail_url": status.and_then(|st| st.thumbnail_url),
			})
		})
		.collect();
	Ok(serde_json::Value::Array(result))
}

/// 批量添加主播（薄壳）：核心流程在 lib 层 `platform::monitor::add_streamers_flow`
/// 共享实现，与 Server 行为完全一致（进度事件完整 payload、CGF 排班后台拉取、
/// 完成后统一一次全量轮询、`verify_user_exists` 验证、输入去重）。
///
/// Batch-add streamers (thin shell): the core flow lives in the shared lib
/// implementation `platform::monitor::add_streamers_flow` and behaves exactly as
/// the server does (full progress payload, background CGF schedule fetch, one
/// consolidated full poll after completion, `verify_user_exists` validation,
/// input dedup).
///
/// Params：
/// - `usernames` (`Vec<String>`)：待添加的主播用户名列表 / Streamer usernames to add
/// - `state` (`State<'_, DesktopState>`)：桌面端全局状态 / Desktop global state
#[tauri::command]
pub async fn add_streamer(
	usernames: Vec<String>,
	state: State<'_, DesktopState>,
) -> CmdResult<serde_json::Value> {
	let outcome = stripchat_recorder_lib::platform::monitor::add_streamers_flow(
		&state.app_state,
		&state.monitor,
		&state.emitter,
		usernames,
	)
	.await
	.map_err(|e| e.to_string())?;
	serde_json::to_value(outcome).map_err(|e| e.to_string())
}
// 移除主播：正在录制时先停止录制，后台删除磁盘数据（分片目录、meta 子目录、
/// 合并输出），然后删除配置并推送 `streamer-removed` 事件。
///
/// 磁盘删除与 Server 路由统一走 lib 层异步删除（rename-trash 模式，响应即时返回）。
/// 此前 Desktop 端不删除任何文件，导致主播数据永久残留——本实现补齐该行为差异。
///
/// Remove a streamer: an active recording is stopped first, the on-disk data
/// (segment directory, meta subdirectory, merged outputs) is deleted in the
/// background, then the streamer is removed from the config and `streamer-removed`
/// is emitted.
///
/// Disk deletion shares the lib's async deletion with the server route (rename-trash
/// mode; the response returns immediately). Previously the desktop side deleted no
/// files at all, leaving streamer data orphaned forever — this implementation closes
/// that behavioral gap.
///
/// Params：
/// - `username` (`String`)：主播用户名 / Streamer username
/// - `state` (`State<'_, DesktopState>`)：桌面端全局状态 / Desktop global state
#[tauri::command]
pub async fn remove_streamer(
	username: String,
	state: State<'_, DesktopState>,
) -> CmdResult<serde_json::Value> {
	if state.recorder.is_recording(&username) {
		state
			.recorder
			.stop_recording(&username)
			.await
			.map_err(map_err)?;
	}

	// 计算删除目标并后台执行（与 server 路由相同的覆盖范围与语义）
	// Compute deletion targets and execute in the background (same coverage and
	// semantics as the server route)
	let settings = state.app_state.get_settings();
	let pipeline = state.app_state.get_pipeline();
	let merge_node = pipeline.nodes.iter().find(|n| {
		(n.module_id == stripchat_recorder_lib::postprocess::pipeline::SEGMENT_MERGE_MODULE_ID)
			&& n.enabled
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

	let targets = stripchat_recorder_lib::recording::streamer_data::collect_streamer_data_targets(
		std::path::Path::new(&settings.output_dir),
		&stripchat_recorder_lib::recording::meta::meta_dir(),
		merge_output_dir.as_deref(),
		split_by_streamer,
		merge_format,
		&username,
	);
	stripchat_recorder_lib::recording::streamer_data::spawn_streamer_data_deletion(
		targets,
		username.clone(),
	);

	state
		.app_state
		.remove_streamer(&username)
		.map_err(map_err)?;
	state.emitter.emit(
		"streamer-removed",
		&serde_json::json!({ "username": username }),
	);
	Ok(serde_json::json!({ "ok": true }))
}

/// 设置主播的自动录制开关，并推送 `auto-record-changed` 事件。
///
/// Set a streamer's auto-record flag and emit `auto-record-changed`.
///
/// Params：
/// - `username` (`String`)：主播用户名 / Streamer username
/// - `enabled` (`bool`)：是否开启自动录制 / Whether auto-record is enabled
/// - `state` (`State<'_, DesktopState>`)：桌面端全局状态 / Desktop global state
#[tauri::command]
pub async fn set_auto_record(
	username: String,
	enabled: bool,
	state: State<'_, DesktopState>,
) -> CmdResult<serde_json::Value> {
	state
		.app_state
		.set_auto_record(&username, enabled)
		.map_err(map_err)?;
	state.emitter.emit(
		"auto-record-changed",
		&serde_json::json!({ "username": username, "enabled": enabled }),
	);
	Ok(serde_json::json!({ "ok": true }))
}

/// 手动开始录制：优先使用监控器缓存的播放列表 URL，否则按设置实时获取流信息
/// （分辨率与编码选择与 Server 路由一致），返回录制文件路径。
///
/// Manually start recording: prefers the monitor's cached playlist URL,
/// otherwise fetches stream info live per the settings (resolution/codec
/// selection matches the Server route); returns the recording path.
///
/// Params：
/// - `username` (`String`)：主播用户名 / Streamer username
/// - `state` (`State<'_, DesktopState>`)：桌面端全局状态 / Desktop global state
#[tauri::command]
pub async fn start_recording(
	username: String,
	state: State<'_, DesktopState>,
) -> CmdResult<serde_json::Value> {
	let playlist_url = if let Some(url) = state.monitor.get_cached_playlist_url(&username) {
		url
	} else {
		let settings = state.app_state.get_settings();
		let api = StripchatApi::new_api_only(
			settings.api_proxy_url.as_deref(),
			settings.cdn_proxy_url.as_deref(),
			settings.sc_mirror_url.as_deref(),
			Some(settings.sc_mirror_scheme.as_str()),
			settings.ech_enabled,
		)
		.map_err(map_err)?
		.with_mouflon_keys(state.app_state.get_mouflon_keys())
		// 与 Server 的 start_recording 路由一致：按设置选择分辨率与编码
		// Same as the Server start_recording route: select resolution and codec from the settings
		.with_resolution_selection(
			settings.preferred_resolution,
			&settings.resolution_preference,
		)
		.with_codec_selection(&settings.preferred_codec);
		let info = api
			.get_stream_info(&username, true, None, false)
			.await
			.map_err(map_err)?;
		info.playlist_url
			.ok_or_else(|| format!("Stream offline: {}", username))?
	};
	let path = state
		.recorder
		.start_recording_with_emitter(&username, &playlist_url, Arc::clone(&state.emitter))
		.await
		.map_err(map_err)?;
	Ok(serde_json::json!({ "path": path }))
}

/// 手动停止录制：同时关闭该主播的自动录制，并推送 `auto-record-changed` 事件。
///
/// Manually stop recording: also turns off the streamer's auto-record and
/// emits `auto-record-changed`.
///
/// Params：
/// - `username` (`String`)：主播用户名 / Streamer username
/// - `state` (`State<'_, DesktopState>`)：桌面端全局状态 / Desktop global state
#[tauri::command]
pub async fn stop_recording(
	username: String,
	state: State<'_, DesktopState>,
) -> CmdResult<serde_json::Value> {
	let _ = state.app_state.set_auto_record(&username, false);
	state.emitter.emit(
		"auto-record-changed",
		&serde_json::json!({ "username": username, "enabled": false }),
	);
	state
		.recorder
		.stop_recording(&username)
		.await
		.map_err(map_err)?;
	Ok(serde_json::json!({ "ok": true }))
}

/// 校验主播用户名是否存在：`UserNotFound` 返回 `exists: false`，其余错误透传。
///
/// Verify whether a streamer username exists: `UserNotFound` yields
/// `exists: false`; other errors are propagated.
///
/// Params：
/// - `username` (`String`)：主播用户名 / Streamer username
/// - `state` (`State<'_, DesktopState>`)：桌面端全局状态 / Desktop global state
#[tauri::command]
pub async fn verify_streamer(
	username: String,
	state: State<'_, DesktopState>,
) -> CmdResult<serde_json::Value> {
	let settings = state.app_state.get_settings();
	let api = StripchatApi::new_api_only(
		settings.api_proxy_url.as_deref(),
		settings.cdn_proxy_url.as_deref(),
		settings.sc_mirror_url.as_deref(),
		Some(settings.sc_mirror_scheme.as_str()),
		settings.ech_enabled,
	)
	.map_err(map_err)?;
	match api.get_stream_info(&username, false, None, false).await {
		Ok(_) => Ok(serde_json::json!({ "exists": true })),
		Err(AppError::UserNotFound(_)) => Ok(serde_json::json!({ "exists": false })),
		Err(e) => Err(e.to_string()),
	}
}

/// SC 官方分类浏览列表（StripChat 页无限滚动，等价于 `GET /api/sc/models`）。
/// The official SC category browse list (feeds the StripChat page's infinite
/// scroll; equivalent to `GET /api/sc/models`).
///
/// Params：
/// - `primary_tag` (`Option<String>`)：主分类，缺省 `girls` /
///   Primary category, defaults to `girls`
/// - `tag` (`Option<String>`)：可选的子标签筛选 / Optional sub-tag filter
/// - `sort_by` (`Option<String>`)：排序方式，缺省 `stripRanking` /
///   Sort order, defaults to `stripRanking`
/// - `offset` (`Option<u32>`)：分页偏移，缺省 0 / Page offset, defaults to 0
/// - `limit` (`Option<u32>`)：每页数量，缺省 40 / Page size, defaults to 40
/// - `toy_only` (`Option<bool>`)：仅带互动玩具（服务端过滤），缺省 false /
///   Toyed streamers only (server-side filter), defaults to false
/// - `state` (`State<'_, DesktopState>`)：桌面端全局状态 / Desktop global state
#[tauri::command]
pub async fn list_sc_models(
	primary_tag: Option<String>,
	tag: Option<String>,
	sort_by: Option<String>,
	offset: Option<u32>,
	limit: Option<u32>,
	toy_only: Option<bool>,
	state: State<'_, DesktopState>,
) -> CmdResult<serde_json::Value> {
	let settings = state.app_state.get_settings();
	// 浏览页专用镜像/代理（sc_browse_*），与主 API 设置相互独立
	// Browse-page mirror/proxy (sc_browse_*), independent from the main API settings
	let api = StripchatApi::new_for_browse(&settings).map_err(map_err)?;
	api.list_models(
		primary_tag.as_deref().unwrap_or("girls"),
		tag.as_deref(),
		sort_by.as_deref().unwrap_or("stripRanking"),
		offset.unwrap_or(0),
		limit.unwrap_or(40),
		toy_only.unwrap_or(false),
	)
	.await
	.map_err(map_err)
}

/// 用系统媒体播放器打开指定主播的转发流：懒启动 `127.0.0.1:0` 上仅含
/// `/{modelname}` 的转发监听（`relay_port` OnceCell 缓存端口），再按平台
/// 探测并拉起本地播放器（mpv/VLC/PotPlayer/IINA 等）。播放器连上
/// `/stream/{username}` 时按 `stream_handler` 既有逻辑按需拉起 worker。
/// 未找到可用播放器时返回 `no_player` 标记，由前端给出本地化提示。
///
/// Open the streamer's relay stream in the system media player: lazily
/// starts the `127.0.0.1:0` listener carrying only `/{modelname}` (the port
/// is cached in `relay_port`), then probes for and launches a local player
/// per platform (mpv/VLC/PotPlayer/IINA etc.). The player's own connection
/// to `/stream/{username}` spawns the worker via `stream_handler`'s
/// existing on-demand logic. Returns the `no_player` marker when no usable
/// player is found so the frontend can show a localized hint.
///
/// Params：
/// - `username` (`String`)：主播用户名 / Streamer username
/// - `state` (`State<'_, DesktopState>`)：桌面端全局状态 / Desktop global state
#[tauri::command]
pub async fn open_relay_stream(
	username: String,
	state: State<'_, DesktopState>,
) -> CmdResult<serde_json::Value> {
	let relay_state = stripchat_recorder_lib::relay::handler::RelayState {
		app_state: Arc::clone(&state.app_state),
		relay_manager: Arc::clone(&state.relay_manager),
	};
	let port = *state
		.relay_port
		.get_or_try_init(|| async {
			stripchat_recorder_lib::relay::start_stream_listener(relay_state)
				.await
				.map_err(|e| e.to_string())
		})
		.await?;
	let url = format!("http://127.0.0.1:{port}/stream/{username}");
	// 设置中的自定义播放器路径（空 = 平台自动探测）/ Custom player path
	// from settings (empty = platform auto-probe)
	let player_path = state.app_state.get_settings().player_path;
	let player = stripchat_recorder_lib::relay::player::open_in_media_player(&url, &player_path)
		.map_err(|e| e.to_string())?;
	Ok(serde_json::json!({ "url": url, "player": player }))
}
