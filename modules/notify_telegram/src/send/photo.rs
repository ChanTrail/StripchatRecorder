//! 单图发送路径：仅封面图与说明文字 / Photo-only send path: cover image with caption
//!
//! `send_video` 为 false 且存在封面图时的发送路径：上传封面图后不做 UploadMedia
//! 固化，直接以 InputMediaUploadedPhoto 引用上传文件发送单条图文消息。
//! 发送重试使用固定 random_id（`send_ids.single`），重试对服务端幂等；
//! 返回 RANDOM_ID_DUPLICATE 视为已送达。
//!
//! The send path used when `send_video` is false and a cover image exists: the cover
//! is uploaded and sent directly as a single photo message referencing the uploaded
//! file via InputMediaUploadedPhoto, without an UploadMedia commit. Send retries use
//! a fixed random_id (`send_ids.single`), making retries idempotent on the server;
//! RANDOM_ID_DUPLICATE is treated as delivered.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use grammers_client::tl;

use crate::ids::is_already_delivered;
use crate::upload::upload_with_progress;

use super::SendCtx;
use super::prepare::PreparedCover;

/// 仅发送封面图和说明文字。
///
/// 上传完成后立即清理封面图的格式转换/缩放临时产物，再进入发送重试循环。
/// 与相册路径不同，本路径不重传文件：上传成功后发送阶段不再依赖本地文件，
/// 失败时仅重试发送请求本身。
///
/// Send cover image with caption only.
///
/// The cover's format-conversion/resize temporary artifacts are cleaned up right after
/// the upload completes, before entering the send retry loop. Unlike the album path,
/// this path never re-uploads the file: after a successful upload the send phase no
/// longer depends on the local file, so failures only retry the send request itself.
///
/// Params：
/// - `ctx` (`&SendCtx`)：发送路径共享上下文 / Context shared by all send paths
/// - `img` (`&Path`)：最终有效封面图路径 / Final effective cover image path
/// - `cover` (`&PreparedCover`)：封面图准备结果（用于清理临时产物）/ Cover preparation result (used for temporary artifact cleanup)
pub(crate) async fn send_photo(
	ctx: &SendCtx<'_>,
	img: &Path,
	cover: &PreparedCover,
) -> Result<(), String> {
	let uploaded =
		upload_with_progress(ctx.client, img, Arc::clone(&ctx.done), ctx.upload_total).await?;
	cover.cleanup_tmp_files();

	const MAX_SEND: u32 = 5;
	const SEND_RETRY_DELAY: Duration = Duration::from_secs(30);
	let mut send_attempt = 0u32;
	loop {
		// 固定 random_id（send_ids.single），重试对服务端幂等
		// Fixed random_id (send_ids.single) keeps retries idempotent on the server
		let result = ctx
			.client
			.invoke(&tl::functions::messages::SendMedia {
				silent: false,
				background: false,
				clear_draft: false,
				peer: (&ctx.peer).into(),
				reply_to: None,
				media: tl::types::InputMediaUploadedPhoto {
					spoiler: false,
					file: uploaded.raw.clone(),
					stickers: None,
					ttl_seconds: None,
					live_photo: false,
					video: None,
				}
				.into(),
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
			})
			.await;
		match result {
			Ok(_) => break,
			Err(e) if is_already_delivered(&e) => {
				eprintln!(
					"photo message was already delivered (RANDOM_ID_DUPLICATE); treating as sent"
				);
				break;
			}
			Err(e) => {
				send_attempt += 1;
				let err = format!("send_message (photo) failed: {}", e);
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
