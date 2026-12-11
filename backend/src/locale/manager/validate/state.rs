//! 内置 locale 文件托管状态子模块：`BuiltinState` 模型、内容指纹（SHA-256）
//! 与 `<locale>/.builtin-state.json` 的读写。
//!
//! Managed-state submodule for built-in locale files: the `BuiltinState` model,
//! content fingerprinting (SHA-256), and reading/writing
//! `<locale>/.builtin-state.json`.

use super::super::locale_dir;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;

/// 内置 locale 文件的托管状态：记录我们上次写出的内容指纹（SHA-256），
/// 用来区分「升级后过时的旧默认内容」和「用户自定义修改」——
/// 指纹对得上 → 文件是我们写的，版本更新后可安全重写；
/// 指纹对不上 → 用户改过，标记 "custom" 后永久保留。
/// 持久化在 `<locale>/.builtin-state.json`。
///
/// Managed state for built-in locale files: fingerprints (SHA-256) of the
/// content we last wrote, used to tell "stale default after an upgrade"
/// apart from "user customization" — a matching fingerprint means the
/// file is ours and may be safely rewritten on version bumps; a mismatch
/// marks the file "custom" and it is kept forever.
/// Persisted at `<locale>/.builtin-state.json`.
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub(in crate::locale::manager) struct BuiltinState {
	/// `<相对键> -> "sha256:<hex>" | "custom"` / `<rel key> -> "sha256:<hex>" | "custom"`
	#[serde(default)]
	pub(super) files: BTreeMap<String, String>,
}

/// 托管状态文件路径（locale 根目录下的点文件，不参与语言文件扫描）。
/// Managed-state file path (a dotfile at the locale root, excluded from
/// locale-file scans).
fn builtin_state_path() -> PathBuf {
	locale_dir().join(".builtin-state.json")
}

/// 内容指纹：SHA-256。特意不用 `DefaultHasher`——其算法不保证跨版本稳定，
/// 指纹漂移会让托管文件被误判成「用户自定义」而永久停止刷新。
///
/// Content fingerprint: SHA-256. `DefaultHasher` is deliberately avoided —
/// its algorithm isn't guaranteed stable across versions, and a drifting
/// fingerprint would misclassify our managed files as "custom" forever.
///
/// Params：
/// - `content` (`&str`)：待计算指纹的文件原始内容 / Raw file content to fingerprint
pub(super) fn fingerprint(content: &str) -> String {
	let mut s = String::with_capacity(7 + 64);
	s.push_str("sha256:");
	for b in Sha256::digest(content.as_bytes()) {
		let _ = write!(s, "{b:02x}");
	}
	s
}

/// 读取托管状态；文件不存在（新装 / 旧版本首次运行此机制）返回空状态，
/// 损坏时告警并按空状态继续（最坏后果是文件走一遍「无记录」路径）。
///
/// Load the managed state; a missing file (fresh install / first boot of
/// this mechanism on an older install) yields an empty state, a corrupt
/// one logs a warning and does the same (worst case: files take the
/// "no record" claim/refresh path once more).
pub(in crate::locale::manager) fn load_builtin_state() -> BuiltinState {
	let path = builtin_state_path();
	match std::fs::read_to_string(&path) {
		Ok(content) => serde_json::from_str(&content).unwrap_or_else(|e| {
			tracing::warn!(
				"{}",
				crate::tl!("locale.parseFileFailed", path = path.display(), error = e)
			);
			BuiltinState::default()
		}),
		// 不存在或不可读 → 空状态 / Missing or unreadable → empty state
		Err(_) => BuiltinState::default(),
	}
}

/// 把托管状态写回磁盘（init 末尾调用一次）。
/// Persist the managed state (called once at the end of init).
///
/// Params：
/// - `state` (`&BuiltinState`)：待持久化的托管状态 / The managed state to persist
pub(in crate::locale::manager) fn save_builtin_state(state: &BuiltinState) {
	let path = builtin_state_path();
	let result = serde_json::to_string_pretty(state)
		.map_err(|e| e.to_string())
		.and_then(|json| std::fs::write(&path, json).map_err(|e| e.to_string()));
	if let Err(e) = result {
		tracing::warn!(
			"{}",
			crate::tl!("locale.writeFileFailed", path = path.display(), error = e)
		);
	}
}
