//! TTL 序列化字节缓存（单飞）/ TTL serialized-bytes cache (single-flight)
//!
//! 为高成本、无参数、高扇出的只读端点（典型：`GET /api/recordings`）设计：
//!
//! - **TTL 缓存**：窗口期内所有请求共享同一份序列化字节，命中成本仅为
//!   一次 `Arc` 克隆——避免每个请求重复"扫描 + 装配 + 序列化数 MB JSON"。
//! - **单飞（single-flight）**：计算全程持有互斥锁，并发请求在锁上等待，
//!   拿到锁时缓存已新鲜（天然的双重检查）——N 个并发请求最多触发一次计算，
//!   不会把 CPU 浪费在重复的相同工作上。
//!
//! 正确性论证：列表类 UI 的新鲜度由专属事件流驱动（录制进度有
//! `recording-file-update`、删除有 `recording-deleted`、后处理状态有
//! postprocess-tasks API），TTL 窗口内的最大滞后仅影响"事件驱动的重载何时
//! 收敛"——而事件在窗口期内会持续到来，UI 必在一个 TTL 内收敛。
//!
//! Designed for expensive, parameterless, high-fan-out read-only endpoints
//! (canonically `GET /api/recordings`):
//!
//! - **TTL cache**: all requests within the window share the same serialized
//!   bytes — a hit costs nothing but an `Arc` clone, instead of re-running
//!   "scan + assemble + serialize multi-MB JSON" per request.
//! - **Single-flight**: the mutex is held for the entire computation, so
//!   concurrent requests wait on the lock and find a fresh cache when they
//!   acquire it (a natural double-check) — N concurrent requests trigger at
//!   most one computation instead of wasting CPU on duplicated work.
//!
//! Correctness argument: list-UI freshness is driven by dedicated event streams
//! (`recording-file-update` for progress, `recording-deleted` for deletions,
//! the postprocess-tasks API for pp status); the maximum lag within the TTL
//! window only affects when an event-driven reload converges — and events keep
//! arriving within the window, so the UI always converges within one TTL.

use bytes::Bytes;
use parking_lot::Mutex;
use std::time::{Duration, Instant};

/// 缓存槽位 / Cache slot
struct Slot {
	/// 计算完成时刻 / When the computation finished
	at: Instant,
	/// 序列化后的 JSON 字节（`Bytes` 句柄克隆零拷贝）/ Serialized JSON bytes (`Bytes` handles clone zero-copy)
	bytes: Bytes,
}

/// TTL 序列化字节缓存（单飞）。线程安全，可在 blocking 线程间共享。
/// TTL serialized-bytes cache (single-flight). Thread-safe; shareable across blocking threads.
pub struct SerializedResponseCache {
	slot: Mutex<Option<Slot>>,
	/// 缓存有效期 / Cache validity window
	ttl: Duration,
}

impl SerializedResponseCache {
	/// 创建指定 TTL 的缓存。
	///
	/// Create a cache with the given TTL.
	///
	/// Params：
	/// - `ttl` (`Duration`)：缓存有效期 / Cache validity window
	pub fn new(ttl: Duration) -> Self {
		Self {
			slot: Mutex::new(None),
			ttl,
		}
	}

	/// 取新鲜缓存或计算后缓存（单飞）。
	///
	/// 计算全程持有互斥锁：并发调用方在锁上等待，拿到锁时缓存已新鲜并直接命中
	/// （双重检查），因此任何时刻最多只有一个计算在执行。计算闭包返回 `Err` 时
	/// 缓存不被污染，错误原样传播。
	///
	/// 注意：必须只在 blocking 上下文中使用（闭包通常含重量级 IO/序列化）。
	///
	/// Return fresh cached bytes or compute-and-cache them (single-flight).
	///
	/// The mutex is held for the entire computation: concurrent callers wait on
	/// the lock and hit the now-fresh cache when they acquire it (double-check),
	/// so at most one computation runs at any time. When the closure returns
	/// `Err`, the cache is not poisoned and the error propagates as-is.
	///
	/// Note: must only be used in blocking contexts (the closure typically does
	/// heavyweight IO/serialization).
	///
	/// Params：
	/// - `compute` (`impl FnOnce() -> std::io::Result<Vec<u8>>`)：序列化字节的生产闭包 / Producer closure yielding serialized bytes
	pub fn get_or_compute(
		&self,
		compute: impl FnOnce() -> std::io::Result<Vec<u8>>,
	) -> std::io::Result<Bytes> {
		let mut guard = self.slot.lock();
		if let Some(slot) = guard.as_ref()
			&& slot.at.elapsed() < self.ttl
		{
			return Ok(slot.bytes.clone());
		}
		let bytes = Bytes::from(compute()?);
		*guard = Some(Slot {
			at: Instant::now(),
			bytes: bytes.clone(),
		});
		Ok(bytes)
	}
}
