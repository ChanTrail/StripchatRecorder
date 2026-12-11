//! Discord 通知后处理模块 / Discord Notification Post-processing Module
//!
//! 将录制信息（主播名、时间戳、时长、文件名、文件大小）和封面图
//! 通过 Discord Webhook 发送到指定频道。
//! Sends recording info (model name, timestamp, duration, file name, file size) and the
//! cover image to the configured channel through a Discord webhook.
//!
//! # 协议 / Protocol
//! - `--describe`: 输出 JSON 格式的模块元数据 / Output module metadata as JSON
//! - 环境变量 `PP_INPUT`: 输入视频文件路径 / Input video file path via env var
//! - 标准输出 `OUTPUT:{path}`: 成功后输出视频路径 / Output video path on success
//! - 标准输出 `PROGRESS:{done}/{total}`: 进度上报 / Progress reporting
//! - 标准输出 `STATUS:{speed}`: 上传速度上报 / Upload speed reporting
//!
//! # TLS
//! HTTPS 证书校验使用操作系统信任库（rustls-platform-verifier），
//! 兼容将根证书装入系统信任库的 TLS 拦截代理/杀毒软件。
//! HTTPS certificate verification uses the operating-system trust store
//! (rustls-platform-verifier), compatible with TLS-intercepting proxies and
//! antivirus software that install their root into the OS trust store.
//!
//! 子模块划分 / Submodule layout:
//! - `cover`：封面图超过 10MB 时用 ffmpeg 压缩 / Compress the cover image with ffmpeg when over 10 MB
//! - `net`：URL 解析与直连/代理 TCP 连接 / URL parsing and direct/proxied TCP connection
//! - `tls`：基于 rustls + 平台证书校验器的 TLS 包装 / TLS wrapping with rustls + platform verifier
//! - `http`：multipart 写出（带进度）与 HTTP 响应读取 / Multipart writing (with progress) and HTTP response reading
//! - `send`：单次 Webhook 请求及其失败分类 / Single webhook request and its failure classification
//! - `tests`：单元测试与联网测试（仅测试构建） / Unit and networked tests (test builds only)
//!
//! 本文件保留模块元数据（DESCRIBE）、主流程 `run()`（参数读取、消息构建、重试）与入口 `main()`。
//! This file keeps the module metadata (DESCRIBE), the main flow `run()` (parameter reading,
//! message building, retries) and the `main()` entry point.

mod cover;
mod http;
mod net;
mod send;
#[cfg(test)]
mod tests;
mod tls;

use cover::resize_cover_for_discord;
use pp_utils::{
	ModuleInput, emit_progress_step, find_cover, format_bytes, format_duration, parse_stem,
	video_duration,
};
use send::{SendError, send_once};
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

/// 模块元数据（`--describe` 输出的 JSON：ID、名称、输入输出类型、参数定义）
/// Module metadata (JSON printed by `--describe`: id, name, input/output types, parameters)
const DESCRIBE: &str = r#"{
    "id": "notify_discord",
    "name": "Discord 通知",
    "description": "将录制信息和封面图发送到 Discord Webhook",
    "inputTypes": ["media_bundle"],
    "outputTypes": ["media_bundle"],
    "official": true,
    "params": [
        { "key": "webhook_url", "label": "Webhook URL",                                "type": "string", "default": "" },
        { "key": "proxy",       "label": "代理地址（支持 http://、socks5://）",        "type": "string", "default": "" },
        { "key": "username",    "label": "Bot 显示名称",                               "type": "string", "default": "Recorder Bot" }
    ]
}"#;

/// 模块主流程：解包 MediaBundle、构建通知内容、必要时压缩封面，按重试策略发送到 Discord，
/// 成功后输出 `OUTPUT:`。
/// Main module flow: unpack the MediaBundle, build the notification content, compress the
/// cover if needed, send it to Discord under the retry policy and print `OUTPUT:` on success.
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

	let webhook_url = module_input.param_str("webhook_url", "");
	if webhook_url.is_empty() {
		return Err("webhook_url is required".to_string());
	}
	let proxy = module_input.param_str("proxy", "");
	let bot_name = module_input.param_str("username", "Recorder Bot");

	emit_progress_step(0, 3);

	let stem = input
		.file_stem()
		.and_then(|s| s.to_str())
		.unwrap_or("recording");
	let (model_name, timestamp) = parse_stem(stem);
	let file_size = fs::metadata(&input).map(|m| m.len()).unwrap_or(0);
	let duration = video_duration(&input).unwrap_or(0.0);

	let content = format!(
		"**ModelName:** `#{model}`\n\
         **Timestamp:** `{ts}`\n\
         **Duration:** `{dur}`\n\
         **FileName:** `{name}`\n\
         **FileSize:** `{size}`",
		model = model_name,
		ts = if timestamp.is_empty() {
			"—".to_string()
		} else {
			timestamp
		},
		dur = format_duration(duration),
		name = input.file_name().and_then(|n| n.to_str()).unwrap_or(""),
		size = format_bytes(file_size),
	);

	emit_progress_step(1, 3);

	// 优先使用 bundle 中的图片；没有时回退到同目录查找（向后兼容）
	// Prefer image from bundle; fall back to find_cover for backward compatibility
	let cover = cover_from_bundle.or_else(|| find_cover(&input));

	// 若封面图超过 Discord 10MB 限制则压缩 / Compress cover if it exceeds Discord's 10 MB limit
	let effective_cover: Option<PathBuf> = if let Some(ref img) = cover {
		let resized = resize_cover_for_discord(img)?;
		Some(resized.unwrap_or_else(|| img.clone()))
	} else {
		None
	};

	/// 每次可重试失败后的等待秒数；长度即最大尝试次数
	/// Wait in seconds after each retryable failure; its length is the maximum attempt count
	const RETRY_DELAYS: [u64; 6] = [10, 20, 30, 40, 50, 60];

	let mut attempt = 0u32;
	let send_result: Result<(), String> = loop {
		let result = send_once(
			&webhook_url,
			&proxy,
			&bot_name,
			&content,
			effective_cover.as_ref(),
		);
		match result {
			Ok(()) => break Ok(()),
			// 请求已完整写出但结果未知：Webhook 无幂等键，重试可能重复发消息。
			// 取舍：宁可少发一条（报错给用户），也不重复发送。
			// Request fully written but outcome unknown: webhooks have no idempotency key, so a
			// retry may post a duplicate. Trade-off: fail (and report) rather than risk a duplicate.
			Err(SendError::Uncertain(msg)) => {
				break Err(format!(
					"{} (delivery status unknown; not retrying to avoid a duplicate message)",
					msg
				));
			}
			// 请求未被处理（含 502/503/504），可重试 / Request not processed (incl. 502/503/504); retry
			Err(e @ SendError::NotDelivered(_)) => {
				let e = e.message().to_string();
				attempt += 1;
				if attempt >= RETRY_DELAYS.len() as u32 {
					break Err(e);
				}
				let delay = RETRY_DELAYS[(attempt as usize - 1).min(RETRY_DELAYS.len() - 1)];
				eprintln!(
					"Discord request failed (attempt {}/{}): {}. retrying in {}s…",
					attempt,
					RETRY_DELAYS.len() as u32,
					e,
					delay
				);
				std::thread::sleep(Duration::from_secs(delay));
			}
		}
	};

	// 无论成功失败都删除本次为 Discord 压缩生成的封面临时文件（tmp/{stem}_dc_resized.jpg），
	// 之前从不删除，只能等后端定时清理；重新运行时会重新压缩，代价很小。
	// Remove the cover temp file compressed for Discord this run (tmp/{stem}_dc_resized.jpg)
	// regardless of the outcome; it used to be left for the backend's scheduled cleanup,
	// and re-running simply compresses it again, which is cheap.
	if let (Some(img), Some(resized)) = (cover.as_ref(), effective_cover.as_ref())
		&& resized != img
	{
		let _ = fs::remove_file(resized);
	}
	send_result?;

	emit_progress_step(3, 3);
	pp_utils::output_ok(
		&[&bundle_input.to_string_lossy()],
		"Discord notification sent",
	);
	Ok(())
}

/// 程序入口：`--describe` 时输出模块元数据；否则执行 `run()`，失败时输出错误 JSON 并以退出码 1 结束。
/// Program entry: prints the module metadata for `--describe`; otherwise runs `run()` and, on
/// failure, prints an error JSON and exits with code 1.
fn main() {
	let args: Vec<String> = std::env::args().collect();
	if args.get(1).map(|s| s.as_str()) == Some("--describe") {
		print!(
			"{}",
			pp_utils::describe_with_version(DESCRIBE, env!("CARGO_PKG_VERSION"))
		);
		return;
	}
	if let Err(e) = run() {
		let json = serde_json::json!({ "code": "error", "message": e, "outputs": [] });
		println!("{}", json);
		std::process::exit(1);
	}
}
