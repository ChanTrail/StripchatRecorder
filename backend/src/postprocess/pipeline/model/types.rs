//! 端口类型与模块描述 / Port types and module descriptions
//!
//! 定义流水线端口类型系统、类型兼容规则、模块参数与模块元数据。
//! Defines the pipeline port type system, compatibility rules, module parameters
//! and module metadata.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

// ─── 端口类型系统 / Port Type System ─────────────────────────────────────────

/// 模块端口的数据类型 / Data type for a module port
///
/// 连接两个节点时，上游节点的输出类型必须与下游节点对应输入类型兼容。
/// When connecting two nodes, the upstream output type must be compatible with the downstream input type.
///
/// 兼容规则 / Compatibility rules:
/// - 完全相同的类型可以连接 / Identical types can be connected
/// - 任意类型可以连接到 `AnyFile` 或 `AnyDir` / Any type can connect to `AnyFile` or `AnyDir`
/// - `MediaBundle` 可以连接到 `AnyFile`（视为单一文件句柄传递）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PortType {
	/// 分片录制目录（主程序产生，fMP4 .m4s 分片，作为 segment_merge 的输入）。
	/// 分片录制目录（主程序产生，fMP4 .m4s 分片，作为 segment_merge 的输入）。
	/// Segment recording directory (produced by the host, fMP4 .m4s
	/// segments, input to segment_merge).
	SessionDir,
	/// 单个视频文件（mp4/mkv/ts 等）/ Single video file (mp4/mkv/ts etc.)
	VideoFile,
	/// 单个图片文件 / Single image file
	ImageFile,
	/// 媒体包（视频文件路径 + 图片文件路径，以 `\n` 分隔，单一路径字符串传递）。
	/// 仅当视频和图片都存在时才输出此类型；下游节点负责按换行符拆分。
	///
	/// Media bundle (video path + image path separated by `\n`, passed as a single path string).
	/// Only emitted when both video and image exist; downstream nodes split on newline.
	MediaBundle,
	/// 任意文件（可接受上游任何文件类型）/ Any file (accepts any upstream file type)
	AnyFile,
	/// 任意目录（可接受上游任何目录类型）/ Any directory (accepts any upstream directory type)
	AnyDir,
}

impl PortType {
	/// 判断 `self`（上游输出类型）是否可以连接到 `target`（下游输入类型）。
	/// Check whether `self` (upstream output type) is compatible with `target` (downstream input type).
	pub fn is_compatible_with(&self, target: &PortType) -> bool {
		if self == target {
			return true;
		}
		match (self, target) {
			// 任何文件类型（含 MediaBundle）都可以接入 AnyFile
			// Any file type (including MediaBundle) can connect to AnyFile
			(
				PortType::VideoFile | PortType::ImageFile | PortType::MediaBundle,
				PortType::AnyFile,
			) => true,
			// 任何目录类型都可以接入 AnyDir / Any directory type can connect to AnyDir
			(PortType::SessionDir, PortType::AnyDir) => true,
			_ => false,
		}
	}
}

/// 官方合并模块的模块 ID。
/// Module ID of the official merge module.
pub const SEGMENT_MERGE_MODULE_ID: &str = "segment_merge";

// ─── 模块描述 / Module Description ───────────────────────────────────────────

/// 模块参数定义（从 `--describe` 输出中反序列化）/ Module parameter definition
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParamDef {
	pub key: String,
	pub label: String,
	pub r#type: String,
	pub default: serde_json::Value,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub options: Option<Vec<String>>,
	/// number 类型参数的最小值（可选）/ Minimum value for number-type params (optional)
	#[serde(skip_serializing_if = "Option::is_none")]
	pub min: Option<i64>,
	/// number 类型参数的最大值（可选）。
	/// 特殊值 `-1` 表示"动态上限 = CPU 逻辑核心数"，前端负责从 `/api/system-info`
	/// 获取实际值并替换。
	///
	/// Maximum value for number-type params (optional).
	/// Special value `-1` means "dynamic upper bound = logical CPU count";
	/// the frontend fetches the actual value from `/api/system-info` and substitutes it.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub max: Option<i64>,
}

/// 后处理模块信息（从 `--describe` 输出中反序列化）/ Post-processing module info
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModuleInfo {
	/// 模块唯一 ID / Module unique ID
	pub id: String,
	/// 模块显示名称 / Module display name
	pub name: String,
	/// 模块版本号（从模块自身 Cargo.toml 的 `version` 字段读取，见 `pp_utils::describe_with_version`；
	/// 内置节点使用 backend 自身的 `CARGO_PKG_VERSION`）。旧版模块若未提供此字段，默认空字符串。
	/// Module version (read from the module's own Cargo.toml `version` field, see
	/// `pp_utils::describe_with_version`; built-in nodes use the backend's own
	/// `CARGO_PKG_VERSION`). Defaults to an empty string if an older module omits this field.
	#[serde(default)]
	pub version: String,
	/// 模块功能描述 / Module description
	pub description: String,
	/// 输入端口类型列表（按顺序对应 inputs 数组各元素）/ Input port types (indexed with inputs array)
	pub input_types: Vec<PortType>,
	/// 输出端口类型列表（按顺序对应 outputs 数组各元素）/ Output port types (indexed with outputs array)
	pub output_types: Vec<PortType>,
	/// 参数定义列表 / Parameter definitions
	pub params: Vec<ParamDef>,
	/// 多语言翻译（可选）/ i18n translations (optional)
	#[serde(skip_serializing_if = "Option::is_none")]
	pub i18n: Option<serde_json::Value>,
	/// 是否为官方模块（在 UI 中显示提示，建议置于 segment_merge 之后）
	/// Whether this is an official module (UI shows a hint to place it after segment_merge)
	#[serde(default)]
	pub official: bool,
	/// 是否为可复用内置节点（可在流水线中放置多次，需要 node_id 区分实例）
	/// Whether this is a reusable built-in node (can appear multiple times in pipeline; needs node_id per instance)
	#[serde(default)]
	pub reusable: bool,
	/// 模块可执行文件路径（不序列化，运行时填充）/ Executable path (not serialized, filled at runtime)
	#[serde(skip)]
	pub exe_path: PathBuf,
}

#[cfg(test)]
mod tests {
	//! 端口协议名的钉死测试：序列化/反序列化都用 `session_dir`，
	//! 旧名 `ts_session_dir` 不再被接受（改名不设兼容）。
	//! Pin-down tests for the port protocol name: `session_dir` on both
	//! serialize and deserialize; the legacy `ts_session_dir` is no
	//! longer accepted (the rename keeps no compatibility).
	use super::*;

	#[test]
	fn session_dir_port_type_roundtrip() {
		assert_eq!(
			serde_json::to_string(&PortType::SessionDir).unwrap(),
			"\"session_dir\""
		);
		assert_eq!(
			serde_json::from_str::<PortType>("\"session_dir\"").unwrap(),
			PortType::SessionDir
		);
		assert!(serde_json::from_str::<PortType>("\"ts_session_dir\"").is_err());
	}
}
