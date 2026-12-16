//! 分块方案与分块下载 worker。
//! Chunk planning and the chunk download worker.

use std::io::{Read, Write};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use crate::Events;

/// 单线程块的最小目标大小：小于此值不拆分多线程 /
/// Minimum target size per chunk thread: no split below this
pub(crate) const CHUNK_TARGET: u64 = 4 * 1024 * 1024;

/// 最大并行线程数（CDN 连接的礼貌上限）/
/// Maximum parallel threads (a politeness ceiling for CDN connections)
pub(crate) const MAX_THREADS: u64 = 8;

/// 每次连接读取的块大小 /
/// Read block size per connection
const IO_BLOCK: usize = 64 * 1024;

/// 单分块的最大连接重试次数（续传使重试代价极低）/
/// Maximum connection retries per chunk (resumability keeps retries cheap)
const CHUNK_RETRIES: u32 = 6;

/// 中止响应式退避的睡眠粒度 /
/// Sleep granularity for abort-responsive backoff
const BACKOFF_TICK: Duration = Duration::from_millis(250);

/// 计算分块方案：`(块数, 每块字节数)`。
/// Compute the chunk plan: `(chunk count, bytes per chunk)`.
///
/// 均等切分（末块吃余数）；不支持 Range 时恒为单块。
/// Evenly split (the last chunk absorbs the remainder); a single chunk when
/// Range is unsupported.
///
/// Params：
/// - `total` (`u64`)：总字节数 / Total bytes
/// - `ranges` (`bool`)：服务器是否支持 Range / Whether the server supports Range
pub(crate) fn chunk_plan(total: u64, ranges: bool) -> (u64, u64) {
	if !ranges || total == 0 {
		return (1, total);
	}
	let n = total.div_ceil(CHUNK_TARGET).clamp(1, MAX_THREADS);
	(n, total.div_ceil(n))
}

/// worker 内写一行日志的便捷宏（锁失败静默丢弃——日志不该杀死下载）/
/// Convenience macro for one log line inside workers (lock failure is
/// silently dropped — logging must never kill a download)
macro_rules! wlog {
	($events:expr, $($arg:tt)*) => {
		if let Ok(mut guard) = $events.lock() {
			guard.log(&format!($($arg)*));
		}
	};
}

/// 分块下载线程：独立连接 + Range 续传，进度写共享计数器。
/// Chunk download worker: independent connection + Range resume, progress in
/// the shared counter.
///
/// 重试语义：每次重连重新测量 part 文件长度作为已下载量——文件长度即真理，
/// 崩溃无论发生在何时都无损。不支持 Range 时（单流降级）重连必须截断重下，
/// 否则流拼接错乱。
/// Retry semantics: every reconnect re-measures the part file length as the
/// downloaded amount — the file length is the truth, so crashes at any moment
/// are lossless. Without Range support (single-stream degradation) reconnects
/// must truncate and restart, or the stream splice would corrupt.
///
/// Params：
/// - `idx` (`u64`)：分块序号 / Chunk index
/// - `url` (`&str`)：下载地址 / Download URL
/// - `agent` (`&ureq::Agent`)：HTTP 客户端（克隆共享连接池）/ HTTP client
/// - `range_start` (`u64`)：块起始字节（含）/ Chunk start byte (inclusive)
/// - `len` (`u64`)：块字节数 / Chunk length in bytes
/// - `part` (`&Path`)：part 文件路径 / Part file path
/// - `ranges` (`bool`)：服务器是否支持 Range / Whether the server supports Range
/// - `progress` (`&AtomicU64`)：本分块进度计数器（绝对字节数）/
///   Per-chunk progress counter (absolute bytes)
/// - `abort` (`&AtomicBool`)：中止标志 / Abort flag
/// - `first_err` (`&Mutex<Option<String>>`)：首错误槽 / First-error slot
/// - `events` (`&Mutex<&mut dyn Events + Send>`)：事件回调（线程共享）/
///   Event callbacks (shared across threads)
#[allow(clippy::too_many_arguments)]
pub(crate) fn download_chunk(
	idx: u64,
	url: &str,
	agent: &ureq::Agent,
	range_start: u64,
	len: u64,
	part: &Path,
	ranges: bool,
	progress: &AtomicU64,
	abort: &AtomicBool,
	first_err: &Mutex<Option<String>>,
	events: &Mutex<&mut (dyn Events + Send)>,
) {
	// 重试语义：只有「连续零进展」的尝试才计数——断线网络每次重连通常都能
	// 推进若干字节，这种网络不该触顶放弃；真正永久停滞的兜底由调用方的
	// 停滞看门狗负责 / Retry semantics: only consecutive zero-progress
	// attempts count — on a flaky network each reconnect usually advances
	// some bytes, which must not burn the budget; the backstop for a truly
	// permanent stall is the caller's staleness watchdog
	let mut failures = 0u32;
	loop {
		// 文件长度即已下载量 / The file length is the downloaded amount
		let mut have = std::fs::metadata(part).map(|m| m.len()).unwrap_or(0);
		if have >= len {
			progress.store(len, Ordering::Relaxed);
			return;
		}
		if abort.load(Ordering::Relaxed) {
			return;
		}
		if failures >= CHUNK_RETRIES {
			let mut slot = first_err.lock().unwrap();
			if slot.is_none() {
				*slot = Some(format!(
					"分块 {} 连续 {} 次尝试零进展 / chunk {} made zero progress across {} consecutive attempts",
					idx, CHUNK_RETRIES, idx, CHUNK_RETRIES
				));
			}
			return;
		}
		if failures > 0 {
			let backoff = (1u64 << (failures - 1)).min(16) * 1000;
			wlog!(
				events,
				"chunk {} retry {}/{} in {}ms",
				idx,
				failures,
				CHUNK_RETRIES,
				backoff
			);
			// 退避期间响应中止 / Abort-responsive backoff
			let mut slept = 0u64;
			while slept < backoff && !abort.load(Ordering::Relaxed) {
				std::thread::sleep(BACKOFF_TICK);
				slept += BACKOFF_TICK.as_millis() as u64;
			}
			if abort.load(Ordering::Relaxed) {
				return;
			}
		}

		// 打开写入端：续传模式追加（文件长度即进度）；单流降级模式恒截断
		// （流从头再来，part 中的旧内容毫无价值）/
		// Open the writer: append in resume mode (the file length is the
		// progress); always truncate in single-stream degradation (the stream
		// restarts from byte zero — stale part content is worthless)
		let file = match std::fs::OpenOptions::new()
			.create(true)
			.write(true)
			.append(ranges)
			.truncate(!ranges)
			.open(part)
		{
			Ok(f) => f,
			Err(e) => {
				wlog!(events, "chunk {} open part failed: {}", idx, e);
				continue;
			}
		};
		// 打开决策完成后重新测量（ranges 模式为续传点；单流模式恒为 0）/
		// Re-measure after the open decision (the resume point in ranges
		// mode; always 0 in single-stream mode)
		let mut file = file;
		have = if ranges {
			file.metadata().map(|m| m.len()).unwrap_or(0)
		} else {
			0
		};
		// 本轮尝试的起始进度（用于判定零进展）——必须在打开/截断决策之后
		// 捕获：单流模式的「进展」只能是本连接实际写入的字节 /
		// Progress at this attempt's start (for the zero-progress verdict) —
		// must be captured after the open/truncate decision: in single-stream
		// mode "progress" can only mean bytes written by this connection
		let have_at_start = have;
		// Range 请求的 base 随本次连接的续传点确定 /
		// The Range request base follows this connection's resume point
		progress.store(have, Ordering::Relaxed);

		let mut req = agent.get(url).header("Accept", "application/octet-stream");
		if ranges {
			req = req.header(
				"Range",
				format!("bytes={}-{}", range_start + have, range_start + len - 1),
			);
		}

		let resp = match req.call() {
			Ok(r) => r,
			Err(e) => {
				wlog!(events, "chunk {} connect error: {}", idx, e);
				failures += 1; // 连接失败必零进展 / connect failure is zero progress by definition
				continue;
			}
		};

		let status = resp.status().as_u16();
		let expect = if ranges { 206 } else { 200 };
		if status != expect {
			failures += 1; // 状态错误零进展 / status errors are zero progress
			wlog!(events, "chunk {} unexpected status {}", idx, status);
			// 状态码错误重试无意义（404/403 等不会自愈）——除非是可重试的
			// 5xx。保守起见统一交给重试上限裁决 /
			// Status errors rarely self-heal (404/403) — except retriable 5xx.
			// Conservatively leave the verdict to the retry cap
			continue;
		}

		// 流式写入：读到网络错误就续传重连 /
		// Streaming writes: a read error triggers a resumable reconnect
		let mut reader = resp.into_body().into_reader();
		let mut buf = vec![0u8; IO_BLOCK];
		let mut connection_broken = false;
		loop {
			if abort.load(Ordering::Relaxed) {
				return;
			}
			match reader.read(&mut buf) {
				Ok(0) => break, // 流结束 / end of stream
				Ok(n) => {
					if let Err(e) = file.write_all(&buf[..n]) {
						wlog!(events, "chunk {} write error: {}", idx, e);
						connection_broken = true;
						break;
					}
					have += n as u64;
					progress.store(have, Ordering::Relaxed);
					if have >= len {
						break;
					}
				}
				Err(e) => {
					wlog!(
						events,
						"chunk {} read error at {}/{}: {}",
						idx,
						have,
						len,
						e
					);
					connection_broken = true;
					break;
				}
			}
		}
		// flush 尽力而为——即使崩溃，文件长度仍是正确字节数 /
		// best-effort flush — even after a crash the file length reflects
		// correct bytes only
		let _ = file.flush();

		// 进展结算：本轮哪怕只前进一个字节也复位计数；零进展才累积 /
		// Progress settlement: advancing even a single byte resets the
		// counter; only zero progress accumulates
		if have > have_at_start {
			failures = 0;
		} else {
			failures += 1;
		}

		if !connection_broken && have >= len {
			progress.store(len, Ordering::Relaxed);
			wlog!(events, "chunk {} complete ({}/{} bytes)", idx, len, len);
			return;
		}
	}
}
