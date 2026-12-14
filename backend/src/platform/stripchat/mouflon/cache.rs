//! master playlist Mouflon pkey 快照缓存 / Master-playlist Mouflon pkey snapshot cache
//!
//! 初始播放列表解析、录制 worker 与 Relay worker 往往使用不同的 `StripchatApi`
//! 实例。该缓存按去除 `psch`/`pkey` 后的变体 URL 共享 master 中声明的完整
//! pkey 列表，使轮询阶段能发现“本次未选中但本地缺失”的 key。
//!
//! Initial playlist resolution, recording workers and relay workers often use
//! different `StripchatApi` instances. This cache shares the complete pkey list
//! advertised by the master playlist, keyed by variant URL with `psch`/`pkey`
//! removed, so polling can discover keys that were not selected but are locally missing.

use super::playlist_url::playlist_url_without_mouflon_query;
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

/// master playlist pkey 快照的保留时间。预热刷新通常每 30 秒更新一次，10 分钟
/// 足以覆盖短暂网络故障，同时避免长时间运行的程序无限积累旧变体。
/// Retention time for master-playlist pkey snapshots. Warm refresh normally updates
/// them every 30 seconds; 10 minutes covers short network failures without letting
/// a long-running process accumulate stale variants indefinitely.
const MASTER_PAIR_CACHE_TTL: Duration = Duration::from_secs(10 * 60);

/// master playlist pkey 快照的最大条目数，超出时淘汰最旧条目。
/// Maximum number of master-playlist pkey snapshots; the oldest entry is evicted
/// once the limit is reached.
const MASTER_PAIR_CACHE_MAX_ENTRIES: usize = 256;

/// 进程级 master playlist pkey 快照表。
/// Process-wide master-playlist pkey snapshot table.
static MASTER_MOUFLON_PAIRS: LazyLock<Mutex<HashMap<String, CachedMasterMouflonPairs>>> =
	LazyLock::new(|| Mutex::new(HashMap::new()));

/// 缓存的一次 master playlist pkey 声明快照 / One cached master-playlist pkey declaration snapshot
#[derive(Debug, Clone)]
struct CachedMasterMouflonPairs {
	/// master playlist 按声明顺序给出的 `(psch, pkey)` 参数对 /
	/// `(psch, pkey)` pairs in master-playlist declaration order
	pairs: Vec<(String, String)>,
	/// 快照写入时间 / Time when the snapshot was written
	seen_at: Instant,
}

/// 清理过期 master pkey 快照。
/// Prune expired master pkey snapshots.
///
/// Params：
/// - `cache` (`&mut HashMap<String, CachedMasterMouflonPairs>`)：待清理缓存 / Cache to prune
/// - `now` (`Instant`)：当前时间 / Current time
fn prune_master_pair_cache(cache: &mut HashMap<String, CachedMasterMouflonPairs>, now: Instant) {
	cache.retain(|_, entry| now.saturating_duration_since(entry.seen_at) < MASTER_PAIR_CACHE_TTL);
}

/// 记录一次 `_auto.m3u8` 解析出的完整 Mouflon 参数对。空列表表示该变体当前
/// 未启用 Mouflon，会清除可能的旧快照，避免后续按过期 pkey 做无谓恢复。
/// Record the complete Mouflon pair list parsed from one `_auto.m3u8`. An empty
/// list means the variant is not currently Mouflon-protected and clears any old
/// snapshot so later polls do not attempt useless recovery for stale pkeys.
///
/// Params：
/// - `variant_url` (`&str`)：尚未附加 `psch`/`pkey` 的变体 URL / Variant URL before `psch`/`pkey` is appended
/// - `pairs` (`&[(String, String)]`)：master playlist 中的 `(psch, pkey)` 参数对 /
///   `(psch, pkey)` pairs from the master playlist
pub(crate) fn remember_master_mouflon_pairs(variant_url: &str, pairs: &[(String, String)]) {
	let key = playlist_url_without_mouflon_query(variant_url);
	let now = Instant::now();
	let mut cache = MASTER_MOUFLON_PAIRS.lock();
	prune_master_pair_cache(&mut cache, now);
	if pairs.is_empty() {
		cache.remove(&key);
		return;
	}

	// 同一 pkey 可能在 master 中重复出现；保留首个声明顺序即可。
	// The same pkey may appear repeatedly in a master playlist; keeping the first
	// declaration is enough.
	let mut seen = HashSet::new();
	let pairs: Vec<(String, String)> = pairs
		.iter()
		.filter(|(_, pkey)| seen.insert(pkey.clone()))
		.cloned()
		.collect();
	if !cache.contains_key(&key)
		&& cache.len() >= MASTER_PAIR_CACHE_MAX_ENTRIES
		&& let Some(oldest_key) = cache
			.iter()
			.min_by_key(|(_, entry)| entry.seen_at)
			.map(|(key, _)| key.clone())
	{
		cache.remove(&oldest_key);
	}
	cache.insert(
		key,
		CachedMasterMouflonPairs {
			pairs,
			seen_at: now,
		},
	);
}

/// 读取指定媒体清单所属变体最近一次 master playlist 声明的完整 pkey 参数对。
/// Read the complete pkey pair list most recently advertised by the master playlist
/// for the variant containing the given media playlist.
///
/// Params：
/// - `playlist_url` (`&str`)：实际媒体清单 URL / Actual media playlist URL
pub(super) fn cached_master_mouflon_pairs(playlist_url: &str) -> Option<Vec<(String, String)>> {
	let key = playlist_url_without_mouflon_query(playlist_url);
	let now = Instant::now();
	let mut cache = MASTER_MOUFLON_PAIRS.lock();
	prune_master_pair_cache(&mut cache, now);
	cache.get(&key).map(|entry| entry.pairs.clone())
}

#[cfg(test)]
mod tests {
	use super::{cached_master_mouflon_pairs, remember_master_mouflon_pairs};

	/// master pkey 快照对 `psch`/`pkey` 参数不敏感，但保留其余变体参数差异。
	/// Master pkey snapshots are insensitive to `psch`/`pkey` while preserving
	/// differences in the remaining variant parameters.
	#[test]
	fn master_pair_cache_uses_variant_without_mouflon_query() {
		let base =
			"https://cdn.example/cache-test.m3u8?playlistType=lowLatency&preferredVideoCodec=h264";
		let pairs = vec![
			("v2".to_string(), "known".to_string()),
			("v2".to_string(), "unknown".to_string()),
		];
		remember_master_mouflon_pairs(base, &pairs);
		let media = format!("{base}&psch=v2&pkey=known");
		assert_eq!(cached_master_mouflon_pairs(&media), Some(pairs));

		// 其他变体参数不同则不能使用这份快照 / Different remaining variant
		// parameters must not reuse this snapshot
		let other = "https://cdn.example/cache-test.m3u8?playlistType=standard&preferredVideoCodec=h264&psch=v2&pkey=known";
		assert!(cached_master_mouflon_pairs(other).is_none());
		remember_master_mouflon_pairs(base, &[]);
	}
}
