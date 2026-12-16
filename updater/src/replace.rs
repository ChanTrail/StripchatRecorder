//! 文件替换引擎：备份 → 复制 → 失败回滚。
//! File replacement engine: backup → copy → rollback on failure.
//!
//! 与旧的原地替换（self_update::MoveAll）不同，本模块运行时主程序已完全退出，
//! 常规路径就是简单的复制覆盖。仅当个别文件仍被锁定（残留的模块进程、同目录的
//! 第二个实例）时才退化为 Windows 的 rename 花招：把锁定文件改名挪开再写入新文件——
//! Windows 允许重命名运行中的 exe，只是不能覆盖/删除它。
//!
//! Unlike the old in-place replacement (self_update::MoveAll), this module runs
//! after the main app has fully exited, so the common path is a plain copy. Only
//! when individual files are still locked (orphaned module processes, a second
//! instance in the same directory) do we fall back to the Windows rename trick:
//! rename the locked file aside and write the new one — Windows allows renaming
//! a running exe, just not overwriting or deleting it.

use std::fs;
use std::path::{Path, PathBuf};

use crate::log::Log;
use crate::ulog;

/// 被 rename 挪开的锁定文件的统一后缀 /
/// Uniform suffix for locked files moved aside by the rename fallback
pub const OLD_SUFFIX: &str = ".stripchat-old";

/// 一次替换操作的完整记录（供回滚使用）/
/// Full record of one replacement operation (for rollback)
#[derive(Default)]
struct Journal {
	/// 已备份为 backup 的原始目标文件（dest, backup）/
	/// Original destination files saved to backup (dest, backup)
	backed_up: Vec<(PathBuf, PathBuf)>,
	/// 本次新创建（原先不存在）的目标文件 /
	/// Destination files newly created by this run (did not exist before)
	created: Vec<PathBuf>,
	/// 被 rename 挪开的锁定文件（dest, moved_aside_path）/
	/// Locked files moved aside by the rename fallback (dest, moved-aside path)
	moved_aside: Vec<(PathBuf, PathBuf)>,
}

/// 执行整个替换流程：把 `source` 下的所有文件覆盖复制到 `target`。
/// Replace everything: copy all files under `source` over `target`.
///
/// 流程：收集文件对 → 备份已存在的目标文件 → 逐个复制（失败时 rename 回退）→
/// 任一步失败则按 journal 回滚。返回错误时已尽力恢复原状。
/// Flow: collect file pairs → backup pre-existing destinations → copy one by one
/// (rename fallback on failure) → on any error, roll back per the journal.
/// When an error is returned, best effort was made to restore the original state.
///
/// Params：
/// - `source` (`&Path`)：暂存内容目录（结构镜像 target）/ Staging content dir
/// - `target` (`&Path`)：安装目录 / Install directory
/// - `backup_dir` (`&Path`)：备份目录（workspace 内）/ Backup directory inside the workspace
/// - `log` (`&mut Log`)：日志 / Logger
pub fn replace_all(
	source: &Path,
	target: &Path,
	backup_dir: &Path,
	log: &mut Log,
) -> Result<(), String> {
	let mut pairs = Vec::new();
	collect_file_pairs(source, source, target, &mut pairs);
	if pairs.is_empty() {
		return Err(
			"暂存目录为空，更新包无效 / staging directory is empty — invalid package".into(),
		);
	}
	ulog!(
		log,
		"replacing {} file(s) into {}",
		pairs.len(),
		target.display()
	);

	let mut journal = Journal::default();

	// ── 1. 备份所有已存在的目标文件 / Backup every pre-existing destination ──
	for (_, dest) in &pairs {
		if dest.exists() {
			let rel = dest.strip_prefix(target).unwrap_or(dest);
			let backup = backup_dir.join(rel);
			if let Some(parent) = backup.parent() {
				fs::create_dir_all(parent)
					.map_err(|e| format!("创建备份目录失败 / backup mkdir failed: {}", e))?;
			}
			fs::copy(dest, &backup)
				.map_err(|e| format!("备份失败 / backup failed for {}: {}", dest.display(), e))?;
			journal.backed_up.push((dest.clone(), backup));
		}
	}
	ulog!(
		log,
		"backed up {} pre-existing file(s)",
		journal.backed_up.len()
	);

	// ── 2. 逐个复制，失败立即回滚 / Copy one by one; roll back on first failure ──
	for (src, dest) in &pairs {
		if let Err(e) = copy_one(src, dest, target, &mut journal, log) {
			ulog!(log, "ERROR: copy failed for {}: {}", dest.display(), e);
			rollback(&mut journal, log);
			return Err(format!(
				"复制失败 / copy failed for {}: {}",
				dest.display(),
				e
			));
		}
	}

	// ── 3. unix：为根级文件补齐执行权限（zip 解压权限位经复制可能丢失）/
	// unix: restore exec bits on root-level files (permission bits can be lost
	// along the extract/copy chain)
	#[cfg(unix)]
	{
		fix_exec_bits(target, log);
	}

	ulog!(log, "replacement complete");
	Ok(())
}

/// 列出全部 (源, 目的) 配对——**不做**存在性过滤。本列表同时服务两个用途：
/// 空包判据（zip 解压后是否真的产出了文件）与解锁等待的对象集（后者由调用方
/// 按需自行过滤已存在项——不存在的文件无锁可等）。曾按「目的已存在」过滤，
/// 导致跨更名/全新内容的合法更新包在目标无同名文件时被误判为空包。/
/// List every (source, destination) pair — WITHOUT existence filtering. The
/// list serves two purposes at once: the empty-package criterion (whether the
/// zip extraction produced anything at all) and the unlock wait's object set
/// (callers filter pre-existing entries as needed — non-existent files have
/// no lock to wait for). It once filtered by pre-existing destinations, which
/// misjudged legitimate fully-renamed/fresh packages as empty whenever the
/// target held no same-named files.
///
/// Params：
/// - `source` (`&Path`)：解压内容根目录 / Extraction content root
/// - `target` (`&Path`)：替换目标目录 / Replacement target directory
///
/// 返回：(`PathBuf` 源路径, `PathBuf` 目的路径) 配对列表 / (source, destination) pairs
pub fn list_targets(source: &Path, target: &Path) -> Vec<(PathBuf, PathBuf)> {
	let mut pairs = Vec::new();
	collect_file_pairs(source, source, target, &mut pairs);
	pairs
}

/// 复制单个文件；被锁定时使用 rename 回退。
/// Copy one file; fall back to the rename trick when locked.
///
/// Params：
/// - `src` (`&Path`)：源文件 / Source file
/// - `dest` (`&Path`)：目标文件 / Destination file
/// - `target` (`&Path`)：安装目录根（计算相对路径用）/ Install root for relative paths
/// - `journal` (`&mut Journal`)：回滚记录 / Rollback journal
/// - `log` (`&mut Log`)：日志 / Logger
fn copy_one(
	src: &Path,
	dest: &Path,
	_target: &Path,
	journal: &mut Journal,
	log: &mut Log,
) -> Result<(), String> {
	if let Some(parent) = dest.parent() {
		fs::create_dir_all(parent).map_err(|e| {
			format!(
				"创建目录失败 / mkdir failed for {}: {}",
				parent.display(),
				e
			)
		})?;
	}

	let pre_existed = dest.exists();
	match fs::copy(src, dest) {
		Ok(_) => {
			// unix 上显式同步权限位（fs::copy 对已存在文件保留的是目标旧权限）/
			// Explicitly sync permission bits on unix (fs::copy keeps the OLD
			// destination permissions for pre-existing files)
			#[cfg(unix)]
			{
				if let Ok(meta) = fs::metadata(src) {
					let _ = fs::set_permissions(dest, meta.permissions());
				}
			}
			if !pre_existed {
				journal.created.push(dest.to_path_buf());
			}
			Ok(())
		}
		Err(e) if pre_existed => {
			// 覆盖失败——多半是文件仍被锁定。rename 回退：把锁定文件挪开再写入。
			// Windows 允许重命名运行中的 exe；挪开的旧文件待下次更新时清理。
			//
			// Overwrite failed — most likely the file is still locked. Rename
			// fallback: move the locked file aside and write fresh. Windows
			// allows renaming a running exe; the leftover is cleaned next update.
			ulog!(
				log,
				"overwrite failed ({}), trying rename fallback for {}",
				e,
				dest.display()
			);
			let aside = aside_path(dest);
			let _ = fs::remove_file(&aside); // 清理上一轮的同名残留 / clear same-named leftovers
			fs::rename(dest, &aside)
				.map_err(|e2| format!("rename 回退失败 / rename fallback failed: {}", e2))?;
			journal.moved_aside.push((dest.to_path_buf(), aside));
			fs::copy(src, dest)
				.map_err(|e3| format!("挪开后复制仍失败 / copy after rename failed: {}", e3))?;
			#[cfg(unix)]
			{
				if let Ok(meta) = fs::metadata(src) {
					let _ = fs::set_permissions(dest, meta.permissions());
				}
			}
			ulog!(log, "rename fallback succeeded for {}", dest.display());
			Ok(())
		}
		Err(e) => Err(format!("写入新文件失败 / writing new file failed: {}", e)),
	}
}

/// 目标文件被挪开时的临时路径（dest + 固定后缀，不用随机名——保证下次更新能找到并清理）/
/// Aside path for a moved-aside destination (fixed suffix, not random — so the
/// next update can find and clean it)
///
/// Params：
/// - `dest` (`&Path`)：目标文件 / Destination file
fn aside_path(dest: &Path) -> PathBuf {
	let mut s = dest.as_os_str().to_owned();
	s.push(OLD_SUFFIX);
	PathBuf::from(s)
}

/// 按 journal 回滚：删除新建文件、恢复备份、把挪开的文件挪回来。
/// Roll back per the journal: delete newly created files, restore backups,
/// move renamed-aside files back.
///
/// 每一步都是尽力而为并记录日志——回滚本身不能再失败得无声无息。
/// Every step is best-effort and logged — the rollback itself must not fail silently.
///
/// Params：
/// - `journal` (`&mut Journal`)：回滚记录 / Rollback journal
/// - `log` (`&mut Log`)：日志 / Logger
fn rollback(journal: &mut Journal, log: &mut Log) {
	ulog!(
		log,
		"rolling back: {} created, {} backed up, {} moved aside",
		journal.created.len(),
		journal.backed_up.len(),
		journal.moved_aside.len()
	);

	for dest in &journal.created {
		if let Err(e) = fs::remove_file(dest) {
			ulog!(
				log,
				"WARN: rollback: cannot remove {}: {}",
				dest.display(),
				e
			);
		}
	}
	for (dest, backup) in &journal.backed_up {
		if let Err(e) = fs::copy(backup, dest) {
			ulog!(
				log,
				"WARN: rollback: cannot restore {}: {}",
				dest.display(),
				e
			);
		}
	}
	for (dest, aside) in &journal.moved_aside {
		// 新文件可能已写入 dest，先删掉再挪回 / New file may occupy dest; remove before moving back
		let _ = fs::remove_file(dest);
		if let Err(e) = fs::rename(aside, dest) {
			ulog!(
				log,
				"WARN: rollback: cannot move back {}: {}",
				aside.display(),
				e
			);
		}
	}
	ulog!(log, "rollback finished");
}

/// 清理 target 下历次更新 rename 回退留下的 `.stripchat-old` 残留文件。
/// 在替换开始前调用——此时占用它们的进程多半早已退出，可以删掉。
///
/// Clean `.stripchat-old` leftovers from previous updates' rename fallbacks.
/// Called before replacement starts — whatever process held them has almost
/// certainly exited by now, so they can be deleted.
///
/// Params：
/// - `dir` (`&Path`)：要递归扫描的目录 / Directory to scan recursively
/// - `log` (`&mut Log`)：日志 / Logger
pub fn clean_old_leftovers(dir: &Path, log: &mut Log) {
	let Ok(entries) = fs::read_dir(dir) else {
		return;
	};
	for entry in entries.flatten() {
		let path = entry.path();
		if path.is_dir() {
			clean_old_leftovers(&path, log);
		} else if path.as_os_str().to_string_lossy().ends_with(OLD_SUFFIX) {
			match fs::remove_file(&path) {
				Ok(_) => ulog!(log, "cleaned leftover {}", path.display()),
				Err(e) => ulog!(
					log,
					"leftover {} still locked ({}), leaving for next time",
					path.display(),
					e
				),
			}
		}
	}
}

/// 递归收集 (src, dest) 文件对 /
/// Recursively collect (src, dest) file pairs
///
/// Params：
/// - `base` (`&Path`)：递归基准（计算相对路径）/ Recursion base for relative paths
/// - `src` (`&Path`)：当前源目录 / Current source directory
/// - `target` (`&Path`)：安装目录根 / Install root
/// - `out` (`&mut Vec<(PathBuf, PathBuf)>`)：收集结果 / Collected pairs
fn collect_file_pairs(base: &Path, src: &Path, target: &Path, out: &mut Vec<(PathBuf, PathBuf)>) {
	let Ok(entries) = fs::read_dir(src) else {
		return;
	};
	for entry in entries.flatten() {
		let path = entry.path();
		if path.is_dir() {
			collect_file_pairs(base, &path, target, out);
		} else if path.is_file() {
			let rel = path.strip_prefix(base).unwrap_or(&path).to_path_buf();
			let dest = target.join(&rel);
			out.push((path, dest));
		}
	}
}

/// unix：为 target 根级文件补执行位（主程序与 updater 自身位于根级）/
/// unix: add exec bits to root-level files in target (the main binary and the
/// updater itself live at the root)
///
/// Params：
/// - `target` (`&Path`)：安装目录 / Install directory
/// - `log` (`&mut Log`)：日志 / Logger
#[cfg(unix)]
fn fix_exec_bits(target: &Path, log: &mut Log) {
	use std::os::unix::fs::PermissionsExt;
	if let Ok(entries) = fs::read_dir(target) {
		for entry in entries.flatten() {
			let path = entry.path();
			if path.is_file()
				&& let Ok(meta) = fs::metadata(&path)
			{
				let mut perms = meta.permissions();
				let mode = perms.mode();
				if mode & 0o111 != 0o111 {
					perms.set_mode(mode | 0o111);
					if fs::set_permissions(&path, perms).is_ok() {
						ulog!(log, "exec bit fixed: {}", path.display());
					}
				}
			}
		}
	}
}
