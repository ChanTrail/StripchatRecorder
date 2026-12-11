//! HLS 主播放列表解析与编码能力判定 / HLS master-playlist parsing and codec detection
//!
//! 从 master playlist 收集 Mouflon PSCH 参数对、按分辨率偏好选择变体流，
//! 并判断变体是否声明指定编码族。
//! Collects Mouflon PSCH parameter pairs from a master playlist, chooses a variant
//! by resolution preference, and detects whether variants declare a requested codec family.

/// 从主播放列表（master playlist）文本中按配置选择变体流 URL，
/// 以及所有 Mouflon PSCH 参数对。
///
/// - `preferred_resolution == 0`：按带宽选最高画质（原有行为）。
/// - `preferred_resolution > 0`：选最接近目标高度的流；`prefers_higher` 控制
///   目标不可用时优先向上还是向下回退。
///
/// Parse the variant stream URL from a master playlist using the configured resolution
/// preference, along with all Mouflon PSCH parameter pairs.
///
/// - `preferred_resolution == 0`: pick highest bandwidth (original behaviour).
/// - `preferred_resolution > 0`: pick the stream closest to the target height;
///   `prefers_higher` controls fallback direction when the exact target is unavailable.
pub fn parse_master_playlist(
	playlist: &str,
	preferred_resolution: u32,
	prefers_higher: bool,
) -> Option<(String, Vec<(String, String)>)> {
	struct Variant {
		url: String,
		bandwidth: u64,
		height: Option<u32>,
	}

	// 先把 \r\n 统一成 \n，再按 \n 分割
	let normalized = playlist.replace("\r\n", "\n").replace('\r', "\n");
	let lines: Vec<&str> = normalized.split('\n').map(|l| l.trim()).collect();

	// 收集所有 Mouflon PSCH 参数对 (psch, pkey)
	let mut mouflon_pairs: Vec<(String, String)> = Vec::new();
	for &line in &lines {
		if let Some(rest) = line.strip_prefix("#EXT-X-MOUFLON:PSCH:")
			&& let Some((scheme, key)) = rest.split_once(':')
		{
			mouflon_pairs.push((scheme.to_string(), key.to_string()));
		}
	}

	// 解析所有变体流
	let mut variants: Vec<Variant> = Vec::new();
	let mut pending: Option<(u64, Option<u32>)> = None;

	for &line in &lines {
		if let Some(attrs) = line.strip_prefix("#EXT-X-STREAM-INF:") {
			let bandwidth = attrs
				.split(',')
				.find_map(|seg| seg.trim().strip_prefix("BANDWIDTH="))
				.and_then(|v| v.parse::<u64>().ok())
				.unwrap_or(0);
			let height = attrs
				.split(',')
				.find_map(|seg| seg.trim().strip_prefix("RESOLUTION="))
				.and_then(|v| v.split_once('x'))
				.and_then(|(w, h)| Some((w.parse::<u32>().ok()?, h.parse::<u32>().ok()?)))
				.map(|(w, h)| w.min(h));
			pending = Some((bandwidth, height));
		} else if !line.is_empty() && !line.starts_with('#') {
			if let Some((bandwidth, height)) = pending.take() {
				variants.push(Variant {
					url: line.to_string(),
					bandwidth,
					height,
				});
			}
		} else {
			pending = None;
		}
	}

	let selected = if preferred_resolution == 0 {
		variants.iter().max_by_key(|v| v.bandwidth)
	} else {
		let at_or_below = || {
			variants
				.iter()
				.filter(|v| v.height.is_some_and(|h| h <= preferred_resolution))
				.max_by_key(|v| (v.height.unwrap_or(0), v.bandwidth))
		};
		let at_or_above = || {
			variants
				.iter()
				.filter(|v| v.height.is_some_and(|h| h >= preferred_resolution))
				.min_by(|a, b| {
					a.height
						.cmp(&b.height)
						.then_with(|| b.bandwidth.cmp(&a.bandwidth))
				})
		};

		let chosen = if prefers_higher {
			at_or_above().or_else(at_or_below)
		} else {
			at_or_below().or_else(at_or_above)
		};

		// 若所有流均缺少 RESOLUTION 属性，退回到带宽最高的流
		// If no stream has a RESOLUTION attribute, fall back to highest bandwidth
		chosen.or_else(|| variants.iter().max_by_key(|v| v.bandwidth))
	};

	selected.map(|v| (v.url.clone(), mouflon_pairs))
}

/// 判断 master playlist 是否提供指定编码的变体流——逐个读取 `#EXT-X-STREAM-INF`
/// 的 `CODECS` 属性，与编码族的 RFC 6381 前缀比对：
/// `AV1`→`av01`、`H265`→`hvc1`/`hev1`、`h264`→`avc1`/`avc2`/`avc3`。
///
/// 返回 `false` 的唯一情形是 playlist 里至少一个变体声明了 CODECS 且没有任何
/// 变体声明该编码族——即确定服务端没给所求编码。playlist 完全没有 CODECS
/// 声明（旧格式）时无法判断，返回 `true` 以免误回退。
///
/// Whether a master playlist offers variants of the requested codec — reads the
/// `CODECS` attribute of every `#EXT-X-STREAM-INF` and matches codec-family
/// RFC 6381 prefixes: `AV1`→`av01`, `H265`→`hvc1`/`hev1`,
/// `h264`→`avc1`/`avc2`/`avc3`.
///
/// Returns `false` only when at least one variant declares CODECS and none
/// declares the requested family — i.e. the server positively did not honor
/// the codec. A playlist with no CODECS declarations at all (legacy format)
/// cannot be verified and returns `true` to avoid a false fallback.
pub fn master_playlist_offers_codec(playlist: &str, codec: &str) -> bool {
	let prefixes: &[&str] = if codec.eq_ignore_ascii_case("AV1") {
		&["av01"]
	} else if codec.eq_ignore_ascii_case("H265") {
		&["hvc1", "hev1"]
	} else {
		&["avc1", "avc2", "avc3"]
	};

	let mut declared_any = false;
	let normalized = playlist.replace("\r\n", "\n").replace('\r', "\n");
	for line in normalized.split('\n').map(str::trim) {
		let Some(attrs) = line.strip_prefix("#EXT-X-STREAM-INF:") else {
			continue;
		};
		// CODECS 属性值本身含逗号（视频+音频 token），不能按逗号切属性串；
		// 定位 `CODECS="` 后取到下一个引号为止 / The CODECS value itself
		// contains commas (video + audio tokens), so the attribute string
		// cannot be split on commas — locate `CODECS="` and take up to the
		// next quote
		let Some(codecs_attr) = attrs
			.find("CODECS=\"")
			.and_then(|start| attrs[start + "CODECS=\"".len()..].split('"').next())
		else {
			continue;
		};
		declared_any = true;
		if codecs_attr
			.split(',')
			.map(str::trim)
			.any(|tok| prefixes.iter().any(|p| tok.starts_with(p)))
		{
			return true;
		}
	}
	!declared_any
}

#[cfg(test)]
mod tests {
	use super::master_playlist_offers_codec;

	fn master(codecs: &str) -> String {
		format!(
			"#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-STREAM-INF:BANDWIDTH=3000000,RESOLUTION=1280x720,CODECS=\"{}\"\n\
             https://cdn.example/v.m3u8\n",
			codecs
		)
	}

	/// CODECS 前缀匹配与回退判定 / CODECS prefix matching and the fallback verdict
	#[test]
	fn codec_offer_detection() {
		// 视频+音频双 token（CODECS 值内含逗号，必须整体取值）/ video+audio
		// tokens — the CODECS value contains commas and must be read whole
		assert!(master_playlist_offers_codec(
			&master("av01.0.08M.08,mp4a.40.2"),
			"AV1"
		));
		assert!(master_playlist_offers_codec(
			&master("hvc1.1.6.L120.90,mp4a.40.2"),
			"H265"
		));
		assert!(master_playlist_offers_codec(
			&master("avc1.640028,mp4a.40.2"),
			"h264"
		));
		// 编码族不匹配 → false（触发向下回退）/ family mismatch → false
		// (triggers the downward fallback)
		assert!(!master_playlist_offers_codec(
			&master("avc1.640028,mp4a.40.2"),
			"AV1"
		));
		assert!(!master_playlist_offers_codec(
			&master("av01.0.08M.08,mp4a.40.2"),
			"h264"
		));
		// 无 CODECS 声明 → 无法判断，接受 / no CODECS declaration →
		// unverifiable, accept
		let legacy = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=3000000\nhttps://cdn.example/v.m3u8\n";
		assert!(master_playlist_offers_codec(legacy, "AV1"));
		// 仅音频 token 不算命中 / an audio-only token doesn't count
		assert!(!master_playlist_offers_codec(&master("mp4a.40.2"), "h264"));
	}
}
