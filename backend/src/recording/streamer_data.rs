//! 主播数据删除 / Streamer Data Deletion
//!
//! 统一实现"删除主播"时的磁盘数据清理，供 Server 路由与 Desktop 命令共用（此前
//! Desktop 端不删除任何文件，导致 meta、分片与合并输出永久残留）。
//!
//! 删除采用 rename-trash 模式（与 tmp 启动清理一致）：先把目标目录原子重命名为
//! 同级的 `.trash-` 隐藏目录（毫秒级，同卷内 rename），再在后台线程递归删除。
//! 这样：
//! - HTTP/命令响应即时返回，不为大目录（可能几十 GB）的递归删除占用线程；
//! - meta 目录重命名后录制立即从列表消失（列表扫描 meta 目录），数据删除的完成
//!   不影响界面一致性；
//! - 维护扫描跳过 `.` 开头的隐藏项，trash 内容不会被重新扫描出 meta；
//! - 进程在后台删除中途崩溃时，残留的 `.trash-` 目录由输出目录维护任务在下一次
//!   运行（启动或每 5 分钟）时清扫，见 [`sweep_streamer_trash`]。
//!
//! rename 失败（如目录内文件仍被 ffmpeg 占用）时回退为后台线程内直接递归删除，
//! 与历史行为的尽力而为语义一致（失败仅记日志，不阻塞调用方）。
//!
//! Unified disk-data cleanup for "remove streamer", shared by the server route and
//! the desktop command (previously the desktop side deleted nothing, leaving metas,
//! segments and merged outputs orphaned forever).
//!
//! Deletion uses the rename-trash pattern (same as the tmp startup cleanup): target
//! directories are first atomically renamed to sibling `.trash-` hidden directories
//! (milliseconds, same-volume rename), then recursively deleted on a background
//! thread. This way:
//! - the HTTP/command response returns immediately without parking a thread on a
//!   potentially tens-of-GB recursive delete;
//! - recordings disappear from the list as soon as the meta directory is renamed
//!   (the list scans the meta directory), regardless of when the data delete finishes;
//! - the maintenance scan skips `.`-prefixed hidden entries, so trash content never
//!   produces metas again;
//! - if the process crashes mid-delete, leftover `.trash-` directories are swept by
//!   the output-directory maintenance task on its next run (startup or every 5
//!   minutes), see [`sweep_streamer_trash`].
//!
//! When the rename fails (e.g. files inside are still held open by ffmpeg) it falls
//! back to a direct recursive delete inside the background thread, matching the
//! historical best-effort semantics (failures are only logged, never blocking).

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// trash 目录名前缀（以 `.` 开头使扫描跳过）/ Trash directory name prefix (leading `.` makes scans skip it)
pub const TRASH_PREFIX: &str = ".trash-";

/// 删除目标快照：执行删除所需的全部配置信息（与 AppState 解耦，便于跨线程移动）。
/// Deletion target snapshot: all configuration needed to perform the deletion
/// (decoupled from AppState so it can move across threads).
pub struct StreamerDataTargets {
	/// TS 分片目录 `{output_dir}/{username}/` / TS segment directory `{output_dir}/{username}/`
	pub ts_dir: PathBuf,
	/// meta 子目录 `{meta_dir}/{username}/` / Meta subdirectory `{meta_dir}/{username}/`
	pub meta_dir: PathBuf,
	/// 按主播子目录存放时的合并输出目录 / Merged per-streamer output directory when split_by_streamer
	pub merge_streamer_dir: Option<PathBuf>,
	/// 平铺模式下需删除的合并输出文件 / Merged output files to delete in flat mode
	pub merge_flat_files: Vec<PathBuf>,
}

/// 收集某主播的全部删除目标（只做路径计算与一次目录枚举，不做任何删除）。
///
/// 平铺模式需要枚举合并输出目录来匹配 `{username}_*.{format}` 文件——这次枚举在
/// 调用线程内完成（一次 readdir，成本可忽略），避免后台删除期间目录内容变化导致
/// 漏删。
///
/// Collect all deletion targets for a streamer (path computation plus one directory
/// enumeration only; nothing is deleted here).
///
/// Flat mode enumerates the merge output directory to match `{username}_*.{format}`
/// files — the enumeration happens on the calling thread (a single readdir, negligible
/// cost), so files created later are never accidentally matched.
///
/// Params：
/// - `output_dir` (`&Path`)：录制输出根目录 / Recording output root directory
/// - `meta_root` (`&Path`)：meta 根目录 / Meta root directory
/// - `merge_output_dir` (`Option<&Path>`)：segment_merge 自定义输出目录 / segment_merge custom output directory
/// - `split_by_streamer` (`bool`)：合并输出是否按主播分子目录 / Whether merged output is split into per-streamer subdirectories
/// - `merge_format` (`&str`)：合并输出格式扩展名 / Merged output format extension
/// - `username` (`&str`)：主播用户名 / Streamer username
pub fn collect_streamer_data_targets(
	output_dir: &Path,
	meta_root: &Path,
	merge_output_dir: Option<&Path>,
	split_by_streamer: bool,
	merge_format: &str,
	username: &str,
) -> StreamerDataTargets {
	let ts_dir = output_dir.join(username);
	let meta_dir = meta_root.join(username);

	let mut merge_streamer_dir = None;
	let mut merge_flat_files = Vec::new();
	if let Some(merge_dir) = merge_output_dir {
		if split_by_streamer {
			merge_streamer_dir = Some(merge_dir.join(username));
		} else if merge_dir.is_dir() {
			// 平铺模式：枚举匹配 {username}_*.{format} 的文件
			// Flat mode: enumerate files matching {username}_*.{format}
			let prefix = format!("{}_", username);
			let suffix = format!(".{}", merge_format);
			if let Ok(entries) = std::fs::read_dir(merge_dir) {
				for entry in entries.flatten() {
					let path = entry.path();
					if !path.is_file() {
						continue;
					}
					let fname = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
					if fname.starts_with(&prefix) && fname.ends_with(&suffix) {
						merge_flat_files.push(path);
					}
				}
			}
		}
	}

	StreamerDataTargets {
		ts_dir,
		meta_dir,
		merge_streamer_dir,
		merge_flat_files,
	}
}

/// 生成同级的 `.trash-` 隐藏目录名 / Build the sibling `.trash-` hidden directory name
fn trash_name(target: &Path) -> PathBuf {
	let nanos = SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.map(|d| d.as_nanos())
		.unwrap_or(0);
	let base = target
		.file_name()
		.and_then(|n| n.to_str())
		.unwrap_or("streamer");
	target
		.parent()
		.unwrap_or_else(|| Path::new("."))
		.join(format!("{}{}-{}", TRASH_PREFIX, base, nanos))
}

/// 重命名到 trash 后立即在后台递归删除的执行入口（同步，须在后台线程调用）。
///
/// 顺序：meta 目录最先处理（录制列表的一致性依赖它消失）；每个目录先尝试原子
/// rename 为 `.trash-` 隐藏目录，成功则删除 trash（原名位置立即空出），失败则
/// 对原位置直接递归删除。平铺文件直接删除。全程尽力而为，失败仅记日志。
///
/// Execution entry that renames to trash and then recursively deletes in the
/// background (synchronous; must be invoked on a background thread).
///
/// Ordering: the meta directory is handled first (list consistency depends on it
/// disappearing); each directory is first atomically renamed to a `.trash-` hidden
/// directory — on success the trash is deleted (the original location frees up
/// immediately), on failure the original location is deleted directly. Flat files
/// are deleted directly. Everything is best-effort; failures are only logged.
///
/// Params：
/// - `targets` (`StreamerDataTargets`)：删除目标快照 / Deletion target snapshot
/// - `username` (`&str`)：主播用户名（日志用）/ Streamer username (for logging)
pub fn delete_streamer_data_blocking(targets: StreamerDataTargets, username: &str) {
	// 目录目标：meta 最先（列表一致性），其次分片目录与合并输出子目录
	// Directory targets: meta first (list consistency), then the segment dir and merged subdir
	let mut dirs = vec![targets.meta_dir, targets.ts_dir];
	if let Some(d) = targets.merge_streamer_dir {
		dirs.push(d);
	}

	for dir in dirs {
		if !dir.exists() {
			continue;
		}
		let trash = trash_name(&dir);
		let victim = match std::fs::rename(&dir, &trash) {
			Ok(()) => trash,
			Err(e) => {
				tracing::warn!(
					"删除主播数据：rename 失败（{} → trash）：{}，回退直接删除 / rename failed ({} → trash): {}, falling back to direct delete",
					dir.display(),
					e,
					dir.display(),
					e
				);
				dir.clone()
			}
		};
		if let Err(e) = std::fs::remove_dir_all(&victim)
			&& e.kind() != std::io::ErrorKind::NotFound
		{
			tracing::warn!(
				"删除主播 {} 数据目录 {} 失败：{}（残留由维护任务清扫或下次删除重试）/ failed to remove streamer {} data dir {}: {} (leftovers swept by maintenance or retried on next deletion)",
				username,
				victim.display(),
				e,
				username,
				victim.display(),
				e
			);
		}
	}

	// 平铺合并输出文件：直接删除（单文件删除代价低）/ Flat merged files: direct delete (cheap per file)
	for file in &targets.merge_flat_files {
		if let Err(e) = std::fs::remove_file(file)
			&& e.kind() != std::io::ErrorKind::NotFound
		{
			tracing::warn!(
				"删除主播 {} 合并输出文件 {} 失败：{} / failed to remove streamer {} merged file {}: {}",
				username,
				file.display(),
				e,
				username,
				file.display(),
				e
			);
		}
	}

	tracing::info!(
		"删除主播数据完成：{} / streamer data deletion finished: {}",
		username,
		username
	);
}

/// 以 fire-and-forget 方式在后台执行主播数据删除（tokio blocking 线程）。
///
/// 任务提交后立即返回；阻塞池容量充足，单个长时间删除任务不会影响其他工作。
///
/// Spawn the streamer data deletion in the background as fire-and-forget
/// (tokio blocking thread).
///
/// Returns immediately after submission; the blocking pool is large enough that a
/// single long-running deletion does not affect other work.
///
/// Params：
/// - `targets` (`StreamerDataTargets`)：删除目标快照 / Deletion target snapshot
/// - `username` (`String`)：主播用户名 / Streamer username
pub fn spawn_streamer_data_deletion(targets: StreamerDataTargets, username: String) {
	tokio::task::spawn_blocking(move || {
		delete_streamer_data_blocking(targets, &username);
	});
}

/// 清扫指定根目录下残留的 `.trash-` 删除暂存项（同步，须在 blocking 线程调用）。
///
/// 仅处理根目录的第一层子项；返回清扫的条目数。进程在后台删除中途崩溃时残留的
/// trash 目录由此回收。
///
/// Sweep leftover `.trash-` deletion staging entries under the given root directories
/// (synchronous; must be invoked on a blocking thread).
///
/// Only first-level children of each root are considered; returns the number of
/// entries swept. Trash directories left behind by a crash mid-delete are reclaimed
/// here.
///
/// Params：
/// - `roots` (`&[&Path]`)：待清扫的根目录列表 / Root directories to sweep
pub fn sweep_streamer_trash(roots: &[&Path]) -> usize {
	let mut swept = 0usize;
	for root in roots {
		let Ok(entries) = std::fs::read_dir(root) else {
			continue;
		};
		for entry in entries.flatten() {
			let name = entry.file_name();
			let Some(name_str) = name.to_str() else {
				continue;
			};
			if !name_str.starts_with(TRASH_PREFIX) {
				continue;
			}
			let path = entry.path();
			let result = if path.is_dir() {
				std::fs::remove_dir_all(&path)
			} else {
				std::fs::remove_file(&path)
			};
			match result {
				Ok(()) => swept += 1,
				Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
				Err(e) => {
					tracing::warn!(
						"清扫删除暂存项 {} 失败：{} / failed to sweep deletion staging entry {}: {}",
						path.display(),
						e,
						path.display(),
						e
					);
				}
			}
		}
	}
	swept
}
