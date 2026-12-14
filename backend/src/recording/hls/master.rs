//! HLS 主播放列表解析与编码能力判定 / HLS master-playlist parsing and codec detection
//!
//! 从 master playlist 收集 Mouflon PSCH 参数对、按画质偏好（`NAME`/`RESOLUTION`）
//! 选择变体流，并判断变体是否声明指定编码族。
//! Collects Mouflon PSCH parameter pairs from a master playlist, chooses a variant
//! by quality preference (`NAME`/`RESOLUTION`), and detects whether variants declare
//! a requested codec family.

/// 把 `#EXT-X-STREAM-INF` 的属性串按逗号拆分；双引号内部的逗号属于
/// quoted-string（例如 `CODECS="avc1.…,mp4a.…"`），不能作为分隔符。
/// Split the `#EXT-X-STREAM-INF` attribute string on commas; commas inside
/// double quotes belong to a quoted-string (for example
/// `CODECS="avc1.…,mp4a.…"`) and must not act as separators.
///
/// Params：
/// - `attrs` (`&str`)：标签冒号后的完整属性串 / Complete attribute string after the tag colon
fn split_attribute_list(attrs: &str) -> Vec<&str> {
	let mut parts = Vec::new();
	let mut start = 0usize;
	let mut in_quotes = false;
	for (index, ch) in attrs.char_indices() {
		match ch {
			'"' => in_quotes = !in_quotes,
			',' if !in_quotes => {
				parts.push(&attrs[start..index]);
				start = index + 1;
			}
			_ => {}
		}
	}
	parts.push(&attrs[start..]);
	parts
}

/// 从 `#EXT-X-STREAM-INF` 属性串读取指定属性的值；首尾双引号会去掉。
/// Read an attribute value from a `#EXT-X-STREAM-INF` attribute string;
/// surrounding double quotes are removed.
///
/// Params：
/// - `attrs` (`&str`)：标签冒号后的完整属性串 / Complete attribute string after the tag colon
/// - `name` (`&str`)：要读取的属性名 / Attribute name to read
fn stream_inf_attribute<'a>(attrs: &'a str, name: &str) -> Option<&'a str> {
	split_attribute_list(attrs).into_iter().find_map(|part| {
		let (key, value) = part.trim().split_once('=')?;
		(key.trim() == name).then(|| value.trim().trim_matches('"'))
	})
}

/// 从变体 `NAME` 中解析数值画质高度。Stripchat 的梯形变体命名为
/// `240p`/`480p`/`720p`/`1080p`（也兼容纯数字写法）；`source` 不由本函数处理，
/// 无法识别时返回 `None`，调用方再回退到 `RESOLUTION`。
/// Parse the numeric quality height from a variant `NAME`. Stripchat ladder
/// variants are named `240p`/`480p`/`720p`/`1080p` (plain numeric spellings are
/// also accepted); `source` is handled by the caller. Returns `None` for
/// unrecognized names so the caller can fall back to `RESOLUTION`.
///
/// Params：
/// - `name` (`&str`)：变体的 `NAME` 属性值 / Variant `NAME` attribute value
fn parse_variant_name_height(name: &str) -> Option<u32> {
	let name = name.trim();
	let digits = name
		.strip_suffix('p')
		.or_else(|| name.strip_suffix('P'))
		.unwrap_or(name);
	if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
		return None;
	}
	digits.parse().ok()
}

/// 从主播放列表（master playlist）文本中按配置选择变体流 URL，
/// 以及所有 Mouflon PSCH 参数对。
///
/// - `preferred_resolution == 0`：优先选择 `NAME="source"` 的源流（多个源流仍按
///   分辨率/带宽决胜）；没有源流时按数值型 `NAME`（如 `720p`）比较画质，
///   无法识别 `NAME` 的变体回退使用 `RESOLUTION` 高度；完全无画质信息时
///   自然退化为纯带宽比较（兜底）。
/// - `preferred_resolution > 0`：以数值型 `NAME` 作为画质高度（缺失时回退
///   `RESOLUTION`），选最接近目标高度的流；`source` 视为最高画质，
///   `prefers_higher` 控制目标不可用时优先向上还是向下回退。
///
/// Parse the variant stream URL from a master playlist using the configured resolution
/// preference, along with all Mouflon PSCH parameter pairs.
///
/// - `preferred_resolution == 0`: prefer the source stream named `NAME="source"`
///   (ties among multiple source streams are still resolved by resolution/bandwidth);
///   without a source stream, compare quality by numeric `NAME` values such as
///   `720p`, falling back to the `RESOLUTION` height for variants whose `NAME`
///   is unrecognized; when no quality information exists at all, this naturally
///   degrades to a pure bandwidth comparison (the fallback).
/// - `preferred_resolution > 0`: use numeric `NAME` values as quality heights
///   (falling back to `RESOLUTION`) and pick the stream closest to the target
///   height; `source` counts as the highest quality, and `prefers_higher`
///   controls whether fallback prefers upward or downward.
pub fn parse_master_playlist(
	playlist: &str,
	preferred_resolution: u32,
	prefers_higher: bool,
) -> Option<(String, Vec<(String, String)>)> {
	/// 解析中的变体流候选 / Candidate variant stream during parsing
	struct Variant {
		/// 变体媒体清单 URL / Variant media playlist URL
		url: String,
		/// 声明带宽（缺失时为 0）/ Declared bandwidth (0 when missing)
		bandwidth: u64,
		/// 按短边归一化后的 `RESOLUTION` 高度 / `RESOLUTION` height normalized to the short edge
		height: Option<u32>,
		/// 从数值型 `NAME`（如 `720p`）解析出的画质高度 / Quality height parsed from a numeric `NAME` such as `720p`
		name_height: Option<u32>,
		/// 是否为 `NAME="source"` 源流 / Whether this is the `NAME="source"` original stream
		is_source: bool,
	}

	// 先把 \r\n 统一成 \n，再按 \n 分割 / Normalize CRLF/CR to LF before splitting
	let normalized = playlist.replace("\r\n", "\n").replace('\r', "\n");
	let lines: Vec<&str> = normalized.split('\n').map(|l| l.trim()).collect();

	// 收集所有 Mouflon PSCH 参数对 (psch, pkey) / Collect all Mouflon PSCH pairs (psch, pkey)
	let mut mouflon_pairs: Vec<(String, String)> = Vec::new();
	for &line in &lines {
		if let Some(rest) = line.strip_prefix("#EXT-X-MOUFLON:PSCH:")
			&& let Some((scheme, key)) = rest.split_once(':')
		{
			mouflon_pairs.push((scheme.to_string(), key.to_string()));
		}
	}

	// 解析所有变体流
	// Parse all variant streams
	let mut variants: Vec<Variant> = Vec::new();
	let mut pending: Option<(u64, Option<u32>, Option<u32>, bool)> = None;

	for &line in &lines {
		if let Some(attrs) = line.strip_prefix("#EXT-X-STREAM-INF:") {
			let bandwidth = stream_inf_attribute(attrs, "BANDWIDTH")
				.and_then(|v| v.parse::<u64>().ok())
				.unwrap_or(0);
			let height = stream_inf_attribute(attrs, "RESOLUTION")
				.and_then(|v| v.split_once('x'))
				.and_then(|(w, h)| Some((w.parse::<u32>().ok()?, h.parse::<u32>().ok()?)))
				.map(|(w, h)| w.min(h));
			let name = stream_inf_attribute(attrs, "NAME");
			let is_source = name.is_some_and(|name| name.eq_ignore_ascii_case("source"));
			let name_height = name.and_then(parse_variant_name_height);
			pending = Some((bandwidth, height, name_height, is_source));
		} else if !line.is_empty() && !line.starts_with('#') {
			if let Some((bandwidth, height, name_height, is_source)) = pending.take() {
				variants.push(Variant {
					url: line.to_string(),
					bandwidth,
					height,
					name_height,
					is_source,
				});
			}
		} else {
			pending = None;
		}
	}

	// 统一画质高度：source 恒为最高；数值型 NAME 优先，缺失/无法识别时回退 RESOLUTION。
	// 此处的 u32::MAX 是“最高质量等级”的哨兵值，不是 source 的实际像素高度。
	// Unified quality height: source is always highest; numeric NAME wins, with
	// RESOLUTION as the fallback when NAME is missing or unrecognized. The
	// u32::MAX below is a sentinel quality rank, not the source stream's real pixel height.
	let quality_height = |variant: &Variant| -> Option<u32> {
		if variant.is_source {
			Some(u32::MAX)
		} else {
			variant.name_height.or(variant.height)
		}
	};

	let selected = if preferred_resolution == 0 {
		// 最高画质先认 `NAME="source"`：source 是未转码源流，比按分辨率/带宽
		// 猜测更可靠。没有 source 时按统一画质高度排序（数值型 NAME 优先、
		// RESOLUTION 兜底），同高度带宽决胜；所有变体都无画质信息时，自然退化
		// 为纯带宽比较（兜底行为）。
		// Highest quality first honours `NAME="source"`: source is the
		// untranscoded original stream and is more reliable than guessing by
		// resolution/bandwidth. Without a source, variants are ordered by the
		// unified quality height (numeric NAME first, RESOLUTION as fallback)
		// with bandwidth breaking ties; when no variant carries quality
		// information, this naturally degrades to a pure bandwidth comparison
		// (the fallback behaviour).
		variants
			.iter()
			.filter(|variant| variant.is_source)
			.max_by_key(|v| (v.height.unwrap_or(0), v.bandwidth))
			.or_else(|| {
				variants
					.iter()
					.max_by_key(|v| (quality_height(v).unwrap_or(0), v.bandwidth))
			})
	} else {
		let at_or_below = || {
			variants
				.iter()
				.filter(|v| quality_height(v).is_some_and(|h| h <= preferred_resolution))
				.max_by_key(|v| (quality_height(v).unwrap_or(0), v.bandwidth))
		};
		let at_or_above = || {
			variants
				.iter()
				.filter(|v| quality_height(v).is_some_and(|h| h >= preferred_resolution))
				.min_by(|a, b| {
					quality_height(a)
						.cmp(&quality_height(b))
						.then_with(|| b.bandwidth.cmp(&a.bandwidth))
				})
		};

		let chosen = if prefers_higher {
			at_or_above().or_else(at_or_below)
		} else {
			at_or_below().or_else(at_or_above)
		};

		// 若所有流均缺少 NAME/RESOLUTION 画质信息，退回到带宽最高的流
		// If no stream carries NAME/RESOLUTION quality information, fall back to highest bandwidth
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
	use super::{master_playlist_offers_codec, parse_master_playlist, parse_variant_name_height};

	/// `NAME` 画质高度解析：`720p` 与纯数字写法都可识别，非数值名返回 `None`。
	/// `NAME` quality-height parsing: both `720p` and plain numeric spellings are
	/// recognized, while non-numeric names return `None`.
	#[test]
	fn variant_name_height_parsing() {
		assert_eq!(parse_variant_name_height("480p"), Some(480));
		assert_eq!(parse_variant_name_height("720P"), Some(720));
		assert_eq!(parse_variant_name_height("1080"), Some(1080));
		assert_eq!(parse_variant_name_height("source"), None);
		assert_eq!(parse_variant_name_height("hd720"), None);
	}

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

	/// 构造多变体 master playlist：每项为 (带宽, 可选分辨率宽×高, 变体 URL)。
	/// Build a multi-variant master playlist; each entry is
	/// (bandwidth, optional resolution width×height, variant URL).
	fn variants_playlist(variants: &[(u64, Option<(u32, u32)>, &str)]) -> String {
		let mut text = String::from("#EXTM3U\n#EXT-X-VERSION:7\n");
		for &(bandwidth, resolution, url) in variants {
			text.push_str(&format!("#EXT-X-STREAM-INF:BANDWIDTH={bandwidth}"));
			if let Some((w, h)) = resolution {
				text.push_str(&format!(",RESOLUTION={w}x{h}"));
			}
			text.push_str(&format!("\n{url}\n"));
		}
		text
	}

	/// 构造带 `NAME` 的多变体 master playlist：每项为
	/// `(带宽, 可选分辨率宽×高, 可选 NAME, 变体 URL)`。
	/// Build a multi-variant master playlist with `NAME` attributes; each entry is
	/// `(bandwidth, optional resolution width×height, optional NAME, variant URL)`.
	fn named_variants_playlist(
		variants: &[(u64, Option<(u32, u32)>, Option<&str>, &str)],
	) -> String {
		let mut text = String::from("#EXTM3U\n#EXT-X-VERSION:7\n");
		for &(bandwidth, resolution, name, url) in variants {
			text.push_str(&format!("#EXT-X-STREAM-INF:BANDWIDTH={bandwidth}"));
			if let Some((w, h)) = resolution {
				text.push_str(&format!(",RESOLUTION={w}x{h}"));
			}
			if let Some(name) = name {
				text.push_str(&format!(",NAME=\"{name}\""));
			}
			text.push_str(&format!("\n{url}\n"));
		}
		text
	}

	/// 从解析结果中取出变体 URL / Extract the variant URL from the parse result
	fn selected_url(playlist: &str, preferred_resolution: u32, prefers_higher: bool) -> String {
		parse_master_playlist(playlist, preferred_resolution, prefers_higher)
			.expect("playlist should yield a variant")
			.0
	}

	/// 最高画质优先选择 `NAME="source"` 源流，即使其他转码变体标称
	/// 分辨率/带宽更高；同时覆盖 `CODECS` quoted-string 内逗号与
	/// 真实 `_auto.m3u8` 的属性顺序。
	/// Highest quality prefers the `NAME="source"` original stream even when
	/// another transcoded variant advertises a higher resolution/bandwidth; this
	/// also covers commas inside the `CODECS` quoted-string and the attribute
	/// ordering of a real `_auto.m3u8`.
	#[test]
	fn highest_quality_prefers_named_source_stream() {
		let playlist = concat!(
			"#EXTM3U\n",
			"#EXT-X-VERSION:6\n",
			"#EXT-X-STREAM-INF:BANDWIDTH=2834022,CODECS=\"avc1.4d401f,mp4a.40.2\",RESOLUTION=1280x720,FRAME-RATE=30.000,CLOSED-CAPTIONS=NONE,NAME=\"source\"\n",
			"https://cdn.example/source.m3u8\n",
			"#EXT-X-STREAM-INF:BANDWIDTH=8000000,RESOLUTION=1920x1080,NAME=\"1080p\"\n",
			"https://cdn.example/1080.m3u8\n",
			"#EXT-X-STREAM-INF:BANDWIDTH=1397862,RESOLUTION=854x480,NAME=\"480p\"\n",
			"https://cdn.example/480.m3u8\n"
		);
		assert_eq!(
			selected_url(playlist, 0, false),
			"https://cdn.example/source.m3u8"
		);
		// 指定目标分辨率时不受 source 优先级影响 / source priority must not
		// affect explicit target-resolution selection
		assert_eq!(
			selected_url(playlist, 480, false),
			"https://cdn.example/480.m3u8"
		);
	}

	/// 数值型 `NAME` 是画质比较与回退的首要依据；本测试故意让
	/// `RESOLUTION` 与 `NAME` 相反，确保实现不是继续依赖分辨率属性。
	/// Numeric `NAME` values are the primary basis for quality comparison and
	/// fallback; this test deliberately inverts `RESOLUTION` relative to `NAME`
	/// so the implementation cannot still be relying on the resolution attribute.
	#[test]
	fn numeric_names_drive_quality_comparison_and_fallback() {
		let playlist = named_variants_playlist(&[
			(
				8_000_000,
				Some((854, 480)),
				Some("720p"),
				"https://cdn.example/720.m3u8",
			),
			(
				4_000_000,
				Some((1920, 1080)),
				Some("480p"),
				"https://cdn.example/480.m3u8",
			),
		]);
		assert_eq!(
			selected_url(&playlist, 0, false),
			"https://cdn.example/720.m3u8"
		);
		assert_eq!(
			selected_url(&playlist, 600, false),
			"https://cdn.example/480.m3u8"
		);
		assert_eq!(
			selected_url(&playlist, 600, true),
			"https://cdn.example/720.m3u8"
		);
	}

	/// `source` 在显式目标回退中恒为最高画质：向上回退可落到 source，
	/// 向下回退则跳过 source 选择数值梯形变体。
	/// `source` always counts as the highest quality in explicit-target fallback:
	/// upward fallback may land on source, while downward fallback skips it in
	/// favour of a numeric ladder variant.
	#[test]
	fn source_counts_as_highest_in_target_fallback() {
		let playlist = named_variants_playlist(&[
			(
				2_800_000,
				Some((1280, 720)),
				Some("source"),
				"https://cdn.example/source.m3u8",
			),
			(
				1_400_000,
				Some((854, 480)),
				Some("480p"),
				"https://cdn.example/480.m3u8",
			),
		]);
		assert_eq!(
			selected_url(&playlist, 720, true),
			"https://cdn.example/source.m3u8"
		);
		assert_eq!(
			selected_url(&playlist, 720, false),
			"https://cdn.example/480.m3u8"
		);
	}

	/// 最高画质：分辨率优先于带宽——1080p@4M 应胜过 720p@8M。
	/// Highest quality: resolution outranks bandwidth — 1080p@4M beats 720p@8M.
	#[test]
	fn highest_quality_prefers_resolution_over_bandwidth() {
		let playlist = variants_playlist(&[
			(8_000_000, Some((1280, 720)), "https://cdn.example/720.m3u8"),
			(
				4_000_000,
				Some((1920, 1080)),
				"https://cdn.example/1080.m3u8",
			),
			(1_500_000, Some((640, 360)), "https://cdn.example/360.m3u8"),
		]);
		assert_eq!(
			selected_url(&playlist, 0, false),
			"https://cdn.example/1080.m3u8"
		);
	}

	/// 最高画质：同分辨率时带宽大者胜出。
	/// Highest quality: among variants of equal height, the higher bandwidth wins.
	#[test]
	fn highest_quality_tiebreaks_by_bandwidth() {
		let playlist = variants_playlist(&[
			(
				4_000_000,
				Some((1920, 1080)),
				"https://cdn.example/1080-lo.m3u8",
			),
			(
				8_000_000,
				Some((1920, 1080)),
				"https://cdn.example/1080-hi.m3u8",
			),
			(6_000_000, Some((1280, 720)), "https://cdn.example/720.m3u8"),
		]);
		assert_eq!(
			selected_url(&playlist, 0, false),
			"https://cdn.example/1080-hi.m3u8"
		);
	}

	/// 最高画质：所有变体均缺少 RESOLUTION 时退化为纯带宽比较（兜底）。
	/// Highest quality: with no RESOLUTION anywhere, degrades to a pure
	/// bandwidth comparison (the fallback).
	#[test]
	fn highest_quality_falls_back_to_bandwidth_without_resolution() {
		let playlist = variants_playlist(&[
			(4_000_000, None, "https://cdn.example/mid.m3u8"),
			(8_000_000, None, "https://cdn.example/hi.m3u8"),
			(1_500_000, None, "https://cdn.example/lo.m3u8"),
		]);
		assert_eq!(
			selected_url(&playlist, 0, false),
			"https://cdn.example/hi.m3u8"
		);
	}

	/// 最高画质：缺少 RESOLUTION 的变体视为高度 0——即使带宽更高，
	/// 也输给任何带分辨率信息的变体。
	/// Highest quality: a variant missing RESOLUTION counts as height 0 — it
	/// loses to any resolution-bearing variant no matter how high its bandwidth is.
	#[test]
	fn highest_quality_missing_resolution_counts_as_zero() {
		let playlist = variants_playlist(&[
			(20_000_000, None, "https://cdn.example/nores.m3u8"),
			(1_500_000, Some((640, 360)), "https://cdn.example/360.m3u8"),
		]);
		assert_eq!(
			selected_url(&playlist, 0, false),
			"https://cdn.example/360.m3u8"
		);
	}

	/// 竖屏变体按短边归一化：1080x1920 与 1920x1080 高度同为 1080，带宽决胜。
	/// Portrait variants normalize to the short edge: 1080x1920 and 1920x1080
	/// share height 1080, so bandwidth decides.
	#[test]
	fn highest_quality_normalizes_portrait_by_short_edge() {
		let playlist = variants_playlist(&[
			(
				4_000_000,
				Some((1080, 1920)),
				"https://cdn.example/portrait.m3u8",
			),
			(
				6_000_000,
				Some((1920, 1080)),
				"https://cdn.example/landscape.m3u8",
			),
		]);
		assert_eq!(
			selected_url(&playlist, 0, false),
			"https://cdn.example/landscape.m3u8"
		);
	}

	/// 目标分辨率选择不受本次改动影响：精确命中、向上/向下回退行为保持不变。
	/// Target-resolution selection is unaffected: exact match and the
	/// upward/downward fallback behaviour stay intact.
	#[test]
	fn target_resolution_selection_unchanged() {
		let playlist = variants_playlist(&[
			(2_000_000, Some((854, 480)), "https://cdn.example/480.m3u8"),
			(4_000_000, Some((1280, 720)), "https://cdn.example/720.m3u8"),
			(
				8_000_000,
				Some((1920, 1080)),
				"https://cdn.example/1080.m3u8",
			),
		]);
		// 精确命中 / exact match
		assert_eq!(
			selected_url(&playlist, 720, false),
			"https://cdn.example/720.m3u8"
		);
		// 目标 1000 不可用：向下回退到 720 / target 1000 unavailable: fall down to 720
		assert_eq!(
			selected_url(&playlist, 1000, false),
			"https://cdn.example/720.m3u8"
		);
		// 目标 1000 不可用：向上回退到 1080 / target 1000 unavailable: fall up to 1080
		assert_eq!(
			selected_url(&playlist, 1000, true),
			"https://cdn.example/1080.m3u8"
		);
	}
}
