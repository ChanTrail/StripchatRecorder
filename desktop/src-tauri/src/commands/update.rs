//! 桌面端自动更新命令 / Desktop auto-update commands
//!
//! 更新路径按分发形态在编译期分流：
//! - 安装版（NSIS/deb/AppImage 内嵌 updater 产物）：走 tauri-plugin-updater，
//!   下载带签名的安装包/AppImage 并由插件完成替换（见 [`installer`]）。
//! - Windows 便携版（`--no-bundle` + `portable` feature 的裸 exe）：Release 中
//!   并没有它的 updater 签名产物——`latest.json` 里的 Windows 条目指向 NSIS
//!   安装包，若沿用插件流程会把一个系统级安装版塞进 `%ProgramFiles%`，便携
//!   版本体永远不会被更新，且两端数据目录（便携 = exe 旁 / 安装 = `%APPDATA%`）
//!   就此分裂。因此便携版改走与 Server 一致的 updater 全程接管流程：GitHub API
//!   匹配 `-portable.zip` asset → 校验本地 updater 并复制 runner → 启动后退出，
//!   下载/解压/备份替换/回滚/重启全部由独立 updater 完成（见 [`portable`]）。
//! - Linux 便携版即 AppImage，本身就是 tauri-plugin-updater 的原生支持形态
//!   （原位替换 `.AppImage` 文件），无需特殊处理，仍走 [`installer`]。
//!
//! The update path is selected at compile time by distribution shape:
//! - Installed builds (NSIS/deb/AppImage updater artifacts): tauri-plugin-updater
//!   downloads the signed installer/AppImage and performs the replacement
//!   (see [`installer`]).
//! - Windows portable builds (`--no-bundle` + `portable` feature bare exe):
//!   the release has no updater-signed artifact for them — the Windows entry
//!   in `latest.json` points at the NSIS installer, so the plugin flow would
//!   drop a system-wide installed copy into `%ProgramFiles%` while the portable
//!   exe itself is never updated, and the two flavors' data dirs (portable =
//!   next to the exe / installed = `%APPDATA%`) diverge. Portable builds
//!   therefore use the same full-takeover updater flow as the Server: match
//!   the `-portable.zip` asset via the GitHub API → validate the local updater
//!   and copy the runner → launch it and exit, with download/extraction/
//!   backup-replace/rollback/relaunch all performed by the standalone updater
//!   (see [`portable`]).
//! - The Linux portable build is the AppImage, which tauri-plugin-updater
//!   natively supports (replacing the `.AppImage` file in place), so it
//!   needs no special handling and stays on [`installer`].
//!
//! 本文件是组装层：声明子模块、定义编译期分流常量，两个 `#[tauri::command]`
//! 入口仅做分发，具体逻辑在子模块内。
//! This file is the assembly layer: it declares the submodules, defines the
//! compile-time dispatch constant, and the two `#[tauri::command]` entry
//! points only dispatch — the logic lives in the submodules.

mod installer;
mod portable;

use super::CmdResult;
use crate::state::DesktopState;
use tauri::State;

/// 是否使用便携版 zip 原位替换更新流程。
/// 仅 Windows 便携版为 true：`portable` feature 同时覆盖 Windows 裸 exe 与
/// Linux AppImage 两种形态，而 AppImage 由 tauri-plugin-updater 原生支持，
/// 只有 Windows 便携版需要 zip 流程。
/// Whether to use the portable in-place zip update flow. True only for
/// Windows portable builds: the `portable` feature covers both the Windows
/// bare exe and the Linux AppImage, but the AppImage is natively supported
/// by tauri-plugin-updater — only Windows portable needs the zip flow.
pub(crate) const PORTABLE_ZIP_UPDATE: bool =
	cfg!(feature = "portable") && cfg!(target_os = "windows");

/// 检查桌面端更新。
///
/// 便携版（Windows）直接查询 GitHub Release 匹配 `-portable.zip` asset；
/// 其余形态走 tauri-plugin-updater（正式版/beta 版端点选择、代理、强制模式），
/// 详见 [`installer::check_installer`] 与 [`portable::check_portable`] 文档。
///
/// Check for desktop updates.
///
/// Portable builds (Windows) query the GitHub release directly for the
/// `-portable.zip` asset; every other shape goes through tauri-plugin-updater
/// (stable/beta endpoint selection, proxy, force mode). See
/// [`installer::check_installer`] and [`portable::check_portable`] docs.
///
/// Params：
/// - `app` (`tauri::AppHandle`)：Tauri 应用句柄 / Tauri application handle
/// - `state` (`State<'_, DesktopState>`)：桌面端全局状态 / Desktop global state
/// - `force` (`Option<bool>`)：是否启用强制模式（跳过版本比较），缺省 false /
///   Whether to use force mode (skip version comparison); defaults to false
#[tauri::command]
pub async fn check_for_updates_cmd(
	app: tauri::AppHandle,
	state: State<'_, DesktopState>,
	force: Option<bool>,
) -> CmdResult<serde_json::Value> {
	if PORTABLE_ZIP_UPDATE {
		portable::check_portable(&state, force.unwrap_or(false)).await
	} else {
		installer::check_installer(app, &state, force).await
	}
}

/// 下载并安装已检查到的更新，通过 `desktop-update-progress` 事件推送进度。
/// 必须先调用 `check_for_updates_cmd` 才能调用本命令。
///
/// 便携版（Windows）复用 Server 的 zip 下载替换流程，完成后自行重启进程，
/// 前端无需再调用 relaunch；安装版由 tauri-plugin-updater 安装，需前端 relaunch。
///
/// Download and install the pending update, pushing progress via
/// `desktop-update-progress` events. `check_for_updates_cmd` must be called first.
///
/// Portable builds (Windows) reuse the Server zip download/replace flow and
/// restart the process by themselves — the frontend must not call relaunch;
/// installed builds are installed by tauri-plugin-updater and need the
/// frontend to relaunch.
///
/// Params：
/// - `state` (`State<'_, DesktopState>`)：桌面端全局状态 / Desktop global state
#[tauri::command]
pub async fn apply_update_cmd(state: State<'_, DesktopState>) -> CmdResult<serde_json::Value> {
	if PORTABLE_ZIP_UPDATE {
		portable::apply_portable(&state).await
	} else {
		installer::apply_installer(&state).await
	}
}
