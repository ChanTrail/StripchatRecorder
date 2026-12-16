//! Windows 便携版更新流程：与 Server 一致的独立 updater 架构。
//! Windows portable update flow: the standalone-updater architecture, same as the Server.
//!
//! 便携版没有 updater 签名产物——`latest.json` 的 Windows 条目指向 NSIS 安装包，
//! 若走 tauri-plugin-updater 会把系统级安装版塞进 `%ProgramFiles%`，便携版本体
//! 永远不会被更新，两端数据目录（便携 = exe 旁 / 安装 = `%APPDATA%`）就此分裂。
//! 因此这里改为：GitHub API 匹配 `-portable.zip` asset → 复用 lib 的
//! `launch_update`（校验本地 updater → 复制 runner → 启动后退出），此后下载、
//! 解压、备份替换、失败回滚、重启全部由独立 updater 接管，全程无文件锁冲突。
//!
//! Portable builds have no updater-signed artifact — the Windows entry in
//! `latest.json` points at the NSIS installer, so the tauri-plugin-updater flow
//! would drop a system-wide installed copy into `%ProgramFiles%` while the
//! portable exe itself is never updated, and the two flavors' data dirs
//! (portable = next to the exe / installed = `%APPDATA%`) diverge. Instead:
//! match the `-portable.zip` asset via the GitHub API, then reuse the lib's
//! `launch_update` (validate the local updater → copy the runner → launch
//! and exit); everything after that — download, extraction, backup/replace,
//! rollback, relaunch — is taken over by the standalone updater, entirely
//! free of file-lock conflicts.
//!
//! zip 内容（`{包名}/StripchatRecorder-Desktop.exe`、`StripchatRecorderUpdater.exe`
//! 与 `modules/`）由 updater 覆盖到 exe 同级目录；`config/`、`recordings/`
//! 等用户数据不在 zip 内，不受影响。个别仍被锁定的文件（如残留的模块进程）
//! 由 updater 的 rename 回退处理——Windows 允许重命名运行中的 exe。
//! The zip contents (`{package}/StripchatRecorder-Desktop.exe`,
//! `StripchatRecorderUpdater.exe` and `modules/`) are copied over the exe's own
//! directory by the updater; user data such as `config/` and `recordings/`
//! is not inside the zip and stays untouched. Individually locked files
//! (e.g. an orphaned module process) are handled by the updater's rename
//! fallback — Windows allows renaming a running exe.

use super::CmdResult;
use crate::state::DesktopState;
use std::sync::Arc;
use stripchat_recorder_lib::core::emitter::Emitter;
use stripchat_recorder_lib::update::{
	AssetKind, UpdateProgress, fetch_latest_release_with_assets, launch_update, semver_gt,
};
use tauri::State;

/// 便携版更新检查：直接查询 GitHub Release，匹配本平台的 `-portable.zip` asset。
///
/// 版本比较用 lib 的 `semver_gt`（与 Server 一致）；`force = true` 时跳过比较，
/// 远端有 release 即视为可更新。命中后把下载 URL 缓存进
/// `state.pending_portable_update`，供 [`apply_portable`] 使用。
/// Release 中不存在本平台便携包时仍回报 available（新版本客观存在），
/// 由前端按 `download_url` 为空回退「前往 GitHub 手动下载」。
///
/// Portable update check: queries the GitHub release directly for this
/// platform's `-portable.zip` asset.
///
/// Version comparison uses the lib's `semver_gt` (same as the Server);
/// `force = true` skips the comparison — any remote release counts. On a hit
/// the download URL is cached in `state.pending_portable_update` for
/// [`apply_portable`]. When the release has no portable asset for this
/// platform, available is still reported (the new version objectively exists)
/// and the frontend falls back to "download manually from GitHub" because
/// `download_url` is null.
///
/// Params：
/// - `state` (`&State<'_, DesktopState>`)：桌面端全局状态 / Desktop global state
/// - `force` (`bool`)：是否跳过版本比较 / Whether to skip version comparison
pub(super) async fn check_portable(
	state: &State<'_, DesktopState>,
	force: bool,
) -> CmdResult<serde_json::Value> {
	let settings = state.app_state.get_settings();
	// GitHub 访问代理解析：community_proxy_url，空则直连（语义见 lib resolve_github_proxy）/
	// GitHub proxy resolution: community_proxy_url, direct when empty (see lib resolve_github_proxy)
	let proxy_url = stripchat_recorder_lib::update::resolve_github_proxy(
		settings.community_proxy_url.as_deref(),
	);
	// beta 版本强制检查预发布，否则读取用户配置（与 Server / 安装版一致）
	// Force check_prerelease on beta builds; otherwise respect the user setting
	// (same as Server / installed builds)
	let check_prerelease =
		stripchat_recorder_lib::update::is_beta_version() || settings.check_prerelease;

	let (release, _asset_names) = fetch_latest_release_with_assets(
		proxy_url.as_deref(),
		check_prerelease,
		AssetKind::DesktopPortable,
		settings.community_mirror_url.as_deref(),
	)
	.await
	.map_err(|e| format!("获取最新 Release 信息失败: {}", e))?;

	let current = stripchat_recorder_lib::update::APP_VERSION;
	if !force && !semver_gt(&release.latest_version, current) {
		*state.pending_portable_update.write() = None;
		return Ok(serde_json::json!({
			"available": false,
			"portable": true,
			"current_version": current,
		}));
	}

	// 缓存下载 URL 供安装阶段使用。外层 Some 表示「已命中新版本」，
	// 内层 Option 是实际下载地址（None = Release 缺本平台便携包），
	// apply 据此区分「未检查」与「无便携包」两种错误
	// Cache the download URL for the install step. The outer Some marks
	// "a newer version was hit"; the inner Option is the actual download
	// URL (None = the release lacks a portable asset for this platform),
	// letting apply distinguish "never checked" from "no portable asset"
	*state.pending_portable_update.write() = Some(release.download_url.clone());

	Ok(serde_json::json!({
		"available": true,
		"portable": true,
		"version": release.latest_version,
		// published_at 是 ISO 8601 字符串（如 2025-01-01T12:00:00Z），
		// 前端自行解析；与安装版流程的 unix 秒数类型不同，前端需兼容两种
		// published_at is an ISO 8601 string (e.g. 2025-01-01T12:00:00Z) parsed
		// by the frontend; unlike the installer flow's unix seconds — the
		// frontend handles both
		"date": release.published_at,
		"body": release.release_notes,
		"current_version": current,
		"download_url": release.download_url,
		"download_size": release.download_size,
		"release_url": release.release_url,
	}))
}

/// 便携版更新安装：复用 lib `launch_update`——交接后进程退出，
/// updater 接管下载/替换/重启。
///
/// 立即返回；进度通过 `desktop-update-progress` 事件推送（由
/// [`ProgressTranslator`] 把 lib 的 Server 形态 `update-progress` 事件翻译而来）。
/// 成功交接后 `launch_update` 内部 `exit(0)`，前端无需也不应再调用 relaunch。
///
/// Portable update installation: reuses the lib's `launch_update` — after
/// handover the process exits and the updater takes over
/// download/replacement/relaunch.
///
/// Returns immediately; progress is pushed as `desktop-update-progress` events
/// (translated from the lib's Server-shaped `update-progress` events by
/// [`ProgressTranslator`]). After a successful handover `launch_update`
/// `exit(0)`s internally — the frontend neither needs nor should call relaunch.
///
/// Params：
/// - `state` (`&State<'_, DesktopState>`)：桌面端全局状态 / Desktop global state
pub(super) async fn apply_portable(
	state: &State<'_, DesktopState>,
) -> CmdResult<serde_json::Value> {
	let download_url = state
		.pending_portable_update
		.write()
		.take()
		.ok_or("没有可用的更新，请先执行检查更新 / No pending update, run check first")?
		// check 已命中新版本但 Release 缺本平台便携包：无下载目标 /
		// A newer release exists but has no portable asset for this platform
		.ok_or("当前平台没有可用的便携版安装包，请前往 GitHub 手动下载 / No portable package for this platform, please download manually from GitHub")?;

	// 防止重复触发（与 Server 路由同款守卫）/ Prevent duplicate triggers
	// (same guard as the Server route)
	{
		let progress = state.app_state.update_state.read();
		if matches!(
			*progress,
			UpdateProgress::Downloading { .. } | UpdateProgress::Installing { .. }
		) {
			return Err("更新下载已在进行中 / Update download already in progress".to_string());
		}
	}

	let settings = state.app_state.get_settings();
	let proxy_url = stripchat_recorder_lib::update::resolve_github_proxy(
		settings.community_proxy_url.as_deref(),
	);
	let state_store = Arc::clone(&state.app_state.update_state);
	// 用翻译层包装 emitter：lib 流程发出的 Server 形态 update-progress
	// 事件会被额外转译成桌面端统一的 desktop-update-progress 形状
	// Wrap the emitter in the translator: the lib flow's Server-shaped
	// update-progress events are additionally translated into the desktop's
	// uniform desktop-update-progress shape
	let emitter: Arc<dyn Emitter> = Arc::new(ProgressTranslator::new(Arc::clone(&state.emitter)));

	// 异步执行：下载、替换、重启均在后台完成，本命令立即返回。
	// 成功路径上 launch_update 不会返回（进程 exit），失败时仅内部
	// 推送 error 进度事件，前端经事件感知。
	// Run in the background: download, replacement and relaunch all happen
	// off-task, so this command returns immediately. On success
	// launch_update never returns (the process exits); failures are
	// surfaced only as error progress events for the frontend.
	tokio::spawn(launch_update(download_url, proxy_url, state_store, emitter));

	Ok(serde_json::json!({ "ok": true, "portable": true, "self_restarting": true }))
}

/// 便携版更新进度翻译器：包装桌面端 emitter，把 lib 更新流程发出的
/// `update-progress` 事件（Server serde 形状 `{state, ...}`）额外转译为
/// 桌面端统一的 `desktop-update-progress` 形状 `{phase, ...}`，
/// 前端无需为便携版单写一套进度处理。原始事件原样透传（桌面端无订阅者，无害）。
///
/// Portable update progress translator: wraps the desktop emitter and
/// additionally translates the lib update flow's `update-progress` events
/// (Server serde shape `{state, ...}`) into the desktop's uniform
/// `desktop-update-progress` shape `{phase, ...}`, so the frontend doesn't
/// need a second progress implementation for portable. Original events pass
/// through untouched (harmless — nothing on desktop subscribes to them).
struct ProgressTranslator {
	/// 被包装的真实 emitter / The wrapped real emitter
	inner: Arc<dyn Emitter>,
}

impl ProgressTranslator {
	/// 创建翻译器实例。
	/// Create a translator instance.
	///
	/// Params：
	/// - `inner` (`Arc<dyn Emitter>`)：被包装的真实 emitter / The wrapped real emitter
	fn new(inner: Arc<dyn Emitter>) -> Self {
		Self { inner }
	}
}

impl Emitter for ProgressTranslator {
	fn emit_raw(&self, event: &str, payload: &str) {
		self.inner.emit_raw(event, payload);

		if event != "update-progress" {
			return;
		}
		let Ok(v) = serde_json::from_str::<serde_json::Value>(payload) else {
			return;
		};
		// state → phase 映射：downloading 透传 pct/downloaded/total/speed，
		// error 透传 message，installing 透传进度，done/idle 仅换名
		// state → phase mapping: downloading passes pct/downloaded/total/speed
		// through, error passes message through, installing/done/idle are
		// renames only
		let mapped = match v["state"].as_str() {
			Some("downloading") => serde_json::json!({
				"phase": "downloading",
				"pct": v["pct"],
				"downloaded": v["downloaded"].as_u64().unwrap_or(0),
				"total": v["total"].as_u64().unwrap_or(0),
				"speed": v["speed"].as_u64().unwrap_or(0),
			}),
			Some("installing") => serde_json::json!({
				"phase": "installing",
				"extracted": v["extracted"].as_u64().unwrap_or(0),
				"total": v["total"].as_u64().unwrap_or(0),
				"pct": v["pct"],
			}),
			Some("done") => serde_json::json!({ "phase": "done" }),
			Some("error") => serde_json::json!({
				"phase": "error",
				"message": v["message"].as_str().unwrap_or("unknown error"),
			}),
			_ => return,
		};
		if let Ok(s) = serde_json::to_string(&mapped) {
			self.inner.emit_raw("desktop-update-progress", &s);
		}
	}
}
