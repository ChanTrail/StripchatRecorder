//! 文件定位与临时目录维护 / File lookup and temporary-directory maintenance
//!
//! 负责查找视频封面图、解析后端共享 tmp 目录，并按容量上限清理旧文件。
//! Handles cover-image lookup, resolution of the backend-shared tmp directory,
//! and pruning of old files under a size cap.

use std::env;
use std::path::{Path, PathBuf};

/// 在视频文件同目录下查找对应的封面图（支持 jpg/jpeg/webp/png）。
/// Find the cover image for a video in the same directory (supports jpg/jpeg/webp/png).
///
/// # 返回值 / Returns
/// 封面图路径，未找到时返回 `None`。
/// Cover image path, or `None` if not found.
pub fn find_cover(video: &Path) -> Option<PathBuf> {
	let stem = video.file_stem()?.to_str()?;
	let dir = video.parent()?;
	for ext in &["jpg", "jpeg", "webp", "png"] {
		let p = dir.join(format!("{}.{}", stem, ext));
		if p.exists() {
			return Some(p);
		}
	}
	None
}

/// 获取临时文件目录：`{后端可执行文件所在目录}/tmp/`。
///
/// 优先使用 `PP_EXE_DIR` 环境变量指定的目录（该变量由 [`ModuleInput::read`] 在解析
/// stdin JSON 后自动设置为 `exe_dir` 字段的值——即**后端**可执行文件所在目录，
/// 由后端 `exec.rs` 通过 `crate::config::settings::exe_dir()` 传入，而不是本模块
/// 自身可执行文件所在目录）。仅当 `PP_EXE_DIR` 未被设置（如模块脱离主程序单独
/// 手动调用、或走的是旧版环境变量协议）时，才回退到 `env::current_exe()` 推断的
/// 模块自身可执行文件目录。
///
/// 之所以要用后端可执行文件目录而非模块自身目录：所有模块二进制文件被统一复制到
/// 同一个共享目录 `{后端目录}/modules/`（见 `discovery.rs` 的 `modules_dir()`），
/// 若临时目录挂在这个共享目录下（`modules/tmp/`），会与 `modules/` 目录本身的
/// 语义混淆（`modules/` 应该只存放可执行文件，不该混入运行时产生的缓存文件）；
/// 挂在后端目录下（`{后端目录}/tmp/`）则与 `meta/`、`locale/`、`logs/` 等其他
/// 运行时目录保持同一层级，语义更清晰，也不会因构建脚本清理/替换模块二进制文件
/// 而影响到缓存内容。
///
/// 若设置了 `PP_MAX_TMP_MB` 环境变量，会在返回前自动清理超出限制的旧文件。
///
/// Get the temporary file directory: `{backend executable's directory}/tmp/`.
///
/// Prefers the directory specified by the `PP_EXE_DIR` env var (automatically set by
/// [`ModuleInput::read`] to the `exe_dir` field's value after parsing the stdin JSON —
/// i.e. the **backend's own** executable directory, passed in by the backend's
/// `exec.rs` via `crate::config::settings::exe_dir()`, not this module's own executable
/// directory). Only falls back to the module's own executable directory (via
/// `env::current_exe()`) when `PP_EXE_DIR` isn't set (e.g. the module is invoked
/// standalone outside the host app, or via the legacy env-var protocol).
///
/// Why the backend's directory rather than the module's own: all module binaries are
/// copied into one shared directory, `{backend dir}/modules/` (see `modules_dir()` in
/// `discovery.rs`). Nesting the tmp directory under that shared directory
/// (`modules/tmp/`) would blur its meaning (`modules/` should only ever hold
/// executables, not runtime-generated cache files); nesting it under the backend's own
/// directory (`{backend dir}/tmp/`) keeps it at the same level as the other runtime
/// directories (`meta/`, `locale/`, `logs/`, etc.), which is clearer and keeps cache
/// contents unaffected by the build script cleaning up/replacing module binaries.
///
/// If `PP_MAX_TMP_MB` is set, automatically prunes old files that exceed the size limit before returning.
pub fn tmp_dir() -> PathBuf {
	let base = env::var("PP_EXE_DIR")
		.map(PathBuf::from)
		.unwrap_or_else(|_| {
			env::current_exe()
				.ok()
				.and_then(|p| p.parent().map(|d| d.to_path_buf()))
				.unwrap_or_else(|| PathBuf::from("."))
		});
	let tmp = base.join("tmp");
	std::fs::create_dir_all(&tmp).ok();

	// 若设置了最大大小限制，清理超出的旧文件
	// If a max size limit is set, prune old files that exceed it
	if let Ok(max_mb_str) = env::var("PP_MAX_TMP_MB")
		&& let Ok(max_mb) = max_mb_str.trim().parse::<u64>()
		&& max_mb > 0
	{
		cleanup_tmp_dir(&tmp, max_mb);
	}

	tmp
}

/// 清理 tmp 目录，按最后修改时间从旧到新删除文件，直到目录总大小低于 `max_mb`。
/// 只删除直接子文件，不递归删除子目录（子目录由各模块自行管理）。
///
/// Prune the tmp directory by deleting files from oldest to newest until the total
/// directory size is below `max_mb`. Only direct child files are deleted; subdirectories
/// are left for modules to manage themselves.
pub fn cleanup_tmp_dir(tmp: &Path, max_mb: u64) {
	let max_bytes = max_mb * 1024 * 1024;

	// 收集所有直接子文件及其元数据 / Collect all direct child files with metadata
	let mut entries: Vec<(PathBuf, u64, std::time::SystemTime)> = std::fs::read_dir(tmp)
		.into_iter()
		.flatten()
		.flatten()
		.filter_map(|e| {
			let path = e.path();
			if !path.is_file() {
				return None;
			}
			let meta = std::fs::metadata(&path).ok()?;
			let size = meta.len();
			let modified = meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH);
			Some((path, size, modified))
		})
		.collect();

	// 计算当前总大小 / Calculate current total size
	let total: u64 = entries.iter().map(|(_, s, _)| s).sum();
	if total <= max_bytes {
		return;
	}

	// 按修改时间升序排列（最旧的在前）/ Sort by modification time ascending (oldest first)
	entries.sort_by_key(|(_, _, t)| *t);

	let mut remaining = total;
	for (path, size, _) in &entries {
		if remaining <= max_bytes {
			break;
		}
		if std::fs::remove_file(path).is_ok() {
			remaining = remaining.saturating_sub(*size);
		}
	}
}
