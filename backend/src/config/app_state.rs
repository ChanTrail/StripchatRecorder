//! 应用配置与全局状态管理 / Application Configuration and Global State Management
//!
//! 定义 `Settings`（用户配置）、`AppData`（持久化数据）和 `AppState`（运行时状态）。
//! `AppState` 通过 `parking_lot::RwLock` 保护共享数据，并提供后处理任务状态跟踪。
//!
//! Defines `Settings` (user configuration), `AppData` (persisted data), and `AppState` (runtime state).
//! `AppState` protects shared data with `parking_lot::RwLock` and provides post-processing task state tracking.
//!
//! # 子模块 / Submodules
//! - [`model`]：持久化数据模型（Settings/AppData/StreamerData/MouflonKeysStore）/ persisted data models
//! - [`io`]：路径定位与配置文件容错读写 / path resolution and tolerant config-file IO
//! - [`streamers`]：主播追踪记录增删改查 / streamer record CRUD
//! - [`mouflon`]：Mouflon 密钥读写与 Worker 同步 / Mouflon key access and Worker sync
//! - [`init`]：构造与启动期加载（目录定位、配置装配、覆盖注入）/ construction and startup-time loading
//! - [`settings`]：设置读写与整体落盘 / settings access and whole-config persistence
//! - [`pipeline`]：后处理流水线配置读写 / pipeline configuration access
//! - [`admin`]：管理员密码设置、清除与校验 / admin-password setup, clearing and verification

use parking_lot::RwLock;
use std::path::PathBuf;

mod admin;
mod init;
mod io;
mod model;
mod mouflon;
mod pipeline;
mod settings;
mod streamers;

pub use io::{exe_dir, set_exe_dir_override, strip_utf8_bom};
pub use model::{AppData, MouflonKeysStore, Settings, StreamerData};

/// 应用运行时全局状态，通过 `Arc<AppState>` 在各模块间共享。
/// Global application runtime state, shared across modules via `Arc<AppState>`.
pub struct AppState {
	/// 持久化数据（受读写锁保护）/ Persisted data (protected by read-write lock)
	pub(crate) data: RwLock<AppData>,
	/// 配置目录路径（exe_dir/config/）/ Config directory path (exe_dir/config/)
	config_dir: PathBuf,
	/// 后处理任务队列（状态表 + 取消标志 + 并发控制 + 待派发队列），详见 `postprocess::queue`
	/// 以 `Arc` 持有：守卫（claim/占位/删除权）与待派发工作项需要共享所有权以跨线程移动。
	/// Post-processing task queue (status table + cancel flags + concurrency control +
	/// pending-dispatch queue), see `postprocess::queue`. Held in an `Arc`: guards
	/// (claims/reservations/removal rights) and pending work items need shared ownership
	/// to move across threads.
	pub pp_queue: std::sync::Arc<crate::postprocess::queue::PpQueue>,
	/// 录制列表的 per-meta 派生数据缓存（大库存量下避免每次请求全量读取解析全部 meta），
	/// 详见 `recording::list_cache`。
	/// Per-meta derived-data cache for the recordings list (avoids re-reading and parsing
	/// every meta on each request with large libraries), see `recording::list_cache`.
	pub recordings_meta_cache: crate::recording::list_cache::MetaDerivedCache<
		std::sync::Arc<crate::recording::service::RecordingFile>,
	>,
	/// 社区模块安装任务状态表（模块 ID → 已下载字节数）
	/// 安装开始时写入，完成/失败时删除；前端重连 SSE 后可通过接口查询恢复状态。
	/// Community module install tasks (module ID → downloaded bytes).
	/// Written on install start, removed on complete/fail;
	/// frontend can query on SSE reconnect to restore in-progress state.
	pub install_tasks: parking_lot::RwLock<std::collections::HashMap<String, u64>>,
	/// 通知监控器 poll_interval_secs 已变更的发送端（可选，启动后注入）
	/// Sender to notify the monitor that poll_interval_secs has changed (optional, injected after startup)
	pub poll_interval_notify_tx: RwLock<Option<tokio::sync::mpsc::Sender<()>>>,
	/// 通知 Mouflon 同步调度器立即触发同步的发送端（可选，启动后注入）
	/// Sender to notify the Mouflon sync scheduler to trigger an immediate sync (optional, injected after startup)
	pub mouflon_sync_notify_tx: RwLock<Option<tokio::sync::mpsc::Sender<()>>>,
	/// 进程内通知存储（定时任务写入，前端上线后拉取）
	/// In-process notification store (written by scheduled tasks, pulled by frontend on connect)
	pub notification_store: crate::core::notifications::NotificationStore,
	/// 更新下载/安装进度状态（通过 SSE 广播给前端）
	/// Update download/install progress state (broadcast to frontend via SSE)
	pub update_state: crate::update::UpdateStateStore,
	/// FFmpeg 下载/安装进度状态（通过 SSE `ffmpeg-progress` 广播，状态接口供重连恢复）
	/// FFmpeg download/install progress state (broadcast via SSE `ffmpeg-progress`;
	/// the status endpoint lets reconnecting clients restore it)
	pub ffmpeg_state: crate::ffmpeg::FFmpegStateStore,
	/// 负载自适应后的有效最大并发录制数（由后台负载监控实时更新）。
	/// 0 = 不限制（用户设置为不限制时保持不限制，不受负载约束）。
	///
	/// 当前活跃录制会话数（由 RecorderManager 维护，供 ffmpeg 二进制保护判断繁忙度）。
	/// Current active recording session count (maintained by RecorderManager, read by the ffmpeg binary guard).
	pub active_recording_count: std::sync::atomic::AtomicUsize,
}
