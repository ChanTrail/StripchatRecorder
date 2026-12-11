//! 语言包命令 / Locale commands
//!
//! 读取指定语言的完整翻译数据（附带语言文件校验警告）以及列出可用语言。
//! 语义对应 server 模式下的 locale HTTP 路由。
//!
//! Reads the full translation data of a locale (with locale-file validation
//! warnings attached) and lists the available locales. Semantics mirror the
//! locale HTTP routes in server mode.

use super::CmdResult;

/// 获取指定语言的完整翻译数据；语言文件校验产生警告时附加 `warning` 字段。
///
/// Get the full translation data of a locale; a `warning` field is attached
/// when the locale-file validation reports one.
///
/// Params：
/// - `locale_code` (`String`)：语言代码 / Locale code
#[tauri::command]
pub async fn get_locale(locale_code: String) -> CmdResult<serde_json::Value> {
	let lc = locale_code.clone();
	let (locale, warning) = tokio::task::spawn_blocking(move || {
		let data = stripchat_recorder_lib::locale::manager::get_full_locale(&lc);
		let warning = stripchat_recorder_lib::locale::manager::validate_locale_file(&lc);
		(data, warning)
	})
	.await
	.map_err(|e| e.to_string())?;

	let mut result = locale;
	if let Some(w) = warning {
		result["warning"] = serde_json::Value::String(w);
	}
	Ok(result)
}

/// 列出可用的语言 / List the available locales
#[tauri::command]
pub async fn list_locales() -> CmdResult<serde_json::Value> {
	let locales = tokio::task::spawn_blocking(
		stripchat_recorder_lib::locale::manager::list_available_locales,
	)
	.await
	.map_err(|e| e.to_string())?;
	Ok(serde_json::to_value(locales).unwrap())
}
