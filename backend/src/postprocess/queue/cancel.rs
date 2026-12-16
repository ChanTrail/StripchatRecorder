//! 任务取消子模块：取消标志的创建、置位（含按录制身份解析队列键）、查询与清除。
//! Task-cancellation submodule: creating, setting (including resolving the queue key
//! via the recording identity), querying and clearing cancel flags.

use super::{ActiveEntry, PpQueue, recording_key};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

impl PpQueue {
	/// 获取或创建指定任务的取消标志。
	/// Get or create the cancel flag for a task.
	///
	/// Params：
	/// - `path` (`&str`)：任务队列路径键 / Task queue path key
	pub fn make_cancel_flag(&self, path: &str) -> Arc<AtomicBool> {
		let mut flags = self.cancel_flags.write();
		if let Some(existing) = flags.get(path) {
			return Arc::clone(existing);
		}
		let flag = Arc::new(AtomicBool::new(false));
		flags.insert(path.to_string(), Arc::clone(&flag));
		flag
	}

	/// 请求取消指定任务。
	/// 除按 `path` 直接设置标志外，还会按录制身份解析实际的队列键：
	/// 例如传入合并后的视频路径，也能取消以 session_dir 为键运行中的同一录制任务。
	///
	/// Request cancellation of a task.
	/// Besides setting the flag for `path` directly, it also resolves the actual queue key
	/// via the recording identity: e.g. passing the merged video path also cancels the same
	/// recording's task running under its session_dir key.
	///
	/// Params：
	/// - `path` (`&str`)：任务队列路径键或同一录制的其他路径（如合并后的视频）/
	///   Task queue path key, or another path of the same recording (e.g. the merged video)
	pub fn cancel(&self, path: &str) {
		if let Some(flag) = self.cancel_flags.read().get(path) {
			flag.store(true, Ordering::Relaxed);
		}
		// 先克隆队列键并释放 active 锁，再获取 cancel_flags 锁，避免锁嵌套
		// Clone the queue key and release the active lock before taking cancel_flags (no nesting)
		let key = recording_key(Path::new(path));
		let queued_path = match self.active.lock().get(&key) {
			Some(ActiveEntry::Claimed(p)) => Some(p.clone()),
			_ => None,
		};
		if let Some(queued_path) = queued_path
			&& queued_path != path
			&& let Some(flag) = self.cancel_flags.read().get(&queued_path)
		{
			flag.store(true, Ordering::Relaxed);
		}
		// 唤醒派发器：排队中的被取消任务会在下一轮清扫中立即移除并释放 claim，
		// 运行中的任务则由模块执行循环内的取消标志检查中止
		// Wake the dispatcher: cancelled tasks still queued are swept out and their claims
		// released on the next round; running tasks are aborted by the cancel-flag checks
		// inside the module execution loop
		self.notify_dispatcher();
	}

	/// 判断指定任务是否已被请求取消。
	/// Check whether a task has been requested to cancel.
	///
	/// Params：
	/// - `path` (`&str`)：任务队列路径键 / Task queue path key
	pub fn is_cancelled(&self, path: &str) -> bool {
		self.cancel_flags
			.read()
			.get(path)
			.map(|f| f.load(Ordering::Relaxed))
			.unwrap_or(false)
	}

	/// 清除指定任务的取消标志（任务结束后调用）。
	/// Clear the cancel flag for a task (called after the task ends).
	///
	/// Params：
	/// - `path` (`&str`)：任务队列路径键 / Task queue path key
	pub fn clear_cancel_flag(&self, path: &str) {
		self.cancel_flags.write().remove(path);
	}
}
