//! 阻塞安装阶段 / Blocking Install Phase
//!
//! 下载完成后的本地文件操作阶段（在 `tokio::task::spawn_blocking` 阻塞线程上运行，
//! 由 [`super::install::install_inner`] 编排调用）：解压（经 `report` 回调汇报
//! 0–100% 进度）→ 赋可执行权限 → staging 冒烟测试 → `.old` 备份式换入 tools →
//! 写安装标记 → 清上一版遗留的受管文件 → 清理临时目录。解压、冒烟与换入的
//! 具体实现见 [`super::extract`] 与 [`super::swap`] 子模块。
//!
//! The local filesystem phase after the download completes (runs on a blocking
//! thread via `tokio::task::spawn_blocking`, orchestrated by
//! [`super::install::install_inner`]): extract (reporting 0–100 % progress via
//! the `report` callback) → chmod → smoke-run the staged binaries → swap into
//! tools with `*.old` backups → write the install marker → purge stale managed
//! files → clean up temp dirs. See the [`super::extract`] and [`super::swap`]
//! submodules for the extraction, smoke-test and swap implementations.

use super::super::release::{AssetSpec, read_marker, write_marker};
use super::super::{DOWNLOAD_DIR_NAME, STAGING_DIR_NAME};
use super::extract::{ensure_executable, extract_archive};
use super::swap::{smoke_run_staged, swap_staged_into};
use crate::core::error::Result;
use std::fs;
use std::path::Path;

/// 阻塞阶段的安装：解压（经 `report` 汇报 0–100% 进度）→ 赋可执行权限 →
/// staging 冒烟测试 → 换入 tools → 写标记 → 清上一版遗留的受管文件 →
/// 清理临时目录。返回 `ffmpeg -version` 首行。
///
/// Blocking install phase: extract (reporting 0–100 % progress via `report`)
/// → chmod → smoke-run the staged binaries → swap into tools → write the
/// marker → purge stale managed files from the previous install → clean up
/// temp dirs. Returns the first line of `ffmpeg -version`.
///
/// Params：
/// - `archive_path` (`&Path`)：已下载并通过 sha256 校验的压缩包路径 /
///   Path of the downloaded, sha256-verified archive
/// - `spec` (`&AssetSpec`)：解析完成的下载目标（平台轨 + 变体后缀 + 压缩包扩展名） /
///   The resolved download target (platform track + variant suffix + archive extension)
/// - `tools` (`&Path`)：tools 安装目录 / The tools install directory
/// - `archive_sha256` (`&str`)：压缩包实际 sha256（写入安装标记，供更新比对） /
///   The archive's actual sha256 (written into the install marker for update comparisons)
/// - `report` (`&dyn Fn(Option<u8>)`)：解压进度回调（广播 `Installing{pct}`） /
///   Extraction progress callback (broadcasting `Installing{pct}`)
pub(super) fn blocking_install(
	archive_path: &Path,
	spec: &AssetSpec,
	tools: &Path,
	archive_sha256: &str,
	report: &dyn Fn(Option<u8>),
) -> Result<String> {
	let staging = tools.join(STAGING_DIR_NAME);
	if staging.exists() {
		fs::remove_dir_all(&staging)?;
	}
	fs::create_dir_all(&staging)?;

	// 换轨/换形态前的旧受管清单：标记在换入后才重写，先记下上一版
	// managed files（无标记 = 手动放置副本，不做任何清理）
	// The previous managed file set before the track/variant switch: the
	// marker is only rewritten after the swap, so capture it up front
	// (no marker = a manually placed copy — purge nothing)
	let old_files = read_marker().map(|m| m.files).unwrap_or_default();

	let result = (|| {
		extract_archive(
			archive_path,
			spec.ext,
			&staging,
			report,
			spec.variant.contains("-shared"),
		)?;
		ensure_executable(&staging)?;
		// 先对 staging 里的二进制冒烟测试：若构建在本机跑不起来（如 libc 不匹配），
		// 在触碰 tools 里已可用的副本之前就失败
		// Smoke-run the staged binaries first: a build that can't run here (e.g.
		// wrong libc) fails before we touch the working copy in tools
		let version = smoke_run_staged(&staging)?;
		let names = swap_staged_into(&staging, tools)?;
		write_marker(
			tools,
			archive_sha256,
			&spec.platform,
			&spec.variant,
			&names,
			&version,
		)?;
		// 上一版受管而新清单没有的文件（如 shared→静态后残留的旁位库）
		// 连同其 .old 备份一并清掉 / Purge files managed by the previous
		// install but absent from the new set (e.g. leftover side-by-side
		// libs after shared→static), together with their .old backups
		for name in old_files.iter().filter(|n| !names.contains(n)) {
			let _ = fs::remove_file(tools.join(name));
			let _ = fs::remove_file(tools.join(format!("{}.old", name)));
		}
		Ok(version)
	})();

	// 收尾清理（尽力而为；残留由下次启动的 cleanup_leftovers 兜底）
	// Final cleanup (best-effort; leftovers are caught by cleanup_leftovers next launch)
	let _ = fs::remove_dir_all(tools.join(DOWNLOAD_DIR_NAME));
	let _ = fs::remove_dir_all(&staging);

	result
}
