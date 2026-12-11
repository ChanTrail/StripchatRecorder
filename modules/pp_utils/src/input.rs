//! 模块 stdin JSON 输入协议 / Module stdin JSON input protocol
//!
//! 定义并读取后端传给模块的 JSON 输入，兼容旧版 PP_INPUT 环境变量协议，
//! 并转发 exe_dir 与 tmp 目录容量限制。
//! Defines and reads the JSON input passed from the backend to modules, stays
//! compatible with the legacy PP_INPUT environment-variable protocol, and forwards
//! exe_dir plus the tmp-directory size cap.

use std::env;

/// 模块 stdin 输入 JSON 结构 / Module stdin input JSON structure
#[derive(Debug, serde::Deserialize)]
pub struct ModuleInput {
	/// 输入路径列表（文件或目录）/ Input path list (files or directories)
	#[serde(default)]
	pub inputs: Vec<String>,
	/// 模块参数 / Module parameters
	#[serde(default)]
	pub params: serde_json::Value,
	/// 模块可执行文件所在目录 / Module executables directory
	#[serde(default)]
	pub exe_dir: Option<String>,
	/// tmp 目录最大占用（MB）/ Max tmp directory size (MB)
	#[serde(default)]
	pub max_tmp_mb: Option<u64>,
	/// 录制上下文 / Recording context
	#[serde(default)]
	pub recording: Option<serde_json::Value>,
}

impl ModuleInput {
	/// 从 stdin 读取并解析 JSON 输入。
	/// 若 stdin 为空或解析失败，回退到旧协议（`PP_INPUT` 环境变量）。
	///
	/// 解析成功后，若 JSON 中的 `max_tmp_mb` 大于 0，会写入 `PP_MAX_TMP_MB`，
	/// 让 [`tmp_dir`] 的大小兜底清理生效。
	/// On successful parse, a `max_tmp_mb` greater than 0 is written into `PP_MAX_TMP_MB`
	/// so [`tmp_dir`]'s size-cap cleanup takes effect.
	///
	/// 解析成功后，若 JSON 中的 `exe_dir` 字段非空，会将其写入 `PP_EXE_DIR`
	/// 环境变量——这样 [`tmp_dir`] 无论在 `ModuleInput::read()` 调用前还是调用后
	/// 被使用，都能读到同一个值，不需要每个模块自己在 `main()` 里手动转发这个字段。
	/// `exe_dir` 字段的值来自后端 `exec.rs`（`crate::config::settings::exe_dir()`），
	/// 是后端可执行文件所在目录，不是本模块自身可执行文件所在目录——[`tmp_dir`] 由此
	/// 得到的临时目录路径是 `{后端目录}/tmp/`。
	///
	/// Read and parse JSON input from stdin.
	/// Falls back to legacy protocol (`PP_INPUT` env var) if stdin is empty or parse fails.
	///
	/// On successful parse, if the JSON's `exe_dir` field is non-empty, it's written into
	/// the `PP_EXE_DIR` env var — so [`tmp_dir`] sees the same value whether it's called
	/// before or after `ModuleInput::read()`, without every module having to manually
	/// forward this field in `main()`. The `exe_dir` field's value comes from the
	/// backend's `exec.rs` (`crate::config::settings::exe_dir()`) — the backend's own
	/// executable directory, not this module's own — so the tmp directory path
	/// [`tmp_dir`] resolves to is `{backend dir}/tmp/`.
	pub fn read() -> Self {
		use std::io::Read;
		let mut buf = String::new();
		std::io::stdin().lock().read_to_string(&mut buf).ok();
		let trimmed = buf.trim();
		let parsed = if trimmed.is_empty() {
			Self::from_legacy_env()
		} else {
			serde_json::from_str(trimmed).unwrap_or_else(|_| Self::from_legacy_env())
		};
		if let Some(ref dir) = parsed.exe_dir
			&& !dir.is_empty()
		{
			// SAFETY: 本进程是一次性 CLI 子进程，且此时刚从 stdin 完成一次性解析，
			// 尚未 spawn 任何线程，不存在与其他线程并发读写环境变量的竞争。
			// SAFETY: this process is a one-shot CLI subprocess, and we're right after a
			// one-time stdin parse with no threads spawned yet, so there's no concurrent
			// read/write race on the environment from other threads.
			unsafe {
				env::set_var("PP_EXE_DIR", dir);
			}
		}
		// 同理转发 tmp 大小上限：tmp_dir() 只读 PP_MAX_TMP_MB 环境变量，之前没有转发时
		// 后端传入的 max_tmp_mb 从未生效，模块侧的大小兜底清理是死代码。
		// Forward the tmp size cap the same way: tmp_dir() only reads the PP_MAX_TMP_MB env
		// var, and without forwarding the backend's max_tmp_mb never took effect, leaving the
		// module-side size cleanup as dead code.
		if let Some(mb) = parsed.max_tmp_mb
			&& mb > 0
		{
			// SAFETY: 同上，单线程的一次性解析阶段 / SAFETY: same as above, single-threaded one-time parse
			unsafe {
				env::set_var("PP_MAX_TMP_MB", mb.to_string());
			}
		}
		parsed
	}

	/// 从旧协议环境变量构建输入（`PP_INPUT`、`PP_EXE_DIR`、`PP_MAX_TMP_MB`）。
	/// Build input from legacy env vars (`PP_INPUT`, `PP_EXE_DIR`, `PP_MAX_TMP_MB`).
	fn from_legacy_env() -> Self {
		let inputs = env::var("PP_INPUT").map(|v| vec![v]).unwrap_or_default();
		let max_tmp_mb = env::var("PP_MAX_TMP_MB")
			.ok()
			.and_then(|v| v.trim().parse().ok());
		let exe_dir = env::var("PP_EXE_DIR").ok();
		Self {
			inputs,
			params: serde_json::Value::Null,
			exe_dir,
			max_tmp_mb,
			recording: None,
		}
	}

	/// 获取第一个输入路径（单输入模块使用）/ Get the first input path (for single-input modules)
	pub fn first_input(&self) -> Option<std::path::PathBuf> {
		self.inputs.first().map(std::path::PathBuf::from)
	}

	/// 读取字符串参数（从 JSON params 读取，未设置时返回 fallback）。
	/// Read a string parameter from JSON params, returning fallback if not set.
	pub fn param_str(&self, key: &str, fallback: &str) -> String {
		if let Some(v) = self.params.get(key).and_then(|v| v.as_str()) {
			return v.to_string();
		}
		if let serde_json::Value::Object(ref map) = self.params
			&& let Some(v) = map.get(key)
			&& !matches!(v, serde_json::Value::Null)
		{
			return match v {
				serde_json::Value::String(s) => s.clone(),
				other => other.to_string(),
			};
		}

		fallback.to_string()
	}

	/// 读取 f64 参数 / Read an f64 parameter
	pub fn param_f64(&self, key: &str, fallback: f64) -> f64 {
		self.param_str(key, &fallback.to_string())
			.parse()
			.unwrap_or(fallback)
	}

	/// 读取 u32 参数 / Read a u32 parameter
	pub fn param_u32(&self, key: &str, fallback: u32) -> u32 {
		self.param_str(key, &fallback.to_string())
			.parse()
			.unwrap_or(fallback)
	}

	/// 读取 bool 参数 / Read a bool parameter
	pub fn param_bool(&self, key: &str, fallback: bool) -> bool {
		matches!(
			self.param_str(key, if fallback { "true" } else { "false" })
				.to_lowercase()
				.as_str(),
			"true" | "1" | "yes"
		)
	}

	/// 获取有效的 max_tmp_mb（优先 JSON，回退环境变量）/ Get effective max_tmp_mb
	pub fn max_tmp_mb(&self) -> Option<u64> {
		self.max_tmp_mb
			.or_else(|| env::var("PP_MAX_TMP_MB").ok()?.trim().parse().ok())
	}
}
