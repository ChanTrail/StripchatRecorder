//! 代理隧道握手 / Proxy tunnel handshakes
//!
//! 在已连接到代理服务器的 TcpStream 上完成 HTTP CONNECT 或 SOCKS5 握手，
//! 握手成功后该流即为到目标主机的透明隧道。
//!
//! Performs the HTTP CONNECT or SOCKS5 handshake on a TcpStream already connected to the
//! proxy server; once it succeeds the stream is a transparent tunnel to the target host.

use std::io::{Read, Write};
use std::net::TcpStream;

/// 通过 CONNECT 隧道建立到目标的 TcpStream（HTTP 代理）
/// Establish a TcpStream to the target through a CONNECT tunnel (HTTP proxy)
///
/// Params：
/// - `stream` (`TcpStream`)：已连接到 HTTP 代理的 TCP 连接 / TCP stream already connected to the HTTP proxy
/// - `target_host` (`&str`)：目标主机名 / Target host name
/// - `target_port` (`u16`)：目标端口 / Target port
pub(super) fn connect_via_http_proxy_stream(
	mut stream: TcpStream,
	target_host: &str,
	target_port: u16,
) -> Result<TcpStream, String> {
	let req = format!(
		"CONNECT {}:{} HTTP/1.1\r\nHost: {}:{}\r\nProxy-Connection: keep-alive\r\n\r\n",
		target_host, target_port, target_host, target_port
	);
	stream
		.write_all(req.as_bytes())
		.map_err(|e| format!("proxy CONNECT write: {}", e))?;
	let mut buf = Vec::new();
	let mut tmp = [0u8; 1];
	loop {
		stream
			.read_exact(&mut tmp)
			.map_err(|e| format!("proxy CONNECT read: {}", e))?;
		buf.push(tmp[0]);
		if buf.ends_with(b"\r\n\r\n") {
			break;
		}
		if buf.len() > 4096 {
			return Err("proxy CONNECT response too large".to_string());
		}
	}
	let resp = String::from_utf8_lossy(&buf);
	if !resp.starts_with("HTTP/1.1 200") && !resp.starts_with("HTTP/1.0 200") {
		return Err(format!(
			"proxy CONNECT rejected: {}",
			resp.lines().next().unwrap_or("")
		));
	}
	Ok(stream)
}

/// 通过 SOCKS5 代理建立 TcpStream / Establish a TcpStream through a SOCKS5 proxy
///
/// Params：
/// - `stream` (`TcpStream`)：已连接到 SOCKS5 代理的 TCP 连接 / TCP stream already connected to the SOCKS5 proxy
/// - `target_host` (`&str`)：目标主机名 / Target host name
/// - `target_port` (`u16`)：目标端口 / Target port
pub(super) fn connect_via_socks5_stream(
	mut stream: TcpStream,
	target_host: &str,
	target_port: u16,
) -> Result<TcpStream, String> {
	stream
		.write_all(&[0x05, 0x01, 0x00])
		.map_err(|e| format!("socks5 write: {}", e))?;
	let mut resp = [0u8; 2];
	stream
		.read_exact(&mut resp)
		.map_err(|e| format!("socks5 read: {}", e))?;
	if resp[1] != 0x00 {
		return Err("socks5 auth not accepted".to_string());
	}
	let host_bytes = target_host.as_bytes();
	let mut req = vec![0x05, 0x01, 0x00, 0x03, host_bytes.len() as u8];
	req.extend_from_slice(host_bytes);
	req.push((target_port >> 8) as u8);
	req.push((target_port & 0xff) as u8);
	stream
		.write_all(&req)
		.map_err(|e| format!("socks5 write: {}", e))?;
	let mut resp2 = [0u8; 10];
	stream
		.read_exact(&mut resp2)
		.map_err(|e| format!("socks5 read: {}", e))?;
	if resp2[1] != 0x00 {
		return Err(format!("socks5 connect rejected: {}", resp2[1]));
	}
	Ok(stream)
}
