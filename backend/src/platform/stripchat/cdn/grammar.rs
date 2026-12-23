//! media-hls 系 URL 形态语法子模块：节点 ID 提取、两种主机格式
//! （`media-hls.{tld}/b-hls-{node}/{rest}` 与 .live 节点子域
//! `b-hls-{node}.doppiocdn.live/hls/{rest}`）的解析与跨 TLD 形态感知改写。
//! media-hls URL grammar submodule: node-ID extraction plus parsing and
//! grammar-aware cross-TLD rewriting of the two host forms
//! (`media-hls.{tld}/b-hls-{node}/{rest}` and the .live node-subdomain
//! `b-hls-{node}.doppiocdn.live/hls/{rest}`).

use super::super::{CDN_TLDS, StripchatApi};

impl StripchatApi {
	/// 从 CDN URL 中提取节点 ID：优先取 media-hls 路径里的 `b-hls-{node}`
	/// 段（节点语义在路径里——`media-hls.{tld}/b-hls-{n}/...` 与
	/// `b-hls-{n}.doppiocdn.live` 共享同一节点键，首选 TLD 记录因此真正
	/// 按节点生效）；URL 形态不匹配时回退主机名首段。
	/// Extract the node ID from a CDN URL: prefer the `b-hls-{node}` path
	/// segment of media-hls URLs (the node semantics live in the path —
	/// `media-hls.{tld}/b-hls-{n}/...` and `b-hls-{n}.doppiocdn.live`
	/// share one key so the preferred-TLD record really works per node);
	/// fall back to the hostname's first label on any other URL shape.
	pub(super) fn extract_node_id(url: &str) -> Option<String> {
		if let Some((node, _)) = Self::parse_media_url(url) {
			return Some(node);
		}
		let without_scheme = url.strip_prefix("https://")?;
		let host = without_scheme.split('/').next()?;
		host.split('.').next().map(|s| s.to_string())
	}

	/// 生成 src_tld 之外各 TLD 的候选 (TLD, URL)：media-hls 清单/分片 URL
	/// 存在两种主机格式——`media-hls.{tld}/b-hls-{node}/{rest}` 与 .live 的
	/// 节点子域 `b-hls-{node}.doppiocdn.live/hls/{rest}`——候选按格式互转
	/// （朴素 replace 会造出 media-hls.doppiocdn.live / b-hls-{n}.doppiocdn.net
	/// 等不存在的主机）；解析不出形态时退回字符串替换兜底。
	///
	/// Build fallback (TLD, URL) candidates excluding src_tld: media-hls
	/// URLs come in two host grammars — `media-hls.{tld}/b-hls-{node}/{rest}`
	/// and .live's node-subdomain `b-hls-{node}.doppiocdn.live/hls/{rest}` —
	/// candidates are converted between them (plain replace fabricates
	/// nonexistent hosts like media-hls.doppiocdn.live or
	/// b-hls-{n}.doppiocdn.net). Falls back to string replacement when the
	/// URL matches neither grammar.
	pub(super) fn tld_candidates(url: &str, src_tld: &str) -> Vec<(String, String)> {
		CDN_TLDS
			.iter()
			.filter(|&&t| t != src_tld)
			.map(|&t| (t.to_string(), Self::rewrite_for_tld(url, src_tld, t)))
			.collect()
	}

	/// 把 URL 按形态感知规则改写到指定 TLD（与 [`tld_candidates`] 同一套
	/// 语法互转；首轮「首选 TLD」腿与兜底竞速共用）。
	/// Rewrite the URL onto the given TLD with grammar-aware conversion
	/// (the same grammar as [`tld_candidates`]; shared by the phase-1
	/// "preferred TLD" leg and the fallback race).
	pub(super) fn rewrite_for_tld(url: &str, src_tld: &str, target_tld: &str) -> String {
		match Self::parse_media_url(url) {
			Some((node, rest)) if target_tld == "doppiocdn.live" => {
				format!("https://{node}.doppiocdn.live/hls/{rest}")
			}
			Some((node, rest)) => {
				format!("https://media-hls.{target_tld}/{node}/{rest}")
			}
			None => url.replace(src_tld, target_tld),
		}
	}

	/// 返回 media-hls URL 的逻辑身份键 `(节点, 路径与查询)`：跨 TLD 的
	/// 两种主机形态只要节点与剩余路径一致，就代表同一份清单/分片资源。
	/// 非 media-hls 形态返回 None，调用方应退化为字面 URL 比较。
	/// Return the logical identity key `(node, path-and-query)` of a
	/// media-hls URL: the two host grammars across TLDs denote the same
	/// playlist/segment resource when node and remaining path match.
	/// Non-media-hls shapes return None, in which case callers should fall
	/// back to literal URL comparison.
	///
	/// Params：
	/// - `url` (`&str`)：待解析的 CDN URL / CDN URL to parse
	pub(crate) fn media_url_identity(url: &str) -> Option<(String, String)> {
		Self::parse_media_url(url)
	}

	/// 解析 media-hls 系 URL 为 (`b-hls-{node}`, `{rest}`)：
	/// - `media-hls.{tld}/b-hls-{node}/{rest}`（.com/.media/.net/.org）
	/// - `b-hls-{node}.doppiocdn.live/hls/{rest}`（.live 节点子域形态）
	///
	/// 两种之外返回 None。
	/// Parse a media-hls-family URL into (`b-hls-{node}`, `{rest}`):
	/// - `media-hls.{tld}/b-hls-{node}/{rest}` (.com/.media/.net/.org)
	/// - `b-hls-{node}.doppiocdn.live/hls/{rest}` (.live node-subdomain form)
	///
	/// Returns None for anything else.
	fn parse_media_url(url: &str) -> Option<(String, String)> {
		// .live 节点子域形态优先（host 前缀更具体）/
		// .live node-subdomain form first (more specific host prefix)
		if let Some(rest) = url.strip_prefix("https://b-hls-")
			&& let Some((node, tail)) = rest.split_once(".doppiocdn.live/hls/")
		{
			return Some((format!("b-hls-{node}"), tail.to_string()));
		}
		// media-hls.{tld}/b-hls-{node}/{rest}
		if url.contains("media-hls.")
			&& let Some(pos) = url.find("/b-hls-")
		{
			// +1 跳过斜杠，path = "b-hls-{node}/{rest}" / skip the slash so path = "b-hls-{node}/{rest}"
			let path = &url[pos + 1..];
			if let Some((node, tail)) = path.split_once('/') {
				return Some((node.to_string(), tail.to_string()));
			}
		}
		None
	}
}

#[cfg(test)]
mod tests {
	use super::StripchatApi;

	/// 同一节点与路径在 media-hls 主机形态和 .live 节点子域形态之间
	/// 必须得到相同的逻辑身份键。
	/// The same node and path must produce the same logical identity key in
	/// both the media-hls host form and the .live node-subdomain form.
	#[test]
	fn media_url_identity_is_tld_independent() {
		let media = "https://media-hls.doppiocdn.media/b-hls-12/155085418/155085418_240p.m3u8?playlistType=standard&psch=v2&pkey=test";
		let live = "https://b-hls-12.doppiocdn.live/hls/155085418/155085418_240p.m3u8?playlistType=standard&psch=v2&pkey=test";
		assert_eq!(
			StripchatApi::media_url_identity(media),
			StripchatApi::media_url_identity(live)
		);
	}

	/// 节点或资源路径不同即不是同一逻辑 URL，不能因为主机形态可解析
	/// 而被错误合并。
	/// Different nodes or resource paths are different logical URLs and
	/// must not be merged merely because both host forms parse successfully.
	#[test]
	fn media_url_identity_keeps_node_and_path_significant() {
		let first = "https://media-hls.doppiocdn.media/b-hls-12/155085418/a.m3u8?x=1";
		let other_node = "https://media-hls.doppiocdn.media/b-hls-13/155085418/a.m3u8?x=1";
		let other_path = "https://media-hls.doppiocdn.media/b-hls-12/155085418/b.m3u8?x=1";
		assert_ne!(
			StripchatApi::media_url_identity(first),
			StripchatApi::media_url_identity(other_node)
		);
		assert_ne!(
			StripchatApi::media_url_identity(first),
			StripchatApi::media_url_identity(other_path)
		);
	}
}
