//! 相册发送路径：视频上传、固化、分批发送与重传 / Album send path: video upload,
//! commit, batched sending and re-upload
//!
//! `send_video` 为 true 时的发送路径：
//! 1. 上传封面图并立即通过 UploadMedia 固化，随后清理封面临时产物；
//! 2. 串行上传每个视频分片及其缩略图，上传后立即固化（固化后的 Media 不受
//!    上传 session 约 10 分钟 TTL 的限制），随后清理视频转换临时产物；
//! 3. 以每批最多 10 条相册的形式发送，random_id 按条目位置取自 `send_ids`，
//!    重试与重传后保持不变，由服务端去重；
//! 4. 遇到 FILE_PART_MISSING 时重传全部文件后再次尝试发送（安全网，
//!    固化后的 InputMedia 实际上不会触发该错误）。
//!
//! The send path used when `send_video` is true:
//! 1. Upload the cover image and commit it immediately via UploadMedia, then clean up
//!    cover temporary artifacts;
//! 2. Serially upload each video part and its thumbnail, committing each right after
//!    upload (committed Media is not subject to the ~10-minute upload session TTL),
//!    then clean up video conversion artifacts;
//! 3. Send as albums of up to 10 items per batch, with random_ids taken from
//!    `send_ids` by item position — constant across retries and re-uploads,
//!    so the server can deduplicate;
//! 4. On FILE_PART_MISSING, re-upload all files and try sending again (a safety net —
//!    committed InputMedia should never trigger this error in practice).

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use grammers_client::media::Media;
use grammers_client::tl;

use crate::ids::is_already_delivered;
use crate::upload::{commit_media, upload_with_progress};

use super::SendCtx;
use super::prepare::{PartMeta, PreparedCover};

/// 固化后的视频分片，包含服务端永久 Media 引用和元数据
/// Committed video part: server-side permanent Media reference + metadata
struct CommittedPart {
	/// 已通过 UploadMedia 固化的媒体 / Media committed via UploadMedia
	media: Media,
}

/// 串行上传每个视频片段及其缩略图，上传后立即固化。
///
/// 缩略图文件在上传后立即删除（无论上传成败）；若缩略图上传失败，错误在删除
/// 临时文件之后才向上传播。首次调用成功后，调用方会删除视频转换临时产物——
/// 因此 FILE_PART_MISSING 触发的重传仅在转换产物仍存在时才有意义。
///
/// Serial upload + immediate commit for each video part and its thumbnail.
///
/// Each thumbnail file is deleted right after its upload (regardless of success);
/// if a thumbnail upload fails, the error propagates only after the temporary file
/// has been deleted. After the first successful call, the caller deletes the video
/// conversion artifacts — so a FILE_PART_MISSING re-upload only makes sense while
/// the conversion artifacts still exist.
///
/// Params：
/// - `ctx` (`&SendCtx`)：发送路径共享上下文 / Context shared by all send paths
/// - `effective_parts` (`&[PathBuf]`)：最终有效视频分片路径列表 / Final effective video part paths
/// - `part_metas` (`&[PartMeta]`)：与分片一一对应的元数据 / Metadata matching the parts one-to-one
///
/// # 返回值 / Returns
/// 按分片顺序固化的媒体列表，失败时返回错误。
/// Media committed in part order, or error on failure.
async fn upload_and_commit_parts(
	ctx: &SendCtx<'_>,
	effective_parts: &[PathBuf],
	part_metas: &[PartMeta],
) -> Result<Vec<CommittedPart>, String> {
	let mut parts: Vec<CommittedPart> = Vec::new();
	for (part_path, meta) in effective_parts.iter().zip(part_metas.iter()) {
		let thumb_uploaded = if let Some(ref tp) = meta.thumb_path {
			let t =
				upload_with_progress(ctx.client, tp, Arc::clone(&ctx.done), ctx.upload_total).await;
			let _ = fs::remove_file(tp);
			Some(t?)
		} else {
			None
		};

		let video_uploaded = upload_with_progress(
			ctx.client,
			part_path,
			Arc::clone(&ctx.done),
			ctx.upload_total,
		)
		.await?;

		// 直接构建 InputMediaUploadedDocument，避免访问私有字段
		// Build InputMediaUploadedDocument directly to avoid accessing private fields
		let ext = part_path
			.extension()
			.and_then(|e| e.to_str())
			.unwrap_or("mp4")
			.to_lowercase();
		let mime = if ext == "mkv" {
			"video/x-matroska"
		} else {
			"video/mp4"
		};
		let raw_media: tl::enums::InputMedia = tl::types::InputMediaUploadedDocument {
			nosound_video: false,
			force_file: false,
			spoiler: false,
			file: video_uploaded.raw,
			thumb: thumb_uploaded.map(|t| t.raw),
			mime_type: mime.to_string(),
			attributes: vec![
				tl::types::DocumentAttributeFilename {
					file_name: part_path.file_name().unwrap().to_string_lossy().to_string(),
				}
				.into(),
				tl::types::DocumentAttributeVideo {
					round_message: false,
					supports_streaming: true,
					nosound: false,
					duration: meta.duration,
					w: meta.w,
					h: meta.h,
					preload_prefix_size: None,
					video_start_ts: None,
					video_codec: None,
				}
				.into(),
			],
			stickers: None,
			ttl_seconds: None,
			video_cover: None,
			video_timestamp: None,
		}
		.into();

		let committed = commit_media(ctx.client, ctx.peer, raw_media).await?;
		parts.push(CommittedPart { media: committed });
	}
	Ok(parts)
}

/// 从固化的 Media 重建 InputSingleMedia 列表（用于发送重试）。
/// 每个条目的 random_id 按位置取自 send_ids，重试与重传后都保持不变。
/// 说明文字放在最后一个条目上，其余条目的文字为空。
///
/// Rebuild the InputSingleMedia list from committed Media (for send retry).
/// Each item's random_id comes from send_ids by position and stays the same across
/// retries and re-uploads. The caption goes on the last item; all other items
/// carry empty text.
///
/// Params：
/// - `ctx` (`&SendCtx`)：发送路径共享上下文（提供 random_id 与说明文字）/ Context shared by all send paths (provides random_ids and caption)
/// - `cover` (`&Option<Media>`)：已固化的封面图（可空，排在最前）/ Committed cover image (optional, ordered first)
/// - `parts` (`&[CommittedPart]`)：已固化的视频分片列表 / Committed video parts
///
/// # 返回值 / Returns
/// 可直接用于 SendMultiMedia 的条目列表；某个固化媒体无法重建 InputMedia 时返回错误。
/// Items ready for SendMultiMedia, or error when a committed media cannot be
/// rebuilt into InputMedia.
fn build_items(
	ctx: &SendCtx<'_>,
	cover: &Option<Media>,
	parts: &[CommittedPart],
) -> Result<Vec<tl::enums::InputSingleMedia>, String> {
	let medias: Vec<&Media> = cover.iter().chain(parts.iter().map(|p| &p.media)).collect();
	let n_items = medias.len();
	let ids = ctx.send_ids.album_ids(n_items);
	let mut items = Vec::with_capacity(n_items);
	for (idx, media) in medias.into_iter().enumerate() {
		let raw = media
			.to_raw_input_media()
			.ok_or_else(|| "committed media cannot be re-sent".to_string())?;
		// 说明文字放在最后一个条目上 / Caption goes on the last item
		let is_last = idx + 1 == n_items;
		let (message, entities) = if is_last {
			(ctx.caption_text.clone(), ctx.caption_entities.clone())
		} else {
			(String::new(), None)
		};
		items.push(
			tl::types::InputSingleMedia {
				media: raw,
				random_id: ids[idx],
				message,
				entities,
			}
			.into(),
		);
	}
	Ok(items)
}

/// 相册发送路径：上传封面图与视频分片、固化后分批发送，必要时重传。
///
/// 每批最多 10 条发送相册。固化后的 InputMedia 不会有 FILE_PART_MISSING，
/// 但仍保留重传逻辑以防万一。发送重试使用固定 random_id，服务端据此去重；
/// 返回 RANDOM_ID_DUPLICATE 视为已送达。
///
/// Album send path: upload cover and video parts, commit, then send in batches,
/// re-uploading when necessary.
///
/// Albums are sent in batches of max 10. Committed InputMedia won't get
/// FILE_PART_MISSING, but the re-upload logic is kept as a safety net.
/// Send retries use fixed random_ids so the server can deduplicate;
/// RANDOM_ID_DUPLICATE is treated as delivered.
///
/// Params：
/// - `ctx` (`&SendCtx`)：发送路径共享上下文 / Context shared by all send paths
/// - `cover` (`&PreparedCover`)：封面图准备结果 / Cover preparation result
/// - `converted_parts` (`&[PathBuf]`)：视频格式转换临时产物（上传完成后清理）/ Video conversion temporary artifacts (cleaned up after upload)
/// - `effective_parts` (`&[PathBuf]`)：最终有效视频分片路径列表 / Final effective video part paths
/// - `part_metas` (`&[PartMeta]`)：与分片一一对应的元数据 / Metadata matching the parts one-to-one
pub(crate) async fn send_album(
	ctx: &SendCtx<'_>,
	cover: &PreparedCover,
	converted_parts: &[PathBuf],
	effective_parts: &[PathBuf],
	part_metas: &[PartMeta],
) -> Result<(), String> {
	// 上传封面图并立即固化 / Upload cover and commit immediately
	let committed_cover: Option<Media> = if let Some(img) = cover.effective.as_deref() {
		let uploaded =
			upload_with_progress(ctx.client, img, Arc::clone(&ctx.done), ctx.upload_total).await?;
		let raw: tl::enums::InputMedia = tl::types::InputMediaUploadedPhoto {
			spoiler: false,
			live_photo: false,
			file: uploaded.raw,
			stickers: None,
			ttl_seconds: None,
			video: None,
		}
		.into();
		Some(commit_media(ctx.client, ctx.peer, raw).await?)
	} else {
		None
	};
	cover.cleanup_tmp_files();

	let mut committed_parts = upload_and_commit_parts(ctx, effective_parts, part_metas).await?;
	for tmp in converted_parts {
		let _ = fs::remove_file(tmp);
	}

	// 每批最多 10 条发送相册。固化后的 InputMedia 不会有 FILE_PART_MISSING，
	// 但仍保留重传逻辑以防万一。
	// Send album in batches of max 10. Committed InputMedia won't get FILE_PART_MISSING,
	// but keep re-upload logic as a safety net.
	const MAX_ALBUM: usize = 10;
	const MAX_SEND: u32 = 5;
	const MAX_REUPLOAD: u32 = 3;
	const SEND_RETRY_DELAY: Duration = Duration::from_secs(30);

	let mut reupload_count = 0u32;
	loop {
		let n_batches = build_items(ctx, &committed_cover, &committed_parts)?
			.len()
			.div_ceil(MAX_ALBUM);
		let mut need_reupload = false;
		let mut send_err = String::new();

		'batches: for batch_idx in 0..n_batches {
			let start = batch_idx * MAX_ALBUM;
			let mut send_attempt = 0u32;
			loop {
				let batch: Vec<tl::enums::InputSingleMedia> =
					build_items(ctx, &committed_cover, &committed_parts)?
						.into_iter()
						.skip(start)
						.take(MAX_ALBUM)
						.collect();
				// 同一批次每次重试都使用相同的 random_id，服务端据此去重
				// Every retry of a batch uses the same random_ids, so the server deduplicates
				let result = ctx
					.client
					.invoke(&tl::functions::messages::SendMultiMedia {
						silent: false,
						background: false,
						clear_draft: false,
						peer: (&ctx.peer).into(),
						reply_to: None,
						schedule_date: None,
						multi_media: batch,
						send_as: None,
						noforwards: false,
						update_stickersets_order: false,
						invert_media: false,
						quick_reply_shortcut: None,
						effect: None,
						allow_paid_floodskip: false,
						allow_paid_stars: None,
					})
					.await;
				match result {
					Ok(_) => break,
					Err(e) if is_already_delivered(&e) => {
						eprintln!(
							"album batch {} was already delivered (RANDOM_ID_DUPLICATE); treating as sent",
							batch_idx + 1
						);
						break;
					}
					Err(e) => {
						let msg = format!("send_album (batch {}) failed: {}", batch_idx + 1, e);
						if msg.contains("FILE_PART_MISSING") {
							need_reupload = true;
							send_err = msg;
							break 'batches;
						}
						send_attempt += 1;
						if send_attempt >= MAX_SEND {
							return Err(msg);
						}
						eprintln!(
							"send failed (attempt {}/{}): {}. retrying in {:?}…",
							send_attempt, MAX_SEND, msg, SEND_RETRY_DELAY
						);
						tokio::time::sleep(SEND_RETRY_DELAY).await;
					}
				}
			}
		}

		if !need_reupload {
			break;
		}

		reupload_count += 1;
		if reupload_count > MAX_REUPLOAD {
			return Err(format!("{} (re-upload limit reached)", send_err));
		}
		eprintln!(
			"FILE_PART_MISSING, re-uploading all files (attempt {}/{})…",
			reupload_count, MAX_REUPLOAD
		);
		ctx.done.store(0, Ordering::Relaxed);
		committed_parts = upload_and_commit_parts(ctx, effective_parts, part_metas).await?;
	}

	Ok(())
}
