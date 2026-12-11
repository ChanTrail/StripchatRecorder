//! DAG 执行引擎 / DAG Execution Engine
//!
//! 本文件为装配层：定义传给模块的录制上下文 [`RecordingContext`]，声明子模块，
//! 并重新导出调度入口 [`run_pipeline`]，保持 `pipeline::exec::run_pipeline` 路径不变。
//!
//! This file is the assembly layer: it defines the recording context
//! [`RecordingContext`] passed to modules, declares the submodules, and re-exports the
//! scheduling entry point [`run_pipeline`] so the `pipeline::exec::run_pipeline` path
//! stays unchanged.
//!
//! 子模块划分 / Submodule layout:
//! - `scheduler`：DAG 拓扑调度与后继节点分发 / DAG topological scheduling and successor dispatch
//! - `node`：单个模块节点的子进程拉起、等待与结果映射 / single-node subprocess spawn, wait and
//!   result mapping
//! - `node_io`：子进程 stdout/stderr 读取线程与协议行解析 / child stdout/stderr reader threads
//!   and protocol-line parsing

mod node;
mod node_io;
mod scheduler;

use serde::Serialize;

// 保持 `pipeline::exec::run_pipeline` 的路径不变（被 `pipeline.rs` 重新导出）
// Keep the `pipeline::exec::run_pipeline` path unchanged (re-exported by `pipeline.rs`)
pub use scheduler::run_pipeline;

/// 节点执行的上下文信息（传给模块的 recording 字段）。
/// Context information for node execution (passed to module as the `recording` field).
#[derive(Debug, Clone, Serialize)]
pub struct RecordingContext {
	/// 录制视频文件路径 / Recording video file path
	pub video_path: String,
	/// 录制开始时间（RFC 3339，未知时为空串）/ Recording start time (RFC 3339; empty if unknown)
	pub started_at: String,
	/// 主播用户名（取自视频所在目录名）/ Streamer username (taken from the video's parent dir name)
	pub username: String,
}
