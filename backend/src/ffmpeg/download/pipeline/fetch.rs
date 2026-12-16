//! 压缩包获取：校验文件 + 分段/单流下载 / Archive Fetching: Checksum + Segmented/Single-Stream Download
//!
//! 安装流水线的网络获取阶段（由 [`super::install::install_inner`] 编排调用）：
//!   都视为失败
//! - [`download_archive`]：`Range: bytes=0-0` 分段探测 → 服务器接受分段且体积
//!   够大走并行分段下载（完成后整文件算哈希），否则回落边下边算哈希的单流
//!   下载；两条路径都以 0%/100% 与节流中间进度广播 `Downloading` 事件
//!
//! The network-fetch phase of the install pipeline (orchestrated by
//! [`super::install::install_inner`]):
//!   unfetchable or unparseable both count as failure
//! - [`download_archive`]: `Range: bytes=0-0` probe → parallel segmented
//!   download when the server honors ranges and the payload is large enough
//!   (hashing the finished file), otherwise the single-stream fallback hashing
//!   inline; both paths broadcast `Downloading` events at 0 %/100 % plus
//!   throttled progress in between

use super::super::progress::emit_progress;
use crate::core::emitter::Emitter;
use crate::core::error::{AppError, Result};
use crate::ffmpeg::{FFmpegKind, FFmpegProgress, FFmpegStateStore};
use std::path::Path;
use std::sync::Arc;

/// 拉取并解析 `.sha256` 校验文件，返回小写十六进制的期望哈希；
/// 拿不到或解析不出哈希都视为失败。
///
/// 把压缩包下载到 `archive_path`（成功即返 `Ok(())`）：下载本体由
/// `stripchat-dl` 共享引擎接管——多线程分块 + 跨次断点续传（缓存固定在
/// `tools/.dl-cache`，刻意避开启动清理整目录清除的 `.download`）+
/// 拼接后 sha256 内建校验（不符连缓存一并清除）。进度帧经事件回调广播
/// `Downloading`（250ms 节拍；前端自行由字节增量推导速度）。
///
/// Download the archive to `archive_path` (`Ok(())` on success): the download
/// itself is taken over by the shared `stripchat-dl` engine — multi-threaded
/// chunking + cross-attempt resume (the cache lives at `tools/.dl-cache`,
/// deliberately clear of the startup cleanup that wipes `.download`
/// wholesale) + built-in sha256 verification after concatenation (a mismatch
/// wipes the cache with it). Progress frames broadcast `Downloading` through
/// the event callbacks (250ms cadence; the frontend derives speed from byte
/// deltas itself).
///
/// Params：
/// - `kind` (`FFmpegKind`)：安装/更新种类（进度事件措辞） / Install/update kind (progress wording)
/// - `proxy` (`Option<&str>`)：下载代理（社区通道）/ Download proxy (community channel)
/// - `archive_url` (`String`)：压缩包 URL（已套用社区镜像；所有权随调用转移，
///   调用方此后不再使用）/ Archive URL (community mirror already applied;
///   ownership moves with the call — the caller does not use it afterwards)
/// - `archive_path` (`&Path`)：下载落盘路径（`tools/.download/` 之下） /
///   Destination path (under `tools/.download/`)
/// - `expected_sha256` (`&str`)：期望 sha256（小写 hex，引擎拼接后校验） /
///   Expected sha256 (lowercase hex, verified by the engine post-concatenation)
/// - `store` (`&FFmpegStateStore`)：进度状态存储 / Progress state store
/// - `emitter` (`&Arc<dyn Emitter>`)：SSE 事件广播器 / SSE event emitter
pub(super) async fn download_archive(
	kind: FFmpegKind,
	proxy: Option<&str>,
	archive_url: String,
	archive_path: &Path,
	expected_sha256: &str,
	store: &FFmpegStateStore,
	emitter: &Arc<dyn Emitter>,
) -> Result<()> {
	use stripchat_dl::{Events, Outcome};

	// 引擎事件适配：进度帧 → FFmpegProgress 广播（前端自行由字节增量
	// 推导速度）；日志行 → tracing；FFmpeg 下载无中途取消语义，
	// should_abort 维持默认 false。持有 Arc 克隆而非引用——spawn_blocking
	// 要求 'static /
	// Engine event adaptation: progress frames → FFmpegProgress broadcast
	// (the frontend derives speed from byte deltas itself); log lines →
	// tracing; FFmpeg downloads have no mid-flight cancellation semantics,
	// so should_abort keeps the default false. Arc clones are owned rather
	// than borrowed — spawn_blocking requires 'static
	struct FfGlue {
		kind: FFmpegKind,
		store: FFmpegStateStore,
		emitter: Arc<dyn Emitter>,
	}
	impl Events for FfGlue {
		fn progress(&mut self, downloaded: u64, total: u64, _speed: u64) {
			// total 为零（理论边界）时无百分比 / no percentage at the
			// theoretical zero-total boundary
			let pct = (downloaded.min(total) * 100)
				.checked_div(total)
				.map(|v| v as u8);
			emit_progress(
				&self.store,
				&self.emitter,
				FFmpegProgress::Downloading {
					kind: self.kind,
					downloaded,
					total,
					pct,
				},
			);
		}
		fn log(&mut self, msg: &str) {
			tracing::info!("{}", crate::tl!("ffmpeg.downloadEngine", msg = msg));
		}
	}

	// 续传缓存目录：固定在 tools/.dl-cache——**刻意放在 .download 之外**：
	// 启动时的 cleanup_leftovers 会整目录清除 .download（其设计语义是
	// 清理中断安装的残骸），缓存若在其中，跨重启续传还没开始就被杀死。
	// meta.json 校验 url+total，跨版本跨平台不会串味；失效即清空重下，
	// 唯一泄漏场景是用户永不再下载 FFmpeg，代价有界可接受 /
	// Resume cache directory: fixed at tools/.dl-cache — **deliberately
	// outside .download**: cleanup_leftovers at startup wipes .download
	// wholesale (its design semantics is removing interrupted-install
	// debris), so a cache inside it would be killed before cross-restart
	// resume ever began. meta.json validates url+total so versions/platforms
	// never cross-contaminate; invalid caches are wiped and refetched — the
	// only leak scenario is a user never downloading FFmpeg again, a bounded
	// acceptable cost
	let cache_dir = crate::ffmpeg::paths::tools_dir().join(".dl-cache");

	let archive_path_owned = archive_path.to_path_buf();
	let proxy_owned = proxy.map(str::to_string);
	// 拥有化——spawn_blocking 要求 'static / owned — spawn_blocking
	// requires 'static
	let sha_owned = expected_sha256.to_string();
	let mut glue = FfGlue {
		kind,
		store: store.clone(),
		emitter: emitter.clone(),
	};
	let outcome = tokio::task::spawn_blocking(move || {
		stripchat_dl::download(
			&archive_url,
			proxy_owned.as_deref(),
			&archive_path_owned,
			&cache_dir,
			Some(sha_owned.as_str()),
			&mut glue,
		)
	})
	.await
	.map_err(|e| AppError::Other(crate::tl!("ffmpeg.downloadTaskFailed", error = e)))?;

	// sha256 校验已内建于引擎（拼接后流式比对，不符连缓存一并清除）/
	// sha256 verification is built into the engine (streaming comparison
	// after concatenation — a mismatch wipes the cache with it)
	match outcome {
		Outcome::Ok => Ok(()),
		Outcome::Failed(e) => Err(AppError::Other(crate::tl!(
			"ffmpeg.downloadFailed",
			error = e
		))),
		Outcome::Aborted => Err(AppError::Other(crate::tl!("ffmpeg.downloadAborted"))),
	}
}
