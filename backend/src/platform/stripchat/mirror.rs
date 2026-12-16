//! Stripchat 镜像站配置规范化与 URL 改写。
//!
//! 镜像设置在历史上既出现过只写主机名的形式（`mirror.example.com`），
//! 也出现过带协议的完整 URL 形式（`https://mirror.example.com`）。本模块在
//! API 客户端构造时统一收敛这两种输入，避免把协议前缀当作域名替换进请求
//! URL 后拼出 `https://https://...`。
//!
//! Stripchat mirror configuration normalization and URL rewriting.
//!
//! Historically the mirror setting has appeared both as a bare host
//! (`mirror.example.com`) and as a full URL with a scheme
//! (`https://mirror.example.com`). This module converges both forms when the
//! API client is constructed, preventing the scheme prefix from being treated
//! as part of the domain and producing `https://https://...`.

/// 镜像站改写规则：保存用于替换 `stripchat.com` 的地址片段及最终请求协议。
/// Mirror rewrite rule: the address fragment replacing `stripchat.com`, plus
/// the scheme of the final request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MirrorConfig {
	/// 用于替换 `stripchat.com` 的地址片段（不含协议，结尾 `/` 已移除）。
	/// 除协议外的其余部分按用户输入保留：非法值仍会随请求失败，而不会
	/// 静默回退到直连 stripchat.com。
	///
	/// Address fragment replacing `stripchat.com` (without a scheme; trailing
	/// `/` removed). Everything after the scheme is preserved as entered:
	/// invalid values still fail the request instead of silently falling back
	/// to a direct stripchat.com connection.
	replacement: String,
	/// 最终请求协议（仅 `http` 或 `https`）/ Final request scheme (`http` or `https` only)
	scheme: &'static str,
}

impl MirrorConfig {
	/// 从用户配置解析镜像站改写规则。
	///
	/// 解析规则：
	/// - 首尾空白忽略；空白或空串表示未配置镜像；
	/// - 支持 `scheme://地址` 与裸地址两种形式；嵌套/重复的协议前缀也会逐层剥离；
	/// - 显式 `http` / `https` 协议优先于 `fallback_scheme`；其他协议或缺省时
	///   使用 `fallback_scheme`（fallback 本身非法时按 `https`）；
	/// - 前导 `/` 与结尾 `/` 会被移除，兼容协议相对地址与多写的斜杠。
	///
	/// Parse a mirror rewrite rule from user configuration.
	///
	/// Rules:
	/// - surrounding whitespace is ignored; an empty/blank value means no mirror;
	/// - both `scheme://address` and bare-address forms are accepted; nested or
	///   repeated scheme prefixes are stripped layer by layer;
	/// - an explicit `http` / `https` scheme wins over `fallback_scheme`; other
	///   schemes or no scheme use `fallback_scheme` (which itself falls back to
	///   `https` when invalid);
	/// - leading `/` and trailing `/` are removed, accepting scheme-relative
	///   input and extra slashes.
	///
	/// Params：
	/// - `raw` (`Option<&str>`)：用户配置的镜像站地址 / user-configured mirror address
	/// - `fallback_scheme` (`Option<&str>`)：无有效显式协议时使用的默认协议 /
	///   default scheme used when there is no valid explicit scheme
	pub(crate) fn parse(raw: Option<&str>, fallback_scheme: Option<&str>) -> Option<Self> {
		let raw = raw?.trim();
		if raw.is_empty() {
			return None;
		}

		let fallback_scheme = normalize_scheme(fallback_scheme);
		let mut embedded_scheme = None;
		let mut target = raw;
		// 逐层剥离协议前缀，兼容手工配置误写成 https://https://host 的嵌套形态
		// Strip scheme prefixes layer by layer, tolerating manually written
		// nested forms such as https://https://host
		loop {
			target = target.trim();
			let Some((scheme, rest)) = split_scheme_prefix(target) else {
				break;
			};
			if embedded_scheme.is_none() {
				embedded_scheme = Some(scheme);
			}
			target = rest;
		}

		let scheme = match embedded_scheme {
			Some(s) if s.eq_ignore_ascii_case("http") => "http",
			Some(s) if s.eq_ignore_ascii_case("https") => "https",
			_ => fallback_scheme,
		};
		let target = target
			.trim()
			.trim_start_matches('/')
			.trim_end_matches('/')
			.trim();
		if target.is_empty() {
			return None;
		}

		Some(Self {
			replacement: target.to_string(),
			scheme,
		})
	}

	/// 将请求 URL 中的 `stripchat.com` 替换为镜像地址，并按镜像配置改写协议。
	///
	/// 镜像协议为 `https` 时无需改写协议；为 `http` 时只替换第一个
	/// `https://` 前缀，与改写前的历史行为保持一致。
	///
	/// Replace `stripchat.com` in a request URL with the mirror address and
	/// rewrite the scheme according to the mirror configuration.
	///
	/// No scheme rewrite is needed for `https`; for `http`, only the first
	/// `https://` prefix is replaced, matching the historical pre-refactor
	/// behavior.
	///
	/// Params：
	/// - `url` (`&str`)：原始 stripchat.com 请求 URL / original stripchat.com request URL
	pub(crate) fn rewrite_url(&self, url: &str) -> String {
		let replaced = url.replace("stripchat.com", &self.replacement);
		if self.scheme == "http" {
			replaced.replacen("https://", "http://", 1)
		} else {
			replaced
		}
	}
}

/// 规范化协议配置：只有显式的 `http` 使用 HTTP，其余情况均回退 HTTPS。
/// Normalize a scheme configuration: only an explicit `http` selects HTTP;
/// everything else falls back to HTTPS.
///
/// Params：
/// - `scheme` (`Option<&str>`)：待规范化的协议配置 / scheme configuration to normalize
fn normalize_scheme(scheme: Option<&str>) -> &'static str {
	match scheme.map(str::trim) {
		Some(s) if s.eq_ignore_ascii_case("http") => "http",
		_ => "https",
	}
}

/// 拆分字符串开头的合法 URI 协议前缀（`scheme://`）。
/// 返回值包含协议名与去掉前缀后的剩余部分；开头不符合 RFC 3986 协议名
/// 规则时返回 `None`。
///
/// Split a valid URI scheme prefix (`scheme://`) from the start of a string.
/// The return value contains the scheme name and the remainder after the
/// prefix; returns `None` when the start is not a valid RFC 3986 scheme.
///
/// Params：
/// - `value` (`&str`)：待拆分的输入 / input to split
fn split_scheme_prefix(value: &str) -> Option<(&str, &str)> {
	let pos = value.find("://")?;
	let scheme = &value[..pos];
	let mut chars = scheme.chars();
	if !chars.next().is_some_and(|c| c.is_ascii_alphabetic()) {
		return None;
	}
	if !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')) {
		return None;
	}
	Some((scheme, &value[pos + "://".len()..]))
}
