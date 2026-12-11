//! HLS 媒体播放列表解析 / HLS media-playlist parsing
//!
//! 解析分片 URL、序号、EXTINF 时长与 EXT-X-MAP init URL，并在存在 Mouflon 密钥时
//! 解密分片 URL。
//! Parses segment URLs, sequences, EXTINF durations and EXT-X-MAP init URLs, decrypting
//! segment URLs when Mouflon key material is available.

use super::crypto::{decrypt_segment_url, extract_sequence};
use super::keys::MouflonKeys;
use crate::core::error::Result;

/// HLS 分片信息 / HLS segment information
#[derive(Debug, Clone)]
pub struct HlsSegment {
	/// 分片的完整 URL（已解密）/ Full segment URL (decrypted)
	pub url: String,
	/// 分片序号（用于去重）/ Segment sequence number (for deduplication)
	pub sequence: u32,
	/// 分片时长（秒，来自 #EXTINF 标签，未知时为 0）/ Segment duration in seconds (from #EXTINF tag, 0 if unknown)
	pub duration_secs: f64,
	/// 该分片对应的 fMP4 初始化段 URL（来自 EXT-X-MAP 标签，None 表示与上一分片相同）。
	/// 每个 segment 精确携带自身对应的 init URL，使录制器能在分片粒度上精确切换 init，
	/// 避免 mid-stream init 变更被遗漏。
	///
	/// The fMP4 init segment URL for this segment (from the EXT-X-MAP tag; None means
	/// same as the previous segment). Each segment carries its own init URL so the
	/// recorder can switch init at exact segment boundaries, preventing mid-stream
	/// init changes from being missed.
	pub init_url: Option<String>,
}

/// 解析 HLS m3u8 播放列表，返回分片列表。每个分片在 `init_url` 字段中携带
/// 自己对应的 fMP4 初始化段 URL（仅在该分片处发生 EXT-X-MAP 变更时才为 Some；
/// None 表示沿用前一分片的 init segment）。
///
/// Parse an HLS m3u8 playlist and return the segment list. Each segment carries the
/// fMP4 init segment URL in its `init_url` field — only set to Some when an EXT-X-MAP
/// change occurs at that segment boundary; None means the previous init segment
/// continues to apply.
///
/// # 参数 / Parameters
/// - `playlist`: m3u8 文本内容 / m3u8 text content
/// - `url_prefix`: 用于将相对路径转为绝对 URL 的前缀 / Prefix for converting relative paths to absolute URLs
/// - `mouflon_keys`: Mouflon 解密密钥（pdkey 与 keystream，按 pkey 索引）/ Mouflon decryption keys (pdkeys and keystreams, indexed by pkey)
pub fn parse_playlist(
	playlist: &str,
	url_prefix: &str,
	mouflon_keys: &MouflonKeys,
) -> Result<Vec<HlsSegment>> {
	let mut segments = Vec::new();
	// 解析过程中追踪的"当前" EXT-X-MAP URL（按行推进，在 segment 入列时快照）
	// Current EXT-X-MAP URL tracked during parsing (advanced per line, snapshotted at segment push)
	let mut current_init_url: Option<String> = None;
	// 上一个推入 segments 的分片所用的 init URL（用于判断是否发生了变更）
	// The init URL used by the last pushed segment (for change detection)
	let mut last_pushed_init_url: Option<String> = None;
	// 当前 pkey 对应的密钥流（没有该 pkey 的密钥时为 None）
	// Key stream for the current pkey (None when there is no key for it)
	let mut current_key_stream: Option<Vec<u8>> = None;
	let mut pending_duration: f64 = 0.0;

	let lines: Vec<&str> = playlist.lines().collect();

	for (i, line) in lines.iter().enumerate() {
		// 解析 Mouflon 加密标签，获取当前 pkey 对应的解密密钥
		// Parse Mouflon encryption tag to get the decryption key for the current pkey
		if line.contains("#EXT-X-MOUFLON:PSCH") {
			let parts: Vec<&str> = line.split(':').collect();
			if parts.len() >= 4 {
				let pkey = parts[3];
				current_key_stream = mouflon_keys.key_stream(pkey);
			}
		}

		// 解析 EXTINF 时长（格式：#EXTINF:6.00000,）
		// Parse EXTINF duration (format: #EXTINF:6.00000,)
		if let Some(rest) = line.strip_prefix("#EXTINF:") {
			pending_duration = rest
				.split(',')
				.next()
				.and_then(|v| v.parse::<f64>().ok())
				.unwrap_or(0.0);
		}

		// 解析 fMP4 初始化段 URL（EXT-X-MAP）——按行推进，后续 segment 沿用直到下次变更
		// Parse fMP4 init segment URL (EXT-X-MAP) — advanced per-line; segments inherit
		// the current value until the next EXT-X-MAP tag overrides it.
		if line.contains("EXT-X-MAP:URI")
			&& let Some(start) = line.find('"')
			&& let Some(end) = line[start + 1..].find('"')
		{
			let header_path = &line[start + 1..start + 1 + end];
			current_init_url = Some(if header_path.starts_with("http") {
				header_path.to_string()
			} else {
				format!("{}/{}", url_prefix, header_path)
			});
		}

		if line.is_empty() || line.starts_with('#') {
			continue;
		}

		// 检查前一行是否为 Mouflon URI 标签（加密分片的实际 URL 在标签中）
		// Check if the previous line is a Mouflon URI tag (actual URL for encrypted segments is in the tag)
		let mouflon_uri_line = if i > 0 && lines[i - 1].starts_with("#EXT-X-MOUFLON:URI:") {
			Some(lines[i - 1])
		} else {
			None
		};

		let url = if let Some(mouflon_line) = mouflon_uri_line {
			let raw_url = mouflon_line.trim_start_matches("#EXT-X-MOUFLON:URI:");
			let encoded_url = if raw_url.starts_with("https://") {
				raw_url.to_string()
			} else if raw_url.starts_with("//") {
				format!("https:{}", raw_url)
			} else {
				format!("https://{}", raw_url)
			};

			// 若有解密密钥则解密 URL，否则直接使用
			// Decrypt URL if key is available, otherwise use as-is
			if let Some(ref key_stream) = current_key_stream {
				decrypt_segment_url(&encoded_url, key_stream).unwrap_or(encoded_url)
			} else {
				encoded_url
			}
		} else if line.starts_with("http") {
			line.to_string()
		} else {
			format!("{}/{}", url_prefix, line)
		};

		let sequence = extract_sequence(&url).unwrap_or(segments.len() as u32);

		// 仅在 init URL 发生变更时才填充 Some，否则为 None（沿用缓存，不重复下载）
		// Only set Some when the init URL has changed; None means reuse the cached init.
		let init_url_changed = current_init_url != last_pushed_init_url;
		let seg_init_url = if init_url_changed {
			last_pushed_init_url.clone_from(&current_init_url);
			current_init_url.clone()
		} else {
			None
		};

		segments.push(HlsSegment {
			url,
			sequence,
			duration_secs: pending_duration,
			init_url: seg_init_url,
		});
		pending_duration = 0.0;
	}

	Ok(segments)
}
