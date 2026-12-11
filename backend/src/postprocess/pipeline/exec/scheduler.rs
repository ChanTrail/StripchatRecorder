//! DAG 拓扑调度与后继节点分发 / DAG Topological Scheduling and Successor Dispatch
//!
//! 本模块是执行引擎的调度层：[`run_pipeline`] 以拓扑顺序驱动整个 DAG——
//! 根节点按连线顺序入队，节点执行成功（或被禁用/跳过而透传）后由
//! [`dispatch_to_successors`] 沿边把输出分发给下游输入槽位，下游必需输入
//! 端口凑齐即入队。单节点的子进程执行细节见 [`super::node`]。
//!
//! This module is the scheduling layer of the execution engine: [`run_pipeline`]
//! drives the whole DAG in topological order — root nodes are enqueued in wiring
//! order, and after a node succeeds (or passes through as disabled/skipped)
//! [`dispatch_to_successors`] forwards its outputs along edges into downstream
//! input slots; a downstream node is enqueued once all its required input ports
//! are filled. See [`super::node`] for single-node subprocess execution details.

use super::super::model::{ModuleInfo, NodeResult, PipelineConfig};
use super::RecordingContext;
use super::node::run_node;
use crate::recording::meta::PpExecCode;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// 执行整个 DAG 流水线，支持分叉。
/// Execute the full DAG pipeline with fork support.
///
/// `skip_nodes`：本次不需要重新执行的节点集合（上次已成功且配置未变）。
/// 这些节点的上游输出已通过 `pre_collected` 预填给了它们的下游；执行引擎
/// 遇到 skip 节点时直接透传输入（与 disabled 节点的处理方式相同），保证
/// 整条链路的边关系不被截断。
///
/// `skip_nodes`: set of nodes that don't need to re-run (succeeded previously with
/// unchanged config). Their upstream outputs are pre-filled into their downstreams via
/// `pre_collected`; the execution engine passes input through skip nodes unchanged
/// (same as disabled nodes), keeping the full edge chain intact.
///
/// Params：
/// - `initial_inputs` (`&[PathBuf]`)：根节点的初始输入路径列表 / Initial input paths for root nodes
/// - `pipeline` (`&PipelineConfig`)：DAG 配置（节点、边、连线拓扑）/ DAG config (nodes, edges, wiring topology)
/// - `modules` (`&[ModuleInfo]`)：已发现的模块描述列表 / Discovered module descriptions
/// - `recording_ctx` (`&RecordingContext`)：录制上下文（传给模块的 recording 字段）/
///   Recording context (passed to modules as the recording field)
/// - `cancel` (`Option<Arc<AtomicBool>>`)：取消标志 / Cancellation flag
/// - `max_tmp_dir_gb` (`f64`)：临时目录容量上限（GB）/ Temp-dir capacity cap in GB
/// - `pre_collected` (`HashMap<String, Vec<(usize, PathBuf)>>`)：预填的下游输入槽位
///   （节点 effective_id -> (端口, 路径) 列表）/ Pre-filled downstream input slots
///   (node effective_id -> list of (port, path))
/// - `skip_nodes` (`&std::collections::HashSet<String>`)：本次跳过执行的节点集合 /
///   Nodes skipped in this run
/// - `on_node_start` (`&dyn Fn(&str, &str, &[PathBuf])`)：节点开始回调
///   (effective_id, module_id, inputs) / Node-start callback (effective_id, module_id, inputs)
/// - `on_node_done` (`&dyn Fn(NodeResult)`)：节点完成回调 / Node-completion callback
/// - `on_progress` (`&dyn Fn(&str, u32, u32, &str)`)：进度回调
///   (effective_id, done, total, status) / Progress callback (effective_id, done, total, status)
/// - `on_log` (`&dyn Fn(&str, &str, &str)`)：日志回调 (module_id, stream, line) /
///   Log callback (module_id, stream, line)
#[allow(clippy::too_many_arguments)]
pub fn run_pipeline(
	initial_inputs: &[PathBuf],
	pipeline: &PipelineConfig,
	modules: &[ModuleInfo],
	recording_ctx: &RecordingContext,
	cancel: Option<Arc<AtomicBool>>,
	max_tmp_dir_gb: f64,
	pre_collected: HashMap<String, Vec<(usize, PathBuf)>>,
	skip_nodes: &std::collections::HashSet<String>,
	on_node_start: &dyn Fn(&str, &str, &[PathBuf]), // (effective_id, module_id, inputs)
	on_node_done: &dyn Fn(NodeResult),
	on_progress: &dyn Fn(&str, u32, u32, &str), // (effective_id, done, total, status)
	on_log: &dyn Fn(&str, &str, &str),          // (module_id, stream, line)
) -> Vec<NodeResult> {
	// 队列键统一使用 effective_id / Queue key is always effective_id
	let mut collected: HashMap<String, Vec<(usize, PathBuf)>> = pre_collected;
	let mut all_results: Vec<NodeResult> = Vec::new();
	let mut queue: std::collections::VecDeque<(String, Vec<PathBuf>)> =
		std::collections::VecDeque::new();
	let mut enqueued: std::collections::HashSet<String> = std::collections::HashSet::new();

	// 初始化根节点，按连线拓扑顺序（topological_order 的前段即为根节点）入队，
	// 保证执行顺序由连线决定，而不是 pipeline.nodes 数组的存储顺序。
	//
	// Initialize root nodes in wiring-defined topological order (the leading portion
	// of topological_order() is the root nodes), so execution order is determined by
	// wiring rather than the node storage order in pipeline.nodes.
	let topo_roots: Vec<String> = pipeline
		.topological_order()
		.into_iter()
		.filter(|id| pipeline.root_nodes().contains(&id.as_str()))
		.collect();
	for root_id in &topo_roots {
		if !enqueued.contains(root_id.as_str()) {
			enqueued.insert(root_id.clone());
			queue.push_back((root_id.clone(), initial_inputs.to_vec()));
		}
	}

	// 检查 pre_collected 中已有足够输入的非根节点，按拓扑顺序遍历以保持连线顺序。
	// 不按 enabled 过滤（原因同 root_nodes/successors 的文档说明）——禁用节点
	// 同样需要进入队列以便被当作"跳过（透传）"节点处理，继续驱动 DAG。
	//
	// Enqueue non-root nodes with sufficient pre-filled inputs, iterating in
	// topological order to preserve wiring order.
	// Not filtered by enabled (same reasoning as root_nodes/successors's doc comments) —
	// a disabled node still needs to enter the queue so it can be handled as a
	// "skip (pass-through)" node, keeping the DAG moving.
	let topo_all = pipeline.topological_order();
	for topo_id in &topo_all {
		if enqueued.contains(topo_id.as_str()) {
			continue;
		}
		let node = match pipeline
			.nodes
			.iter()
			.find(|n| n.effective_id() == topo_id.as_str())
		{
			Some(n) => n,
			None => continue,
		};
		let eid = node.effective_id();
		let slot = match collected.get(eid) {
			Some(s) => s,
			None => continue,
		};
		let target_module = modules.iter().find(|m| m.id == node.module_id);
		let required_inputs = target_module.map(|m| m.input_types.len()).unwrap_or(1);
		let distinct_ports: std::collections::HashSet<usize> =
			slot.iter().map(|(p, _)| *p).collect();
		if distinct_ports.len() >= required_inputs {
			enqueued.insert(eid.to_string());
			let mut sorted = slot.clone();
			sorted.sort_by_key(|(p, _)| *p);
			let node_inputs: Vec<PathBuf> = sorted.into_iter().map(|(_, p)| p).collect();
			queue.push_back((eid.to_string(), node_inputs));
		}
	}

	while let Some((eid, inputs)) = queue.pop_front() {
		if cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed)) {
			break;
		}

		let node = match pipeline.nodes.iter().find(|n| n.effective_id() == eid) {
			Some(n) => n,
			None => continue,
		};

		// 节点在跳过集合中（上次已成功且配置未变，本次不重新执行）：
		// 与 disabled 节点的处理方式完全一致——透传输入给下游，不记录执行结果。
		// pre_collected 已经把该节点上次的输出预填给了它的下游，所以下游节点
		// 通常会在队列初始化阶段（pre_collected 扫描）就已入队，不依赖这里的透传。
		// 但若下游是本次新增的节点（尚未在 pre_collected 里），仍需透传驱动。
		//
		// Node is in the skip set (succeeded previously with unchanged config, no re-run):
		// handled identically to a disabled node — pass input through to successors,
		// no execution record. pre_collected already pre-filled this node's previous
		// output into its downstreams, so they're typically already queued from the
		// pre_collected scan. However, if a downstream is newly added (not yet in
		// pre_collected), the pass-through here still drives it.
		if skip_nodes.contains(&eid) {
			tracing::debug!("{}", crate::tl!("postprocess.nodeSkipped", id = eid));
			dispatch_to_successors(
				pipeline,
				modules,
				&eid,
				&inputs,
				&mut collected,
				&mut enqueued,
				&mut queue,
			);
			continue;
		}

		// 节点被禁用：本节点不执行任何实际处理，但必须原样把输入透传给下游，
		// 而不是 `continue` 直接从队列中消失——`continue` 会导致该节点的所有
		// 下游（包括分支中该节点之后的全部节点）永远收不到输入，表现为"某条
		// 分支完全不执行"或"流水线在此处莫名中断"。这里把 `inputs` 直接作为
		// `outputs`（视为直通），交由下面与正常节点完全相同的"分发给后继节点"
		// 逻辑处理——跳过节点因此和其他任何成功节点一样能继续驱动 DAG 前进。
		//
		// 不调用 on_node_start/on_node_done，也不写入 all_results：禁用节点
		// 本来就不该出现在 meta.pp_execution 或前端的执行情况列表中——这与
		// 流水线跑完后 meta 的最终形态一致（`postprocess_cmd::merge_with_prev_results`
		// 只遍历 `pipeline.nodes.iter().filter(|n| n.enabled)`，被禁用的节点从来
		// 不会出现在最终写回的 pp_execution 里）。此前的实现调用了这两个回调，
		// 导致运行期间通过 SSE 推送的实时快照（meta 尚未被最终清理前的中间状态）
		// 会短暂包含被禁用节点的记录，页面上出现"跳过的模块也显示在执行情况
		// 列表里"，直到手动刷新页面读取到已清理的最终 meta 才恢复正常。
		//
		// 注：直通按位置一一对应（第 i 个输入 = 第 i 个输出）。对绝大多数
		// 输入端口数=输出端口数的常规模块（1→1 的线性节点）这是唯一合理的
		// 映射；对输入/输出端口数不一致的节点（如内置 unpack：1 输入、2 输出）
		// 禁用后无法产生它本该拆分出的第二个端口，属于该类节点被禁用时固有的
		// 语义空白，不在本次修复范围内。
		//
		// Node is disabled: it performs no actual processing, but its input must still
		// be forwarded downstream unchanged rather than `continue`-ing straight out of
		// the queue — `continue` would starve every downstream node (including the rest
		// of that branch) of input forever, manifesting as "an entire branch never runs"
		// or "the pipeline mysteriously stops here". `inputs` is used directly as
		// `outputs` (treated as pass-through), and handed to the exact same "dispatch to
		// successors" logic used for normal nodes below — so a skipped node keeps
		// driving the DAG forward just like any other successful one.
		//
		// on_node_start/on_node_done are NOT called, and nothing is pushed to
		// all_results: a disabled node shouldn't appear in meta.pp_execution or the
		// frontend's execution list at all — matching the final shape of meta once the
		// pipeline finishes (`postprocess_cmd::merge_with_prev_results` only iterates
		// `pipeline.nodes.iter().filter(|n| n.enabled)`, so a disabled node never ends up
		// in the pp_execution written back at the end). The previous implementation
		// called both callbacks, so the live SSE snapshot pushed during the run (meta's
		// intermediate state before final cleanup) would briefly include the disabled
		// node's record — showing "skipped modules also appear in the execution list" on
		// screen, only fixed after a manual page refresh (which reads the
		// already-cleaned-up final meta).
		//
		// Note: pass-through is positional (i-th input = i-th output). This is the only
		// sensible mapping for the vast majority of regular modules where input port
		// count equals output port count (linear 1-in-1-out nodes); for nodes whose
		// input/output port counts differ (e.g. the built-in unpack: 1 input, 2 outputs),
		// disabling it can't produce the second port it would normally split out — an
		// inherent semantic gap for that class of node when disabled, out of scope here.
		if !node.enabled {
			tracing::debug!(
				"{}",
				crate::tl!("postprocess.nodeDisabled", id = eid, count = inputs.len())
			);
			dispatch_to_successors(
				pipeline,
				modules,
				&eid,
				&inputs,
				&mut collected,
				&mut enqueued,
				&mut queue,
			);
			continue;
		}

		let module = match modules.iter().find(|m| m.id == node.module_id) {
			Some(m) => m,
			None => {
				let result = NodeResult {
					effective_id: eid.clone(),
					module_id: node.module_id.clone(),
					code: PpExecCode::Error,
					message: format!("模块 '{}' 不存在，请检查 modules/ 目录", node.module_id),
					outputs: vec![],
					inputs: inputs.clone(),
				};
				on_node_done(result.clone());
				all_results.push(result);
				continue;
			}
		};

		on_node_start(&eid, &node.module_id, &inputs);

		let result = if node
			.module_id
			.starts_with(crate::postprocess::builtin_nodes::BUILTIN_PREFIX)
		{
			// 内置节点：由后端直接处理 / Built-in node: handled directly by backend
			match node.module_id.as_str() {
				crate::postprocess::builtin_nodes::ID_UNPACK => {
					crate::postprocess::builtin_nodes::run_unpack(&eid, &inputs)
				}
				other => NodeResult {
					effective_id: eid.clone(),
					module_id: other.to_string(),
					code: PpExecCode::Error,
					message: format!("unknown built-in node: {}", other),
					outputs: vec![],
					inputs: inputs.clone(),
				},
			}
		} else {
			run_node(
				module,
				node,
				&eid,
				&inputs,
				recording_ctx,
				cancel.clone(),
				max_tmp_dir_gb,
				&|done, total| on_progress(&eid, done, total, ""),
				&|status| on_progress(&eid, 0, 0, status),
				&|stream, line| on_log(&node.module_id, stream, line),
			)
		};

		let outputs = result.outputs.clone();
		let is_ok = result.is_success();
		let is_terminal = result.is_terminal();

		on_node_done(result.clone());
		all_results.push(result);

		if is_terminal || !is_ok {
			continue;
		}

		dispatch_to_successors(
			pipeline,
			modules,
			&eid,
			&outputs,
			&mut collected,
			&mut enqueued,
			&mut queue,
		);
	}

	all_results
}

/// 将某节点（无论是正常成功执行、还是被禁用而透传）的输出，沿 DAG 边分发给
/// 所有下游节点：把输出路径写入对应下游节点在 `collected` 中的输入槽位，
/// 一旦某下游节点的所有必需输入端口都已凑齐（`distinct_ports.len() >= required_inputs`），
/// 且尚未入队，就将其加入执行队列。
///
/// 不对下游节点的 `enabled` 做任何判断——分发的职责只是"数据是否送达"，
/// 送达之后如何处理（正常执行 or 视为跳过并继续透传）由主循环在 dequeue
/// 该节点时统一决定，此函数不重复该逻辑。
///
/// 由主循环中两处调用：①正常节点执行成功后 ②节点被禁用而透传时。两者对
/// 后继节点的处理方式完全一致，因此提取为共享函数，避免逻辑分叉导致的
/// 不一致（历史上"仅第一条分支执行"的 bug 之一正是因为禁用节点的分支
/// 未走到这段分发逻辑）。
///
/// Dispatch a node's output (whether from normal successful execution, or a disabled
/// node's pass-through) along DAG edges to all downstream nodes: writes the output path
/// into each downstream node's input slot in `collected`, and once a downstream node's
/// required input ports are all filled (`distinct_ports.len() >= required_inputs`) and
/// it isn't already queued, enqueues it for execution.
///
/// Does not check the downstream node's `enabled` at all — dispatch's only
/// responsibility is "did the data arrive"; what happens once it arrives (execute
/// normally, or be treated as skipped-and-pass-through) is decided uniformly by the
/// main loop when that node is dequeued, and this function doesn't duplicate that logic.
///
/// Called from two places in the main loop: ① after a normal node executes
/// successfully, ② when a disabled node passes through. Both need identical handling of
/// successors, so this is extracted into a shared function to avoid the kind of logic
/// fork that caused inconsistency — one of the historical "only the first branch runs"
/// bugs was exactly this: a disabled node's branch never reached this dispatch logic.
///
/// Params：
/// - `pipeline` (`&PipelineConfig`)：DAG 配置（用于查找后继边与节点）/ DAG config (for successor edges and nodes)
/// - `modules` (`&[ModuleInfo]`)：已发现的模块描述列表（用于确定下游必需输入端口数）/
///   Discovered module descriptions (for the downstream required input-port count)
/// - `from_eid` (`&str`)：产出输出的节点 effective_id / effective_id of the node that produced the outputs
/// - `outputs` (`&[PathBuf]`)：待分发的输出路径列表（按输出端口索引）/ Output paths to dispatch (indexed by output port)
/// - `collected` (`&mut HashMap<String, Vec<(usize, PathBuf)>>`)：各下游节点的输入槽位累积表 /
///   Per-downstream input-slot accumulation table
/// - `enqueued` (`&mut std::collections::HashSet<String>`)：已入队节点集合（防止重复入队）/
///   Set of already-enqueued nodes (prevents duplicate enqueueing)
/// - `queue` (`&mut std::collections::VecDeque<(String, Vec<PathBuf>)>`)：执行队列 /
///   Execution queue
#[allow(clippy::too_many_arguments)]
fn dispatch_to_successors(
	pipeline: &PipelineConfig,
	modules: &[ModuleInfo],
	from_eid: &str,
	outputs: &[PathBuf],
	collected: &mut HashMap<String, Vec<(usize, PathBuf)>>,
	enqueued: &mut std::collections::HashSet<String>,
	queue: &mut std::collections::VecDeque<(String, Vec<PathBuf>)>,
) {
	for (edge, _succ_node) in pipeline.successors(from_eid) {
		let output_for_port = outputs.get(edge.from_port).cloned();
		let path = match output_for_port {
			Some(p) => p,
			None => {
				tracing::warn!(
					"{}",
					crate::tl!(
						"postprocess.portNotAvailable",
						from = from_eid,
						port = edge.from_port,
						to = edge.to_node_id
					)
				);
				continue;
			}
		};

		let slot = collected.entry(edge.to_node_id.clone()).or_default();
		slot.push((edge.to_port, path));

		let target_node = match pipeline
			.nodes
			.iter()
			.find(|n| n.effective_id() == edge.to_node_id)
		{
			Some(n) => n,
			None => continue,
		};
		let target_module = modules.iter().find(|m| m.id == target_node.module_id);
		let required_inputs = target_module.map(|m| m.input_types.len()).unwrap_or(1);
		let distinct_ports: std::collections::HashSet<usize> =
			slot.iter().map(|(p, _)| *p).collect();

		if distinct_ports.len() >= required_inputs && !enqueued.contains(&edge.to_node_id) {
			enqueued.insert(edge.to_node_id.clone());
			let mut sorted = slot.clone();
			sorted.sort_by_key(|(p, _)| *p);
			let node_inputs: Vec<PathBuf> = sorted.into_iter().map(|(_, p)| p).collect();
			queue.push_back((edge.to_node_id.clone(), node_inputs));
		}
	}
}
