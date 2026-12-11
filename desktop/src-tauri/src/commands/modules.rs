//! 后处理模块命令 / Post-processing module commands
//!
//! 可用模块发现、社区模块的安装进度查询/安装/卸载，以及读取某个视频经后处理
//! 后各模块的输出路径。语义对应 server 模式下的模块相关 HTTP 路由。
//!
//! Discovering available modules, querying install progress of / installing /
//! uninstalling community modules, and reading the per-module output paths a
//! video produced through post-processing. Semantics mirror the module-related
//! HTTP routes in server mode.

use super::{CmdResult, map_err};
use crate::state::DesktopState;
use std::sync::Arc;
use tauri::State;

use stripchat_recorder_lib::{
	core::emitter::EmitterExt,
	postprocess::{RegistryModule, community},
};

/// 发现并列出可用的后处理模块（在 blocking 线程中扫描，任务失败时返回空列表）。
///
/// Discover and list available post-processing modules (scanned on a blocking
/// thread; an empty list is returned if the task fails).
#[tauri::command]
pub async fn list_modules() -> CmdResult<serde_json::Value> {
	let modules = tokio::task::spawn_blocking(
		stripchat_recorder_lib::postprocess::pipeline::discover_modules,
	)
	.await
	.unwrap_or_default();
	Ok(serde_json::to_value(modules).unwrap())
}

// ─── 社区模块 / Community Modules ────────────────────────────────────────────

/// 获取当前正在安装的社区模块列表（模块 ID → 已下载字节数）。
/// Get the list of currently in-progress community module installs (module ID → downloaded bytes).
///
/// Params：
/// - `state` (`State<'_, DesktopState>`)：桌面端全局状态 / Desktop global state
#[tauri::command]
pub async fn get_install_tasks(state: State<'_, DesktopState>) -> CmdResult<serde_json::Value> {
	let tasks: std::collections::HashMap<String, u64> =
		state.app_state.install_tasks.read().clone();
	Ok(serde_json::to_value(tasks).unwrap())
}

/// 安装指定社区模块（下载 + sha256 校验 + 写入 modules/ 目录）。
/// 安装完成或失败后推送事件 `community-module-install-done`。
///
/// Install a community module (download + sha256 verify + write to modules/).
/// Pushes event `community-module-install-done` on completion or failure.
///
/// Params：
/// - `module` (`RegistryModule`)：社区注册表中的模块条目 /
///   Module entry from the community registry
/// - `state` (`State<'_, DesktopState>`)：桌面端全局状态 / Desktop global state
#[tauri::command]
pub async fn install_community_module(
	module: RegistryModule,
	state: State<'_, DesktopState>,
) -> CmdResult<serde_json::Value> {
	let settings = state.app_state.get_settings();
	let proxy_url = settings.community_proxy_url.clone();
	let mirror_url = settings.community_mirror_url.clone();
	let emitter = Arc::clone(&state.emitter);
	let module_id = module.id.clone();
	let app_state = Arc::clone(&state.app_state);
	let app_state2 = Arc::clone(&state.app_state);

	// 写入安装任务表，记录初始已下载字节数为 0 / Record install task with 0 downloaded bytes
	app_state.install_tasks.write().insert(module_id.clone(), 0);

	let result = community::install_module(&module, proxy_url, mirror_url, |downloaded, total| {
		// 更新内存中的已下载字节数 / Update in-memory downloaded bytes
		app_state2
			.install_tasks
			.write()
			.insert(module_id.clone(), downloaded);

		let pct = if total > 0 {
			(downloaded as f64 / total as f64 * 100.0).min(100.0)
		} else {
			-1.0
		};
		emitter.emit(
			"community-module-download-progress",
			&serde_json::json!({
				"moduleId": module_id,
				"downloaded": downloaded,
				"total": total,
				"pct": pct,
			}),
		);
	})
	.await;

	// 无论成功失败都从任务表中删除 / Remove from task map regardless of outcome
	app_state.install_tasks.write().remove(&module.id);

	match result {
		Ok(()) => {
			state.emitter.emit(
				"community-module-install-done",
				&serde_json::json!({ "moduleId": module.id, "success": true }),
			);
			Ok(serde_json::json!({ "ok": true }))
		}
		Err(e) => {
			tracing::error!(
				"community module install failed: id={} error={}",
				module.id,
				e
			);
			state.emitter.emit(
				"community-module-install-done",
				&serde_json::json!({ "moduleId": module.id, "success": false, "error": e.to_string() }),
			);
			Err(e.to_string())
		}
	}
}

/// 卸载指定社区模块（从 modules/ 目录删除对应可执行文件）。
/// 幂等操作：若模块未安装，静默成功。
///
/// Uninstall a community module (remove the executable from modules/ directory).
/// Idempotent: silently succeeds if the module is not installed.
///
/// Params：
/// - `module_id` (`String`)：要卸载的模块 ID / ID of the module to uninstall
#[tauri::command]
pub async fn uninstall_community_module(module_id: String) -> CmdResult<serde_json::Value> {
	tokio::task::spawn_blocking(move || community::uninstall_module(&module_id))
		.await
		.map_err(|e| e.to_string())?
		.map_err(map_err)?;
	Ok(serde_json::json!({ "ok": true }))
}

// ─── 模块输出 / Module Outputs ───────────────────────────────────────────────

/// 获取模块输出路径 / Get module output paths
///
/// Params：
/// - `path` (`String`)：视频文件路径 / Video file path
/// - `state` (`State<'_, DesktopState>`)：桌面端全局状态 / Desktop global state
#[tauri::command]
pub async fn get_module_outputs(
	path: String,
	state: State<'_, DesktopState>,
) -> CmdResult<serde_json::Value> {
	let video_path = std::path::PathBuf::from(&path);
	let app_state = Arc::clone(&state.app_state);
	let outputs = tokio::task::spawn_blocking(move || {
		// 函数签名 / Signature:
		// extract_verified_module_outputs(pp_execution: Option<&[PpExecutionEntry]>)
		// read_meta 直接返回 Option<VideoMeta> / read_meta directly returns Option<VideoMeta>
		let pp_execution = stripchat_recorder_lib::recording::meta::read_meta(&video_path)
			.and_then(|m| m.pp_execution);
		let entries_ref = pp_execution.as_deref();
		stripchat_recorder_lib::recording::meta::extract_verified_module_outputs(entries_ref)
	})
	.await
	.map_err(|e| e.to_string())?;
	let _ = app_state;
	Ok(serde_json::to_value(outputs).unwrap())
}
