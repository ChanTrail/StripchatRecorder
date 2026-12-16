//! 命令行参数解析（手写，避免 clap 等重依赖）。
//! Hand-rolled CLI argument parsing (avoids heavy dependencies like clap).
//!
//! 参数协议是主程序与 updater 之间的内部契约，随 zip 同版本演进，无需兼容旧版。
//! The argument protocol is an internal contract between the main app and the
//! updater; both evolve in lockstep within the same zip, so no legacy compat.

use std::path::PathBuf;

/// updater 的完整启动参数 /
/// Complete startup parameters for the updater
#[derive(Debug)]
pub struct UpdaterArgs {
	/// 安装目录（替换目标，主程序 exe 所在目录）/
	/// Install directory (replacement target, where the main exe lives)
	pub target: PathBuf,
	/// 更新包（zip）下载地址 /
	/// Download URL of the update package (zip)
	pub url: String,
	/// 可选的下载代理地址（原样透传给 curl）/
	/// Optional download proxy (passed verbatim to curl)
	pub proxy: Option<String>,
	/// 需要等待退出的主程序进程号 /
	/// PID of the main app process to wait for before touching files
	pub pid: u32,
	/// 替换完成后要启动的主程序 exe 路径 /
	/// Path of the main exe to launch after replacement
	pub relaunch: PathBuf,
	/// 传给重启进程的启动参数 /
	/// Arguments forwarded to the relaunched process
	pub relaunch_args: Vec<String>,
	/// 更新 workspace 目录（updater 在其中下载/解压；成功后尽力清理，
	/// 残留的 updater runner 副本由重启后的主程序收尾）/
	/// Update workspace directory (the updater downloads/extracts into it;
	/// best-effort cleanup after success — the leftover updater runner copy
	//  is removed by the relaunched app)
	pub workspace: PathBuf,
	/// 通过 `STRIPCHAT_RESTART_DELAY_MS` 传给子进程的启动延迟毫秒数 /
	/// Startup delay (ms) passed to the child via `STRIPCHAT_RESTART_DELAY_MS`
	pub delay_ms: u64,
	/// 日志文件路径 /
	/// Log file path
	pub log_path: PathBuf,
	/// 文件解锁探测的最长等待毫秒数（主要供自动化测试缩短）/
	/// Max file-unlock wait in milliseconds (mostly so automated tests can shorten it)
	pub unlock_wait_ms: u64,
	/// 下载产物的期望 sha256（小写 hex；None = 主程序未取得校验文件，
	/// 降级跳过校验）/ Expected sha256 of the download (lowercase hex;
	/// None = the main app could not obtain the checksum file — degraded,
	/// verification skipped)
	pub sha256: Option<String>,
}

/// 读取 `--flag value` 的值部分，缺失时报错 /
/// Read the value part of a `--flag value` pair, erroring when absent
fn next_value(args: &mut impl Iterator<Item = String>, flag: &str) -> Result<String, String> {
	args.next()
		.ok_or_else(|| format!("{} 缺少值 / missing value", flag))
}

/// 解析命令行参数。协议：
/// Parse the command line. Protocol:
///
/// ```text
/// StripchatRecorderUpdater --target DIR --url URL [--proxy URL] --pid N
///                   --relaunch EXE --workspace DIR
///                   [--delay-ms N] [--log PATH] [--unlock-wait-ms N] [--sha256 HEX]
///                   [-- args...]
/// ```
///
/// Params：
/// - `args` (`impl Iterator<Item = String>`)：不含程序名的参数迭代器 /
///   Argument iterator without the program name
///
/// 返回：成功为结构化参数；缺参/非法为错误说明字符串 /
/// Returns structured args on success, or an error description string
pub fn parse_args(mut args: impl Iterator<Item = String>) -> Result<UpdaterArgs, String> {
	let mut target = None;
	let mut url = None;
	let mut proxy = None;
	let mut pid = None;
	let mut relaunch = None;
	let mut workspace = None;
	let mut delay_ms: u64 = 2000;
	let mut log_path = None;
	let mut unlock_wait_ms: u64 = 15000;
	let mut sha256 = None;
	let mut relaunch_args = Vec::new();

	while let Some(arg) = args.next() {
		match arg.as_str() {
			"--target" => target = Some(PathBuf::from(next_value(&mut args, "--target")?)),
			"--url" => url = Some(next_value(&mut args, "--url")?),
			"--proxy" => proxy = Some(next_value(&mut args, "--proxy")?),
			"--pid" => {
				let v = next_value(&mut args, "--pid")?;
				pid = Some(
					v.parse::<u32>()
						.map_err(|e| format!("--pid 非法 / invalid: {}", e))?,
				);
			}
			"--relaunch" => relaunch = Some(PathBuf::from(next_value(&mut args, "--relaunch")?)),
			"--workspace" => workspace = Some(PathBuf::from(next_value(&mut args, "--workspace")?)),
			"--delay-ms" => {
				let v = next_value(&mut args, "--delay-ms")?;
				delay_ms = v
					.parse::<u64>()
					.map_err(|e| format!("--delay-ms 非法 / invalid: {}", e))?;
			}
			"--log" => log_path = Some(PathBuf::from(next_value(&mut args, "--log")?)),
			"--unlock-wait-ms" => {
				let v = next_value(&mut args, "--unlock-wait-ms")?;
				unlock_wait_ms = v
					.parse::<u64>()
					.map_err(|e| format!("--unlock-wait-ms 非法 / invalid: {}", e))?;
			}
			"--sha256" => {
				sha256 = Some(next_value(&mut args, "--sha256")?);
			}
			// `--` 之后的所有参数原样传给重启的主程序 /
			// Everything after `--` is forwarded verbatim to the relaunched app
			"--" => relaunch_args.extend(args.by_ref()),
			other => return Err(format!("未知参数 / unknown argument: {}", other)),
		}
	}

	let target = target.ok_or("缺少 --target / missing")?;
	let url = url.ok_or("缺少 --url / missing")?;
	let pid = pid.ok_or("缺少 --pid / missing")?;
	let relaunch = relaunch.ok_or("缺少 --relaunch / missing")?;
	let workspace = workspace.ok_or("缺少 --workspace / missing")?;
	let log_path = log_path.unwrap_or_else(|| std::env::temp_dir().join("stripchat-updater.log"));

	Ok(UpdaterArgs {
		target,
		url,
		proxy,
		pid,
		relaunch,
		relaunch_args,
		workspace,
		delay_ms,
		log_path,
		unlock_wait_ms,
		sha256,
	})
}
