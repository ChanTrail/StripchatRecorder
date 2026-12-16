//! 后处理流水线执行编排：预取许可接收、最新流水线回读、脏节点计算、DAG 执行与进度回调。
//! 并发许可不再由本模块阻塞获取——由唯一派发器（`service::dispatch`）非阻塞预取后随工作项移交。
//! Post-processing pipeline execution orchestration: pre-acquired permit handover,
//! latest-pipeline re-read, dirty-node computation, DAG execution and progress callbacks.
//! The concurrency permit is no longer acquired blocking here — the single dispatcher
//! (`service::dispatch`) acquires it non-blockingly and hands it over with the work item.
//!
//! 节点开始/完成/进度回调中的 meta 快照推送辅助见 [`super::progress`]；
//! 流水线跑完后的结果合并与收尾见 [`super::finalize`]；
//! 增量执行辅助（脏节点计算、预填输入、历史结果合并）见 [`super::incremental`]。
//!
//! For the meta snapshot push helper used by the node start/done/progress
//! callbacks see [`super::progress`]; for post-pipeline result merging and
//! finalization see [`super::finalize`]; for incremental-execution helpers
//! (dirty-node computation, pre-filled inputs, merging with previous results)
//! see [`super::incremental`].

use crate::config::app_state::AppState;
use crate::core::emitter::{Emitter, EmitterExt};
use crate::postprocess::pipeline::{
	NodeResult, PipelineConfig, RecordingContext, discover_modules, run_pipeline,
};
use crate::recording::meta::{PpExecResult, PpExecutionEntry, PpNodeProgress};
use std::sync::Arc;

// 流水线收尾（结果合并、pp_execution 重建、探测补写、完成事件与通知）见 `service::finalize`
// Pipeline finalization (result merging, pp_execution rebuild, probe backfill,
// done event and notifications) lives in `service::finalize`
use super::finalize::finalize_run;
// 增量执行辅助（脏节点计算、预填输入、历史结果合并）见 `service::incremental`
// Incremental-execution helpers (dirty-node computation, pre-filled inputs,
// merging with previous results) live in `service::incremental`
use super::incremental::{
	build_effective_pipeline, build_pre_collected, compute_dirty_nodes, group_paths_by_bundle,
	node_config_fingerprint,
};
// meta 快照 SSE 推送辅助见 `service::progress`
// The meta snapshot SSE push helper lives in `service::progress`
use super::progress::emit_meta_update;

// ─── 核心实现 / Core Implementation ──────────────────────────────────────────

/// 后处理流水线执行的核心实现（同步，由派发器派生的阻塞线程调用）。
///
/// 流程：
/// 1. 复查取消标志（派发决策到执行启动之间的微小窗口内可能被取消）
/// 2. 从 meta 中读取上次 pp_execution，跳过已成功的节点
/// 3. 执行 DAG 流水线，每个节点开始/完成时分步写入 meta 并推送事件
/// 4. 全部完成后写入最终状态
///
/// Core implementation of post-processing pipeline execution (synchronous, called on a
/// blocking thread spawned by the dispatcher).
///
/// Params：
/// - `initial_path` (`&Path`)：流水线初始输入路径 / Pipeline initial input path
/// - `video_path` (`&Path`)：关联视频文件路径（meta 定位用）/ Associated video path (for meta resolution)
/// - `pipeline` (`&PipelineConfig`)：入队时的流水线快照（仅作回退）/ Enqueue-time pipeline snapshot (fallback only)
/// - `emitter` (`&Arc<dyn Emitter>`)：事件发射器 / Event emitter
/// - `recording_key` (`&str`)：录制身份键（claim 时使用的 meta 路径）/ Recording identity key (meta path used for the claim)
/// - `state` (`&Arc<AppState>`)：全局状态 / Global state
/// - `permit` (`SyncPermit`)：派发器预取的并发许可，本函数帧持有至收尾完成后释放 /
///   Concurrency permit pre-acquired by the dispatcher; held by this frame until finalization completes
#[allow(clippy::too_many_arguments)]
pub fn run_postprocess_inner(
	initial_path: &std::path::Path,
	video_path: &std::path::Path,
	pipeline: &PipelineConfig,
	emitter: &Arc<dyn Emitter>,
	recording_key: &str,
	state: &Arc<AppState>,
	permit: crate::postprocess::queue::SyncPermit,
) {
	let path_str = video_path.to_string_lossy().to_string();

	// 取消标志在入队时已创建（enqueue 保证存在），这里直接取用
	// The cancel flag was created at enqueue time (guaranteed by enqueue); fetch it here
	let cancel_flag = state.pp_queue.make_cancel_flag(&path_str);

	// 复查是否在派发决策到执行启动之间的微小窗口内被取消
	// Re-check whether cancellation landed in the tiny window between the dispatch
	// decision and this execution thread actually starting
	if state.pp_queue.is_cancelled(&path_str) {
		// 写回 pp_error，避免 meta 卡在 pp_waiting 被扫描逻辑当作陈旧任务反复重新触发
		// Persist pp_error so meta doesn't stay stuck at pp_waiting and get endlessly
		// re-triggered by scan logic as a "stale" task
		crate::recording::meta::set_status(video_path, "pp_error");
		state.pp_queue.clear_cancel_flag(&path_str);
		state.pp_queue.remove(&path_str);
		return;
	}
	// 许可由派发器预取并随工作项移交，持有至 finalize_run 返回后随本帧退出释放
	// The permit is pre-acquired by the dispatcher and handed over with the work item;
	// it is released when this frame exits after finalize_run returns
	let _pp_permit = permit;

	// 排队等待期间用户可能已更新流水线，执行启动时重新读取最新配置，
	// 确保本次执行使用的是当前最新的流水线，而不是入队时的快照。
	// 如果 state 里的流水线为空（nodes 全为空），保守地回退到传入参数。
	//
	// The user may have updated the pipeline while this task was waiting in the queue.
	// Re-read the current pipeline at execution start so this run uses the latest
	// configuration rather than the snapshot captured at enqueue time.
	// Fall back to the passed-in parameter when state's pipeline has no nodes.
	let refreshed_pipeline: PipelineConfig;
	let pipeline: &PipelineConfig = {
		let from_state = state.get_pipeline();
		if from_state.nodes.is_empty() {
			pipeline
		} else {
			refreshed_pipeline = from_state;
			&refreshed_pipeline
		}
	};

	let modules = discover_modules();

	// 从 meta 读取上次的 pp_execution，用于重新后处理时跳过已成功且配置未变的节点
	// Read previous pp_execution from meta to skip succeeded nodes whose config is unchanged
	let meta_snapshot = crate::recording::meta::read_meta(video_path);
	let prev_execution: Vec<PpExecutionEntry> = meta_snapshot
		.as_ref()
		.and_then(|m| m.pp_execution.clone())
		.unwrap_or_default();

	// 计算本次需要（重新）执行的节点集合：上次未成功、配置（模块/参数/连线）已变更、
	// 或下游依赖了已变更节点的，都视为"脏"节点，必须重新执行。
	// 手动触发和启动/定时扫描触发都调用本函数，因此两条路径共享同一套判断逻辑。
	//
	// Compute the set of nodes that must (re-)run this time: nodes that didn't succeed
	// last time, whose config (module/params/wiring) changed, or that depend downstream
	// on a changed node, are all "dirty" and must be re-executed. Both manual triggers
	// and startup/scheduled re-triggers call this function, so they share this same logic.
	let dirty_nodes = compute_dirty_nodes(pipeline, &prev_execution);

	// 构建本次不需要重新执行的节点集合：在完整流水线里、已启用、不在 dirty_nodes 中。
	// 这些节点的上次输出已通过 pre_collected 预填给了下游，执行引擎遇到它们时做透传。
	// 同时用 effective_pipeline（只含 dirty 节点）做模块存在性预检和计算进度总数。
	//
	// Build the set of nodes to skip this run: enabled nodes in the full pipeline that
	// are not in dirty_nodes. Their previous outputs are pre-filled via pre_collected;
	// the execution engine will pass-through when it encounters them.
	// effective_pipeline (dirty nodes only) is used solely for module existence pre-check
	// and total-count calculation.
	let skip_nodes: std::collections::HashSet<String> = pipeline
		.nodes
		.iter()
		.filter(|n| n.enabled && !dirty_nodes.contains(n.effective_id()))
		.map(|n| n.effective_id().to_string())
		.collect();
	let effective_pipeline = build_effective_pipeline(pipeline, &dirty_nodes);

	// 预检：确认所有启用节点的模块都存在 / Pre-check: verify all enabled nodes have modules
	let missing: Vec<&str> = effective_pipeline
		.nodes
		.iter()
		.filter(|n| n.enabled)
		.filter(|n| !modules.iter().any(|m| m.id == n.module_id))
		.map(|n| n.module_id.as_str())
		.collect();

	if !missing.is_empty() {
		let msg = format!(
			"后处理模块缺失：{}，请检查 modules/ 目录",
			missing.join(", ")
		);
		// 必须先写回 meta 的 pp_error 状态，再清理内存队列记录；
		// 否则 meta 会永久卡在 pp_waiting，重启扫描时被反复重新触发。
		// Must persist pp_error status to meta before clearing the in-memory queue record;
		// otherwise meta stays stuck at pp_waiting and gets endlessly re-triggered on restart scans.
		crate::recording::meta::set_status(video_path, "pp_error");
		state.pp_queue.finish(&path_str, false);
		emitter.emit(
			"postprocess-done",
			&serde_json::json!({ "path": path_str, "success": false, "message": msg }),
		);
		return;
	}

	let total = effective_pipeline
		.nodes
		.iter()
		.filter(|n| n.enabled)
		.count();
	state.pp_queue.start(&path_str, total);

	emitter.emit(
		"postprocess-started",
		&serde_json::json!({ "path": path_str }),
	);
	crate::recording::meta::set_status(video_path, "pp_running");

	// 构建录制上下文（供模块参考）/ Build recording context for modules
	let username = video_path
		.parent()
		.and_then(|p| p.file_name())
		.and_then(|n| n.to_str())
		.unwrap_or("")
		.to_string();
	let recording_ctx = RecordingContext {
		video_path: video_path.to_string_lossy().to_string(),
		started_at: meta_snapshot
			.as_ref()
			.map(|m| m.started_at.clone())
			.unwrap_or_default(),
		username,
	};

	let max_tmp_dir_gb = state.get_settings().max_tmp_dir_gb;

	// 执行 DAG，节点开始/完成时分步写入 meta
	// Execute DAG; write pp_execution entry incrementally on node start/done
	let state_ref = Arc::clone(state);
	let emitter_ref = Arc::clone(emitter);
	// path_str_ref 用于 SSE 事件的 path 字段，初始值为 video_path，
	// segment_merge 成功后会更新为新生成的视频文件路径
	// path_str_ref for SSE event path field, initial value is video_path,
	// updated to newly generated video file path after segment_merge succeeds
	let path_str_ref = std::sync::Mutex::new(path_str.clone());
	let video_path_buf = video_path.to_path_buf();

	let node_done_count = std::sync::Mutex::new(0usize);
	// 当前正在执行的节点信息，由 on_node_start 写入，on_progress 直接读取，避免重复 read_meta
	// Current executing node info, written by on_node_start and read directly by on_progress
	// to avoid repeated read_meta calls during high-frequency progress reporting
	let current_node_module_id = std::sync::Mutex::new(String::new());
	let current_node_id = std::sync::Mutex::new(String::new());

	// 进度写节流状态：模块 PROGRESS 行频率可达每秒数千条（PROGRESS_SCALE=10000，
	// 大文件流式复制时按字节折算），若每条都执行"meta 读 + 原子写 + 全量快照 SSE"，
	// 单个合并任务就能制造磁盘 IO 与事件风暴，多任务并发时整个系统（含 Web UI 后端）
	// 都会变得迟缓。节流后中间帧被丢弃，最终进度由 on_node_done 保证写入，不影响正确性。
	// Progress-write throttle state: module PROGRESS lines can arrive at thousands per
	// second (PROGRESS_SCALE=10000, scaled by bytes during fast stream copies); running
	// "meta read + atomic write + full-snapshot SSE" for every one of them lets a single
	// merge task create a disk-IO and event storm, and with concurrent tasks the whole
	// system (including the web UI backend) grinds down. Throttled intermediate frames
	// are dropped; the final progress is guaranteed by on_node_done, so correctness is unaffected.
	let last_progress_write = std::sync::Mutex::new(None::<std::time::Instant>);

	// 构建预填输入槽：将已成功且未变更节点的 outputs 沿边传递给下游，确保新增/受影响的
	// 节点能收到正确输入
	// Build pre-filled collected slots: propagate unchanged succeeded nodes' outputs to
	// downstream nodes so newly added/affected nodes can receive the correct inputs
	let pre_collected = build_pre_collected(pipeline, &prev_execution, &dirty_nodes);

	let results = run_pipeline(
		&[initial_path.to_path_buf()],
		pipeline,
		&modules,
		&recording_ctx,
		Some(cancel_flag),
		max_tmp_dir_gb,
		pre_collected,
		&skip_nodes,
		// on_node_start：追加 pp_execution 条目（result=null），写入初始 pp_progress，推送 meta 快照
		// on_node_start: append pp_execution entry (result=null), write initial pp_progress, push meta snapshot
		&|effective_id, module_id, inputs| {
			let now = chrono::Local::now().to_rfc3339();
			// 在 pipeline.nodes 中查找节点时使用 effective_id() 匹配
			// Find node in pipeline.nodes using effective_id()
			let fingerprint = pipeline
				.nodes
				.iter()
				.find(|n| n.effective_id() == effective_id)
				.map(node_config_fingerprint)
				.unwrap_or_default();
			// effective_id 对应 module_id（普通节点）或 node_id（可复用内置节点）
			// effective_id corresponds to module_id (regular) or node_id (reusable built-in)
			let is_reusable_builtin = module_id
				.starts_with(crate::postprocess::builtin_nodes::BUILTIN_PREFIX)
				&& effective_id != module_id;
			let entry = PpExecutionEntry {
				module_id: module_id.to_string(),
				node_id: if is_reusable_builtin {
					Some(effective_id.to_string())
				} else {
					None
				},
				started_at: now,
				finished_at: None,
				result: None,
				inputs: group_paths_by_bundle(inputs),
				outputs: Vec::new(),
				config_fingerprint: fingerprint,
			};
			crate::recording::meta::pp_execution_start(&video_path_buf, entry);

			*current_node_module_id.lock().unwrap() = module_id.to_string();
			*current_node_id.lock().unwrap() = effective_id.to_string();
			// 新节点开始：重置节流，让该节点的首帧进度立即写入/推送
			// New node start: reset the throttle so this node's first progress frame
			// is written/pushed immediately
			*last_progress_write.lock().unwrap() = None;

			crate::recording::meta::set_pp_progress(
				&video_path_buf,
				PpNodeProgress {
					module_id: module_id.to_string(),
					node_id: if is_reusable_builtin {
						Some(effective_id.to_string())
					} else {
						None
					},
					mod_done: 0,
				},
			);
			emit_meta_update(
				&video_path_buf,
				&emitter_ref,
				&path_str_ref.lock().unwrap(),
				None,
			);
		},
		// on_node_done：完成 pp_execution 条目，清空 pp_progress，更新整体进度，推送 meta 快照
		// on_node_done: finish pp_execution entry, clear pp_progress, update overall progress, push meta snapshot
		&|result: NodeResult| {
			let now = chrono::Local::now().to_rfc3339();
			let pp_result = PpExecResult {
				code: result.code.clone(),
				message: if result.message.is_empty() {
					None
				} else {
					Some(result.message.clone())
				},
			};
			let outputs = group_paths_by_bundle(&result.outputs);
			crate::recording::meta::pp_execution_finish(
				&video_path_buf,
				&result.effective_id,
				now,
				pp_result,
				outputs,
			);

			// segment_merge 成功后更新 meta.video_path，切换 SSE path。
			//
			// 视频时长/分辨率的探测和写入不在此处进行——原因见 run_postprocess_inner
			// 末尾 backfill_video_probe_fields 调用点的说明：本次 segment_merge 若因"已成功
			// 且配置未变"被跳过（见 compute_dirty_nodes/build_effective_pipeline），
			// on_node_done 根本不会为它触发，写在这里会导致老录制的 meta 永远补不上
			// 这两个字段。
			//
			// After segment_merge succeeds, update meta.video_path and switch the SSE path.
			//
			// Video duration/resolution probing and writing does NOT happen here — see the
			// comment at the backfill_video_probe_fields call site near the end of
			// run_postprocess_inner for why: if this run's segment_merge was skipped because it
			// "already succeeded with unchanged config" (see compute_dirty_nodes/
			// build_effective_pipeline), on_node_done never fires for it at all, so writing
			// here would leave these two fields permanently unfilled for any recording that
			// was already merged before this logic existed.
			//
			// old_path_for_migration：路径切换时记录旧路径，随本次 postprocess-meta-update
			// 一并推送，供前端精确完成 path 迁移，避免多任务并发时靠"搜索所有 running 路径"
			// 猜测旧路径导致的状态错乱。
			//
			// old_path_for_migration: when the path changes, record the old path and include
			// it in this postprocess-meta-update push, so the frontend can perform the path
			// migration precisely rather than guessing by searching all running paths — which
			// causes state corruption when multiple tasks are running concurrently.
			let old_path_for_migration: Option<String> = if result.module_id
				== crate::postprocess::pipeline::SEGMENT_MERGE_MODULE_ID
				&& result.is_success()
				&& let Some(output_path) = result.outputs.first()
			{
				if let Some(mut meta) = crate::recording::meta::read_meta(&video_path_buf) {
					meta.video_path = Some(output_path.to_string_lossy().to_string());
					crate::recording::meta::write_meta(&video_path_buf, &meta);
				}
				let old = path_str_ref.lock().unwrap().clone();
				*path_str_ref.lock().unwrap() = output_path.to_string_lossy().to_string();
				Some(old)
			} else {
				None
			};

			crate::recording::meta::clear_pp_progress(&video_path_buf);
			*current_node_module_id.lock().unwrap() = String::new();
			*current_node_id.lock().unwrap() = String::new();

			let mut done = node_done_count.lock().unwrap();
			*done += 1;
			let done_val = *done;

			let pct = if total == 0 {
				100.0f64
			} else {
				(done_val as f64 * 100.0 / total as f64).min(100.0)
			};
			// 队列键始终是 path_str（入队时的路径），不随 SSE 路径切换
			// The queue key is always path_str (the enqueue path); it doesn't follow SSE path changes
			state_ref
				.pp_queue
				.progress(&path_str, pct, 0, &result.module_id, done_val, total);
			emit_meta_update(
				&video_path_buf,
				&emitter_ref,
				&path_str_ref.lock().unwrap(),
				old_path_for_migration.as_deref(),
			);
		},
		// on_progress：直接用共享变量中的 module_id，无需 read_meta，大幅降低磁盘 I/O；
		// 另按固定间隔节流——进度条 2 次/秒的更新已足够平滑
		// on_progress: use module_id from shared variable directly, no read_meta needed,
		// significantly reducing disk I/O during high-frequency progress reporting;
		// additionally throttled to a fixed interval — 2 updates/sec is perfectly smooth
		// for a progress bar
		&|effective_id, mod_done, _mod_total, _status_text| {
			// 节流检查：距上次写入不足间隔时丢弃本帧。首帧（None）必定通过，
			// 保证进度条能立即出现 / Throttle check: drop frames arriving within the
			// interval of the last write. The first frame (None) always passes,
			// so the progress bar appears immediately
			const PROGRESS_WRITE_INTERVAL: std::time::Duration =
				std::time::Duration::from_millis(500);
			{
				let mut last = last_progress_write.lock().unwrap();
				let now = std::time::Instant::now();
				if let Some(t) = *last
					&& now.duration_since(t) < PROGRESS_WRITE_INTERVAL
				{
					return;
				}
				*last = Some(now);
			}
			let module_id = current_node_module_id.lock().unwrap().clone();
			let is_reusable_builtin = module_id
				.starts_with(crate::postprocess::builtin_nodes::BUILTIN_PREFIX)
				&& effective_id != module_id;
			crate::recording::meta::set_pp_progress(
				&video_path_buf,
				PpNodeProgress {
					module_id,
					node_id: if is_reusable_builtin {
						Some(effective_id.to_string())
					} else {
						None
					},
					mod_done,
				},
			);
			emit_meta_update(
				&video_path_buf,
				&emitter_ref,
				&path_str_ref.lock().unwrap(),
				None,
			);
		},
		// on_log：模块 stdout/stderr 日志，保持不变
		// on_log: module stdout/stderr log lines, unchanged
		&|module_id, stream, line| {
			emitter_ref.emit(
				"postprocess-log",
				&serde_json::json!({
					"path": path_str_ref,
					"moduleId": module_id,
					"stream": stream,
					"line": line,
				}),
			);
		},
	);

	// 流水线跑完后的收尾：合并历史结果、重建 pp_execution、补写视频探测字段、
	// 推送通知与完成事件。提取自原 `run_postprocess_inner` 尾部，逻辑逐字不变；
	// `_pp_permit` 仍由本函数帧持有，直到收尾返回后才随函数退出释放，
	// 与原内联实现的许可持有时机一致。
	//
	// Post-pipeline finalization: merge historical results, rebuild pp_execution,
	// backfill video probe fields, push notifications and the done event.
	// Extracted verbatim from the tail of the original `run_postprocess_inner`;
	// `_pp_permit` is still held by this frame and released only when this function
	// exits after finalization returns — matching the original inline timing.
	finalize_run(
		results,
		&prev_execution,
		pipeline,
		&dirty_nodes,
		video_path,
		recording_key,
		&path_str,
		&path_str_ref,
		emitter,
		state,
	);
}
