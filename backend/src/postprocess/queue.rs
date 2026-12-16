//! 后处理任务队列 / Post-processing Task Queue
//!
//! 集中管理后处理任务的运行时状态、取消标志和并发执行控制，
//! 从 `AppState` 中分离出来以保持关注点清晰。
//!
//! This module centralizes post-processing task runtime state, cancel flags,
//! and concurrency execution control, separated from `AppState` to keep concerns clean.
//!
//! ## 设计 / Design
//!
//! - 并发度由用户设置中的 `max_pp_concurrent` 决定，通过 [`PpQueue::set_concurrency`] 动态更新。
//! - 0 = 自动（= CPU 逻辑核心数）；≥1 = 手动固定并发数，上限同为 CPU 逻辑核心数。
//!   上限只是天花板，实际并发由负载监控 AIMD 闭环调节。
//! - **派发模型**：触发只做"入队"（微秒级返回），不为每个任务派生线程；唯一的派发器
//!   （`postprocess::service::dispatch`）非阻塞竞争许可，拿到才为执行任务派生
//!   blocking 线程。排队零线程成本，执行线程数永不超过许可上限——大批量重新触发
//!   （如启动扫描发现大量陈旧录制）不会占满 tokio blocking 池、饿死程序内其他
//!   `spawn_blocking` 工作。
//! - 并发许可用纯同步原语（`Mutex<SemState>`）实现计数信号量，只支持非阻塞获取；
//!   信号量分别记录上限 `limit` 与占用数 `in_use`，动态调整只修改上限，
//!   可用许可始终为 `limit - in_use`，不会因反复调整而超发。
//! - `cancel_flags` 允许调用方（如取消按钮）异步请求中止某个正在运行或排队的任务：
//!   运行中的由模块执行循环内的标志检查中止，排队中的由派发器下一轮清扫移除。
//! - [`PpQueue::get_all_tasks`] 合并内存中的运行时状态和 `meta/` 目录中的历史完成记录，
//!   供前端一次性获取完整的任务列表。
//!
//! Concurrency is determined by the `max_pp_concurrent` user setting,
//! updated dynamically via [`PpQueue::set_concurrency`].
//! 0 = auto (= logical CPU count); ≥1 = fixed count, capped at logical CPU count.
//! The cap is only a ceiling — actual concurrency is regulated by the load-monitor AIMD loop.
//! **Dispatch model**: triggering only enqueues (returning in microseconds) without
//! spawning a thread per task; the single dispatcher (`postprocess::service::dispatch`)
//! non-blockingly competes for permits and only then spawns a blocking thread for the
//! executing task. Queueing costs zero threads and execution threads never exceed the
//! permit ceiling — mass re-triggers (e.g. a startup scan finding many stale recordings)
//! cannot fill the tokio blocking pool and starve other `spawn_blocking` work.
//! Concurrency permits use a pure sync counting semaphore (`Mutex<SemState>`) with
//! non-blocking acquisition only. The semaphore tracks the ceiling `limit` and the
//! held count `in_use` separately; dynamic adjustments only change the ceiling, so
//! available permits are always `limit - in_use` and repeated adjustments can never
//! over-issue permits.
//!
//! ## 子模块划分 / Submodule layout
//!
//! 本文件只保留类型定义、构造与公共辅助函数；`PpQueue` 的方法按职责分布在子模块的
//! `impl PpQueue` 块中。
//! This file keeps only the type definitions, construction and shared helpers; `PpQueue`
//! methods are spread across `impl PpQueue` blocks in the submodules by responsibility.
//!
//! - `semaphore`：纯同步计数信号量与许可守卫 / pure sync counting semaphore and permit guard
//! - `guards`：claim、占位、删除意图与删除执行权的 RAII 守卫 /
//!   RAII guards for claims, reservations, removal intents and removal execution
//! - `concurrency`：并发许可的设置、负载自适应与查询 /
//!   concurrency permit configuration, load adaptation and queries
//! - `tasks`：任务登记、进度与状态查询 / task registration, progress and status queries
//! - `cancel`：任务取消标志 / task cancellation flags
//! - `claims`：录制级 claim 与维护扫描占位 / recording-level claims and scan reservations
//! - `removal`：删除意图与删除执行权 / removal intents and removal execution rights
//! - `pending`：待派发 FIFO 队列与派发器唤醒 / pending-dispatch FIFO queue and dispatcher wake-ups

use parking_lot::{Mutex, RwLock};
use serde::Serialize;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

// 同步计数信号量与 RAII 守卫分别在 `semaphore` 与 `guards` 子模块
// The sync counting semaphore and RAII guards live in the `semaphore` and
// `guards` submodules respectively
mod guards;
mod semaphore;

// `PpQueue` 的方法按职责拆分到以下子模块（各自一个 `impl PpQueue` 块）
// `PpQueue` methods are split by responsibility into the following submodules
// (one `impl PpQueue` block each)
mod cancel;
mod claims;
mod concurrency;
mod pending;
mod removal;
mod tasks;

pub use guards::{PpClaim, PpRemovalExecution, PpRemovalGuard, PpReservation};
pub use semaphore::SyncPermit;
use semaphore::SyncSemaphore;

/// 计算录制身份键：同一录制的 session_dir（fragment/{user}/{stem}）与合并后的视频文件
/// （recordings/{user}/{stem}.mp4）共用同一个 meta 文件，因此以 meta 文件路径作为身份。
/// 通过 [`crate::recording::meta::resolve_meta_path`] 解析：派生 meta 缺失时（如
/// split_by_streamer=false 的扁平目录合并文件）返回 video_path 指向该路径的归属 meta，
/// 与 read/write/delete_meta 使用同一身份。无法推断 meta 路径时回退为路径字符串本身。
///
/// Compute the recording identity key: a recording's session_dir (fragment/{user}/{stem})
/// and its merged video file (recordings/{user}/{stem}.mp4) share the same meta file, so the
/// meta file path is used as the identity. Resolved via
/// [`crate::recording::meta::resolve_meta_path`]: when the derived meta is missing (e.g. a
/// merged file in a flat directory with split_by_streamer=false), the owning meta whose
/// video_path points at this path is returned — the same identity used by
/// read/write/delete_meta. Falls back to the path string itself when the meta path cannot
/// be derived.
///
/// Params：
/// - `path` (`&Path`)：session_dir 或视频文件路径 / Session directory or video file path
pub fn recording_key(path: &Path) -> String {
	crate::recording::meta::resolve_meta_path(path)
		.map(|p| p.to_string_lossy().to_string())
		.unwrap_or_else(|| path.to_string_lossy().to_string())
}

/// `active` 表中的条目：流水线 claim（附队列路径键）或维护扫描的短暂占位。
/// Entry in the `active` map: a pipeline claim (with its queue path key) or a short-lived
/// maintenance-scan reservation.
enum ActiveEntry {
	/// 已被流水线 claim（队列路径键）/ Claimed by a pipeline (queue path key)
	Claimed(String),
	/// 维护扫描占位 / Maintenance-scan reservation
	Reserved,
}

/// [`PpQueue::try_claim`] 被拒绝的原因。
/// Reason a [`PpQueue::try_claim`] was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimRejected {
	/// 同一录制已有任务在排队或执行 / A task for the same recording is already queued or running
	AlreadyClaimed,
	/// 维护扫描正短暂占位该录制 / A maintenance scan briefly holds a reservation on the recording
	Reserved,
	/// 该录制正在被删除 / The recording is being deleted
	RemovalRequested,
}

/// 后处理任务状态快照（序列化后发送给前端）。
/// Post-processing task status snapshot (serialized and sent to the frontend).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PpTaskStatus {
	/// 视频文件路径 / Video file path
	pub path: String,
	/// 整体进度百分比（0.0 - 100.0）/ Overall progress percentage (0.0 - 100.0)
	pub pct: f64,
	/// 当前模块已完成进度值 / Current module done progress value
	pub mod_done: u32,
	/// 当前模块名称 / Current module name
	pub module_name: String,
	/// 已完成的节点数 / Number of completed nodes
	pub done: usize,
	/// 总节点数 / Total number of nodes
	pub total: usize,
	/// 任务状态字符串（"waiting" / "running" / "done" / "error"）/ Task status string
	pub status: String,
	/// 是否来自内存（true = 运行中任务，false = 持久化结果）/ Whether from memory (true = in-progress, false = persisted result)
	pub from_memory: bool,
}

/// 后处理任务队列：任务状态表 + 取消标志 + 并发执行信号量。
/// Post-processing task queue: task status map + cancel flags + concurrency semaphore.
pub struct PpQueue {
	/// 任务状态表（文件路径 -> 状态）/ Task status map (file path -> status)
	tasks: RwLock<HashMap<String, PpTaskStatus>>,
	/// 取消标志表（文件路径 -> 原子布尔）/ Cancel flag map (file path -> atomic bool)
	cancel_flags: RwLock<HashMap<String, Arc<AtomicBool>>>,
	/// 已被 claim 或扫描占位的录制（录制身份 -> 条目），保证同一录制同一时刻只有一条流水线。
	/// Claimed or scan-reserved recordings (recording identity -> entry); ensures only one
	/// pipeline runs per recording at any given time.
	active: Mutex<HashMap<String, ActiveEntry>>,
	/// 正在被删除的录制身份（录制身份 -> 未撤销的删除意图数）：期间拒绝新的 claim 与占位，
	/// 流水线跳过失败通知。按计数而非集合记录，同一录制的并发删除请求（如双击删除）中
	/// 先返回的一方不会提前撤销另一方的意图；计数归零时移除条目。
	/// Recording identities being deleted (recording identity -> number of outstanding removal
	/// intents): new claims and reservations are rejected meanwhile, and the pipeline skips
	/// the failure notification. Counted rather than kept in a set, so among concurrent
	/// removal requests for the same recording (e.g. a double-clicked delete) the one that
	/// returns first doesn't revoke the other's intent early; the entry is removed at zero.
	removal_requested: Mutex<HashMap<String, usize>>,
	/// 已通过等待阶段、正在删除文件与 meta 的录制身份：同一录制同一时刻只有一个删除请求
	/// 在执行，后到的请求等它结束后再复查文件与 meta 是否已不存在（D3）。
	/// Recording identities that passed the wait phase and are deleting their files and meta:
	/// only one removal request executes per recording at a time; later requests wait for it
	/// to finish and then re-check whether the files and meta are already gone (D3).
	removal_executing: Mutex<HashSet<String>>,
	/// 同步计数信号量，控制最大并发后处理任务数。
	/// Sync counting semaphore controlling max concurrent post-processing tasks.
	semaphore: Arc<SyncSemaphore>,
	/// 用户配置换算后的理论上限（CPU×公式），动态调整不超过此值。
	/// Theoretical upper bound derived from user config (CPU × formula); dynamic adjustments never exceed this.
	max_permits: std::sync::atomic::AtomicUsize,
	/// 负载自适应后的当前许可上限（介于 1 和 max_permits 之间）。
	/// Current permit ceiling after load-adaptive adjustment (between 1 and max_permits).
	adjusted_permits: Arc<std::sync::atomic::AtomicUsize>,
	/// 当前持有许可正在运行的任务数（acquire +1，permit drop -1）。
	/// Number of tasks currently holding a permit and running (acquire +1, permit drop -1).
	running_count: Arc<std::sync::atomic::AtomicUsize>,
	/// 待派发工作项 FIFO 队列：触发只入队不派生线程，由唯一派发器按许可发放执行。
	/// FIFO queue of pending work items: triggering only enqueues without spawning
	/// threads; the single dispatcher hands out executions according to permits.
	pending: Mutex<VecDeque<PendingWork>>,
	/// 派发器唤醒通知（tokio Notify：唤醒许可可存放一次，先通知后等待不丢失）。
	/// Dispatcher wake notification (tokio Notify: one wake permit is stored, so a
	/// notify issued before the wait begins is not lost).
	dispatch_notify: tokio::sync::Notify,
	/// 派发器是否已启动（CAS 单发认领，见 `pending::try_claim_dispatcher_start`）。
	/// Whether the dispatcher has been started (single-shot CAS claim,
	/// see `pending::try_claim_dispatcher_start`).
	dispatcher_started: AtomicBool,
}

/// 待派发的后处理工作项：触发路径入队的全部上下文。
/// 执行所需的 `Arc<AppState>` 不放在这里而由派发器注入——避免
/// `PpQueue → PendingWork → Arc<AppState> → PpQueue` 的引用环。
///
/// A pending post-processing work item: the full context enqueued by a trigger path.
/// The `Arc<AppState>` needed for execution is deliberately NOT carried here but
/// injected by the dispatcher — avoiding the reference cycle
/// `PpQueue → PendingWork → Arc<AppState> → PpQueue`.
pub struct PendingWork {
	/// 流水线初始输入路径（通常是 session_dir）/ Pipeline initial input path (usually session_dir)
	pub initial_path: std::path::PathBuf,
	/// 关联视频文件路径（meta 定位用）/ Associated video file path (for meta resolution)
	pub video_path: std::path::PathBuf,
	/// 入队时的流水线快照：执行起点会回读最新配置，仅在 state 中配置为空时回退到此快照。
	/// Pipeline snapshot from enqueue time: execution re-reads the latest config at start
	/// and falls back to this snapshot only when state's config is empty.
	pub pipeline: crate::postprocess::pipeline::PipelineConfig,
	/// 事件发射器 / Event emitter
	pub emitter: Arc<dyn crate::core::emitter::Emitter>,
	/// 录制身份 claim 守卫：随工作项持有直至执行结束或被取消清扫，
	/// 期间同一录制的重复触发与维护扫描误判都被阻止。
	/// Recording-identity claim guard: held with the work item until execution finishes
	/// or it is swept out by cancellation — meanwhile duplicate triggers of the same
	/// recording and maintenance-scan misdetection are both prevented.
	pub claim: PpClaim,
	/// 任务队列路径键（入队时的 video_path 字符串）/ Task queue path key (the enqueue-time video_path string)
	pub path_key: String,
	/// 录制身份键（meta 路径，claim 时计算）/ Recording identity key (meta path, computed at claim time)
	pub recording_key: String,
}

impl Default for PpQueue {
	/// 默认构造，等同于 [`PpQueue::new`]（初始并发度为 1）/
	/// Default construction, same as [`PpQueue::new`] (initial concurrency of 1)
	fn default() -> Self {
		Self::new()
	}
}

/// 将用户配置的并发数（0=自动）解析为实际许可数。
///
/// 后处理任务以磁盘 I/O（segment_merge）为主，每个任务都会驱动一个 ffmpeg 进程。
/// 自动模式与手动上限统一取 **逻辑核数**——实测（real_pipeline_concurrency_smoke）
/// 解码型 pp 任务在 ~12 路并发时已让 32 核机器饱和：核数×1 即合理上限。
/// 上限只是天花板，实际并发由负载监控的 AIMD 闭环按真实压力调节
/// （宽裕才慢慢爬上去）；手动设置的意义在于主动压低天花板。
///
/// Resolve the configured concurrency (0 = auto) to the actual permit count.
///
/// Post-processing tasks are primarily disk-I/O-bound (segment_merge drives one ffmpeg
/// process per task). Auto mode and the manual cap are unified at the **logical
/// core count** — measured via real_pipeline_concurrency_smoke: decode-type pp
/// saturates a 32-core box at ~12 concurrent tasks, so cores×1 is a sound
/// ceiling. It is only a ceiling: the load monitor's AIMD loop regulates
/// actual concurrency against real pressure (climbing only while comfortable);
/// manual values serve to deliberately lower the ceiling.
///
/// Params：
/// - `n` (`usize`)：用户配置的并发数（0 = 自动）/ Configured concurrency (0 = auto)
pub fn resolve_concurrency(n: usize) -> usize {
	let cpu = std::thread::available_parallelism()
		.map(|n| n.get())
		.unwrap_or(1);
	// 自动默认值与手动上限统一为逻辑核数 / Auto default and manual cap unified at core count
	let cap = cpu.max(1);
	if n == 0 {
		// 自动：取逻辑核数 / Auto: logical core count
		cap
	} else {
		n.min(cap)
	}
}

impl PpQueue {
	/// 创建空队列，初始并发度为 1（串行）。
	/// 调用方应在流水线加载后立即调用 [`set_concurrency`] 更新为实际值。
	///
	/// Create an empty queue with initial concurrency of 1 (serial).
	/// Caller should call [`set_concurrency`] immediately after pipeline is loaded.
	pub fn new() -> Self {
		Self {
			tasks: RwLock::new(HashMap::new()),
			cancel_flags: RwLock::new(HashMap::new()),
			active: Mutex::new(HashMap::new()),
			removal_requested: Mutex::new(HashMap::new()),
			removal_executing: Mutex::new(HashSet::new()),
			semaphore: Arc::new(SyncSemaphore::new(1)),
			max_permits: std::sync::atomic::AtomicUsize::new(1),
			adjusted_permits: Arc::new(std::sync::atomic::AtomicUsize::new(1)),
			running_count: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
			pending: Mutex::new(VecDeque::new()),
			dispatch_notify: tokio::sync::Notify::new(),
			dispatcher_started: AtomicBool::new(false),
		}
	}
}
