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

	// 取 segment_merge 节点的自定义输出目录（若已配置）
	// Take the segment_merge node's custom output directory (if configured)
	let merge_dir = {
		let pipeline = state.app_state.get_pipeline();
		pipeline
			.nodes
			.iter()
			.find(|n| {
				(n.module_id
					== stripchat_recorder_lib::postprocess::pipeline::SEGMENT_MERGE_MODULE_ID)
					&& n.enabled
			})
			.and_then(|n| n.params.get("output_dir"))
			.and_then(|v| v.as_str())
			.filter(|s| !s.is_empty())
			.map(|s| s.to_string())
	};

	let result = tokio::task::spawn_blocking(move || {
		get_disk_space_entries(&output_dir, merge_dir.as_deref())
	})
	.await
	.map_err(|e| e.to_string())?;

	Ok(serde_json::to_value(result).unwrap())
}

/// 获取系统信息：CPU 逻辑核数，以及并发上限（核数 × 2，至少为 1）。
///
/// Get system info: the logical CPU count and the concurrency caps
/// (cores × 2, at least 1).
#[tauri::command]
pub async fn get_system_info() -> CmdResult<serde_json::Value> {
	let cpu_count = std::thread::available_parallelism()
		.map(|n| n.get())
		.unwrap_or(1);
	let cap = (cpu_count * 2).max(1);
	Ok(serde_json::json!({
		"cpuCount": cpu_count,
		"maxPpConcurrentCap": cap,
		"maxConcurrentCap": cap,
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
