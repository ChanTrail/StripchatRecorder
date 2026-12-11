//! Telegram 通知后处理模块 / Telegram Notification Post-processing Module
//!
//! 通过 MTProto 协议将录制信息、封面图和视频文件发送到 Telegram 频道或群组。
//! 支持超过 2GB 的大文件（自动分割）、HTTP/SOCKS5 代理，以及多次重连重试。
//!
//! Sends recording info, cover image, and video files to a Telegram channel or group
//! via the MTProto protocol. Supports files over 2GB (auto-split), HTTP/SOCKS5 proxy,
//! and multiple reconnect retries.
//!
//! # 协议 / Protocol
//! - `--describe`: 输出 JSON 格式的模块元数据 / Output module metadata as JSON
//! - 环境变量 `PP_INPUT`: 输入视频文件路径 / Input video file path via env var
//! - 标准输出 `OUTPUT:{path}`: 成功后输出视频路径 / Output video path on success
//! - 标准输出 `PROGRESS:{done}/{total}`: 进度上报 / Progress reporting
//! - 标准输出 `STATUS:{speed}`: 上传速度上报 / Upload speed reporting
//!
//! # 结构 / Structure
//! 本文件为组装层：声明子模块、保存模块元数据、串起主流程 `run()` 与入口 `main()`。
//! 各职责的实现位于子模块中：`caption`（消息文字构建）、`connect`（会话与连接建立）、
//! `ids`（发送幂等 random_id）、`media`（封面/视频媒体准备）、`peer`（Peer 解析与诊断）、
//! `send`（上传发送编排）、`split`（视频分割）、`upload`（分块上传与媒体固化）。
//!
//! This file is the assembly layer: it declares the submodules, holds the module metadata,
//! and wires up the main flow `run()` and the entry point `main()`. Implementations live
//! in the submodules: `caption` (message text building), `connect` (session/connection
//! establishment), `ids` (send-idempotency random_ids), `media` (cover/video media
//! preparation), `peer` (peer resolution and diagnostics), `send` (upload/send
//! orchestration), `split` (video splitting), `upload` (chunked upload and media commit).

mod caption;
mod connect;
mod ids;
mod media;
mod peer;
mod send;
mod split;
mod upload;

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use pp_utils::{ModuleInput, find_cover, format_bytes, format_duration, parse_stem, tmp_dir};

use crate::connect::session_path;
use crate::ids::SendIds;
use crate::peer::annotate_peer_error;
use crate::send::upload_and_send;
use crate::split::split_video;

/// 模块元数据 JSON，通过 `--describe` 参数输出。
///
/// `chat_id` 和 `username` 二者至少填写一个：公开群组/频道通过 `username` 发送
/// （Telegram 允许按公开 username 直接解析目标，无需知道数字 ID）；私密群组/频道
/// 没有公开 username，必须通过 `chat_id` 发送。两者都填时优先使用 `username`。
///
/// Module metadata JSON, output via `--describe` argument.
///
/// At least one of `chat_id`/`username` must be set: public groups/channels are sent
/// via `username` (Telegram can resolve the target directly from its public username,
/// no numeric ID needed); private groups/channels have no public username and must be
/// sent via `chat_id`. When both are set, `username` takes priority.
const DESCRIBE: &str = r#"{
    "id": "notify_telegram",
    "name": "Telegram 通知",
    "description": "将录制信息、封面图和视频通过 MTProto 发送到 Telegram（支持超过 50MB 的大文件，支持 HTTP/SOCKS5 代理）。公开群组/频道填 Username，私密群组/频道填 Chat ID",
    "inputTypes": ["media_bundle"],
    "outputTypes": ["media_bundle"],
    "official": true,
    "params": [
        { "key": "api_id",     "label": "API ID（从 my.telegram.org 获取）",         "type": "string",  "default": "" },
        { "key": "api_hash",   "label": "API Hash",                                   "type": "string",  "default": "" },
        { "key": "bot_token",  "label": "Bot Token（从 @BotFather 获取）",           "type": "string",  "default": "" },
        { "key": "username",   "label": "公开群组/频道 Username（不含 @，公开时填写）", "type": "string",  "default": "" },
        { "key": "chat_id",    "label": "Chat ID（私密群组/频道填写，格式 -100xxxxxxxxxx）", "type": "string",  "default": "" },
        { "key": "proxy",      "label": "代理地址（支持 http://、socks5://）",       "type": "string",  "default": "" },
        { "key": "send_video", "label": "同时发送视频文件",                           "type": "boolean", "default": true }
    ]
}"#;

/// 模块主逻辑：读取参数、准备文件、带重试的上传发送。
/// Main module logic: read parameters, prepare files, upload and send with retries.
fn run() -> Result<(), String> {
	let module_input = ModuleInput::read();
	let bundle_input = module_input
		.first_input()
		.ok_or_else(|| "inputs[0] (media_bundle) is required".to_string())?;

	// 从 MediaBundle 解包视频路径和图片路径
	// Unpack video path and image path from MediaBundle
	let (input, cover_from_bundle) = {
		let s = bundle_input.to_string_lossy();
		if let Some(sep) = s.find('\n') {
			let video = PathBuf::from(&s[..sep]);
			let img_str = s[sep + 1..].trim();
			let img = if img_str.is_empty() {
				None
			} else {
				Some(PathBuf::from(img_str))
			};
			(video, img)
		} else {
			(bundle_input.clone(), None)
		}
	};

	if !input.exists() {
		return Err(format!("Input file not found: {}", input.display()));
	}

	let api_id: i32 = {
		let s = module_input.param_str("api_id", "");
		if s.is_empty() {
			return Err("api_id is required".to_string());
		}
		s.parse()
			.map_err(|_| "api_id must be a number".to_string())?
	};
	let api_hash = module_input.param_str("api_hash", "");
	if api_hash.is_empty() {
		return Err("api_hash is required".to_string());
	}
	let bot_token = module_input.param_str("bot_token", "");
	if bot_token.is_empty() {
		return Err("bot_token is required".to_string());
	}

	// 公开群组/频道通过 username 发送，私密群组/频道通过 chat_id 发送——二者至少
	// 填写一个，不再强制要求 chat_id（此前即使填了公开 username 也会因 chat_id
	// 为空而报错，导致公开群组场景无法只靠 username 使用）。两者都填时优先用 username
	// （与 resolve_peer 的解析优先级保持一致）。
	//
	// Public groups/channels are sent via username; private groups/channels via chat_id —
	// at least one is required, chat_id is no longer unconditionally mandatory (previously
	// even a valid public username would fail validation because chat_id was empty, making
	// the username-only flow for public groups unusable). When both are set, username takes
	// priority (matching resolve_peer's resolution order).
	let username = module_input.param_str("username", "").trim().to_string();
	let chat_id_str = module_input.param_str("chat_id", "").trim().to_string();
	if username.is_empty() && chat_id_str.is_empty() {
		return Err(
            "Either username (for public groups/channels) or chat_id (for private ones) is required"
                .to_string(),
        );
	}
	let chat_id: i64 = if chat_id_str.is_empty() {
		0 // 未使用：username 非空时 resolve_peer 优先走 username 路径，不会用到 chat_id
	// Unused: resolve_peer prefers the username path when non-empty, chat_id is never read
	} else {
		chat_id_str
			.parse()
			.map_err(|_| "chat_id must be a number".to_string())?
	};

	let proxy = module_input.param_str("proxy", "");
	let send_video = module_input.param_bool("send_video", true);

	// 从文件名解析元数据 / Parse metadata from filename
	let stem = input
		.file_stem()
		.and_then(|s| s.to_str())
		.unwrap_or("recording");
	let (model_name, timestamp) = parse_stem(stem);
	let file_size = fs::metadata(&input).map(|m| m.len()).unwrap_or(0);
	let duration = pp_utils::video_duration(&input).unwrap_or(0.0);
	let ts_str = if timestamp.is_empty() {
		"—".to_string()
	} else {
		timestamp
	};
	let dur_str = format_duration(duration);
	let name_str = input
		.file_name()
		.and_then(|n| n.to_str())
		.unwrap_or("")
		.to_string();
	let size_str = format_bytes(file_size);

	let cover = cover_from_bundle.or_else(|| find_cover(&input));

	// Telegram 单文件大小限制为 2GB
	// Telegram single file size limit is 2GB
	const TG_MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;
	let video_parts: Vec<PathBuf> = if send_video {
		split_video(&input, TG_MAX_BYTES)?
	} else {
		vec![input.clone()]
	};

	// 预计算上传总字节数（外层重试循环保持不变，done 计数器每次重试从 0 重置）。
	// cover/sidecar 图片尺寸此时已是原始文件；ffmpeg 转换/缩放后的实际大小略有不同，
	// 但差异极小（封面图通常远小于视频），仅影响百分比精度而不影响功能。
	//
	// Pre-calculate total upload bytes (stays constant across outer retries; done counter
	// resets to 0 on each retry). Cover/sidecar sizes reflect the original files; converted/
	// resized sizes differ slightly, but the difference is tiny (cover images are far smaller
	// than the video) and only affects percentage precision.
	let cover_size_estimate = cover
		.as_ref()
		.and_then(|p| fs::metadata(p).ok())
		.map(|m| m.len() as usize)
		.unwrap_or(0);
	let video_size_estimate: usize = if send_video {
		video_parts
			.iter()
			.map(|p| fs::metadata(p).ok().map(|m| m.len() as usize).unwrap_or(0))
			.sum()
	} else {
		0
	};
	// 缩略图大小未知（需实际提取后才知道），保守估计每个片段约 200 KB
	// Thumbnail size is unknown until extracted; conservatively estimate ~200KB per part
	let thumb_size_estimate: usize = if send_video {
		video_parts.len() * 200 * 1024
	} else {
		0
	};
	let upload_total = cover_size_estimate + video_size_estimate + thumb_size_estimate;

	// 共享的已上传字节计数器，在整个外层重试循环中持续累计
	// Shared uploaded bytes counter, persists across the outer retry loop
	let done = Arc::new(AtomicUsize::new(0));

	// 发送 random_id 在整个模块运行内只生成一次，外层每次重试都复用，
	// 避免"服务端已收到但客户端报错"后整体重跑时重复发消息（详见 upload_and_send 文档）。
	// Send random_ids are generated once per module run and reused by every outer retry,
	// so a full rerun after "server received it but the client saw an error" does not post
	// duplicates (see upload_and_send docs).
	let send_ids = SendIds::new();

	// 构建 Tokio 运行时并执行异步上传，最多重试 3 次
	// Build Tokio runtime and execute async upload with up to 3 retries
	let upload_result = tokio::runtime::Builder::new_multi_thread()
		.enable_all()
		.build()
		.map_err(|e| format!("tokio runtime error: {}", e))?
		.block_on(async {
			const MAX_OUTER: u32 = 3;
			const RECONNECT_DELAY: Duration = Duration::from_secs(30);
			let mut attempt = 0u32;
			loop {
				// 每次外层重试前将计数器重置为 0，保证进度从头计算
				// Reset counter to 0 before each outer attempt so progress starts from scratch
				done.store(0, Ordering::Relaxed);
				let result = upload_and_send(
					api_id,
					&api_hash,
					&bot_token,
					&proxy,
					chat_id,
					&username,
					&model_name,
					&ts_str,
					&dur_str,
					&name_str,
					&size_str,
					&input,
					cover.as_deref(),
					send_video,
					&video_parts,
					Arc::clone(&done),
					upload_total,
					&send_ids,
				)
				.await;
				match result {
					Ok(()) => break Ok(()),
					Err(e) => {
						// AUTH_KEY_DUPLICATED：本地 session 的 auth key 已被服务端吊销
						// （常见原因：数据库文件被复制到另一台机器后原机器继续使用）。
						// 唯一修复方法是删除本地 session 文件，下次重试时重新登录。
						//
						// AUTH_KEY_DUPLICATED: the local session's auth key has been
						// revoked server-side (typically caused by copying the session DB
						// to another machine while the original keeps using it).
						// The only fix is to delete the local session file so the next
						// retry performs a fresh sign-in.
						if e.contains("AUTH_KEY_DUPLICATED") {
							let path = session_path(api_id);
							eprintln!(
								"AUTH_KEY_DUPLICATED: deleting stale session file {} and retrying…",
								path.display()
							);
							let _ = fs::remove_file(&path);
						}
						let annotated = annotate_peer_error(e, chat_id, &username);
						// peer 权限/解析类错误不是网络瞬断，重连重试无法修复，直接放弹并
						// 附带诊断提示，避免用户多等 2 * 30s 才看到同样的错误。
						// Peer authority/resolution errors aren't transient network blips —
						// reconnect retries can't fix them. Fail fast with the diagnostic hint
						// instead of making the user wait through 2 * 30s of pointless retries.
						if annotated.contains("Hint:") {
							break Err(annotated);
						}
						attempt += 1;
						if attempt >= MAX_OUTER {
							break Err(annotated);
						}
						eprintln!(
							"connection failed (attempt {}/{}): {}. rebuilding connection in {:?}…",
							attempt, MAX_OUTER, annotated, RECONNECT_DELAY
						);
						tokio::time::sleep(RECONNECT_DELAY).await;
					}
				}
			}
		});

	// 清理本次产生的所有 tmp 文件，无论成功还是失败均执行。
	// 包含：封面格式转换、封面缩放、视频格式转换、视频缩略图，以及分割产生的临时片段。
	//
	// Clean up all tmp files produced this run, regardless of success or failure.
	// Covers: cover format conversion, cover resize, video format conversion,
	// video thumbnails, and temporary segment files from splitting.
	{
		let tmp = tmp_dir();
		// 封面图相关 tmp / Cover-related tmp files
		if let Some(ref img) = cover {
			let cover_stem = img.file_stem().and_then(|s| s.to_str()).unwrap_or("cover");
			// 格式转换产物（非 jpg/png 时才会产生）/ Format-conversion artifact (only for non-jpg/png)
			let ext = img
				.extension()
				.and_then(|e| e.to_str())
				.unwrap_or("")
				.to_lowercase();
			if !matches!(ext.as_str(), "jpg" | "jpeg" | "png") {
				let conv_name = format!("{}_tg_tmp.png", cover_stem);
				let _ = fs::remove_file(tmp.join(&conv_name));
				// resize 以转换后文件的 stem 命名（"{cover_stem}_tg_tmp"）
				// resize is named after the converted file's stem ("{cover_stem}_tg_tmp")
				let conv_stem = format!("{}_tg_tmp", cover_stem);
				let _ = fs::remove_file(tmp.join(format!("{}_tg_resized.jpg", conv_stem)));
			}
			// 直接对原封面 resize 的产物（jpg/png 格式时）
			// Resize artifact when cover is already jpg/png
			let _ = fs::remove_file(tmp.join(format!("{}_tg_resized.jpg", cover_stem)));
		}
		// 视频片段相关 tmp / Video-part-related tmp files
		if send_video {
			for part in &video_parts {
				let part_stem = part.file_stem().and_then(|s| s.to_str()).unwrap_or("video");
				let ext = part
					.extension()
					.and_then(|e| e.to_str())
					.unwrap_or("")
					.to_lowercase();
				if ext == "mp4" || ext == "mkv" {
					// 原格式直接使用：缩略图基于原 stem
					// Native format: thumbnail is named after the original stem
					let _ = fs::remove_file(tmp.join(format!("{}.tg_thumb.png", part_stem)));
				} else {
					// 需要格式转换：转换产物和基于转换产物的缩略图
					// Needs conversion: both the converted file and its derived thumbnail
					let conv_stem = format!("{}_tg_tmp", part_stem);
					let _ = fs::remove_file(tmp.join(format!("{}.mkv", conv_stem)));
					let _ = fs::remove_file(tmp.join(format!("{}.tg_thumb.png", conv_stem)));
				}
			}
		}
		// 分割产生的片段文件（每个分片都是原视频的完整拷贝，体积与原视频相当）：
		// 上传成功后整个 split 目录不再需要，直接删除，避免每条大录制都在 tmp 里留下一份
		// 完整副本、要等后端定时清理；上传失败时保留，目录名由视频的 mtime+size 决定，
		// 同一次运行内 1 小时内的重试可直接复用、跳过重新切割（主程序重启会清空 tmp）。
		// 缩略图已在上方循环中清理。
		// 只删除 tmp 根目录下名为 split_* 的目录，防止误删其他路径。
		//
		// Split segment files (each part is a full copy of the source, together as large as the
		// original video): once the upload succeeds the whole split directory is no longer
		// needed and is removed right away, so every large recording doesn't leave a full copy
		// in tmp until the backend's scheduled cleanup; on failure it is kept, and since its
		// name derives from the video's mtime+size a retry within the hour in the same run
		// reuses it without re-splitting (a host app restart clears tmp). Thumbnails have
		// already been cleaned up in the loop above.
		// Only a split_* directory directly under the tmp root is removed, never another path.
		if send_video
			&& upload_result.is_ok()
			&& let Some(split_dir) = video_parts
				.first()
				.filter(|p| p.as_path() != input.as_path())
				.and_then(|p| p.parent())
			&& split_dir.parent() == Some(tmp.as_path())
			&& split_dir
				.file_name()
				.and_then(|n| n.to_str())
				.is_some_and(|n| n.starts_with("split_"))
			&& let Err(e) = fs::remove_dir_all(split_dir)
		{
			eprintln!("failed to remove split dir {}: {}", split_dir.display(), e);
		}
	}

	upload_result?;

	pp_utils::output_ok(
		&[&bundle_input.to_string_lossy()],
		"Telegram notification sent",
	);
	Ok(())
}

/// 程序入口：处理 `--describe` 参数或执行主逻辑。
/// Entry point: handle `--describe` argument or execute main logic.
fn main() {
	let args: Vec<String> = std::env::args().collect();
	if args.get(1).map(|s| s.as_str()) == Some("--describe") {
		print!(
			"{}",
			pp_utils::describe_with_version(DESCRIBE, env!("CARGO_PKG_VERSION"))
		);
		return;
	}
	// 注：不在此处提前调用 tmp_dir() 创建目录——此时 stdin 尚未被 run() 内部的
	// ModuleInput::read() 解析，PP_EXE_DIR 环境变量还未被设置为后端目录，提前调用
	// 会在错误的位置（本模块自身可执行文件目录）创建一个用不到的空目录。run() 内部
	// 每处实际写入临时文件前都会重新调用 tmp_dir()（此时已能正确解析到后端目录），
	// 无需在此预先创建。
	//
	// Note: tmp_dir() is intentionally NOT called here to pre-create the directory —
	// at this point stdin hasn't been parsed by run()'s internal ModuleInput::read()
	// yet, so the PP_EXE_DIR env var isn't set to the backend's directory yet; calling
	// it here would create an unused empty directory at the wrong location (this
	// module's own executable directory). Every actual tmp-file write site inside run()
	// calls tmp_dir() again right before writing (by which point it resolves correctly
	// to the backend's directory), so no pre-creation is needed here.
	if let Err(e) = run() {
		let json = serde_json::json!({ "code": "error", "message": e, "outputs": [] });
		println!("{}", json);
		std::process::exit(1);
	}
}
