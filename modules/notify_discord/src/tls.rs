//! TLS 层 / TLS layer
//!
//! 将已建立的 TCP 连接升级为 TLS（用于 HTTPS Webhook）。本文件只提供薄封装入口，
//! 具体的 rustls 配置与流类型在子模块中实现。
//!
//! Upgrades an established TCP connection to TLS (for HTTPS webhooks). This file only
//! provides the thin entry point; the rustls configuration and stream type live in the
//! submodule.
//!
//! 子模块划分 / Submodule layout:
//! - `rustls_wrapper`：rustls 客户端配置（平台证书校验器）与 TlsStream / rustls client config (platform verifier) and TlsStream

pub(crate) mod rustls_wrapper;

use std::net::TcpStream;

/// 通过 TLS 包装 TcpStream（用于 HTTPS） / Wrap a TcpStream with TLS (for HTTPS)
///
/// Params：
/// - `stream` (`TcpStream`)：已建立的 TCP 连接（可经代理隧道） / Established TCP stream (possibly through a proxy tunnel)
/// - `host` (`&str`)：目标主机名，用于 SNI 与证书校验 / Target host name, used for SNI and certificate verification
pub(crate) fn tls_wrap(stream: TcpStream, host: &str) -> Result<rustls_wrapper::TlsStream, String> {
	rustls_wrapper::wrap(stream, host)
}
