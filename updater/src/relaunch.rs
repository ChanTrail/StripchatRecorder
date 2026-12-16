//! 替换完成后的新程序启动。
//! Relaunching the new app after replacement.
//!
//! 通过 `STRIPCHAT_RESTART_DELAY_MS` 环境变量让新进程在初始化前稍作等待——
//! 给旧进程遗留的 TIME_WAIT 连接与系统句柄一点完全释放的时间（主程序在
//! 监听端口/单实例注册之前会读这个变量先睡眠）。
//!
//! 控制台可见性（server 版的生命线）：
//! - Windows：updater 自身是脱离控制台的（DETACHED_PROCESS  spawn），不加旗标
//!   拉起的控制台程序将完全没有控制台。此处按目标 exe 的 PE 子系统分流——
//!   控制台程序用 `CREATE_NEW_CONSOLE` 拉起并保留默认 stdio 继承（实证：
//!   此时系统自动接好新控制台的有效句柄），GUI 程序维持 null stdio。
//! - Unix：stdio 一路继承——终端用户继续在自己的终端看输出；systemd/docker
//!   场景的日志管道也顺势延续。
//!
//! The child receives `STRIPCHAT_RESTART_DELAY_MS` so it pauses before
//! initializing — giving lingering TIME_WAIT connections and OS handles of the
//! old process time to fully release (the app reads this variable and sleeps
//! before binding ports / registering single-instance).
//!
//! Console visibility (the lifeblood of the server edition):
//! - Windows: the updater itself is detached from any console (spawned with
//!   DETACHED_PROCESS), so a console app launched without flags would get no
//!   console at all. Here the target exe's PE subsystem decides — console
//!   apps are launched with `CREATE_NEW_CONSOLE` keeping default stdio
//!   inheritance (empirically the system wires valid handles of the new
//!   console automatically), GUI apps keep null stdio.
//! - Unix: stdio is inherited all the way — terminal users keep watching
//!   output in their own terminal; systemd/docker log pipes carry over too.

use std::path::Path;
use std::process::{Command, Stdio};

use crate::log::Log;
use crate::ulog;

/// 启动新版本的主程序（分离式，不等待）。
/// Launch the new app version (detached, not awaited).
///
/// Params：
/// - `exe` (`&Path`)：主程序 exe 路径 / Path to the main exe
/// - `args` (`&[String]`)：原样转发的启动参数 / Arguments forwarded verbatim
/// - `delay_ms` (`u64`)：写入 `STRIPCHAT_RESTART_DELAY_MS` 的延迟毫秒数 /
///   Delay milliseconds written into `STRIPCHAT_RESTART_DELAY_MS`
/// - `workspace` (`Option<&Path>`)：更新 workspace 路径，经环境变量传给新进程
///   以便它启动后清理 updater 自身残留 / Update workspace path passed via env
///   var so the new process can clean up the updater binary itself
/// - `log` (`&mut Log`)：日志 / Logger
pub fn relaunch(
	exe: &Path,
	args: &[String],
	delay_ms: u64,
	workspace: Option<&Path>,
	log: &mut Log,
) -> Result<(), String> {
	ulog!(log, "relaunching: {} {:?}", exe.display(), args);

	let mut cmd = Command::new(exe);
	cmd.args(args)
		.env("STRIPCHAT_RESTART_DELAY_MS", delay_ms.to_string())
		.stdin(Stdio::null());

	// stdio 策略按平台与目标类型分化 / stdio strategy diverges by platform
	// and target type
	#[cfg(windows)]
	{
		if pe_is_console_subsystem(exe) {
			// 控制台目标：CREATE_NEW_CONSOLE + 默认 stdio 继承——分离父进程下
			// 实证子进程会自动获得新控制台的有效句柄 /
			// Console target: CREATE_NEW_CONSOLE + default stdio inheritance —
			// empirically the child automatically receives valid handles of the
			// new console even from a detached parent
			use std::os::windows::process::CommandExt;
			const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
			cmd.creation_flags(CREATE_NEW_CONSOLE);
			ulog!(
				log,
				"console-subsystem target — spawning with CREATE_NEW_CONSOLE"
			);
		} else {
			// GUI 目标：没有控制台可显示，null 重定向避免句柄悬垂 /
			// GUI target: no console to display anything in — null redirection
			// avoids dangling handles
			cmd.stdout(Stdio::null()).stderr(Stdio::null());
		}
	}
	#[cfg(not(windows))]
	{
		// Unix：输出继承到 updater 的 stdout/stderr——它们又继承自主程序，
		// 于是终端/systemd/docker 的输出目的地一路延续 /
		// Unix: output inherits the updater's stdout/stderr, which in turn
		// inherit the main app's — terminal/systemd/docker output destinations
		// carry through the whole chain
		cmd.stdout(Stdio::inherit()).stderr(Stdio::inherit());
	}

	if let Some(ws) = workspace {
		cmd.env("STRIPCHAT_UPDATE_WORKSPACE", ws);
	}

	cmd.spawn()
		.map(|child| {
			ulog!(log, "relaunch ok, pid {}", child.id());
			// 不等待子进程：updater 使命已完结，立即退出让新进程独占舞台 /
			// Not awaited: the updater's job is done — exit at once and leave
			// the stage to the new process
		})
		.map_err(|e| format!("启动失败 / relaunch failed for {}: {}", exe.display(), e))
}

/// 读取 exe 的 PE 头判断子系统类型（3=CUI 控制台，2=GUI）。
/// Parse the exe's PE header for its subsystem type (3=CUI console, 2=GUI).
///
/// 布局：0x3C 处 u32 LE 为 PE 头偏移（e_lfanew）；PE 头 = 签名4 + COFF20 +
/// 可选头，可选头内偏移 68 处 u16 即 Subsystem。
/// Layout: u32 LE at 0x3C is the PE header offset (e_lfanew); the PE header
/// is signature(4) + COFF(20) + optional header, and the u16 at offset 68
/// inside the optional header is the Subsystem.
///
/// Params：
/// - `exe` (`&Path`)：目标 exe 路径 / Target exe path
///
/// 返回：控制台子系统返回 true；解析失败保守返回 false（维持 GUI 式
/// null stdio——行为与修复前一致，不产生回退）/
/// Returns: true for the console subsystem; parse failures conservatively
/// return false (keeping GUI-style null stdio — same as the pre-fix behavior,
/// no regression)
#[cfg(windows)]
fn pe_is_console_subsystem(exe: &Path) -> bool {
	use std::io::{Read, Seek, SeekFrom};
	let parse = (|| -> Option<bool> {
		let mut f = std::fs::File::open(exe).ok()?;
		let mut buf = [0u8; 4];
		f.seek(SeekFrom::Start(0x3C)).ok()?;
		f.read_exact(&mut buf).ok()?;
		let pe_off = u32::from_le_bytes(buf) as u64;
		// 可选头 Subsystem 偏移：PE签名4 + COFF20 + 68 = 92 /
		// Subsystem offset within the optional header: PE signature(4) +
		// COFF(20) + 68 = 92
		f.seek(SeekFrom::Start(pe_off + 92)).ok()?;
		let mut sub = [0u8; 2];
		f.read_exact(&mut sub).ok()?;
		Some(u16::from_le_bytes(sub) == 3)
	})();
	parse.unwrap_or(false)
}
