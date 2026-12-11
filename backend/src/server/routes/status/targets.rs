//! 探测目标子模块：固定探测 URL、CDN 探测目标枚举、按响应头识别 CDN 提供商，
//! 以及从 URL 提取主机名。
//! Probe-target submodule: fixed probe URLs, CDN probe-target enumeration, CDN provider
//! detection from response headers, and host extraction from URLs.

use crate::platform::stripchat::CDN_TLDS;
use reqwest::header::HeaderMap;

/// 探测目标 URL / Probe target URLs
///
/// SC API 探测地址（镜像改写生效）/ SC API probe URL (mirror rewrite applied)
pub(super) const SC_API_URL: &str = "https://stripchat.com/api/front/models?limit=1";
/// SC 浏览页探测地址 / SC browse page probe URL
pub(super) const SC_BROWSE_URL: &str = "https://stripchat.com/";
/// GitHub API 探测地址 / GitHub API probe URL
pub(super) const GITHUB_API_URL: &str = "https://api.github.com/";
/// GitHub 网页探测地址 / GitHub web probe URL
pub(super) const GITHUB_WEB_URL: &str = "https://github.com/";

/// 一个待探测的 CDN 目标 / One CDN probe target
pub(super) struct CdnTarget {
	/// 条目角色 / item role
	pub(super) role: &'static str,
	/// 条目 id（前端 i18n）/ item id (frontend i18n)
	pub(super) id: &'static str,
	/// 目标主机 / target host
	pub(super) host: String,
}

/// 枚举 CDN 探测目标：每个 TLD 的列表域(edge-hls)与分片域(media-hls)，
/// 外加 .live 的节点子域样本。缩略图域属前端竞速链路（见前端组），
/// 不在后端探测。/ Enumerates CDN targets: each TLD's playlist host
/// (edge-hls) and segment host (media-hls), plus a .live node-subdomain
/// sample. The thumbnail domain rides a frontend racing path (see the
/// frontend group) and isn't probed here.
pub(super) fn cdn_targets() -> Vec<CdnTarget> {
	let mut out = Vec::new();
	for &tld in CDN_TLDS {
		out.push(CdnTarget {
			role: "playlist",
			id: "cdnPlaylist",
			host: format!("edge-hls.{tld}"),
		});
		// .live 没有 media-hls.{tld} 主机形态（生产 URL 走 b-hls-N 节点
		// 子域），该主机也不在 CF 可路由名单内（ECH 探测恒 530 zone-miss）
		// ——探测一个生产从不使用的主机没有意义，跳过 /
		// .live has no media-hls.{tld} host form (production URLs ride the
		// b-hls-N node subdomain) and the host isn't CF-routable (ECH
		// probes always 530 zone-miss) — probing a host production never
		// uses is pointless, skip it
		if tld != "doppiocdn.live" {
			out.push(CdnTarget {
				role: "media",
				id: "cdnMedia",
				host: format!("media-hls.{tld}"),
			});
		}
	}
	// .live 节点子域分片形态样本（真实节点主机）/
	// .live node-subdomain segment-form sample (a real node host)
	out.push(CdnTarget {
		role: "node",
		id: "cdnNode",
		host: "b-hls-22.doppiocdn.live".to_string(),
	});
	// 缩略图不从此处探测：真实消费者是前端（浏览器直接 <img>/fetch 加载
	// 且跨 img.doppiocdn.{com,org,live,net} 竞速），后端探测的普通+ECH
	// 双腿不代表任何真实链路——前端组用浏览器侧竞速探测代替 /
	// thumbnails are intentionally not probed here: the real consumer is
	// the frontend (the browser loads them directly via <img>/fetch,
	// racing img.doppiocdn.{com,org,live,net}), so backend plain+ECH legs
	// would measure a path nothing uses — the frontend group probes the
	// real browser-side race instead
	out
}

/// 从响应头识别 CDN 提供商（按地域解析到的厂商可能不同，谁应答就是谁）：
/// cf-ray/server:cloudflare → cloudflare；x-amz-cf-*/server:cloudfront →
/// cloudfront；x-nws-log-uuid/EO-LOG-UUID/server:nws → 腾讯；cdn77 →
/// CDN77；byte-nginx/x-bdcdn-*/x-tt-trace-tag → 字节跳动。
/// 识别不出返回 None（不显示提供商徽标）。
/// Detects the CDN provider from response headers (the answering vendor
/// can differ per region — whoever answered is the provider):
/// cf-ray/server:cloudflare → cloudflare; x-amz-cf-*/server:cloudfront →
/// cloudfront; x-nws-log-uuid/EO-LOG-UUID/server:nws → Tencent; cdn77 →
/// CDN77; byte-nginx/x-bdcdn-*/x-tt-trace-tag → ByteDance.
/// None when unrecognized (no provider badge shown).
///
/// Params：
/// - `h` (`&HeaderMap`)：HTTP 响应头 / HTTP response headers
pub(super) fn provider_from_headers(h: &HeaderMap) -> Option<&'static str> {
	let server = h
		.get(reqwest::header::SERVER)
		.and_then(|v| v.to_str().ok())
		.unwrap_or("")
		.to_ascii_lowercase();
	if h.contains_key("cf-ray") || server.contains("cloudflare") {
		Some("cloudflare")
	} else if h.contains_key("x-amz-cf-id")
		|| h.contains_key("x-amz-cf-pop")
		|| server.contains("cloudfront")
	{
		Some("cloudfront")
	} else if h.contains_key("x-nws-log-uuid")
		|| h.contains_key("eo-log-uuid")
		|| server.contains("nws")
	{
		Some("tencent")
	} else if server.contains("cdn77") {
		Some("cdn77")
	} else if server.contains("byte-nginx")
		|| h.keys().any(|k| k.as_str().starts_with("x-bdcdn"))
		|| h.contains_key("x-tt-trace-tag")
	{
		Some("bytedance")
	} else {
		None
	}
}

/// 从 URL 提取主机名 / Extracts the host from a URL
///
/// Params：
/// - `url` (`&str`)：待解析的 URL / URL to parse
pub(super) fn host_of(url: &str) -> String {
	reqwest::Url::parse(url)
		.ok()
		.and_then(|u| u.host_str().map(|s| s.to_string()))
		.unwrap_or_default()
}
