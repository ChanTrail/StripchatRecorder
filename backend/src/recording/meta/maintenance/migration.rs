//! Meta 一次性迁移子模块：旧版扁平/截断命名的 meta 文件迁移到新布局。
//! One-shot meta migrations: legacy flat / truncated-stem meta files are
//! migrated into the new layout.

use super::super::model::{
	VideoMeta, legacy_truncated_meta_target, list_all_meta_paths_in, meta_dir, meta_dir_for,
	username_from_path,
};
use std::path::Path;

/// 一次性迁移：将 `meta_dir()` 根目录下的旧版扁平 meta 文件（升级前生成，直接平铺
/// 存放、不含主播子目录）移动到按主播分子目录的新结构（`meta_dir()/{username}/{stem}.json`）。
///
/// 每个文件的目标子目录从其自身 `video_path` 字段推断用户名（[`username_from_path`]）；
/// 若文件内容无法解析或缺少 `video_path` 字段，保守跳过（保留在原位，不强行猜测，
/// 后续若确实孤立会被 [`super::cleanup::cleanup_orphaned_meta_files`] 处理，但由于本函数仅基于文件
/// 内容判断而非路径存在性，跳过不会误删任何数据）。已经位于子目录下的文件不受影响。
///
/// 在输出目录维护任务链的最前端执行（首次扫描之前，见
/// `server::scheduler::start_output_dir_maintenance`）；重复调用是幂等的——
/// 已迁移的文件不再存在于根目录，不会被再次处理。
///
/// One-shot migration: move legacy flat meta files directly under `meta_dir()` root
/// (generated before this change, with no per-streamer subdirectory) into the new
/// per-streamer layout (`meta_dir()/{username}/{stem}.json`).
///
/// Each file's target subdirectory is inferred from its own `video_path` field
/// ([`username_from_path`]); files that fail to parse or lack `video_path` are skipped
/// conservatively (left in place rather than guessed at — if genuinely orphaned they'll
/// later be handled by [`super::cleanup::cleanup_orphaned_meta_files`], and since this function only
/// acts based on file content rather than path existence, skipping never deletes data).
/// Files already inside a subdirectory are untouched.
///
/// Runs at the front of the output-dir maintenance task chain (before the first scan, see
/// `server::scheduler::start_output_dir_maintenance`); repeated calls are idempotent —
/// migrated files no longer exist at the root and won't be reprocessed.
pub fn migrate_flat_meta_files() -> usize {
	let dir = meta_dir();
	let entries = match std::fs::read_dir(&dir) {
		Ok(e) => e,
		Err(_) => return 0,
	};

	let mut migrated = 0usize;
	for entry in entries.flatten() {
		let path = entry.path();
		// 子目录（新结构）或非 json 文件，跳过 / Subdirectory (new layout) or non-json file, skip
		if !path.is_file() || path.extension().and_then(|e| e.to_str()) != Some("json") {
			continue;
		}

		let content = match std::fs::read_to_string(&path) {
			Ok(c) => c,
			Err(_) => continue,
		};
		let meta: VideoMeta = match serde_json::from_str(&content) {
			Ok(m) => m,
			Err(_) => continue,
		};
		let video_path_str = match meta.video_path.as_deref() {
			Some(p) => p,
			None => continue,
		};

		let username = username_from_path(Path::new(video_path_str));
		let target_dir = meta_dir_for(&username);
		if let Err(e) = std::fs::create_dir_all(&target_dir) {
			tracing::warn!(
				"{}",
				crate::tl!(
					"meta.migrationCreateDirFailed",
					dir = target_dir.display(),
					error = e
				)
			);
			continue;
		}
		let Some(file_name) = path.file_name() else {
			continue;
		};
		let target_path = target_dir.join(file_name);
		if target_path.exists() {
			tracing::warn!(
				"{}",
				crate::tl!("meta.migrationTargetExists", path = path.display())
			);
			continue;
		}
		match std::fs::rename(&path, &target_path) {
			Ok(()) => {
				tracing::info!(
					"{}",
					crate::tl!(
						"meta.migrationMoved",
						from = path.display(),
						to = target_path.display()
					)
				);
				migrated += 1;
			}
			Err(e) => {
				tracing::warn!(
					"{}",
					crate::tl!("meta.migrationMoveFailed", path = path.display(), error = e)
				);
			}
		}
	}

	if migrated > 0 {
		tracing::info!("{}", crate::tl!("meta.migrationDone", count = migrated));
	}
	migrated
}

/// 截断 stem 迁移的完成标记文件名（位于 meta 根目录下）。
///
/// 迁移本质上是单次操作：截断文件名的 meta 只可能由旧版本进程产生，一旦整轮扫描
/// 没有任何 rename 失败，之后启动时再做全量扫描就是纯浪费（大库存量下每次启动都要
/// 读取并解析全部 meta）。因此完成后写入该标记文件，存在则整轮跳过。
/// rename 失败（可能是暂时性 IO 错误）时不写标记，下次启动重试；
/// 而目标已存在/无法解析/缺 `video_path` 的跳过都是确定性结果，不阻止标记写入。
/// 已知取舍：用户降级运行旧版本再升级回新版本时，降级期间新产生的截断 meta 不会被
/// 迁移（降级场景本就不受支持）。
///
/// Completion marker file name for the truncated-stem migration (under the meta root).
///
/// The migration is inherently one-shot: truncated-name metas can only be produced by
/// old-version processes, so once a full scan completes without any rename failure,
/// rescanning every meta on every later startup is pure waste (with a large library that
/// means reading and parsing every meta file each launch). The marker file is therefore
/// written on completion and short-circuits later runs. It is NOT written when a rename
/// failed (a possibly transient IO error), so the next startup retries; skips caused by an
/// existing target / unparseable content / a missing `video_path` are deterministic and do
/// not block the marker. Known trade-off: if the user downgrades to an old version and
/// later upgrades again, truncated metas created during the downgrade are never migrated
/// (downgrading is unsupported anyway).
const TRUNCATED_STEM_MIGRATION_DONE: &str = ".truncated-stem-migration-v1.done";

/// 一次性迁移：把按旧 stem 规则（`file_stem()`）截断文件名的 meta 重命名为新规则
/// （[`super::super::model::recording_stem`]）下的文件名（B16 兼容）。
///
/// 旧规则会把含 `.` 用户名的 session_dir（如 `a.b_20240101_120000`）截断成 `a.json`。
/// 判断依据是 meta 自身的 `video_path`（见 [`legacy_truncated_meta_target`]）；普通用户名
/// 不受影响。只在同一目录内 rename，不删除任何文件；目标已存在时保留原文件并记录警告。
/// 在输出目录维护任务链的最前端执行（首次扫描之前，见
/// `server::scheduler::start_output_dir_maintenance`），重复调用是幂等的。
/// 整轮无 rename 失败时写入完成标记（见 [`TRUNCATED_STEM_MIGRATION_DONE`]），
/// 之后启动直接跳过，不再每次全量读取所有 meta。
///
/// One-shot migration: rename meta files whose names were truncated by the old stem rule
/// (`file_stem()`) to the name under the new rule ([`super::super::model::recording_stem`]) (B16
/// compatibility).
///
/// The old rule truncated a session_dir with a `.` in the username (e.g.
/// `a.b_20240101_120000`) to `a.json`. The decision is based on the meta's own
/// `video_path` (see [`legacy_truncated_meta_target`]); plain usernames are unaffected.
/// Only renames within the same directory and never deletes files; when the target
/// already exists the original is kept and a warning is logged. Runs at the front of the
/// output-dir maintenance task chain (before the first scan, see
/// `server::scheduler::start_output_dir_maintenance`); repeated calls are idempotent.
/// Once a pass finishes without any rename failure a completion marker is written (see
/// [`TRUNCATED_STEM_MIGRATION_DONE`]), so later startups skip the scan entirely instead
/// of re-reading every meta file each time.
pub fn migrate_truncated_stem_meta_files() -> usize {
	migrate_truncated_stem_meta_files_in(&meta_dir())
}

/// [`migrate_truncated_stem_meta_files`] 的实现，作用于指定 meta 根目录。
/// Implementation of [`migrate_truncated_stem_meta_files`] for the given meta root.
fn migrate_truncated_stem_meta_files_in(root: &Path) -> usize {
	// 完成标记存在时整轮跳过 / Skip the whole pass when the completion marker exists
	let marker = root.join(TRUNCATED_STEM_MIGRATION_DONE);
	if marker.exists() {
		return 0;
	}

	let mut count = 0usize;
	// rename 失败计数：唯一可能在下一次启动修复的失败类型，决定是否写完成标记
	// Rename failure count: the only failure type a later startup could fix, and the
	// deciding factor for writing the completion marker
	let mut rename_failures = 0usize;
	for file in list_all_meta_paths_in(root) {
		let Ok(content) = std::fs::read_to_string(&file) else {
			continue;
		};
		let Ok(meta) = serde_json::from_str::<VideoMeta>(&content) else {
			continue;
		};
		let Some(vp) = meta.video_path.as_deref() else {
			continue;
		};
		let Some(target) = legacy_truncated_meta_target(&file, Path::new(vp)) else {
			continue;
		};
		if target.exists() {
			tracing::warn!(
				"{}",
				crate::tl!(
					"meta.migrationStemTargetExists",
					path = file.display(),
					to = target.display()
				)
			);
			continue;
		}
		match std::fs::rename(&file, &target) {
			Ok(()) => {
				tracing::info!(
					"{}",
					crate::tl!(
						"meta.migrationStemMoved",
						from = file.display(),
						to = target.display()
					)
				);
				count += 1;
			}
			Err(e) => {
				rename_failures += 1;
				tracing::warn!(
					"{}",
					crate::tl!(
						"meta.migrationStemMoveFailed",
						path = file.display(),
						error = e
					)
				);
			}
		}
	}
	if count > 0 {
		tracing::info!("{}", crate::tl!("meta.migrationStemDone", count = count));
	}

	// 无 rename 失败时写完成标记：之后的启动不再全量扫描。
	// 标记写入失败仅记警告——代价只是下次启动再多扫描一遍，不影响正确性。
	// Write the completion marker when no rename failed, so later startups skip the
	// full scan. A failed marker write only logs a warning — the cost is one extra
	// scan on the next startup, correctness is unaffected.
	if rename_failures == 0
		&& let Err(e) = std::fs::write(&marker, b"done\n")
	{
		tracing::warn!(
			"{}",
			crate::tl!(
				"meta.migrationStemMarkerFailed",
				path = marker.display(),
				error = e
			)
		);
	}
	count
}
