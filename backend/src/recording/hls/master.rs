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
