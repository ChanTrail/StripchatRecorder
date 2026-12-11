//! 目录大小统计 / Directory size calculation
//!
//! 统计会话目录（分片目录）下直接文件的总字节数，供录制进度与 meta 的
//! `size_bytes` 使用；不递归子目录。
//!
//! Sums the bytes of the direct files in a session (segment) directory for recording
//! progress and meta `size_bytes`; does not recurse into subdirectories.

use std::fs;
use std::path::PathBuf;

/// 计算目录中所有文件的总大小（字节）。
/// Calculate the total size of all files in a directory (bytes).
///
/// Params：
/// - `dir` (`&PathBuf`)：待统计的目录路径 / Directory path to measure
pub fn dir_size_bytes(dir: &PathBuf) -> std::io::Result<u64> {
	let mut total = 0u64;
	for entry in fs::read_dir(dir)? {
		let entry = entry?;
		let meta = entry.metadata()?;
		if meta.is_file() {
			total += meta.len();
		}
	}
	Ok(total)
}
