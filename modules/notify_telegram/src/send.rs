//! 上传与发送编排 / Upload and send orchestration
//!
//! 核心异步流程：建立连接、转换/准备媒体、并行上传封面图与视频（分片）、
//! 以相册/单图/纯文字三种路径幂等地发送消息。
//!
//! Core async flow: establish the connection, convert/prepare media, upload cover and
//! video (parts), and send messages idempotently via one of the three paths
//! (album / photo-only / text-only).
//!
//! # 结构 / Structure
//! 本文件为编排层：构建说明文字、建立连接、调用媒体准备逻辑，并按参数分发到
//! 三条发送路径之一。各职责的实现位于子模块中：`prepare`（封面/视频格式转换与
//! 元数据提取）、`album`（视频相册上传/固化/发送/重传）、`photo`（单图发送）、
//! `text`（纯文字发送）。
//!
//! This file is the orchestration layer: it builds the caption, establishes the
//! connection, invokes media preparation, and dispatches to one of the three send
//! paths. Implementations live in the submodules: `prepare` (cover/video conversion
//! and metadata extraction), `album` (video-album upload/commit/send/re-upload),
//! `photo` (photo-only send), `text` (text-only send).

mod album;
mod photo;
mod prepare;
mod text;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;

use grammers_client::Client;
use grammers_client::tl;
use grammers_session::types::PeerRef;

use crate::caption::build_caption;
use crate::connect::connect_and_sign_in;
use crate::ids::SendIds;
use crate::peer::resolve_peer;

/// 三条发送路径共享的上下文：已登录客户端、目标 peer、说明文字与格式化实体、
/// 进度计数器和固定的 random_id 集合。
///
/// 说明文字与实体在上下文中各存一份 owned 拷贝，各发送路径在构造请求时再按需
/// 克隆——数据量极小（一条消息的文字），代价可以忽略。
///
/// Context shared by the three send paths: signed-in client, target peer, caption
/// text and formatting entities, progress counters, and the fixed random_id set.
///
/// The caption text and entities are each stored once as owned copies in the context;
/// send paths clone them again when building requests — the data is tiny (one
/// message's text), so the cost is negligible.
pub(crate) struct SendCtx<'a> {
	/// 已登录的 Telegram 客户端 / Signed-in Telegram client
	pub(crate) client: &'a Client,
	/// 实际解析出的目标 peer / The actual resolved target peer
	pub(crate) peer: PeerRef,
	/// 说明文字 / Caption text
	pub(crate) caption_text: String,
	/// 说明文字的格式化实体（为空时为 None）/ Caption formatting entities (None when empty)
	pub(crate) caption_entities: Option<Vec<tl::enums::MessageEntity>>,
	/// 跨重试持续累计的已上传字节计数器 / Uploaded-bytes counter accumulating across retries
	pub(crate) done: Arc<AtomicUsize>,
	/// 预计算的上传总字节数 / Pre-calculated total upload bytes
	pub(crate) upload_total: usize,
	/// 整个模块运行内固定不变的 random_id 集合 / random_id set fixed for the whole module run
	pub(crate) send_ids: &'a SendIds,
}

/// 核心异步函数：建立 Telegram 连接、上传文件并发送消息。
/// Core async function: establish Telegram connection, upload files, and send messages.
///
/// 流程：
/// 1. 建立 MTProto 连接并进行 Bot 登录
/// 2. 转换封面图格式（若需要）
/// 3. 转换/重封装视频格式（若需要）
/// 4. 并行上传封面图、视频缩略图和视频文件
/// 5. 以相册形式发送（封面图 + 视频，每批最多 10 条）
///
/// Flow:
/// 1. Establish MTProto connection and bot sign-in
/// 2. Convert cover image format if needed
/// 3. Convert/remux video format if needed
/// 4. Upload cover image, video thumbnails, and video files
/// 5. Send as album (cover + videos, up to 10 per batch)
///
/// `upload_bytes_done` 和 `upload_bytes_total` 从外部传入，在整个重试循环中持续累计，
/// 保证进度条在每次重连重试时不从 0 重置。每次外层重试开始时，调用方将 `upload_bytes_done`
/// 重置为 0 后再传入。
///
/// `upload_bytes_done` and `upload_bytes_total` are passed in from the outer scope so they
/// persist across the entire retry loop, preventing the progress bar from resetting to 0 on
/// each reconnect retry. The caller resets `upload_bytes_done` to 0 at the start of each
/// outer attempt.
///
/// 幂等发送：三处发送都直接调用原始 TL 请求（SendMultiMedia/SendMedia/SendMessage），
/// random_id 取自调用方传入的 `send_ids`（整个模块运行只创建一次）。服务端已收到但
/// 客户端报错时，重试用同一 random_id 由服务端去重；返回 RANDOM_ID_DUPLICATE 视为已送达。
/// 服务端去重记录的保留时长官方文档未写明，因此这是尽力而为的保护。分片上传和
/// UploadMedia 不产生消息，其重试逻辑不受影响。
///
/// Idempotent sending: all three send paths invoke the raw TL requests
/// (SendMultiMedia/SendMedia/SendMessage) with random_ids taken from the caller's `send_ids`
/// (created once per module run). If the server received a request but the client saw an
/// error, the retry reuses the same random_id and the server deduplicates it;
/// RANDOM_ID_DUPLICATE is treated as delivered. How long the server keeps random_ids is not
/// documented, so this is best-effort. Chunk uploads and UploadMedia create no messages, so
/// their retry logic is unchanged.
///
/// Params：
/// - `api_id` (`i32`)：Telegram API ID / Telegram API ID
/// - `api_hash` (`&str`)：Telegram API Hash / Telegram API Hash
/// - `bot_token` (`&str`)：Bot Token / Bot token
/// - `proxy` (`&str`)：代理地址（可为空）/ Proxy URL (may be empty)
/// - `chat_id` (`i64`)：数字 chat_id（username 为空时使用）/ Numeric chat_id (used when username is empty)
/// - `username` (`&str`)：公开群组/频道 username（优先，可为空）/ Public group/channel username (preferred, may be empty)
/// - `model_name` (`&str`)：主播名 / Model name
/// - `timestamp` (`&str`)：录制时间戳字符串 / Recording timestamp string
/// - `duration_str` (`&str`)：格式化后的时长字符串 / Formatted duration string
/// - `file_name` (`&str`)：文件名 / Filename
/// - `file_size_str` (`&str`)：格式化后的文件大小字符串 / Formatted file size string
/// - `input` (`&Path`)：输入视频路径 / Input video path
/// - `cover` (`Option<&Path>`)：封面图路径（可空）/ Cover image path (optional)
/// - `send_video` (`bool`)：是否同时发送视频文件 / Whether to also send the video file
/// - `video_parts` (`&[PathBuf]`)：视频分片路径列表 / Video part paths
/// - `done` (`Arc<AtomicUsize>`)：跨重试持续累计的已上传字节计数器 / Uploaded-bytes counter accumulating across retries
/// - `upload_total` (`usize`)：预计算的上传总字节数 / Pre-calculated total upload bytes
/// - `send_ids` (`&SendIds`)：整个模块运行内固定不变的 random_id 集合 / random_id set fixed for the whole module run
#[allow(clippy::too_many_arguments)]
pub(crate) async fn upload_and_send(
	api_id: i32,
	api_hash: &str,
	bot_token: &str,
	proxy: &str,
	chat_id: i64,
	username: &str,
	model_name: &str,
	timestamp: &str,
	duration_str: &str,
	file_name: &str,
	file_size_str: &str,
	input: &Path,
	cover: Option<&Path>,
	send_video: bool,
	video_parts: &[PathBuf],
	done: Arc<AtomicUsize>,
	upload_total: usize,
	send_ids: &SendIds,
) -> Result<(), String> {
	let (base_caption_text, base_caption_entities) = build_caption(
		model_name,
		timestamp,
		duration_str,
		file_name,
		file_size_str,
		None,
	);
	// 原始 TL 请求的 entities 字段：为空时传 None（与 grammers 内部行为一致）
	// entities field for raw TL requests: None when empty (matches grammers' internal behavior)
	let caption_entities: Option<Vec<tl::enums::MessageEntity>> =
		if base_caption_entities.is_empty() {
			None
		} else {
			Some(base_caption_entities)
		};

	// 建立 MTProto 连接并完成 Bot 登录（会话已存在时跳过登录）
	// Establish the MTProto connection and perform bot sign-in (skipped if session already exists)
	let (session, client) = connect_and_sign_in(api_id, api_hash, bot_token, proxy).await?;

	let peer = resolve_peer(&session, &client, chat_id, username).await?;

	// 准备媒体：封面图格式转换与缩放、视频格式转换、缩略图与元数据提取
	// Prepare media: cover conversion/resize, video conversion, thumbnail and metadata extraction
	let prepared_cover = prepare::prepare_cover(cover)?;
	let (converted_parts, effective_parts) =
		prepare::prepare_video_parts(input, send_video, video_parts)?;
	let part_metas = prepare::extract_part_metas(send_video, &effective_parts);

	// upload_total 和 done 计数器由外部传入，在整个外层重试循环中持续累计，
	// 避免每次重连重试时进度从 0 重置。
	// upload_total and done counter are passed in from the outer scope to persist across
	// the outer retry loop, preventing progress from resetting to 0 on each reconnect attempt.
	let ctx = SendCtx {
		client: &client,
		peer,
		caption_text: base_caption_text,
		caption_entities,
		done,
		upload_total,
		send_ids,
	};

	if send_video {
		album::send_album(
			&ctx,
			&prepared_cover,
			&converted_parts,
			&effective_parts,
			&part_metas,
		)
		.await
	} else if let Some(img) = prepared_cover.effective.as_deref() {
		photo::send_photo(&ctx, img, &prepared_cover).await
	} else {
		text::send_text(&ctx).await
	}
}
