//! Telegram Peer 解析与错误诊断 / Telegram peer resolution and error diagnostics
//!
//! 优先通过 username 解析目标群组/频道，其次使用数字 chat_id；chat_id 路径按
//! 小群组零凭证、频道/超级群组 access_hash（session 缓存优先，未命中则主动调用
//! channels.GetChannels 向服务端查询）的策略解析。peer 权限/解析类错误会附带
//! 可操作的诊断提示。
//!
//! Resolves the target group/channel preferring username, falling back to numeric chat_id;
//! the chat_id path uses zero credentials for small groups and a real access_hash for
//! channels/supergroups (session cache first, proactively querying the server via
//! channels.GetChannels on a cache miss). Peer authority/resolution errors are annotated
//! with actionable diagnostic hints.

use std::sync::Arc;

use grammers_client::Client;
use grammers_client::tl;
use grammers_session::Session;
use grammers_session::storages::SqliteSession;
use grammers_session::types::{PeerAuth, PeerId, PeerKind, PeerRef};

/// 将数字 chat_id 解析为 Telegram 内部 PeerId（不需要网络请求）。
///
/// grammers 0.10 起提供官方的 `PeerId::from_bot_api_dialog_id`，直接按 Telegram
/// 官方 "Bot API dialog ID" 规范（<https://core.telegram.org/api/bots/ids>）完成
/// 用户/小群组/超级群组·频道三种 ID 区间的判定和转换，不再需要自己手写边界值
/// 判断逻辑——此前手写版本存在一个中间分支误判区间的 bug（把部分真实小群组 ID
/// 当成了频道 ID，导致其 access_hash 计算方式错误，直接造成 PEER_ID_INVALID /
/// CHANNEL_INVALID），改用官方实现从根源上排除了这一类边界计算错误。
///
/// Parse a numeric chat_id into its Telegram-internal PeerId (no network request needed).
///
/// Since grammers 0.10, the official `PeerId::from_bot_api_dialog_id` performs the
/// user/small-group/supergroup-channel range classification and conversion per Telegram's
/// "Bot API dialog ID" spec (<https://core.telegram.org/api/bots/ids>) directly, so we no
/// longer need to hand-roll the boundary logic ourselves — the previous hand-rolled version
/// had a bug in one boundary branch (misclassifying some real small-group IDs as channel
/// IDs, computing the wrong access_hash formula, and directly causing PEER_ID_INVALID /
/// CHANNEL_INVALID). Using the official implementation eliminates this entire class of
/// boundary-math error at the source.
///
/// Params：
/// - `chat_id` (`i64`)：Bot API 风格的数字 chat_id / Numeric chat_id in Bot API form
fn peer_id_from_chat_id(chat_id: i64) -> Result<PeerId, String> {
	PeerId::from_bot_api_dialog_id(chat_id)
		.ok_or_else(|| format!("chat_id {chat_id} is out of any valid Telegram peer ID range"))
}

/// 若错误信息表明是"peer 权限/解析"类问题（CHANNEL_INVALID、CHANNEL_PRIVATE、
/// PEER_ID_INVALID 等），追加一句可操作的诊断提示；其他错误原样返回。
///
/// 不改变、不掩盖 Telegram 服务端返回的原始错误——只是附加上下文，帮助用户判断
/// 该向哪个方向排查（bot 权限 vs. chat_id 填写错误 vs. 网络/代理问题等）。
///
/// If the error message indicates a "peer authority/resolution" issue
/// (CHANNEL_INVALID, CHANNEL_PRIVATE, PEER_ID_INVALID, etc.), append an actionable
/// diagnostic hint; other errors pass through unchanged.
///
/// Does not alter or mask the raw error returned by Telegram's server — only adds
/// context to help the user narrow down where to look (bot permissions vs. a wrong
/// chat_id vs. network/proxy issues, etc.).
///
/// Params：
/// - `err` (`String`)：原始错误信息 / Raw error message
/// - `chat_id` (`i64`)：本次使用的数字 chat_id / Numeric chat_id used this run
/// - `username` (`&str`)：本次使用的 username（可为空）/ Username used this run (may be empty)
pub(crate) fn annotate_peer_error(err: String, chat_id: i64, username: &str) -> String {
	let is_peer_issue = [
		"CHANNEL_INVALID",
		"CHANNEL_PRIVATE",
		"PEER_ID_INVALID",
		"CHAT_ID_INVALID",
	]
	.iter()
	.any(|code| err.contains(code));
	if !is_peer_issue {
		return err;
	}
	if !username.is_empty() {
		format!(
			"{err}\n\nHint: username=@{username} was resolved, but Telegram still rejected the \
             target. Make sure the bot has actually been added as a member/admin of this \
             group/channel — a bot cannot message a public group it hasn't joined.",
		)
	} else {
		format!(
			"{err}\n\nHint: chat_id={chat_id} was used with a zero access_hash (the only option \
             this bot has when it has never seen this peer before). This fails unless Telegram \
             already grants the bot implicit authority over it. Checklist:\n\
             1. The bot must be an actual member of this group/channel (add it there first).\n\
             2. Double-check chat_id is correct: for a supergroup/channel it must be the full \
             '-100xxxxxxxxxx' form; for a small (non-super) group it's a plain negative number \
             without the -100 prefix.\n\
             3. If this is a small group that was never upgraded to a supergroup, no access_hash \
             is needed at all — a persistent failure there points to an incorrect chat_id instead.",
		)
	}
}

/// 解析 Telegram Peer（优先通过 username 解析，其次使用数字 chat_id）。
///
/// chat_id 路径的解析策略：
/// 1. 小群组（chat，非超级群组）不需要 access_hash，Telegram 直接接受零凭证。
/// 2. 频道/超级群组需要真实的 access_hash，优先从 session 缓存读取。
/// 3. 缓存未命中（首次使用）时，调用 `channels.GetChannels` 向服务端主动查询——
///    若 bot 已是该频道/超级群组的成员，服务端返回带真实 access_hash 的 Channel 对象，
///    grammers 自动将其写入 session 缓存，之后再读即可拿到真实 hash。
///    若 bot 不是成员，返回 CHANNEL_INVALID 并附带可操作的诊断提示。
///
/// Resolve a Telegram Peer (prefers username resolution, falls back to numeric chat_id).
///
/// chat_id resolution strategy:
/// 1. Small group chats (not supergroups) need no access_hash — zero credential works.
/// 2. Channels/supergroups require a real access_hash — checked in the session cache first.
/// 3. On a cache miss (first use), call `channels.GetChannels` to ask the server directly —
///    if the bot is a member, the server returns a Channel with the real access_hash, which
///    grammers writes into the session cache automatically. If the bot is not a member,
///    the server returns CHANNEL_INVALID and we surface a diagnostic hint.
///
/// Params：
/// - `session` (`&Arc<SqliteSession>`)：Sqlite 会话（用于 access_hash 缓存）/ Sqlite session (for access_hash cache)
/// - `client` (`&Client`)：已登录的 Telegram 客户端 / Signed-in Telegram client
/// - `chat_id` (`i64`)：数字 chat_id（username 为空时使用）/ Numeric chat_id (used when username is empty)
/// - `username` (`&str`)：公开群组/频道 username（优先，可为空）/ Public group/channel username (preferred, may be empty)
pub(crate) async fn resolve_peer(
	session: &Arc<SqliteSession>,
	client: &Client,
	chat_id: i64,
	username: &str,
) -> Result<PeerRef, String> {
	if !username.is_empty() {
		let peer = client
			.resolve_username(username)
			.await
			.map_err(|e| format!("resolve_username failed: {}", e))?
			.ok_or_else(|| {
				format!(
					"username @{username} not found. Note: `username` only works for PUBLIC \
                 groups/channels that have an @username set — a private group's display \
                 name/title is NOT a username. For private groups/channels, leave `username` \
                 empty and use `chat_id` instead."
				)
			})?;
		return peer
			.to_ref()
			.await
			.map_err(|e| format!("to_ref failed for @{}: {}", username, e))?
			.ok_or_else(|| format!("@{} peer_ref unavailable", username));
	}

	let id = peer_id_from_chat_id(chat_id)?;

	// 小群组（chat）没有 access_hash 的概念，零凭证即可访问
	// Small group chats have no concept of access_hash; the zero credential works directly
	if id.kind() == PeerKind::Chat {
		return Ok(id.to_ambient_ref());
	}

	// 优先从 session 缓存读取 access_hash（首次使用时缓存为空）。
	// 缓存未命中时，主动调用 channels.GetChannels 向服务端查询该频道/超级群组——
	// 若 bot 已是成员，服务端会返回带真实 access_hash 的 Channel 对象，
	// grammers 会将其自动写入 session 缓存；之后再从缓存读取即可拿到真实 hash。
	// 这解决了首次使用私密频道时 zero access_hash 导致的 CHANNEL_INVALID 问题。
	//
	// Check session cache for access_hash first (empty on first use).
	// On a cache miss, proactively call channels.GetChannels to ask the server —
	// if the bot is a member, the server returns a Channel with a real access_hash
	// which grammers automatically writes into the session cache; a subsequent cache
	// read then yields the real hash.
	// This fixes the CHANNEL_INVALID error caused by zero access_hash on first use
	// of a private channel/supergroup.
	if let Ok(Some(cached)) = session.peer_ref(id).await {
		return Ok(cached);
	}

	// 缓存未命中：用 zero hash 构造 InputChannel，发起 GetChannels RPC，
	// 直接从返回值里取出真实 access_hash 构造 PeerRef，不依赖自动缓存。
	// Cache miss: call GetChannels with zero hash, extract the real access_hash
	// from the response directly rather than relying on automatic session caching.
	let channel_id = match id.kind() {
		PeerKind::Channel => id
			.bare_id()
			.ok_or_else(|| format!("chat_id {} has no bare id", chat_id))?,
		_ => {
			return Err(format!(
				"chat_id {} resolved to a non-channel peer type; \
             use the full -100xxxxxxxxxx format for supergroups/channels",
				chat_id
			));
		}
	};

	let input_channel = tl::types::InputChannel {
		channel_id,
		access_hash: 0,
	};
	let result = client
		.invoke(&tl::functions::channels::GetChannels {
			id: vec![tl::enums::InputChannel::Channel(input_channel)],
		})
		.await;

	match result {
		Ok(chats) => {
			// 从返回的 Chat 列表里找到匹配的 Channel，取出其 access_hash 直接构造 PeerRef
			// Find the matching Channel in the returned list and build PeerRef from its access_hash
			for chat in chats.chats() {
				if let tl::enums::Chat::Channel(ch) = chat
					&& ch.id == channel_id
				{
					let hash = ch.access_hash.unwrap_or(0);
					let peer_id = PeerId::channel(ch.id)
						.ok_or_else(|| format!("channel id {} is out of valid range", ch.id))?;
					return Ok(PeerRef {
						id: peer_id,
						auth: PeerAuth::from_hash(hash),
					});
				}
			}
			Err(format!(
				"GetChannels succeeded but channel {} was not in the response; \
                 the bot may not be a member of this channel/supergroup",
				chat_id
			))
		}
		Err(e) => {
			let msg = e.to_string();
			if msg.contains("CHANNEL_INVALID") {
				Err(format!(
					"Cannot resolve private channel/supergroup {chat_id}: {msg}\n\n\
                     Hint: make sure the bot has been added as a member/admin of this \
                     channel or supergroup before sending. The bot must be present so \
                     Telegram can supply its access_hash.",
				))
			} else {
				Err(format!("GetChannels failed for chat_id {chat_id}: {msg}"))
			}
		}
	}
}
