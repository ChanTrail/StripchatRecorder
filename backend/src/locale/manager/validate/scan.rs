//! 用户自定义 locale 文件扫描子模块：逐个读取磁盘上的语言文件，
//! 按文件类型分派到对应校验器，汇总校验失败的项。
//!
//! User-defined locale file scanning submodule: reads locale files on disk
//! one by one, dispatches each to the matching validator by file type, and
//! collects validation failures.

use super::super::{APP_EN_US, APP_ZH_CN, app_locale_dir, modules_locale_dir};
use super::validators::{validate_app_locale, validate_builtin_locale, validate_module_locale};
use crate::config::app_state::strip_utf8_bom;

/// 校验单个 locale 文件并返回错误原因列表（每项对应一个问题）。
/// 对 app 文件和 module 文件使用不同的校验规则。
///
/// Validate a single locale file and return a list of error reasons (one per issue).
/// Uses different validation rules for app vs module files.
///
/// `file_type`:
/// - `"app"` → 校验 app 文件（languageName + 所有顶层 key）
/// - `"module"` → 校验常规单节点 module 文件（name + description + params）
/// - `"builtin"` → 校验 `__builtin__` 的按节点分组嵌套结构（见 [`validate_builtin_locale`]）
///
/// Params：
/// - `path` (`&std::path::Path`)：待校验的 locale 文件路径 / Path of the locale file to validate
/// - `file_type` (`&str`)：文件类型（`"app"` / `"module"` / `"builtin"`）/ File type (`"app"` / `"module"` / `"builtin"`)
fn validate_file_at_path(path: &std::path::Path, file_type: &str) -> Result<(), String> {
	let content = std::fs::read_to_string(path).map_err(|e| format!("read error: {}", e))?;
	let value: serde_json::Value = serde_json::from_str(strip_utf8_bom(&content))
		.map_err(|e| format!("JSON parse error: {}", e))?;

	match file_type {
		"module" => validate_module_locale(&value, ""),
		"builtin" => validate_builtin_locale(&value, ""),
		_ => {
			// app 文件：用对应代码的默认内容做 key 校验
			// App file: use the default content for the corresponding code as the key reference
			let code = path.file_stem().and_then(|s| s.to_str()).unwrap_or("zh-CN");
			let default_content = match code {
				"en-US" => APP_EN_US,
				_ => APP_ZH_CN,
			};
			validate_app_locale(&value, default_content)
		}
	}
}

/// 扫描所有用户自定义语言文件（不在内置列表中的文件）并返回校验失败的项。
/// 内置文件（zh-CN / en-US 及四个内置模块的语言文件）由 `init_locale_dirs` 在启动时处理。
///
/// Scan all user-defined locale files (not in the built-in list) and return validation failures.
/// Built-in files are handled by `init_locale_dirs` at startup.
///
/// 返回：`Vec<(文件路径字符串, 错误原因)>` / Returns: `Vec<(file path string, error reason)>`
pub fn check_custom_locale_files() -> Vec<(String, String)> {
	let mut warnings: Vec<(String, String)> = Vec::new();

	// 检查 app 自定义语言文件 / Check custom app locale files
	let builtin_app_codes: &[&str] = &["zh-CN", "en-US"];
	if let Ok(dir) = std::fs::read_dir(app_locale_dir()) {
		for entry in dir.flatten() {
			let path = entry.path();
			if path.extension().and_then(|e| e.to_str()) != Some("json") {
				continue;
			}
			let code = match path.file_stem().and_then(|s| s.to_str()) {
				Some(s) => s.to_string(),
				None => continue,
			};
			if builtin_app_codes.contains(&code.as_str()) {
				continue; // 内置文件由 init_locale_dirs 负责 / Built-in handled by init_locale_dirs
			}
			if let Err(reason) = validate_file_at_path(&path, "app") {
				warnings.push((path.to_string_lossy().to_string(), reason));
			}
		}
	}

	// 检查模块自定义语言文件 / Check custom module locale files
	let builtin_module_ids: &[&str] = &[
		"filter_short",
		"contact_sheet",
		"notify_discord",
		"notify_telegram",
		"cleanup",
		"__builtin__",
	];
	let builtin_locale_codes: &[&str] = &["zh-CN", "en-US"];
	if let Ok(mod_dir) = std::fs::read_dir(modules_locale_dir()) {
		for module_entry in mod_dir.flatten() {
			let module_path = module_entry.path();
			if !module_path.is_dir() {
				continue;
			}
			let module_id = match module_path.file_name().and_then(|n| n.to_str()) {
				Some(s) => s.to_string(),
				None => continue,
			};
			let is_builtin_module = builtin_module_ids.contains(&module_id.as_str());
			if let Ok(locale_files) = std::fs::read_dir(&module_path) {
				for locale_entry in locale_files.flatten() {
					let file_path = locale_entry.path();
					if file_path.extension().and_then(|e| e.to_str()) != Some("json") {
						continue;
					}
					let locale_code = match file_path.file_stem().and_then(|s| s.to_str()) {
						Some(s) => s.to_string(),
						None => continue,
					};
					// 内置模块的内置语言由 init_locale_dirs 负责
					// Built-in module + built-in locale handled by init_locale_dirs
					if is_builtin_module && builtin_locale_codes.contains(&locale_code.as_str()) {
						continue;
					}
					// __builtin__ 的自定义语言文件（如用户新增了 __builtin__ 目录下
					// 未内置的语言代码）沿用按节点分组的嵌套结构校验；其余模块用常规
					// 单节点结构校验。
					//
					// Custom locale files for __builtin__ (e.g. the user added a locale
					// code not covered by the built-in defaults, still under the
					// __builtin__ directory) use the nested per-node structure
					// validator; all other modules use the regular single-node validator.
					let file_type = if module_id == "__builtin__" {
						"builtin"
					} else {
						"module"
					};
					if let Err(reason) = validate_file_at_path(&file_path, file_type) {
						warnings.push((file_path.to_string_lossy().to_string(), reason));
					}
				}
			}
		}
	}

	warnings
}

/// 校验指定语言文件，返回错误原因（供切换语言时使用）。
/// 对 app locale 文件检查 languageName + 顶层 key；对模块 locale 只检查结构。
///
/// Validate the specified locale file and return an error reason if invalid (used on language switch).
///
/// Params：
/// - `locale_code` (`&str`)：语言代码（如 `"zh-CN"`）/ Locale code (e.g. `"zh-CN"`)
pub fn validate_locale_file(locale_code: &str) -> Option<String> {
	let path = app_locale_dir().join(format!("{}.json", locale_code));
	if !path.exists() {
		return None; // 不存在则用内置 fallback，无需警告 / Missing = use built-in fallback, no warning
	}
	validate_file_at_path(&path, "app").err()
}
