//! part 文件拼接为最终产物。
//! Concatenating part files into the final artifact.

use std::io::Write;
use std::path::Path;

/// 按序拼接 part 文件为最终文件并校验总大小。
/// Concatenate part files in order into the final file and verify the total
/// size.
///
/// Params：
/// - `cache` (`&Path`)：缓存目录 / Cache directory
/// - `n_chunks` (`u64`)：分块数 / Chunk count
/// - `total` (`u64`)：预期总字节数 / Expected total bytes
/// - `dest` (`&Path`)：输出路径 / Output path
pub(crate) fn concat_parts(
	cache: &Path,
	n_chunks: u64,
	total: u64,
	dest: &Path,
) -> Result<(), String> {
	let mut out = std::fs::File::create(dest)
		.map_err(|e| format!("创建输出文件失败 / create output failed: {}", e))?;
	for i in 0..n_chunks {
		let part = cache.join(format!("part{}", i));
		let mut f = std::fs::File::open(&part)
			.map_err(|e| format!("打开 part{} 失败 / open failed: {}", i, e))?;
		std::io::copy(&mut f, &mut out)
			.map_err(|e| format!("拼接 part{} 失败 / copy failed: {}", i, e))?;
	}
	out.flush()
		.map_err(|e| format!("flush 失败 / flush failed: {}", e))?;
	let size = std::fs::metadata(dest).map(|m| m.len()).unwrap_or(0);
	if size != total {
		return Err(format!(
			"拼接结果大小不符：{} != {} / size mismatch: {} != {}",
			size, total, size, total
		));
	}
	Ok(())
}
