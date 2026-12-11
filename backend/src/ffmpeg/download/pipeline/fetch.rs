//! 压缩包获取：校验文件 + 分段/单流下载 / Archive Fetching: Checksum + Segmented/Single-Stream Download
//!
//! 安装流水线的网络获取阶段（由 [`super::install::install_inner`] 编排调用）：
//! - [`fetch_checksum`]：拉取并解析 `.sha256` 校验文件，拿不到或解析不出哈希
//!   都视为失败
//! - [`download_archive`]：`Range: bytes=0-0` 分段探测 → 服务器接受分段且体积
//!   够大走并行分段下载（完成后整文件算哈希），否则回落边下边算哈希的单流
//!   下载；两条路径都以 0%/100% 与节流中间进度广播 `Downloading` 事件
//!
//! The network-fetch phase of the install pipeline (orchestrated by
//! [`super::install::install_inner`]):
//! - [`fetch_checksum`]: fetch and parse the `.sha256` checksum file —
//!   unfetchable or unparseable both count as failure
//! - [`download_archive`]: `Range: bytes=0-0` probe → parallel segmented
//!   download when the server honors ranges and the payload is large enough
//!   (hashing the finished file), otherwise the single-stream fallback hashing
//!   inline; both paths broadcast `Downloading` events at 0 %/100 % plus
//!   throttled progress in between

use super::super::PARALLEL_MIN_BYTES;
use super::super::net::{content_range_total, download_parts, hash_file};
use super::super::progress::emit_progress;
use super::super::release::parse_sha256_file;
use crate::core::emitter::Emitter;
use crate::core::error::{AppError, Result};
use crate::ffmpeg::{FFmpegKind, FFmpegProgress, FFmpegStateStore};
use std::path::Path;
use std::sync::Arc;

/// 拉取并解析 `.sha256` 校验文件，返回小写十六进制的期望哈希；
/// 拿不到或解析不出哈希都视为失败。
///
/// Fetch and parse the `.sha256` checksum file, returning the expected hash as
/// lowercase hex; unfetchable or unparseable both count as failure.
///
/// Params：
/// - `client` (`&reqwest::Client`)：下载用 HTTP 客户端（整体超时按下载场景配置） /
///   The download HTTP client (overall timeout configured for downloads)
/// - `checksum_url` (`String`)：校验文件 URL（已套用社区镜像；所有权随调用转移，
///   调用方此后不再使用）/ Checksum file URL (community mirror already applied;
///   ownership moves with the call — the caller does not use it afterwards)
pub(super) async fn fetch_checksum(
	client: &reqwest::Client,
	checksum_url: String,
) -> Result<String> {
	// 先取校验文件：拿不到或解析不出哈希都视为失败
	// Fetch the checksum first: unfetchable or unparseable both count as failure
	let checksum_resp = client
		.get(&checksum_url)
		.send()
		.await
		.map_err(|e| AppError::Other(format!("获取 FFmpeg 校验文件失败: {}", e)))?;
	if !checksum_resp.status().is_success() {
		return Err(AppError::Other(format!(
			"获取 FFmpeg 校验文件失败: HTTP {}",
			checksum_resp.status()
		)));
	}
	let checksum_text = checksum_resp
		.text()
		.await
		.map_err(|e| AppError::Other(format!("读取 FFmpeg 校验文件失败: {}", e)))?;
	let expected_sha = parse_sha256_file(&checksum_text)
		.ok_or_else(|| AppError::Other("FFmpeg 校验文件内容无效".to_string()))?;
	Ok(expected_sha)
}

/// 把压缩包下载到 `archive_path` 并返回实际 sha256（小写十六进制）：
/// 先 `Range: bytes=0-0` 探测——服务器接受分段时 `Content-Range` 顺带给出总大小，
/// 体积够大就走并行分段下载；不接受则回落单流。两条路径起点与终点都广播
/// `Downloading` 进度，中间进度按各自策略节流。
///
/// Download the archive to `archive_path` and return its actual sha256
/// (lowercase hex): probe with `Range: bytes=0-0` first — a range-aware server
/// also reveals the total size via `Content-Range`, and a large enough payload
/// takes the parallel segmented path; anything else falls back to the single
/// stream. Both paths broadcast `Downloading` at the start and end, with
/// intermediate progress throttled per path.
///
/// Params：
/// - `kind` (`FFmpegKind`)：安装/更新种类（进度事件措辞） / Install/update kind (progress wording)
/// - `client` (`&reqwest::Client`)：下载用 HTTP 客户端 / The download HTTP client
/// - `archive_url` (`String`)：压缩包 URL（已套用社区镜像；所有权随调用转移，
///   调用方此后不再使用）/ Archive URL (community mirror already applied;
///   ownership moves with the call — the caller does not use it afterwards)
/// - `archive_path` (`&Path`)：下载落盘路径（`tools/.download/` 之下） /
///   Destination path (under `tools/.download/`)
/// - `store` (`&FFmpegStateStore`)：进度状态存储 / Progress state store
/// - `emitter` (`&Arc<dyn Emitter>`)：SSE 事件广播器 / SSE event emitter
pub(super) async fn download_archive(
	kind: FFmpegKind,
	client: &reqwest::Client,
	archive_url: String,
	archive_path: &Path,
	store: &FFmpegStateStore,
	emitter: &Arc<dyn Emitter>,
) -> Result<String> {
	use futures_util::StreamExt;
	use sha2::{Digest, Sha256};
	use tokio::io::AsyncWriteExt;

	// 分段探测：`Range: bytes=0-0`——服务器接受分段时 `Content-Range` 顺带
	// 给出总大小，体积够大就走并行分段下载；不接受则回落单流（探测响应体
	// 未读即丢弃，浪费极少）。探测失败同样回落，真正的错误由下面的 GET 报出。
	// Range probe (`bytes=0-0`): a range-aware server also reveals the total
	// size via `Content-Range`, and a large enough payload takes the parallel
	// segmented path; anything else falls back to the single stream (the probe
	// body is dropped unread, wasting almost nothing). A failed probe falls
	// back too — the GET below reports the real error.
	let probe = client
		.get(&archive_url)
		.header(reqwest::header::RANGE, "bytes=0-0")
		.send()
		.await;
	let (ranged, probe_total) = match &probe {
		Ok(r) if r.status() == reqwest::StatusCode::PARTIAL_CONTENT => {
			(true, content_range_total(r.headers()).unwrap_or(0))
		}
		Ok(r) => (false, r.content_length().unwrap_or(0)),
		Err(_) => (false, 0),
	};
	drop(probe);

	let downloaded: u64;
	let total: u64;
	let actual_sha: String;

	if ranged && probe_total >= PARALLEL_MIN_BYTES {
		// 并行分段下载：8 路 Range 请求写预分配文件的对应区段；完成后整文件
		// 再算哈希（分段无法边下边算全局哈希）
		// Parallel segmented download: 8 Range requests write their slices of
		// the preallocated file; the hash runs over the finished file
		// (segments cannot update one global hash mid-flight)
		total = probe_total;
		emit_progress(
			store,
			emitter,
			FFmpegProgress::Downloading {
				kind,
				downloaded: 0,
				total,
				pct: Some(0),
			},
		);
		downloaded = download_parts(
			kind,
			client,
			&archive_url,
			archive_path,
			total,
			store,
			emitter,
		)
		.await?;
		actual_sha = hash_file(archive_path).await?;
	} else {
		// 单流下载：一条流边下边算哈希（服务器不接受分段或体积太小的回落）
		// Single stream: hash inline while streaming (fallback when ranges are
		// not honored or the payload is too small)
		let resp = client
			.get(&archive_url)
			.send()
			.await
			.map_err(|e| AppError::Other(format!("下载 FFmpeg 失败: {}", e)))?;
		if !resp.status().is_success() {
			return Err(AppError::Other(format!(
				"下载 FFmpeg 失败: HTTP {}",
				resp.status()
			)));
		}

		total = resp.content_length().unwrap_or(0);
		emit_progress(
			store,
			emitter,
			FFmpegProgress::Downloading {
				kind,
				downloaded: 0,
				total,
				pct: if total > 0 { Some(0) } else { None },
			},
		);

		let mut file = tokio::fs::File::create(&archive_path)
			.await
			.map_err(|e| AppError::Other(format!("创建下载临时文件失败: {}", e)))?;
		let mut hasher = Sha256::new();
		let mut fetched: u64 = 0;

		// 节流：total 已知时每 1% 或 200ms 广播；未知时每 512KB 或 200ms 广播
		// Throttle: broadcast every 1% or 200ms (known total), or every 512KB or 200ms (unknown)
		const THROTTLE_MS: u128 = 200;
		const BYTES_THRESHOLD: u64 = 512 * 1024;
		let mut last_emit = std::time::Instant::now();
		let mut last_pct: Option<u8> = if total > 0 { Some(0) } else { None };
		let mut last_emit_bytes: u64 = 0;

		let mut stream = resp.bytes_stream();
		while let Some(chunk) = stream.next().await {
			let bytes = chunk.map_err(|e| AppError::Other(format!("下载 FFmpeg 中断: {}", e)))?;
			file.write_all(&bytes)
				.await
				.map_err(|e| AppError::Other(format!("写入下载临时文件失败: {}", e)))?;
			hasher.update(&bytes);
			fetched += bytes.len() as u64;

			let pct = (fetched * 100).checked_div(total).map(|r| r.min(100) as u8);
			let elapsed = last_emit.elapsed().as_millis() >= THROTTLE_MS;
			let pct_changed = pct != last_pct;
			let bytes_threshold = total == 0 && (fetched - last_emit_bytes) >= BYTES_THRESHOLD;
			if elapsed || pct_changed || bytes_threshold {
				emit_progress(
					store,
					emitter,
					FFmpegProgress::Downloading {
						kind,
						downloaded: fetched,
						total,
						pct,
					},
				);
				last_emit = std::time::Instant::now();
				last_pct = pct;
				last_emit_bytes = fetched;
			}
		}
		file.flush()
			.await
			.map_err(|e| AppError::Other(format!("写入下载临时文件失败: {}", e)))?;
		drop(file);

		downloaded = fetched;
		actual_sha = hasher
			.finalize()
			.iter()
			.map(|b| format!("{:02x}", b))
			.collect::<String>();
	}

	emit_progress(
		store,
		emitter,
		FFmpegProgress::Downloading {
			kind,
			downloaded,
			total,
			pct: if total > 0 { Some(100) } else { None },
		},
	);

	Ok(actual_sha)
}
