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

#[cfg(test)]
mod tests {
	use super::MirrorConfig;

	/// 解析测试镜像并断言成功，减少重复样板代码。
	/// Parse a test mirror with an expectation, reducing repeated boilerplate.
	///
	/// Params：
	/// - `raw` (`&str`)：输入的镜像地址 / mirror address input
	/// - `fallback_scheme` (`Option<&str>`)：默认协议 / fallback scheme
	fn parse_mirror(raw: &str, fallback_scheme: Option<&str>) -> MirrorConfig {
		MirrorConfig::parse(Some(raw), fallback_scheme).expect("mirror should parse")
	}

	/// 裸主机名使用默认协议 / Bare host uses the fallback scheme
	#[test]
	fn bare_host_uses_fallback_scheme() {
		let mirror = parse_mirror("sc.chantrail.com", Some("http"));
		assert_eq!(mirror.replacement, "sc.chantrail.com");
		assert_eq!(mirror.scheme, "http");
		assert_eq!(
			mirror.rewrite_url("https://stripchat.com/api/front/models"),
			"http://sc.chantrail.com/api/front/models"
		);
	}

	/// 带 https 协议的镜像不会拼出重复协议（本次故障回归用例）/
	/// A mirror with an https scheme does not duplicate the scheme (regression test)
	#[test]
	fn full_https_url_does_not_duplicate_scheme() {
		let mirror = parse_mirror("https://sc.chantrail.com", Some("https"));
		let rewritten = mirror.rewrite_url(
			"https://stripchat.com/api/front/models?limit=40&offset=0&primaryTag=girls&sortBy=stripRanking",
		);
		assert_eq!(
			rewritten,
			"https://sc.chantrail.com/api/front/models?limit=40&offset=0&primaryTag=girls&sortBy=stripRanking"
		);
	}

	/// 显式 http 协议优先于默认 https / An explicit http scheme wins over the https fallback
	#[test]
	fn explicit_http_scheme_wins_over_fallback() {
		let mirror = parse_mirror("http://sc.chantrail.com", Some("https"));
		assert_eq!(mirror.scheme, "http");
		assert_eq!(
			mirror.rewrite_url("https://stripchat.com/api/front/models"),
			"http://sc.chantrail.com/api/front/models"
		);
	}

	/// 空白、结尾斜杠与协议相对写法会被清理 /
	/// Whitespace, trailing slashes and scheme-relative input are cleaned up
	#[test]
	fn whitespace_and_extra_slashes_are_trimmed() {
		let mirror = parse_mirror("  https://sc.chantrail.com///  ", Some("https"));
		assert_eq!(mirror.replacement, "sc.chantrail.com");

		let relative = parse_mirror("//sc.chantrail.com/", Some("https"));
		assert_eq!(relative.replacement, "sc.chantrail.com");
	}

	/// 端口与用户信息作为镜像地址的一部分保留 /
	/// Port and userinfo are preserved as part of the mirror address
	#[test]
	fn port_and_userinfo_are_preserved() {
		let mirror = parse_mirror("https://user:pass@sc.chantrail.com:8443/", Some("https"));
		assert_eq!(mirror.replacement, "user:pass@sc.chantrail.com:8443");
		assert_eq!(
			mirror.rewrite_url("https://stripchat.com/api/front/models"),
			"https://user:pass@sc.chantrail.com:8443/api/front/models"
		);
	}

	/// 误写的嵌套协议前缀会逐层剥离 / Accidentally nested scheme prefixes are stripped layer by layer
	#[test]
	fn nested_scheme_prefixes_are_stripped() {
		let mirror = parse_mirror("https://https://sc.chantrail.com", Some("https"));
		assert_eq!(mirror.replacement, "sc.chantrail.com");
		assert_eq!(
			mirror.rewrite_url("https://stripchat.com/"),
			"https://sc.chantrail.com/"
		);
	}

	/// 不认识的协议不进入请求协议，按默认协议处理 /
	/// Unknown schemes never enter the request scheme; the fallback is used
	#[test]
	fn unknown_scheme_uses_fallback_scheme() {
		let mirror = parse_mirror("socks5://sc.chantrail.com", Some("http"));
		assert_eq!(mirror.replacement, "sc.chantrail.com");
		assert_eq!(mirror.scheme, "http");
	}

	/// 空值与纯空白表示未配置镜像 / Empty and blank values mean no mirror
	#[test]
	fn empty_or_blank_disables_mirror() {
		assert_eq!(MirrorConfig::parse(None, Some("https")), None);
		assert_eq!(MirrorConfig::parse(Some("   "), Some("https")), None);
		assert_eq!(MirrorConfig::parse(Some("https://"), Some("https")), None);
	}
}
