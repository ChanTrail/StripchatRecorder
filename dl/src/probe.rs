//! 下载探测：总大小与 Range 支持判定。
//! Download probing: total size and Range support detection.

use std::time::Duration;

use crate::Events;

/// 探测总大小与 Range 支持：GET `Range: bytes=0-0`。
/// Probe the total size and Range support: GET `Range: bytes=0-0`.
///
/// 206 → 从 Content-Range 解析总大小（支持分块）；200 → 服务器忽略 Range
/// （退化为单流，无续传）。probe 重试 3 次——它是后续一切的前提。
/// 206 → parse the total from Content-Range (chunking supported); 200 → the
/// server ignores Range (degrade to single-stream, no resume). The probe is
/// retried 3 times — everything else depends on it.
///
/// Params：
/// - `agent` (`&ureq::Agent`)：HTTP 客户端 / HTTP client
/// - `url` (`&str`)：下载地址 / Download URL
/// - `events` (`&mut dyn Events`)：事件回调 / Event callbacks
///
/// 返回：`(总大小, 是否支持分块)` / `(total size, whether chunking is supported)`
pub(crate) fn probe(
	agent: &ureq::Agent,
	url: &str,
	events: &mut (dyn Events + Send),
) -> Result<(u64, bool), String> {
	let mut last_err = String::new();
	for attempt in 1..=3u32 {
		match agent
			.get(url)
			.header("Range", "bytes=0-0")
			.header("Accept", "application/octet-stream")
			.call()
		{
			Ok(resp) => {
				let status = resp.status().as_u16();
				if status == 206 {
					// Content-Range: bytes 0-0/TOTAL
					let total = resp
						.headers()
						.get("content-range")
						.and_then(|v| v.to_str().ok())
						.and_then(|v| v.rsplit('/').next())
						.and_then(|v| v.trim().parse::<u64>().ok());
					if let Some(total) = total {
						events.log(&format!(
							"probe ok: total {} bytes, ranges supported",
							total
						));
						return Ok((total, true));
					}
					last_err = "Content-Range 头无法解析 / unparseable Content-Range".to_string();
				} else if status == 200 {
					// 服务器忽略 Range：取 Content-Length，退化为单流 /
					// The server ignored Range: take Content-Length and
					// degrade to single-stream
					let total = resp
						.headers()
						.get("content-length")
						.and_then(|v| v.to_str().ok())
						.and_then(|v| v.trim().parse::<u64>().ok())
						.unwrap_or(0);
					if total > 0 {
						events.log(&format!(
							"probe ok: total {} bytes, NO range support — single stream",
							total
						));
						return Ok((total, false));
					}
					last_err = "无 Content-Length / missing Content-Length".to_string();
				} else {
					last_err = format!("probe 状态码异常 / unexpected probe status {}", status);
				}
			}
			Err(e) => {
				last_err = format!("probe 请求失败 / probe request failed: {}", e);
			}
		}
		events.log(&format!("probe attempt {} failed: {}", attempt, last_err));
		if attempt < 3 {
			std::thread::sleep(Duration::from_millis(800 * attempt as u64));
		}
	}
	Err(last_err)
}
