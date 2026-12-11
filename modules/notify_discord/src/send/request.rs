//! 单次 Webhook 请求 / Single webhook request
//!
//! 构建 Discord Webhook 的 HTTP/1.1 请求（带封面图时为 multipart，否则为 JSON），
//! 经直连或代理建立连接（HTTPS 时套 TLS）后写出请求并读取结果。
//!
//! Builds the Discord webhook HTTP/1.1 request (multipart with a cover image, JSON
//! otherwise), connects directly or through a proxy (wrapped in TLS for HTTPS), writes the
//! request and reads the result.

use super::outcome::{SendError, finish_response};
use crate::http::write_multipart_with_progress;
use crate::net::{parse_url, tcp_connect};
use crate::tls::tls_wrap;
use pp_utils::{PROGRESS_SCALE, format_speed};
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::time::Instant;

/// 执行一次 Discord Webhook 请求（含封面图或纯文字）。
/// 请求完整写出之前的错误都是 NotDelivered；之后的错误按 [`finish_response`] 分类。
///
/// Perform a single Discord webhook request (with cover image or text only).
/// Errors before the request is fully written are NotDelivered; later errors are classified
/// by [`finish_response`].
///
/// Params：
/// - `webhook_url` (`&str`)：Discord Webhook URL / Discord webhook URL
/// - `proxy` (`&str`)：代理地址（空串表示直连） / Proxy address (empty for a direct connection)
/// - `bot_name` (`&str`)：Bot 显示名称 / Bot display name
/// - `content` (`&str`)：消息正文 / Message content
/// - `cover` (`Option<&PathBuf>`)：封面图路径；`None` 时发送纯文字消息 / Cover image path; `None` sends a text-only message
pub(crate) fn send_once(
	webhook_url: &str,
	proxy: &str,
	bot_name: &str,
	content: &str,
	cover: Option<&PathBuf>,
) -> Result<(), SendError> {
	let (host, port, path) = parse_url(webhook_url).map_err(SendError::NotDelivered)?;
	let is_https = port == 443;

	if let Some(img_path) = cover {
		let img_bytes = fs::read(img_path)
			.map_err(|e| SendError::NotDelivered(format!("Failed to read cover image: {}", e)))?;
		let img_name = img_path
			.file_name()
			.and_then(|n| n.to_str())
			.unwrap_or("cover.jpg")
			.to_string();
		let mime = if img_name.ends_with(".png") {
			"image/png"
		} else if img_name.ends_with(".webp") {
			"image/webp"
		} else {
			"image/jpeg"
		};

		let payload_json =
			serde_json::json!({ "username": bot_name, "content": content }).to_string();
		let boundary = "----RustBoundary7f3a9b2c";

		// 构建 multipart 前缀（payload_json 部分 + 文件头）
		// Build the multipart prefix (payload_json part + file header)
		let mut pre_file: Vec<u8> = Vec::new();
		let pj_header = format!(
			"--{b}\r\nContent-Disposition: form-data; name=\"payload_json\"\r\nContent-Type: application/json\r\n\r\n",
			b = boundary
		);
		pre_file.extend_from_slice(pj_header.as_bytes());
		pre_file.extend_from_slice(payload_json.as_bytes());
		pre_file.extend_from_slice(b"\r\n");
		let file_header = format!(
			"--{b}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{n}\"\r\nContent-Type: {m}\r\n\r\n",
			b = boundary,
			n = img_name,
			m = mime
		);
		pre_file.extend_from_slice(file_header.as_bytes());

		// 构建 multipart 结束边界 / Build the multipart closing boundary
		let mut post_file: Vec<u8> = Vec::new();
		post_file.extend_from_slice(b"\r\n");
		post_file.extend_from_slice(format!("--{}--\r\n", boundary).as_bytes());

		let body_len = pre_file.len() + img_bytes.len() + post_file.len();
		let content_type = format!("multipart/form-data; boundary={}", boundary);

		// 构建 HTTP 请求头 / Build the HTTP request header
		let http_header = format!(
			"POST {path} HTTP/1.1\r\nHost: {host}\r\nContent-Type: {ct}\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n",
			path = path,
			host = host,
			ct = content_type,
			len = body_len
		);

		println!("PROGRESS:0/{}", PROGRESS_SCALE);
		let upload_start = Instant::now();

		let tcp = tcp_connect(&host, port, proxy).map_err(SendError::NotDelivered)?;

		if is_https {
			let mut tls = tls_wrap(tcp, &host).map_err(SendError::NotDelivered)?;
			write_multipart_with_progress(
				&mut tls,
				http_header.as_bytes(),
				&pre_file,
				&img_bytes,
				&post_file,
			)
			.map_err(|e| SendError::NotDelivered(format!("write failed: {}", e)))?;
			let elapsed = upload_start.elapsed();
			if elapsed.as_secs_f64() > 0.0 {
				println!(
					"STATUS:{}",
					format_speed(body_len as f64 / elapsed.as_secs_f64())
				);
			}
			finish_response(&mut tls)?;
		} else {
			let mut tcp = tcp;
			write_multipart_with_progress(
				&mut tcp,
				http_header.as_bytes(),
				&pre_file,
				&img_bytes,
				&post_file,
			)
			.map_err(|e| SendError::NotDelivered(format!("write failed: {}", e)))?;
			let elapsed = upload_start.elapsed();
			if elapsed.as_secs_f64() > 0.0 {
				println!(
					"STATUS:{}",
					format_speed(body_len as f64 / elapsed.as_secs_f64())
				);
			}
			finish_response(&mut tcp)?;
		}
	} else {
		// 无封面图：纯文字消息，用 ureq 发送即可
		// No cover image: text-only message, sending it via ureq is enough
		let payload = serde_json::json!({ "username": bot_name, "content": content }).to_string();
		let body_len = payload.len();
		let http_header = format!(
			"POST {path} HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n",
			path = path,
			host = host,
			len = body_len
		);
		let tcp = tcp_connect(&host, port, proxy).map_err(SendError::NotDelivered)?;
		if is_https {
			let mut tls = tls_wrap(tcp, &host).map_err(SendError::NotDelivered)?;
			tls.write_all(http_header.as_bytes())
				.map_err(|e| SendError::NotDelivered(format!("write: {}", e)))?;
			tls.write_all(payload.as_bytes())
				.map_err(|e| SendError::NotDelivered(format!("write: {}", e)))?;
			tls.flush()
				.map_err(|e| SendError::NotDelivered(format!("flush: {}", e)))?;
			finish_response(&mut tls)?;
		} else {
			let mut tcp = tcp;
			tcp.write_all(http_header.as_bytes())
				.map_err(|e| SendError::NotDelivered(format!("write: {}", e)))?;
			tcp.write_all(payload.as_bytes())
				.map_err(|e| SendError::NotDelivered(format!("write: {}", e)))?;
			tcp.flush()
				.map_err(|e| SendError::NotDelivered(format!("flush: {}", e)))?;
			finish_response(&mut tcp)?;
		}
	}
	Ok(())
}
