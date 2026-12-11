//! rustls 封装：证书校验交给操作系统信任库（rustls-platform-verifier），
//! 而不是内置的 Mozilla 根证书集合。这样当用户环境存在 TLS 拦截代理或杀毒软件、
//! 其根证书安装在系统信任库中时，HTTPS 仍能正常校验通过。
//!
//! rustls wrapper: certificate verification is delegated to the operating-system
//! trust store (rustls-platform-verifier) instead of a bundled Mozilla root set.
//! This keeps HTTPS working in environments where a TLS-intercepting proxy or
//! antivirus product installs its root certificate into the OS trust store.

use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, StreamOwned};
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, OnceLock};

/// 缓存的全局 TLS 客户端配置 / Cached global TLS client configuration
static TLS_CONFIG: OnceLock<Result<Arc<ClientConfig>, String>> = OnceLock::new();

/// 基于 TCP 的 TLS 客户端流（拥有底层连接） / TLS client stream over TCP (owns the underlying connection)
pub(crate) struct TlsStream(StreamOwned<ClientConnection, TcpStream>);

impl Read for TlsStream {
	/// 从 TLS 流读取解密后的数据 / Read decrypted data from the TLS stream
	///
	/// Params：
	/// - `buf` (`&mut [u8]`)：接收数据的缓冲区 / Buffer receiving the data
	fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
		self.0.read(buf)
	}
}
impl Write for TlsStream {
	/// 向 TLS 流写入待加密的数据 / Write data to be encrypted into the TLS stream
	///
	/// Params：
	/// - `buf` (`&[u8]`)：待写入的数据 / Data to write
	fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
		self.0.write(buf)
	}
	/// 刷新 TLS 流的缓冲数据 / Flush buffered data of the TLS stream
	fn flush(&mut self) -> io::Result<()> {
		self.0.flush()
	}
}

/// 构造 TLS 客户端配置：支持后量子算法的 aws-lc-rs 加密提供者 + 平台证书校验器。
/// 证书链/主机名/有效期全部交给操作系统校验器处理（Windows 证书链引擎、
/// macOS Security Framework、Linux 系统 CA 目录），不做任何校验绕过。
///
/// Build the TLS client configuration: post-quantum-capable aws-lc-rs crypto
/// provider + platform certificate verifier. Chain building, host-name matching
/// and validity checks are all delegated to the OS verifier (Windows chain engine,
/// macOS Security Framework, Linux system CA store); nothing is bypassed.
fn build_config() -> Result<Arc<ClientConfig>, String> {
	let provider: Arc<rustls::crypto::CryptoProvider> =
		Arc::new(rustls::crypto::aws_lc_rs::default_provider());
	let verifier = rustls_platform_verifier::Verifier::new(provider.clone())
		.map_err(|e| format!("platform verifier init failed: {}", e))?;
	let config = ClientConfig::builder_with_provider(provider)
		.with_safe_default_protocol_versions()
		.map_err(|e| format!("TLS protocol versions init failed: {}", e))?
		.dangerous()
		.with_custom_certificate_verifier(Arc::new(verifier))
		.with_no_client_auth();
	Ok(Arc::new(config))
}

/// 返回缓存的 TLS 客户端配置（首次调用时构造；构造失败只返回 Err，不 panic）。
/// Return the cached TLS client config (built on first use; a build failure
/// yields Err instead of panicking).
pub(crate) fn client_config() -> Result<Arc<ClientConfig>, String> {
	TLS_CONFIG.get_or_init(build_config).clone()
}

/// 将已建立的 TCP 连接升级为 TLS，`host` 用于 SNI 与证书主机名校验。
/// Upgrade an established TCP connection to TLS; `host` is used for SNI
/// and certificate host-name verification.
///
/// Params：
/// - `stream` (`TcpStream`)：已建立的 TCP 连接（可经 HTTP/SOCKS5 代理隧道） /
///   established TCP stream (possibly through an HTTP/SOCKS5 proxy tunnel)
/// - `host` (`&str`)：目标主机名 / target host name
pub(super) fn wrap(stream: TcpStream, host: &str) -> Result<TlsStream, String> {
	let config = client_config()?;
	let server_name = ServerName::try_from(host.to_string())
		.map_err(|e| format!("invalid server name '{}': {}", host, e))?;
	let conn = ClientConnection::new(config, server_name)
		.map_err(|e| format!("TLS init failed: {}", e))?;
	Ok(TlsStream(StreamOwned::new(conn, stream)))
}
