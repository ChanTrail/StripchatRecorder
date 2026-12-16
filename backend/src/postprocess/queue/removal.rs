//! 录制删除协调子模块：登记 / 查询删除意图，以及获取同一录制的删除执行权。
//! Recording-removal coordination submodule: registering / querying removal intents and
//! obtaining the per-recording removal execution right.

use super::{PpQueue, PpRemovalExecution, PpRemovalGuard};
use std::sync::Arc;

impl PpQueue {
	/// 登记删除录制的意图：守卫持有期间拒绝该录制新的 claim 与占位，并让流水线跳过
	/// 失败通知（B13）；守卫 drop 时撤销。按计数登记，同一录制可有多个守卫并存，
	/// 全部 drop 后删除意图才撤销。
	///
	/// Register an intent to delete a recording: while the guard is held, new claims and
	/// reservations for it are rejected and the pipeline skips its failure notification
	/// (B13); revoked when the guard drops. Intents are counted, so several guards for the same
	/// recording may coexist and the intent is revoked only after all of them drop.
	///
	/// Params：
	/// - `recording_key` (`&str`)：录制身份键 / Recording identity key
	pub fn request_removal(self: &Arc<Self>, recording_key: &str) -> PpRemovalGuard {
		*self
			.removal_requested
			.lock()
			.entry(recording_key.to_string())
			.or_insert(0) += 1;
		PpRemovalGuard {
			queue: Arc::clone(self),
			recording_key: recording_key.to_string(),
		}
	}

	/// 判断某个录制当前是否正在被删除（尚有未撤销的删除意图）。
	/// Check whether a recording is currently being deleted (has outstanding removal intents).
	///
	/// Params：
	/// - `recording_key` (`&str`)：录制身份键 / Recording identity key
	pub fn is_removal_requested(&self, recording_key: &str) -> bool {
		self.removal_requested
			.lock()
			.get(recording_key)
			.is_some_and(|&n| n > 0)
	}

	/// 尝试获取某个录制的删除执行权：同一录制已有删除请求在执行时返回 `None`。
	/// 只取 `removal_executing` 一把锁，不嵌套其他锁。执行权不影响 claim 与占位
	/// （拒绝它们靠的是删除意图），调用方应先 [`request_removal`](Self::request_removal)
	/// 再获取执行权。
	///
	/// Try to obtain the right to execute a recording's removal: returns `None` while another
	/// removal request for the same recording is executing. Only takes the
	/// `removal_executing` lock, never nested with others. The execution right doesn't affect
	/// claims or reservations (those are rejected by the removal intent), so callers should
	/// call [`request_removal`](Self::request_removal) first.
	///
	/// Params：
	/// - `recording_key` (`&str`)：录制身份键 / Recording identity key
	pub fn try_begin_removal(self: &Arc<Self>, recording_key: &str) -> Option<PpRemovalExecution> {
		if !self
			.removal_executing
			.lock()
			.insert(recording_key.to_string())
		{
			return None;
		}
		Some(PpRemovalExecution {
			queue: Arc::clone(self),
			recording_key: recording_key.to_string(),
		})
	}
}
