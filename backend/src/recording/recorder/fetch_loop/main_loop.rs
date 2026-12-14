//! 录制主循环子模块：[`RecorderManager::recording_loop`] 与轮询节拍常量。
//!
//! 主循环只做三件事——轮询清单（`super::polling`）、缺口检测、把新分片
//! 入队（任务本体见 `super::segment`）；清单 URL 的预热/响应式刷新编排见
//! `super::refresh`，实时统计落盘见 `super::stats`。
//!
//! Recording main-loop submodule: [`RecorderManager::recording_loop`] and
//! the polling-cadence constants.
//!
//! The loop itself only polls playlists (`super::polling`), detects window
//! gaps and enqueues new segments (job bodies live in `super::segment`); the
//! warm/reactive playlist-URL refresh orchestration lives in
//! `super::refresh` and live-stats persistence in `super::stats`.

use super::super::RecorderManager;
use super::init_cache::InitCache;
use super::polling::{PlaylistPrefetch, WindowTrack, poll_once};
use super::refresh::{handle_cdn_failure_refresh, handle_poll_error_refresh, warm_refresh_tick};
use super::segment::{SegReport, SegTimeline};
use crate::core::emitter::Emitter;
use crate::core::error::Result;
use crate::platform::stripchat::StripchatApi;
use crate::recording::hls::get_url_prefix;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{Semaphore, mpsc};

/// 播放清单轮询间隔：live 媒体清单 `TARGETDURATION:2`（窗口 ~3 条），
/// 1.2s 一拍让相邻快照有约 40% 重叠——单条分片至多被错过一拍。
/// Playlist poll interval: live media playlists run `TARGETDURATION:2`
/// (~3-entry window); a 1.2s beat overlaps adjacent snapshots by ~40% —
/// a segment can be missed by at most one beat.
const POLL_INTERVAL: Duration = Duration::from_millis(1200);

/// 同时在飞的分片任务数上限：实测单连接 ~0.16MB/s、聚合需求 ~0.5MB/s，
/// 8 路并发留足余量，又不会在 CDN 抖动时把连接风暴打到全灭。
/// Max in-flight segment jobs: measured ~0.16MB/s per connection with a
/// ~0.5MB/s aggregate need — 8 lanes leaves ample headroom without
/// turning CDN turbulence into a self-inflicted connection storm.
const SEG_JOB_PERMITS: usize = 8;

/// 「无进展」判停阈值：既无新分片入队也无分片写盘持续该时长，认定直播
/// 流实质停滞（清单冻结或窗口空转），正常下播/刷新路径另有计数兜底。
/// Stall verdict: with neither enqueues nor writes for this long the
/// stream is treated as effectively stalled (frozen playlist or a window
/// sliding past with nothing to do); normal end/refresh paths have their
/// own counters.
const STALL_TIMEOUT: Duration = Duration::from_secs(45);

impl RecorderManager {
	/// 录制主循环：持续拉取 HLS 播放列表、把新分片派发给有界后台任务，
	/// 并统一收取任务回报更新统计与轮转。代理设置和 Mouflon 密钥在每次
	/// 循环迭代时动态读取，变更后立即生效（新派发的任务使用新 api）。
	///
	/// Recording main loop: continuously fetches HLS playlists, dispatches
	/// new segments to bounded background jobs and collects job reports for
	/// stats and rotation. Proxy settings and Mouflon keys are read
	/// dynamically each iteration and take effect immediately (newly
	/// dispatched jobs pick up the new api).
	///
	/// Params：
	/// - `username` (`&str`)：主播用户名 / streamer username
	/// - `playlist_url` (`&str`)：初始媒体清单 URL / initial media playlist URL
	/// - `session_dir` (`&mut PathBuf`)：会话目录（轮转时原地换绑新目录）/
	///   session directory (rebound in place on rotation)
	/// - `stop_rx` (`mpsc::Receiver<()>`)：手动停止信号接收端 / manual stop-signal receiver
	/// - `emitter` (`Arc<dyn Emitter>`)：事件发射器 / event emitter
	pub(in crate::recording::recorder) async fn recording_loop(
		self: &Arc<Self>,
		username: &str,
		playlist_url: &str,
		session_dir: &mut PathBuf,
		mut stop_rx: mpsc::Receiver<()>,
		emitter: Arc<dyn Emitter>,
	) -> Result<()> {
		// 每次刷新 playlist 时都重新读取 model_id：录制过程中若因主播改名触发过
		// AppState::rename_streamer，追踪列表里该主播的用户名会变化，此处需要
		// 用当前实际记录的 model_id（而非录制开始时的快照）传给 get_stream_info
		// 做改名反查兜底。
		//
		// Re-read model_id on every playlist refresh: if a rename triggered
		// AppState::rename_streamer during recording, the tracked entry's username may
		// have changed. Use the currently recorded model_id (not a snapshot taken at
		// recording start) as the get_stream_info rename-lookup fallback.
		let known_model_id = || -> Option<i64> {
			self.state
				.get_streamers()
				.into_iter()
				.find(|s| s.username == username)
				.and_then(|s| s.model_id)
		};
		// 初始设置快照，用于检测变更 / Initial settings snapshot for change detection
		let mut last_settings = self.state.get_settings();
		let mut api = StripchatApi::new(
			last_settings.api_proxy_url.as_deref(),
			last_settings.cdn_proxy_url.as_deref(),
			last_settings.sc_mirror_url.as_deref(),
			Some(last_settings.sc_mirror_scheme.as_str()),
			Arc::clone(&self.preferred_tld_by_node),
			last_settings.ech_enabled,
		)?
		.with_mouflon_keys(self.state.get_mouflon_keys())
		.with_resolution_selection(
			last_settings.preferred_resolution,
			&last_settings.resolution_preference,
		)
		.with_codec_selection(&last_settings.preferred_codec);
		let mut current_playlist_url = playlist_url.to_string();
		let mut url_prefix = get_url_prefix(&current_playlist_url);

		let mut downloaded_sequences: HashSet<u32> = HashSet::new();
		// 清单窗口追踪：缺口检测/编号步长/媒体序号覆盖的跨轮状态
		// Playlist-window tracking: cross-round state for gap detection,
		// numbering stride and media-sequence coverage
		let mut window_track = WindowTrack::default();
		// 分片累计时间轴登记簿：跨轮/跨轮转持续——fMP4 分片的 tfdt 目标
		// 值都从这里出（清单 EXTINF 累计，替代不可信的源侧 tfdt）
		// Segment cumulative-timeline ledger: persists across polls and
		// rotations — every fMP4 segment's target tfdt comes from it
		// (EXTINF accumulation, replacing the untrustworthy source tfdt)
		let mut seg_timeline = SegTimeline::default();
		// 轮询间隙预取的下一轮清单快照（跨迭代传递；URL 不符时在消费侧作废）
		// Next-poll playlist snapshot prefetched between polls (threaded
		// across iterations; a URL mismatch discards it on the consume side)
		let mut playlist_prefetch: Option<PlaylistPrefetch> = None;
		// 当前生效的 init URL：EXT-X-MAP 变更点更新，跨轮沿用（分片任务在
		// 入队时快照它）/ Effective init URL: updated at EXT-X-MAP change
		// points, carried across polls (jobs snapshot it at enqueue)
		let mut cur_init_url: Option<String> = None;
		// 分片任务并发上限与回报通道 / Bounded job permits and the report channel
		let seg_permits = Arc::new(Semaphore::new(SEG_JOB_PERMITS));
		let (report_tx, mut report_rx) = mpsc::unbounded_channel::<SegReport>();
		// 按 URL 去重的共享 init 缓存 / Per-URL deduplicated init cache
		let init_cache: InitCache = Arc::new(parking_lot::Mutex::new(HashMap::new()));
		let mut recorded_secs = 0.0f64;
		let mut playlist_refresh_failures = 0;
		let mut consecutive_cdn_failures: usize = 0;
		let mut last_size_snapshot: Option<(u64, Instant)> = None;
		// 累计成功下载的分片数 / Total successfully downloaded segments
		let mut total_downloaded: u64 = 0;
		// 累计下载失败的分片数 / Total failed segment downloads
		let mut total_failed: u64 = 0;
		// 上次有进展（新分片入队或有分片写盘）的时间：无进展超时判停
		// Last-progress timestamp (a new enqueue or a write refreshes it):
		// the stall verdict
		let mut last_progress = Instant::now();
		let mut last_warm_refresh = Instant::now();
		// 在飞的预热刷新任务（one-shot spawn；结果在下一轮循环开头收取）
		// In-flight warm-refresh task (one-shot spawn; its result is collected
		// at the top of the next loop round)
		let mut warm_task: Option<tokio::task::JoinHandle<Result<String>>> = None;

		tracing::info!(
			"{}",
			crate::tl!(
				"recorder.started",
				username = username,
				dir = session_dir.display()
			)
		);

		loop {
			// 检测代理/密钥设置变更，变更时重建 api 实例使其立即生效
			// Detect proxy/key setting changes and rebuild api instance for immediate effect
			let current_settings = self.state.get_settings();
			let current_mouflon_keys = self.state.get_mouflon_keys();
			let proxy_changed = current_settings.api_proxy_url != last_settings.api_proxy_url
                || current_settings.cdn_proxy_url != last_settings.cdn_proxy_url
                || current_settings.sc_mirror_url != last_settings.sc_mirror_url
                || current_settings.sc_mirror_scheme != last_settings.sc_mirror_scheme
                // ECH 开关改变客户端 TLS 栈，属同一重建条件 /
                // The ECH toggle changes the client TLS stack — same rebuild condition
                || current_settings.ech_enabled != last_settings.ech_enabled;
			let stream_selection_changed = current_settings.preferred_resolution
				!= last_settings.preferred_resolution
				|| current_settings.resolution_preference != last_settings.resolution_preference
				|| current_settings.preferred_codec != last_settings.preferred_codec;
			let keys_changed = current_mouflon_keys != *api.mouflon_keys();
			if proxy_changed || stream_selection_changed || keys_changed {
				match StripchatApi::new(
					current_settings.api_proxy_url.as_deref(),
					current_settings.cdn_proxy_url.as_deref(),
					current_settings.sc_mirror_url.as_deref(),
					Some(current_settings.sc_mirror_scheme.as_str()),
					Arc::clone(&self.preferred_tld_by_node),
					current_settings.ech_enabled,
				) {
					Ok(new_api) => {
						api = new_api
							.with_mouflon_keys(current_mouflon_keys)
							.with_resolution_selection(
								current_settings.preferred_resolution,
								&current_settings.resolution_preference,
							)
							.with_codec_selection(&current_settings.preferred_codec);
						tracing::info!(
							"{}",
							crate::tl!("recorder.apiRebuilt", username = username)
						);
					}
					Err(e) => {
						tracing::warn!(
							"{}",
							crate::tl!("recorder.apiRebuildFailed", username = username, error = e)
						);
					}
				}
				last_settings = current_settings.clone();
			}
			let mouflon_keys = api.mouflon_keys().clone();

			// 预热刷新：收取上一轮后台任务结果并按期 spawn 新一轮（编排逻辑
			// 见 refresh 子模块）/ Warm-refresh tick: collect last round's
			// background result and spawn a new round when due (orchestration
			// lives in the `refresh` submodule)
			warm_refresh_tick(
				&api,
				username,
				&known_model_id,
				&mut warm_task,
				&mut last_warm_refresh,
				&mut current_playlist_url,
				&mut url_prefix,
				&mut window_track,
				&mut seg_timeline,
				&mut playlist_refresh_failures,
			)
			.await;

			// 收取分片任务回报：写盘计入时长与成功数、尾条未就绪撤销标记、
			// 逐出/失败计入失败数（失败还喂连续失败阈值）。随后做轮转检查——
			// 轮转只发生在回报边界，天然对齐分片边界。
			// Collect segment-job reports: writes feed duration/success,
			// a not-ready tail clears its handled mark, evictions/failures
			// count as failed (failures also feed the threshold). Rotation
			// is then checked at the report boundary — naturally aligned to
			// segment boundaries.
			let mut stats_dirty = false;
			while let Ok(report) = report_rx.try_recv() {
				stats_dirty = true;
				match report {
					SegReport::Written {
						dir, duration_secs, ..
					} => {
						total_downloaded += 1;
						consecutive_cdn_failures = 0;
						// 只把落进当前会话目录的写入计入时长——轮转后晚到的
						// 旧目录回报属于上一会话
						// Only writes landing in the CURRENT session dir count
						// toward duration — a late report for a rotated-out dir
						// belongs to the previous session
						if dir == *session_dir {
							recorded_secs += duration_secs;
						}
						last_progress = Instant::now();
					}
					SegReport::Evicted => {
						total_failed += 1;
					}
					SegReport::DownloadFailed => {
						total_failed += 1;
						consecutive_cdn_failures += 1;
					}
				}
			}

			// 录制时长上限轮转（在分片回报边界切换）：成功才归零，失败
			// 保留下轮再试 / Rotate at the report boundary once the duration
			// cap is reached: reset only on success — kept for a retry next
			// round on failure
			let limit = self.state.get_settings().max_recording_duration_secs;
			if limit > 0 && recorded_secs >= limit as f64 {
				match self.rotate_session(username, session_dir, &emitter) {
					Ok(()) => {
						recorded_secs = 0.0;
						// 新会话目录起全新时间轴（旧目录的在飞任务仍按旧
						// 快照偏移写盘，与旧清单自洽）/ New session dir
						// starts a fresh timeline (in-flight jobs still
						// write to the old dir with old offsets, consistent
						// with the old playlist)
						seg_timeline.reset();
					}
					Err(e) => {
						tracing::warn!(
							"{}",
							crate::tl!("recorder.rotateFailed", username = username, error = e)
						);
					}
				}
			}

			let mut skip_sleep = false;

			// 连续分片失败达到阈值：响应式刷新清单 URL（编排逻辑见 refresh
			// 子模块）；返回 true = 不可录制/刷新失败达上限，判停退出
			// Consecutive segment failures past the threshold: reactive
			// playlist refresh (orchestration in the `refresh` submodule) —
			// true means not-recordable or refresh failures exhausted, a
			// stop verdict
			if handle_cdn_failure_refresh(
				&api,
				username,
				&known_model_id,
				&mut current_playlist_url,
				&mut url_prefix,
				&mut window_track,
				&mut seg_timeline,
				&mut playlist_refresh_failures,
				&mut consecutive_cdn_failures,
				&mut last_progress,
				&mut skip_sleep,
			)
			.await
			{
				break;
			}

			// 无进展判停：清单能拉但一直无新分片入队也无写盘——流实质停滞
			// Stall verdict: the playlist still fetches but nothing new was
			// enqueued and nothing was written for STALL_TIMEOUT
			if last_progress.elapsed() >= STALL_TIMEOUT {
				tracing::warn!(
					"{}",
					crate::tl!("recorder.streamStalled", username = username)
				);
				break;
			}

			tokio::select! {
				_ = stop_rx.recv() => {
					tracing::info!("{}", crate::tl!("recorder.stopSignal", username = username));
					break;
				}
				result = poll_once(
					&api,
					&current_playlist_url,
					&url_prefix,
					&mouflon_keys,
					self.state.as_ref(),
					username,
					session_dir,
					&mut downloaded_sequences,
					&mut window_track,
					&mut seg_timeline,
					&mut cur_init_url,
					&init_cache,
					&seg_permits,
					&report_tx,
					playlist_prefetch.take(),
				) => {
					match result {
						Ok((enqueued, gap_failures, next_prefetch)) => {
							// 轮间预取的下一拍清单快照，存给下一次迭代消费
							// Inter-poll playlist snapshot — consumed by the
							// next iteration (URL-matched there; stale ones
							// are aborted on consume)
							playlist_prefetch = next_prefetch;
							// 滑窗缺口：不是 CDN 故障（不触发清单刷新），但
							// 是文件里的真实缺失，同样计入失败统计 /
							// window gaps aren't CDN failures (no playlist
							// refresh) but are real file gaps — counted all
							// the same
							if gap_failures > 0 {
								total_failed += gap_failures;
								stats_dirty = true;
							}
							// 注意入队/缺口不刷新 last_progress：只有真正
							// 写盘才算进展，否则「清单健康但分片永远写不进」
							// （CDN 全死）会无限空转不退出
							// Enqueues/gaps deliberately do NOT refresh
							// last_progress: only an actual write counts as
							// progress — otherwise "playlist healthy but
							// nothing ever writes" (CDN dead) would spin
							// forever
							if enqueued > 0 || gap_failures > 0 {
								// 有活干的拍跳过轮间等待：落后清单窗口时下一拍
								// 立即消化在飞预取 / busy beats skip the wait:
								// when behind the window the next beat drains
								// the in-flight prefetch right away
								skip_sleep = true;
							}
						}
						Err(e) => {
							// 清单拉取失败：响应式刷新（编排逻辑见 refresh 子模块），
							// true = 判停退出 / Playlist fetch failed: reactive refresh
							// (orchestration in `refresh`) — true is a stop verdict
							if handle_poll_error_refresh(
								&api,
								username,
								&known_model_id,
								&e,
								&mut current_playlist_url,
								&mut url_prefix,
								&mut window_track,
								&mut playlist_refresh_failures,
								&mut consecutive_cdn_failures,
								&mut last_progress,
								&mut skip_sleep,
							)
							.await
							{
								break;
							}
						}
					}
				}
			}

			// 任一回报告或缺口即刷新统计：此前整个落盘/上报块只在成功轮
			// 写盘，全失败轮与收尾前的失败计数永远不会写进 meta/stats
			// （分片缺失但失败数没写入的根因）
			// Flush stats whenever a report OR a gap occurred: this block
			// previously ran only on successful rounds, so all-failed rounds
			// and last-moment failures were never persisted (the "segments
			// missing but no failed count" bug)
			if stats_dirty {
				self.flush_live_stats(
					session_dir,
					downloaded_sequences.len(),
					total_downloaded,
					total_failed,
					&mut last_size_snapshot,
					&emitter,
				);
			}

			if !skip_sleep {
				tokio::time::sleep(POLL_INTERVAL).await;
			}
		}

		// 退出时丢弃可能在飞的预热任务，避免泄漏 / Abort any in-flight warm task on exit
		if let Some(h) = warm_task {
			h.abort();
		}
		// 在飞的分片任务不逐个取消：它们持有自己的目录快照，写完即自然
		// 结束（合并按 playlist.m3u8 清单读，晚到条目写得上就进合并，
		// 赶不上也不影响正确性）/ In-flight segment jobs are not aborted:
		// they hold their own dir snapshot and finish on their own — the
		// merge reads playlist.m3u8, so a late entry either makes the merge
		// or is harmlessly left behind

		// 收尾统计落盘：末轮的失败/成功计数可能尚未写入（此前只有成功轮
		// 才触发写盘），退出前统一补写 meta 与管理器缓存
		// Final stats flush on exit: the last rounds' counts may not have
		// been persisted yet (only successful rounds used to trigger
		// writes) — backfill meta and the manager cache before leaving
		self.persist_final_stats(session_dir, total_downloaded, total_failed);

		// 缺口终报：total_failed 语义为「累计失败」，即文件里的真实缺口
		// 分片数 / exit report of the real gap count: total_failed is the
		// segments truly missing from the file
		if total_failed > 0 {
			tracing::warn!(
				"{}",
				crate::tl!(
					"recorder.segmentsLostOnExit",
					username = username,
					count = total_failed
				)
			);
		}

		tracing::info!(
			"{}",
			crate::tl!(
				"recorder.finished",
				username = username,
				dir = session_dir.display()
			)
		);
		Ok(())
	}
}
