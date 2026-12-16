//! 续传缓存：part 文件与 meta.json 元数据管理。
//! Resume cache: part files and meta.json metadata management.

use std::path::Path;

/// 读取并校验缓存元数据；url/total 匹配时返回 true（part 文件可续用）。
/// Read and validate the cache metadata; returns true when url/total match
/// (part files are reusable).
///
/// Params：
/// - `dir` (`&Path`)：缓存目录 / Cache directory
/// - `url` (`&str`)：下载地址 / Download URL
/// - `total` (`u64`)：总字节数 / Total bytes
pub(crate) fn cache_valid(dir: &Path, url: &str, total: u64) -> bool {
	let Ok(meta) = std::fs::read_to_string(dir.join("meta.json")) else {
		return false;
	};
	// 手写微型解析——格式由本模块写入，形状可信 /
	// Hand-rolled micro-parsing — the format is written by this module, so
	// its shape is trusted
	let url_match = meta
		.find("\"url\":\"")
		.map(|i| i + 7)
		.and_then(|start| meta[start..].find('"').map(|end| &meta[start..start + end]))
		== Some(url);
	let total_match = meta.find("\"total\":").map(|i| i + 8).and_then(|start| {
		meta[start..]
			.find(|c: char| !c.is_ascii_digit())
			.and_then(|end| meta[start..start + end].parse::<u64>().ok())
	}) == Some(total);
	url_match && total_match
}

/// 写入缓存元数据 /
/// Write the cache metadata
///
/// Params：
/// - `dir` (`&Path`)：缓存目录 / Cache directory
/// - `url` (`&str`)：下载地址 / Download URL
/// - `total` (`u64`)：总字节数 / Total bytes
pub(crate) fn write_meta(dir: &Path, url: &str, total: u64) {
	let json = format!(
		"{{\"url\":\"{}\",\"total\":{}}}",
		url.replace('\\', "\\\\").replace('"', "\\\""),
		total
	);
	let _ = std::fs::write(dir.join("meta.json"), json);
}

/// 清空缓存目录内容（保留目录壳）/
/// Empty the cache directory contents (keeping the shell)
///
/// Params：
/// - `dir` (`&Path`)：缓存目录 / Cache directory
pub(crate) fn wipe_cache(dir: &Path) {
	if let Ok(entries) = std::fs::read_dir(dir) {
		for entry in entries.flatten() {
			let p = entry.path();
			let _ = if p.is_dir() {
				std::fs::remove_dir_all(&p)
			} else {
				std::fs::remove_file(&p)
			};
		}
	}
}
