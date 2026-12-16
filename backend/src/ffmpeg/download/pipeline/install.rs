//! 安装入口与编排 / Install Entry and Orchestration
//!
//! - [`install`]：唯一入口——锁前占位事件 → [`INSTALL_MUTEX`] 串行化 →
//!   [`install_inner`] 包进 `tokio::spawn` 兜住 panic 转成 `Error` 事件 →
//!   失败时广播 `Error` 并尽力清理临时目录
//! - [`install_inner`]：主流程编排——下载占位与里程碑通知 → 解析下载目标 →
//!   [`super::fetch`] 校验+下载 → sha256 校验 → 更新时 [`super::idle`] 等空闲 →
//!   `spawn_blocking` 跑 [`super::blocking`] 安装 → 终态事件与完成里程碑
//!
//! - [`install`]: the single entry — pre-lock placeholder event → serialized by
//!   [`INSTALL_MUTEX`] → [`install_inner`] inside `tokio::spawn` so a panic
//!   becomes an `Error` event → on failure broadcast `Error` and best-effort
//!   clean the temp dirs
//! - [`install_inner`]: the orchestration — download placeholder and milestone
//!   notification → resolve the target → checksum + download via
//!   [`super::fetch`] → sha256 verify → idle wait via [`super::idle`] for
//!   updates → [`super::blocking`] install inside `spawn_blocking` → terminal
//!   event and completion milestone

use super::super::net::download_proxy;
use super::super::progress::{emit_progress, emit_terminal};
use super::super::release::{FFmpegDownloadChoice, read_marker, resolve_asset};
use super::super::{DOWNLOAD_DIR_NAME, INSTALL_MUTEX, RELEASE_BASE, STAGING_DIR_NAME};
use super::blocking::blocking_install;
use super::fetch::download_archive;
use super::idle::wait_for_idle;
use crate::config::app_state::AppState;
use crate::core::emitter::Emitter;
use crate::core::error::{AppError, Result};
use crate::core::notifications::NotificationLevel;
use crate::ffmpeg::{FFmpegKind, FFmpegProgress, FFmpegStateStore, tools_dir};
use std::collections::HashMap;
use std::fs;
use std::sync::Arc;
use std::time::Duration;

// ─── 下载 + 安装 / Download + install ────────────────────────────────────────

/// 下载压缩包、校验、解压并安装到 `tools/`。同一时间只允许一个任务
/// （[`INSTALL_MUTEX`]），任何错误都会广播 `Error` 进度后返回 `Err`。
/// `choice` 是手动下载请求里可选的构建选择（平台轨/变体缺省时自动解析：
/// 保留已安装标记的轨与形态，否则回退宿主默认轨 + 静态）。
///
/// Download the archive, verify, extract and install into `tools/`. Only one task
/// runs at a time ([`INSTALL_MUTEX`]); any error broadcasts an `Error` progress
/// before returning `Err`. `choice` carries the optional build selection from
/// a manual download request (auto-resolved when the track/variant are absent:
/// keep the installed marker's values, else host default + static).
///
/// Params：
/// - `kind` (`FFmpegKind`)：安装/更新种类（进度事件与日志措辞） /
///   Install/update kind (progress-event and log wording)
/// - `choice` (`FFmpegDownloadChoice`)：手动下载请求里可选的构建选择 /
///   Optional build selection from a manual download request
/// - `app_state` (`&Arc<AppState>`)：应用状态 / Application state
/// - `emitter` (`&Arc<dyn Emitter>`)：SSE 事件广播器 / SSE event emitter
///
/// 注：函数声明为 `pub(in crate::ffmpeg::download)` 以便 `pipeline` 模块根通过
/// `pub(super) use` 原样再导出，保持对外路径 `pipeline::install` 不变。
/// Note: declared `pub(in crate::ffmpeg::download)` so the `pipeline` module root
/// can re-export it verbatim via `pub(super) use`, keeping the external path
/// `pipeline::install` unchanged.
pub(in crate::ffmpeg::download) async fn install(
	kind: FFmpegKind,
	choice: FFmpegDownloadChoice,
	app_state: &Arc<AppState>,
	emitter: &Arc<dyn Emitter>,
) -> Result<()> {
	let store = Arc::clone(&app_state.ffmpeg_state);
	// 排队期也要可见：在拿锁之前先广播一次占位——若前一个安装还持有锁
	// （如慢网络下的长下载），新任务在互斥锁上等待期间本不会有任何事件，
	// 前端强制窗口也就不会打开。
	// Stay visible while queued: broadcast a placeholder BEFORE taking the
	// lock — while a previous install still holds it (e.g. a long download on
	// a slow network) a queued task would emit nothing and the forced window
	// would never open.
	emit_progress(
		&store,
		emitter,
		FFmpegProgress::Downloading {
			kind,
			downloaded: 0,
			total: 0,
			pct: None,
		},
	);
	let _lock = INSTALL_MUTEX.lock().await;
	// install_inner 放进独立任务执行：panic（而非 Err）也会经 JoinError 转成
	// 错误事件，而不是让进度停在最后一条无声冻结。
	// Run install_inner as its own task: a panic (rather than an Err) still
	// surfaces via the JoinError as an error event instead of silently
	// freezing the progress at the last emit.
	let state2 = Arc::clone(app_state);
	let emitter2 = Arc::clone(emitter);
	let store2 = Arc::clone(&store);
	let inner =
		tokio::spawn(async move { install_inner(kind, choice, &state2, &emitter2, &store2).await })
			.await;
	let res = match inner {
		Ok(res) => res,
		Err(join_err) => Err(AppError::Other(crate::tl!(
			"ffmpeg.installTaskCrashed",
			error = join_err
		))),
	};
	match res {
		Ok(()) => Ok(()),
		Err(e) => {
			emit_terminal(
				&store,
				emitter,
				FFmpegProgress::Error {
					kind,
					message: e.to_string(),
				},
			);
			// 任何失败都尽力清理临时目录，避免失败的 ~130–210MB 压缩包残留到下次启动
			// Best-effort temp-dir cleanup on any failure so a failed ~130–210 MB
			// archive doesn't linger until the next launch
			let tools = tools_dir();
			let _ = fs::remove_dir_all(tools.join(DOWNLOAD_DIR_NAME));
			let _ = fs::remove_dir_all(tools.join(STAGING_DIR_NAME));
			Err(e)
		}
	}
}

/// [`install`] 的主流程：网络下载（async）→ 解压/冒烟/替换（`spawn_blocking`）。
/// The main body of [`install`]: network download (async) → extract/smoke-test/
/// swap (`spawn_blocking`).
///
/// Params：
/// - `kind` (`FFmpegKind`)：安装/更新种类 / Install/update kind
/// - `choice` (`FFmpegDownloadChoice`)：手动下载请求里可选的构建选择 /
///   Optional build selection from a manual download request
/// - `app_state` (`&Arc<AppState>`)：应用状态 / Application state
/// - `emitter` (`&Arc<dyn Emitter>`)：SSE 事件广播器 / SSE event emitter
/// - `store` (`&FFmpegStateStore`)：进度状态存储 / Progress state store
async fn install_inner(
	kind: FFmpegKind,
	choice: FFmpegDownloadChoice,
	app_state: &Arc<AppState>,
	emitter: &Arc<dyn Emitter>,
	store: &FFmpegStateStore,
) -> Result<()> {
	// 在任何网络 I/O 之前先广播一次下载占位：首个 Downloading 事件原本要等
	// checksum 与压缩包响应头两次请求后才发出，慢网络下前端长时间无反馈。
	// Emit a download placeholder before ANY network I/O: the first real
	// Downloading event used to wait for both the checksum and archive-header
	// requests, leaving the frontend silent for a long while on slow networks.
	emit_progress(
		store,
		emitter,
		FFmpegProgress::Downloading {
			kind,
			downloaded: 0,
			total: 0,
			pct: None,
		},
	);

	// 里程碑入库：下载开始（面板可回溯；逐 % 的实时进度仍只走
	// `ffmpeg-progress` toast/强制窗口，不入库以免刷屏）
	// Milestone into the notification store: download started (the panel can
	// look back on it; per-% live progress stays on the `ffmpeg-progress`
	// toast/forced window only — storing every tick would flood the panel)
	app_state.notification_store.emit_i18n(
		emitter.as_ref(),
		NotificationLevel::Info,
		"ffmpeg",
		"FFmpeg download started",
		match kind {
			FFmpegKind::Install => "notifications.backend.ffmpegInstallStarted",
			FFmpegKind::Update => "notifications.backend.ffmpegUpdateStarted",
		},
		None,
	);

	// 解析下载目标：显式请求先过白名单，缺省按"已安装标记 → 宿主默认"回落
	// （手动重下与自动补装/更新保持同一轨）
	// Resolve the download target: explicit requests are allowlist-validated,
	// absent fields fall back "installed marker → host default" (manual
	// re-downloads and automatic refills/updates stay on the same track)
	let spec = resolve_asset(
		choice.platform.as_deref(),
		choice.variant.as_deref(),
		read_marker().as_ref(),
	)?;

	let archive_name = spec.archive_name();
	let archive_url = format!("{}/{}", RELEASE_BASE, archive_name);
	let checksum_url = format!("{}.sha256", archive_url);

	let settings = app_state.get_settings();
	let proxy = download_proxy(&settings);
	let mirror = settings.community_mirror_url.clone();
	let archive_url = crate::postprocess::community::apply_mirror(&archive_url, mirror.as_deref());
	let checksum_url =
		crate::postprocess::community::apply_mirror(&checksum_url, mirror.as_deref());

	// 校验文件经同一 dl 栈获取——FFmpeg 下载链不再有第二个 HTTP 客户端 /
	// The checksum file is fetched through the same dl stack — the FFmpeg
	// download chain no longer carries a second HTTP client
	let proxy_for_dl = proxy.clone();
	let checksum_text = {
		let url = checksum_url.clone();
		tokio::task::spawn_blocking(move || {
			stripchat_dl::download_text(&url, proxy_for_dl.as_deref())
		})
		.await
		.map_err(|e| AppError::Other(crate::tl!("ffmpeg.checksumTaskFailed", error = e)))?
		.map_err(|e| AppError::Other(crate::tl!("ffmpeg.checksumFetchFailed", error = e)))?
	};
	let expected_sha = stripchat_dl::parse_sha256_file(&checksum_text)
		.ok_or_else(|| AppError::Other(crate::tl!("ffmpeg.checksumInvalid")))?;

	// ── 下载压缩包到 tools/.download/ ──
	// Download the archive into tools/.download/
	tracing::info!(
		"{}",
		crate::tl!("ffmpeg.downloadStarted", url = archive_url)
	);

	let tools = tools_dir();
	fs::create_dir_all(&tools)?;
	let download_dir = tools.join(DOWNLOAD_DIR_NAME);
	fs::create_dir_all(&download_dir)?;
	let archive_path = download_dir.join(&archive_name);

	download_archive(
		kind,
		proxy.as_deref(),
		archive_url,
		&archive_path,
		&expected_sha,
		store,
		emitter,
	)
	.await?;

	// 自动更新在替换前等待空闲（下载期间可能已有录制/模块拉起了 ffmpeg）：
	// 忙碌时先广播 Idle 让前端收起 toast，而不是挂着 "Installing" 状态等几小时。
	// 首轮安装（kind=Install）在 ffmpeg 缺失时进行，不存在使用中的进程，不等待
	// Auto-updates wait for idle before swapping (a recording or module may have
	// spawned ffmpeg during the download): while busy, broadcast Idle first so the
	// frontend dismisses its toast instead of showing "Installing" for hours.
	// First installs happen while ffmpeg is missing, so nothing can be using it
	if kind == FFmpegKind::Update {
		wait_for_idle(app_state, store, emitter).await?;
	}

	// SSE 推送完成前稍作等待 / Brief pause to let SSE deliver the final download state
	tokio::time::sleep(Duration::from_millis(300)).await;

	emit_progress(
		store,
		emitter,
		FFmpegProgress::Installing { kind, pct: Some(0) },
	);

	// 解压、冒烟测试与文件替换放阻塞线程，避免长时间占用 tokio worker；
	// 解压进度经 report 回调继续广播 `Installing{pct}`
	// Extraction, smoke test and file swap run on a blocking thread so the
	// tokio workers stay free; extraction progress keeps broadcasting
	// `Installing{pct}` via the report callback
	let report_store = Arc::clone(store);
	let report_emitter = Arc::clone(emitter);
	let sha_owned = expected_sha.clone();
	let version = tokio::task::spawn_blocking(move || {
		let report = |pct: Option<u8>| {
			emit_progress(
				&report_store,
				&report_emitter,
				FFmpegProgress::Installing { kind, pct },
			);
		};
		blocking_install(&archive_path, &spec, &tools, &sha_owned, &report)
	})
	.await
	.map_err(|e| AppError::Other(crate::tl!("ffmpeg.installTaskCrashed", error = e)))??;

	emit_terminal(store, emitter, FFmpegProgress::Done { kind });
	// 里程碑入库：安装/更新完成（带版本号），启动安装的无人值守场景下
	// 用户事后也能在通知面板看到结果。{version} 只取构建标签——`version`
	// 是 `ffmpeg -version` 整行（含 " Copyright (c) ..." 尾巴），toast 里
	// 是一堵墙；日志仍记完整行
	// Milestone into the store: install/update done (with the version) so an
	// unattended startup install still leaves a visible result in the panel.
	// {version} keeps just the build tag — `version` is the whole
	// `ffmpeg -version` first line (incl. the " Copyright (c) ..." tail),
	// a wall of text in a toast; the log still records the full line
	let display_version = version
		.strip_prefix("ffmpeg version ")
		.unwrap_or(version.as_str())
		.split(" Copyright")
		.next()
		.unwrap_or(version.as_str());
	let mut args = HashMap::new();
	args.insert("version".to_string(), serde_json::json!(display_version));
	app_state.notification_store.emit_i18n(
		emitter.as_ref(),
		NotificationLevel::Info,
		"ffmpeg",
		match kind {
			FFmpegKind::Install => format!("FFmpeg installed: {}", display_version),
			FFmpegKind::Update => format!("FFmpeg updated: {}", display_version),
		},
		match kind {
			FFmpegKind::Install => "notifications.backend.ffmpegInstalled",
			FFmpegKind::Update => "notifications.backend.ffmpegUpdated",
		},
		Some(args),
	);
	match kind {
		FFmpegKind::Install => {
			tracing::info!("{}", crate::tl!("ffmpeg.installDone", version = version))
		}
		FFmpegKind::Update => {
			tracing::info!("{}", crate::tl!("ffmpeg.updateDone", version = version))
		}
	}
	Ok(())
}
