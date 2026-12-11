//! 文件上传与媒体固化 / File upload and media committing
//!
//! 直接调用底层 TL 函数完成两件工作：
//! 1. `upload_with_progress`：把文件按 512 KB 分块上传到 Telegram，保持同一 `file_id`，
//!    网络中断后从上次成功的分块处继续，并按 PROGRESS/STATUS 协议上报进度与速度；
//! 2. `commit_media`：上传完成后立即调用 messages.UploadMedia 把媒体固化到服务端，
//!    使其不受上传 session 约 10 分钟 TTL 的限制。
//!
//! Performs two pieces of work by invoking raw TL functions directly:
//! 1. `upload_with_progress`: uploads a file to Telegram in 512 KB chunks under a single
//!    `file_id`, resuming from the last successful part after network interruptions and
//!    reporting progress/speed via the PROGRESS/STATUS protocol;
//! 2. `commit_media`: immediately commits an uploaded media via messages.UploadMedia so it
//!    is no longer subject to the ~10-minute upload session TTL.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use grammers_client::Client;
use grammers_client::media::Uploaded;
use grammers_client::tl;
use grammers_session::types::PeerRef;
use pp_utils::format_speed;
use tokio::io::AsyncReadExt;

/// 进度上报的缩放基数 / Progress reporting scale base
const PROGRESS_SCALE: usize = 10_000;

/// 上传文件到 Telegram，支持断点续传、进度上报。
///
/// 直接调用底层 `SaveBigFilePart` TL 函数，保持同一 `file_id`，
/// 网络中断后从上次成功的分块处继续，而不是从头重传。
///
/// Upload a file to Telegram with resumable upload and progress reporting.
///
/// Calls the underlying `SaveBigFilePart` TL function directly, keeping the same
/// `file_id` across retries so that interrupted uploads resume from the last
/// successfully uploaded part instead of restarting from the beginning.
///
/// Params：
/// - `client` (`&Client`)：已登录的 Telegram 客户端 / Signed-in Telegram client
/// - `path` (`&Path`)：待上传文件路径 / Path of the file to upload
/// - `done` (`Arc<AtomicUsize>`)：跨重试持续累计的已上传字节计数器 / Uploaded-bytes counter accumulating across retries
/// - `total` (`usize`)：预计算的上传总字节数 / Pre-calculated total upload bytes
pub(crate) async fn upload_with_progress(
	client: &Client,
	path: &Path,
	done: Arc<AtomicUsize>,
	total: usize,
) -> Result<Uploaded, String> {
	// 每个分块 512 KB（Telegram 最大分块大小）/ 512 KB per chunk (Telegram max chunk size)
	const CHUNK_SIZE: usize = 512 * 1024;
	// 单个分块的最大重试次数 / Max retries per chunk
	const MAX_CHUNK_RETRIES: u32 = 20;
	// 重试延迟序列（秒）/ Retry delay sequence (seconds)
	const RETRY_DELAYS: [u64; 6] = [10, 20, 30, 40, 50, 60];

	let name = path.file_name().unwrap().to_string_lossy().to_string();

	let mut file = tokio::fs::File::open(path)
		.await
		.map_err(|e| format!("open {} failed: {}", path.display(), e))?;
	let size = file
		.metadata()
		.await
		.map_err(|e| format!("metadata failed: {}", e))?
		.len() as usize;

	// 与 grammers 保持一致：> 10MB 用大文件接口，否则用小文件接口
	// Match grammers behavior: use big-file API for >10MB, small-file API otherwise.
	// InputMediaUploadedPhoto requires InputFile (small), not InputFileBig — using the wrong
	// one causes PHOTO_SAVE_FILE_INVALID.
	const BIG_FILE_THRESHOLD: usize = 10 * 1024 * 1024;
	let is_big = size > BIG_FILE_THRESHOLD;

	let total_parts = size.div_ceil(CHUNK_SIZE) as i32;
	// 生成一次性 file_id，整个上传过程保持不变 / Generate file_id once; keep it for the entire upload
	let file_id = {
		use std::time::{SystemTime, UNIX_EPOCH};
		let t = SystemTime::now()
			.duration_since(UNIX_EPOCH)
			.unwrap_or_default();
		let nanos = t.as_nanos() as i64;
		let len_hash = (path.as_os_str().len() as i64).wrapping_mul(0x9e3779b97f4a7c15_u64 as i64);
		nanos ^ len_hash
	};

	let mut buf = vec![0u8; CHUNK_SIZE];
	let mut speed_bytes: usize = 0;
	let mut speed_last = Instant::now();
	// md5 仅小文件需要 / md5 only needed for small files
	let mut md5_ctx = md5::Context::new();

	for part in 0..total_parts {
		// 读取当前分块 / Read current chunk
		let mut read = 0usize;
		while read < CHUNK_SIZE {
			match file.read(&mut buf[read..]).await {
				Ok(0) => break,
				Ok(n) => read += n,
				Err(e) => return Err(format!("read chunk {} failed: {}", part, e)),
			}
		}
		if read == 0 {
			break;
		}
		let chunk = buf[..read].to_vec();
		if !is_big {
			md5_ctx.consume(&chunk);
		}

		// 带重试的分块上传 / Upload chunk with retry
		let mut chunk_attempt = 0u32;
		loop {
			let result = if is_big {
				client
					.invoke(&tl::functions::upload::SaveBigFilePart {
						file_id,
						file_part: part,
						file_total_parts: total_parts,
						bytes: chunk.clone(),
					})
					.await
			} else {
				client
					.invoke(&tl::functions::upload::SaveFilePart {
						file_id,
						file_part: part,
						bytes: chunk.clone(),
					})
					.await
			};

			match result {
				Ok(true) => break,
				Ok(false) => {
					let err = format!("server rejected part {}", part);
					chunk_attempt += 1;
					if chunk_attempt >= MAX_CHUNK_RETRIES {
						return Err(err);
					}
					let delay =
						RETRY_DELAYS[(chunk_attempt as usize - 1).min(RETRY_DELAYS.len() - 1)];
					eprintln!(
						"chunk {}/{} attempt {}/{}: {}. retrying in {}s…",
						part + 1,
						total_parts,
						chunk_attempt,
						MAX_CHUNK_RETRIES,
						err,
						delay
					);
					tokio::time::sleep(Duration::from_secs(delay)).await;
				}
				Err(e) => {
					let err = format!("part {} upload error: {}", part, e);
					chunk_attempt += 1;
					if chunk_attempt >= MAX_CHUNK_RETRIES {
						return Err(err);
					}
					let delay =
						RETRY_DELAYS[(chunk_attempt as usize - 1).min(RETRY_DELAYS.len() - 1)];
					eprintln!(
						"chunk {}/{} attempt {}/{}: {}. retrying in {}s…",
						part + 1,
						total_parts,
						chunk_attempt,
						MAX_CHUNK_RETRIES,
						err,
						delay
					);
					tokio::time::sleep(Duration::from_secs(delay)).await;
				}
			}
		}

		// 更新进度和速度 / Update progress and speed
		if total > 0 {
			let new_done = done.fetch_add(read, Ordering::Relaxed) + read;
			speed_bytes += read;
			let scaled = ((new_done as u128) * (PROGRESS_SCALE as u128) / (total as u128))
				.min(PROGRESS_SCALE as u128) as usize;
			println!("PROGRESS:{}/{}", scaled, PROGRESS_SCALE);
			use std::io::Write;
			let _ = std::io::stdout().flush();

			let elapsed = speed_last.elapsed();
			if elapsed >= Duration::from_secs(1) {
				let bps = speed_bytes as f64 / elapsed.as_secs_f64();
				println!("STATUS:{}", format_speed(bps));
				let _ = std::io::stdout().flush();
				speed_bytes = 0;
				speed_last = Instant::now();
			}
		}
	}

	Ok(Uploaded::from_raw(if is_big {
		tl::types::InputFileBig {
			id: file_id,
			parts: total_parts,
			name,
		}
		.into()
	} else {
		tl::types::InputFile {
			id: file_id,
			parts: total_parts,
			name,
			md5_checksum: format!("{:x}", md5_ctx.finalize()),
		}
		.into()
	}))
}

/// 上传单个文件后立即调用 messages.UploadMedia 固化到服务端，带重试。
/// 固化后的 Media 不受上传 session TTL 限制（约 10 分钟），可安全地在之后发送。
///
/// Upload a file then immediately commit it via messages.UploadMedia, with retry.
/// Committed Media is not subject to the ~10-minute upload session TTL.
///
/// `peer` 传入实际解析出的目标 peer（与后面 send_album/send_message 用的是
/// 同一个 `PeerRef`），而不是 `InputPeer::Empty`。
///
/// 官方文档字面上写"peer can be inputPeerEmpty for bots"，此前据此认为传空
/// 是安全的；但实测（本项目对私密群组的两轮真实测试，以及第三方 MTProto 客户端
/// MadelineProto 的公开 issue：<https://github.com/danog/MadelineProto/issues/689>，
/// 同样在 uploadMedia 传空 peer 时报 PEER_ID_INVALID，改传真实目标 peer 后问题
/// 消失）一致表明：至少对私密群组/频道场景，服务端在 uploadMedia 阶段确实会
/// 校验 peer——传空反而触发了这个校验的失败路径（此前误以为传空能跳过校验，
/// 实际上传空本身就是一种会被拒绝的取值）。
///
/// 改用真实 peer 后，uploadMedia 和最终发送使用的是同一个已解析目标——不存在
/// "先用一个假 peer 上传、再用另一个真 peer 发送"之间的不一致，逻辑上也更简单、
/// 更符合直觉。
///
/// `peer` is the actual resolved target peer (the same `PeerRef` used later by
/// send_album/send_message), not `InputPeer::Empty`.
///
/// The official docs literally say "peer can be inputPeerEmpty for bots", which
/// previously led us to assume passing empty was safe here. But real-world testing
/// (two rounds of live testing against private groups in this project, plus a public
/// issue from the MadelineProto MTProto client:
/// <https://github.com/danog/MadelineProto/issues/689>, which hit the same
/// PEER_ID_INVALID on uploadMedia with an empty peer and resolved it by supplying
/// the real target peer) consistently shows: at least for private groups/channels,
/// the server does validate the peer during uploadMedia — passing empty triggers
/// this validation's failure path (previously assumed empty would skip validation
/// entirely; in reality, empty itself is a value the validation rejects).
///
/// Using the real peer means uploadMedia and the final send target the exact same
/// resolved peer — no inconsistency between "upload against a fake peer, then send
/// to a different real one", which is also simpler and more intuitive.
///
/// Params：
/// - `client` (`&Client`)：已登录的 Telegram 客户端 / Signed-in Telegram client
/// - `peer` (`PeerRef`)：实际解析出的目标 peer / The actual resolved target peer
/// - `raw_media` (`tl::enums::InputMedia`)：待固化的原始 InputMedia / Raw InputMedia to commit
pub(crate) async fn commit_media(
	client: &Client,
	peer: PeerRef,
	raw_media: tl::enums::InputMedia,
) -> Result<grammers_client::media::Media, String> {
	const MAX_RETRIES: u32 = 10;
	const DELAYS: [u64; 5] = [5, 10, 20, 40, 60];
	let mut attempt = 0u32;
	loop {
		match client
			.invoke(&tl::functions::messages::UploadMedia {
				business_connection_id: None,
				peer: (&peer).into(),
				media: raw_media.clone(),
			})
			.await
		{
			Ok(committed) => {
				return grammers_client::media::Media::from_raw(committed)
					.ok_or_else(|| "UploadMedia returned unrecognized media type".to_string());
			}
			Err(e) => {
				attempt += 1;
				if attempt >= MAX_RETRIES {
					return Err(format!(
						"UploadMedia failed after {} attempts: {}",
						attempt, e
					));
				}
				let delay = DELAYS[(attempt as usize - 1).min(DELAYS.len() - 1)];
				eprintln!(
					"UploadMedia attempt {}/{} failed: {}. retrying in {}s…",
					attempt, MAX_RETRIES, e, delay
				);
				tokio::time::sleep(Duration::from_secs(delay)).await;
			}
		}
	}
}
