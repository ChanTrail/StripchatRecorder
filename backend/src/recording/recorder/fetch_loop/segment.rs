//! 分片任务生命周期子模块：入队快照、累计时间轴登记簿、任务回报与任务本体。
//!
//! 轮询循环（`super::polling`）把新分片快照为 [`PendingSeg`] 并派发为信号量
//! 有界的后台任务；任务本体带退避重试地下载 → 取 init（共享缓存）→ 头拼接
//! → ffmpeg 转 fMP4 → 按序号有序写入 m3u8 → 经 [`SegReport`] 回报主循环。
//! [`SegTimeline`] 按清单条目序累计 EXTINF 时长，产出写盘所需的 tfdt 偏移。
//!
//! Segment-job lifecycle submodule: enqueue snapshots, the cumulative
//! timeline ledger, job reports and the job body.
//!
//! The poll loop (`super::polling`) snapshots new segments into [`PendingSeg`]
//! and dispatches them as semaphore-bounded background jobs; the job body
//! downloads with backoff retries → fetches the init (shared cache) →
//! concatenates the header → converts with ffmpeg → inserts into m3u8 in seq
//! order → reports back over [`SegReport`]. [`SegTimeline`] accumulates EXTINF
//! durations in playlist order, yielding the tfdt offsets used at write time.

use super::init_cache::{InitCache, cached_init};
use crate::core::error::AppError;
use crate::platform::stripchat::StripchatApi;
use crate::recording::ffmpeg_util::{convert_to_m4s, insert_to_m3u8_sorted};
use crate::recording::hls::HlsSegment;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Semaphore, mpsc};

/// 分片下载重试（首次失败之后）：500ms → 1s → 2s 退避，共 3 次。
/// Segment retries after the first failure: 500ms → 1s → 2s backoff, 3 total.
const RETRY_DELAYS_MS: [u64; 3] = [500, 1000, 2000];

/// 待下载分片任务：入队时刻快照——会话目录、生效 init URL、是否清单尾
/// 条目都按入队当时固定（轮候期间清单/目录可能已轮换）。
/// Queued segment job: snapshotted at enqueue — session dir, effective
/// init URL and the tail flag are frozen at that moment (the playlist and
/// the dir may have moved on while the job waited for a permit).
struct PendingSeg {
	/// 分片序号 / segment sequence number
	seq: u32,
	/// 分片 URL / segment URL
	url: String,
	/// 入队时生效的 init URL（沿用最近一次 EXT-X-MAP 变更点）
	/// Effective init URL at enqueue (inherited from the latest EXT-X-MAP
	/// change point)
	init_url: Option<String>,
	/// 分片时长（#EXTINF，秒）/ segment duration in seconds
	duration_secs: f64,
	/// 入队时是否清单最后一条（尾条常常尚未发布完，404 时按退避继续重试
	/// 而非立即判逐出——给发布延迟留余地）
	/// Whether it was the last playlist entry at enqueue (the tail is
	/// often not fully published yet — a 404 keeps backing off instead of
	/// being called evicted outright, giving the publish lag room)
	is_tail: bool,
	/// 入队时的会话目录快照（轮转后晚到的写仍落旧目录，由收尾合并兜底）
	/// Session-dir snapshot at enqueue (a write landing after rotation
	/// still goes to the old dir — the exit merge takes care of it)
	session_dir: PathBuf,
	/// 该分片在会话时间轴上的累计位置（秒）：由 [`SegTimeline`] 在入队时
	/// 按清单条目序累计 EXTINF 得出，写进 .m4s 的 tfdt——remux 的归零
	/// 重基线之后靠它恢复段间连续时间轴。
	/// The segment's cumulative timeline position (seconds): accumulated
	/// from playlist EXTINF order by [`SegTimeline`] at enqueue, written
	/// into the .m4s tfdt — it restores the continuous cross-segment
	/// timeline after remux's zeroing rebase.
	tfdt_offset: f64,
}

/// 分片→累计时间轴位置登记簿。
///
/// 每轮 poll 按清单条目序为每个条目登记一次（含已处理条目——其时长
/// 同样占用时间轴空间），累计值为该分片写盘时要用的 tfdt 偏移。
/// 源侧 tfdt 本身不可靠（CDN 重发/重基线会错乱），这份由清单声明时长
/// 推出的累计轴是合并端唯一可信的时间基准。
///
/// Segment→cumulative timeline position ledger.
///
/// Each poll registers every playlist entry once, in list order
/// (already-handled ones included — their durations still occupy
/// timeline space); the accumulated value is the tfdt offset used when
/// the segment is written. Source tfdt itself is unreliable (CDN
/// re-publishes/rebases can scramble it) — this EXTINF-derived axis is
/// the only trustworthy time base for the merge stage.
#[derive(Default)]
pub(super) struct SegTimeline {
	/// seq → 累计偏移（秒）/ seq → cumulative offset (seconds)
	offsets: HashMap<u32, f64>,
	/// 已登记条目的累计时长端点 / cumulative duration edge of registered entries
	end: f64,
	/// 是否存在待按新清单内容裁决的重编号 / whether a renumber decision is waiting for the new playlist entries
	renumber_pending: bool,
}

impl SegTimeline {
	/// 登记一条目并返回其累计偏移；重复出现的 seq 返回首次登记的值
	/// （不重复计入时长）。
	/// Register an entry and return its cumulative offset; a seq seen
	/// again returns its first-registered value (its duration is not
	/// double-counted).
	///
	/// Params：
	/// - `seq` (`u32`)：分片序号 / segment sequence number
	/// - `dur` (`f64`)：分片时长（秒），负值按 0 计入 / segment duration in seconds (negative counts as 0)
	pub(super) fn register(&mut self, seq: u32, dur: f64) -> f64 {
		if let Some(&off) = self.offsets.get(&seq) {
			return off;
		}
		let off = self.end;
		self.offsets.insert(seq, off);
		self.end += dur.max(0.0);
		off
	}

	/// 清单重编号（URL 切换/发布侧重基线）后调用：先只挂起裁决，不在
	/// 此处直接清空映射。URL 切换时新清单条目尚未取到，而跨 TLD 的同一
	/// 直播通常会继续列出大量相同 seq；若立即清空，重叠条目会被再次
	/// 登记并重复占用时长，使下一条新分片的 tfdt 额外后移整个重叠窗口。
	/// Called after playlist renumbering (URL swap / publisher rebase):
	/// only suspend the decision here instead of clearing the map
	/// immediately. The new playlist entries are not known at swap time,
	/// and the same stream across TLDs usually keeps listing many identical
	/// seqs; clearing now would register those overlapping entries again,
	/// double-count their durations and push the next new segment's tfdt
	/// forward by the whole overlap window.
	pub(super) fn renumber(&mut self) {
		self.renumber_pending = true;
	}

	/// 用 URL 切换后的首份非空清单裁决重编号：只要仍有一个 seq 与旧
	/// 映射重叠，就说明条目身份连续，必须保留旧偏移；完全无重叠才可
	/// 视为真正重编号并丢弃旧映射。累计端点始终保留，保证时间轴单向
	/// 推进。空清单无法裁决，保持挂起到下一轮。
	/// Decide a pending renumber with the first non-empty playlist after
	/// the URL swap: one overlapping seq is enough to prove entry identity
	/// continuity, so the old offsets must be kept; only a total mismatch
	/// is treated as a real renumber and drops the old map. The cumulative
	/// edge is always kept so the timeline moves forward monotonically. An
	/// empty playlist cannot decide anything and leaves the decision pending.
	///
	/// Params：
	/// - `sequences` (`impl IntoIterator<Item = u32>`)：新清单列出的分片序号 / segment sequences listed by the new playlist
	pub(super) fn reconcile_renumber(&mut self, sequences: impl IntoIterator<Item = u32>) {
		if !self.renumber_pending {
			return;
		}
		let mut saw_entry = false;
		let mut overlaps = false;
		for seq in sequences {
			saw_entry = true;
			if self.offsets.contains_key(&seq) {
				overlaps = true;
				break;
			}
		}
		if !saw_entry {
			return;
		}
		self.renumber_pending = false;
		if !overlaps {
			self.offsets.clear();
		}
	}

	/// 会话轮转：全新时间轴归零。
	/// Session rotation: a fresh timeline starts at zero.
	pub(super) fn reset(&mut self) {
		self.offsets.clear();
		self.end = 0.0;
		self.renumber_pending = false;
	}
}

/// 分片任务回报：主循环在下一轮开头统一收取并更新统计/轮转/去标记。
/// Segment-job report: the main loop collects these at the top of the
/// next iteration for stats, rotation and un-marking.
pub(super) enum SegReport {
	/// 已写盘：目录随报——轮转后落进旧目录的回报不计入新目录时长
	/// Written: the dir travels with it — a report landing in a rotated-out
	/// dir must not feed the new dir's duration counter
	Written {
		/// 实际写入的会话目录 / the session dir actually written to
		dir: PathBuf,
		/// 分片时长（计入录制时长）/ segment duration (feeds recorded time)
		duration_secs: f64,
	},
	/// 已被 CDN 逐出（非尾条目首轮即 404，或重试期间 404）：终判缺失，
	/// 计入失败但不喂连续失败阈值——清单本身没病，不触发 URL 刷新。
	/// Evicted by the CDN (first-attempt 404 on a non-tail entry, or a 404
	/// during retries): terminal loss, counted as failed but NOT fed into
	/// the consecutive-failure threshold — the playlist is healthy, so no
	/// URL refresh is warranted.
	Evicted,
	/// 下载/init/转码重试耗尽：计入失败并喂连续失败阈值（达到阈值触发
	/// 清单 URL 刷新——与旧路径一致把转码类本地失败也归并进计数）。
	/// Download/init/convert attempts exhausted: counted as failed and fed
	/// into the consecutive-failure threshold (matching the old path, which
	/// also lumped local convert failures into that count).
	DownloadFailed,
}

/// 派发一个分片任务：许可门控在任务内部等待（不阻塞轮询循环），任务
/// 完成后经 `report_tx` 回报。
/// Dispatch one segment job: the permit wait happens inside the task
/// (never blocks the poll loop); the outcome is reported over `report_tx`.
///
/// Params：
/// - `api` (`&StripchatApi`)：Stripchat API 客户端 / Stripchat API client
/// - `username` (`&str`)：主播用户名 / streamer username
/// - `seg` (`&HlsSegment`)：清单解析出的分片条目 / segment entry parsed from the playlist
/// - `is_tail` (`bool`)：入队时是否清单尾条 / whether it was the playlist tail at enqueue
/// - `tfdt_offset` (`f64`)：会话时间轴累计偏移（秒）/ cumulative session-timeline offset (seconds)
/// - `init_url` (`Option<String>`)：入队时生效的 init URL / effective init URL at enqueue
/// - `session_dir` (`&std::path::Path`)：入队时的会话目录快照 / session-dir snapshot at enqueue
/// - `init_cache` (`&InitCache`)：共享 init 段缓存 / shared init-segment cache
/// - `seg_permits` (`&Arc<Semaphore>`)：分片任务并发许可信号量 / segment-job permit semaphore
/// - `report_tx` (`&mpsc::UnboundedSender<SegReport>`)：任务回报通道 / job report channel
#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_segment_job(
	api: &StripchatApi,
	username: &str,
	seg: &HlsSegment,
	is_tail: bool,
	tfdt_offset: f64,
	init_url: Option<String>,
	session_dir: &std::path::Path,
	init_cache: &InitCache,
	seg_permits: &Arc<Semaphore>,
	report_tx: &mpsc::UnboundedSender<SegReport>,
) {
	let job = PendingSeg {
		seq: seg.sequence,
		url: seg.url.clone(),
		init_url,
		duration_secs: seg.duration_secs,
		is_tail,
		session_dir: session_dir.to_path_buf(),
		tfdt_offset,
	};
	let api = api.clone();
	let username = username.to_string();
	let init_cache = Arc::clone(init_cache);
	let permits = Arc::clone(seg_permits);
	let report_tx = report_tx.clone();
	tokio::spawn(async move {
		// 许可在任务内等待：信号量饱和时任务排队，轮询循环不被拖住
		// The permit is awaited inside the task: a saturated semaphore
		// queues jobs without stalling the poll loop
		let Ok(_permit) = permits.acquire_owned().await else {
			return;
		};
		let report = segment_job(&api, &username, job, &init_cache).await;
		let _ = report_tx.send(report);
	});
}

/// 单个分片任务本体：带退避重试地下载 → 取 init（共享缓存，写盘时才
/// 取用，预热通常已就绪）→ 头拼接 → ffmpeg 转 TS → 按序号有序写入
/// m3u8 → 回报。尾条 404 在任务内继续退避重试（发布延迟 ~2s 通常落
/// 在重试窗口内），所有终判都在任务内完成，主循环只负责计数。
/// One segment job: download with backoff retries → fetch the init (shared
/// cache, pulled only at write time — the prefetch is usually warm by
/// then) → header concat → ffmpeg convert → sorted m3u8 insert → report.
/// A tail 404 keeps backing off inside the job (the ~2s publish lag
/// usually lands inside the retry window); every terminal verdict is
/// reached in-job — the main loop only counts.
///
/// Params：
/// - `api` (`&StripchatApi`)：Stripchat API 客户端 / Stripchat API client
/// - `username` (`&str`)：主播用户名 / streamer username
/// - `job` (`PendingSeg`)：入队时刻快照的分片任务 / segment job snapshotted at enqueue
/// - `init_cache` (`&InitCache`)：共享 init 段缓存 / shared init-segment cache
async fn segment_job(
	api: &StripchatApi,
	username: &str,
	job: PendingSeg,
	init_cache: &InitCache,
) -> SegReport {
	// <=1000 字节的响应体不可能是有效分片（多为占位/残体页）：归一化为
	// 失败走统一重试路径。（init 分片本就很小，不走此路径，不受影响）
	// A body <=1000 bytes can't be a real segment (usually a stub or
	// truncated page): normalize into a failure on the unified retry path.
	// (init segments are legitimately tiny and don't take this path)
	let mut data: Option<Vec<u8>> = None;
	for attempt in 0..=RETRY_DELAYS_MS.len() as u32 {
		if attempt > 0 {
			tokio::time::sleep(Duration::from_millis(
				RETRY_DELAYS_MS[(attempt - 1) as usize],
			))
			.await;
		}
		match api.download_segment(&job.url).await {
			Ok(d) if d.len() > 1000 => {
				data = Some(d);
				break;
			}
			Ok(_) => {
				tracing::warn!(
					"{}",
					crate::tl!(
						"recorder.segmentRetryTooSmall",
						seq = job.seq,
						username = username,
						attempt = attempt + 1
					)
				);
			}
			// 清单尾条 404 = 多半尚未发布完（发布延迟 ~2s 落在退避窗口
			// 内即可拿到）：按未就绪继续重试而非判逐出——用尽重试仍 404
			// 则落到下一条按逐出计数（此时它确已滑出/逐出，计数才真实）。
			// A 404 on the tail entry = usually not fully published yet (a
			// ~2s publish lag lands inside the backoff window): keep
			// retrying as not-ready instead of calling it evicted — if it
			// still 404s after every retry it falls into the arm below and
			// is counted as evicted (by then it truly slid out / was
			// evicted, so the count is honest).
			Err(AppError::HttpNotFound(_))
				if job.is_tail && (attempt as usize) < RETRY_DELAYS_MS.len() =>
			{
				tracing::debug!(
					"{}",
					crate::tl!(
						"recorder.tailSegmentNotPublished",
						username = username,
						seq = job.seq
					)
				);
			}
			// 404 终判 = 已被 CDN 边缘逐出（live 对象 TTL 极短；尾条重试
			// 耗尽同样落此——持久 404 就是真实缺失）：缺失计数、不重试。
			// Terminal 404 = already evicted at the CDN edge (live objects
			// have tiny TTLs; an exhausted tail lands here too — a persistent
			// 404 IS a real loss): counted, no retry.
			Err(AppError::HttpNotFound(_)) => {
				tracing::warn!(
					"{}",
					crate::tl!(
						"recorder.segmentEvicted",
						seq = job.seq,
						username = username
					)
				);
				return SegReport::Evicted;
			}
			Err(e) => {
				if attempt == 0 {
					tracing::warn!(
						"{}",
						crate::tl!("recorder.segmentDownloadFailed", seq = job.seq, error = e)
					);
				} else {
					tracing::warn!(
						"{}",
						crate::tl!(
							"recorder.segmentRetryAttemptFailed",
							seq = job.seq,
							username = username,
							attempt = attempt,
							max = RETRY_DELAYS_MS.len(),
							error = e
						)
					);
				}
			}
		}
	}
	let Some(data) = data else {
		tracing::error!(
			"{}",
			crate::tl!(
				"recorder.segmentPermanentFailed",
				seq = job.seq,
				username = username,
				max = RETRY_DELAYS_MS.len()
			)
		);
		return SegReport::DownloadFailed;
	};

	// 取 init：共享按 URL 去重的缓存——变更点已在入队时预热，这里几乎
	// 总能直接命中；取不到（init 真挂了）按终判失败计数。
	// Fetch the init: the shared per-URL cache — the change point was
	// warmed at enqueue so this almost always hits; a real init failure
	// counts as a terminal loss.
	let init_data = match &job.init_url {
		Some(url) => match cached_init(init_cache, api, url).await {
			Ok(d) => Some(d),
			Err(e) => {
				tracing::error!("{}", crate::tl!("recorder.initSegmentFailed", error = e));
				return SegReport::DownloadFailed;
			}
		},
		None => None,
	};

	let fmp4: Vec<u8> = match init_data.as_deref() {
		Some(h) => {
			let mut v = Vec::with_capacity(h.len() + data.len());
			v.extend_from_slice(h);
			v.extend_from_slice(&data);
			v
		}
		None => data,
	};

	let m4s_path = job
		.session_dir
		.join(format!("{}_segment{:06}.m4s", username, job.seq));

	match convert_to_m4s(fmp4, &m4s_path, job.tfdt_offset).await {
		Ok(_) => {
			// 按 seq 有序插入而非末尾追加：并发任务完成顺序不定，有序插入
			// 保证条目总落在真实时间位置，m3u8 顺序不倒退
			// Insert in seq order instead of appending: concurrent jobs
			// finish out of order, and sorted insertion lands every entry at
			// its true chronological position — the m3u8 never regresses
			insert_to_m3u8_sorted(
				m4s_path.parent().unwrap_or(&m4s_path),
				&m4s_path,
				job.seq,
				job.duration_secs,
			);
			SegReport::Written {
				dir: job.session_dir,
				duration_secs: job.duration_secs,
			}
		}
		Err(e) => {
			// ffmpeg 失败（本地问题，重试 CDN 无意义），直接终判
			// ffmpeg failure is local; retrying the CDN is pointless —
			// terminal
			tracing::error!(
				"{}",
				crate::tl!("recorder.ffmpegConvertFailed", seq = job.seq, error = e)
			);
			SegReport::DownloadFailed
		}
	}
}

#[cfg(test)]
mod tests {
	use super::SegTimeline;

	/// 重编号后仍有重叠 seq：保留首次偏移，重叠窗口不得重复占用时长。
	/// Overlapping seqs after renumbering: keep the first offsets and never
	/// charge the overlap window a second time.
	#[test]
	fn renumber_with_overlap_preserves_offsets() {
		let mut timeline = SegTimeline::default();
		assert_eq!(timeline.register(100, 2.0), 0.0);
		assert_eq!(timeline.register(101, 2.0), 2.0);
		assert_eq!(timeline.register(102, 2.0), 4.0);

		timeline.renumber();
		timeline.reconcile_renumber([101, 102, 103]);

		assert_eq!(timeline.register(101, 2.0), 2.0);
		assert_eq!(timeline.register(102, 2.0), 4.0);
		assert_eq!(timeline.register(103, 2.0), 6.0);
		assert_eq!(timeline.register(104, 2.0), 8.0);
	}

	/// 完全无重叠才算真正重编号：丢弃旧映射，但新条目仍排在既有累计
	/// 端点之后，时间轴不回退。
	/// A total mismatch is a real renumber: drop the old map while new
	/// entries still land after the existing cumulative edge, so the
	/// timeline never moves backward.
	#[test]
	fn renumber_without_overlap_rebases_entry_identity_only() {
		let mut timeline = SegTimeline::default();
		assert_eq!(timeline.register(100, 2.0), 0.0);
		assert_eq!(timeline.register(101, 2.0), 2.0);

		timeline.renumber();
		timeline.reconcile_renumber([200, 201]);

		assert_eq!(timeline.register(200, 2.0), 4.0);
		assert_eq!(timeline.register(201, 2.0), 6.0);
	}

	/// 空清单不能裁决重编号，挂起状态必须保留到下一份非空清单。
	/// An empty playlist cannot decide a renumber; the pending state must
	/// survive until the first non-empty playlist arrives.
	#[test]
	fn empty_playlist_keeps_renumber_pending() {
		let mut timeline = SegTimeline::default();
		assert_eq!(timeline.register(100, 2.0), 0.0);
		assert_eq!(timeline.register(101, 2.0), 2.0);

		timeline.renumber();
		timeline.reconcile_renumber(std::iter::empty());
		timeline.reconcile_renumber([101, 102]);

		assert_eq!(timeline.register(101, 2.0), 2.0);
		assert_eq!(timeline.register(102, 2.0), 4.0);
	}
}
