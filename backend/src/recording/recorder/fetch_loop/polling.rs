//! 播放清单轮询子模块：清单拉取/轮间预取、滑窗缺口检测与新分片派发。
//!
//! 每拍轮询消费上一拍在轮间预取的清单快照（URL 不符则作废实时拉取），
//! 用媒体序号覆盖/文件名序号步长两条路径检测滑窗缺口，扫描时推进生效
//! init 并顺手预热，最后把新分片快照派发为后台任务（任务本体见
//! `super::segment`），返回前再为下一拍预取清单。
//!
//! Playlist polling submodule: playlist fetch/inter-poll prefetch, window
//! gap detection and new-segment dispatch.
//!
//! Each poll consumes the snapshot prefetched during the previous inter-poll
//! wait (falling back to a live fetch on URL mismatch), detects window gaps
//! via media-sequence coverage or filename-seq strides, advances the
//! effective init while scanning (warming change points in the background),
//! then snapshots new segments into background jobs (see `super::segment`)
//! and rides a next-poll prefetch out the door.

use super::init_cache::{InitCache, prefetch_init};
use super::segment::{SegReport, SegTimeline, spawn_segment_job};
use crate::config::app_state::AppState;
use crate::core::error::Result;
use crate::platform::stripchat::StripchatApi;
use crate::recording::hls::{MouflonKeys, parse_playlist};
use std::collections::HashSet;
use std::sync::Arc;
use tokio::sync::{Semaphore, mpsc};

/// 预取中的播放清单任务：(目标清单 URL, JoinHandle<清单文本>)——URL 一并
/// 记录是因为消费时清单可能已被刷新换 URL，旧快照必须作废。
/// In-flight playlist prefetch: (target playlist URL, JoinHandle<text>) — the
/// URL travels with it because the playlist may have been refreshed to a new
/// URL by consume time, in which case the stale snapshot must be discarded.
pub(super) type PlaylistPrefetch = (String, tokio::task::JoinHandle<Result<String>>);

/// 清单窗口追踪状态（跨轮持久）/ Cross-round playlist-window tracking state
#[derive(Default)]
pub(super) struct WindowTrack {
	/// 跨轮见过的最大文件名序号（无 MEDIA-SEQUENCE 时的回退检测）
	/// Max filename seq seen across rounds (fallback detection when the
	/// playlist lacks MEDIA-SEQUENCE)
	max_seq_seen: Option<u32>,
	/// 从清单内相邻序号学习到的文件名编号步长（回退路径用）
	/// Filename numbering stride learned from adjacent seqs (fallback path)
	seq_step: Option<u32>,
	/// 媒体序号覆盖端点：历次清单已覆盖条目区间 [ms, ms+count) 的最大右端。
	/// 新清单的 ms 超出该端点 = 有条目未见即滑出（权威缺口计数）
	/// Media-sequence coverage end: the max right edge of covered entry
	/// ranges [ms, ms+count) across playlists. A new playlist's ms beyond
	/// it = entries slid out unseen (the authoritative gap count)
	pub(super) covered_end: Option<u64>,
}

/// 轮询一次播放清单并把新分片派发为后台任务。
/// 返回 `(入队分片数, 滑窗缺口分片数, 下一拍清单预取)`。
///
/// Poll the playlist once and dispatch new segments as background jobs.
/// Returns `(segments enqueued, playlist-window gaps, next-poll prefetch)`.
///
/// `downloaded_sequences` 是跨轮次的"已处理"集合（含失败预标记与滑窗缺口
/// 标记）；`window_track` 追踪媒体序号覆盖端点/编号步长，用于检测滑窗
/// 缺口——媒体序号跳变说明中间条目未进过任何快照就滑出窗口，记为缺口。
///
/// `downloaded_sequences` is the cross-poll "handled" set (including failed
/// and window-gap marks); `window_track` carries the media-sequence coverage
/// edge / numbering stride for gap detection — an ms jump means entries slid
/// out before ANY snapshot saw them.
///
/// `playlist_prefetch_in` 是上一拍在轮询间隙预取的清单快照（见
/// [`PlaylistPrefetch`]）：URL 一致则消费它（预取失败回退实时拉取），
/// 不一致则 abort 后实时拉取。返回值的第三个元素是本拍为下一拍预取的
/// 快照，由调用方跨迭代传递。
///
/// `playlist_prefetch_in` is the playlist snapshot prefetched between polls
/// (see [`PlaylistPrefetch`]): consumed when the URL matches (a failed
/// prefetch falls back to a live fetch), aborted + live-fetched otherwise.
/// The 3rd return element is this poll's snapshot for the next one —
/// threaded across iterations by the caller.
///
/// ## Init segment 缓存策略 / Init segment caching strategy
///
/// 每个 `HlsSegment` 在 `init_url` 字段中携带 EXT-X-MAP 变更点（仅变更处
/// 为 `Some`）。扫描清单时维护"当前生效 init"：变更点立即后台预热
/// （[`prefetch_init`] 与 [`OnceCell`] 去重——多拍/多任务同 URL 只下一
/// 次），任务入队时快照当前生效值，写盘时经 [`cached_init`] 取用——
/// 几乎总是已在缓存中。
///
/// Each `HlsSegment` carries an EXT-X-MAP change point in `init_url`
/// (`Some` only at changes). The playlist scan tracks the "effective
/// init": a change point is prefetched in the background right away
/// ([`prefetch_init`] with [`OnceCell`] dedup — one download per URL
/// across polls/jobs), jobs snapshot the effective value at enqueue and
/// pull the bytes via [`cached_init`] at write time — almost always warm.
///
/// Params：
/// - `api` (`&StripchatApi`)：Stripchat API 客户端 / Stripchat API client
/// - `playlist_url` (`&str`)：当前媒体清单 URL / current media playlist URL
/// - `url_prefix` (`&str`)：相对分片 URL 的拼接前缀 / resolution prefix for relative segment URLs
/// - `mouflon_keys` (`&MouflonKeys`)：Mouflon 密钥集 / Mouflon key set
/// - `app_state` (`&AppState`)：应用状态（持久化在线恢复的 keystream） /
///   Application state (persists online-recovered keystreams)
/// - `username` (`&str`)：主播用户名 / streamer username
/// - `session_dir` (`&std::path::Path`)：当前会话目录 / current session directory
/// - `downloaded_sequences` (`&mut HashSet<u32>`)：跨轮"已处理"序号集合（含失败预标记与缺口标记）/
///   cross-poll "handled" seq set (including failed and window-gap marks)
/// - `window_track` (`&mut WindowTrack`)：清单窗口追踪状态 / playlist-window tracking state
/// - `seg_timeline` (`&mut SegTimeline`)：分片累计时间轴登记簿 / segment cumulative-timeline ledger
/// - `cur_init_url` (`&mut Option<String>`)：当前生效 init URL（跨轮沿用）/
///   effective init URL carried across polls
/// - `init_cache` (`&InitCache`)：共享 init 段缓存 / shared init-segment cache
/// - `seg_permits` (`&Arc<Semaphore>`)：分片任务并发许可信号量 / segment-job permit semaphore
/// - `report_tx` (`&mpsc::UnboundedSender<SegReport>`)：任务回报通道 / job report channel
/// - `playlist_prefetch_in` (`Option<PlaylistPrefetch>`)：上一拍预取的清单快照 /
///   playlist snapshot prefetched during the previous round
#[allow(clippy::too_many_arguments)]
pub(super) async fn poll_once(
	api: &StripchatApi,
	playlist_url: &str,
	url_prefix: &str,
	mouflon_keys: &MouflonKeys,
	app_state: &AppState,
	username: &str,
	session_dir: &std::path::Path,
	downloaded_sequences: &mut HashSet<u32>,
	window_track: &mut WindowTrack,
	seg_timeline: &mut SegTimeline,
	cur_init_url: &mut Option<String>,
	init_cache: &InitCache,
	seg_permits: &Arc<Semaphore>,
	report_tx: &mpsc::UnboundedSender<SegReport>,
	playlist_prefetch_in: Option<PlaylistPrefetch>,
) -> Result<(usize, u64, Option<PlaylistPrefetch>)> {
	// 消费上一拍在轮询间隙预取的清单快照：URL 一致才能用（清单刷新/
	// 轮换后旧快照作废重建）；预取任务失败/恐慌时回退实时拉取，语义不变。
	// Consume the playlist snapshot prefetched between polls — usable only
	// for the same URL (stale snapshots from before a refresh/rotation are
	// discarded); a failed/panicked prefetch falls back to a live fetch so
	// semantics stay unchanged.
	let playlist = match playlist_prefetch_in {
		Some((url, handle)) if url == playlist_url => match handle.await {
			Ok(Ok(text)) => text,
			_ => api.fetch_playlist(playlist_url).await?,
		},
		Some((_, handle)) => {
			handle.abort();
			api.fetch_playlist(playlist_url).await?
		}
		None => api.fetch_playlist(playlist_url).await?,
	};

	// 未知 pkey 在线恢复：以 `_auto.m3u8` 最近声明的完整 pkey 列表为准，只要
	// 本地缺少可用密钥且存在非空 pdkey 参照，就机会性拉取目标/参照清单；恢复结果
	// 立即参与本次解析并持久化，下一轮 API 快照会自然接管。
	// Online recovery for unknown pkeys: using the complete pkey list most recently
	// advertised by `_auto.m3u8`, target/reference playlists are opportunistically
	// fetched whenever local usable key material is missing and a non-empty pdkey
	// reference exists. Recovered keys participate in this parse immediately and are
	// persisted, so the next API snapshot naturally takes over.
	let mut effective_mouflon_keys = mouflon_keys.clone();
	for recovered in api
		.recover_master_missing_mouflon_keystreams(playlist_url, &playlist)
		.await
	{
		match app_state.store_recovered_mouflon_keystream(&recovered.pkey, &recovered.keystream) {
			Ok(true) => {
				effective_mouflon_keys
					.keystreams
					.insert(recovered.pkey.clone(), recovered.keystream.clone());
			}
			Ok(false) => {
				// 持久化判定已有值更合适（例如并发会话先写入了更长 keystream）时，
				// 以最新持久化值为准，避免本轮继续使用冲突结果。
				// When persistence decides an existing value is preferable (for
				// example, another session already wrote a longer keystream), use
				// the latest persisted value instead of the conflicting result.
				let authoritative = app_state
					.get_mouflon_keys()
					.key_stream(&recovered.pkey)
					.unwrap_or_else(|| recovered.keystream.clone());
				effective_mouflon_keys
					.keystreams
					.insert(recovered.pkey.clone(), authoritative);
			}
			Err(error) => {
				// 写盘失败不浪费已经验证过的恢复结果，本轮仍可用它解密；冷却会
				// 防止下一轮立刻重复拉取参照清单。
				// Do not waste an already verified recovery on a save failure; it can
				// still decrypt this round, while the cooldown prevents another
				// immediate reference fetch on the next poll.
				effective_mouflon_keys
					.keystreams
					.insert(recovered.pkey.clone(), recovered.keystream.clone());
				tracing::warn!(
					"{}",
					crate::tl!(
						"stripchat.mouflonKpaPersistFailed",
						pkey = recovered.pkey,
						error = error.to_string()
					)
				);
				continue;
			}
		}
		tracing::info!(
			"{}",
			crate::tl!(
				"stripchat.mouflonKpaRecovered",
				pkey = recovered.pkey,
				referencePkey = recovered.reference_pkey,
				sequence = recovered.sequence,
				bytes = recovered.keystream.len()
			)
		);
	}
	let segments = parse_playlist(&playlist, url_prefix, &effective_mouflon_keys)?;

	// URL 切换后的重编号裁决必须等看到新清单条目：有重叠 seq 时保留
	// 旧偏移，避免重叠窗口被第二次计入累计时长。
	// A post-swap renumber can only be decided after seeing the new
	// playlist entries: overlapping seqs keep their old offsets so the
	// overlap window is not counted twice in the cumulative duration.
	seg_timeline.reconcile_renumber(segments.iter().map(|seg| seg.sequence));

	// 清单滑窗缺口检测——两条路径：
	//
	// ① 媒体序号覆盖（首选）：`#EXT-X-MEDIA-SEQUENCE` 是发布侧"已下发
	// 条目数"的权威计数。历次清单覆盖区间 [ms, ms+count)，新清单 ms 超出
	// 历史右端 = 有条目未进过我们任何快照就滑出窗口——这才是真实缺失。
	// 文件名序号跳号但条目一条不少（源侧重编号）→ 覆盖无缺口 → 不报。
	//
	// ② 文件名序号检测（无该标签时回退）：取清单内相邻文件名序号最小
	// 正差为步长（实测有流 +2 编号），prev+k*step 枚举缺失槽位。
	//
	// Playlist window-gap detection — two paths:
	//
	// ① media-sequence coverage (preferred): EXT-X-MEDIA-SEQUENCE is the
	// publisher's authoritative "entries served" counter. Each playlist
	// covers [ms, ms+count); a new ms beyond the running right edge means
	// entries slid out before ANY of our snapshots — the true loss. A
	// filename-seq jump with full entry coverage = publisher renumbering,
	// not a loss — correctly unreported.
	//
	// ② filename-seq fallback (tag absent): learn the stride from the
	// smallest positive adjacent delta (+2 numbering exists in the wild)
	// and enumerate missing slots at prev+k*step.
	let media_seq: Option<u64> = playlist.lines().find_map(|l| {
		l.strip_prefix("#EXT-X-MEDIA-SEQUENCE:")
			.and_then(|v| v.trim().parse().ok())
	});

	let mut gap_missing: Vec<u32> = Vec::new();
	let mut gap_failures = 0u64;
	if let Some(ms) = media_seq {
		let mut lost = 0u64;
		let mut lost_from = 0u64;
		if let Some(end) = window_track.covered_end {
			lost = ms.saturating_sub(end);
			lost_from = end;
		}
		// 覆盖端点单调前进：取 max(end, ms+count)——窗口回退/重列不算
		// Advance the coverage edge monotonically: max(end, ms+count) —
		// window regressions/re-listings don't count
		window_track.covered_end = Some(
			window_track
				.covered_end
				.unwrap_or(0)
				.max(ms + segments.len() as u64),
		);
		if lost > 0 {
			gap_failures += lost;
			// 滑出的条目其文件名序号未知（从未见过），报告发布侧条目
			// 索引区间 [end, ms) 作为 range / the slid entries' filename
			// seqs are unknowable (never seen) — report the publisher's
			// entry-index range [end, ms) instead
			tracing::warn!(
				"{}",
				crate::tl!(
					"recorder.playlistGap",
					username = username,
					count = lost,
					range = format!("ms {lost_from}..{ms}")
				)
			);
		}
	} else {
		let mut prev_listed: Option<u32> = None;
		for seg in &segments {
			// 清单内相邻序号差更新步长（只取更小值；大差值多半是真实缺口，
			// 不污染步长）/ shrink the stride with adjacent deltas (larger
			// deltas are likely real gaps — must not corrupt the stride)
			if let Some(p) = prev_listed {
				let d = seg.sequence.saturating_sub(p);
				if d > 0 && window_track.seq_step.is_none_or(|s| d < s) {
					window_track.seq_step = Some(d);
				}
			}
			prev_listed = Some(seg.sequence);

			// 相对历史最大值的跳变：按步长枚举中间缺失槽位 /
			// jump vs. the running max → enumerate missing slots by stride
			let step = window_track.seq_step.unwrap_or(1).max(1);
			if let Some(prev) = window_track.max_seq_seen
				&& seg.sequence > prev + step
			{
				let mut missing = prev + step;
				while missing < seg.sequence {
					if downloaded_sequences.insert(missing) {
						gap_missing.push(missing);
					}
					missing += step;
				}
			}
			if window_track.max_seq_seen.is_none_or(|m| seg.sequence > m) {
				window_track.max_seq_seen = Some(seg.sequence);
			}
		}
		gap_failures += gap_missing.len() as u64;
		if !gap_missing.is_empty() {
			tracing::warn!(
				"{}",
				crate::tl!(
					"recorder.playlistGap",
					username = username,
					count = gap_missing.len(),
					range = fmt_seq_ranges(&gap_missing)
				)
			);
		}
	}

	// 派发新分片为后台任务：扫描时同步推进生效 init（含已下载分片的
	// 变更点——它决定后续新分片携带哪个 init），变更点顺手后台预热；
	// 每个新分片入队时快照目录/init/尾条标记并标记为已处理，回报经
	// report_tx 统一送达。
	// Dispatch new segments as background jobs: advance the effective init
	// while scanning (including change points on already-downloaded segs —
	// they decide which init later new segs carry) and warm every change
	// point in the background; each new seg is marked handled and enqueued
	// with a dir/init/tail snapshot, reporting back over report_tx.
	let last_idx = segments.len().saturating_sub(1);
	let mut enqueued = 0usize;
	for (idx, seg) in segments.iter().enumerate() {
		if let Some(new_init) = &seg.init_url {
			*cur_init_url = Some(new_init.clone());
			prefetch_init(init_cache, api, new_init);
		}
		// 每条目都登记时间轴偏移（含已处理条目——其时长同样占位）；
		// 必须在 contains 判定之前，否则重复出现的条目会把后面的累计
		// 轴推歪。
		// Register every entry on the timeline (handled ones included —
		// their durations still occupy space); this must run BEFORE the
		// contains check or re-listed entries would skew the cumulative
		// axis for everything after them.
		let tfdt_offset = seg_timeline.register(seg.sequence, seg.duration_secs);
		if downloaded_sequences.contains(&seg.sequence) {
			continue;
		}
		// 立即标记为"已处理"：任务在飞期间清单再次列出它不会重复派发；
		// 终判（写盘/逐出/失败）都在任务内完成，标记一旦设置便保持
		// Mark "handled" right away: re-listings while the job is in flight
		// won't re-dispatch; terminal verdicts (written/evicted/failed) are
		// all reached inside the job — a mark, once set, stays
		downloaded_sequences.insert(seg.sequence);
		enqueued += 1;
		spawn_segment_job(
			api,
			username,
			seg,
			idx == last_idx,
			tfdt_offset,
			cur_init_url.clone(),
			session_dir,
			init_cache,
			seg_permits,
			report_tx,
		);
	}

	// 返回前确保带一个下一拍清单预取：与轮间等待并行，快照密度由
	// 「轮询间隔 + 清单拉取耗时」决定，分片下载快慢不再参与。
	// Always ride a next-poll playlist prefetch out the door: it overlaps
	// the inter-poll wait, so snapshot density is governed by "poll
	// interval + playlist fetch time" — segment download speed no longer
	// participates.
	Ok((
		enqueued,
		gap_failures,
		Some(spawn_playlist_prefetch(api, playlist_url)),
	))
}

/// 后台预取一次播放清单（与轮间等待并行）/ Spawn a background playlist
/// fetch (parallel to the inter-poll wait).
///
/// Params：
/// - `api` (`&StripchatApi`)：Stripchat API 客户端 / Stripchat API client
/// - `url` (`&str`)：待预取的媒体清单 URL / media playlist URL to prefetch
fn spawn_playlist_prefetch(api: &StripchatApi, url: &str) -> PlaylistPrefetch {
	let api = api.clone();
	let url_owned = url.to_string();
	let fetch_url = url_owned.clone();
	let handle = tokio::spawn(async move { api.fetch_playlist(&fetch_url).await });
	(url_owned, handle)
}

/// 把一串升序序号压缩成区间字符串，用于缺口日志。等差连续段合并：
/// +1 记作 `a-b`，其他步长记作 `a-b(+N)`（如 `448-452(+2)`），孤立的记 `a`。
/// Compress an ascending seq list into ranges for gap logs. Constant-stride
/// runs merge as `a-b` for +1 or `a-b(+N)` for stride N (e.g. `448-452(+2)`);
/// a lone seq renders as `a`.
///
/// Params：
/// - `seqs` (`&[u32]`)：升序序号列表 / ascending sequence list
fn fmt_seq_ranges(seqs: &[u32]) -> String {
	let mut out = String::new();
	let mut i = 0;
	while i < seqs.len() {
		let start = seqs[i];
		// 本段步长由首个差值决定；后续差值相同则并入同一区间 /
		// the run's stride is fixed by the first delta; equal deltas join it
		let run_step = if i + 1 < seqs.len() {
			seqs[i + 1] - start
		} else {
			0
		};
		let mut end = start;
		while i + 1 < seqs.len() && seqs[i + 1] - end == run_step {
			i += 1;
			end = seqs[i];
		}
		if !out.is_empty() {
			out.push(',');
		}
		if end == start {
			out.push_str(&start.to_string());
		} else if run_step == 1 {
			out.push_str(&format!("{start}-{end}"));
		} else {
			out.push_str(&format!("{start}-{end}(+{run_step})"));
		}
		i += 1;
	}
	out
}
