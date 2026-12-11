//! 纯校验函数子模块：app / module / `__builtin__` / 后端日志四类语言文件的结构校验。
//! 校验函数均为纯函数——只读传入的 JSON 值与默认内容，不触碰文件系统。
//!
//! Pure validator submodule: structural validation for the four kinds of locale
//! files (app / module / `__builtin__` / backend log). All validators are pure —
//! they only inspect the JSON value and default content passed in, never touching
//! the filesystem.

/// 校验后端日志翻译文件：必须是 JSON object，且包含至少一个子 object（对应一个日志模块分组）。
/// 只验证顶层结构，不做深层 key 检查——用户可以按需定制各日志分组的翻译。
///
/// Validate a backend log locale file: must be a JSON object with at least one sub-object
/// (corresponding to a log module group). Only checks top-level structure.
///
/// Params：
/// - `value` (`&serde_json::Value`)：待校验的 JSON 值 / The JSON value to validate
/// - `_default_content` (`&str`)：内嵌默认内容（本函数不使用，保持校验器签名一致）/ Embedded default content (unused here, kept for a uniform validator signature)
pub(in crate::locale::manager) fn validate_log_locale(
	value: &serde_json::Value,
	_default_content: &str,
) -> Result<(), String> {
	let obj = value
		.as_object()
		.ok_or_else(|| "not a JSON object".to_string())?;
	if obj.is_empty() {
		return Err("must contain at least one log group entry".to_string());
	}
	Ok(())
}

/// 校验主程序语言文件：
/// 必须是 JSON object，包含 `languageName`（字符串），
/// 且包含与对应默认文件相同的全部顶层 key。
///
/// Validate an app locale file:
/// Must be a JSON object, contain `languageName` (string),
/// and contain all top-level keys present in the corresponding default file.
///
/// Params：
/// - `value` (`&serde_json::Value`)：待校验的 JSON 值 / The JSON value to validate
/// - `default_content` (`&str`)：对应默认文件的原始内容，作为顶层 key 完整性参照 / Raw content of the corresponding default file, used as the top-level key completeness reference
pub(in crate::locale::manager) fn validate_app_locale(
	value: &serde_json::Value,
	default_content: &str,
) -> Result<(), String> {
	let obj = value
		.as_object()
		.ok_or_else(|| "not a JSON object".to_string())?;

	// 必须有 languageName 字符串 / Must have languageName string
	match obj.get("languageName") {
		Some(serde_json::Value::String(s)) if !s.is_empty() => {}
		Some(_) => return Err("languageName must be a non-empty string".to_string()),
		None => return Err("missing required key: languageName".to_string()),
	}

	// 必须包含默认文件中的所有顶层 key / Must contain all top-level keys from the default
	let default_val: serde_json::Value = serde_json::from_str(default_content)
		.map_err(|e| format!("failed to parse default: {}", e))?;
	let default_obj = default_val
		.as_object()
		.ok_or_else(|| "default is not a JSON object".to_string())?;

	let missing: Vec<&str> = default_obj
		.keys()
		.filter(|k| !obj.contains_key(k.as_str()))
		.map(|k| k.as_str())
		.collect();

	if !missing.is_empty() {
		return Err(format!(
			"missing required top-level keys: {}",
			missing.join(", ")
		));
	}

	Ok(())
}

/// 校验模块语言文件：必须是 JSON object，且包含 `name`、`description`、`params`
/// 三个 key。只校验键的完整性，不检查值的具体内容——翻译文本本身允许用户自定义
/// 替换为任意内容，值的取值范围不属于"格式是否有效"的判断标准。
///
/// 只适用于常规的单节点模块（每个可执行模块对应一个 `ModuleInfo`）。`__builtin__`
/// 对应多个内置节点，顶层结构不同，见 [`validate_builtin_locale`]。
///
/// Validate a module locale file: must be a JSON object containing `name`,
/// `description`, and `params`. Only checks key completeness, not value content —
/// translation text itself is meant to be freely customizable by the user, so the
/// value's content is not part of what determines "format validity".
///
/// Only applies to regular single-node modules (each executable module maps to one
/// `ModuleInfo`). `__builtin__` covers multiple built-in nodes and has a different
/// top-level shape — see [`validate_builtin_locale`].
///
/// Params：
/// - `value` (`&serde_json::Value`)：待校验的 JSON 值 / The JSON value to validate
/// - `_default_content` (`&str`)：内嵌默认内容（本函数不使用，保持校验器签名一致）/ Embedded default content (unused here, kept for a uniform validator signature)
pub(in crate::locale::manager) fn validate_module_locale(
	value: &serde_json::Value,
	_default_content: &str,
) -> Result<(), String> {
	let obj = value
		.as_object()
		.ok_or_else(|| "not a JSON object".to_string())?;

	for required in ["name", "description", "params"] {
		if !obj.contains_key(required) {
			return Err(format!("missing required key: {}", required));
		}
	}

	Ok(())
}

/// 校验 `__builtin__` locale 文件：与常规模块 locale 文件（单节点，顶层直接是
/// `name`/`description`/`params`）不同，`__builtin__` 对应多个内置节点（目前是
/// `recording_input` 和 `unpack`，见 `postprocess::builtin_nodes`），顶层结构是
/// "按节点 key 分组"的嵌套对象——每个节点 key 下才是常规的
/// `name`/`description`/`params` 结构。
///
/// 不硬编码要求具体哪些节点 key 必须存在——`builtin_nodes.rs` 的读取逻辑本身就
/// 容忍某个节点 key 缺失（缺失时回退到内嵌的英文默认值），校验只需确保**已存在**
/// 的每个节点条目结构正确即可，这样未来新增内置节点时旧的 locale 文件不会因
/// "缺少新节点的 key"而被误判为无效。
///
/// 只校验键的完整性，不检查值的具体内容，与 [`validate_module_locale`] 保持一致
/// 的校验哲学。
///
/// Validate a `__builtin__` locale file: unlike a regular module locale file (single
/// node, `name`/`description`/`params` directly at the top level), `__builtin__` covers
/// multiple built-in nodes (currently `recording_input` and `unpack`, see
/// `postprocess::builtin_nodes`) — its top level is a nested object grouped by node
/// key, with the usual `name`/`description`/`params` shape one level down, under each
/// node key.
///
/// Does not hardcode which specific node keys must be present — the reading logic in
/// `builtin_nodes.rs` already tolerates a missing node key (falling back to an embedded
/// English default), so validation only needs to ensure that whichever entries **are**
/// present have the correct shape. This way, an older locale file won't be wrongly
/// flagged as invalid just for "missing the key for a newly added built-in node".
///
/// Only checks key completeness, not value content, consistent with
/// [`validate_module_locale`]'s validation philosophy.
///
/// Params：
/// - `value` (`&serde_json::Value`)：待校验的 JSON 值 / The JSON value to validate
/// - `_default_content` (`&str`)：内嵌默认内容（本函数不使用，保持校验器签名一致）/ Embedded default content (unused here, kept for a uniform validator signature)
pub(in crate::locale::manager) fn validate_builtin_locale(
	value: &serde_json::Value,
	_default_content: &str,
) -> Result<(), String> {
	let obj = value
		.as_object()
		.ok_or_else(|| "not a JSON object".to_string())?;

	if obj.is_empty() {
		return Err("must contain at least one built-in node entry".to_string());
	}

	for (node_key, node_value) in obj {
		let node_obj = node_value
			.as_object()
			.ok_or_else(|| format!("node \"{}\" must be a JSON object", node_key))?;
		for required in ["name", "description", "params"] {
			if !node_obj.contains_key(required) {
				return Err(format!(
					"node \"{}\" missing required key: {}",
					node_key, required
				));
			}
		}
	}

	Ok(())
}
