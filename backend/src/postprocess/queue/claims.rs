//! 录制占用子模块：录制级后处理 claim、维护扫描的短暂占位，以及按录制身份 / stem
//! 查询当前占用情况。
//! Recording-occupancy submodule: recording-level post-processing claims, short-lived
//! maintenance-scan reservations, and occupancy queries by recording identity / stem.

use super::{ActiveEntry, ClaimRejected, PpClaim, PpQueue, PpReservation};
use std::path::Path;
use std::sync::Arc;

impl PpQueue {
	/// 尝试为某个录制原子地取得后处理 claim。
	/// 该录制正在被删除时返回 `Err(RemovalRequested)`；已有任务在排队或执行中返回
	/// `Err(AlreadyClaimed)`；维护扫描正占位时返回 `Err(Reserved)`（调用方应短暂等待后重试）；
	/// 否则登记并返回 RAII 守卫。两把锁依次获取，不嵌套。
	///
	/// Atomically try to claim post-processing for a recording.
	/// Returns `Err(RemovalRequested)` while the recording is being deleted,
	/// `Err(AlreadyClaimed)` if a task for it is already queued or running, and
	/// `Err(Reserved)` while a maintenance scan holds a reservation (callers should wait
	/// briefly and retry); otherwise registers the claim and returns an RAII guard. The two
	/// locks are taken one after another, never nested.
	///
	/// 登记后会再复查一次删除意图（见 [`Self::recheck_removal_after_insert`]），保证与
	/// `request_removal` + `is_recording_active` 并发时两者至少有一方能看到对方。
	/// After registering, the removal intent is re-checked once more (see
	/// [`Self::recheck_removal_after_insert`]), so that when racing `request_removal` +
	/// `is_recording_active`, at least one side always sees the other.
	///
	/// Params：
	/// - `recording_key` (`&str`)：录制身份键（见 [`super::recording_key`]）/
	///   Recording identity key (see [`super::recording_key`])
	/// - `path_key` (`&str`)：该任务在队列中的路径键 / The task's path key in the queue
	pub fn try_claim(
		self: &Arc<Self>,
		recording_key: &str,
		path_key: &str,
	) -> Result<PpClaim, ClaimRejected> {
		use std::collections::hash_map::Entry;
		if self.is_removal_requested(recording_key) {
			return Err(ClaimRejected::RemovalRequested);
		}
		match self.active.lock().entry(recording_key.to_string()) {
			Entry::Occupied(o) => {
				return Err(match o.get() {
					ActiveEntry::Claimed(_) => ClaimRejected::AlreadyClaimed,
					ActiveEntry::Reserved => ClaimRejected::Reserved,
				});
			}
			Entry::Vacant(v) => {
				v.insert(ActiveEntry::Claimed(path_key.to_string()));
			}
		}
		if self.recheck_removal_after_insert(recording_key) {
			// 条目是本次刚插入的（其他调用方见到已占用只会返回错误），直接移除，不触碰任务记录
			// The entry was inserted just now (other callers only get an error when they see
			// it occupied), so remove it directly without touching task records
			self.active.lock().remove(recording_key);
			return Err(ClaimRejected::RemovalRequested);
		}
		Ok(PpClaim {
			queue: Arc::clone(self),
			recording_key: recording_key.to_string(),
			path_key: path_key.to_string(),
		})
	}

	/// 在 `active` 中登记 claim/占位之后复查删除意图，返回 true 表示应撤销刚才的登记。
	///
	/// 入口处的检查与插入分属两把锁，单靠它会漏掉这样的交错：调用方检查（无删除意图）→
	/// 删除方登记意图 → 删除方检查 `active`（为空，开始删文件）→ 调用方插入。插入后再查一次：
	/// 若复查在删除方登记之前完成，则插入也早于删除方对 `active` 的检查，删除方会看到并等待；
	/// 否则复查必然看到删除意图。两种情况下 claim/占位都不会与删除同时进行。
	///
	/// Re-check the removal intent after registering a claim/reservation in `active`; returns
	/// true if that registration should be rolled back.
	///
	/// The entry check and the insert use two separate locks, which alone miss this
	/// interleaving: caller checks (no intent) → remover registers its intent → remover checks
	/// `active` (empty, starts deleting files) → caller inserts. Checking again after the
	/// insert closes it: if the re-check completes before the remover registers, the insert
	/// also precedes the remover's `active` check, so the remover sees it and waits; otherwise
	/// the re-check is guaranteed to see the intent. Either way a claim/reservation never
	/// overlaps the deletion.
	///
	/// Params：
	/// - `recording_key` (`&str`)：刚登记的录制身份键 / Recording identity key just registered
	fn recheck_removal_after_insert(&self, recording_key: &str) -> bool {
		self.is_removal_requested(recording_key)
	}

	/// 维护扫描在读写某录制 meta 前短暂占位，消除"检查 claim"与 `write_meta` 之间的
	/// TOCTOU（A3）：占位期间 `try_claim` 返回 `Err(Reserved)`。该录制正在被删除或已被
	/// claim/占位时返回 `None`。
	///
	/// Briefly reserve a recording before a maintenance scan reads/writes its meta, closing
	/// the TOCTOU window between "check claim" and `write_meta` (A3): while reserved,
	/// `try_claim` returns `Err(Reserved)`. Returns `None` if the recording is being deleted
	/// or is already claimed/reserved.
	///
	/// Params：
	/// - `recording_key` (`&str`)：录制身份键 / Recording identity key
	pub fn try_reserve(self: &Arc<Self>, recording_key: &str) -> Option<PpReservation> {
		use std::collections::hash_map::Entry;
		if self.is_removal_requested(recording_key) {
			return None;
		}
		match self.active.lock().entry(recording_key.to_string()) {
			Entry::Occupied(_) => return None,
			Entry::Vacant(v) => {
				v.insert(ActiveEntry::Reserved);
			}
		}
		let reservation = PpReservation {
			queue: Arc::clone(self),
			recording_key: recording_key.to_string(),
		};
		// 插入后复查删除意图（同 try_claim）；失败时 drop 守卫撤销刚插入的占位
		// Re-check the removal intent after inserting (same as try_claim); on failure the
		// guard is dropped, rolling back the reservation just inserted
		if self.recheck_removal_after_insert(recording_key) {
			return None;
		}
		Some(reservation)
	}

	/// 判断某个录制当前是否已被 claim（正在排队或执行后处理）或被维护扫描占位。
	/// Check whether a recording is currently claimed (queued or running post-processing)
	/// or reserved by a maintenance scan.
	///
	/// Params：
	/// - `recording_key` (`&str`)：录制身份键 / Recording identity key
	pub fn is_recording_active(&self, recording_key: &str) -> bool {
		self.active.lock().contains_key(recording_key)
	}

	/// 返回所有已被 claim（排队或执行后处理中）的录制的 stem（录制身份键 `.../{stem}.json`
	/// 的文件名部分）。不含维护扫描占位。tmp 定时清理用它保护运行中任务的临时文件——
	/// 模块写入 tmp 的文件/目录名都带输入视频的 stem。
	///
	/// Return the stems of all claimed recordings (queued or running post-processing), i.e.
	/// the file-name part of the identity key `.../{stem}.json`. Scan reservations are
	/// excluded. The scheduled tmp cleanup uses it to protect running tasks' temp files —
	/// modules name their tmp files/dirs after the input video's stem.
	pub fn active_recording_stems(&self) -> Vec<String> {
		self.active
			.lock()
			.iter()
			.filter(|(_, e)| matches!(e, ActiveEntry::Claimed(_)))
			.filter_map(|(k, _)| {
				Path::new(k)
					.file_stem()
					.and_then(|s| s.to_str())
					.filter(|s| !s.is_empty())
					.map(str::to_string)
			})
			.collect()
	}

	/// 判断是否有已被 claim 的录制与给定文件名 stem 相同（录制身份键是 `.../{stem}.json`）。
	/// 只统计流水线 claim，不统计扫描占位（扫描自身的占位不能挡住自己）。
	/// 用于 split_by_streamer=false 时：合并文件落在扁平目录、推导出的身份键不同，
	/// 且 segment_merge 尚未把 meta.video_path 切换过去，只能按 stem 识别出它属于执行中的录制。
	///
	/// Check whether any claimed recording has the given file stem (identity keys are
	/// `.../{stem}.json`). Only pipeline claims count, not scan reservations (a scan's own
	/// reservation must not block itself). Used when split_by_streamer=false: the merged
	/// file lands in a flat directory with a different derived identity key and segment_merge
	/// hasn't switched meta.video_path yet, so only the stem can tie it to the running
	/// recording.
	///
	/// Params：
	/// - `stem` (`&std::ffi::OsStr`)：待匹配的文件名 stem / File stem to match
	pub fn is_stem_active(&self, stem: &std::ffi::OsStr) -> bool {
		self.active.lock().iter().any(|(k, e)| {
			matches!(e, ActiveEntry::Claimed(_)) && Path::new(k).file_stem() == Some(stem)
		})
	}
}
