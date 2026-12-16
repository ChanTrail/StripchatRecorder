//! FFmpeg 下载-安装流水线 / FFmpeg Download-Install Pipeline
//!
//! 一次安装的完整链路（[`fn@install`] 为唯一入口，[`super::INSTALL_MUTEX`]
//! 串行化）：锁前占位事件 → 校验文件 → 分段探测 → 共享引擎分块续传下载 →
//! sha256 校验 → 等空闲 → 阻塞安装 → 终态事件。
//!
//! The full install chain ([`fn@install`] is the single entry, serialized by
//! [`super::INSTALL_MUTEX`]): pre-lock placeholder event → checksum → range
//! probe → shared-engine chunked resumable download → sha256 verify → wait for idle →
//! blocking install → terminal event.
//!
//! 本文件是组装层：按职责声明子模块并原样再导出入口，保持
//! `super::pipeline::install` 调用路径不变。
//! This file is the assembly layer: it declares responsibility-focused submodules
//! and re-exports the entry unchanged so the `super::pipeline::install` call
//! path stays intact.
//!
//! 子模块划分 / Submodule layout:
//! - [`mod@install`]：入口与编排——`install` 锁前占位、串行化与 panic 兜底；
//!   `install_inner` 包进 `tokio::spawn` 执行主流程（网络下载 async →
//!   解压/冒烟/替换 `spawn_blocking`）/ entry and orchestration — `install`
//!   pre-lock placeholder, serialization and panic capture; `install_inner`
//!   runs the main flow inside `tokio::spawn` (network download async →
//!   extract/smoke-test/swap `spawn_blocking`)
//! - [`fetch`]：压缩包获取——`.sha256` 校验文件拉取解析、`Range` 分段探测、
//!   共享引擎分块续传下载 / archive fetching — `.sha256` checksum fetch and
//!   parsing, `Range` probing, shared-engine chunked resumable download
//! - [`blocking`]：阻塞线程上的解压（进度回调）→ chmod → 冒烟 → 换入 →
//!   写标记 → 清理临时目录 / on a blocking thread — extract (progress
//!   callback) → chmod → smoke → swap → write marker → clean temp dirs
//! - [`idle`]：自动更新替换前的空闲等待（忙碌时广播 `Idle`，轮询直到空闲或
//!   自动更新被关闭）/ idle wait before an auto-update swap (broadcasts `Idle`
//!   while busy, polling until idle or auto-update is disabled)
//! - [`extract`]：7z（`sevenz_rust2`）与 `tar.xz`（`liblzma`）解压、目标条目
//!   筛选与 staged 组件验证、Unix 可执行位 / 7z (`sevenz_rust2`) and `tar.xz`
//!   (`liblzma`) extraction, wanted-entry filtering, staged verification,
//!   Unix exec bits
//! - [`swap`]：`-version` 冒烟测试、`.old` 备份式原子换入与回滚 /
//!   `-version` smoke test, `.old`-backup atomic swap with rollback

mod blocking;
mod extract;
mod fetch;
mod idle;
mod install;
mod swap;

pub(super) use install::install;
