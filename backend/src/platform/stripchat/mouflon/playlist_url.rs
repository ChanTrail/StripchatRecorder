//! Mouflon 媒体清单 URL 参数工具 / Mouflon media-playlist URL parameter helpers
//!
//! 这些 helper 只负责 `psch`/`pkey` query 参数的读取、替换与移除，不发起网络请求。
//! These helpers only read, replace and remove `psch`/`pkey` query parameters;
//! they never perform network requests.

/// 读取 URL query 中的 `pkey` 参数。
/// Read the `pkey` query parameter from a URL.
///
/// Params：
/// - `url` (`&str`)：媒体清单 URL / Media playlist URL
pub(super) fn playlist_url_pkey(url: &str) -> Option<String> {
	reqwest::Url::parse(url).ok().and_then(|u| {
		u.query_pairs()
			.find(|(key, _)| key == "pkey")
			.map(|(_, value)| value.into_owned())
	})
}

/// 读取 URL query 中的 `psch` 参数。
/// Read the `psch` query parameter from a URL.
///
/// Params：
/// - `url` (`&str`)：媒体清单 URL / Media playlist URL
fn playlist_url_psch(url: &str) -> Option<String> {
	reqwest::Url::parse(url).ok().and_then(|u| {
		u.query_pairs()
			.find(|(key, _)| key == "psch")
			.map(|(_, value)| value.into_owned())
	})
}

/// 替换（或追加）URL query 中的 `psch`/`pkey` 参数，其他参数原样保留。
/// Replace (or append) the `psch`/`pkey` query parameters in a URL while preserving
/// all other parameters.
///
/// Params：
/// - `playlist_url` (`&str`)：原媒体清单 URL / Original media playlist URL
/// - `psch` (`&str`)：要写入的 Mouflon 方案 / Mouflon scheme to write
/// - `pkey` (`&str`)：要写入的目标或参照 pkey / Target or reference pkey to write
pub(super) fn playlist_url_with_mouflon_pair(playlist_url: &str, psch: &str, pkey: &str) -> String {
	let Ok(mut url) = reqwest::Url::parse(playlist_url) else {
		let sep = if playlist_url.contains('?') { '&' } else { '?' };
		return format!("{}{}psch={}&pkey={}", playlist_url, sep, psch, pkey);
	};
	let pairs: Vec<(String, String)> = url
		.query_pairs()
		.filter(|(key, _)| key != "psch" && key != "pkey")
		.map(|(key, value)| (key.into_owned(), value.into_owned()))
		.collect();
	url.set_query(None);
	{
		let mut query = url.query_pairs_mut();
		query.extend_pairs(pairs.iter().map(|(k, v)| (k.as_str(), v.as_str())));
		query.append_pair("psch", psch);
		query.append_pair("pkey", pkey);
	}
	url.to_string()
}

/// 替换（或追加）URL query 中的 `pkey` 参数，其他参数原样保留。`psch` 沿用原
/// URL；原 URL 缺失时按当前线上格式补 `v2`。
/// Replace (or append) the `pkey` query parameter in a URL while preserving all
/// other parameters. `psch` is inherited from the original URL, defaulting to the
/// current online `v2` form when absent.
///
/// Params：
/// - `playlist_url` (`&str`)：原媒体清单 URL / Original media playlist URL
/// - `pkey` (`&str`)：要写入的参照 pkey / Reference pkey to write
pub(super) fn playlist_url_with_pkey(playlist_url: &str, pkey: &str) -> String {
	let psch = playlist_url_psch(playlist_url).unwrap_or_else(|| "v2".to_string());
	playlist_url_with_mouflon_pair(playlist_url, &psch, pkey)
}

/// 去除 URL query 中的 `psch`/`pkey`，得到可用于索引同一变体的稳定键。
/// Remove `psch`/`pkey` from a URL query, producing a stable key for the same variant.
///
/// Params：
/// - `playlist_url` (`&str`)：媒体清单或变体 URL / Media playlist or variant URL
pub(super) fn playlist_url_without_mouflon_query(playlist_url: &str) -> String {
	let Ok(mut url) = reqwest::Url::parse(playlist_url) else {
		return playlist_url.to_string();
	};
	let pairs: Vec<(String, String)> = url
		.query_pairs()
		.filter(|(key, _)| key != "psch" && key != "pkey")
		.map(|(key, value)| (key.into_owned(), value.into_owned()))
		.collect();
	url.set_query(None);
	if !pairs.is_empty() {
		url.query_pairs_mut()
			.extend_pairs(pairs.iter().map(|(k, v)| (k.as_str(), v.as_str())));
	}
	url.to_string()
}

#[cfg(test)]
mod tests {
	use super::{
		playlist_url_pkey, playlist_url_with_mouflon_pair, playlist_url_with_pkey,
		playlist_url_without_mouflon_query,
	};

	/// Mouflon query 参数替换会保留其他参数并稳定移除旧 key。
	/// Mouflon query replacement preserves other parameters and reliably removes old keys.
	#[test]
	fn mouflon_query_rewrite_preserves_variant_params() {
		let original = "https://cdn.example/v.m3u8?playlistType=lowLatency&preferredVideoCodec=h264&psch=v2&pkey=old";
		let rewritten = playlist_url_with_mouflon_pair(original, "v2", "new");
		assert_eq!(playlist_url_pkey(&rewritten).as_deref(), Some("new"));
		assert!(rewritten.contains("playlistType=lowLatency"));
		assert!(rewritten.contains("preferredVideoCodec=h264"));
		assert!(!rewritten.contains("pkey=old"));

		let inherited = playlist_url_with_pkey(original, "reference");
		assert_eq!(playlist_url_pkey(&inherited).as_deref(), Some("reference"));
		assert!(inherited.contains("psch=v2"));
		assert_eq!(
			playlist_url_without_mouflon_query(original),
			"https://cdn.example/v.m3u8?playlistType=lowLatency&preferredVideoCodec=h264"
		);
	}
}
