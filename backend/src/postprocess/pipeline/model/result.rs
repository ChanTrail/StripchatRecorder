//! 节点输出协议与执行结果 / Node output protocol and execution results
//!
//! 定义模块 stdout 最终 JSON 的反序列化结构，以及执行引擎聚合用的节点结果。
//! Defines the deserialization structure of a module's final stdout JSON and the
//! node result aggregated by the execution engine.

use crate::recording::meta::PpExecCode;
use serde::Deserialize;
use std::path::PathBuf;

/// 模块通过 stdout 最后一行返回的 JSON 结构 / JSON structure returned by module as last stdout line
#[derive(Debug, Clone, Deserialize)]
pub struct ModuleOutput {
	/// 结果码 / Result code
	pub code: PpExecCode,
	/// 可选日志消息 / Optional log message
	#[serde(default)]
	pub message: Option<String>,
	/// 输出路径列表；空或缺失表示流水线在此终止 / Output paths; empty or missing terminates pipeline
	#[serde(default)]
	pub outputs: Option<Vec<String>>,
}

/// 单个节点的执行结果（供调用方聚合）/ Execution result of a single node (for aggregation by caller)
#[derive(Debug, Clone)]
pub struct NodeResult {
	/// 节点有效标识（effective_id：普通节点=module_id，可复用内置节点=node_id）
	/// Effective node identifier (module_id for regular nodes, node_id for reusable built-ins)
	pub effective_id: String,
	/// 模块 ID / Module ID
	pub module_id: String,
	pub code: PpExecCode,
	pub message: String,
	pub outputs: Vec<PathBuf>,
	pub inputs: Vec<PathBuf>,
}

impl NodeResult {
	/// 判断执行是否成功（ok 或 done 或 skipped）。
	/// Whether execution succeeded (ok, done, or skipped).
	pub fn is_success(&self) -> bool {
		matches!(
			self.code,
			PpExecCode::Ok | PpExecCode::Done | PpExecCode::Skipped
		)
	}

	/// 判断流水线是否应在此节点终止（done/error/cancelled）。
	/// Whether the pipeline should terminate at this node (done/error/cancelled).
	pub fn is_terminal(&self) -> bool {
		matches!(
			self.code,
			PpExecCode::Done | PpExecCode::Error | PpExecCode::Cancelled
		)
	}
}
