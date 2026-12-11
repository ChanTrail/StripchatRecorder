//! multipart 请求写出 / Multipart request writing
//!
//! 将 HTTP 请求头与 multipart body 直接写入 stream，图片数据按 32KB 分块写出，
//! 同时向 stdout 上报 `PROGRESS:` 进度与 `STATUS:` 速度。
//!
//! Writes the HTTP request header and multipart body directly onto the stream, sending
//! the image data in 32 KB chunks while reporting `PROGRESS:` and `STATUS:` (speed) on stdout.

use pp_utils::{PROGRESS_SCALE, format_speed};
use std::io::{self, Write};
use std::time::{Duration, Instant};

/// 将 multipart body 直接写入 stream，同时上报真实进度和速度。
/// 这是获得真实上传进度的关键：直接写入 TCP/TLS stream = 直接发送到网络。
///
/// Write the multipart body directly onto the stream while reporting real progress and speed.
/// This is the key to real upload progress: writing to the TCP/TLS stream = sending to the network.
///
/// Params：
/// - `stream` (`&mut dyn Write`)：目标 TCP/TLS 流 / Target TCP/TLS stream
/// - `header_bytes` (`&[u8]`)：HTTP 请求头 / HTTP request header
/// - `pre_file` (`&[u8]`)：multipart 文件字段之前的部分（payload_json + 文件头） /
///   Multipart part before the file field (payload_json + file header)
/// - `img_bytes` (`&[u8]`)：图片数据 / Image data
/// - `post_file` (`&[u8]`)：multipart 结束边界 / Multipart closing boundary
pub(crate) fn write_multipart_with_progress(
	stream: &mut dyn Write,
	header_bytes: &[u8], // HTTP 请求头 / HTTP request header
	pre_file: &[u8], // multipart 文件字段之前的部分（payload_json + 文件头） / part before the file field (payload_json + file header)
	img_bytes: &[u8], // 图片数据 / image data
	post_file: &[u8], // multipart 结束边界 / multipart closing boundary
) -> io::Result<()> {
	let total = (pre_file.len() + img_bytes.len() + post_file.len()) as u64;
	let mut done: u64 = 0;
	let mut last_reported: u64 = u64::MAX;
	let mut speed_bytes: u64 = 0;
	let mut speed_last = Instant::now();

	// 写 HTTP 头 / Write the HTTP header
	stream.write_all(header_bytes)?;

	// 写 multipart 前缀（payload_json + 文件头），不计入进度（很小）
	// Write the multipart prefix (payload_json + file header); not counted in progress (tiny)
	stream.write_all(pre_file)?;

	// 分块写入图片数据，实时上报进度 / Write the image data in chunks, reporting progress live
	/// 每次写出的块大小（32KB） / Size of each written chunk (32 KB)
	const CHUNK: usize = 32 * 1024; // 每块 32 KB / 32 KB per chunk
	let mut offset = 0usize;
	while offset < img_bytes.len() {
		let end = (offset + CHUNK).min(img_bytes.len());
		stream.write_all(&img_bytes[offset..end])?;
		let n = (end - offset) as u64;
		done += n;
		speed_bytes += n;
		offset = end;

		let scaled = ((done as u128 * PROGRESS_SCALE as u128) / total as u128)
			.min(PROGRESS_SCALE as u128) as u64;
		if scaled != last_reported {
			last_reported = scaled;
			println!("PROGRESS:{}/{}", scaled, PROGRESS_SCALE);
		}
		let elapsed = speed_last.elapsed();
		if elapsed >= Duration::from_secs(1) {
			let bps = speed_bytes as f64 / elapsed.as_secs_f64();
			println!("STATUS:{}", format_speed(bps));
			speed_bytes = 0;
			speed_last = Instant::now();
		}
	}

	// 写 multipart 结束边界 / Write the multipart closing boundary
	stream.write_all(post_file)?;
	stream.flush()?;
	Ok(())
}
