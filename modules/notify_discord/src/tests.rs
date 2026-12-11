//! 单元测试与联网测试。
//! 联网测试需要可用的 HTTP 代理（环境变量 `NOTIFY_DISCORD_TEST_PROXY`，
//! 缺省 `http://192.168.1.5:10808`），故用 `#[ignore]` 默认跳过，用
//! `cargo test -- --ignored` 显式运行。
//!
//! Unit tests and networked tests. The networked ones need a working HTTP
//! proxy (`NOTIFY_DISCORD_TEST_PROXY`, default `http://192.168.1.5:10808`),
//! so they are `#[ignore]`d by default and run via `cargo test -- --ignored`.

// 原内联模块使用 `use super::*;`；拆分后被测函数位于各子模块，改为显式导入。
// The former inline module used `use super::*;`; after the split the functions under test
// live in submodules, so they are imported explicitly.
use crate::net::tcp_connect;
use crate::tls::{rustls_wrapper, tls_wrap};
use std::io::{Read, Write};

/// TLS 客户端配置能成功构造（仅构造，不联网）。
/// The TLS client config can be built (construction only, no network).
#[test]
fn client_config_builds() {
	let config = rustls_wrapper::client_config();
	assert!(
		config.is_ok(),
		"TLS config build failed: {:?}",
		config.err()
	);
}

/// 联网测试用的代理地址：环境变量覆盖，缺省本机 HTTP 代理。
/// Proxy for the networked tests: env override, defaults to the local HTTP proxy.
fn test_proxy() -> String {
	std::env::var("NOTIFY_DISCORD_TEST_PROXY")
		.unwrap_or_else(|_| "http://192.168.1.5:10808".to_string())
}

/// 经代理对目标完成 TLS 握手并读取 HTTP 状态行。
/// 握手实际发生在第一次 IO（rustls 惰性握手）：证书校验失败会在此处返回
/// 包含证书信息的 IO 错误；代理隧道失败则在此之前就报错，两类错误可区分。
///
/// Perform a TLS handshake with `host:port` through the proxy and read the
/// HTTP status line. The handshake happens on first IO (rustls is lazy):
/// certificate verification failures surface here as IO errors containing
/// certificate details, while proxy-tunnel failures fail earlier — the two
/// error classes stay distinguishable.
///
/// Params：
/// - `host` (`&str`)：目标主机名 / target host name
/// - `port` (`u16`)：目标端口 / target port
fn https_get_status_line(host: &str, port: u16) -> Result<String, String> {
	let proxy = test_proxy();
	let tcp = tcp_connect(host, port, &proxy)?;
	let mut tls = tls_wrap(tcp, host)?;
	tls.write_all(
		format!(
			"GET / HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
			host
		)
		.as_bytes(),
	)
	.map_err(|e| format!("write: {}", e))?;
	tls.flush().map_err(|e| format!("flush: {}", e))?;
	let mut line = Vec::new();
	let mut b = [0u8; 1];
	loop {
		tls.read_exact(&mut b).map_err(|e| format!("read: {}", e))?;
		line.push(b[0]);
		if line.ends_with(b"\n") || line.len() > 8192 {
			break;
		}
	}
	Ok(String::from_utf8_lossy(&line).trim_end().to_string())
}

/// 正向：经代理对 discord.com:443 握手成功并读到 `HTTP/1.` 状态行。
/// Positive: handshake with discord.com:443 through the proxy must succeed
/// and yield an `HTTP/1.` status line.
#[test]
#[ignore = "networked: requires the test proxy"]
fn handshake_discord_through_proxy() {
	let status =
		https_get_status_line("discord.com", 443).expect("TLS exchange with discord.com failed");
	println!("status line: {}", status);
	assert!(
		status.starts_with("HTTP/1."),
		"unexpected status line: {}",
		status
	);
}

/// 负向：过期证书必须被拒绝（证明校验未被关闭）。
/// 断言错误文本包含证书相关字样，避免把网络故障误当成证书拒绝。
/// 说明：*.badssl.com 各测试端点会对 rustls 的 ClientHello 直接回
/// handshake-failure 警报（其 nginx 只支持旧式握手，openssl -tls1_3 同样被拒），
/// 与证书校验无关；因此改用 `expired-rsa-dv.ssl.com`（TLS1.3 + 过期证书）。
///
/// Negative: an expired certificate must be rejected (proves verification
/// is still enabled). The error text must mention the certificate so that a
/// network failure is not mistaken for a certificate rejection.
/// Note: the *.badssl.com test endpoints abort rustls ClientHellos with a
/// handshake-failure alert (their nginx only accepts legacy handshakes;
/// `openssl -tls1_3` is rejected identically) — unrelated to certificate
/// verification — so `expired-rsa-dv.ssl.com` (TLS1.3 + expired cert) is used.
#[test]
#[ignore = "networked: requires the test proxy"]
fn handshake_rejects_expired_cert() {
	// 目标可用环境变量覆盖便于排障 / target is env-overridable for troubleshooting
	let host = std::env::var("NOTIFY_DISCORD_TEST_BAD_HOST")
		.unwrap_or_else(|_| "expired-rsa-dv.ssl.com".to_string());
	let result = https_get_status_line(&host, 443);
	println!("raw result: {:?}", result);
	let err = result.expect_err("expired certificate must be rejected");
	let lower = err.to_lowercase();
	assert!(
		lower.contains("cert") || lower.contains("unknownissuer"),
		"expected a certificate error, got: {}",
		err
	);
}
