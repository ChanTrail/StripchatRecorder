//! 内置 locale 文件写入/重建引擎：覆盖前备份（`.bak`）与
//! 「随版本刷新」语义的统一写入逻辑。
//!
//! Write/rebuild engine for built-in locale files: pre-overwrite backup
//! (`.bak`) and the unified write logic implementing the
//! refresh-on-version-bump semantics.

use super::state::{BuiltinState, fingerprint};
use crate::config::app_state::strip_utf8_bom;
use std::path::{Path, PathBuf};

/// 覆盖前备份：`xxx.json.bak`；该名字已被占用时改用带时间戳的
/// `xxx.json.bak-YYYYMMDD_HHMMSS`。返回备份文件路径，失败返回 None 并记录 warn。
///
/// Pre-overwrite backup: `xxx.json.bak`, or a timestamped
/// `xxx.json.bak-YYYYMMDD_HHMMSS` when that name is already taken.
/// Returns the backup path; None on failure (a warn is logged).
///
/// Params：
/// - `path` (`&Path`)：待备份的文件路径 / Path of the file to back up
fn backup_file(path: &Path) -> Option<PathBuf> {
	let file_name = path.file_name()?.to_str()?;
	let mut bak = path.with_file_name(format!("{file_name}.bak"));
	if bak.exists() {
		let stamp = chrono::Local::now().format("%Y%m%d_%H%M%S");
		bak = path.with_file_name(format!("{file_name}.bak-{stamp}"));
	}
	match std::fs::copy(path, &bak) {
		Ok(_) => Some(bak),
		Err(e) => {
			tracing::warn!(
				"{}",
				crate::tl!("locale.backupFailed", path = path.display(), error = e)
			);
			None
		}
	}
}

/// 写入或重建内置 locale 文件，文件有效时再执行「随版本刷新」判定：
/// - 文件不存在 → 写入默认内容并记录指纹
/// - 读取/解析/校验失败 → 先备份再重建为默认内容，记录 warn
/// - 有效且指纹与记录一致 → 是我们写的：内容与内嵌默认不同（版本漂移）则重写
/// - 有效但指纹与记录不一致 → 用户改过：标记 `"custom"`，永久保留
/// - 有效但无记录（旧版本安装首次运行此机制）→ 与默认一致则认领指纹；
///   不一致则无法区分「旧默认 / 用户自定义」：备份后按版本升级语义刷新为新默认
///
/// Unified write-or-rebuild logic for built-in locale files, plus a
/// version-refresh decision for valid existing files:
/// - Missing → write the default and record its fingerprint
/// - Read/parse/validation failure → back up, rebuild from default, log warn
/// - Valid with a matching recorded fingerprint → we wrote it: rewrite when
///   the content drifted from the embedded default (version bump)
/// - Valid with a mismatched fingerprint → user-edited: mark `"custom"`,
///   keep forever
/// - Valid with no record (first boot of this mechanism on an older
///   install) → claim the fingerprint when identical to the default;
///   otherwise stale-default vs user-edited is ambiguous: back it up and
///   refresh to the new default anyway
///
/// Params：
/// - `path` (`&Path`)：目标 locale 文件路径 / Path of the target locale file
/// - `default_content` (`&str`)：内嵌默认内容 / Embedded default content
/// - `validator` (`fn(&serde_json::Value, &str) -> Result<(), String>`)：结构校验函数 / The structural validation function
/// - `label` (`&str`)：告警日志中展示的文件标签 / File label shown in warning logs
/// - `state_key` (`&str`)：托管状态中的记录键 / Record key in the managed state
/// - `state` (`&mut BuiltinState`)：托管状态（就地更新）/ The managed state (updated in place)
pub(in crate::locale::manager) fn write_or_rebuild_if_invalid(
	path: &Path,
	default_content: &str,
	validator: fn(&serde_json::Value, &str) -> Result<(), String>,
	label: &str,
	state_key: &str,
	state: &mut BuiltinState,
) {
	if !path.exists() {
		// 文件不存在，直接写入并记录指纹 / File missing, write it and record the fingerprint
		if let Err(e) = std::fs::write(path, default_content) {
			tracing::warn!(
				"{}",
				crate::tl!("locale.writeFileFailed", path = path.display(), error = e)
			);
		} else {
			state
				.files
				.insert(state_key.to_string(), fingerprint(default_content));
		}
		return;
	}

	// 文件存在，读取并校验（保留原文供指纹计算）
	// File exists, read and validate (keep the raw text for fingerprinting)
	let raw = std::fs::read_to_string(path)
		.map_err(|e| format!("read error: {}", e))
		.and_then(|content| {
			// 去掉 BOM，避免用户用记事本编辑过的文件被误判为损坏并重建
			// Strip the BOM so a file edited in Notepad isn't misjudged as corrupt and rebuilt
			serde_json::from_str::<serde_json::Value>(strip_utf8_bom(&content))
				.map_err(|e| format!("JSON parse error: {}", e))
				.map(|value| (content, value))
		})
		.and_then(|(content, value)| validator(&value, default_content).map(|_| content));

	let raw = match raw {
		Ok(raw) => raw,
		Err(reason) => {
			// 校验失败：先备份再重建，避免静默吞掉文件原内容
			// Validation failed: back up before rebuilding so the original
			// content isn't silently swallowed
			tracing::warn!(
				"{}",
				crate::tl!(
					"locale.validationFailed",
					path = path.display(),
					label = label,
					reason = reason
				)
			);
			backup_file(path);
			if let Err(e) = std::fs::write(path, default_content) {
				tracing::warn!(
					"{}",
					crate::tl!("locale.rebuildFailed", path = path.display(), error = e)
				);
			} else {
				tracing::info!(
					"{}",
					crate::tl!("locale.rebuiltFile", path = path.display())
				);
				state
					.files
					.insert(state_key.to_string(), fingerprint(default_content));
			}
			return;
		}
	};

	// 校验通过：按指纹判断文件归属，决定能否随版本刷新
	// Validation passed: the fingerprint decides file ownership and
	// whether a version refresh is allowed
	let disk_fp = fingerprint(&raw);
	match state.files.get(state_key).map(String::as_str) {
		// 已标记为用户自定义，保持现状 / Already marked user-modified, keep as-is
		Some("custom") => {}
		// 指纹一致：是我们上次写出的内容，与默认不同即可安全重写
		// Fingerprint match: we wrote this file — safe to rewrite on drift
		Some(recorded) if recorded == disk_fp => {
			if raw != default_content {
				if let Err(e) = std::fs::write(path, default_content) {
					tracing::warn!(
						"{}",
						crate::tl!("locale.writeFileFailed", path = path.display(), error = e)
					);
				} else {
					tracing::info!(
						"{}",
						crate::tl!("locale.refreshedFile", path = path.display())
					);
					state
						.files
						.insert(state_key.to_string(), fingerprint(default_content));
				}
			}
		}
		// 指纹不一致：写出后被用户改过，标记自定义并永久保留
		// Fingerprint mismatch: edited after our write — mark custom, keep forever
		Some(_) => {
			state
				.files
				.insert(state_key.to_string(), "custom".to_string());
			tracing::info!(
				"{}",
				crate::tl!("locale.customFileKept", path = path.display())
			);
		}
		// 无记录：旧版本安装首次运行此机制。与默认一致 → 认领；
		// 不一致则无法区分旧默认与自定义 —— 备份后按「随版本刷新」重写，
		// 自定义可从 .bak 找回
		// No record: first boot of this mechanism on a pre-mechanism
		// install. Identical to default → claim it; otherwise stale vs
		// customized is ambiguous — back it up and refresh like a version
		// bump (customizations remain recoverable from the .bak)
		None => {
			if raw == default_content {
				state.files.insert(state_key.to_string(), disk_fp);
			} else {
				if let Some(bak) = backup_file(path) {
					tracing::info!(
						"{}",
						crate::tl!("locale.backupCreated", path = bak.display())
					);
				}
				if let Err(e) = std::fs::write(path, default_content) {
					tracing::warn!(
						"{}",
						crate::tl!("locale.writeFileFailed", path = path.display(), error = e)
					);
				} else {
					tracing::info!(
						"{}",
						crate::tl!("locale.refreshedFile", path = path.display())
					);
					state
						.files
						.insert(state_key.to_string(), fingerprint(default_content));
				}
			}
		}
	}
}
