//! Worker 启动与主循环 / Worker startup and main loop
//!
//! worker 生命周期的前半段：启动日志、空闲快速退出、API 客户端构建、上线判定
//! （优先用缓存 model_id 直连 CDN 竞速，失败回退完整 API 查询；离线/出错写状态
//! 并退出）、随后进入在线阶段 [`feed_live`]，在线阶段返回后清理会话并退出。
//!
//! The first half of the worker lifecycle: startup logging, idle fast-exit,
//! API client construction and liveness detection (preferring the cached
//! model_id direct CDN race, falling back to the full API query; offline or
//! error writes state and exits), then entering the live phase [`feed_live`]
//! and cleaning up the session once the live phase returns.

use super::feed::feed_live;
use super::{IDLE_STOP_SECS, apply_stream_params};
use crate::config::app_state::AppState;
use crate::platform::stripchat::StripchatApi;
use crate::relay::state::{RelayManager, RelayStreamParams, RelayStreamState};
use std::sync::Arc;
use tokio::sync::{broadcast, mpsc};

/// worker 主循环：完成启动与上线判定后进入在线阶段，在线阶段返回即清理退出。
/// 所有状态写入与退出移除都带 `session_id`，不会影响之后新建的同名会话。
///
/// Worker main loop: after startup and liveness detection it enters the live
/// phase; once the live phase returns it cleans up and exits. Every state write
/// and the final removal carry `session_id`, so a later session of the same
/// name is never affected.
///
/// Params：
/// - `username` (`String`)：主播用户名 / Streamer username
/// - `session_id` (`u64`)：会话 ID / Session ID
/// - `app_state` (`Arc<AppState>`)：共享应用状态 / Shared application state
/// - `relay_manager` (`Arc<RelayManager>`)：转发会话管理器 / Relay session manager
/// - `stop_rx` (`mpsc::Receiver<()>`)：停止信号通道 / Stop-signal channel
/// - `ts_tx` (`broadcast::Sender<Arc<Vec<u8>>>`)：FLV 广播通道 / FLV broadcast channel
/// - `stream_params` (`RelayStreamParams`)：会话级 URL 覆盖参数 / Per-session URL override params
pub(super) async fn worker_loop(
	username: String,
	session_id: u64,
	app_state: Arc<AppState>,
	relay_manager: Arc<RelayManager>,
	mut stop_rx: mpsc::Receiver<()>,
	ts_tx: broadcast::Sender<Arc<Vec<u8>>>,
	stream_params: RelayStreamParams,
) {
	// 启动日志带「生效参数+来源」，便于确认 URL 覆盖是否被识别 /
	// Startup log carries "effective params + source" so URL overrides are visible
	let settings = app_state.get_settings();
	tracing::info!(
		"{}",
		crate::tl!(
			"relay.workerStarted",
			username = username,
			params = describe_stream_params(&stream_params, &settings)
		)
	);

	if relay_manager.is_idle(&username, session_id, IDLE_STOP_SECS) {
		tracing::info!("{}", crate::tl!("relay.workerIdle", username = username));
		relay_manager.remove_if_current(&username, session_id);
		return;
	}

	let api = match StripchatApi::new_api_only(
		settings.api_proxy_url.as_deref(),
		settings.cdn_proxy_url.as_deref(),
		settings.sc_mirror_url.as_deref(),
		Some(settings.sc_mirror_scheme.as_str()),
		settings.ech_enabled,
	) {
		Ok(a) => apply_stream_params(
			a.with_mouflon_keys(app_state.get_mouflon_keys()),
			&stream_params,
			&settings,
		),
		Err(e) => {
			tracing::error!(
				"{}",
				crate::tl!("relay.apiClientError", username = username, error = e)
			);
			relay_manager.set_state(
				&username,
				session_id,
				RelayStreamState::Error {
					message: e.to_string(),
				},
			);
			relay_manager.remove_if_current(&username, session_id);
			return;
		}
	};

	relay_manager.set_state(&username, session_id, RelayStreamState::Connecting);

	// 从 AppState 取缓存的 model_id，优先用它直接构造 playlist URL
	// Try the cached model_id first to build the playlist URL without an API call
	let cached_model_id: Option<i64> = app_state
		.get_streamers()
		.into_iter()
		.find(|s| s.username == username)
		.and_then(|s| s.model_id);

	let (playlist_url, model_id) = if let Some(mid) = cached_model_id {
		// 有缓存 model_id：直接竞速 CDN 构造 playlist URL
		// Cached model_id available: build playlist URL via CDN race, no API call
		match api.get_playlist_url(&username, mid).await {
			Ok(url) => {
				tracing::info!("{}", crate::tl!("relay.upstreamLive", username = username));
				relay_manager.set_state(&username, session_id, RelayStreamState::Live);
				relay_manager.clear_prebuffer(&username, session_id);
				(url, mid)
			}
			Err(_) => {
				// CDN 失败（可能真的离线），回退到完整 API 查询做确认
				// CDN failed (possibly really offline); fall back to full API query
				match api.get_stream_info(&username, true, Some(mid), false).await {
					Ok(info) if info.playlist_url.is_some() => {
						// 同步 backfill model_id（改名后新 model_id 可能不同）
						if let Some(new_mid) = info.model_id {
							app_state.backfill_model_id(&username, new_mid);
						}
						relay_manager.set_state(&username, session_id, RelayStreamState::Live);
						relay_manager.set_streamer_status(
							&username,
							session_id,
							info.is_online,
							info.status,
						);
						relay_manager.clear_prebuffer(&username, session_id);
						let new_mid = info.model_id.unwrap_or(mid);
						(info.playlist_url.unwrap(), new_mid)
					}
					Ok(info) => {
						tracing::info!(
							"{}",
							crate::tl!(
								"relay.upstreamOffline",
								username = username,
								status = info.status
							)
						);
						relay_manager.set_state(
							&username,
							session_id,
							RelayStreamState::Offline {
								status: info.status.clone(),
							},
						);
						relay_manager.set_streamer_status(
							&username,
							session_id,
							info.is_online,
							info.status,
						);
						relay_manager.remove_if_current(&username, session_id);
						return;
					}
					Err(e) => {
						tracing::warn!(
							"{}",
							crate::tl!("relay.streamInfoFailed", username = username, error = e)
						);
						relay_manager.set_state(
							&username,
							session_id,
							RelayStreamState::Error {
								message: e.to_string(),
							},
						);
						relay_manager.remove_if_current(&username, session_id);
						return;
					}
				}
			}
		}
	} else {
		// 没有缓存 model_id：必须走完整 API 查询
		// No cached model_id: must use full API query
		match api.get_stream_info(&username, true, None, false).await {
			Ok(info) if info.playlist_url.is_some() => {
				// 回填 model_id 供下次直接使用
				// Backfill model_id for next time
				if let Some(mid) = info.model_id {
					app_state.backfill_model_id(&username, mid);
				}
				relay_manager.set_state(&username, session_id, RelayStreamState::Live);
				relay_manager.set_streamer_status(
					&username,
					session_id,
					info.is_online,
					info.status,
				);
				relay_manager.clear_prebuffer(&username, session_id);
				let mid = info.model_id.unwrap_or(0);
				(info.playlist_url.unwrap(), mid)
			}
			Ok(info) => {
				tracing::info!(
					"{}",
					crate::tl!(
						"relay.upstreamOffline",
						username = username,
						status = info.status
					)
				);
				relay_manager.set_state(
					&username,
					session_id,
					RelayStreamState::Offline {
						status: info.status.clone(),
					},
				);
				relay_manager.set_streamer_status(
					&username,
					session_id,
					info.is_online,
					info.status,
				);
				relay_manager.remove_if_current(&username, session_id);
				return;
			}
			Err(e) => {
				tracing::warn!(
					"{}",
					crate::tl!("relay.streamInfoFailed", username = username, error = e)
				);
				relay_manager.set_state(
					&username,
					session_id,
					RelayStreamState::Error {
						message: e.to_string(),
					},
				);
				relay_manager.remove_if_current(&username, session_id);
				return;
			}
		}
	};

	relay_manager.set_playlist_url(&username, session_id, Some(playlist_url.clone()));

	feed_live(
		&username,
		session_id,
		&playlist_url,
		model_id,
		&app_state,
		Arc::clone(&relay_manager),
		&ts_tx,
		&mut stop_rx,
		&stream_params,
	)
	.await;

	relay_manager.set_playlist_url(&username, session_id, None);
	relay_manager.remove_if_current(&username, session_id);
	tracing::info!("{}", crate::tl!("relay.workerStopped", username = username));
}

/// 生成「生效流参数 + 来源」描述供启动日志使用：每字段形如 `值(来源)`，
/// 来源为 url（播放 URL 覆盖）或 settings（程序设置回退）；codec 显示
/// 规范化后实际发往上游的值，无法识别显示 auto（上游不带编码参数）。
///
/// Build an "effective stream params + source" description for the startup
/// log: each field renders as `value(source)` where source is url (play-URL
/// override) or settings (program fallback); codec shows the normalized value
/// actually sent upstream, or auto when unrecognized (no codec param upstream).
///
/// Params：
/// - `params` (`&RelayStreamParams`)：会话级 URL 覆盖参数 / Per-session URL override params
/// - `settings` (`&crate::config::app_state::Settings`)：程序设置（回退来源）/
///   Program settings (the fallback source)
fn describe_stream_params(
	params: &RelayStreamParams,
	settings: &crate::config::app_state::Settings,
) -> String {
	use crate::platform::stripchat::normalize_video_codec;
	let (res, res_src) = match params.resolution {
		Some(r) => (r.to_string(), "url"),
		None => (settings.preferred_resolution.to_string(), "settings"),
	};
	let (pref, pref_src) = match params.preference.as_deref() {
		Some(p) => (p.trim().to_string(), "url"),
		None => (settings.resolution_preference.clone(), "settings"),
	};
	let (codec, codec_src) = match params.codec.as_deref() {
		Some(c) => (
			normalize_video_codec(c).unwrap_or("auto").to_string(),
			"url",
		),
		None => (
			normalize_video_codec(&settings.preferred_codec)
				.unwrap_or("auto")
				.to_string(),
			"settings",
		),
	};
	format!("resolution={res}({res_src}) preference={pref}({pref_src}) codec={codec}({codec_src})")
}
