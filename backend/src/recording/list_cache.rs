//! 录制列表的 per-meta 派生数据缓存 / Per-meta derived-data cache for the recordings list
//!
//! `list_recordings_inner` 的原始实现每次请求都读取并解析全部 meta 文件、对每个视频
//! 路径做多次文件系统 stat、对每个模块输出做存在性检查——大库存量（数千录制）下单次
//! 请求需要上万次文件系统调用，耗时近秒级；前端每次 SSE 事件触发刷新都会重复支付
//! 这一成本，后处理活跃期间尤其放大（meta 持续写入 → 持续全量重扫）。
//!
//! 本缓存按 meta 文件粒度复用派生结果：
//! - 快照比对：每次请求只做 meta 目录的 readdir 枚举（Windows 上 DirEntry 元数据
//!   随目录项返回，无需额外 syscall），以 (mtime, len) 验证缓存条目是否仍然有效；
//! - 增量重算：只有新增/内容变化的 meta 才重新执行"读文件 + JSON 解析 + 视频文件
//!   系统检查"的昂贵派生；后处理持续写入期间，每次刷新只需重算实际变动的一两个
//!   条目，而不是全部数千个；
//! - 消失驱逐：meta 文件被删除（录制删除、主播删除、孤立清理）时对应条目立即失效，
//!   列表一致性不受缓存影响；
//! - TTL 兜底：meta 内容不变但视频文件系统状态被外部改变（如手动删除预览图）时，
//!   派生数据最多陈旧 [`FULL_REVALIDATE_INTERVAL`]——仅影响预览按钮/大小显示等
//!   装饰性准确性，到期一次全量重算自愈。
//!
//! The original `list_recordings_inner` re-reads and parses every meta file, stats every
//! video path multiple times and existence-checks every module output on each request —
//! tens of thousands of filesystem calls and almost a second per request with a large
//! library (thousands of recordings); the frontend re-pays this cost on every SSE-driven
//! refresh, amplified especially while post-processing is active (continuous meta writes
//! → continuous full re-scans).
//!
//! This cache reuses derived results per meta file:
//! - snapshot comparison: each request only enumerates the meta directory with readdir
//!   (on Windows, DirEntry metadata arrives with the directory entry — no extra syscalls),
//!   validating cached entries by (mtime, len);
//! - incremental recomputation: only new or content-changed metas re-run the expensive
//!   "read file + JSON parse + video filesystem checks" derivation; while post-processing
//!   writes continuously, each refresh recomputes only the one or two entries that actually
//!   changed instead of all thousands;
//! - eviction of vanished entries: when a meta file is deleted (recording deletion,
//!   streamer deletion, orphan cleanup) its entry invalidates immediately — list
//!   consistency is unaffected by the cache;
//! - TTL safety net: when the meta content is unchanged but the video's filesystem state
//!   is altered externally (e.g. a preview image deleted by hand), derived data is stale
//!   for at most [`FULL_REVALIDATE_INTERVAL`] — affecting only cosmetic accuracy like the
//!   preview button or displayed size; one full recomputation heals it on expiry.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

/// 缓存全量重算间隔（外部文件系统变更的兜底）/ Full-recomputation interval of the cache (safety net for external filesystem changes)
pub const FULL_REVALIDATE_INTERVAL: Duration = Duration::from_secs(30);

/// meta 文件快照条目（readdir 枚举时顺带获取的元数据）/ Meta-file snapshot entry (metadata captured during the readdir enumeration)
#[derive(Debug, Clone)]
struct MetaSnapshotEntry {
	/// meta 文件路径 / Meta file path
	path: PathBuf,
	/// 修改时间 / Modification time
	mtime: Option<SystemTime>,
	/// 文件长度 / File length
	len: u64,
}

/// 枚举 meta 根目录下全部 `.json` 元数据文件并携带元数据快照。
///
/// 规则与 `crate::recording::meta::list_all_meta_paths_in` 一致（按主播子目录布局 +
/// 兼容旧版扁平文件），但使用 `DirEntry::metadata`/`file_type`——Windows 上这些数据
/// 随目录枚举返回，不产生额外的逐文件 syscall，数千规模下快照成本仅为几次 readdir。
///
/// Enumerate all `.json` metadata files under the meta root together with a metadata
/// snapshot.
///
/// Rules match `crate::recording::meta::list_all_meta_paths_in` (per-streamer
/// subdirectory layout plus legacy flat files), but uses `DirEntry::metadata`/`file_type`
/// — on Windows this data arrives with the directory enumeration, avoiding extra per-file
/// syscalls; at thousands-of-files scale the snapshot costs just a few readdirs.
///
/// Params：
/// - `root` (`&std::path::Path`)：meta 根目录 / Meta root directory
fn scan_meta_snapshot(root: &std::path::Path) -> Vec<MetaSnapshotEntry> {
	let mut result = Vec::new();
	let Ok(entries) = std::fs::read_dir(root) else {
		return result;
	};

	// 从 DirEntry 提取快照的辅助闭包 / Helper closure extracting the snapshot from a DirEntry
	let snapshot_of = |entry: &std::fs::DirEntry| -> Option<MetaSnapshotEntry> {
		let file_type = entry.file_type().ok()?;
		if !file_type.is_file() {
			return None;
		}
		let path = entry.path();
		if path.extension().and_then(|e| e.to_str()) != Some("json") {
			return None;
		}
		let md = entry.metadata().ok();
		Some(MetaSnapshotEntry {
			path,
			mtime: md.as_ref().and_then(|m| m.modified().ok()),
			len: md.map(|m| m.len()).unwrap_or(0),
		})
	};

	for entry in entries.flatten() {
		let Ok(file_type) = entry.file_type() else {
			continue;
		};
		if file_type.is_file() {
			// 兼容尚未迁移的旧版扁平文件 / Legacy flat files not yet migrated
			if let Some(snap) = snapshot_of(&entry) {
				result.push(snap);
			}
			continue;
		}
		if file_type.is_dir()
			&& let Ok(sub_entries) = std::fs::read_dir(entry.path())
		{
			for sub_entry in sub_entries.flatten() {
				if let Some(snap) = snapshot_of(&sub_entry) {
					result.push(snap);
				}
			}
		}
	}
	result
}

/// 单个 meta 的缓存条目 / Cache entry for a single meta
struct CachedEntry<T> {
	/// 派生时的快照标识（mtime + len 双重比对，抵御同秒改写）/ Snapshot identity at derivation time (mtime + len compared together, resilient to same-second rewrites)
	mtime: Option<SystemTime>,
	len: u64,
	/// 派生数据 / Derived data
	data: T,
}

/// per-meta 派生数据缓存（泛型于派生类型，由调用方决定缓存内容）。
///
/// 线程安全；`entries` 方法内部完成"快照扫描 → 校验 → 增量重算 → 驱逐 → 克隆返回"
/// 全流程。派生闭包仅对失效条目调用，在锁内执行——调用方应保证派生只涉及常规
/// 文件 IO（在 blocking 线程中调用本类型）。
///
/// Per-meta derived-data cache (generic over the derived type; the caller decides what
/// is cached).
///
/// Thread-safe; the `entries` method internally performs the full "snapshot scan →
/// validate → incremental recompute → evict → clone-and-return" flow. The derive
/// closure is only invoked for stale entries, while holding the lock — callers should
/// ensure derivation involves only regular file IO (invoke this type on blocking
/// threads).
pub struct MetaDerivedCache<T> {
	inner: parking_lot::Mutex<CacheInner<T>>,
}

struct CacheInner<T> {
	/// meta 路径 → 缓存条目 / Meta path → cache entry
	entries: HashMap<PathBuf, CachedEntry<T>>,
	/// 上次全量重算时间 / Time of the last full recomputation
	last_full_recompute: Instant,
}

impl<T: Clone> Default for MetaDerivedCache<T> {
	fn default() -> Self {
		Self::new()
	}
}

impl<T: Clone> MetaDerivedCache<T> {
	/// 创建空缓存 / Create an empty cache
	pub fn new() -> Self {
		Self {
			inner: parking_lot::Mutex::new(CacheInner {
				entries: HashMap::new(),
				last_full_recompute: Instant::now(),
			}),
		}
	}

	/// 获取全部 meta 的派生数据（增量重算失效条目）。
	///
	/// 流程：
	/// 1. readdir 快照 meta 根目录（低成本）；
	/// 2. TTL 到期则清空全部条目强制全量重算（兜底外部文件系统变更）；
	/// 3. 逐快照条目验证 (mtime, len)：命中缓存直接复用，失效/新增调用 `derive`
	///    重新派生（闭包返回 `None` 表示该 meta 当前不可解析，跳过且不缓存）；
	/// 4. 驱逐快照中已不存在的缓存条目（meta 被删除）；
	/// 5. 克隆全部有效条目返回（克隆成本远低于重新派生）。
	///
	/// Get derived data for all metas (incrementally recomputing stale entries).
	///
	/// Flow:
	/// 1. readdir-snapshot the meta root (cheap);
	/// 2. on TTL expiry clear all entries to force a full recomputation (safety net for
	///    external filesystem changes);
	/// 3. validate each snapshot entry by (mtime, len): reuse cache hits, re-derive
	///    stale/new ones via `derive` (a `None` return means the meta is currently
	///    unparseable — skipped and not cached);
	/// 4. evict cached entries absent from the snapshot (meta deleted);
	/// 5. clone and return all valid entries (cloning is far cheaper than re-deriving).
	///
	/// Params：
	/// - `meta_root` (`&std::path::Path`)：meta 根目录 / Meta root directory
	/// - `derive` (`impl Fn(&std::path::Path) -> Option<T>`)：单条 meta 的派生闭包，参数为 meta 文件路径 / Derivation closure for a single meta, taking the meta file path
	pub fn entries(
		&self,
		meta_root: &std::path::Path,
		derive: impl Fn(&std::path::Path) -> Option<T>,
	) -> Vec<T> {
		let snapshot = scan_meta_snapshot(meta_root);
		let mut inner = self.inner.lock();

		// TTL 到期：全量重算（保守兜底，到期一次后恢复增量行为）
		// TTL expired: full recomputation (conservative safety net; incremental behavior
		// resumes after one pass)
		if inner.last_full_recompute.elapsed() >= FULL_REVALIDATE_INTERVAL {
			inner.entries.clear();
			inner.last_full_recompute = Instant::now();
		}

		let mut result = Vec::with_capacity(snapshot.len());
		let mut seen = std::collections::HashSet::with_capacity(snapshot.len());
		for snap in &snapshot {
			seen.insert(snap.path.clone());
			let valid = inner
				.entries
				.get(&snap.path)
				.is_some_and(|c| c.mtime == snap.mtime && c.len == snap.len);
			if !valid {
				// 缓存失效或新增：重新派生；派生失败（meta 损坏/竞争删除）不缓存
				// Cache stale or new: re-derive; derivation failure (corrupt meta / racy
				// deletion) is not cached
				if let Some(data) = derive(&snap.path) {
					inner.entries.insert(
						snap.path.clone(),
						CachedEntry {
							mtime: snap.mtime,
							len: snap.len,
							data,
						},
					);
				} else {
					inner.entries.remove(&snap.path);
				}
			}
			if let Some(cached) = inner.entries.get(&snap.path) {
				result.push(cached.data.clone());
			}
		}

		// 驱逐快照中已消失的 meta / Evict entries whose meta vanished from the snapshot
		inner.entries.retain(|path, _| seen.contains(path));

		result
	}
}
