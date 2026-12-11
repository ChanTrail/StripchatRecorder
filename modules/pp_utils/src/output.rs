//! 模块结果输出协议 / Module result output protocol
//!
//! 向标准输出写入最终 JSON 结果（ok/done/skipped），并为模块 DESCRIBE 模板
//! 注入编译期版本号。
//! Writes final JSON results (ok/done/skipped) to stdout and injects the compile-time
//! version into module DESCRIBE templates.

/// 输出最终 JSON 结果（`ok` 状态，有输出路径）并写入 stdout。
/// Print final JSON result to stdout (`ok` code with output paths).
pub fn output_ok(outputs: &[&str], message: &str) {
	let json = serde_json::json!({
		"code": "ok",
		"message": message,
		"outputs": outputs,
	});
	println!("{}", json);
}

/// 输出最终 JSON 结果（`done` 状态，流水线终止）并写入 stdout。
/// Print final JSON result to stdout (`done` code, pipeline terminates).
pub fn output_done(message: &str) {
	let json = serde_json::json!({
		"code": "done",
		"message": message,
		"outputs": [],
	});
	println!("{}", json);
}

/// 输出最终 JSON 结果（`skipped` 状态，原样传递输入）并写入 stdout。
/// Print final JSON result to stdout (`skipped` code, passes input through).
pub fn output_skipped(input: &str, message: &str) {
	let json = serde_json::json!({
		"code": "skipped",
		"message": message,
		"outputs": [input],
	});
	println!("{}", json);
}

/// 解析模块的 `DESCRIBE` JSON 模板并注入版本号，返回可直接打印到 stdout 的完整 JSON 字符串。
///
/// 各模块的 `DESCRIBE` 常量本身不再手写版本号；版本号统一在编译期通过
/// `env!("CARGO_PKG_VERSION")` 从模块自身 `Cargo.toml` 的 `version` 字段读取，
/// 调用方式为 `pp_utils::describe_with_version(DESCRIBE, env!("CARGO_PKG_VERSION"))`。
/// 这样升级模块版本时只需改动一处（Cargo.toml），不会再出现 Cargo.toml、DESCRIBE 的
/// `name` 字段、locale 翻译文件三处版本号各自漂移、互相不一致的问题。
///
/// Parse a module's `DESCRIBE` JSON template and inject the version, returning a JSON
/// string ready to print to stdout.
///
/// Each module's `DESCRIBE` constant no longer hardcodes a version number; the version is
/// read once at compile time from the module's own `Cargo.toml` `version` field via
/// `env!("CARGO_PKG_VERSION")`, called as
/// `pp_utils::describe_with_version(DESCRIBE, env!("CARGO_PKG_VERSION"))`. This way,
/// bumping a module's version only requires editing one place (Cargo.toml), eliminating
/// the previous drift between Cargo.toml, the DESCRIBE `name` field, and locale
/// translation files.
///
/// # Panics
/// Panics if `template` is not valid JSON — this indicates a bug in the module's own
/// `DESCRIBE` constant that should surface immediately during development rather than
/// silently emitting broken metadata to the host.
pub fn describe_with_version(template: &str, version: &str) -> String {
	let mut value: serde_json::Value = serde_json::from_str(template)
		.expect("pp_utils::describe_with_version: DESCRIBE template is not valid JSON");
	if let serde_json::Value::Object(map) = &mut value {
		map.insert(
			"version".to_string(),
			serde_json::Value::String(version.to_string()),
		);
	}
	serde_json::to_string(&value).unwrap_or_else(|_| template.to_string())
}
