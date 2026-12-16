//! zip 解压（zip crate 纯 Rust 实现）。
//! Zip extraction (pure-Rust zip crate).
//!
//! zip 内部目录结构：`{package-name}/{files...}`——剥掉顶层包名目录并返回
//! 内容根。解压循环手写而非用 zip crate 的 `extract` 高层 API：
//! 要按字节粒度上报进度（`extract` 是一把梭的黑盒）。手写的安全不变量
//! 与高层 API 对齐——`enclosed_name` 防路径穿越、unix 下恢复权限位
//! （主程序可执行位关乎重启成败）。
//!
//! The zip nests everything under `{package-name}/` — the top-level package
//! directory is stripped and the content root returned. The extraction loop
//! is hand-rolled instead of the zip crate's high-level `extract` API:
//! progress must be reported at byte granularity (`extract` is an all-at-once
//! black box). The hand-rolled version keeps the high-level API's safety
//! invariants — `enclosed_name` against path traversal, permission bits
//! restored on unix (the main binary's exec bit decides whether the relaunch
//! succeeds).

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::log::Log;
use crate::progress::ProgressWriter;
use crate::ulog;

/// 复制块大小（256KB——进度帧足够细腻，调用开销可忽略）/
/// Copy block size (256KB — fine-grained frames, negligible call overhead)
const COPY_BLOCK: usize = 256 * 1024;

/// 进度帧最小间隔（extraction 很快，太密的帧只是噪音）/
/// Minimum progress-frame interval (extraction is fast — denser frames are noise)
const FRAME_INTERVAL: Duration = Duration::from_millis(100);

/// 在解压目录内定位唯一的顶层子目录（即 zip 的包名目录）；不存在或不唯一
/// 时返回 None（说明 zip 没有顶层包裹，内容就在根下）/
/// Locate the single top-level subdirectory inside the extraction dir (the
/// zip's package-name folder); returns None when absent or ambiguous (meaning
/// the zip carries no wrapper and content sits at the root).
fn find_single_subdir(dir: &Path) -> Option<PathBuf> {
	let entries: Vec<_> = std::fs::read_dir(dir)
		.ok()?
		.filter_map(|e| e.ok())
		.collect();
	if entries.len() == 1 && entries[0].file_type().ok()?.is_dir() {
		Some(entries[0].path())
	} else {
		None
	}
}

/// 解压 zip 到 `staging_dir` 并返回内容根目录（剥掉顶层包名目录）。
/// 解压过程按字节粒度经 `progress` 上报 extracting 帧。
/// Extract the zip into `staging_dir` and return the content root (with the
/// top-level package directory stripped). Extraction reports extracting
/// frames at byte granularity via `progress`.
///
/// Params：
/// - `zip_path` (`&Path`)：zip 文件路径 / Path of the zip file
/// - `staging_dir` (`&Path`)：解压目标目录 / Extraction target directory
/// - `progress` (`&ProgressWriter`)：进度上报器 / Progress writer
/// - `log` (`&mut Log`)：日志 / Logger
///
/// Returns：内容根目录路径 / The content root path
pub fn extract_zip(
	zip_path: &Path,
	staging_dir: &Path,
	progress: &ProgressWriter,
	log: &mut Log,
) -> Result<PathBuf, String> {
	let file = std::fs::File::open(zip_path)
		.map_err(|e| format!("打开更新包失败 / open package failed: {}", e))?;

	let mut archive =
		zip::ZipArchive::new(file).map_err(|e| format!("更新包损坏 / corrupt package: {}", e))?;

	std::fs::create_dir_all(staging_dir)
		.map_err(|e| format!("创建解压目录失败 / staging creation failed: {}", e))?;

	// 第一遍：汇总未压缩总字节数（目录项为 0，自然不计）/
	// First pass: total uncompressed bytes (directory entries count as zero)
	let mut total: u64 = 0;
	for i in 0..archive.len() {
		if let Ok(entry) = archive.by_index(i)
			&& entry.is_file()
		{
			total = total.saturating_add(entry.size());
		}
	}

	// 初始帧（0/total——哪怕 total 为 0 也让前端进入确定态判定）/
	// Initial frame (0/total — even a zero total lets the frontend settle
	// its determinate-state decision)
	progress.extracting(0, total, log);
	let mut last_frame = Instant::now();
	let mut extracted: u64 = 0;

	// 第二遍：逐条目解压 / Second pass: entry-by-entry extraction
	for i in 0..archive.len() {
		let mut entry = archive
			.by_index(i)
			.map_err(|e| format!("读取 zip 条目 {} 失败 / entry {} unreadable: {}", i, i, e))?;

		// enclosed_name 防 zip-slip（剔除 .. 与绝对路径成分）；非法名跳过——
		// 与高层 extract 的行为一致 / enclosed_name guards against zip-slip
		// (strips `..` and absolute components); unsafe names are skipped —
		// same behavior as the high-level extract
		let Some(rel) = entry.enclosed_name().map(|p| p.to_path_buf()) else {
			// zip 9.x 的 name() 返回 ZipResult（非 UTF-8 名不为真），日志退化为序号 /
			// zip 9.x's name() returns a ZipResult (non-UTF-8 names are not
			// uncommon), so the log degrades to the index
			ulog!(log, "skipping unsafe entry name at index {}", i);
			continue;
		};
		let outpath = staging_dir.join(&rel);

		if entry.is_dir() {
			std::fs::create_dir_all(&outpath)
				.map_err(|e| format!("创建目录失败 / mkdir failed for {}: {}", rel.display(), e))?;
		} else {
			if let Some(parent) = outpath.parent() {
				std::fs::create_dir_all(parent).map_err(|e| {
					format!(
						"创建父目录失败 / parent mkdir failed for {}: {}",
						rel.display(),
						e
					)
				})?;
			}
			let mut outfile = std::fs::File::create(&outpath).map_err(|e| {
				format!("创建文件失败 / create failed for {}: {}", rel.display(), e)
			})?;

			// 分块复制并上报进度 / Chunked copy with progress reporting
			let mut buf = vec![0u8; COPY_BLOCK];
			loop {
				let n = entry.read(&mut buf).map_err(|e| {
					format!("解压读取失败 / read failed in {}: {}", rel.display(), e)
				})?;
				if n == 0 {
					break;
				}
				outfile.write_all(&buf[..n]).map_err(|e| {
					format!("解压写入失败 / write failed for {}: {}", rel.display(), e)
				})?;
				extracted += n as u64;
				if last_frame.elapsed() >= FRAME_INTERVAL {
					progress.extracting(extracted, total, log);
					last_frame = Instant::now();
				}
			}

			// unix 权限位恢复（可执行位——与高层 extract 相同的关键行为）/
			// unix permission restore (exec bits — the same critical behavior
			// as the high-level extract)
			#[cfg(unix)]
			{
				use std::os::unix::fs::PermissionsExt;
				if let Some(mode) = entry.unix_mode() {
					let _ =
						std::fs::set_permissions(&outpath, std::fs::Permissions::from_mode(mode));
				}
			}
		}
	}

	// 收尾帧（100%——即使中途节流跳帧，末态必须准确落地）/
	// Closing frame (100% — even if throttling skipped intermediate frames,
	// the final state must land accurately)
	progress.extracting(extracted, total, log);

	let content_dir = find_single_subdir(staging_dir).unwrap_or_else(|| staging_dir.to_path_buf());
	ulog!(
		log,
		"extracted {} → {} ({} bytes, content root {})",
		zip_path.display(),
		staging_dir.display(),
		extracted,
		content_dir.display()
	);
	Ok(content_dir)
}
