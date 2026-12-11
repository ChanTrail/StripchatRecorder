//! 录制主循环与分片下载子模块：播放清单轮询与分片执行解耦。
//! 主循环只做三件事——轮询清单、缺口检测、把新分片入队；分片本体由
//! 信号量有界的后台任务完成（下载→init→转码→有序写入 m3u8→回报），
//! 因此轮询节奏只受清单拉取耗时约束，分片慢/个别失败不再拖慢滑窗
//! 快照密度（窗口仅 ~3 条时，这是不被甩出窗口的关键）。
//! Recording main-loop and segment-download submodule: playlist polling
//! decoupled from segment execution. The main loop only polls playlists,
//! detects window gaps and enqueues new segments; the segment body is
//! handled by semaphore-bounded background jobs (download → init →
//! convert → sorted m3u8 insert → report), so poll cadence is bound only
//! by playlist-fetch latency — slow segments or isolated failures can no
//! longer stretch the snapshot cadence (decisive when the window is ~3
//! entries).
//!
//! 子模块划分 / Submodule layout:
//! - `main_loop`：录制主循环（`RecorderManager::recording_loop`）与轮询节拍常量 /
//!   the recording main loop and its cadence constants
//! - `polling`：播放清单轮询/轮间预取、滑窗缺口检测与新分片派发 /
//!   playlist polling/prefetch, window-gap detection and segment dispatch
//! - `segment`：分片任务生命周期（入队快照、时间轴登记簿、任务回报与任务本体）/
//!   segment-job lifecycle (snapshots, timeline ledger, reports, job body)
//! - `init_cache`：按 URL 去重的共享 init 段缓存 / per-URL deduplicated shared init cache
//! - `refresh`：清单 URL 预热刷新与响应式刷新编排 /
//!   warm and reactive playlist-URL refresh orchestration
//! - `stats`：实时统计落盘与前端事件上报 / live-stats persistence and frontend events

mod init_cache;
mod main_loop;
mod polling;
mod refresh;
mod segment;
mod stats;
