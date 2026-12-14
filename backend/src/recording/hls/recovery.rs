//! Mouflon 未知 keystream 的已知明文恢复 / Known-plaintext recovery of unknown Mouflon keystreams
//!
//! Mouflon v2 的 token 是「明文 XOR 循环密钥流」后再反转 Base64。同一分片换用已知
//! pkey 拉取清单时，已知 pdkey 可以还原该分片的明文；把明文与未知 pkey 清单中的
//! 同序号密文再次异或，就能恢复未知密钥流的前缀。
//!
//! A Mouflon v2 token is "plaintext XOR cycled key stream", then reversed Base64.
//! Fetching the same segment playlist with a known pkey lets the known pdkey reveal
//! that segment's plaintext; XOR-ing that plaintext with the same-sequence ciphertext
//! from the unknown-pkey playlist recovers a prefix of the unknown key stream.

use super::crypto::{decode_encrypted_token, encrypted_url_parts, xor_key_stream};
use super::keys::MIN_KEYSTREAM_BYTES;
use crate::core::error::{AppError, Result};
use std::collections::{HashMap, HashSet};

/// 一次已知明文恢复的结果 / Result of one known-plaintext recovery
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MouflonKpaMatch {
	/// 恢复出的未知 keystream 前缀 / Recovered unknown keystream prefix
	pub keystream: Vec<u8>,
	/// 用于恢复的分片序号 / Segment sequence used for the recovery
	pub sequence: String,
}

/// 按出现顺序提取媒体清单中声明过的全部 Mouflon pkey（去重）。
/// Extract all Mouflon pkeys declared by a media playlist, deduplicated in order
/// of appearance.
///
/// Params：
/// - `playlist` (`&str`)：HLS 媒体清单文本 / HLS media playlist text
pub fn mouflon_playlist_pkeys(playlist: &str) -> Vec<String> {
	let mut out = Vec::new();
	for line in playlist.lines().map(str::trim) {
		if let Some(rest) = line.strip_prefix("#EXT-X-MOUFLON:PSCH:")
			&& let Some((scheme, pkey)) = rest.split_once(':')
			&& scheme == "v2"
			&& !pkey.is_empty()
			&& !out.iter().any(|existing| existing == pkey)
		{
			out.push(pkey.to_string());
		}
	}
	out
}

/// 把媒体清单中的加密 token 按 `(pkey, 序号)` 分组，值是反转 Base64 解码后的密文。
/// Group encrypted tokens in a media playlist by `(pkey, sequence)`; values are
/// the ciphertext bytes obtained after the reversed-Base64 decode.
///
/// Params：
/// - `playlist` (`&str`)：HLS 媒体清单文本 / HLS media playlist text
fn encrypted_tokens_by_pkey(playlist: &str) -> HashMap<String, HashMap<String, Vec<u8>>> {
	let mut out: HashMap<String, HashMap<String, Vec<u8>>> = HashMap::new();
	let mut current_pkey: Option<String> = None;

	for line in playlist.lines().map(str::trim) {
		if let Some(rest) = line.strip_prefix("#EXT-X-MOUFLON:PSCH:") {
			current_pkey = rest
				.split_once(':')
				.filter(|(scheme, pkey)| *scheme == "v2" && !pkey.is_empty())
				.map(|(_, pkey)| pkey.to_string());
			continue;
		}

		let Some(uri) = line.strip_prefix("#EXT-X-MOUFLON:URI:") else {
			continue;
		};
		let Some(pkey) = current_pkey.as_deref() else {
			continue;
		};
		let Some((token, sequence)) = encrypted_url_parts(uri) else {
			continue;
		};
		if let Ok(ciphertext) = decode_encrypted_token(token) {
			out.entry(pkey.to_string())
				.or_default()
				.insert(sequence.to_string(), ciphertext);
		}
	}

	out
}

/// 对同一分片序号的已知明文与未知密文执行已知明文攻击（KPA），恢复未知 pkey
/// 的 keystream 前缀。
///
/// 选择策略：优先使用可重叠长度最长的共享分片；候选 keystream 还会被拿去重加密
/// 所有可比较的共享分片前缀，只有全部一致才接受，避免把对齐错误当成密钥。
///
/// Run a known-plaintext attack (KPA) against the unknown ciphertext and the
/// known plaintext of the same segment sequence to recover a key-stream prefix
/// for an unknown pkey.
///
/// Selection strategy: prefer the shared segment with the longest comparable
/// overlap; the candidate key stream is also used to re-encrypt every comparable
/// shared-segment prefix and is accepted only when all of them match, preventing
/// a misaligned pair from being mistaken for a key.
///
/// Params：
/// - `target_playlist` (`&str`)：未知 pkey 的 HLS 媒体清单 / Media playlist for the unknown pkey
/// - `known_playlist` (`&str`)：已知 pkey 的同一变体媒体清单 / Media playlist of the same variant for the known pkey
/// - `target_pkey` (`&str`)：需要恢复 keystream 的未知 pkey / Unknown pkey whose key stream is needed
/// - `known_pkey` (`&str`)：拥有已知明文 pdkey 的参照 pkey / Reference pkey with a known plaintext pdkey
/// - `known_key_stream` (`&[u8]`)：已知 pdkey 派生的密钥流（通常 `SHA-256(pdkey)`）/
///   Key stream derived from the known pdkey (normally `SHA-256(pdkey)`)
pub fn recover_keystream_from_playlists(
	target_playlist: &str,
	known_playlist: &str,
	target_pkey: &str,
	known_pkey: &str,
	known_key_stream: &[u8],
) -> Result<MouflonKpaMatch> {
	if known_key_stream.len() < MIN_KEYSTREAM_BYTES {
		return Err(AppError::Other(format!(
			"KPA requires a known key stream of at least {} bytes, got {}",
			MIN_KEYSTREAM_BYTES,
			known_key_stream.len()
		)));
	}

	let target_tokens = encrypted_tokens_by_pkey(target_playlist)
		.remove(target_pkey)
		.unwrap_or_default();
	let known_tokens = encrypted_tokens_by_pkey(known_playlist)
		.remove(known_pkey)
		.unwrap_or_default();
	if target_tokens.is_empty() || known_tokens.is_empty() {
		return Err(AppError::Other(format!(
			"KPA failed: no ciphertext for pkey {} / {}",
			target_pkey, known_pkey
		)));
	}

	let target_seqs: HashSet<_> = target_tokens.keys().collect();
	let known_seqs: HashSet<_> = known_tokens.keys().collect();
	let mut shared: Vec<String> = target_seqs
		.intersection(&known_seqs)
		.map(|s| (*s).clone())
		.collect();
	if shared.len() < 2 {
		// 单一序号只能在“已知明文正确”这一假设下恢复；要求至少两条一致样本，
		// 避免错误参照 pdkey 碰巧解出可打印文本后被误存。
		// A single sequence only works under the assumption that the known plaintext
		// is correct; require at least two consistent samples so a wrong reference
		// pdkey cannot be persisted merely because it happened to decode as text.
		return Err(AppError::Other(
			"KPA failed: fewer than two shared sequence numbers".to_string(),
		));
	}

	// 优先选择明文/密文重叠最长的条目，恢复出的 keystream 前缀尽量长。
	// Prefer the entry with the longest plaintext/ciphertext overlap so the
	// recovered keystream prefix is as long as possible.
	shared.sort_by(|left, right| {
		let left_len = target_tokens[left].len().min(known_tokens[left].len());
		let right_len = target_tokens[right].len().min(known_tokens[right].len());
		right_len.cmp(&left_len).then_with(|| left.cmp(right))
	});

	for sequence in &shared {
		let target_raw = &target_tokens[sequence];
		let known_raw = &known_tokens[sequence];
		let known_plain = xor_key_stream(known_raw, known_key_stream);
		if !known_plain.iter().all(|byte| (b' '..=b'~').contains(byte)) {
			continue;
		}

		let overlap = target_raw.len().min(known_plain.len());
		if overlap < MIN_KEYSTREAM_BYTES {
			continue;
		}
		// 已知 pdkey 的真实密钥流周期就是 `known_key_stream.len()`；重叠超过
		// 该长度时只保存一个周期，否则把多周期样本整段存下会让后续解密按错误
		// 周期循环。短于该长度时只能得到前缀，这与既有 keystream 前缀语义一致。
		// The real key-stream period of a known pdkey is `known_key_stream.len()`;
		// when the overlap exceeds that length, store one period only—persisting
		// the whole multi-period sample would make later decryption cycle at the
		// wrong period. Shorter overlaps yield a prefix, matching the existing
		// keystream-prefix semantics.
		let recover_len = overlap.min(known_key_stream.len());
		let candidate = xor_key_stream(&target_raw[..recover_len], &known_plain[..recover_len]);

		// 用候选 keystream 重加密全部共享分片的可比前缀，全部一致才算恢复成功。
		// Re-encrypt every comparable shared-segment prefix with the candidate
		// keystream; recovery succeeds only when all of them match.
		let mut compared = 0usize;
		let mut all_match = true;
		for other_seq in &shared {
			let other_target = &target_tokens[other_seq];
			let other_known = &known_tokens[other_seq];
			let other_plain = xor_key_stream(other_known, known_key_stream);
			let common = other_target
				.len()
				.min(other_plain.len())
				.min(candidate.len());
			if common == 0 {
				continue;
			}
			compared += 1;
			let reencrypted = xor_key_stream(&other_plain[..common], &candidate[..common]);
			if reencrypted != other_target[..common] {
				all_match = false;
				break;
			}
		}
		if all_match && compared > 0 {
			return Ok(MouflonKpaMatch {
				keystream: candidate,
				sequence: sequence.clone(),
			});
		}
	}

	Err(AppError::Other(
		"KPA failed: no shared sequence produced a consistent keystream".to_string(),
	))
}
