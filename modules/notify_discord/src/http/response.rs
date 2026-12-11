//! HTTP 响应读取 / HTTP response reading
//!
//! 从 stream 读取 HTTP/1.1 响应：解析状态码，按 Content-Length 或
//! Transfer-Encoding: chunked 读取 body。
//!
//! Reads an HTTP/1.1 response from the stream: parses the status code and reads the body
//! according to Content-Length or Transfer-Encoding: chunked.

use std::io::Read;

/// 读取 HTTP 响应，返回状态码和 body / Read the HTTP response and return the status code and body
///
/// Params：
/// - `stream` (`&mut dyn Read`)：已写出请求的 TCP/TLS 流 / TCP/TLS stream the request was written to
pub(crate) fn read_http_response(stream: &mut dyn Read) -> Result<(u16, String), String> {
	// 读取响应头直到 \r\n\r\n / Read the response header up to \r\n\r\n
	let mut header_buf = Vec::new();
	let mut tmp = [0u8; 1];
	loop {
		stream
			.read_exact(&mut tmp)
			.map_err(|e| format!("read response: {}", e))?;
		header_buf.push(tmp[0]);
		if header_buf.ends_with(b"\r\n\r\n") {
			break;
		}
		if header_buf.len() > 65536 {
			return Err("response header too large".to_string());
		}
	}
	let header_str = String::from_utf8_lossy(&header_buf);
	let status: u16 = header_str
		.lines()
		.next()
		.and_then(|l| l.split_whitespace().nth(1))
		.and_then(|s| s.parse().ok())
		.unwrap_or(0);

	// 解析 Content-Length 或 Transfer-Encoding: chunked / Parse Content-Length or Transfer-Encoding: chunked
	let content_length: Option<usize> = header_str
		.lines()
		.find(|l| l.to_lowercase().starts_with("content-length:"))
		.and_then(|l| l.split(':').nth(1))
		.and_then(|v| v.trim().parse().ok());
	let is_chunked = header_str.lines().any(|l| {
		l.to_lowercase().contains("transfer-encoding") && l.to_lowercase().contains("chunked")
	});

	let body = if let Some(len) = content_length {
		let mut buf = vec![0u8; len];
		stream.read_exact(&mut buf).unwrap_or(());
		String::from_utf8_lossy(&buf).to_string()
	} else if is_chunked {
		let mut body = Vec::new();
		loop {
			// 读取 chunk size 行 / Read the chunk-size line
			let mut size_line = Vec::new();
			loop {
				stream.read_exact(&mut tmp).unwrap_or(());
				size_line.push(tmp[0]);
				if size_line.ends_with(b"\r\n") {
					break;
				}
			}
			let size_str = String::from_utf8_lossy(&size_line).trim().to_string();
			let chunk_size =
				usize::from_str_radix(size_str.split(';').next().unwrap_or("0").trim(), 16)
					.unwrap_or(0);
			if chunk_size == 0 {
				break;
			}
			let mut chunk = vec![0u8; chunk_size];
			stream.read_exact(&mut chunk).unwrap_or(());
			body.extend_from_slice(&chunk);
			// 读取 \r\n / Read the trailing \r\n
			stream.read_exact(&mut [0u8; 2]).unwrap_or(());
		}
		String::from_utf8_lossy(&body).to_string()
	} else {
		String::new()
	};

	Ok((status, body))
}
