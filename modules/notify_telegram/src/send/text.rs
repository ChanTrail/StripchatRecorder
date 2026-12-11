//! 纯文字发送路径：无封面图且不发送视频 / Text-only send path: no cover image
//! and no video
//!
//! 既不发送视频也没有封面图时的发送路径：仅发送一条带格式化实体的文字消息。
//! 发送失败立即重试（不涉及任何文件上传）；重试使用固定 random_id
//! （`send_ids.single`），对服务端幂等；返回 RANDOM_ID_DUPLICATE 视为已送达。
//!
//! The send path used when neither a video nor a cover image is sent: a single text
//! message with formatting entities. Send failures are retried immediately (no file
//! upload is involved at all); retries use a fixed random_id (`send_ids.single`),
//! making them idempotent on the server; RANDOM_ID_DUPLICATE is treated as delivered.

use std::time::Duration;

use grammers_client::tl;

use crate::ids::is_already_delivered;

use super::SendCtx;

/// 仅发送文字消息，发送失败立即重试（不重新上传）。
///
/// `no_webpage: true` 与原 InputMessage 默认 `link_preview=false` 等价。
///
/// Send a text message only; retry send on failure without re-uploading anything.
///
/// `no_webpage: true` matches the previous InputMessage default `link_preview=false`.
///
/// Params：
/// - `ctx` (`&SendCtx`)：发送路径共享上下文 / Context shared by all send paths
pub(crate) async fn send_text(ctx: &SendCtx<'_>) -> Result<(), String> {
	const MAX_SEND: u32 = 3;
	const SEND_RETRY_DELAY: Duration = Duration::from_secs(30);
	let mut send_attempt = 0u32;
	loop {
		// 固定 random_id（send_ids.single），重试对服务端幂等；
		// no_webpage: true 与原 InputMessage 默认 link_preview=false 等价。
		// Fixed random_id (send_ids.single) keeps retries idempotent on the server;
		// no_webpage: true matches the previous InputMessage default link_preview=false.
		let result = ctx
			.client
			.invoke(&tl::functions::messages::SendMessage {
				no_webpage: true,
				silent: false,
				background: false,
				clear_draft: false,
				peer: (&ctx.peer).into(),
				reply_to: None,
				message: ctx.caption_text.clone(),
				random_id: ctx.send_ids.single,
				reply_markup: None,
				entities: ctx.caption_entities.clone(),
				schedule_date: None,
				schedule_repeat_period: None,
				send_as: None,
				noforwards: false,
				update_stickersets_order: false,
				invert_media: false,
				quick_reply_shortcut: None,
				effect: None,
				allow_paid_floodskip: false,
				allow_paid_stars: None,
				suggested_post: None,
				rich_message: None,
			})
			.await;
		match result {
			Ok(_) => break,
			Err(e) if is_already_delivered(&e) => {
				eprintln!(
					"text message was already delivered (RANDOM_ID_DUPLICATE); treating as sent"
				);
				break;
			}
			Err(e) => {
				send_attempt += 1;
				let err = format!("send_message (text) failed: {}", e);
				if send_attempt >= MAX_SEND {
					return Err(err);
				}
				eprintln!(
					"send failed (attempt {}/{}): {}. retrying in {:?}…",
					send_attempt, MAX_SEND, err, SEND_RETRY_DELAY
				);
				tokio::time::sleep(SEND_RETRY_DELAY).await;
			}
		}
	}

	Ok(())
}
