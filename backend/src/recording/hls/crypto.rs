//! Mouflon 分片 URL 解密内部实现 / Mouflon segment-URL decryption internals
//!
//! 仅供播放列表解析器使用：从加密 URL 提取 token 与序号、反转并 Base64 解码 token、
//! 按密钥流循环 XOR 后替换回 URL。
//! Internal to the playlist parser: extracts the token and sequence from an encrypted
//! URL, reverses and Base64-decodes the token, XORs it with the cycled key stream and
//! substitutes it back into the URL.

use crate::core::error::{AppError, Result};
use base64::{Engine, engine::general_purpose::STANDARD};
use regex::Regex;
use std::sync::LazyLock;

/// 用于从加密 URL 中提取加密字符串和序号的正则表达式。
/// Regex for extracting the encrypted string and sequence number from an encrypted URL.
static SEGMENT_REGEX: LazyLock<Regex> =
	LazyLock::new(|| Regex::new(r"_([^_]+)_(\d+(?:_part\d+)?)\.mp4(?:[?#].*)?").unwrap());

/// 从加密分片 URL 中提取加密 token 与序号。返回值顺序为 `(token, sequence)`；
/// 不是 Mouflon v2 加密 URL 时返回 `None`。
/// Extract the encrypted token and sequence from an encrypted segment URL. The
/// return order is `(token, sequence)`; `None` means this is not a Mouflon v2
/// encrypted URL.
///
/// Params：
/// - `encoded_url` (`&str`)：待解析的加密分片 URL / Encrypted segment URL to parse
pub(crate) fn encrypted_url_parts(encoded_url: &str) -> Option<(&str, &str)> {
	let captures = SEGMENT_REGEX.captures(encoded_url)?;
	Some((captures.get(1)?.as_str(), captures.get(2)?.as_str()))
}

/// 按 Mouflon v2 编码规则解码加密 token：先反转字符串，再补齐 Base64 填充并解码。
/// Decode an encrypted token with the Mouflon v2 rules: reverse the string, then
/// pad and Base64-decode it.
///
/// Params：
/// - `encrypted_str` (`&str`)：URL 中的加密 token / Encrypted token from the URL
pub(crate) fn decode_encrypted_token(encrypted_str: &str) -> Result<Vec<u8>> {
	// 反转字符串并补齐 Base64 填充 / Reverse string and pad for Base64
	let mut reversed: String = encrypted_str.chars().rev().collect();
	while !reversed.len().is_multiple_of(4) {
		reversed.push('=');
	}
	STANDARD
		.decode(&reversed)
		.map_err(|e| AppError::Other(format!("Base64 decode error: {}", e)))
}

/// 用按位置循环的密钥流对字节串执行 XOR。
/// XOR a byte string with a key stream cycled by position.
///
/// Params：
/// - `bytes` (`&[u8]`)：待处理的密文/明文字节 / Ciphertext/plaintext bytes to process
/// - `key_stream` (`&[u8]`)：用于 XOR 的密钥流 / Key stream used for XOR
pub(crate) fn xor_key_stream(bytes: &[u8], key_stream: &[u8]) -> Vec<u8> {
	bytes
		.iter()
		.enumerate()
		.map(|(i, b)| b ^ key_stream[i % key_stream.len()])
		.collect()
}

/// 使用密钥流对 Mouflon 加密的分片 URL 进行 XOR 解密。
/// Decrypt a Mouflon-encrypted segment URL by XOR-ing with a key stream.
///
/// 解密流程：提取加密字符串 → Base64 解码（反转后补齐）→ 与密钥流按位置循环异或 → 替换回 URL。
/// 密钥流来自 `SHA-256(pdkey)` 或直接给定的 keystream（见 [`MouflonKeys::key_stream`]）。
/// 解出的内容不是合法 UTF-8 时返回错误（密钥不对或 keystream 太短），而不是得到一个乱码 URL。
///
/// Decryption flow: extract encrypted string → Base64 decode (reversed + padded) → XOR with the
/// key stream, cycled by position → replace in URL. The key stream comes from `SHA-256(pdkey)` or
/// a directly given keystream (see [`MouflonKeys::key_stream`]). Returns an error when the
/// result is not valid UTF-8 (wrong key or too-short keystream) instead of producing a garbled URL.
///
/// Params：
/// - `encoded_url` (`&str`)：待解密的加密分片 URL / Encrypted segment URL to decrypt
/// - `key_stream` (`&[u8]`)：解密使用的密钥流 / Key stream used for decryption
pub(super) fn decrypt_segment_url(encoded_url: &str, key_stream: &[u8]) -> Result<String> {
	if key_stream.is_empty() {
		return Err(AppError::Other("Empty Mouflon key stream".to_string()));
	}

	let (encrypted_str, _) = encrypted_url_parts(encoded_url)
		.ok_or_else(|| AppError::Other("Cannot parse encrypted URL".to_string()))?;
	let encrypted_bytes = decode_encrypted_token(encrypted_str)?;
	let decrypted = xor_key_stream(&encrypted_bytes, key_stream);
	let decrypted_str = String::from_utf8(decrypted)
		.map_err(|_| AppError::Other("Decrypted Mouflon token is not valid UTF-8".to_string()))?;
	Ok(encoded_url.replace(encrypted_str, &decrypted_str))
}

/// 从分片 URL 的文件名中提取序号（最后一个 `_` 后、`.` 前的数字）。
/// Extract the sequence number from a segment URL's filename (number after the last `_`, before `.`).
pub(super) fn extract_sequence(url: &str) -> Option<u32> {
	let filename = url.split('/').next_back()?;
	let parts: Vec<&str> = filename.split('_').collect();
	let last = parts.last()?;
	let num_str = last.split('.').next()?;
	num_str.parse().ok()
}
