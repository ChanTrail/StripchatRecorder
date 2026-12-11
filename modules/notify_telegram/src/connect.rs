//! MTProto 会话与连接建立 / MTProto session and connection establishment
//!
//! 负责定位 Sqlite 会话文件、按激进的自动重试策略创建 SenderPool 连接池、
//! 在后台驱动连接 runner，并完成 Bot 登录（会话已存在时跳过）。
//!
//! Locates the Sqlite session file, creates the SenderPool connection pool with an
//! aggressive auto-retry policy, drives the connection runner in the background,
//! and performs bot sign-in (skipped when a session already exists).

use std::fs;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use grammers_client::Client;
use grammers_client::client::ClientConfiguration;
use grammers_client::sender::{AutoSleep, ConnectionParams, SenderPool};
use grammers_session::storages::SqliteSession;

/// 获取 Telegram 会话文件路径（存储在系统配置目录下）。
/// Get the Telegram session file path (stored in the system config directory).
///
/// Params：
/// - `api_id` (`i32`)：Telegram API ID（会话文件按它命名）/ Telegram API ID (session file is named after it)
pub(crate) fn session_path(api_id: i32) -> PathBuf {
	let base = dirs::config_dir()
		.unwrap_or_else(|| PathBuf::from("."))
		.join("notify_telegram");
	fs::create_dir_all(&base).ok();
	base.join(format!("{}.db", api_id))
}

/// 建立 MTProto 连接并进行 Bot 登录，返回会话与客户端。
/// Establish the MTProto connection and perform bot sign-in, returning the session and client.
///
/// Params：
/// - `api_id` (`i32`)：Telegram API ID / Telegram API ID
/// - `api_hash` (`&str`)：Telegram API Hash / Telegram API Hash
/// - `bot_token` (`&str`)：Bot Token（从 @BotFather 获取）/ Bot token (from @BotFather)
/// - `proxy` (`&str`)：代理地址（支持 http://、socks5://，可为空）/ Proxy URL (http:// or socks5://, may be empty)
///
/// # 返回值 / Returns
/// 成功时返回 `(session, client)`；失败时返回错误。
/// `(session, client)` on success, or error on failure.
pub(crate) async fn connect_and_sign_in(
	api_id: i32,
	api_hash: &str,
	bot_token: &str,
	proxy: &str,
) -> Result<(Arc<SqliteSession>, Client), String> {
	let session = Arc::new(
		SqliteSession::open(&session_path(api_id))
			.await
			.map_err(|e| format!("open session failed: {}", e))?,
	);

	// 配置激进的 retry policy：I/O 错误视为 5 秒 flood，flood wait 阈值提高到 5 分钟，
	// 每个请求最多自动重试 1 次（与 grammers 0.10 的 AutoSleep 行为一致）
	// Aggressive retry policy: treat I/O errors as 5s flood, raise flood-wait threshold to 5 min,
	// auto-retry each request at most once (matches grammers 0.10 AutoSleep behavior)
	let conn_params = ConnectionParams {
		proxy_url: if proxy.is_empty() {
			None
		} else {
			Some(proxy.to_string())
		},
		retry_policy: Box::new(AutoSleep {
			tries: NonZeroU32::MIN,
			threshold: Duration::from_secs(300),
			io_errors_as_flood_of: Some(Duration::from_secs(5)),
		}),
		..Default::default()
	};

	// 创建连接池并在后台运行 / Create connection pool and run in background
	let pool = SenderPool::with_configuration(Arc::clone(&session), api_id, conn_params);
	let runner = pool.runner;
	// pool.updates（未处理的更新流）在此模块中未被消费——这是符合预期的：本模块是
	// 一次性 CLI 进程，只需要发送一条消息就退出，不需要长期监听更新。
	// pool.updates (the raw update stream) is intentionally left undrained — this
	// module is a one-shot CLI process that only needs to send a single message and
	// exit; it has no need to listen for updates long-term.
	drop(pool.updates);
	tokio::spawn(async move { runner.run().await });
	let client = Client::with_configuration(
		pool.handle,
		ClientConfiguration {
			auto_cache_peers: true,
		},
	);

	// Bot 登录（会话已存在时跳过）/ Bot sign-in (skipped if session already exists)
	if !client
		.is_authorized()
		.await
		.map_err(|e| format!("is_authorized failed: {}", e))?
	{
		client
			.bot_sign_in(bot_token, api_hash)
			.await
			.map_err(|e| format!("bot_sign_in failed: {}", e))?;
	}

	Ok((session, client))
}
