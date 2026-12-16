//! 后处理流水线业务逻辑 / Post-processing Pipeline Service
//!
//! 提供模块发现、流水线配置读写、后处理任务触发/取消、进度查询等功能。
//! 被 `server/routes/postprocess.rs`、`recording/recorder.rs`、
//! `recording/meta/maintenance.rs` 调用。
//!
//! Provides module discovery, pipeline config read/write,
//! post-processing task triggering/cancellation, and progress queries.
//! Called by `server/routes/postprocess.rs`, `recording/recorder.rs`,
//! and `recording/meta/maintenance.rs`.
//!
//! - 节点开始前：追加 PpExecutionEntry（finished_at/result 为 null，outputs 为空数组）
//! - 节点完成后：更新对应条目（填入 finished_at、result、outputs）
//! - 每次写入后立即通过 SSE 推送 `postprocess-execution-update` 事件
//!
//! 本文件为装配层：声明子模块并重新导出公开入口，保持
//! `postprocess::service::{run_postprocess_for_path, run_postprocess_inner, infer_initial_path}`
//! 的对外路径不变；具体实现位于各子模块。
//!
//! This file is the assembly layer: it declares the submodules and re-exports the
//! public entry points so the outward paths
//! `postprocess::service::{run_postprocess_for_path, run_postprocess_inner, infer_initial_path}`
//! stay unchanged; the actual implementations live in the submodules.
//!
//! 子模块划分 / Submodule layout:
//! - [`entry`]：公开入口——录制身份原子 claim、入队、重复触发/删除拦截
//! - [`dispatch`]：派发器——唯一实例，按并发许可把待派发工作项分发给执行线程
//! - [`execute`]：执行编排——预取许可接收、最新流水线回读、脏节点计算、DAG 执行与进度回调
//! - [`progress`]：执行期 meta 快照 SSE 推送辅助
//! - [`finalize`]：收尾——结果合并、pp_execution 重建、视频探测补写、完成事件与失败通知
//! - [`incremental`]：增量执行辅助（脏节点计算、预填输入、历史结果合并）
//!
//! - [`entry`]: public entry — atomic recording-identity claim, enqueueing,
//!   duplicate-trigger/removal interception
//! - [`dispatch`]: dispatcher — the single instance handing pending work items
//!   out to execution threads according to concurrency permits
//! - [`execute`]: execution orchestration — pre-acquired permit handover, latest-pipeline
//!   re-read, dirty-node computation, DAG execution with progress callbacks
//! - [`progress`]: meta snapshot SSE push helper during execution
//! - [`finalize`]: finalization — result merging, pp_execution rebuild, video
//!   probe backfill, done event and failure notification
//! - [`incremental`]: incremental-execution helpers (dirty-node computation,
//!   pre-filled inputs, merging with previous results)

mod dispatch;
mod entry;
mod execute;
mod finalize;
// 增量执行辅助（脏节点计算、预填输入、历史结果合并）见 `service::incremental`
// Incremental-execution helpers (dirty-node computation, pre-filled inputs,
// merging with previous results) live in `service::incremental`
mod incremental;
mod progress;

// 保持 `postprocess::service::run_postprocess_for_path` 的公开路径不变
// Keep `postprocess::service::run_postprocess_for_path`'s public path unchanged
pub use entry::run_postprocess_for_path;
// 保持 `postprocess::service::run_postprocess_inner` 的公开路径不变
// Keep `postprocess::service::run_postprocess_inner`'s public path unchanged
pub use execute::run_postprocess_inner;
// 保持 `postprocess::service::infer_initial_path` 的公开路径不变
// Keep `postprocess::service::infer_initial_path`'s public path unchanged
pub use incremental::infer_initial_path;
