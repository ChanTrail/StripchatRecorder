//! 文件系统浏览命令 / File system browser commands
//!
//! 为前端的目录/文件选择器提供列目录、列驱动器与新建目录能力（均在 blocking
//! 线程中执行）。语义对应 server 模式下的 `fs` HTTP 路由。
//!
//! Backs the frontend directory/file picker with listing directories, listing
//! drives and creating directories (all run on blocking threads). Semantics
//! mirror the `fs` HTTP routes in server mode.

use super::CmdResult;

/// 列出目录内容；`include_files` 为 true 时同时返回文件条目（文件选择模式），
/// `exec_only` 时文件条目仅保留可执行程序 /
/// List directory contents; `include_files` also returns file entries
/// (file-picking mode), `exec_only` restricts files to executables
///
/// Params：
/// - `path` (`String`)：要列出的目录路径 / Directory path to list
/// - `include_files` (`Option<bool>`)：是否同时返回文件条目，缺省 false /
///   Whether to also return file entries; defaults to false
/// - `exec_only` (`Option<bool>`)：文件条目是否仅保留可执行程序，缺省 false /
///   Whether file entries are restricted to executables; defaults to false
#[tauri::command]
pub async fn list_dir(
	path: String,
	include_files: Option<bool>,
	exec_only: Option<bool>,
) -> CmdResult<serde_json::Value> {
	let include_files = include_files.unwrap_or(false);
	let exec_only = exec_only.unwrap_or(false);
	let result = tokio::task::spawn_blocking(move || {
		stripchat_recorder_lib::system::fs_browser::list_dir_inner(&path, include_files, exec_only)
	})
	.await
	.map_err(|e| e.to_string())?
	.map_err(|e| e.to_string())?;
	Ok(serde_json::to_value(result).unwrap())
}

/// 列出所有驱动器 / List all drives
#[tauri::command]
pub async fn list_drives() -> CmdResult<serde_json::Value> {
	let result =
		tokio::task::spawn_blocking(stripchat_recorder_lib::system::fs_browser::list_drives_inner)
			.await
			.map_err(|e| e.to_string())?
			.map_err(|e| e.to_string())?;
	Ok(serde_json::to_value(result).unwrap())
}

/// 创建目录 / Create a directory
///
/// Params：
/// - `parent` (`String`)：父目录路径 / Parent directory path
/// - `name` (`String`)：新目录名 / New directory name
#[tauri::command]
pub async fn create_dir(parent: String, name: String) -> CmdResult<serde_json::Value> {
	let result = tokio::task::spawn_blocking(move || {
		stripchat_recorder_lib::system::fs_browser::create_dir_inner(&parent, &name)
	})
	.await
	.map_err(|e| e.to_string())?
	.map_err(|e| e.to_string())?;
	Ok(serde_json::json!({ "path": result }))
}
