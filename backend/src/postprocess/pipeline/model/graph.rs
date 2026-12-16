//! 流水线 DAG 数据结构与拓扑查询 / Pipeline DAG data structures and topology queries
//!
//! 定义节点、输入引用、边与流水线配置，并提供边派生、根节点、后继节点和
//! 拓扑排序查询。连线权威数据仍唯一存储在 `nodes[].inputs`。
//! Defines nodes, input references, edges and pipeline configuration, and provides
//! edge derivation, root-node, successor and topological-order queries. The sole
//! authoritative wiring representation remains `nodes[].inputs`.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

// ─── DAG 数据结构 / DAG Data Structures ──────────────────────────────────────

/// 流水线节点（模块实例）/ Pipeline node (module instance)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PipelineNode {
	/// 模块 ID，同时也是普通节点的唯一标识 / Module ID, also serves as unique identifier for regular nodes
	pub module_id: String,
	/// 节点实例 ID（仅可复用内置节点的多个实例需要，普通节点不填）
	/// Node instance ID (only needed for multiple instances of reusable built-in nodes; omitted for regular nodes)
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub node_id: Option<String>,
	/// 节点参数值 / Node parameter values
	pub params: HashMap<String, serde_json::Value>,
	/// 是否启用此节点 / Whether this node is enabled
	pub enabled: bool,
	/// 节点在画布中的位置（仅前端使用，后端透传保存）/ Node position on canvas (frontend-only, backend stores as-is)
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub position: Option<serde_json::Value>,
	/// 输入端口的连接来源：端口索引 → (上游节点 ID, 上游端口索引)。
	/// 上游为录制输入节点时，节点 ID 固定为 "0"。
	/// 此字段是连线信息的权威来源，优先于顶层 edges 字段。
	///
	/// Input port wiring: port index → (upstream node ID, upstream port index).
	/// Upstream node ID "0" means the recording input node.
	/// This field is the authoritative source for wiring; takes precedence over top-level edges.
	#[serde(default, skip_serializing_if = "HashMap::is_empty")]
	pub inputs: HashMap<usize, NodeInputRef>,
}

/// 单个输入端口的连接来源 / Wiring source for a single input port
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeInputRef {
	/// 上游节点标识（"0" 表示录制输入节点）/ Upstream node identifier ("0" = recording input node)
	pub node_id: String,
	/// 上游节点的输出端口索引 / Upstream output port index
	pub port: usize,
}

impl PipelineNode {
	/// 返回节点的有效唯一标识：有 node_id 时用 node_id，否则用 module_id。
	/// Returns the effective unique identifier: node_id if present, otherwise module_id.
	pub fn effective_id(&self) -> &str {
		self.node_id.as_deref().unwrap_or(&self.module_id)
	}
}

/// DAG 中的一条有向边，表示上游节点的某个输出连接到下游节点的某个输入。
/// A directed edge in the DAG, connecting an upstream output port to a downstream input port.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PipelineEdge {
	/// 上游节点 ID / Upstream node ID
	pub from_node_id: String,
	/// 上游节点的输出端口索引（对应 ModuleInfo.output_types）/ Upstream output port index
	pub from_port: usize,
	/// 下游节点 ID / Downstream node ID
	pub to_node_id: String,
	/// 下游节点的输入端口索引（对应 ModuleInfo.input_types）/ Downstream input port index
	pub to_port: usize,
}

/// 流水线 DAG 配置 / Pipeline DAG configuration
///
/// 连线信息唯一存储在 `nodes[].inputs` 中，不再有独立的顶层 `edges` 字段
/// （历史上曾同时维护两者，导致状态可能不一致）。需要边列表形式时调用
/// `resolved_edges()` 从 `nodes[].inputs` 实时派生。
///
/// Wiring is stored exclusively in `nodes[].inputs`; there is no separate top-level
/// `edges` field (previously both were maintained in parallel, risking desync).
/// Call `resolved_edges()` to derive an edge-list view from `nodes[].inputs` on demand.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PipelineConfig {
	/// 节点列表 / Node list
	pub nodes: Vec<PipelineNode>,
	/// 虚拟录制输入节点在画布中的位置（仅前端使用，后端透传保存）
	/// Virtual recording input node position on canvas (frontend-only, backend stores as-is)
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub input_node_position: Option<serde_json::Value>,
}

impl PipelineConfig {
	/// 解析已启用的 segment_merge 节点的自定义输出目录（trim 后为空视为未配置）。
	///
	/// 此前该解析逻辑在 Server/Desktop 各处复制粘贴且 trim 处理不一致；统一在此。
	///
	/// Resolve the custom output directory of the enabled segment_merge node
	/// (treated as unconfigured when empty after trimming).
	///
	/// Previously this resolution was copy-pasted across server/desktop call sites
	/// with inconsistent trim handling; unified here.
	pub fn enabled_segment_merge_output_dir(&self) -> Option<String> {
		self.nodes
			.iter()
			.find(|n| n.module_id == super::types::SEGMENT_MERGE_MODULE_ID && n.enabled)
			.and_then(|n| n.params.get("output_dir"))
			.and_then(|v| v.as_str())
			.map(|s| s.trim())
			.filter(|s| !s.is_empty())
			.map(|s| s.to_string())
	}

	/// 解析 segment_merge 节点的输出格式（默认 mkv，不按 enabled 过滤——
	/// 禁用时本就不会有合并活动，格式值仅作展示/推导用途）。
	///
	/// Resolve the output format of the segment_merge node (default mkv; not
	/// filtered by enabled — a disabled node implies no merge activity anyway,
	/// and the format value is for display/derivation purposes only).
	pub fn segment_merge_format(&self) -> String {
		self.nodes
			.iter()
			.find(|n| n.module_id == super::types::SEGMENT_MERGE_MODULE_ID)
			.and_then(|n| n.params.get("format"))
			.and_then(|v| v.as_str())
			.unwrap_or("mkv")
			.to_string()
	}

	/// 从 nodes[].inputs 派生完整的有向边列表（唯一的连线数据来源）。
	/// node_id="0" 的连接表示来自录制输入节点，执行时作为初始输入，
	/// 不产生实际的 PipelineEdge（run_pipeline 通过 root_nodes 处理）。
	///
	/// Derive the directed edge list from nodes[].inputs (the sole source of wiring data).
	/// Connections with node_id="0" represent the recording input node; they don't produce
	/// actual PipelineEdges (handled by root_nodes via run_pipeline).
	pub fn resolved_edges(&self) -> Vec<PipelineEdge> {
		let mut edges: Vec<PipelineEdge> = Vec::new();

		for node in &self.nodes {
			for (to_port, input_ref) in &node.inputs {
				if input_ref.node_id == "0" {
					continue;
				}
				edges.push(PipelineEdge {
					from_node_id: input_ref.node_id.clone(),
					from_port: input_ref.port,
					to_node_id: node.effective_id().to_string(),
					to_port: *to_port,
				});
			}
		}

		edges
	}

	/// 返回没有入边但有出边、或者其 inputs 中有来自录制输入节点("0")的连接的节点 ID 列表。
	/// 孤立节点（无任何入边且无出边且 inputs 为空）不作为根节点，不会被执行。
	///
	/// 不按 `enabled` 过滤：被禁用的根节点仍需进入执行队列，由 `exec::run_pipeline`
	/// 将其作为"跳过（透传）"节点处理——原样把输入转发给下游，而不是从图中整个
	/// 消失导致下游永远收不到输入（见 `run_pipeline` 主循环中对 `!node.enabled`
	/// 的处理逻辑及其文档说明）。
	///
	/// Returns node IDs that are connected to the recording input node ("0") via their inputs field,
	/// OR that have outgoing edges but no incoming edges in the resolved edge list.
	/// Isolated nodes are NOT treated as roots and will not run.
	///
	/// Does NOT filter by `enabled`: a disabled root node still needs to enter the
	/// execution queue, where `exec::run_pipeline` treats it as a "skip (pass-through)"
	/// node — forwarding its input to downstream nodes unchanged, rather than vanishing
	/// from the graph entirely and leaving downstream nodes permanently starved of input
	/// (see the handling of `!node.enabled` in `run_pipeline`'s main loop and its doc comment).
	pub fn root_nodes(&self) -> Vec<&str> {
		let edges = self.resolved_edges();
		let has_incoming: std::collections::HashSet<&str> =
			edges.iter().map(|e| e.to_node_id.as_str()).collect();
		let has_outgoing: std::collections::HashSet<&str> =
			edges.iter().map(|e| e.from_node_id.as_str()).collect();

		self.nodes
			.iter()
			.filter(|n| {
				let connected_to_input = n.inputs.values().any(|r| r.node_id == "0");
				if connected_to_input {
					return true;
				}
				let eid = n.effective_id();
				!has_incoming.contains(eid) && has_outgoing.contains(eid)
			})
			.map(|n| n.effective_id())
			.collect()
	}

	/// 返回从 `node_id` 出发的所有下游边及其目标节点。
	/// 按 `from_port` 升序排列，保证端口 0 的下游先于端口 1 的下游入队，
	/// 使执行顺序与连线顺序一致。
	///
	/// 不按目标节点的 `enabled` 过滤：被禁用的下游节点仍需被 `exec::run_pipeline`
	/// 当作有效的分发目标接收输入（原因同 [`Self::root_nodes`] 的文档说明）——
	/// 否则任何一条分支上出现禁用节点，都会导致该分支自身以及其后所有节点被整个
	/// 从执行队列中排除，而不仅仅是禁用节点自身不运行。
	///
	/// Returns all outgoing edges from `node_id` and their target nodes,
	/// sorted ascending by `from_port` so port-0 successors are queued before port-1,
	/// keeping execution order consistent with wiring order.
	///
	/// Does NOT filter by the target node's `enabled`: a disabled downstream node still
	/// needs to be a valid dispatch target for `exec::run_pipeline` to receive input
	/// (same reasoning as [`Self::root_nodes`]'s doc comment) — otherwise a disabled
	/// node anywhere along a branch would exclude that entire branch (and everything
	/// after it) from the execution queue, not just the disabled node itself.
	pub fn successors(&self, node_id: &str) -> Vec<(PipelineEdge, &PipelineNode)> {
		let mut edges = self.resolved_edges();
		// 按 from_port 升序，保证连线顺序决定下游入队顺序
		// Sort by from_port ascending so wiring order determines downstream queue order
		edges.sort_by_key(|e| e.from_port);
		edges
			.into_iter()
			.filter(|e| e.from_node_id == node_id)
			.filter_map(|e| {
				self.nodes
					.iter()
					.find(|n| n.effective_id() == e.to_node_id)
					.map(|n| (e, n))
			})
			.collect()
	}

	/// 返回所有节点按 DAG 连线顺序（BFS Kahn 算法）排列的 effective_id 列表。
	///
	/// 排序规则完全由连线（`nodes[].inputs`）决定，与节点在 `nodes` 数组中的存储
	/// 顺序无关。具体地：
	/// - 根节点（`inputs` 中有来自 "0" 的连接，或无入边但有出边）按其**被下游
	///   引用的最小输入端口号**升序排列（无下游引用则排末尾）。
	/// - 同一上游节点的多个下游，按下游节点接收该上游的**输入端口号**升序排列。
	///
	/// 孤立节点（无任何入边也无出边）不纳入结果。
	///
	/// 供执行引擎（[`super::exec::run_pipeline`]）和 meta 记录排序
	/// （`service::topological_order`）共用，消除重复实现。
	///
	/// Returns the effective_ids of all nodes in DAG wiring order (BFS Kahn's algorithm).
	///
	/// Ordering is determined entirely by wiring (`nodes[].inputs`), independent of the
	/// node storage order in the `nodes` array. Specifically:
	/// - Root nodes are sorted ascending by the smallest input port number they are
	///   referenced from a downstream node (nodes with no downstream reference go last).
	/// - Multiple successors of the same upstream node are sorted ascending by the
	///   input port number on which they receive that upstream's output.
	///
	/// Isolated nodes (no edges at all) are excluded from the result.
	///
	/// Shared by the execution engine ([`super::exec::run_pipeline`]) and meta record
	/// ordering (`service::topological_order`) to avoid duplicate implementations.
	pub fn topological_order(&self) -> Vec<String> {
		use std::collections::{HashMap, HashSet, VecDeque};

		let edges = self.resolved_edges();

		// 入度表（只计入非根边，即 from_node_id != "0" 且目标在 nodes 中）
		// In-degree map (only non-root edges whose target exists in nodes)
		let mut in_degree: HashMap<String, usize> = HashMap::new();
		// 邻接表：from_node_id -> [(from_port, to_node_id, to_port)]，按 from_port 排序保证连线顺序
		// Adjacency list: from_node_id -> [(from_port, to_node_id, to_port)], sorted by from_port
		let mut adj: HashMap<String, Vec<(usize, String, usize)>> = HashMap::new();

		// 所有有连线的节点先初始化入度为 0
		for node in &self.nodes {
			let eid = node.effective_id().to_string();
			in_degree.entry(eid).or_insert(0);
		}

		for edge in &edges {
			*in_degree.entry(edge.to_node_id.clone()).or_insert(0) += 1;
			adj.entry(edge.from_node_id.clone()).or_default().push((
				edge.from_port,
				edge.to_node_id.clone(),
				edge.to_port,
			));
		}

		// 每个节点的邻接表按 from_port 升序排列（保证同一上游多个下游按连线端口顺序入队）
		// Sort each adjacency list by from_port ascending
		for succs in adj.values_mut() {
			succs.sort_by_key(|(fp, _, _)| *fp);
		}

		// 收集根节点：inputs 里有来自 "0" 的连接，或者入度为 0 但有出边
		// Collect root nodes: connected to input node "0", or in-degree 0 with outgoing edges
		let has_outgoing: HashSet<&str> = edges.iter().map(|e| e.from_node_id.as_str()).collect();
		let mut roots: Vec<String> = self
			.nodes
			.iter()
			.filter(|n| {
				let connected_to_input = n.inputs.values().any(|r| r.node_id == "0");
				let eid = n.effective_id();
				let deg = in_degree.get(eid).copied().unwrap_or(0);
				connected_to_input || (deg == 0 && has_outgoing.contains(eid))
			})
			.map(|n| n.effective_id().to_string())
			.collect();

		// 根节点排序：按"被下游以最小输入端口号引用"升序，使连线顺序决定根节点顺序
		// Sort root nodes by the minimum to_port that references them from a downstream node
		let root_min_port: HashMap<String, usize> = {
			let mut m: HashMap<String, usize> = HashMap::new();
			for node in &self.nodes {
				for input_ref in node.inputs.values() {
					// 找到根节点上游是 "0" 的那一步：此处我们需要的是根节点自身被下游
					// 连接时的端口，但根节点没有下游定义它"应该在第几位"——
					// 实际上用根节点自身 inputs 里来自 "0" 的 port 作为排序键：
					// 上游为 "0" 表示它直接连接录制输入，port 即该根节点接收录制输入的端口号
					if input_ref.node_id == "0" {
						let eid = node.effective_id().to_string();
						let e = m.entry(eid).or_insert(usize::MAX);
						if input_ref.port < *e {
							*e = input_ref.port;
						}
					}
				}
			}
			m
		};
		roots.sort_by_key(|id| root_min_port.get(id).copied().unwrap_or(usize::MAX));

		// BFS Kahn 算法
		let mut queue: VecDeque<String> = roots.into_iter().collect();
		let mut visited: HashSet<String> = HashSet::new();
		let mut ordered: Vec<String> = Vec::new();

		while let Some(id) = queue.pop_front() {
			if visited.contains(&id) {
				continue;
			}
			visited.insert(id.clone());
			ordered.push(id.clone());

			if let Some(succs) = adj.get(&id) {
				for (_fp, succ_id, _tp) in succs {
					let deg = in_degree.entry(succ_id.clone()).or_insert(0);
					if *deg > 0 {
						*deg -= 1;
					}
					if *deg == 0 && !visited.contains(succ_id) {
						queue.push_back(succ_id.clone());
					}
				}
			}
		}

		ordered
	}
}
