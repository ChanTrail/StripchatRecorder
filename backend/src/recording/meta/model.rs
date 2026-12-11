//! Meta 数据结构与路径计算 / Meta Data Structures and Path Resolution
//!
//! 定义 `VideoMeta` 及其嵌套的后处理执行记录/进度类型，以及 meta 文件路径的计算规则。
//! 不涉及文件读写（见 `super::store`）或扫描重建逻辑（见 `super::scan`）。
//!
//! Defines `VideoMeta` and its nested post-processing execution/progress types, plus
//! meta file path resolution rules. Does not perform file I/O (see `super::store`) or
//! scan/rebuild logic (see `super::scan`).
//!
//! 本文件是组装层：按职责声明子模块并原样重导出公开模型与路径函数，保持
//! `recording::meta::model::<item>` 及 `recording::meta::<item>` 路径不变。
//! This file is the assembly layer: it declares responsibility-focused submodules and
//! re-exports the public models/path helpers unchanged, preserving both
//! `recording::meta::model::<item>` and `recording::meta::<item>` paths.
//!
//! 子模块划分 / Submodule layout:
//! - `paths`：meta 路径解析、stem/用户名推断与 meta 枚举 / meta path resolution, stem/username derivation and meta enumeration
//! - `outputs`：磁盘验证后的模块输出提取 / disk-verified module-output extraction
//! - `pp`：后处理执行记录与进度模型 / post-processing execution and progress models
//! - `meta`：`VideoMeta` 持久化模型与格式版本 / `VideoMeta` persistence model and format version

mod meta;
mod outputs;
mod paths;
mod pp;

pub use meta::{META_VERSION, VideoMeta};
pub use outputs::extract_verified_module_outputs;
pub use paths::{
	legacy_truncated_meta_target, list_all_meta_paths, list_all_meta_paths_in, meta_dir,
	meta_dir_for, meta_path_for, meta_path_in, parse_timestamp_from_stem, recording_stem,
	resolve_meta_path, resolve_meta_path_in, username_from_path, username_from_stem,
};
pub use pp::{PpExecCode, PpExecResult, PpExecutionEntry, PpModuleResult, PpNodeProgress};
