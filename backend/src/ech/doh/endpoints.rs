//! 公共 DoH 端点定义：请求格式、按序回退端点表与单个请求的超时。
//!
//! Public DoH endpoint definitions: request flavors, the ordered fallback
//! endpoint table and the timeout for one request.

use std::time::Duration;

/// DoH 端点的请求格式。/ Request flavor of a DoH endpoint.
#[derive(Clone, Copy)]
pub(super) enum DohFlavor {
	/// Google 风格 dns-json：`?name=&type=` + `Accept: application/dns-json`
	/// Google-style dns-json: `?name=&type=` + `Accept: application/dns-json`
	Json,
	/// RFC 8484 wire-format：`?dns=<base64url>` + `Accept: application/dns-message`
	/// RFC 8484 wire-format: `?dns=<base64url>` + `Accept: application/dns-message`
	Wire,
	/// 两种格式都收：先 JSON，传输失败再试 wire /
	/// Accepts both: JSON first, wire on transport failure
	Both,
}

/// 一个 DoH 端点：URL（已含正确路径）+ 支持的请求格式。
/// 实测（test/dohcheck 直连探测）：alidns 的 JSON 在 /resolve、wire 在
/// /dns-query；腾讯/360/ODVR 对 HTTPS 型查询只认 wire-format——JSON
/// 参数直接 400。
/// A DoH endpoint: URL (already carrying the correct path) + supported
/// request flavor. Measured (test/dohcheck direct probe): AliDNS serves
/// JSON at /resolve and wire at /dns-query; Tencent/360/ODVR only accept
/// wire-format for HTTPS-type queries — the JSON params get a 400.
pub(super) struct DohEndpoint {
	/// 端点 URL（已含正确路径）/ Endpoint URL (already carrying the correct path)
	pub(super) url: &'static str,
	/// 端点支持的请求格式 / Request flavor supported by the endpoint
	pub(super) flavor: DohFlavor,
}

/// 查询 HTTPS 记录用的公共 DoH 端点，按序回退。
/// Cloudflare 端点在中国大陆不可达时由后续境内公共 DNS（阿里/腾讯/360）
/// 与 ODVR 兜底；配置了代理时这些请求走代理客户端，首项依旧可用。
/// Public DoH endpoints for HTTPS-record lookups, tried in order. The
/// Cloudflare endpoint is covered in mainland China by the following public
/// resolvers (AliDNS/Tencent/360) plus ODVR; when a proxy is configured the
/// queries ride the proxied client so the first entry remains usable.
pub(super) const DOH_ENDPOINTS: &[DohEndpoint] = &[
	DohEndpoint {
		url: "https://cloudflare-dns.com/dns-query",
		flavor: DohFlavor::Both,
	},
	DohEndpoint {
		url: "https://dns.alidns.com/resolve",
		flavor: DohFlavor::Json,
	},
	DohEndpoint {
		url: "https://dns.alidns.com/dns-query",
		flavor: DohFlavor::Wire,
	},
	DohEndpoint {
		url: "https://doh.pub/dns-query",
		flavor: DohFlavor::Wire,
	},
	DohEndpoint {
		url: "https://sm2.doh.pub/dns-query",
		flavor: DohFlavor::Wire,
	},
	DohEndpoint {
		url: "https://doh.360.cn/dns-query",
		flavor: DohFlavor::Wire,
	},
	DohEndpoint {
		url: "https://odvr.nic.cz/doh",
		flavor: DohFlavor::Wire,
	},
];

/// 单个 DoH 请求的超时 / Timeout for a single DoH request
pub(super) const DOH_TIMEOUT: Duration = Duration::from_secs(5);
