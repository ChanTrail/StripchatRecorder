//! 借用式 ECH 的 TLS 侧组装：由借用配置构建 Chrome 指纹 TLS 选项（注入
//! ECHConfigList），并把目标主机及其 www↔apex 对应名钉到 CF 任播 IP。
//!
//! TLS-side assembly of borrowed ECH: builds the Chrome-fingerprint TLS
//! options from the borrowed config (injecting the ECHConfigList) and pins
//! the target host plus its www↔apex counterpart to the CF anycast IPs.

use super::EchTarget;

/// 由借用配置构建 TLS 选项：Chrome149 指纹档的 `TlsOptions` + 注入
/// `ech_config_list`（内层 ClientHello 因此也是完整 Chrome 指纹）。
/// Builds the TLS options from the borrowed config: the Chrome149
/// emulation `TlsOptions` plus the injected `ech_config_list` (so the
/// inner ClientHello is a full Chrome fingerprint too).
///
/// Params：
/// - `ech_list` (`&[u8]`)：借用的 ECHConfigList 原始字节 / Borrowed ECHConfigList raw bytes
fn ech_tls_options(ech_list: &[u8]) -> wreq::tls::TlsOptions {
	let mut opts = wreq::IntoEmulation::into_emulation(wreq_util::Emulation::Chrome149)
		.tls_options
		.unwrap_or_default();
	opts.ech_config_list = Some(ech_list.to_vec());
	opts
}

/// 应用借用式 ECH 到 wreq 客户端构建器：注入带 ECHConfigList 的 TLS 选项
/// （`tls_options` 整组替换——须在所有 `emulation()` 之后调用，替换项本身
/// 已是 Chrome 指纹档）+ 把目标主机钉到 CF 任播 IP。同时把 www↔apex
/// 对应主机钉到同一组 IP——裸域与 www 互跳 301 很常见，缺了配对钉接
/// 会让重定向跳出 ECH 覆盖范围、回落到（可能被污染的）DNS。
/// Applies borrowed ECH to a wreq client builder: injects the TLS options
/// carrying the ECHConfigList (`tls_options` replaces the whole group —
/// must be called after all `emulation()` calls; the replacement itself
/// is already the Chrome profile) and pins the target host to the CF
/// anycast IPs. The www↔apex counterpart is pinned to the same IPs —
/// apex↔www 301s are common, and without the paired pin a redirect would
/// escape ECH coverage and fall back to (possibly poisoned) DNS.
///
/// Params：
/// - `builder` (`wreq::ClientBuilder`)：待注入 ECH 的客户端构建器 / Client builder to inject ECH into
/// - `t` (`&EchTarget`)：连接目标（主机、钉接地址、ECHConfigList）/ Connection target (host, pinned addrs, ECHConfigList)
pub fn apply_ech(mut builder: wreq::ClientBuilder, t: &EchTarget) -> wreq::ClientBuilder {
	builder = builder
		.tls_options(ech_tls_options(&t.ech_list))
		.resolve_to_addrs(t.host.clone(), t.addrs.iter().copied());
	if let Some(alt) = www_counterpart(&t.host) {
		builder = builder.resolve_to_addrs(alt, t.addrs.iter().copied());
	}
	builder
}

/// 返回 host 的 www↔apex 对应名：`foo.bar` ↔ `www.foo.bar`；更深的子域
/// （如 sub.foo.bar）返回 None——`www.sub.foo.bar` 通常不存在。
/// Returns the www↔apex counterpart of a host: `foo.bar` ↔ `www.foo.bar`;
/// deeper subdomains (e.g. sub.foo.bar) yield None — `www.sub.foo.bar`
/// usually doesn't exist.
///
/// Params：
/// - `host` (`&str`)：目标主机名 / Target host name
fn www_counterpart(host: &str) -> Option<String> {
	/// `www.` 前缀 / The `www.` prefix
	const WWW: &str = "www.";
	if let Some(rest) = host.strip_prefix(WWW) {
		(!rest.is_empty()).then(|| rest.to_string())
	} else if host.split('.').count() == 2 {
		Some(format!("{WWW}{host}"))
	} else {
		None
	}
}
