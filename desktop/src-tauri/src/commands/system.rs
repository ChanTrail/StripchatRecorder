//! 系统信息命令 / System information commands
//!
//! 磁盘空间、CPU 与并发上限、进程资源占用快照以及后端依赖服务状态探测。
//! 语义对应 server 模式下的磁盘/系统信息、`/api/process-usage` 与
//! `/api/service-status` 等 HTTP 路由。
//!
//! Disk space, CPU count and concurrency caps, process resource-usage
//! snapshots, and backend dependency service-status probes. Semantics mirror
//! the disk/system-info, `/api/process-usage` and `/api/service-status` HTTP
//! routes in server mode.

use super::CmdResult;
use crate::state::DesktopState;
use tauri::State;

use stripchat_recorder_lib::system::disk::get_disk_space_entries;

/// 获取输出目录（以及已启用的 segment_merge 节点自定义输出目录）所在磁盘的空间信息。
///
/// Get disk space info for the output directory (and for the enabled
/// segment_merge node's custom output directory, if configured).
///
/// Params：
/// - `state` (`State<'_, DesktopState>`)：桌面端全局状态 / Desktop global state
#[tauri::command]
pub async fn get_disk_space(state: State<'_, DesktopState>) -> CmdResult<serde_json::Value> {
	let settings = state.app_state.get_settings();
	let output_dir = settings.output_dir.clone();

	// 已启用 segment_merge 节点的自定义输出目录（解析逻辑在 PipelineConfig 统一实现，
	// 含 trim——此前 Desktop 漏掉 trim，纯空白 output_dir 会产生垃圾路径）
	// Custom output dir of the enabled segment_merge node (resolution unified on
	// PipelineConfig, including trim — the desktop previously missed trimming, so a
	// whitespace-only output_dir produced a garbage path)
	let merge_dir = state
		.app_state
		.get_pipeline()
		.enabled_segment_merge_output_dir();

	let result = tokio::task::spawn_blocking(move || {
		get_disk_space_entries(&output_dir, merge_dir.as_deref())
	})
	.await
	.map_err(|e| e.to_string())?;

	Ok(serde_json::to_value(result).unwrap())
}

/// 获取系统信息：CPU 逻辑核数及后处理并发上限。
///
/// 与 Server 端一致：上限 = 逻辑核数（与后端 `resolve_concurrency` 的钳制一致，
/// 此前 Desktop 错用核数 × 2 导致 UI 允许设置超出实际生效值的并发）；残留的
/// `maxConcurrentCap` 字段一并移除（前端从未消费）。
///
/// Get system info: the logical CPU count and the pp concurrency cap.
///
/// Consistent with the server: cap = logical core count (matching the backend
/// `resolve_concurrency` clamp — the desktop previously used cores × 2, letting
/// the UI accept concurrency values beyond what actually takes effect); the
/// leftover `maxConcurrentCap` field is removed (never consumed by the frontend).
#[tauri::command]
pub async fn get_system_info() -> CmdResult<serde_json::Value> {
	let cpu_count = std::thread::available_parallelism()
		.map(|n| n.get())
		.unwrap_or(1);
	Ok(serde_json::json!({
		"cpuCount": cpu_count,
		"maxPpConcurrentCap": cpu_count.max(1),
	}))
}

// ─── 资源占用 / Resource usage ───────────────────────────────────────────────

/// 返回本进程及其全部后代（ffmpeg、后处理模块及其子进程等）的 CPU/内存
/// 快照（与 `GET /api/process-usage` 等价）。单次调用内部跨一个 CPU 差分
/// 采样窗口（约 450ms）。
///
/// Returns a CPU/memory snapshot of this process plus every descendant
/// (ffmpeg, post-process modules and their children, ...) — equivalent to
/// `GET /api/process-usage`. One call spans a CPU differential sampling
/// window (~450 ms) internally.
#[tauri::command]
pub async fn process_usage() -> CmdResult<serde_json::Value> {
	let snapshot = stripchat_recorder_lib::system::process::collect_process_usage().await;
	serde_json::to_value(snapshot).map_err(|e| e.to_string())
}

// ─── 服务状态 / Service status ───────────────────────────────────────────────

/// 并行探测后端各依赖的连通性与延时（与 `GET /api/service-status` 等价）。
/// `skip_mirrored` 为非 0 时跳过走镜像的一次性条目（前端首轮全量探测后
/// 改走此参，省流量）。前端传 `{ skip_mirrored: 1 }`，数值型实参。
///
/// Parallel connectivity+latency probes of backend dependencies —
/// equivalent to `GET /api/service-status`. A non-zero `skip_mirrored`
/// skips the one-shot mirror-routed items (the frontend switches to this
/// after the first full round to save traffic). The frontend passes
/// `{ skip_mirrored: 1 }` — a numeric argument.
///
/// Params：
/// - `state` (`State<'_, DesktopState>`)：桌面端全局状态 / Desktop global state
/// - `skip_mirrored` (`Option<i64>`)：非 0 时跳过走镜像的一次性条目 /
///   Non-zero skips the one-shot mirror-routed items
#[tauri::command(rename_all = "snake_case")]
pub async fn service_status(
	state: State<'_, DesktopState>,
	skip_mirrored: Option<i64>,
) -> CmdResult<serde_json::Value> {
	let resp = stripchat_recorder_lib::server::routes::status::collect_service_status(
		&state.app_state,
		matches!(skip_mirrored, Some(v) if v != 0),
	)
	.await;
	serde_json::to_value(resp).map_err(|e| e.to_string())
}
