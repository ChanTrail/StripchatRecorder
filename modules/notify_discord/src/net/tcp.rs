//! TCP 连接建立 / TCP connection setup
//!
//! 建立到目标主机的 TCP 连接（直连，或先连到代理再做隧道握手），
//! 并把 SO_SNDBUF 设为 32KB，使上传进度反映真实的网络发送量。
//!
//! Establishes the TCP connection to the target host (directly, or by connecting to the
//! proxy first and then performing the tunnel handshake), setting SO_SNDBUF to 32 KB so
//! upload progress reflects bytes actually sent over the network.

use super::proxy::{connect_via_http_proxy_stream, connect_via_socks5_stream};
use socket2::{Domain, Socket, Type};
use std::net::TcpStream;
use std::time::Duration;

/// 建立到目标主机的 TCP 连接（支持 HTTP/SOCKS5 代理）
/// 将 SO_SNDBUF 设为 32KB，使 write_all 在缓冲区满时阻塞，从而获得真实进度。
///
/// Establish a TCP connection to the target host (HTTP/SOCKS5 proxy supported).
/// SO_SNDBUF is set to 32 KB so write_all blocks when the buffer is full, yielding real progress.
///
/// Params：
/// - `host` (`&str`)：目标主机名 / Target host name
/// - `port` (`u16`)：目标端口 / Target port
/// - `proxy` (`&str`)：代理地址（`http://`、`https://` 或 `socks5://`；空串表示直连） /
///   Proxy address (`http://`, `https://` or `socks5://`; empty for a direct connection)
pub(crate) fn tcp_connect(host: &str, port: u16, proxy: &str) -> Result<TcpStream, String> {
	// 用 socket2 建立连接，以便设置 SO_SNDBUF / Connect via socket2 so that SO_SNDBUF can be set
	let make_stream = |addr: std::net::SocketAddr| -> Result<TcpStream, String> {
		let domain = if addr.is_ipv6() {
			Domain::IPV6
		} else {
			Domain::IPV4
		};
		let sock = Socket::new(domain, Type::STREAM, None)
			.map_err(|e| format!("socket create failed: {}", e))?;
		// 32 KB 发送缓冲区：让 write_all 在数据真正发出前阻塞，进度才是真实的
		// 32 KB send buffer: write_all blocks until data is actually sent, so progress is real
		sock.set_send_buffer_size(32 * 1024)
			.map_err(|e| format!("set SO_SNDBUF failed: {}", e))?;
		sock.connect(&addr.into())
			.map_err(|e| format!("connect failed: {}", e))?;
		Ok(sock.into())
	};

	if proxy.is_empty() {
		// 解析主机名 / Resolve the host name
		let addrs: Vec<std::net::SocketAddr> = format!("{}:{}", host, port)
			.parse::<std::net::SocketAddr>()
			.map(|a| vec![a])
			.unwrap_or_else(|_| {
				std::net::ToSocketAddrs::to_socket_addrs(&(host, port))
					.map(|i| i.collect())
					.unwrap_or_default()
			});
		let addr = addrs
			.into_iter()
			.next()
			.ok_or_else(|| format!("could not resolve host: {}", host))?;
		let stream = make_stream(addr)?;
		stream
			.set_write_timeout(Some(Duration::from_secs(600)))
			.ok();
		stream.set_read_timeout(Some(Duration::from_secs(600))).ok();
		return Ok(stream);
	}

	let (proxy_scheme, proxy_rest) = if let Some(r) = proxy.strip_prefix("socks5://") {
		("socks5", r)
	} else if let Some(r) = proxy.strip_prefix("http://") {
		("http", r)
	} else if let Some(r) = proxy.strip_prefix("https://") {
		("http", r)
	} else {
		return Err(format!("Unsupported proxy scheme: {}", proxy));
	};
	let proxy_authority = proxy_rest.split('/').next().unwrap_or(proxy_rest);
	let (proxy_host, proxy_port) = if let Some(idx) = proxy_authority.rfind(':') {
		let p: u16 = proxy_authority[idx + 1..].parse().unwrap_or(1080);
		(&proxy_authority[..idx], p)
	} else {
		(
			proxy_authority,
			if proxy_scheme == "socks5" {
				1080u16
			} else {
				8080u16
			},
		)
	};

	// 代理连接：先用 socket2 连到代理，设置小缓冲区，再做隧道握手
	// Proxied connection: connect to the proxy via socket2 with a small buffer, then do the tunnel handshake
	let proxy_addrs: Vec<std::net::SocketAddr> = format!("{}:{}", proxy_host, proxy_port)
		.parse::<std::net::SocketAddr>()
		.map(|a| vec![a])
		.unwrap_or_else(|_| {
			std::net::ToSocketAddrs::to_socket_addrs(&(proxy_host, proxy_port))
				.map(|i| i.collect())
				.unwrap_or_default()
		});
	let proxy_addr = proxy_addrs
		.into_iter()
		.next()
		.ok_or_else(|| format!("could not resolve proxy: {}", proxy_host))?;
	let domain = if proxy_addr.is_ipv6() {
		Domain::IPV6
	} else {
		Domain::IPV4
	};
	let sock = Socket::new(domain, Type::STREAM, None)
		.map_err(|e| format!("socket create failed: {}", e))?;
	sock.set_send_buffer_size(32 * 1024)
		.map_err(|e| format!("set SO_SNDBUF failed: {}", e))?;
	sock.connect(&proxy_addr.into())
		.map_err(|e| format!("proxy connect failed: {}", e))?;
	let stream: TcpStream = sock.into();
	stream.set_write_timeout(Some(Duration::from_secs(60))).ok();
	stream.set_read_timeout(Some(Duration::from_secs(60))).ok();

	let stream = if proxy_scheme == "socks5" {
		connect_via_socks5_stream(stream, host, port)?
	} else {
		connect_via_http_proxy_stream(stream, host, port)?
	};
	stream
		.set_write_timeout(Some(Duration::from_secs(600)))
		.ok();
	stream.set_read_timeout(Some(Duration::from_secs(600))).ok();
	Ok(stream)
}
