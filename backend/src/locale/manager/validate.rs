//! Locale 文件校验子模块：内置/自定义语言文件的格式校验与重建。
//! Locale-file validation submodule: format checks and rebuilding of
//! built-in and custom locale files.
//!
//! # 子模块 / Submodules
//! - [`validators`]：四类语言文件的纯结构校验函数 / pure structural validators for the four locale file kinds
//! - [`state`]：内置文件托管状态（指纹记录）与持久化 / managed state (fingerprints) and persistence for built-in files
//! - [`rebuild`]：覆盖前备份与写入/重建引擎 / pre-overwrite backup and the write/rebuild engine
//! - [`scan`]：用户自定义语言文件的扫描与校验失败汇总 / scanning of user-defined locale files and failure collection

mod rebuild;
mod scan;
mod state;
mod validators;

// 保持 `validate::*` 对 manager 的可见路径不变 / Keep the `validate::*` paths visible to manager unchanged
pub(super) use rebuild::write_or_rebuild_if_invalid;
pub use scan::{check_custom_locale_files, validate_locale_file};
pub(super) use state::{load_builtin_state, save_builtin_state};
pub(super) use validators::{
	validate_app_locale, validate_builtin_locale, validate_log_locale, validate_module_locale,
};
