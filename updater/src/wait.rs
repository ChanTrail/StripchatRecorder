//! 进程退出等待与文件锁释放探测。
//! Process-exit waiting and file-lock release probing.
//!
//! 替换文件前必须确保：1) 主程序进程已退出；2) 待覆盖的文件不再被任何进程锁定。
//! 后者主要针对 Windows——运行中的 exe 无法被覆盖写入（残留的模块进程、
//! 同目录第二个 server 实例等场景）。
//!
//! Before replacing files we must ensure: 1) the main app process has exited;
//! 2) the files to overwrite are no longer locked by any process. The latter
//! mostly matters on Windows — a running exe cannot be overwritten (orphaned
//! module processes, a second server instance in the same directory, ...).

use std::path::Path;
use std::time::{Duration, Instant};

use crate::log::Log;
use crate::ulog;

/// 等待目标进程退出的最长时长 /
/// Maximum time to wait for the target process to exit
const PID_WAIT_TIMEOUT: Duration = Duration::from_secs(60);

/// 探测间隔 /
/// Probe interval
const POLL_INTERVAL: Duration = Duration::from_millis(150);

/// 等待指定进程退出（带超时）。
/// Wait for the given process to exit, with a timeout.
///
/// 返回 true 表示进程已退出；false 表示超时（调用方应继续尝试，
/// 后续文件锁探测与复制回退仍能兜底）。
/// Returns true when the process has exited; false on timeout (callers should
/// still proceed — the file-lock probing and copy fallbacks remain as a safety net).
///
/// Params：
/// - `pid` (`u32`)：目标进程号 / Target process id
/// - `log` (`&mut Log`)：日志 / Logger
pub fn wait_for_exit(pid: u32, log: &mut Log) -> bool {
	let deadline = Instant::now() + PID_WAIT_TIMEOUT;
	loop {
		if !process_alive(pid) {
			ulog!(log, "process {} exited", pid);
			return true;
		}
		if Instant::now() >= deadline {
			ulog!(
				log,
				"WARN: process {} still alive after {:?}, proceeding anyway",
				pid,
				PID_WAIT_TIMEOUT
			);
			return false;
		}
		std::thread::sleep(POLL_INTERVAL);
	}
}

/// 等待所有目标文件可写（即不再被锁定），带超时；逐个返回仍锁定的文件。
/// Wait until every target file is writable (i.e. no longer locked), with a
/// timeout; returns the files still locked when the timeout expires.
///
/// 可写性探测用「以写权限打开」实现——不会修改文件内容（不设置 truncate）。
/// The writability probe opens the file with write access — this does not
/// modify the content (no truncate flag).
///
/// Params：
/// - `files` (`&[std::path::PathBuf]`)：待探测的文件绝对路径 / Files to probe
/// - `timeout` (`Duration`)：最长等待时长 / Maximum wait duration
/// - `log` (`&mut Log`)：日志 / Logger
pub fn wait_for_unlock(
	files: &[std::path::PathBuf],
	timeout: Duration,
	log: &mut Log,
) -> Vec<std::path::PathBuf> {
	let deadline = Instant::now() + timeout;
	loop {
		let locked: Vec<_> = files
			.iter()
			.filter(|f| !file_writable(f))
			.cloned()
			.collect();
		if locked.is_empty() {
			return Vec::new();
		}
		if Instant::now() >= deadline {
			ulog!(
				log,
				"WARN: {} file(s) still locked after {:?}, falling back to rename-copy",
				locked.len(),
				timeout
			);
			return locked;
		}
		std::thread::sleep(POLL_INTERVAL);
	}
}

/// 探测文件是否能以写方式打开（文件不存在视为可写——反正要新建）/
/// Probe whether a file can be opened for writing. A non-existent file counts
/// as writable — it will simply be created.
///
/// Params：
/// - `path` (`&Path`)：文件路径 / File path
fn file_writable(path: &Path) -> bool {
	if !path.exists() {
		return true;
	}
	std::fs::OpenOptions::new().write(true).open(path).is_ok()
}

/// 进程存活探测（平台相关）/
/// Platform-specific process liveness probe
///
/// Params：
/// - `pid` (`u32`)：进程号 / Process id
#[cfg(windows)]
pub(crate) fn process_alive(pid: u32) -> bool {
	use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
	use windows_sys::Win32::System::Threading::{
		GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
	};
	unsafe {
		let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
		if handle.is_null() {
			// 打不开通常意味着进程已退出（或权限不足——按退出处理，
			// 后续文件锁探测仍是真实约束）/
			// Failure to open usually means the process is gone (or access
			// denied — treated as gone; the file-lock probe remains the real gate)
			return false;
		}
		let mut code: u32 = 0;
		let ok = GetExitCodeProcess(handle, &mut code);
		CloseHandle(handle);
		ok != 0 && code == STILL_ACTIVE as u32
	}
}

/// 进程存活探测（unix：`kill(pid, 0)` 仅探测不发送信号）/
/// Process liveness probe on unix via `kill(pid, 0)` — probes without signalling
///
/// Params：
/// - `pid` (`u32`)：进程号 / Process id
#[cfg(unix)]
pub(crate) fn process_alive(pid: u32) -> bool {
	let ret = unsafe { libc::kill(pid as libc::pid_t, 0) };
	if ret == 0 {
		return true;
	}
	// EPERM 表示进程存在但属于其他用户——也算活着 /
	// EPERM means the process exists but belongs to another user — still alive
	std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}
