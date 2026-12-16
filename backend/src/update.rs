//! 更新检查模块 / Update Check Module
//!
//! 提供版本检查、Docker 环境检测、平台识别功能，以及更新交接逻辑。
//!
//! 交接流程（`install::launch_update`）——updater 全程接管架构：
//! 1. 版本检查照旧（GitHub API，代理经 `resolve_github_proxy` 解析）
//! 2. 用户触发后：校验程序目录里的本地 updater（`StripchatRecorderUpdater[.exe]`），
//!    复制为 workspace 内的 runner 副本
//! 3. 以 `--url` 启动 runner 并立即退出——此后一切由 updater 接管：
//!    下载 zip（curl 子进程）→ 解压 → 等待本进程退出 → 备份替换
//!    （锁定文件 rename 回退）→ 失败回滚 → 重启新版本。
//!    zip 内是否携带 updater 与本流程无关（用的永远是本地这份）；
//!    任何失败路径 updater 都会尝试拉起旧版本，用户不会面对死掉的程序
//!
//! Update check module: version checks, Docker/platform detection, plus the
//! update handover (`install::launch_update`) — the full-takeover updater
//! architecture:
//! 1. Version check as before (GitHub API, proxy via `resolve_github_proxy`)
//! 2. On trigger: validate the local updater (`StripchatRecorderUpdater[.exe]`) next
//!    to the program binary and copy it as a runner inside the workspace
//! 3. Launch the runner with `--url` and exit immediately — everything after
//!    that belongs to the updater: download the zip (curl subprocess) →
//!    extract → wait for this process to exit → backup/replace (rename
//!    fallback for locked files) → rollback on failure → relaunch the new
//!    version. Whether the zip carries an updater is irrelevant (the local
//!    one is always used); every failure path relaunches the old version,
//!    so users never face a dead program
//!
//! ## 子模块 / Submodules
//! - [`platform`]：编译目标平台识别 + Docker 容器检测 /
//!   compile-target platform string + Docker container detection
//! - [`version`]：beta 判定 + 语义化版本比较 /
//!   beta-build check + semantic version comparison
//! - [`github`]：GitHub Release 查询与 ReleaseInfo/UpdateInfo 类型 /
//!   GitHub release queries plus the ReleaseInfo/UpdateInfo types
//! - [`install`]：UpdateProgress 状态 + updater 交接主流程 /
//!   UpdateProgress state plus the updater handover driver

mod github;
mod install;
mod platform;
mod version;

// 全部条目在模块根部重导出，调用方保持 `crate::update::X` 路径不变 /
// Everything is re-exported at the module root so callers keep their
// `crate::update::X` paths unchanged
pub use github::{
	AssetKind, ReleaseInfo, UpdateInfo, fetch_latest_release, fetch_latest_release_with_assets,
	resolve_github_proxy,
};
pub use install::{
	UpdateProgress, UpdateStateStore, cleanup_update_workspace, launch_update, new_update_state,
};
pub use platform::{current_platform, is_docker};
pub use version::{is_beta_version, semver_gt};

/// 当前应用版本（与 Cargo.toml 一致）
/// Current application version (matches Cargo.toml)
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// GitHub 仓库 owner/repo（Release 查询与下载 URL 均以此为根）/
/// GitHub repository owner/repo (root of all release queries and download URLs)
pub(crate) const OWNER: &str = "ChanTrail";
pub(crate) const REPO: &str = "StripchatRecorder";
