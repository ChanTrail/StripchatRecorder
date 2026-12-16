//! Stripchat Recorder 库 crate 根模块 / Stripchat Recorder Library Crate Root
//!
//! 仅支持 Server 模式（HTTP API + SSE），通过命令行参数或环境变量指定监听端口。
//! Only supports Server mode (HTTP API + SSE); listen port is specified via CLI arg or env var.

pub mod config;
pub mod core;
pub mod ech;
pub mod ffmpeg;
pub mod locale;
pub mod platform;
pub mod postprocess;
pub mod recording;
pub mod relay;
pub mod server;
pub mod system;
pub mod update;
pub mod watcher;

/// 应用程序主入口：从命令行参数或环境变量读取端口，启动 HTTP Server 模式。
///
/// Port resolution order:
/// 1. First CLI argument (e.g. `./StripchatRecorder-Server 3030`)
/// 2. `PORT` environment variable
/// 3. `server_port` field in `config/settings.json`
/// 4. Default: 3030
pub fn run() {
	// Windows 控制台自愈：更新重启链路上 stdio 可能是 NUL 复制（控制台窗口
	// 存在却没有输出）——必须在任何输出发生前重绑 / Windows console
	// self-healing: on the update-restart chain stdio can be NUL copies
	// (console window present yet no output) — must rebind before any output
	#[cfg(windows)]
	platform::console::heal_console_if_needed();

	// 更新重启时延迟等待旧进程释放端口
	// When restarting after an update, wait for the old process to free the port
	if let Ok(ms_str) = std::env::var("STRIPCHAT_RESTART_DELAY_MS")
		&& let Ok(ms) = ms_str.parse::<u64>()
	{
		std::thread::sleep(std::time::Duration::from_millis(ms));
	}

	// 更新重启后的收尾：清理 updater 留下的 workspace（含 updater 二进制自身——
	// 它在 Windows 上运行时无法自删）。updater 此时已退出，删除无竞争。
	// Post-update-restart follow-up: clean the workspace the updater left behind
	// (including the updater binary itself — it cannot delete itself while running
	// on Windows). The updater has exited by now, so deletion is race-free.
	update::cleanup_update_workspace();

	// 解析端口：CLI 参数 > 环境变量 > 配置文件 > 默认值
	// Resolve port: CLI arg > env var > config file > default
	// 只读 settings.json 取端口，不为此构造完整 AppState（避免重复初始化的副作用）；
	// 完整状态只在 run_server 中构造一次。
	// Read only settings.json for the port instead of building a full AppState (avoids
	// duplicate initialization side effects); the full state is built once in run_server.
	let port: u16 = std::env::args()
		.nth(1)
		.and_then(|s| s.parse().ok())
		.or_else(|| std::env::var("PORT").ok().and_then(|s| s.parse().ok()))
		.or_else(|| Some(config::app_state::AppState::load_settings_from_disk().server_port))
		.unwrap_or(3030);

	let rt = tokio::runtime::Runtime::new().expect("Failed to create tokio runtime");
	rt.block_on(server::router::run_server(port));
}
