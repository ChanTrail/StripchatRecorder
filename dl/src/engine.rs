//! 下载编排：probe → 缓存校验 → 并行分块 → 拼接。
//! Download orchestration: probe → cache validation → parallel chunks →
//! concatenation.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::cache::{cache_valid, wipe_cache, write_meta};
use crate::chunk::{chunk_plan, download_chunk};
use crate::concat::concat_parts;
use crate::probe::probe;
use crate::small::download_text as small_download_text;
use crate::{Events, Outcome};

/// 进度上报与中止轮询的节拍间隔 /
/// Progress-reporting and abort-polling tick interval
const TICK: Duration = Duration::from_millis(250);

/// 安装 rustls 的 ring 进程级默认提供者（ureq 经 `CryptoProvider::get_default`
/// 拾取）。feature 并集后 rustls 仅编译 ring 一个提供者，此调用是双保险。
/// Install rustls's ring provider as the process-wide default (ureq picks it up
/// via `CryptoProvider::get_default`). Feature unification compiles ring as
/// rustls's only provider anyway — this call is belt and braces.
fn ensure_crypto_provider() {
	use std::sync::Once;
	static ONCE: Once = Once::new();
	ONCE.call_once(|| {
		// ring 被 rustls 标记弃用仅因其不含后量子算法——对本场景（即时传输
		// 加密）经典算法完全适当，而 aws-lc 会把 cmake/nasm 重编译链拖进
		// 这个刻意轻量的 crate /
		// ring is deprecated by rustls only for lacking post-quantum
		// algorithms — classical crypto is entirely appropriate here
		// (ephemeral transport encryption), while aws-lc would drag the
		// cmake/nasm build chain into this deliberately lightweight crate
		#[allow(deprecated)]
		let _ = rustls::crypto::ring::default_provider().install_default();
	});
}

/// 构建 ureq Agent：代理透传 + 超时配置。
/// Build the ureq agent: proxy passthrough + timeout configuration.
///
/// 超时取舍：只设 connect/resolve/per-read——**绝不能设 per-call/global**
/// （它们把响应体读取计入预算，大文件下载必被掐断）。per-read 兼作停滞
/// 检测：30s 无任何字节到达即判定连接死亡，触发续传重连。
/// Timeout tradeoffs: only connect/resolve/per-read are set — never
/// per-call/global (those count body streaming into the budget, killing any
/// large download). per-read doubles as stall detection: 30s without a single
/// byte marks the connection dead, triggering a resumable reconnect.
///
/// Params：
/// - `proxy` (`Option<&str>`)：可选代理 URL（socks5/http，原样透传）/
///   Optional proxy URL (socks5/http, passed verbatim)
fn build_agent(proxy: Option<&str>) -> Result<ureq::Agent, String> {
	ensure_crypto_provider();
	let mut builder = ureq::Agent::config_builder()
		.timeout_connect(Some(Duration::from_secs(30)))
		.timeout_resolve(Some(Duration::from_secs(15)))
		.timeout_per_read(Some(Duration::from_secs(30)))
		// 下载是纯字节流，不需要 gzip 解压层（且 Content-Length 必须与字节
		// 一一对应供 Range 计算）/
		// Downloads are raw byte streams — no gzip decoding layer (and
		// Content-Length must map 1:1 to bytes for Range math)
		.http_status_as_error(true);
	if let Some(p) = proxy {
		let proxy =
			ureq::Proxy::new(p).map_err(|e| format!("代理地址无效 / invalid proxy: {}", e))?;
		builder = builder.proxy(Some(proxy));
	}
	Ok(ureq::Agent::new_with_config(builder.build()))
}

/// 下载文件到 `dest`：多线程分块 + 断点续传（阻塞式）。
/// Download a file to `dest`: multi-threaded chunking + resumability
/// (blocking).
///
/// Params：
/// - `url` (`&str`)：下载地址 / Download URL
/// - `proxy` (`Option<&str>`)：可选代理 / Optional proxy
/// - `dest` (`&Path`)：最终输出路径 / Final output path
/// - `cache` (`&Path`)：续传缓存目录——**跨次续传要求该路径稳定**（调用方
///   按下载内容类别选定固定位置；meta.json 校验 url+total，异类下载共存
///   于同一目录不会串味，只会失效重下）/
///   Resume cache directory — **cross-attempt resume requires this path to be
///   stable** (callers pick a fixed location per download category; meta.json
///   validates url+total so different downloads sharing one directory do not
///   cross-contaminate — they simply miss and restart)
/// - `expected_sha256` (`Option<&str>`)：期望的 sha256（小写十六进制）——
///   拼接完成后流式校验，不匹配则**清空缓存**（损坏的分块绝不能留作续传
///   种子）并以失败收场；None 跳过校验（调用方拿不到校验文件的降级路径）/
///   Expected sha256 (lowercase hex) — verified streaming after
///   concatenation; a mismatch **wipes the cache** (corrupted chunks must
///   never survive as resume seeds) and finishes failed; None skips
///   verification (the caller's degradation path when no checksum file is
///   available)
/// - `events` (`&mut (dyn Events + Send)`)：事件回调 / Event callbacks
pub fn download(
	url: &str,
	proxy: Option<&str>,
	dest: &Path,
	cache: &Path,
	expected_sha256: Option<&str>,
	events: &mut (dyn Events + Send),
) -> Outcome {
	let agent = match build_agent(proxy) {
		Ok(a) => a,
		Err(e) => return Outcome::Failed(e),
	};

	// ── 1. 探测总大小与 Range 支持 / Probe total size and Range support ──
	let (total, ranges) = match probe(&agent, url, events) {
		Ok(r) => r,
		Err(e) => {
			return Outcome::Failed(format!("下载探测失败 / download probe failed: {}", e));
		}
	};
	if total == 0 {
		return Outcome::Failed("下载内容为空 / empty download".to_string());
	}

	// ── 2. 缓存校验（url+total 匹配才续用 part 文件）/
	// Cache validation (part files reusable only when url+total match)
	if let Err(e) = std::fs::create_dir_all(cache) {
		return Outcome::Failed(format!("创建下载缓存失败 / cache creation failed: {}", e));
	}
	if !cache_valid(cache, url, total) {
		events.log("cache miss or mismatch — starting fresh");
		wipe_cache(cache);
		write_meta(cache, url, total);
	} else {
		let resumed: u64 = (0..chunk_plan(total, ranges).0)
			.map(|i| {
				std::fs::metadata(cache.join(format!("part{}", i)))
					.map(|m| m.len())
					.unwrap_or(0)
			})
			.sum();
		if resumed > 0 {
			events.log(&format!(
				"resuming from cache: {} / {} bytes ({:.1}%)",
				resumed,
				total,
				resumed as f64 * 100.0 / total as f64
			));
		}
	}

	// ── 3. 分块方案与共享状态 / Chunk plan and shared state ──
	let (n_chunks, chunk_len) = chunk_plan(total, ranges);
	events.log(&format!(
		"download plan: {} chunk(s) x ~{} bytes, total {}",
		n_chunks, chunk_len, total
	));

	let counters: Arc<Vec<AtomicU64>> = Arc::new(
		(0..n_chunks)
			.map(|i| {
				let have = std::fs::metadata(cache.join(format!("part{}", i)))
					.map(|m| m.len())
					.unwrap_or(0);
				AtomicU64::new(have)
			})
			.collect(),
	);
	let abort = Arc::new(AtomicBool::new(false));
	let first_err: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

	// 事件回调经 Mutex 共享给 scoped worker——锁都是短时的（一帧/一行），
	// 无死锁面。引用本体移入 Mutex（而非重借用）：trait 对象的重借用生存期
	// 会被锚定到参数签名的完整生命周期，scope 之后的收尾帧/日志无法再用；
	// 移入后在 scope 结束经 into_inner 取回 / The event callbacks are shared
	// with scoped workers through a Mutex — all critical sections are short
	// (one frame/line), no deadlock surface. The reference itself moves into
	// the Mutex (rather than reborrowing): a trait-object reborrow anchors to
	// the full parameter lifetime, leaving the post-scope final frame/logging
	// unusable; after the scope ends the reference is recovered via
	// into_inner
	let events_cell = Mutex::new(events);
	let mut aborted = false;
	{
		let counters_ref = &counters;
		let abort_ref = &abort;
		let first_err_ref = &first_err;
		let events_ref = &events_cell;
		std::thread::scope(|s| {
			for i in 0..n_chunks {
				let agent = agent.clone();
				let part = cache.join(format!("part{}", i));
				let counter = &counters_ref[i as usize];
				let start = i * chunk_len;
				let len = chunk_len.min(total - start);
				s.spawn(move || {
					download_chunk(
						i,
						url,
						&agent,
						start,
						len,
						&part,
						ranges,
						counter,
						abort_ref,
						first_err_ref,
						events_ref,
					);
				});
			}

			// 节拍器：聚合进度 + 中止轮询 + 完成检测 /
			// Ticker: aggregate progress + abort polling + completion detection
			// 速度滑窗：~3s 内的字节增量/时间差——瞬时速率噪声大，
			// 全程平均又对降速不敏感 / Speed sliding window: byte delta over
			// ~3s divided by elapsed — instantaneous rates are noisy while
			// whole-run averages react too slowly to slowdowns
			let mut samples: std::collections::VecDeque<(std::time::Instant, u64)> =
				std::collections::VecDeque::new();
			loop {
				std::thread::sleep(TICK);
				let downloaded: u64 = counters_ref.iter().map(|c| c.load(Ordering::Relaxed)).sum();
				// 滑窗速度计算 / Sliding-window speed computation
				let now = std::time::Instant::now();
				samples.push_back((now, downloaded));
				while samples.len() > 2 && now.duration_since(samples[0].0).as_secs_f64() > 3.0 {
					samples.pop_front();
				}
				let speed = if samples.len() >= 2 {
					let (t0, b0) = samples[0];
					let dt = now.duration_since(t0).as_secs_f64();
					if dt > 0.2 {
						((downloaded.saturating_sub(b0)) as f64 / dt) as u64
					} else {
						0
					}
				} else {
					0
				};
				{
					let mut guard = events_ref.lock().unwrap();
					guard.progress(downloaded, total, speed);
				}

				// 中止轮询 / Abort polling
				let abort_now = {
					let mut guard = events_ref.lock().unwrap();
					guard.should_abort()
				};
				if abort_now {
					{
						let mut guard = events_ref.lock().unwrap();
						guard.log("abort requested — interrupting in-flight connections");
					}
					abort_ref.store(true, Ordering::Relaxed);
					aborted = true;
					// shutdown 立即中断所有在途读取——worker 无需等超时即可退出 /
					// shutdown interrupts every in-flight read immediately —
					// workers exit without waiting out timeouts
					agent.clone().shutdown();
					break;
				}

				let done = counters_ref
					.iter()
					.enumerate()
					.filter(|(i, c)| {
						let start = *i as u64 * chunk_len;
						let len = chunk_len.min(total - start);
						c.load(Ordering::Relaxed) >= len
					})
					.count();
				if done == n_chunks as usize {
					break;
				}
				// 有分块放弃（首错误槽非空）→ 提前收摊 /
				// A chunk gave up (first-error slot filled) → wrap up early
				if first_err_ref.lock().unwrap().is_some() {
					abort_ref.store(true, Ordering::Relaxed);
					agent.clone().shutdown();
					break;
				}
			}
		});
	}

	// scope 已结束（worker 全部汇入），取回事件回调引用供收尾使用 /
	// The scope has ended (every worker joined) — recover the event callback
	// for the finishing frames
	let events = events_cell.into_inner().unwrap();

	if aborted {
		return Outcome::Aborted;
	}

	// ── 5. 错误裁决 / Error verdict ──
	if let Some(err) = first_err.lock().unwrap().clone() {
		return Outcome::Failed(format!("下载失败 / download failed: {}", err));
	}
	let final_sum: u64 = counters.iter().map(|c| c.load(Ordering::Relaxed)).sum();
	if final_sum < total {
		return Outcome::Failed(format!(
			"下载不完整：{} / {} 字节 / incomplete download: {} / {} bytes",
			final_sum, total, final_sum, total
		));
	}

	// ── 6. 拼接 part 文件 → 最终产物 / Concatenate parts → final artifact ──
	events.log(&format!("concatenating {} parts", n_chunks));
	if let Err(e) = concat_parts(cache, n_chunks, total, dest) {
		return Outcome::Failed(format!(
			"拼接下载分块失败 / part concatenation failed: {}",
			e
		));
	}

	// ── 7. sha256 校验（有期望值时）/ sha256 verification (when expected) ──
	if let Some(expected) = expected_sha256 {
		events.log("verifying sha256");
		match crate::hash::hash_file(dest) {
			Ok(actual) if actual.eq_ignore_ascii_case(expected) => {
				events.log("sha256 ok");
			}
			Ok(actual) => {
				// 哈希不符 = 字节不可信——缓存分块一并清除，否则下次续传
				// 会以毒为种 / Hash mismatch = untrustworthy bytes — wipe the
				// cached chunks too, or the next resume would seed from poison
				wipe_cache(cache);
				return Outcome::Failed(format!(
					"sha256 校验不符：期望 {}，实际 {} / sha256 mismatch: expected {}, got {}",
					expected, actual, expected, actual
				));
			}
			Err(e) => {
				return Outcome::Failed(format!("sha256 计算失败 / hashing failed: {}", e));
			}
		}
	}

	// 收尾一帧 100% / Final 100% frame
	events.progress(total, total, 0);
	events.log(&format!("download ok, {} bytes", total));

	// 清理缓存（失败路径刻意保留——那是续传的意义所在）/
	// Clean the cache (failure paths deliberately keep it — that is the whole
	// point of resumability)
	wipe_cache(cache);
	Outcome::Ok
}

/// 下载小文本文件（校验文件等；单发 GET，重试 3 次）。
/// Download a small text file (checksum files etc; single-shot GET, 3 retries).
///
/// 与 [`download`] 同一 HTTP 栈/代理语义——调用方无需因文件大小维护两套
/// 客户端。/ Same HTTP stack and proxy semantics as [`download`] — callers
/// never maintain two client stacks just because file sizes differ.
///
/// Params：
/// - `url` (`&str`)：下载地址 / Download URL
/// - `proxy` (`Option<&str>`)：可选代理 / Optional proxy
pub fn download_text(url: &str, proxy: Option<&str>) -> Result<String, String> {
	let agent = build_agent(proxy)?;
	small_download_text(&agent, url)
}
