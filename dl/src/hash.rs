//! sha256 校验：流式哈希与校验文件格式解析。
//! sha256 verification: streaming hashing and checksum-file parsing.

use std::io::Read;
use std::path::Path;

use sha2::Digest;

/// 计算文件的 sha256（64KB 流式读取，返回小写十六进制）。
/// Compute a file's sha256 (64KB streaming reads, lowercase hex output).
///
/// Params：
/// - `path` (`&Path`)：文件路径 / File path
pub(crate) fn hash_file(path: &Path) -> Result<String, String> {
	let mut f =
		std::fs::File::open(path).map_err(|e| format!("打开文件失败 / open failed: {}", e))?;
	let mut hasher = sha2::Sha256::new();
	let mut buf = vec![0u8; 64 * 1024];
	loop {
		match f.read(&mut buf) {
			Ok(0) => break,
			Ok(n) => hasher.update(&buf[..n]),
			Err(e) => return Err(format!("读取文件失败 / read failed: {}", e)),
		}
	}
	// sha2 0.11 的输出类型不再实现 LowerHex——手工逐字节编码 /
	// sha2 0.11's output type no longer implements LowerHex — encode byte
	// by byte manually
	Ok(hasher
		.finalize()
		.iter()
		.map(|b| format!("{:02x}", b))
		.collect())
}

/// 解析标准 sha256 校验文件（`<hex64>  <filename>` 格式，取首个空白分隔
/// 令牌）。/ Parse a standard sha256 checksum file (`<hex64>  <filename>`
/// format — the first whitespace-separated token).
///
/// Params：
/// - `content` (`&str`)：校验文件内容 / Checksum file content
///
/// 返回：小写哈希；格式非法为 None / Lowercase hash, or None when malformed
pub fn parse_sha256_file(content: &str) -> Option<String> {
	let token = content.split_whitespace().next()?;
	if token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit()) {
		Some(token.to_ascii_lowercase())
	} else {
		None
	}
}
