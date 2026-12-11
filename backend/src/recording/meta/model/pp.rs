//! 后处理执行记录模型 / Post-processing execution record models
//!
//! 定义模块结果、执行结果码、单节点执行记录与节点内进度快照。
//! Defines module results, execution result codes, per-node execution records and
//! intra-node progress snapshots.

use serde::{Deserialize, Serialize};

/// 后处理模块的执行结果 / Execution result of a post-processing module
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PpModuleResult {
	pub module_id: String,
	pub success: bool,
	pub message: String,
}

/// 后处理执行结果码 / Post-processing execution result code
///
/// - `ok`        — 执行成功，有输出传递给后续节点
/// - `done`      — 执行成功，无输出（流在此终止）
/// - `skipped`   — 节点被禁用或模块主动跳过
/// - `error`     — 执行失败
/// - `cancelled` — 被用户取消
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PpExecCode {
	Ok,
	Done,
	Skipped,
	Error,
	Cancelled,
}

/// 后处理单步执行结果 / Result of a single post-processing step
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PpExecResult {
	pub code: PpExecCode,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub message: Option<String>,
}

/// 后处理流水线中单个节点的执行记录
///
/// `inputs`/`outputs` 均按输入/输出端口分组：外层 `Vec` 的下标对应端口索引
/// （与 `ModuleInfo.input_types`/`output_types` 的下标一致），内层 `Vec<String>`
/// 是该端口承载的路径列表——大多数端口只有一个路径，但 `MediaBundle` 类型的端口
/// 在传输时是"视频路径 + `\n` + 图片路径"的单一字符串（见 `builtin_nodes::pack_bundle`），
/// 在 meta 中记录时会拆分为该端口下的多个数组元素，避免下游读取者各自用 `\n`
/// 手动拆分。两个字段始终存在（不用 `Option`），流水线尚未产生输出时为空数组。
///
/// Execution record for a single node in the post-processing pipeline.
///
/// Both `inputs`/`outputs` are grouped by port: the outer `Vec`'s index is the port
/// index (matching `ModuleInfo.input_types`/`output_types`), and the inner `Vec<String>`
/// holds the path(s) carried on that port — most ports carry a single path, but a
/// `MediaBundle` port is transmitted as one "video path + `\n` + image path" string
/// (see `builtin_nodes::pack_bundle`) and is split into multiple array elements for that
/// port when recorded in meta, so downstream readers don't each have to split on `\n`
/// themselves. Both fields are always present (not `Option`); they're empty arrays
/// before the pipeline has produced any output.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PpExecutionEntry {
	/// 模块 ID（普通节点的主标识）/ Module ID (primary identifier for regular nodes)
	pub module_id: String,
	/// 节点实例 ID（仅可复用内置节点的多个实例需要）/ Node instance ID (only for multiple instances of reusable built-ins)
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub node_id: Option<String>,
	pub started_at: String,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub finished_at: Option<String>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub result: Option<PpExecResult>,
	#[serde(default)]
	pub inputs: Vec<Vec<String>>,
	#[serde(default)]
	pub outputs: Vec<Vec<String>>,
	/// 节点参数 + 连线的指纹（模块参数值和上游连线的组合哈希），用于检测流水线
	/// 重新执行时该节点的配置是否发生变更。不直接存储原始 params/wiring——
	/// 那些已经是 `pipeline.json` 的权威数据，在 meta 中重复保存一份属于冗余。
	///
	/// Fingerprint of the node's params + wiring (a combined hash of module param
	/// values and upstream wiring), used to detect whether the node's configuration
	/// changed since its last run. Does not store the raw params/wiring — those are
	/// already authoritatively stored in `pipeline.json`; keeping a duplicate copy
	/// in meta would be redundant.
	pub config_fingerprint: String,
}

impl PpExecutionEntry {
	/// 返回节点有效标识：node_id 优先，否则用 module_id。
	/// Returns the effective identifier: node_id if present, otherwise module_id.
	pub fn effective_id(&self) -> &str {
		self.node_id.as_deref().unwrap_or(&self.module_id)
	}
}

/// 正在执行的后处理节点的模块内进度快照。
/// 节点开始时写入，on_progress 实时更新，节点完成（无论成功/失败）后清空。
/// 当 `pp_execution` 中存在 `result == null` 的条目时，此字段表示该节点的当前进度。
///
/// In-progress post-processing node's intra-module progress snapshot.
/// Written on node start, updated by on_progress, cleared when the node finishes.
/// When a `pp_execution` entry has `result == null`, this field shows its current progress.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PpNodeProgress {
	/// 模块 ID / Module ID
	pub module_id: String,
	/// 节点实例 ID（仅可复用内置节点多实例时需要）/ Node instance ID (only for reusable built-in multi-instances)
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub node_id: Option<String>,
	pub mod_done: u32,
}

impl PpNodeProgress {
	/// 返回节点有效标识：node_id 优先，否则用 module_id。
	/// Returns the effective identifier: node_id if present, otherwise module_id.
	pub fn effective_id(&self) -> &str {
		self.node_id.as_deref().unwrap_or(&self.module_id)
	}
}
