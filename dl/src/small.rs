//! 小文件下载：单发 GET 的文本获取（校验文件等）。
//! Small-file download: single-shot text fetching (checksum files etc).
//!
//! 与分块引擎刻意分离：几十字节的校验文件走 probe/分块/缓存是杀鸡用
//! 牛刀，但「同一 HTTP 栈、同一代理语义」保持一致——调用方不会因文件
//! 大小而被迫维护两套客户端。
//! Deliberately separate from the chunked engine: running probe/chunking/
//! caching for a few dozen bytes of checksum would be overkill, yet the
//! HTTP stack and proxy semantics stay identical — callers never maintain
//! two client stacks just because file sizes differ.

use std::io::Read;
use std::time::Duration;

/// 下载小文本文件（重试 3 次，响应体上限 1MB 防异常）。
/// Download a small text file (3 retries, 1MB body cap against aberrations).
///
/// Params：
/// - `agent` (`&ureq::Agent`)：HTTP 客户端（与分块引擎同一构造）/
///   HTTP client (same construction as the chunked engine)
/// - `url` (`&str`)：下载地址 / Download URL
///
/// 返回：文本内容；网络错误/非 2xx/超上限均为 Err /
/// The text content; network errors, non-2xx and cap overflow all yield Err
pub(crate) fn download_text(agent: &ureq::Agent, url: &str) -> Result<String, String> {
	const BODY_CAP: u64 = 1024 * 1024;
	let mut last_err = String::new();
	for attempt in 1..=3u32 {
		match agent.get(url).call() {
			Ok(resp) => {
				let mut body = String::new();
				match resp
					.into_body()
					.into_reader()
					.take(BODY_CAP)
					.read_to_string(&mut body)
				{
					Ok(_) => return Ok(body),
					Err(e) => last_err = format!("读取响应失败 / read failed: {}", e),
				}
			}
			Err(e) => {
				last_err = format!("请求失败 / request failed: {}", e);
			}
		}
		if attempt < 3 {
			std::thread::sleep(Duration::from_millis(600 * attempt as u64));
		}
	}
	Err(last_err)
}
