//! Windows 控制台自愈（仅 Windows 编译）。
//! Windows console self-healing (Windows-only build).
//!
//! 更新重启链路上，updater 以 DETACHED_PROCESS 分离运行且 stdio 为 NUL——
//! 即使它用 CREATE_NEW_CONSOLE 拉起新主程序，Rust std 的 stdio 继承也只会把
//! NUL 设备句柄复制下去：控制台窗口存在，但 stdout/stderr 写到虚空，
//! 用户看到"程序在跑但没有任何输出"（实证：GetConsoleMode 失败、
//! 屏幕缓冲区无内容）。
//!
//! 自愈策略（进程启动最早阶段执行）：
//! 1. 无控制台窗口则 AllocConsole 分配一个；
//! 2. 逐句柄判定 stdout/stderr——仅当句柄无效，或类型为字符设备却不是
//!    控制台屏幕缓冲区（即 NUL 重定向）时，才打开 CONOUT$ 重绑。
//!    磁盘文件与管道重定向（用户显式 `app > log` / `app | tee`）绝不劫持；
//!    已经是控制台的句柄原样保留。
//!
//! On the update-restart chain the updater runs detached (DETACHED_PROCESS)
//! with NUL stdio — even when it launches the new app with CREATE_NEW_CONSOLE,
//! Rust std's stdio inheritance merely copies the NUL device handles down:
//! a console window exists, but stdout/stderr write into the void and the user
//! sees "the app runs but prints nothing" (empirically: GetConsoleMode fails
//! and the screen buffer stays empty).
//!
//! Healing strategy (runs at the earliest startup stage):
//! 1. AllocConsole when no console window exists;
//! 2. Per-handle verdict for stdout/stderr — only when the handle is invalid,
//!    or is a character device that is not a console screen buffer (i.e. a NUL
//!    redirection), open CONOUT$ and rebind. Disk-file and pipe redirections
//!    (explicit `app > log` / `app | tee`) are never hijacked; handles that
//!    already are consoles are left untouched.

#![cfg(windows)]

use std::ffi::c_void;

type Hw = *mut c_void;

unsafe extern "system" {
	fn GetConsoleWindow() -> Hw;
	fn AllocConsole() -> i32;
	fn GetStdHandle(n: u32) -> Hw;
	fn SetStdHandle(n: u32, h: Hw) -> i32;
	fn GetFileType(h: Hw) -> u32;
	fn GetLastError() -> u32;
	fn CreateFileW(
		name: *const u16,
		access: u32,
		share: u32,
		sa: Hw,
		disp: u32,
		flags: u32,
		tmpl: Hw,
	) -> Hw;
	fn GetConsoleScreenBufferInfo(h: Hw, info: *mut u8) -> i32;
}

const STD_OUTPUT: u32 = -11i32 as u32;
const STD_ERROR: u32 = -12i32 as u32;
const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
const FILE_SHARE_RW: u32 = 0x3;
const OPEN_EXISTING: u32 = 3;
const FILE_TYPE_DISK: u32 = 0x0001;
const FILE_TYPE_CHAR: u32 = 0x0002;
const FILE_TYPE_PIPE: u32 = 0x0003;

/// 判定句柄是否为真正的控制台屏幕缓冲区 / Whether the handle is a genuine
/// console screen buffer
///
/// Params：
/// - `h` (`Hw`)：待判定句柄 / Handle to test
unsafe fn is_console_handle(h: Hw) -> bool {
	if h.is_null() {
		return false;
	}
	// CONSOLE_SCREEN_BUFFER_INFO 为 22 字节，给足对齐余量 /
	// CONSOLE_SCREEN_BUFFER_INFO is 22 bytes; allocate with alignment slack
	let mut buf = [0u8; 64];
	unsafe { GetConsoleScreenBufferInfo(h, buf.as_mut_ptr()) != 0 }
}

/// 执行控制台自愈。在 `run()` 的最开头调用——此时还没有任何输出发生，
/// 重绑句柄对后续全部 println!/tracing 生效。
/// Perform console self-healing. Called at the very top of `run()` — no
/// output has happened yet, so rebinding handles benefits all subsequent
/// println!/tracing.
pub fn heal_console_if_needed() {
	unsafe {
		// 1. 无控制台窗口则分配（覆盖 updater 未加 CREATE_NEW_CONSOLE 的路径）/
		// Allocate a console window when none exists (covers paths where the
		// updater did not use CREATE_NEW_CONSOLE)
		let had_console = !GetConsoleWindow().is_null();
		if !had_console {
			AllocConsole();
		}

		// 2. 句柄级重绑 / Handle-level rebinding
		let conout: Vec<u16> = "CONOUT$\0".encode_utf16().collect();
		for std_h in [STD_OUTPUT, STD_ERROR] {
			let cur = GetStdHandle(std_h);
			// 已是控制台：正常运行（终端/双击）——不动 /
			// Already a console: normal run (terminal/double-click) — untouched
			if is_console_handle(cur) {
				continue;
			}
			// 磁盘/管道：用户显式重定向——绝不劫持 /
			// Disk/pipe: explicit user redirection — never hijacked
			if !cur.is_null() {
				let t = GetFileType(cur);
				if t == FILE_TYPE_DISK || t == FILE_TYPE_PIPE {
					continue;
				}
				// 其余字符设备（NUL 即 FILE_TYPE_CHAR 且非控制台）才进入重绑；
				// 非 CHAR 的未知类型保守不动 / Only the remaining character
				// devices (NUL being FILE_TYPE_CHAR and non-console) proceed to
				// rebinding; unknown non-CHAR types are conservatively left alone
				if t != FILE_TYPE_CHAR {
					continue;
				}
			}
			// 无效句柄或 NUL：重绑到本进程控制台 /
			// Invalid handle or NUL: rebind to this process's console
			let h = CreateFileW(
				conout.as_ptr(),
				GENERIC_READ | GENERIC_WRITE,
				FILE_SHARE_RW,
				core::ptr::null_mut(),
				OPEN_EXISTING,
				0,
				core::ptr::null_mut(),
			);
			// CreateFile 失败返回 INVALID_HANDLE_VALUE(-1) 而非 NULL /
			// CreateFile failure returns INVALID_HANDLE_VALUE(-1), not NULL
			if !h.is_null() && h as isize != -1 {
				SetStdHandle(std_h, h);
			} else {
				let _ = GetLastError(); // 失败保持原状（最差不过是修复前的行为）/ failure keeps the status quo (no worse than pre-fix)
			}
		}
	}
}
