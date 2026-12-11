//! 会话 playlist.m3u8 维护 / Session playlist.m3u8 maintenance
//!
//! 负责把录制分片按序号有序写入会话目录的 `playlist.m3u8`（标准 HLS 格式），
//! 所有写入经同一把全局锁串行化，保证并发分片任务的读-改-写互不交错。
//!
//! Writes recording segments into the session directory's `playlist.m3u8` (standard
//! HLS) in sequence order; every write is serialized by one global lock so concurrent
//! segment jobs' read-modify-write cycles never interleave.

use std::fs;
use std::io::Write;

/// 串行化 playlist.m3u8 的所有写入：普通追加与重试乱序插入共用一把锁，
/// 防止插入路径的"读-改-写"与 append 交错导致条目丢失。写入极稀有且文件
/// 很小（每条目约 50 字节），全局锁的争用可忽略。
///
/// Serializes every playlist.m3u8 write: normal appends and out-of-order retry
/// insertions share one lock so the insertion path's read-modify-write cannot
/// interleave with an append and lose entries. Writes are rare and the file is
/// small (~50 bytes per entry), so global-lock contention is negligible.
static M3U8_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 获取 m3u8 写锁；中毒后仍继续——最坏只是文件内容短暂不一致，
/// 不应让整个写入路径停摆。
///
/// Take the m3u8 write lock; proceeds despite poisoning — the worst case is a
/// briefly inconsistent file, which must not halt the whole write path.
fn m3u8_lock() -> std::sync::MutexGuard<'static, ()> {
	M3U8_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// 从 `{username}_segment{seq:06}.{m4s|ts}` 文件名解析分片序号。
/// 兼容旧会话残留的 .ts 文件名（只影响插入定位，不区分容器）。
/// Parse the segment sequence out of a `{username}_segment{seq:06}.{m4s|ts}`
/// filename. Legacy .ts names are accepted too — it only affects insert
/// positioning, not container handling.
///
/// Params：
/// - `name` (`&str`)：分片文件名（清单条目行）/ Segment filename (playlist entry line)
fn seq_from_seg_name(name: &str) -> Option<u32> {
	let pos = name.rfind("_segment")?;
	let stem = &name[pos + "_segment".len()..];
	let digits = stem
		.strip_suffix(".m4s")
		.or_else(|| stem.strip_suffix(".ts"))?;
	digits.parse().ok()
}

/// 将分片按 seq 顺序写入 playlist.m3u8（标准 HLS 格式）：
/// - 其 seq 大于所有现有条目时退化为末尾追加（常规路径：并发任务虽乱序
///   完成，但多数情况下序号本就递增，落在文件尾即可）
/// - 否则把条目插到第一个 seq 更大的 `#EXTINF` 条目之前——文件不支持
///   原地插入，实为重写插入点之后的字节（m3u8 很小，成本可忽略）
/// - 幂等：条目文件名已存在时直接跳过
/// - 首次写入时自动添加 M3U8 文件头（`#EXTM3U` 和 `#EXT-X-VERSION:3`）
///
/// 并发分片任务全部经本函数写清单，多任务写入共用 [`M3U8_LOCK`]，读写
/// 互不交错。
///
/// Insert a segment into playlist.m3u8 in sequence order (standard HLS):
/// - Falls back to a plain append when its seq exceeds every existing
///   entry (the common path: concurrent jobs finish out of order but seqs
///   are still mostly increasing, landing at the tail)
/// - Otherwise inserts the entry before the first `#EXTINF` entry whose seq is
///   greater — files don't support in-place insertion, so this rewrites the
///   bytes from the insert point onward (trivial for a small m3u8)
/// - Idempotent: skips when the filename is already present
/// - Automatically writes the M3U8 header (`#EXTM3U` and `#EXT-X-VERSION:7`)
///   on first write
///
/// All concurrent segment jobs write the playlist via this function, sharing
/// [`M3U8_LOCK`] so reads and writes never interleave.
///
/// `duration_secs` 为该分片的真实 `#EXTINF` 时长（来自上游清单）；
/// 历史上曾写死 `#EXTINF:0`——每段声明时长都为 0，播放器/探测工具
/// 拿不到真实时长，消费端做时长/时间轴运算时也更容易踩除零路径。
///
/// `duration_secs` is the segment's true `#EXTINF` duration (from the upstream
/// playlist); historically this was hardcoded `#EXTINF:0` — every segment
/// declared zero length, so players/probers saw no real duration and
/// duration/timeline math in consumers was one step closer to
/// divide-by-zero paths.
///
/// Params：
/// - `session_dir` (`&std::path::Path`)：会话目录（`playlist.m3u8` 所在目录）/
///   Session directory (where `playlist.m3u8` lives)
/// - `seg_path` (`&std::path::Path`)：分片文件路径（仅取文件名写入清单）/
///   Segment file path (only its filename is written to the playlist)
/// - `seq` (`u32`)：分片序号，用于定位插入点 / Segment sequence, used to locate the insert point
/// - `duration_secs` (`f64`)：分片真实 `#EXTINF` 时长（秒）/ True `#EXTINF` duration in seconds
pub(crate) fn insert_to_m3u8_sorted(
	session_dir: &std::path::Path,
	seg_path: &std::path::Path,
	seq: u32,
	duration_secs: f64,
) {
	let _guard = m3u8_lock();
	let m3u8_path = session_dir.join("playlist.m3u8");
	let Some(filename) = seg_path.file_name().and_then(|n| n.to_str()) else {
		return;
	};

	let existing = fs::read_to_string(&m3u8_path).unwrap_or_default();
	// 幂等：条目已存在则跳过 / Idempotent: skip when the entry already exists
	if existing.contains(filename) {
		return;
	}

	let entry = format!("#EXTINF:{:.3},\n{}\n", duration_secs.max(0.0), filename);

	// 尚无清单（首个分片即由重试写回的边界）：写头部 + 条目。
	// VERSION 7：fMP4 自初始化分片建议 ≥6（EXT-X-MAP 时代的要求），
	// ffmpeg demuxer 对版本号不挑剔，按规范写 7。
	// No playlist yet (edge: the very first segment lands via retry): header
	// + entry. VERSION 7: fMP4 self-initializing segments want ≥6 per spec
	// (an EXT-X-MAP-era requirement); the ffmpeg demuxer doesn't care but
	// we stay spec-faithful.
	if existing.is_empty() {
		let content = format!(
			"#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-MEDIA-SEQUENCE:0\n{}",
			entry
		);
		if let Err(e) = fs::write(&m3u8_path, content) {
			tracing::error!("{}", crate::tl!("ffmpegUtil.updateM3u8Failed", error = e));
		}
		return;
	}

	// 扫描条目行，找第一个 seq 更大的分片；其 `#EXTINF` 行起点即插入位置。
	// prev_start 始终指向前一行起点——条目结构固定为 "#EXTINF:{dur},\n{file}\n"。
	// Scan entry lines for the first segment with a greater seq; the start of
	// its `#EXTINF` line is the insert point. `prev_start` always points at the
	// previous line's start — entries are fixed "#EXTINF:{dur},\n{file}\n" pairs.
	let mut insert_at: Option<usize> = None;
	let mut line_start = 0usize;
	let mut prev_start = 0usize;
	for line in existing.split_inclusive('\n') {
		let text = line.trim_end_matches(['\r', '\n']);
		if !text.starts_with('#')
			&& let Some(other_seq) = seq_from_seg_name(text)
			&& other_seq > seq
		{
			insert_at = Some(prev_start);
			break;
		}
		prev_start = line_start;
		line_start += line.len();
	}

	match insert_at {
		Some(pos) => {
			// 把插入点之后的字节整体后移，写入新条目 / Shift the tail bytes and
			// splice the new entry in place
			let mut content = existing.into_bytes();
			content.splice(pos..pos, entry.bytes());
			if let Err(e) = fs::write(&m3u8_path, content) {
				tracing::error!("{}", crate::tl!("ffmpegUtil.updateM3u8Failed", error = e));
			}
		}
		None => {
			// seq 最大：与 append 相同的末尾追加 / Largest seq: plain append
			if let Err(e) = fs::OpenOptions::new()
				.append(true)
				.open(&m3u8_path)
				.and_then(|mut f| f.write_all(entry.as_bytes()))
			{
				tracing::error!("{}", crate::tl!("ffmpegUtil.updateM3u8Failed", error = e));
			}
		}
	}
}
