//! 发送幂等性支持：random_id 生成与去重判定 / Send idempotency support: random_id
//! generation and duplicate detection
//!
//! Telegram 按 random_id 对发送请求去重。本模块在一次模块运行内固定一组 random_id，
//! 让"服务端已收到但客户端报错"后的重试对服务端幂等。
//!
//! Telegram deduplicates send requests by random_id. This module keeps one fixed set of
//! random_ids per module run, so retrying after "server received it but the client saw
//! an error" is idempotent on the server side.

/// 生成 `n` 个非零的 64 位 random_id，用于 messages.Send* 请求。
///
/// 每个进程使用随机密钥的 `RandomState`，再混入系统时间纳秒、序号和进程 ID，
/// 保证同一进程内互不相同、不同进程间极难碰撞。结果为 0 时改成 1（服务端对 0 返回 RANDOM_ID_EMPTY）。
///
/// Generate `n` non-zero 64-bit random_ids for messages.Send* requests.
///
/// Uses a per-process randomly keyed `RandomState`, mixed with system-time nanos, the index
/// and the process ID, so ids are distinct within a process and collide across processes
/// with negligible probability. A zero result becomes 1 (the server rejects 0 with
/// RANDOM_ID_EMPTY).
///
/// Params：
/// - `n` (`usize`)：需要生成的 id 个数 / Number of ids to generate
fn generate_send_ids(n: usize) -> Vec<i64> {
	use std::collections::hash_map::RandomState;
	use std::hash::{BuildHasher, Hasher};
	use std::time::{SystemTime, UNIX_EPOCH};

	let state = RandomState::new();
	let nanos = SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.unwrap_or_default()
		.as_nanos();
	let pid = std::process::id();
	(0..n)
		.map(|i| {
			let mut h = state.build_hasher();
			h.write_u128(nanos);
			h.write_usize(i);
			h.write_u32(pid);
			let id = h.finish() as i64;
			if id == 0 { 1 } else { id }
		})
		.collect()
}

/// 一次模块运行内固定不变的发送 random_id 集合。
///
/// Telegram 按 random_id 对发送请求去重：同一 random_id 重发不会产生第二条消息，
/// 而是返回 RANDOM_ID_DUPLICATE。本结构在 run() 中只创建一次，内层发送重试、
/// FILE_PART_MISSING 重传后的重发以及外层 MAX_OUTER 整体重跑都复用同一组 id，
/// 让"服务端已收到但客户端报错"后的重试对服务端幂等。
///
/// Send random_ids that stay fixed for one module run.
///
/// Telegram deduplicates send requests by random_id: re-sending with the same random_id does
/// not create a second message and returns RANDOM_ID_DUPLICATE instead. This struct is created
/// once in run(); inner send retries, re-sends after a FILE_PART_MISSING re-upload, and outer
/// MAX_OUTER reruns all reuse the same ids, so retrying after "server received it but the
/// client saw an error" is idempotent on the server side.
pub(crate) struct SendIds {
	/// 相册条目 id，按条目位置分配（封面在前，视频分片在后）
	/// Album item ids, assigned by item position (cover first, then video parts)
	album: std::sync::Mutex<Vec<i64>>,
	/// 单条消息（仅封面图或纯文字）的 id / id for a single message (cover-only or text-only)
	pub(crate) single: i64,
}

impl SendIds {
	/// 创建新的 id 集合；相册 id 按需生成 / Create a new id set; album ids are generated lazily
	pub(crate) fn new() -> Self {
		Self {
			album: std::sync::Mutex::new(Vec::new()),
			single: generate_send_ids(1)[0],
		}
	}

	/// 返回前 `n` 个相册条目 id；已有 id 不足时追加生成。
	/// 同一次运行内对同一位置的条目始终返回相同的 id。
	///
	/// Return the first `n` album item ids, generating more when not enough exist yet.
	/// Within one run, the same position always yields the same id.
	///
	/// Params：
	/// - `n` (`usize`)：需要的相册条目 id 个数 / Number of album item ids needed
	pub(crate) fn album_ids(&self, n: usize) -> Vec<i64> {
		let mut ids = self.album.lock().unwrap_or_else(|e| e.into_inner());
		if ids.len() < n {
			let extra = generate_send_ids(n - ids.len());
			ids.extend(extra);
		}
		ids[..n].to_vec()
	}
}

/// 服务端返回 RANDOM_ID_DUPLICATE 表示该 random_id 的消息此前已发送成功。
/// RANDOM_ID_DUPLICATE from the server means a message with this random_id was already sent.
///
/// Params：
/// - `e` (`&grammers_mtsender::InvocationError`)：待判定的调用错误 / Invocation error to inspect
pub(crate) fn is_already_delivered(e: &grammers_mtsender::InvocationError) -> bool {
	e.is("RANDOM_ID_DUPLICATE")
}
