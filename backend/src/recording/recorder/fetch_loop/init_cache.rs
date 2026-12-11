//! init 段共享缓存子模块：按 URL 去重的 [`OnceCell`] 缓存与预热/取用辅助。
//!
//! fMP4 分片写盘时需要在分片头部拼接 init 段；同一 init URL 会被大量分片
//! 复用，本模块用 `OnceCell` 映射保证同一 URL 只实下一次（并发任务共享
//! 同一次下载），失败不缓存，下一个访问者自动重试。
//!
//! Shared init-segment cache submodule: a per-URL deduplicated [`OnceCell`]
//! cache with warm/access helpers.
//!
//! fMP4 segments need the init segment prepended at write time, and one init
//! URL is shared by many segments. The `OnceCell` map guarantees a single
//! actual download per URL (concurrent jobs share it); failures are not
//! cached, so the next accessor retries automatically.

use crate::core::error::Result;
use crate::platform::stripchat::StripchatApi;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::OnceCell;

/// init 段缓存容量上限：超出即清空（在飞任务持有自己的 Arc 不受影响，
/// 条目按需重建——init 只有 ~1KB，重建代价可忽略）。
/// Init-cache capacity cap: cleared past this size (in-flight jobs hold
/// their own Arc and are unaffected; entries rebuild on demand — an init
/// is ~1KB so rebuilding is negligible).
const INIT_CACHE_CAP: usize = 16;

/// 共享 init 段缓存：按 init URL 去重的 [`OnceCell`] 映射——并发任务对
/// 同一 URL 共享同一次下载；失败时 cell 保持未初始化，下一个访问者
/// 自动重试。
/// Shared init-segment cache: a per-URL [`OnceCell`] map — concurrent jobs
/// share a single download per URL; on failure the cell stays
/// uninitialized and the next accessor retries.
pub(super) type InitCache = Arc<parking_lot::Mutex<HashMap<String, Arc<OnceCell<Vec<u8>>>>>>;

/// 取/建某个 init URL 的共享 [`OnceCell`]（超出容量先清空再建——在飞
/// 任务持有自己的 Arc，不受影响）。
/// Get-or-create the shared [`OnceCell`] for an init URL (the map is
/// cleared past capacity — in-flight jobs hold their own Arc).
///
/// Params：
/// - `cache` (`&InitCache`)：共享 init 缓存映射 / shared init cache map
/// - `url` (`&str`)：init 分片 URL / init segment URL
fn init_cell(cache: &InitCache, url: &str) -> Arc<OnceCell<Vec<u8>>> {
	let mut map = cache.lock();
	if map.len() >= INIT_CACHE_CAP && !map.contains_key(url) {
		map.clear();
	}
	map.entry(url.to_string()).or_default().clone()
}

/// 后台预热一个 init URL：未初始化才 spawn（已有在飞/已完成下载时
/// OnceCell 自身去重，多任务同 URL 只实下一次）。
/// Warm an init URL in the background: only spawned while uninitialized
/// (the OnceCell dedupes in-flight/completed downloads — many jobs on one
/// URL still trigger a single fetch).
///
/// Params：
/// - `cache` (`&InitCache`)：共享 init 缓存映射 / shared init cache map
/// - `api` (`&StripchatApi`)：Stripchat API 客户端 / Stripchat API client
/// - `url` (`&str`)：待预热的 init 分片 URL / init segment URL to warm
pub(super) fn prefetch_init(cache: &InitCache, api: &StripchatApi, url: &str) {
	let cell = init_cell(cache, url);
	if cell.initialized() {
		return;
	}
	let api = api.clone();
	let url_owned = url.to_string();
	tokio::spawn(async move {
		let _ = cell
			.get_or_try_init(|| async { api.download_segment(&url_owned).await })
			.await;
	});
}

/// 经共享缓存取 init 字节：同 URL 的并发调用共享同一次下载，失败不
/// 缓存（下一个访问者自动重试）。
/// Fetch init bytes via the shared cache: concurrent callers on the same
/// URL share one download; failures are not cached (the next accessor
/// retries).
///
/// Params：
/// - `cache` (`&InitCache`)：共享 init 缓存映射 / shared init cache map
/// - `api` (`&StripchatApi`)：Stripchat API 客户端 / Stripchat API client
/// - `url` (`&str`)：init 分片 URL / init segment URL
pub(super) async fn cached_init(
	cache: &InitCache,
	api: &StripchatApi,
	url: &str,
) -> Result<Vec<u8>> {
	let cell = init_cell(cache, url);
	cell.get_or_try_init(|| async { api.download_segment(url).await })
		.await
		.cloned()
}
