//! Webhook URL 解析 / Webhook URL parsing
//!
//! 将 `http://` / `https://` URL 拆分为主机名、端口与请求路径，供原始 HTTP/1.1 请求使用。
//! Splits an `http://` / `https://` URL into host, port and request path for the raw
//! HTTP/1.1 request.

/// 解析 URL，返回 (host, port, path) / Parse a URL and return (host, port, path)
///
/// Params：
/// - `url` (`&str`)：待解析的 URL（支持 `http://` 与 `https://`） / URL to parse (`http://` and `https://` supported)
pub(crate) fn parse_url(url: &str) -> Result<(String, u16, String), String> {
	let url = url.trim();
	let (scheme, rest) = if let Some(r) = url.strip_prefix("https://") {
		("https", r)
	} else if let Some(r) = url.strip_prefix("http://") {
		("http", r)
	} else {
		return Err(format!("Unsupported URL scheme: {}", url));
	};
	let default_port: u16 = if scheme == "https" { 443 } else { 80 };
	let (authority, path) = if let Some(idx) = rest.find('/') {
		(&rest[..idx], rest[idx..].to_string())
	} else {
		(rest, "/".to_string())
	};
	let (host, port) = if let Some(idx) = authority.rfind(':') {
		let p: u16 = authority[idx + 1..]
			.parse()
			.map_err(|_| "invalid port".to_string())?;
		(authority[..idx].to_string(), p)
	} else {
		(authority.to_string(), default_port)
	};
	Ok((host, port, path))
}
