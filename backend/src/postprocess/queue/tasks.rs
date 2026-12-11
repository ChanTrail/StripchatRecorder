//! 任务状态子模块：任务的入队、开始、进度更新、结束移除与状态查询，
//! 以及合并 `meta/` 历史记录的完整任务列表。
//! Task-state submodule: enqueueing, starting, progress updates, finishing/removal
//! and status queries of tasks, plus the full task list merged with `meta/` history.

use super::{PpQueue, PpTaskStatus};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

impl PpQueue {
	/// 将任务加入等待队列（状态设为 `"waiting"`），并确保取消标志存在（不覆盖已有值）。
	/// Enqueue a task (status `"waiting"`), ensuring a cancel flag exists (without overwriting).
	///
	/// Params：
	/// - `path` (`&str`)：任务队列路径键 / Task queue path key
	pub fn enqueue(&self, path: &str) {
		self.tasks.write().insert(
			path.to_string(),
			PpTaskStatus {
				path: path.to_string(),
				pct: 0.0,
				mod_done: 0,
				module_name: String::new(),
				done: 0,
				total: 0,
				status: "waiting".to_string(),
				from_memory: true,
			},
		);
		self.cancel_flags
			.write()
			.entry(path.to_string())
			.or_insert_with(|| Arc::new(AtomicBool::new(false)));
	}

	/// 将任务标记为运行中（状态设为 `"running"`）。
	/// Mark a task as running (status `"running"`).
	///
	/// Params：
	/// - `path` (`&str`)：任务队列路径键 / Task queue path key
	/// - `total` (`usize`)：总节点数 / Total number of nodes
	pub fn start(&self, path: &str, total: usize) {
		self.tasks.write().insert(
			path.to_string(),
			PpTaskStatus {
				path: path.to_string(),
				pct: 0.0,
				mod_done: 0,
				module_name: String::new(),
				done: 0,
				total,
				status: "running".to_string(),
				from_memory: true,
			},
		);
	}

	/// 更新指定任务的进度信息。
	/// Update progress information for a task.
	///
	/// Params：
	/// - `path` (`&str`)：任务队列路径键 / Task queue path key
	/// - `pct` (`f64`)：整体进度百分比（0.0 - 100.0）/ Overall progress percentage (0.0 - 100.0)
	/// - `mod_done` (`u32`)：当前模块已完成进度值 / Current module done progress value
	/// - `module_name` (`&str`)：当前模块名称 / Current module name
	/// - `done` (`usize`)：已完成的节点数 / Number of completed nodes
	/// - `total` (`usize`)：总节点数 / Total number of nodes
	#[allow(clippy::too_many_arguments)]
	pub fn progress(
		&self,
		path: &str,
		pct: f64,
		mod_done: u32,
		module_name: &str,
		done: usize,
		total: usize,
	) {
		if let Some(t) = self.tasks.write().get_mut(path) {
			t.pct = pct;
			t.mod_done = mod_done;
			t.module_name = module_name.to_string();
			t.done = done;
			t.total = total;
		}
	}

	/// 将任务标记为完成或失败，并从内存队列中移除。
	///
	/// 完成后不再需要在内存队列中保留记录——[`get_all_tasks`] 会通过扫描
	/// `meta/` 目录得到权威的最终状态（`finish` / `pp_error`）。
	/// 若这里保留记录，[`get_status`] 会返回过期的 `"done"`/`"error"` 字符串，
	/// 覆盖 meta 文件中真正的状态值，导致依赖状态字符串匹配的调用方
	/// （如 `list_recordings`）读到错误的值。
	///
	/// Mark a task as done or failed, and remove it from the in-memory queue.
	///
	/// Once finished, the task no longer needs to live in the in-memory queue —
	/// [`get_all_tasks`] derives the authoritative final state (`finish` / `pp_error`)
	/// by scanning the `meta/` directory. Leaving the record here would cause
	/// [`get_status`] to return a stale `"done"`/`"error"` string that shadows the
	/// real status value in the meta file, breaking callers that match on the
	/// status string (e.g. `list_recordings`).
	///
	/// Params：
	/// - `path` (`&str`)：任务队列路径键 / Task queue path key
	/// - `_success` (`bool`)：任务是否成功（当前未使用）/ Whether the task succeeded (currently unused)
	pub fn finish(&self, path: &str, _success: bool) {
		self.tasks.write().remove(path);
	}

	/// 从队列表中移除任务记录（不影响磁盘上的 meta 文件）。
	/// Remove a task record from the queue table (does not affect the meta file on disk).
	///
	/// Params：
	/// - `path` (`&str`)：任务队列路径键 / Task queue path key
	pub fn remove(&self, path: &str) {
		self.tasks.write().remove(path);
	}

	/// 获取指定任务当前的状态字符串（若存在于内存队列中）。
	/// Get the current status string of a task (if present in the in-memory queue).
	///
	/// Params：
	/// - `path` (`&str`)：任务队列路径键 / Task queue path key
	pub fn get_status(&self, path: &str) -> Option<String> {
		self.tasks.read().get(path).map(|t| t.status.clone())
	}

	/// 判断指定路径当前是否被本进程的内存队列追踪（即真的在排队或运行）。
	///
	/// 用于区分"meta 中记录的 pp_waiting/pp_running"是真实活跃状态，
	/// 还是进程重启前遗留的陈旧状态（上次异常退出时未能写回 finish/pp_error）。
	/// 后者在重启扫描时应被视为需要重新触发后处理，而非继续等待。
	///
	/// Check whether a path is currently tracked by this process's in-memory queue
	/// (i.e. actually queued or running).
	///
	/// Used to distinguish a genuinely active `pp_waiting`/`pp_running` meta status
	/// from a stale one left over from a previous abnormal exit (which never got
	/// written back to `finish`/`pp_error`). The latter should be re-triggered on
	/// restart scans rather than treated as still in progress.
	///
	/// Params：
	/// - `path` (`&str`)：任务队列路径键 / Task queue path key
	pub fn is_tracked(&self, path: &str) -> bool {
		self.tasks.read().contains_key(path)
	}

	/// 获取所有后处理任务状态的列表，合并内存中的运行时状态和 `meta/` 目录中的历史记录。
	/// 历史记录直接从 `meta/` 目录扫描获取，无需额外持久化文件。
	///
	/// Get a list of all post-processing task statuses, merging in-memory runtime state
	/// with historical records scanned from the `meta/` directory.
	pub fn get_all_tasks(&self) -> Vec<PpTaskStatus> {
		let mut tasks: HashMap<String, PpTaskStatus> = self.tasks.read().clone();

		// 扫描 meta/ 目录（含所有主播子目录），补充历史后处理记录（status 为 finish 或 pp_error）
		// Scan meta/ directory (including all per-streamer subdirectories) to supplement
		// historical post-processing records
		for path in crate::recording::meta::list_all_meta_paths() {
			let content = match std::fs::read_to_string(&path) {
				Ok(c) => c,
				Err(_) => continue,
			};
			let meta: crate::recording::meta::VideoMeta = match serde_json::from_str(&content) {
				Ok(m) => m,
				Err(_) => continue,
			};

			// 只处理已完成的后处理记录 / Only include completed post-processing records
			if !matches!(meta.status.as_str(), "finish" | "pp_error") {
				continue;
			}

			// video_path 是前端用的 key / video_path is the key used by the frontend
			let key = match meta.video_path.as_deref() {
				Some(p) => p.to_string(),
				None => continue,
			};

			if tasks.contains_key(&key) {
				continue;
			}

			let success = meta.status == "finish";
			tasks.insert(
				key.clone(),
				PpTaskStatus {
					path: key,
					pct: if success { 100.0 } else { 0.0 },
					mod_done: 0,
					module_name: String::new(),
					done: 0,
					total: 0,
					status: if success { "done" } else { "error" }.to_string(),
					from_memory: false,
				},
			);
		}

		tasks.into_values().collect()
	}
}
