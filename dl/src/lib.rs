//! 分块续传下载引擎（纯 Rust：多线程分块 + 断点续传）。
//! Chunked download engine (pure Rust: multi-threaded chunking + resumability).
//!
//! 本 crate 是 updater（更新包）与 backend（FFmpeg）共用的同一实现，经
//! [`Events`] 回调与上层解耦：进度帧、日志行、中止判定全部由调用方注入。
//! 阻塞式 API——tokio 调用方应 `spawn_blocking`。
//!
//! This crate is the single implementation shared by the updater (update
//! packages) and the backend (FFmpeg), decoupled from upper layers through
//! the [`Events`] callbacks: progress frames, log lines and abort verdicts
//! are all injected by the caller. The API is blocking — tokio callers
//! should use `spawn_blocking`.
//!
//! 架构说明 / Architecture:
//! - HTTP 栈：ureq 阻塞式客户端（无 tokio）+ rustls/ring TLS——全链路纯 Rust，
//!   无系统 curl 依赖，全平台行为一致。socks5/http 代理由 ureq 原生处理
//!   HTTP stack: the ureq blocking client (no tokio) + rustls/ring TLS — pure
//!   Rust end to end, no system curl dependency, consistent behavior across
//!   platforms. socks5/http proxies are handled natively by ureq
//! - 多线程分块：探测确认 Range 支持后按总大小自适应 1~8 线程，每线程独立
//!   连接下载自己的连续区间（GitHub 资产 CDN 支持 Range；镜像站不支持时
//!   自动退化单流）
//!   Multi-threaded chunking: after probing Range support, 1–8 threads are
//!   chosen adaptively from the total size, each streaming its own contiguous
//!   range over an independent connection (GitHub's asset CDN supports Range;
//!   mirror sites without it degrade to a single stream automatically)
//! - 断点续传：分块写入调用方指定缓存目录的 part 文件——**文件长度即精确
//!   进度**，进程崩溃、外层重试、用户重试整轮下载均可无损续传；meta.json
//!   校验 url+total，不匹配则清空重下
//!   Resumability: chunks land in part files inside the caller-specified cache
//!   directory — **the file length is the exact progress**, so process crashes,
//!   outer retries and even whole new download attempts resume losslessly;
//!   meta.json validates url+total, wiping and restarting on mismatch
//! - 进度上报：分块内存计数聚合（不轮询文件大小），主循环 250ms 一帧
//!   Progress reporting: in-memory per-chunk counters are aggregated (no
//!   file-size polling) in a 250ms frame loop
//! - 中止：[`Events::should_abort`] 每节拍轮询——atomic 标志 +
//!   `Agent::shutdown()` 立即中断所有在途读取，无需等待超时
//!   Abort: [`Events::should_abort`] polled every tick — atomic flag +
//!   `Agent::shutdown()` interrupting every in-flight read immediately,
//!   no waiting out timeouts

mod cache;
mod chunk;
mod concat;
mod engine;
mod hash;
mod probe;
mod small;

pub use engine::{download, download_text};
pub use hash::parse_sha256_file;

/// 下载尝试的最终结局 /
/// Final outcome of a download attempt
pub enum Outcome {
	/// 下载完成 / Download finished
	Ok,
	/// 失败（错误说明供上报与日志）/
	/// Failed (the description is for reporting and logs)
	Failed(String),
	/// 调用方经 [`Events::should_abort`] 中止——不是错误 /
	/// Aborted by the caller through [`Events::should_abort`] — not an error
	Aborted,
}

/// 下载事件回调：进度、日志与中止判定的注入点。
/// Download event callbacks: the injection point for progress, logging and
/// abort verdicts.
///
/// 实现必须为 `Send`——分块 worker 线程经 Mutex 共享回调对象。所有实现
/// 都应保持回调快速返回（一帧/一行量级），长时间阻塞会拖慢整体节拍。
/// Implementations must be `Send` — chunk worker threads share the callback
/// object through a Mutex. Keep callbacks fast (one frame / one line at a
/// time); long blocking drags the whole tick loop down.
pub trait Events {
	/// 进度帧（250ms 节拍）：已下载字节、总字节、滑窗速度（字节/秒）。
	/// 收尾保证一帧 `(total, total, 0)`。
	/// Progress frame (250ms tick): downloaded bytes, total bytes,
	/// sliding-window speed in bytes/sec. A final `(total, total, 0)` frame
	/// is guaranteed.
	///
	/// Params：
	/// - `downloaded` (`u64`)：已下载字节 / Downloaded bytes
	/// - `total` (`u64`)：总字节 / Total bytes
	/// - `speed` (`u64`)：约 3s 滑窗速率（字节/秒）/ ~3s sliding-window speed (B/s)
	fn progress(&mut self, downloaded: u64, total: u64, speed: u64);

	/// 一行日志（引擎内部关键事件：probe 结果、分块重试、续传命中等）/
	/// One log line (key internal events: probe results, chunk retries,
	/// resume hits, etc.)
	///
	/// Params：
	/// - `msg` (`&str`)：日志内容 / Log content
	fn log(&mut self, msg: &str);

	/// 中止判定（每 250ms 节拍轮询一次）：返回 true 引擎立即中断所有
	/// 在途连接并以 [`Outcome::Aborted`] 收场。默认实现永不中止。
	/// Abort verdict (polled once per 250ms tick): returning true makes the
	/// engine interrupt every in-flight connection immediately and finish as
	/// [`Outcome::Aborted`]. The default implementation never aborts.
	fn should_abort(&mut self) -> bool {
		false
	}
}
