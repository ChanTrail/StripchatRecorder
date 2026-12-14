//! 在线阶段：fMP4 分片喂入与 FLV 广播 / Live phase: fMP4 feeding and FLV broadcast
//!
//! 主播上线后的主阶段：拉起 converter ffmpeg（fMP4 pipe:0 → FLV pipe:1），
//! 轮询清单把分片喂入 stdin，stdout 的 FLV 流按元素边界切分后广播；
//! 内置喂流停滞/转换器停摆双看门狗与空闲自停。上游离线或不可恢复时返回，
//! worker 随之退出，broadcast channel 关闭，客户端自然断连。
//!
//! The main phase once the streamer is live: spawns the converter ffmpeg
//! (fMP4 pipe:0 → FLV pipe:1), polls the playlist and feeds segments into
//! stdin, re-chunks the FLV stream from stdout at element boundaries and
//! broadcasts it; ships two stall watchdogs (feed stall / converter wedge)
//! plus idle self-stop. Returns when the upstream goes offline or hits an
//! unrecoverable error — the worker then exits, the broadcast channel
//! closes and clients disconnect naturally.

use super::flv::{flv_element_len, flv_is_video_keyframe};
use super::poll::{PollError, poll_and_feed, refresh_playlist_url};
use super::{IDLE_STOP_SECS, apply_stream_params};
use crate::config::app_state::AppState;
use crate::core::no_window::NoWindowExt;
use crate::platform::stripchat::StripchatApi;
use crate::recording::hls::get_url_prefix;
use crate::relay::state::{RelayManager, RelayStreamParams, RelayStreamState};
use std::collections::HashSet;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{broadcast, mpsc};

/// Unix 毫秒时间戳（供跨任务共享的输出活跃时间）/ Unix-epoch millis for the cross-task output timestamp
fn unix_ms() -> u64 {
	SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.map(|d| d.as_millis() as u64)
		.unwrap_or(0)
}

/// 在线阶段：fMP4 分片 → converter ffmpeg → HTTP-FLV 广播。
/// 上游离线或出错时直接返回（worker 随后退出，broadcast channel 关闭，客户端自然断连）。
///
/// `model_id`：主播内部 ID，用于失败时直接重建 playlist URL，跳过 API 查询。
/// `0` 表示未知（由无缓存 model_id 的首次 API 查询路径产生），此时退化为完整 API 刷新。
///
/// Live phase: fMP4 segments → converter ffmpeg → HTTP-FLV broadcast.
/// `model_id`: internal streamer ID for rebuilding the playlist URL on failure without
/// an API call. `0` means unknown (first-time path with no cached id), falling back to
/// full API refresh.
///
/// Params：
/// - `username` (`&str`)：主播用户名 / Streamer username
/// - `session_id` (`u64`)：会话 ID（状态写入的判同凭据）/ Session ID (identity token for state writes)
/// - `initial_playlist_url` (`&str`)：启动阶段解析出的初始清单 URL /
///   Initial playlist URL resolved during startup
/// - `model_id` (`i64`)：主播内部 ID（见上文；`0` 表示未知）/ Internal streamer ID (see above; `0` means unknown)
/// - `app_state` (`&AppState`)：共享应用状态 / Shared application state
/// - `relay_manager` (`Arc<RelayManager>`)：转发会话管理器 / Relay session manager
/// - `ts_tx` (`&broadcast::Sender<Arc<Vec<u8>>>`)：FLV 广播通道 / FLV broadcast channel
/// - `stop_rx` (`&mut mpsc::Receiver<()>`)：停止信号通道 / Stop-signal channel
/// - `stream_params` (`&RelayStreamParams`)：会话级 URL 覆盖参数 / Per-session URL override params
#[allow(clippy::too_many_arguments)]
pub(super) async fn feed_live(
	username: &str,
	session_id: u64,
	initial_playlist_url: &str,
	model_id: i64,
	app_state: &AppState,
	relay_manager: Arc<RelayManager>,
	ts_tx: &broadcast::Sender<Arc<Vec<u8>>>,
	stop_rx: &mut mpsc::Receiver<()>,
	stream_params: &RelayStreamParams,
) {
	// 标记 ffmpeg 使用中：converter 在整个在线阶段存活，自动更新须等本函数结束
	// Mark ffmpeg in use: the converter lives for this whole live phase, so
	// auto-update must wait until the function returns
	let _ffmpeg_guard = crate::ffmpeg::in_use();

	// converter: fMP4 pipe:0 → HTTP-FLV pipe:1
	// -probesize / -analyzeduration 最小化，减少首帧延迟
	let mut converter = match tokio::process::Command::new(crate::ffmpeg::ffmpeg_program())
		.args([
			"-y",
			"-probesize",
			"32",
			"-analyzeduration",
			"0",
			"-f",
			"mp4",
			"-i",
			"pipe:0",
			"-c",
			"copy",
			"-f",
			"flv",
			"pipe:1",
		])
		.stdin(Stdio::piped())
		.stdout(Stdio::piped())
		.stderr(Stdio::null())
		.no_window()
		.spawn()
	{
		Ok(c) => c,
		Err(e) => {
			tracing::error!(
				"{}",
				crate::tl!("relay.liveConverterFailed", username = username, error = e)
			);
			return;
		}
	};

	let converter_stdin = converter.stdin.take().unwrap();
	let mut converter_stdout = converter.stdout.take().unwrap();

	let (conv_in_tx, mut conv_in_rx) = mpsc::channel::<Vec<u8>>(64);

	let conv_stdin_task = tokio::spawn(async move {
		let mut stdin = converter_stdin;
		while let Some(data) = conv_in_rx.recv().await {
			if stdin.write_all(&data).await.is_err() {
				break;
			}
		}
		let _ = stdin.shutdown().await;
	});

	// 转换器 stdout 活跃时间戳：卡死看门狗用它区分「上游没料」与「ffmpeg 停摆」。
	// Converter stdout liveness stamp: lets the stall watchdog tell "upstream dry"
	// apart from "ffmpeg wedged".
	let last_out_ms = Arc::new(AtomicU64::new(unix_ms()));
	let last_out_conv = Arc::clone(&last_out_ms);

	let ts_tx_clone = ts_tx.clone();
	let relay_manager_clone = Arc::clone(&relay_manager);
	let username_conv = username.to_string();
	// FLV 标签按任意字节边界切片会让晚接入的播放器拿到半个标签——ffmpeg/ffplay
	// 能启发式重同步，PotPlayer 等更严格的解复用器探测到垃圾字节即判流损坏。
	// 这里把转换器输出重新按标签边界切分，每个广播块均为完整 FLV 元素 /
	// FLV tags sliced at arbitrary byte offsets hand late joiners half a tag —
	// ffmpeg/ffplay resyncs heuristically, stricter demuxers (e.g. PotPlayer)
	// reject the stream on garbage bytes. Re-chunk the converter output at tag
	// boundaries so every broadcast chunk is one complete FLV element
	let conv_stdout_task = tokio::spawn(async move {
		let mut buf = vec![0u8; 65536];
		// pending：尚未凑齐一个完整元素的残留字节；header_done：FLV 文件头块已切出 /
		// pending: leftover bytes not yet forming a whole element; header_done:
		// the FLV file header block has been cut out
		let mut pending: Vec<u8> = Vec::with_capacity(256 * 1024);
		let mut header_done = false;
		// 非 FLV 输入兜底：首块不带 "FLV" 签名则退化为原始透传 /
		// Non-FLV fallback: if the first bytes lack the "FLV" signature, pass
		// chunks through untouched
		let mut passthrough = false;
		loop {
			match converter_stdout.read(&mut buf).await {
				Ok(0) | Err(_) => break,
				Ok(n) => {
					last_out_conv.store(unix_ms(), Ordering::Relaxed);
					pending.extend_from_slice(&buf[..n]);
					if !header_done
						&& !passthrough && pending.len() >= 3
						&& !pending.starts_with(b"FLV")
					{
						passthrough = true;
					}
					// 防御：单个元素积压超过 8MB 视为数据损坏（正常标签载荷远小于
					// 此值），退化透传避免残留缓冲无限增长 /
					// Defensive: a single element pending beyond 8MB means corrupt
					// data (real tag payloads are far smaller); degrade to
					// passthrough so the leftover buffer cannot grow unbounded
					if !passthrough && pending.len() > 8 * 1024 * 1024 {
						passthrough = true;
					}
					if passthrough {
						if !pending.is_empty() {
							let chunk: Arc<Vec<u8>> = Arc::new(std::mem::take(&mut pending));
							relay_manager_clone.push_prebuffer(
								&username_conv,
								session_id,
								Arc::clone(&chunk),
								false,
							);
							let _ = ts_tx_clone.send(chunk);
						}
						continue;
					}
					while let Some(elem_len) = flv_element_len(&pending, header_done) {
						if pending.len() < elem_len {
							break;
						}
						let elem: Vec<u8> = pending.drain(..elem_len).collect();
						let is_keyframe = flv_is_video_keyframe(&elem, header_done);
						header_done = true;
						let chunk: Arc<Vec<u8>> = Arc::new(elem);
						relay_manager_clone.push_prebuffer(
							&username_conv,
							session_id,
							Arc::clone(&chunk),
							is_keyframe,
						);
						let _ = ts_tx_clone.send(chunk);
					}
				}
			}
		}
		tracing::info!(
			"{}",
			crate::tl!("relay.liveConverterClosed", username = username_conv)
		);
	});

	let mut last_settings = app_state.get_settings();
	let mut api = match StripchatApi::new_api_only(
		last_settings.api_proxy_url.as_deref(),
		last_settings.cdn_proxy_url.as_deref(),
		last_settings.sc_mirror_url.as_deref(),
		Some(last_settings.sc_mirror_scheme.as_str()),
		last_settings.ech_enabled,
	) {
		Ok(a) => apply_stream_params(
			a.with_mouflon_keys(app_state.get_mouflon_keys()),
			stream_params,
			&last_settings,
		),
		Err(_) => {
			drop(conv_in_tx);
			let _ = conv_stdin_task.await;
			let _ = conv_stdout_task.await;
			let _ = converter.wait().await;
			return;
		}
	};
	let mut last_mouflon_keys = app_state.get_mouflon_keys();

	let mut current_url = initial_playlist_url.to_string();
	let mut url_prefix = get_url_prefix(&current_url);
	let mut downloaded: HashSet<u32> = HashSet::new();
	let mut init_data: Option<Vec<u8>> = None;
	let mut cached_init_url: Option<String> = None;
	let mut consecutive_failures: u32 = 0;
	const MAX_FAILURES: u32 = 3;

	// ── 卡死看门狗 / Stall watchdog ──────────────────────────────────────────
	// 两类静默卡死（会话看似健康但不再产流，客户端重连无效、只能手动停 worker）：
	// A) 喂流停滞：清单冻结（URL 过期后 CDN 持续回旧清单）或分片持续失败被
	//    「标记跳过」吞掉 → had_new 恒为 false，连续失败计数永远不涨。
	// B) 转换器停摆：ffmpeg 不再产出（或停止消费 stdin 造成反压死锁）。
	// Two silent-deadlock shapes that leave the session "healthy" but dry —
	// reconnecting clients merely subscribe to the same wedged worker:
	// A) feed stall: a frozen manifest (CDN keeps serving the old playlist after
	//    the URL's signature lapses) or per-segment failures swallowed by the
	//    mark-and-skip path → had_new stays false while the failure counter
	//    never moves.
	// B) converter wedge: ffmpeg stops emitting (or stops draining stdin →
	//    back-pressure deadlock).
	const FEED_STALL_SECS: u64 = 30;
	const OUTPUT_STALL_SECS: u64 = 20;
	const STALL_REFRESH_TRIES: u32 = 2;
	let mut last_feed = Instant::now();
	let mut stall_refreshes: u32 = 0;

	loop {
		if stop_rx.try_recv().is_ok() {
			break;
		}
		if relay_manager.is_idle(username, session_id, IDLE_STOP_SECS) {
			tracing::info!("{}", crate::tl!("relay.liveIdle", username = username));
			break;
		}

		// 看门狗 B：最近仍在喂入但 stdout 静默超阈 → 转换器停摆，刷新上游救不回来，
		// 直接退出（会话移除后客户端重连即新 worker）
		// Watchdog B: fed recently but stdout silent past the threshold → converter
		// wedged beyond any upstream refresh — exit so the session dies and a
		// reconnect spawns a fresh worker
		let out_silent_ms = unix_ms().saturating_sub(last_out_ms.load(Ordering::Relaxed));
		if last_feed.elapsed() < Duration::from_secs(FEED_STALL_SECS)
			&& out_silent_ms > OUTPUT_STALL_SECS * 1000
		{
			tracing::warn!(
				"{}",
				crate::tl!("relay.converterSilent", username = username)
			);
			break;
		}

		// 看门狗 A：喂流停滞超阈 → 先重建 playlist URL 给一个恢复窗口，
		// 反复重建仍无新片（或重建失败）则退出
		// Watchdog A: feed stalled past the threshold → rebuild the playlist URL
		// and grant one recovery window; exit if refreshes run out or the
		// rebuild itself fails
		if last_feed.elapsed() >= Duration::from_secs(FEED_STALL_SECS) {
			if stall_refreshes >= STALL_REFRESH_TRIES {
				tracing::warn!("{}", crate::tl!("relay.stillStalled", username = username));
				break;
			}
			stall_refreshes += 1;
			tracing::warn!("{}", crate::tl!("relay.feedStalled", username = username));
			match refresh_playlist_url(&api, username, model_id, app_state).await {
				Some(new_url) => {
					url_prefix = get_url_prefix(&new_url);
					current_url = new_url;
					consecutive_failures = 0;
				}
				None => break,
			}
			last_feed = Instant::now();
			last_out_ms.store(unix_ms(), Ordering::Relaxed);
		}

		// 按需重建 API 客户端（设置变更时）
		let current_settings = app_state.get_settings();
		let current_mouflon_keys = app_state.get_mouflon_keys();
		let proxy_changed = current_settings.api_proxy_url != last_settings.api_proxy_url
            || current_settings.cdn_proxy_url != last_settings.cdn_proxy_url
            || current_settings.sc_mirror_url != last_settings.sc_mirror_url
            || current_settings.sc_mirror_scheme != last_settings.sc_mirror_scheme
            // ECH 开关改变客户端 TLS 栈，属同一重建条件 /
            // The ECH toggle changes the client TLS stack — same rebuild condition
            || current_settings.ech_enabled != last_settings.ech_enabled;
		// URL 参数已覆盖的字段不受设置变更影响，跳过无谓的客户端重建 /
		// Fields pinned by URL params are unaffected by settings changes —
		// skip the needless client rebuild for them
		let stream_selection_changed = (stream_params.resolution.is_none()
			&& current_settings.preferred_resolution != last_settings.preferred_resolution)
			|| (stream_params.preference.is_none()
				&& current_settings.resolution_preference != last_settings.resolution_preference)
			|| (stream_params.codec.is_none()
				&& current_settings.preferred_codec != last_settings.preferred_codec);
		if proxy_changed || stream_selection_changed || current_mouflon_keys != last_mouflon_keys {
			if let Ok(new_api) = StripchatApi::new_api_only(
				current_settings.api_proxy_url.as_deref(),
				current_settings.cdn_proxy_url.as_deref(),
				current_settings.sc_mirror_url.as_deref(),
				Some(current_settings.sc_mirror_scheme.as_str()),
				current_settings.ech_enabled,
			) {
				api = apply_stream_params(
					new_api.with_mouflon_keys(current_mouflon_keys.clone()),
					stream_params,
					&current_settings,
				);
			}
			last_settings = current_settings;
			last_mouflon_keys = current_mouflon_keys;
		}

		match poll_and_feed(
			&api,
			username,
			&current_url,
			&url_prefix,
			app_state,
			&conv_in_tx,
			&mut downloaded,
			&mut init_data,
			&mut cached_init_url,
		)
		.await
		{
			Ok(had_new) => {
				consecutive_failures = 0;
				if had_new {
					// 有新分片送入即复位喂流计时与重建计数 /
					// Any fed segment resets both the feed timer and the refresh count
					last_feed = Instant::now();
					stall_refreshes = 0;
				} else {
					tokio::select! {
						_ = stop_rx.recv() => break,
						_ = tokio::time::sleep(tokio::time::Duration::from_millis(1000)) => {
							if relay_manager.is_idle(username, session_id, IDLE_STOP_SECS) { break; }
						}
					}
				}
			}
			Err(PollError::Fatal(m)) => {
				// 致命错误（如转换器 stdin 反压死锁）：刷新 URL 救不回，直接退出 /
				// Fatal (e.g. converter stdin back-pressure deadlock): no upstream
				// refresh can fix this — exit
				tracing::error!(
					"{}",
					crate::tl!("relay.pollFatal", username = username, error = m)
				);
				break;
			}
			Err(PollError::Transient(e)) => {
				consecutive_failures += 1;
				tracing::warn!(
					"{}",
					crate::tl!(
						"relay.livePollFailed",
						username = username,
						cur = consecutive_failures,
						max = MAX_FAILURES,
						error = e
					)
				);

				if consecutive_failures >= MAX_FAILURES {
					tracing::info!(
						"{}",
						crate::tl!(
							"relay.upstreamOffline",
							username = username,
							status = "offline"
						)
					);
					break;
				}

				// 优先用缓存 model_id 直接重建 playlist URL，跳过 API 查询
				// Prefer rebuilding playlist URL from cached model_id, skipping the API call
				let refreshed = if model_id != 0 {
					match api.get_playlist_url(username, model_id).await {
						Ok(new_url) => {
							url_prefix = get_url_prefix(&new_url);
							current_url = new_url;
							consecutive_failures = 0;
							true
						}
						// CDN 竞速全失败，走完整 API 查询确认是否真的离线
						// CDN race failed entirely; fall back to full API query to confirm offline
						Err(_) => false,
					}
				} else {
					false
				};

				if !refreshed {
					// 回退到完整 API 查询（含改名回退）
					// Fall back to full API query (with rename fallback)
					let known_mid = if model_id != 0 { Some(model_id) } else { None };
					match api.get_stream_info(username, true, known_mid, false).await {
						Ok(info) if info.playlist_url.is_some() => {
							if let Some(mid) = info.model_id {
								app_state.backfill_model_id(username, mid);
							}
							let new_url = info.playlist_url.unwrap();
							url_prefix = get_url_prefix(&new_url);
							current_url = new_url;
							consecutive_failures = 0;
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
								username,
								session_id,
								RelayStreamState::Offline {
									status: info.status.clone(),
								},
							);
							relay_manager.set_streamer_status(
								username,
								session_id,
								info.is_online,
								info.status,
							);
							break;
						}
						Err(_) => { /* 查询失败，靠 MAX_FAILURES 自然退出 */ }
					}
				}

				tokio::select! {
					_ = stop_rx.recv() => break,
					_ = tokio::time::sleep(tokio::time::Duration::from_millis(500)) => {
						if relay_manager.is_idle(username, session_id, IDLE_STOP_SECS) { break; }
					}
				}
			}
		}
	}

	drop(conv_in_tx);
	let _ = conv_stdin_task.await;
	let _ = conv_stdout_task.await;
	let _ = converter.kill().await;
	let _ = converter.wait().await;
}
