//! Mouflon 密钥材料模型 / Mouflon key-material model
//!
//! 提供 keystream 十六进制编解码、最小长度约束，以及按 pkey 索引的 pdkey/keystream
//! 容器与密钥流选择逻辑。
//! Provides keystream hex encoding/decoding, the minimum-length constraint, and the
//! pkey-indexed pdkey/keystream container with key-stream selection logic.

use sha2::{Digest, Sha256};
use std::collections::HashMap;

/// keystream 的最短字节数。解密时按位置循环使用密钥流，短于加密串的 keystream 会解出乱码，
/// 参考脚本 `mouflon_download.py` 同样要求至少 16 字节才足以覆盖分片文件名里的加密串。
///
/// Minimum keystream length in bytes. Decryption cycles the key stream by position, so a
/// keystream shorter than the encrypted token decrypts to garbage; the reference script
/// `mouflon_download.py` likewise requires at least 16 bytes to cover the token in a segment name.
pub const MIN_KEYSTREAM_BYTES: usize = 16;

/// 把 keystream 的十六进制文本（如 `b8a651203a2caeca73eca302e161e30e`）解析为字节，
/// 首尾空白会被忽略；不是合法十六进制、长度为奇数或短于 [`MIN_KEYSTREAM_BYTES`] 时返回原因。
///
/// Parse a keystream's hexadecimal text (e.g. `b8a651203a2caeca73eca302e161e30e`) into bytes,
/// ignoring surrounding whitespace; returns the reason when it is not valid hex, has an odd
/// length, or is shorter than [`MIN_KEYSTREAM_BYTES`].
pub fn parse_keystream_hex(text: &str) -> std::result::Result<Vec<u8>, String> {
	let text = text.trim();
	if !text.len().is_multiple_of(2) {
		return Err("hex length must be even".to_string());
	}
	let mut bytes = Vec::with_capacity(text.len() / 2);
	for pair in text.as_bytes().chunks(2) {
		let pair = std::str::from_utf8(pair).map_err(|_| "not valid hex".to_string())?;
		bytes.push(u8::from_str_radix(pair, 16).map_err(|_| "not valid hex".to_string())?);
	}
	if bytes.len() < MIN_KEYSTREAM_BYTES {
		return Err(format!(
			"keystream must be at least {} bytes, got {}",
			MIN_KEYSTREAM_BYTES,
			bytes.len()
		));
	}
	Ok(bytes)
}

/// 把 keystream 字节编码为小写十六进制文本（[`parse_keystream_hex`] 的逆操作）。
/// Encode keystream bytes as lowercase hexadecimal text (the inverse of [`parse_keystream_hex`]).
pub fn encode_keystream_hex(bytes: &[u8]) -> String {
	bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

/// 从已知明文 pdkey 派生完整 Mouflon keystream（`SHA-256(pdkey)`，32 字节）。
/// 空 pdkey 没有可用密钥材料，返回 `None`——这同时避免把空字符串当成合法密钥。
///
/// Derive the complete Mouflon keystream from a known plaintext pdkey
/// (`SHA-256(pdkey)`, 32 bytes). An empty pdkey has no usable key material and
/// returns `None` — this also prevents an empty string from acting as a key.
///
/// Params：
/// - `pdkey` (`&str`)：已知明文 pdkey / Known plaintext pdkey
pub fn derive_keystream_from_pdkey(pdkey: &str) -> Option<Vec<u8>> {
	let pdkey = pdkey.trim();
	(!pdkey.is_empty()).then(|| Sha256::digest(pdkey.as_bytes()).to_vec())
}

/// 解密 Mouflon 加密分片 URL 所需的全部密钥材料，按 pkey 索引。
///
/// 一个 pkey 可以有两种形式的密钥，解密时取其一：
/// - `pdkey`：解密密钥本身，密钥流为 `SHA-256(pdkey)`（32 字节，完整）；
/// - `keystream`：已经算好的密钥流（如同步服务从已知明文恢复出来的），无需知道 pdkey。
///
/// 两者都有时优先用 pdkey：恢复出来的 keystream 可能只是前缀。
///
/// All the key material needed to decrypt Mouflon-encrypted segment URLs, indexed by pkey.
///
/// A pkey may carry either form of key; decryption uses one of them:
/// - `pdkey`: the decryption key itself, whose key stream is `SHA-256(pdkey)` (32 bytes, complete);
/// - `keystream`: an already-computed key stream (e.g. recovered by the sync service from known
///   plaintext), usable without knowing the pdkey.
///
/// When both exist the pdkey wins, since a recovered keystream may be only a prefix.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MouflonKeys {
	/// pkey -> pdkey
	pub pdkeys: HashMap<String, String>,
	/// pkey -> keystream 字节 / pkey -> keystream bytes
	pub keystreams: HashMap<String, Vec<u8>>,
}

impl MouflonKeys {
	/// 该 pkey 是否有可用的密钥材料（非空 pdkey 或 keystream）。
	/// Whether this pkey has usable key material (a non-empty pdkey or a keystream).
	///
	/// Params：
	/// - `pkey` (`&str`)：要检查的 pkey / pkey to inspect
	pub fn contains(&self, pkey: &str) -> bool {
		self.pdkeys
			.get(pkey)
			.is_some_and(|pdkey| !pdkey.trim().is_empty())
			|| self.keystreams.get(pkey).is_some_and(|ks| !ks.is_empty())
	}

	/// 该 pkey 用于解密的密钥流：有非空 pdkey 时为 `SHA-256(pdkey)`，否则为 keystream；
	/// 都没有返回 `None`。
	/// The key stream used to decrypt for this pkey: `SHA-256(pdkey)` when a non-empty
	/// pdkey exists, otherwise the keystream; `None` when neither exists.
	///
	/// Params：
	/// - `pkey` (`&str`)：要取密钥流的 pkey / pkey whose key stream is needed
	pub fn key_stream(&self, pkey: &str) -> Option<Vec<u8>> {
		if let Some(keystream) = self
			.pdkeys
			.get(pkey)
			.and_then(|pdkey| derive_keystream_from_pdkey(pdkey))
		{
			return Some(keystream);
		}
		self.keystreams
			.get(pkey)
			.filter(|ks| !ks.is_empty())
			.cloned()
	}
}
