//! 流转发 Worker / Stream Relay Worker
//!
//! 架构：主播在线时转发 HLS fMP4 分片，离线时 worker 直接退出（HTTP 连接断开）。
//! - 上游在线：HLS fMP4 分片 → converter ffmpeg → HTTP-FLV 广播
//! - 上游离线/出错：worker 退出，broadcast channel 关闭，客户端连接自然断开
//!
//! 优化：若 AppState 中已缓存该主播的 model_id，直接用它构造 CDN playlist URL，
//! 跳过 /api/front/v1/broadcasts/{username} 的 API 查询，减少不必要的 HTTP 请求。
//!
//! Optimisation: when the streamer's model_id is already cached in AppState, the CDN
//! playlist URL is constructed directly from it, bypassing the
//! /api/front/v1/broadcasts/{username} API call.
//!
//! 本文件只做组装：子模块声明、对外入口 [`start_streamer`] 与子模块共用的
//! 辅助函数/常量；外部路径 `relay::worker::start_streamer` 保持不变。
//! This file only assembles: submodule declarations, the public entry
//! [`start_streamer`] and helpers/constants shared by the submodules; the
//! external `relay::worker::start_streamer` path stays unchanged.
//!
//! 子模块划分 / Submodule layout:
//! - `startup`：worker 主循环（启动、上线判定、进入在线阶段）/
//!   worker main loop (startup, liveness detection, entering the live phase)
//! - `feed`：在线阶段——fMP4 分片喂入 converter、FLV 广播与卡死看门狗 /
//!   live phase — feeding fMP4 segments into the converter, FLV broadcast and stall watchdogs
//! - `poll`：单轮清单拉取与分片下载喂入、卡死后的 playlist URL 重建 /
//!   one playlist poll round with segment download/feed and post-stall playlist URL rebuild
//! - `flv`：FLV 元素切分与关键帧判定 / FLV element chunking and keyframe detection

use super::state::{NewRelayWorker, RelayManager, RelayStreamParams};
use crate::config::app_state::AppState;
use crate::platform::stripchat::StripchatApi;
use std::sync::Arc;

mod feed;
mod flv;
mod poll;
mod startup;

/// 空闲多久后 worker 自停（秒）：会话无任何消费者/状态查询即视为空闲 /
/// Seconds of idleness before the worker stops itself: a session with no
/// consumer or status query counts as idle
pub(super) const IDLE_STOP_SECS: u64 = 30;

/// 为 `subscribe_or_create` 新建的会话启动 worker；通道由会话创建方提供，这里只负责 spawn。
/// worker 的所有状态写入与退出时的移除都带 `session_id`，不会影响之后新建的同名会话。
///
/// Start the worker for a session newly created by `subscribe_or_create`; the channels
/// come from the session creator and this function only spawns. Every state write and
/// the final removal carry `session_id`, so they never affect a later session of the same name.
///
/// Params：
/// - `username` (`String`)：主播用户名 / Streamer username
/// - `session_id` (`u64`)：会话 ID（状态写入与退出移除的判同凭据）/
///   Session ID (identity token for state writes and the exit removal)
/// - `app_state` (`Arc<AppState>`)：共享应用状态 / Shared application state
/// - `relay_manager` (`Arc<RelayManager>`)：转发会话管理器 / Relay session manager
/// - `worker` (`NewRelayWorker`)：会话创建方提供的新 worker 部件（停止通道、广播通道、流参数）/
///   New-worker parts from the session creator (stop channel, broadcast channel, stream params)
pub fn start_streamer(
	username: String,
	session_id: u64,
	app_state: Arc<AppState>,
	relay_manager: Arc<RelayManager>,
	worker: NewRelayWorker,
) {
	tokio::spawn(startup::worker_loop(
		username,
		session_id,
		app_state,
		relay_manager,
		worker.stop_rx,
		worker.ts_tx,
		worker.stream_params,
	));
}

/// 将会话级 URL 覆盖参数合并到程序设置上并应用到 API 客户端：
/// 每个字段缺省回退程序设置（回退逻辑与程序设置路径一致）。
///
/// Merge per-session URL overrides onto program settings and apply them to the
/// API client: every field falls back to the settings value (identical fallback
/// semantics as the settings path).
///
/// Params：
/// - `api` (`StripchatApi`)：待应用参数的 API 客户端 / API client to apply the params onto
/// - `params` (`&RelayStreamParams`)：会话级 URL 覆盖参数 / Per-session URL override params
/// - `settings` (`&crate::config::app_state::Settings`)：程序设置（回退来源）/
///   Program settings (the fallback source)
pub(super) fn apply_stream_params(
	api: StripchatApi,
	params: &RelayStreamParams,
	settings: &crate::config::app_state::Settings,
) -> StripchatApi {
	api.with_resolution_selection(
		params.resolution.unwrap_or(settings.preferred_resolution),
		params
			.preference
			.as_deref()
			.unwrap_or(&settings.resolution_preference),
	)
	.with_codec_selection(params.codec.as_deref().unwrap_or(&settings.preferred_codec))
}
