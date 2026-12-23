//! 播放清单 URL 刷新编排子模块：后台预热刷新与两条响应式刷新路径。
//!
//! - 预热刷新（proactive）：周期性地在后台重取清单 URL 并换上，使在用 URL
//!   的「年龄」有上界，旧 URL 大概率在失效前就被替换；
//! - 响应式刷新（reactive）：连续分片失败达到阈值、或清单拉取本身失败时，
//!   经 `refresh_playlist_target` 重取 URL 并按结果更新轮询状态——逻辑上
//!   换 URL 要重置媒体序号覆盖端点（防误报缺口），需要重排时间轴时先挂起、
//!   待新清单条目证明是否仍有重叠后再裁决；不可录制/连续刷新失败达到上限时
//!   向主循环返回判停信号。
//!
//! Playlist-URL refresh orchestration submodule: the background warm refresh
//! and the two reactive refresh paths.
//!
//! - Warm refresh (proactive): periodically re-fetches the playlist URL in the
//!   background and swaps it in, bounding the in-use URL's age so the old URL
//!   is almost always replaced before it can expire;
//! - Reactive refresh: when consecutive segment failures hit the threshold or
//!   the playlist fetch itself fails, re-resolves the URL via
//!   `refresh_playlist_target` and updates the polling state per outcome — a
//!   logical URL swap resets the media-sequence coverage edge (no false gaps),
//!   while a needed timeline renumber stays pending until the new entries prove
//!   whether they overlap the old map; not-recordable or too many refresh
//!   failures yield a stop verdict back to the main loop.

use super::super::{PlaylistRefresh, refresh_playlist_target, same_logical_playlist_url};
use super::polling::WindowTrack;
use super::segment::SegTimeline;
use crate::core::error::{AppError, Result};
use crate::platform::stripchat::StripchatApi;
use crate::recording::hls::get_url_prefix;
use std::time::{Duration, Instant};

/// 播放清单刷新连续失败上限：达到即判停（流视为结束）/ Max consecutive
/// playlist-refresh failures before the stream is treated as ended
const MAX_PLAYLIST_REFRESH_FAILURES: u32 = 5;
/// 连续分片失败触发清单 URL 刷新的阈值 / Consecutive segment failures
/// that trigger a playlist-URL refresh
const CDN_FAILURE_REFRESH_THRESHOLD: usize = 3;
/// 播放列表 URL 预热刷新间隔：周期性地在后台重取 URL 并换上，
/// 使在用的 URL「年龄」有上界——旧 URL 大概率在失效前就被换掉。
/// Warm-refresh interval for the playlist URL: periodically re-fetches
/// the URL in the background and swaps it in, bounding the in-use URL's
/// age — the old URL is almost always replaced before it can expire.
const WARM_REFRESH_INTERVAL: Duration = Duration::from_secs(30);

/// 预热刷新一拍：收取上一轮后台任务结果，到期则 spawn 新一轮。每次 spawn
/// 克隆的是当前 api 实例——代理/ECH/清晰度等设置变更随主循环的重建逻辑
/// 自动传导到刷新任务。只有换上逻辑不同的新 URL 时才重置媒体序号覆盖端点、
/// 挂起时间轴 seq 重编号裁决并清零刷新失败计数；等价 TLD 形态变化会被忽略。
///
/// One warm-refresh tick: collects the previous round's background task
/// result and spawns a new round when due. Each spawn clones the CURRENT api
/// instance — proxy/ECH/resolution changes propagate automatically via the
/// main loop's rebuild logic. Only a logically different URL resets the
/// media-sequence coverage edge, suspends the timeline renumber decision and
/// clears the refresh-failure count; equivalent TLD host-form changes are ignored.
///
/// Params：
/// - `api` (`&StripchatApi`)：当前生效的 Stripchat API 客户端 / current Stripchat API client
/// - `username` (`&str`)：主播用户名 / streamer username
/// - `known_model_id` (`&F`)：惰性求值当前 model_id 的闭包（改名反查兜底）/
///   closure lazily resolving the current model_id (rename-lookup fallback)
/// - `warm_task` (`&mut Option<tokio::task::JoinHandle<Result<String>>>`)：在飞的预热任务句柄 /
///   in-flight warm-refresh task handle
/// - `last_warm_refresh` (`&mut Instant`)：上次预热刷新时间 / last warm-refresh timestamp
/// - `current_playlist_url` (`&mut String`)：在用清单 URL（命中时换新）/
///   in-use playlist URL (swapped on hit)
/// - `url_prefix` (`&mut String`)：相对分片 URL 的拼接前缀（随 URL 更新）/
///   resolution prefix for relative segment URLs (updated with the URL)
/// - `window_track` (`&mut WindowTrack`)：清单窗口追踪状态 / playlist-window tracking state
/// - `seg_timeline` (`&mut SegTimeline`)：分片累计时间轴登记簿 / segment cumulative-timeline ledger
/// - `playlist_refresh_failures` (`&mut u32`)：连续清单刷新失败计数 /
///   consecutive playlist-refresh failure count
#[allow(clippy::too_many_arguments)]
pub(super) async fn warm_refresh_tick<F: Fn() -> Option<i64>>(
	api: &StripchatApi,
	username: &str,
	known_model_id: &F,
	warm_task: &mut Option<tokio::task::JoinHandle<Result<String>>>,
	last_warm_refresh: &mut Instant,
	current_playlist_url: &mut String,
	url_prefix: &mut String,
	window_track: &mut WindowTrack,
	seg_timeline: &mut SegTimeline,
	playlist_refresh_failures: &mut u32,
) {
	// 预热刷新：收取上一轮后台任务结果；到期则 spawn 新一轮。
	// 每次 spawn 克隆的是当前 api 实例——代理/ECH/清晰度等设置变更随
	// 上面的重建逻辑自动传导到刷新任务。任务挂起超过一个间隔时只需等它
	// 自然完成，不叠加并发。失败静默（debug 日志），旧 URL 继续服役，
	// 真正的失效仍由下方响应式路径兜底。
	//
	// Warm refresh: collect last round's task result; spawn a new round
	// when due. Each spawn clones the CURRENT api instance — proxy/ECH/
	// resolution changes propagate automatically via the rebuild logic
	// above. A task outliving an interval simply finishes on its own —
	// no concurrent stacking. Failures stay quiet (debug log) and the
	// old URL keeps serving; the reactive path below remains the real
	// failure handler.
	if warm_task.as_ref().is_none_or(|h| h.is_finished()) {
		if let Some(h) = warm_task.take() {
			match h.await {
				Ok(Ok(new_url))
					if !same_logical_playlist_url(&new_url, current_playlist_url.as_str()) =>
				{
					tracing::info!(
						"{}",
						crate::tl!("recorder.playlistRefreshed", username = username)
					);
					*url_prefix = get_url_prefix(&new_url);
					*current_playlist_url = new_url;
					// URL 换了，MEDIA-SEQUENCE 可能换基线：重置覆盖端点防止误报
					// URL swapped — media-sequence may rebase: reset coverage to avoid false gaps
					window_track.covered_end = None;
					// seq 编号可能随新清单重排：先挂起重编号裁决，
					// 待下轮看到条目后按是否重叠决定是否丢弃旧偏移
					// seq numbering may restart with the new playlist:
					// suspend the decision until the next entries reveal
					// whether the old offsets still overlap
					seg_timeline.renumber();
					*playlist_refresh_failures = 0;
				}
				Ok(Err(e)) => {
					tracing::debug!(
						"{}",
						crate::tl!(
							"recorder.playlistWarmRefreshFailed",
							username = username,
							error = e
						)
					);
				}
				_ => {}
			}
		}
		if last_warm_refresh.elapsed() >= WARM_REFRESH_INTERVAL {
			*last_warm_refresh = Instant::now();
			if let Some(mid) = known_model_id() {
				let warm_api = api.clone();
				let warm_username = username.to_string();
				*warm_task = Some(tokio::spawn(async move {
					warm_api.get_playlist_url(&warm_username, mid).await
				}));
			}
		}
	}
}

/// 连续分片失败达到阈值时的响应式清单刷新：清零失败计数后经
/// `refresh_playlist_target` 重取清单 URL；换新 URL 时重置覆盖端点、
/// 重排时间轴 seq 映射并刷新进展时间/跳过轮间等待，URL 未变或失败则
/// 累计刷新失败数。返回 `true` 表示判停（不可录制或刷新失败达上限），
/// 主循环应退出。
///
/// Reactive playlist refresh once consecutive segment failures hit the
/// threshold: zeroes the failure counter and re-resolves the playlist URL
/// via `refresh_playlist_target`; a real swap resets the coverage edge,
/// renumbers the timeline seq map and refreshes progress/skips the wait,
/// while an unchanged URL or a failure feeds the refresh-failure count.
/// Returns `true` for a stop verdict (not recordable or too many refresh
/// failures) — the main loop should exit.
///
/// Params：
/// - `api` (`&StripchatApi`)：当前生效的 Stripchat API 客户端 / current Stripchat API client
/// - `username` (`&str`)：主播用户名 / streamer username
/// - `known_model_id` (`&F`)：惰性求值当前 model_id 的闭包 / closure lazily resolving the current model_id
/// - `current_playlist_url` (`&mut String`)：在用清单 URL（命中时换新）/
///   in-use playlist URL (swapped on hit)
/// - `url_prefix` (`&mut String`)：相对分片 URL 的拼接前缀 / resolution prefix for relative segment URLs
/// - `window_track` (`&mut WindowTrack`)：清单窗口追踪状态 / playlist-window tracking state
/// - `seg_timeline` (`&mut SegTimeline`)：分片累计时间轴登记簿 / segment cumulative-timeline ledger
/// - `playlist_refresh_failures` (`&mut u32`)：连续清单刷新失败计数 /
///   consecutive playlist-refresh failure count
/// - `consecutive_cdn_failures` (`&mut usize`)：连续分片失败计数（进入即清零）/
///   consecutive segment-failure count (zeroed on entry)
/// - `last_progress` (`&mut Instant`)：上次有进展的时间 / last-progress timestamp
/// - `skip_sleep` (`&mut bool`)：跳过本轮轮间等待的标记 / flag skipping this round's inter-poll wait
#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_cdn_failure_refresh<F: Fn() -> Option<i64>>(
	api: &StripchatApi,
	username: &str,
	known_model_id: &F,
	current_playlist_url: &mut String,
	url_prefix: &mut String,
	window_track: &mut WindowTrack,
	seg_timeline: &mut SegTimeline,
	playlist_refresh_failures: &mut u32,
	consecutive_cdn_failures: &mut usize,
	last_progress: &mut Instant,
	skip_sleep: &mut bool,
) -> bool {
	// 连续分片失败达到阈值：刷新清单 URL（响应式路径——清单 URL
	// 可能已失效，分片全灭多半由此而来）/ Consecutive segment
	// failures past the threshold: refresh the playlist URL
	// (reactive path — a stale URL is the usual cause of an
	// all-fail burst)
	if *consecutive_cdn_failures >= CDN_FAILURE_REFRESH_THRESHOLD {
		tracing::error!(
			"{}",
			crate::tl!(
				"recorder.fetchErrCdnRefresh",
				username = username,
				count = *consecutive_cdn_failures
			)
		);
		*consecutive_cdn_failures = 0;
		match refresh_playlist_target(api, username, known_model_id(), &*current_playlist_url).await
		{
			PlaylistRefresh::Swapped(new_url) => {
				// 刷新后仍是同一逻辑 URL（含等价 TLD 形态）= 媒体列表
				// 仍是刚失败的那条：按刷新失败计数、不提前重试
				// Still the same logical URL (including equivalent TLD
				// forms) = the media playlist is still the just-failed one:
				// count as refresh failure and keep the normal cadence
				if same_logical_playlist_url(&new_url, current_playlist_url.as_str()) {
					*playlist_refresh_failures += 1;
				} else {
					tracing::info!(
						"{}",
						crate::tl!("recorder.playlistRefreshed", username = username)
					);
					*url_prefix = get_url_prefix(&new_url);
					*current_playlist_url = new_url;
					// URL 换了，MEDIA-SEQUENCE 可能换基线：重置覆盖端点防止误报
					// URL swapped — media-sequence may rebase: reset coverage to avoid false gaps
					window_track.covered_end = None;
					// seq 编号可能随新清单重排：先挂起重编号裁决，
					// 待下轮看到条目后按是否重叠决定是否丢弃旧偏移
					// seq numbering may restart with the new playlist:
					// suspend the decision until the next entries reveal
					// whether the old offsets still overlap
					seg_timeline.renumber();
					*playlist_refresh_failures = 0;
					*last_progress = Instant::now();
					*skip_sleep = true;
				}
			}
			PlaylistRefresh::NotRecordable(status) => {
				tracing::warn!(
					"{}",
					crate::tl!(
						"recorder.streamNotRecordable",
						username = username,
						status = status
					)
				);
				return true;
			}
			PlaylistRefresh::NoUrl(_) => {
				*playlist_refresh_failures += 1;
			}
			PlaylistRefresh::Failed(err) => {
				tracing::error!(
					"{}",
					crate::tl!(
						"recorder.playlistRefreshFailed",
						username = username,
						error = err
					)
				);
				*playlist_refresh_failures += 1;
			}
		}
		if *playlist_refresh_failures >= MAX_PLAYLIST_REFRESH_FAILURES {
			tracing::warn!(
				"{}",
				crate::tl!(
					"recorder.streamEndedPlaylistFail",
					username = username,
					count = *playlist_refresh_failures
				)
			);
			return true;
		}
	}
	// 未命中判停条件：继续录制 / No stop verdict reached — keep recording
	false
}

/// 清单拉取失败后的响应式刷新：先记录拉取错误并清零连续分片失败计数，
/// 再经 `refresh_playlist_target` 重取清单 URL；换新 URL 时重置覆盖端点
/// （此路径不重排时间轴 seq 映射，与原实现一致）并刷新进展/跳过等待。
/// 返回 `true` 表示判停（不可录制或刷新失败达上限），主循环应退出。
///
/// Reactive refresh after the playlist fetch itself failed: logs the fetch
/// error, zeroes the consecutive segment-failure count and re-resolves the
/// playlist URL via `refresh_playlist_target`; a real swap resets the
/// coverage edge (this path deliberately does NOT renumber the timeline seq
/// map, matching the original implementation) and refreshes progress/skips
/// the wait. Returns `true` for a stop verdict (not recordable or too many
/// refresh failures) — the main loop should exit.
///
/// Params：
/// - `api` (`&StripchatApi`)：当前生效的 Stripchat API 客户端 / current Stripchat API client
/// - `username` (`&str`)：主播用户名 / streamer username
/// - `known_model_id` (`&F`)：惰性求值当前 model_id 的闭包 / closure lazily resolving the current model_id
/// - `e` (`&AppError`)：本轮清单拉取的错误 / the playlist-fetch error of this round
/// - `current_playlist_url` (`&mut String`)：在用清单 URL（命中时换新）/
///   in-use playlist URL (swapped on hit)
/// - `url_prefix` (`&mut String`)：相对分片 URL 的拼接前缀 / resolution prefix for relative segment URLs
/// - `window_track` (`&mut WindowTrack`)：清单窗口追踪状态 / playlist-window tracking state
/// - `playlist_refresh_failures` (`&mut u32`)：连续清单刷新失败计数 /
///   consecutive playlist-refresh failure count
/// - `consecutive_cdn_failures` (`&mut usize`)：连续分片失败计数（进入即清零）/
///   consecutive segment-failure count (zeroed on entry)
/// - `last_progress` (`&mut Instant`)：上次有进展的时间 / last-progress timestamp
/// - `skip_sleep` (`&mut bool`)：跳过本轮轮间等待的标记 / flag skipping this round's inter-poll wait
#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_poll_error_refresh<F: Fn() -> Option<i64>>(
	api: &StripchatApi,
	username: &str,
	known_model_id: &F,
	e: &AppError,
	current_playlist_url: &mut String,
	url_prefix: &mut String,
	window_track: &mut WindowTrack,
	playlist_refresh_failures: &mut u32,
	consecutive_cdn_failures: &mut usize,
	last_progress: &mut Instant,
	skip_sleep: &mut bool,
) -> bool {
	tracing::error!(
		"{}",
		crate::tl!("recorder.fetchErrRefresh", username = username, error = e)
	);
	*consecutive_cdn_failures = 0;
	match refresh_playlist_target(api, username, known_model_id(), &*current_playlist_url).await {
		PlaylistRefresh::Swapped(new_url) => {
			// 同一逻辑 URL（含等价 TLD 形态）= 无进展，按刷新失败计数 /
			// Same logical URL (including equivalent TLD forms) = no progress, count as failure
			if same_logical_playlist_url(&new_url, current_playlist_url.as_str()) {
				*playlist_refresh_failures += 1;
			} else {
				tracing::info!(
					"{}",
					crate::tl!("recorder.playlistRefreshed", username = username)
				);
				*url_prefix = get_url_prefix(&new_url);
				*current_playlist_url = new_url;
				// URL 换了，MEDIA-SEQUENCE 可能换基线：重置覆盖端点防止误报
				// URL swapped — media-sequence may rebase: reset coverage to avoid false gaps
				window_track.covered_end = None;
				*playlist_refresh_failures = 0;
				*last_progress = Instant::now();
				*skip_sleep = true;
			}
		}
		PlaylistRefresh::NotRecordable(status) => {
			tracing::warn!(
				"{}",
				crate::tl!(
					"recorder.streamNotRecordableNoUrl",
					username = username,
					status = status
				)
			);
			return true;
		}
		PlaylistRefresh::NoUrl(status) => {
			tracing::warn!(
				"{}",
				crate::tl!(
					"recorder.noPlaylistUrl",
					username = username,
					status = status
				)
			);
			*playlist_refresh_failures += 1;
		}
		PlaylistRefresh::Failed(err) => {
			tracing::error!(
				"{}",
				crate::tl!(
					"recorder.playlistRefreshFailed",
					username = username,
					error = err
				)
			);
			*playlist_refresh_failures += 1;
		}
	}
	if *playlist_refresh_failures >= MAX_PLAYLIST_REFRESH_FAILURES {
		tracing::warn!(
			"{}",
			crate::tl!(
				"recorder.streamEndedPlaylistFail",
				username = username,
				count = *playlist_refresh_failures
			)
		);
		return true;
	}
	// 未命中判停条件：继续录制 / No stop verdict reached — keep recording
	false
}
