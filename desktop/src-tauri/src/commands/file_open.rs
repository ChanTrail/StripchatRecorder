//! 文件打开命令 / File opening commands
//!
//! 用自定义播放器或系统默认程序打开录制文件、模块输出文件，以及在文件管理器
//! 中打开输出目录与合并产物目录。自定义播放器只接管媒体文件（见
//! `is_media_file`）。
//!
//! Opens recordings and module output files with the custom player or the
//! system default handler, and opens the output / merged-output directories in
//! the file manager. The custom player only takes over media files (see
//! `is_media_file`).

use super::CmdResult;
use crate::state::DesktopState;
use tauri::State;

/// 打开录制文件：设置中配置了自定义播放器时优先用它（路径失效返回
/// player_missing 标记），否则回落系统默认打开方式。
///
/// Open a recording file: the configured custom player wins when set
/// (a stale path returns the player_missing marker); otherwise falls back
/// to the system default handler.
///
/// Params：
/// - `path` (`String`)：录制文件路径 / Recording file path
/// - `app` (`tauri::AppHandle`)：Tauri 应用句柄 / Tauri application handle
/// - `state` (`State<'_, DesktopState>`)：桌面端全局状态 / Desktop global state
#[tauri::command]
pub async fn open_recording(
	path: String,
	app: tauri::AppHandle,
	state: State<'_, DesktopState>,
) -> CmdResult<serde_json::Value> {
	let player_path = state.app_state.get_settings().player_path;
	if !player_path.trim().is_empty() {
		stripchat_recorder_lib::relay::player::open_in_media_player(&path, &player_path)
			.map_err(|e| e.to_string())?;
	} else {
		use tauri_plugin_opener::OpenerExt;
		app.opener()
			.open_path(&path, None::<&str>)
			.map_err(|e| e.to_string())?;
	}
	Ok(serde_json::json!({ "ok": true }))
}

/// 在文件管理器中打开输出目录 / Open the output directory in the file manager
///
/// Params：
/// - `app` (`tauri::AppHandle`)：Tauri 应用句柄 / Tauri application handle
/// - `state` (`State<'_, DesktopState>`)：桌面端全局状态 / Desktop global state
#[tauri::command]
pub async fn open_output_dir(
	app: tauri::AppHandle,
	state: State<'_, DesktopState>,
) -> CmdResult<serde_json::Value> {
	use tauri_plugin_opener::OpenerExt;
	let output_dir = state.app_state.get_settings().output_dir;
	app.opener()
		.open_path(&output_dir, None::<&str>)
		.map_err(|e| e.to_string())?;
	Ok(serde_json::json!({ "ok": true }))
}

/// 在文件管理器中打开合并后视频文件夹。
/// - segment_merge 节点配置了 output_dir → 打开该目录
/// - 未配置 → 打开 settings.output_dir（分片目录，合并文件存放于此）
///
/// Open the merged video directory in the file manager.
/// - If segment_merge has an output_dir param → open that directory
/// - Otherwise → open settings.output_dir (the fragment dir, where merged files also live)
///
/// Params：
/// - `app` (`tauri::AppHandle`)：Tauri 应用句柄 / Tauri application handle
/// - `state` (`State<'_, DesktopState>`)：桌面端全局状态 / Desktop global state
#[tauri::command]
pub async fn open_merged_dir(
	app: tauri::AppHandle,
	state: State<'_, DesktopState>,
) -> CmdResult<serde_json::Value> {
	use tauri_plugin_opener::OpenerExt;

	let dir = {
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
			.unwrap_or_else(|| state.app_state.get_settings().output_dir)
	};

	// 目录不存在时提前报错，比让 opener 静默失败更友好
	// Fail early if the directory doesn't exist — better than opener silently doing nothing
	if !std::path::Path::new(&dir).exists() {
		return Err(format!("目录不存在: {}", dir));
	}

	app.opener()
		.open_path(&dir, None::<&str>)
		.map_err(|e| e.to_string())?;
	Ok(serde_json::json!({ "ok": true }))
}

/// 读取输出目录中的图片文件（base64 编码）
/// 用系统默认程序打开模块输出文件（如 contact_sheet 预览图）。
/// 通过 video_path + module_id 经 meta 解析出真实路径后调用 opener，
/// 与 open_recording 保持一致，无需 base64 转换。
///
/// Read an image file from the output directory (base64-encoded)
/// Open a module output file (e.g. contact_sheet preview image) with the system
/// default application. Resolves the real path via meta from video_path + module_id,
/// then calls opener — consistent with open_recording, no base64 conversion needed.
///
/// Params：
/// - `video_path` (`String`)：源视频文件路径 / Source video file path
/// - `module_id` (`String`)：产出该文件的模块 ID /
///   ID of the module that produced the file
/// - `app` (`tauri::AppHandle`)：Tauri 应用句柄 / Tauri application handle
/// - `state` (`State<'_, DesktopState>`)：桌面端全局状态 / Desktop global state
#[tauri::command]
pub async fn open_output_file(
	video_path: String,
	module_id: String,
	app: tauri::AppHandle,
	state: State<'_, DesktopState>,
) -> CmdResult<serde_json::Value> {
	let vp = std::path::PathBuf::from(&video_path);
	let mid = module_id;

	let real_path_str = tokio::task::spawn_blocking(move || {
		let pp_execution =
			stripchat_recorder_lib::recording::meta::read_meta(&vp).and_then(|m| m.pp_execution);
		let outputs = stripchat_recorder_lib::recording::meta::extract_verified_module_outputs(
			pp_execution.as_deref(),
		);
		outputs.get(&mid).cloned()
	})
	.await
	.map_err(|e| e.to_string())?
	.ok_or_else(|| "模块输出不存在或文件已被删除".to_string())?;

	// 自定义播放器只接管媒体文件（视频/音频）；图片等其余输出仍走系统默认程序——
	// 把 contact_sheet 预览图丢给 mpv 没有意义
	// The custom player only takes over media files (video/audio); images and
	// other outputs keep the system default handler — feeding a contact_sheet
	// preview to mpv makes no sense
	let player_path = state.app_state.get_settings().player_path;
	if !player_path.trim().is_empty() && is_media_file(&real_path_str) {
		stripchat_recorder_lib::relay::player::open_in_media_player(&real_path_str, &player_path)
			.map_err(|e| e.to_string())?;
	} else {
		use tauri_plugin_opener::OpenerExt;
		app.opener()
			.open_path(&real_path_str, None::<&str>)
			.map_err(|e| e.to_string())?;
	}

	Ok(serde_json::json!({ "ok": true }))
}

/// 按扩展名判断是否为媒体文件（决定自定义播放器是否接管）/
/// Extension check deciding whether the custom player takes over a file
///
/// Params：
/// - `path` (`&str`)：待判断的文件路径 / File path to check
fn is_media_file(path: &str) -> bool {
	/// 视为媒体文件的扩展名（小写，比较前会把实际扩展名转小写）/
	/// Extensions treated as media files (lowercase; the actual extension is
	/// lowercased before comparison)
	const MEDIA_EXTS: &[&str] = &[
		"mkv", "mp4", "m4v", "ts", "m2ts", "flv", "avi", "mov", "wmv", "webm", "mpg", "mpeg",
		"3gp", "mp3", "aac", "flac", "m4a", "wav", "ogg", "opus",
	];
	std::path::Path::new(path)
		.extension()
		.and_then(|e| e.to_str())
		.map(|e| MEDIA_EXTS.contains(&e.to_ascii_lowercase().as_str()))
		.unwrap_or(false)
}
