//! 单节点执行：模块子进程的拉起、等待与结果映射 / Single-Node Execution: Module
//! Subprocess Spawn, Wait and Result Mapping
//!
//! 本模块负责 DAG 中单个模块节点的完整生命周期：
//! 1. 按模块协议组装 stdin JSON（inputs/params/exe_dir/max_tmp_mb/recording）；
//! 2. 注入 ffmpeg 环境（`PP_FFMPEG`/`PP_FFPROBE` + PATH 前置 tools 目录）后拉起子进程；
//! 3. 通过 [`super::node_io`] 的读取线程与协议解析消费 stdout/stderr，
//!    支持运行期取消（Windows 用 taskkill 杀整棵进程树）；
//! 4. 子进程退出后把"最终结果 JSON / 退出码 / 最后日志行"映射为 [`NodeResult`]。
//!
//! This module owns the full lifecycle of a single module node in the DAG:
//! 1. assembling the stdin JSON per the module protocol
//!    (inputs/params/exe_dir/max_tmp_mb/recording);
//! 2. injecting the ffmpeg environment (`PP_FFMPEG`/`PP_FFPROBE` + tools dir prepended
//!    to PATH) and spawning the child process;
//! 3. consuming stdout/stderr via [`super::node_io`]'s reader threads and protocol
//!    parsing, with runtime cancellation (taskkill takes down the whole process tree
//!    on Windows);
//! 4. mapping "final result JSON / exit code / last log line" to a [`NodeResult`]
//!    once the child exits.

use super::super::model::{ModuleInfo, ModuleOutput, NodeResult, PipelineNode};
use super::RecordingContext;
use super::node_io::{
	StdoutLineKind, StreamEvent, classify_stdout_line, is_stderr_noise, spawn_stderr_reader,
	spawn_stdout_reader,
};
use crate::config::app_state::exe_dir;
// 仅 Windows 使用（taskkill 取消树杀块内）——非 Windows 编译时该 cfg
// 块整体消失，无门槛导入会悬空 / Used only on Windows (inside the taskkill
// cancel-tree block) — that cfg block vanishes entirely on other targets and
// an ungated import would dangle
#[cfg(target_os = "windows")]
use crate::core::no_window::NoWindowExt;
use crate::core::process_spawn::BackgroundSpawnExt;
use crate::recording::meta::PpExecCode;
use std::io::Write;
use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

// ─── 单节点执行 / Single Node Execution ──────────────────────────────────────

/// 执行单个模块节点：拉起模块子进程、写入 stdin 协议 JSON、消费 stdout/stderr
/// 协议事件直至进程退出，最后把执行结果映射为 [`NodeResult`]。
///
/// Execute a single module node: spawn the module subprocess, write the protocol JSON
/// to its stdin, consume stdout/stderr protocol events until the process exits, then
/// map the outcome to a [`NodeResult`].
///
/// 取消语义：事件循环每次迭代（100ms 超时唤醒）检查 `cancel`；一旦置位，
/// Windows 上先用 `taskkill /F /T` 杀掉整棵进程树（模块自身可能又拉起了
/// ffmpeg 等孙进程），再 `child.kill()` 兜底，并以 [`PpExecCode::Cancelled`] 返回。
///
/// Cancellation semantics: each event-loop iteration (woken by a 100ms timeout)
/// checks `cancel`; once set, Windows first kills the whole process tree with
/// `taskkill /F /T` (the module may itself have spawned grandchildren such as
/// ffmpeg), then `child.kill()` as a fallback, returning [`PpExecCode::Cancelled`].
///
/// Params：
/// - `module` (`&ModuleInfo`)：模块描述信息（exe_path 等）/ Module description (exe_path etc.)
/// - `node` (`&PipelineNode`)：DAG 节点（参数、module_id 等）/ DAG node (params, module_id etc.)
/// - `effective_id` (`&str`)：节点有效 ID（结果与回调使用）/ Effective node ID (used in result and callbacks)
/// - `inputs` (`&[PathBuf]`)：上游传入的输入路径列表 / Input paths handed down from upstream
/// - `recording_ctx` (`&RecordingContext`)：录制上下文（写入协议 JSON 的 recording 字段）/
///   Recording context (written into the protocol JSON's recording field)
/// - `cancel` (`Option<Arc<AtomicBool>>`)：取消标志 / Cancellation flag
/// - `max_tmp_dir_gb` (`f64`)：临时目录容量上限（GB），换算为 MB 传给模块 /
///   Temp-dir capacity cap in GB, converted to MB for the module
/// - `on_module_progress` (`&dyn Fn(u32, u32)`)：进度回调（done, total）/ Progress callback (done, total)
/// - `on_status` (`&dyn Fn(&str)`)：状态文字回调 / Status-text callback
/// - `on_log` (`&dyn Fn(&str, &str)`)：日志回调（stream, line）/ Log callback (stream, line)
#[allow(clippy::too_many_arguments)]
pub(super) fn run_node(
	module: &ModuleInfo,
	node: &PipelineNode,
	effective_id: &str,
	inputs: &[PathBuf],
	recording_ctx: &RecordingContext,
	cancel: Option<Arc<AtomicBool>>,
	max_tmp_dir_gb: f64,
	on_module_progress: &dyn Fn(u32, u32),
	on_status: &dyn Fn(&str),
	on_log: &dyn Fn(&str, &str),
) -> NodeResult {
	let max_tmp_mb = (max_tmp_dir_gb * 1024.0) as u64;
	let input_json = serde_json::json!({
		"inputs": inputs.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>(),
		"params": node.params,
		"exe_dir": exe_dir().to_string_lossy(),
		"max_tmp_mb": max_tmp_mb,
		"recording": recording_ctx,
	});

	// 模块（含社区模块）可能以裸 `ffmpeg` 拉起子进程：标记使用中并把 tools 目录
	// 前置到其 PATH，使其优先使用本程序下载维护的副本。此外把主程序按
	// `ffmpeg_preference` 解析好的 ffmpeg/ffprobe 路径经 `PP_FFMPEG`/`PP_FFPROBE`
	// 显式传给模块——已适配的模块直接使用该路径，与主程序的调用完全同源；
	// 未适配的模块仍走 PATH 注入兜底。
	// Modules (including community modules) may spawn plain `ffmpeg`: mark it in
	// use and prepend the tools dir to their PATH so they prefer our managed
	// copy. On top of that, pass the paths the host resolved per
	// `ffmpeg_preference` via `PP_FFMPEG`/`PP_FFPROBE` — adapted modules use
	// those exact paths, keeping them strictly in sync with the host; the PATH
	// injection stays as fallback for unadapted modules.
	let _ffmpeg_guard = crate::ffmpeg::in_use();

	let mut cmd = std::process::Command::new(&module.exe_path);
	cmd.env("PP_FFMPEG", crate::ffmpeg::ffmpeg_program());
	cmd.env("PP_FFPROBE", crate::ffmpeg::ffprobe_program());
	if let Some(path) = crate::ffmpeg::path_env_with_tools() {
		cmd.env("PATH", path);
	}
	// 后台批处理优先级：CREATE_NO_WINDOW + BELOW_NORMAL_PRIORITY_CLASS 一次合并设置。
	// 模块（及其拉起的 ffmpeg 孙进程，Windows 默认继承优先级类）只消耗真正空闲的
	// CPU 周期——大批量并发打满 CPU 时浏览器/UI 等交互进程仍可随时抢占，避免
	// "整机卡顿、网页加载不出"；机器空闲时吞吐无损。I/O 优先级随线程优先级自动降低。
	// Background batch priority: CREATE_NO_WINDOW + BELOW_NORMAL_PRIORITY_CLASS
	// combined in a single flags write. Modules (and the ffmpeg grandchildren they
	// spawn — Windows inherits the priority class by default) consume only genuinely
	// idle CPU cycles — when mass concurrency saturates the CPU, interactive
	// processes like browsers/UIs still preempt at will, preventing "whole-machine
	// stutter, pages won't load"; throughput is unimpaired while the machine is idle.
	// I/O priority degrades automatically with thread priority.
	cmd.stdin(Stdio::piped())
		.stdout(Stdio::piped())
		.stderr(Stdio::piped())
		.background_batch();

	let mut child = match cmd.spawn() {
		Ok(c) => c,
		Err(e) => {
			return NodeResult {
				effective_id: effective_id.to_string(),
				module_id: node.module_id.clone(),
				code: PpExecCode::Error,
				message: format!("Failed to spawn: {}", e),
				outputs: vec![],
				inputs: inputs.to_vec(),
			};
		}
	};

	if let Some(mut stdin) = child.stdin.take() {
		let _ = stdin.write_all(
			serde_json::to_string(&input_json)
				.unwrap_or_default()
				.as_bytes(),
		);
	}

	let mut last_message = String::new();
	let mut stderr_msg = String::new();
	let mut panic_msg = String::new();
	let mut final_json: Option<ModuleOutput> = None;
	let mut cancelled = false;

	let (tx, rx) = mpsc::channel::<StreamEvent>();
	let mut stdout_done = true;
	let mut stderr_done = true;

	if let Some(stdout) = child.stdout.take() {
		stdout_done = false;
		spawn_stdout_reader(stdout, tx.clone());
	}
	if let Some(stderr) = child.stderr.take() {
		stderr_done = false;
		spawn_stderr_reader(stderr, tx.clone());
	}
	drop(tx);

	while !(stdout_done && stderr_done) {
		if cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed)) {
			#[cfg(target_os = "windows")]
			{
				let pid = child.id();
				let _ = std::process::Command::new("taskkill")
					.args(["/F", "/T", "/PID", &pid.to_string()])
					.stdout(Stdio::null())
					.stderr(Stdio::null())
					.no_window()
					.status();
			}
			let _ = child.kill();
			cancelled = true;
			break;
		}
		match rx.recv_timeout(Duration::from_millis(100)) {
			Ok(StreamEvent::StdoutLine(line)) => {
				let trimmed = line.trim();
				match classify_stdout_line(trimmed) {
					StdoutLineKind::FinalJson(out) => {
						final_json = Some(out);
					}
					StdoutLineKind::Progress(Some((done, total))) => {
						on_module_progress(done, total);
					}
					// 数字无法解析的进度行仍被协议吞掉 / Progress lines with
					// unparseable numbers are still swallowed by the protocol
					StdoutLineKind::Progress(None) => {}
					StdoutLineKind::Status(st) => {
						on_log("status", st);
						on_status(st);
					}
					StdoutLineKind::Log(text) => {
						tracing::info!(
							"{}",
							crate::tl!(
								"postprocess.moduleStdout",
								module = node.module_id,
								line = text
							)
						);
						on_log("stdout", text);
						last_message = text.to_string();
					}
					StdoutLineKind::Empty => {}
				}
			}
			Ok(StreamEvent::StderrLine(line)) => {
				let t = line.trim();
				if is_stderr_noise(t) {
					continue;
				}
				if t.contains("panicked at") && panic_msg.is_empty() {
					panic_msg = t.to_string();
				}
				tracing::warn!(
					"{}",
					crate::tl!(
						"postprocess.moduleStderr",
						module = node.module_id,
						line = t
					)
				);
				on_log("stderr", t);
				stderr_msg = t.to_string();
			}
			Ok(StreamEvent::StdoutEof) => {
				stdout_done = true;
			}
			Ok(StreamEvent::StderrEof) => {
				stderr_done = true;
			}
			Err(mpsc::RecvTimeoutError::Timeout) => {}
			Err(mpsc::RecvTimeoutError::Disconnected) => {
				stdout_done = true;
				stderr_done = true;
			}
		}
	}

	if cancelled {
		let _ = child.wait();
		return NodeResult {
			effective_id: effective_id.to_string(),
			module_id: node.module_id.clone(),
			code: PpExecCode::Cancelled,
			message: "cancelled".to_string(),
			outputs: vec![],
			inputs: inputs.to_vec(),
		};
	}

	if !panic_msg.is_empty() {
		stderr_msg = panic_msg;
	}

	let status = match child.wait() {
		Ok(s) => s,
		Err(e) => {
			return NodeResult {
				effective_id: effective_id.to_string(),
				module_id: node.module_id.clone(),
				code: PpExecCode::Error,
				message: format!("wait failed: {}", e),
				outputs: vec![],
				inputs: inputs.to_vec(),
			};
		}
	};

	map_outcome(
		effective_id,
		&node.module_id,
		inputs,
		final_json,
		status,
		last_message,
		stderr_msg,
	)
}

/// 把子进程退出后的现场（最终结果 JSON、退出状态、最后的 stdout/stderr 行）
/// 映射为 [`NodeResult`]：
/// - 有最终 JSON：采用其 code/message/outputs；`code == ok` 且无输出时改写为
///   `done`（无输出即流水线不再向下传递）；message 缺失时回退到最后一条 stdout 日志。
/// - 无最终 JSON 但退出成功：`done`，无输出。
/// - 无最终 JSON 且退出失败：`error`，消息优先取 stderr 最后行，其次 stdout
///   最后行，最后兜底 `exit {status}`。
///
/// Map the post-exit scene (final result JSON, exit status, last stdout/stderr lines)
/// to a [`NodeResult`]:
/// - With final JSON: adopt its code/message/outputs; `code == ok` with no outputs is
///   rewritten to `done` (no outputs means nothing is passed down the pipeline); a
///   missing message falls back to the last stdout log line.
/// - Without final JSON but exited successfully: `done`, no outputs.
/// - Without final JSON and exited with failure: `error`; the message prefers the last
///   stderr line, then the last stdout line, and finally falls back to `exit {status}`.
///
/// Params：
/// - `effective_id` (`&str`)：节点有效 ID / Effective node ID
/// - `module_id` (`&str`)：模块 ID / Module ID
/// - `inputs` (`&[PathBuf]`)：本节点的输入路径列表（原样记入结果）/ Input paths of this node (recorded verbatim)
/// - `final_json` (`Option<ModuleOutput>`)：协议最终 JSON（若 stdout 出现过）/ Protocol final JSON (if one appeared on stdout)
/// - `status` (`ExitStatus`)：子进程退出状态 / Child exit status
/// - `last_message` (`String`)：最后一行普通 stdout 日志（可能为空）/ Last plain stdout log line (may be empty)
/// - `stderr_msg` (`String`)：最后一行 stderr（panic 时已替换为 panic 行，可能为空）/
///   Last stderr line (already replaced by the panic line when panicking; may be empty)
fn map_outcome(
	effective_id: &str,
	module_id: &str,
	inputs: &[PathBuf],
	final_json: Option<ModuleOutput>,
	status: ExitStatus,
	last_message: String,
	stderr_msg: String,
) -> NodeResult {
	if let Some(out) = final_json {
		let outputs: Vec<PathBuf> = out
			.outputs
			.unwrap_or_default()
			.into_iter()
			.map(PathBuf::from)
			.collect();
		let code = match out.code {
			PpExecCode::Ok if outputs.is_empty() => PpExecCode::Done,
			other => other,
		};
		let message = out.message.unwrap_or_else(|| {
			if last_message.is_empty() {
				"OK".to_string()
			} else {
				last_message.clone()
			}
		});
		NodeResult {
			effective_id: effective_id.to_string(),
			module_id: module_id.to_string(),
			code,
			message,
			outputs,
			inputs: inputs.to_vec(),
		}
	} else if status.success() {
		NodeResult {
			effective_id: effective_id.to_string(),
			module_id: module_id.to_string(),
			code: PpExecCode::Done,
			message: if last_message.is_empty() {
				"OK".to_string()
			} else {
				last_message
			},
			outputs: vec![],
			inputs: inputs.to_vec(),
		}
	} else {
		let msg = if !stderr_msg.is_empty() {
			stderr_msg
		} else if !last_message.is_empty() {
			last_message
		} else {
			format!("exit {}", status)
		};
		NodeResult {
			effective_id: effective_id.to_string(),
			module_id: module_id.to_string(),
			code: PpExecCode::Error,
			message: msg,
			outputs: vec![],
			inputs: inputs.to_vec(),
		}
	}
}
