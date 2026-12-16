//! StripchatRecorder 独立更新程序（组装层）。
//! StripchatRecorder standalone updater (assembly layer).
//!
//! 全程接管式更新架构的协作模型——updater 干活、主程序存活展示进度：
//! 主程序只做版本检查，然后把更新交给程序目录里的本程序——复制到
//! workspace 运行（避免替换自身时的锁定问题），以 `--url` 启动后**保持
//! 运行**，轮询 workspace 里的 progress.json 向用户展示进度。本程序负责：
//!
//! 下载 zip（curl 子进程，逐 tick 上报进度+监视主进程存活）→ 解压 →
//! 上报「ready」→ 等待主程序自行退出 → 文件锁探测 → 备份 → 复制
//! （锁定文件 rename 回退）→ 失败回滚 → 重启程序 → 清理 workspace。
//!
//! The collaboration model of the full-takeover update architecture — the
//! updater does the work while the main app stays alive to display progress:
//! the main app only performs the version check, then hands the update to
//! this binary from the program directory — copied into the workspace (to
//! avoid locking itself during replacement) and launched with `--url`, after
//! which the main app **keeps running**, polling progress.json in the
//! workspace to show progress to the user. This binary handles:
//!
//! download the zip (curl subprocess, reporting progress each tick while
//! watching the main process's liveness) → extract → report "ready" → wait
//! for the main app to exit by itself → file-lock probe → backup → copy
//! (rename fallback for locked files) → rollback on failure → relaunch →
//! clean up the workspace.
//!
//! 核心语义边界 / Core semantic boundaries:
//! - **ready 之前主进程死亡 = 中止**：用户关闭或崩溃——杀掉 curl、不动
//!   任何文件、不重启任何东西（用户主动关掉的程序不应僵尸复活）
//!   main-process death before ready = abort: user closed it or it crashed —
//!   kill curl, touch nothing, relaunch nothing (a deliberately closed app
//!   must not come back zombie-like)
//! - **准备阶段失败不重启**：主程序还活得好好的，重启会拉出第二个实例
//!   prepare-phase failures never relaunch: the main app is still alive and
//!   well — relaunching would spawn a second instance
//! - **替换阶段失败必重启**：主程序已退出，回滚后必须拉起旧版本，用户
//!   绝不应面对再也起不来的程序
//!   replace-phase failures always relaunch: the main app has exited, so the
//!   rolled-back old version must be brought back up — users must never face
//!   a program that simply never comes back

// 无控制台窗口：本程序由 GUI/服务进程在后台拉起，弹窗即事故 /
// No console window: launched in the background by a GUI/service process —
// a flashing console would be a bug
#![windows_subsystem = "windows"]

mod args;
mod download;
mod extract;
mod log;
mod progress;
mod relaunch;
mod replace;
mod wait;

use std::path::PathBuf;
use std::process::ExitCode;

use args::UpdaterArgs;
use download::DownloadOutcome;
use log::Log;
use progress::ProgressWriter;

/// 更新流程的结局分类——决定重启与否与退出码 /
/// Outcome classification of the update flow — drives relaunch decisions and
/// exit codes
enum Outcome {
	/// 成功 / Success
	Success,
	/// 准备失败（下载/解压）——主程序仍存活，不得重启；workspace 由主程序
	/// 在确认本进程退出后清理 /
	/// Prepare failed (download/extract) — the main app is still alive, no
	/// relaunch; the workspace is cleaned by the main app once this process exits
	PrepareFailed,
	/// 主程序在 ready 前死亡——中止，不重启（尊重用户的关闭意图）/
	/// The main app died before ready — aborted, no relaunch (respecting the
	/// user's close intent)
	Aborted,
	/// 替换失败已回滚——主程序早已退出，必须尝试拉起旧版本 /
	/// Replace failed and rolled back — the main app has long exited, the old
	/// version must be relaunched
	ReplaceFailed,
}

/// 程序入口：解析参数 → 执行更新流程 → 按结局决定重启/清理/退出码。
/// Entry point: parse args → run the update flow → map the outcome to
/// relaunch/cleanup/exit code.
///
/// 退出码约定 / Exit code contract:
/// - 0：更新成功并已重启 / update succeeded, app relaunched
/// - 1：参数错误（未触碰任何文件，也未重启——主程序多半仍在运行）/
///   bad arguments (nothing touched, no relaunch — the app is likely still running)
/// - 2：准备失败（下载/解压；主程序仍存活，未重启——也绝不能重启）/
///   prepare failed (download/extract; the app is still alive, no relaunch —
///   there must never be one)
/// - 3：中止（主程序在 ready 前死亡；未触碰文件，未重启）/
///   aborted (the app died before ready; nothing touched, no relaunch)
/// - 4：替换失败（已回滚并尝试重启旧版本）/
///   replace failed (rolled back, old-version relaunch attempted)
fn main() -> ExitCode {
	let argv: Vec<String> = std::env::args().skip(1).collect();
	let parsed = match args::parse_args(argv.into_iter()) {
		Ok(a) => a,
		Err(e) => {
			// 参数错误时连日志路径都未必可信，尽力写默认路径 /
			// With bad args even the log path is uncertain — write to the default best-effort
			let mut log = Log::open(&std::env::temp_dir().join("stripchat-updater.log"));
			ulog!(log, "FATAL: bad arguments: {}", e);
			return ExitCode::from(1);
		}
	};
	let mut log = Log::open(&parsed.log_path);

	// panic 落日志：本程序无人值守运行且无控制台（windows 子系统 +
	// panic=abort），没有钩子的话崩溃将完全无声 /
	// Panics into the log: running unattended with no console (windows
	// subsystem + panic=abort), a crash would otherwise be totally silent
	{
		let log_path = parsed.log_path.clone();
		std::panic::set_hook(Box::new(move |info| {
			if let Ok(mut f) = std::fs::OpenOptions::new()
				.create(true)
				.append(true)
				.open(&log_path)
			{
				use std::io::Write;
				let _ = writeln!(f, "PANIC: {}", info);
			}
		}));
	}

	ulog!(
		log,
		"stripchat-updater starting, pid {}",
		std::process::id()
	);
	ulog!(log, "target={} url={}", parsed.target.display(), parsed.url);

	let progress = ProgressWriter::new(&parsed.workspace);
	let outcome = run(&parsed, &progress, &mut log);

	match outcome {
		Outcome::Success | Outcome::ReplaceFailed => {
			// 交接已完成（主程序已退出）——无论成败都必须尝试重启：
			// 成功拉起新版本；替换失败时回滚已恢复原文件，拉起可用旧版本 /
			// The handover is complete (the main app has exited) — relaunch
			// must be attempted either way: on success the new version comes
			// up; on replace failure the rollback already restored the
			// original files, so a working old version comes up
			if let Err(e) = relaunch::relaunch(
				&parsed.relaunch,
				&parsed.relaunch_args,
				parsed.delay_ms,
				Some(&parsed.workspace),
				&mut log,
			) {
				ulog!(log, "ERROR: {}", e);
			}
			// 尽力清理 workspace；updater runner 自身在 Windows 上被本进程
			// 锁定删不掉，由新进程启动时经 STRIPCHAT_UPDATE_WORKSPACE 收尾 /
			// Best-effort workspace cleanup; the updater runner itself is
			// locked by this very process on Windows — the relaunched app
			// finishes the job via STRIPCHAT_UPDATE_WORKSPACE
			clean_workspace(&parsed.workspace, &mut log);
		}
		Outcome::PrepareFailed => {
			// 主程序仍存活并监控着——它会在确认本进程退出后清理 workspace，
			// 这里什么都不做（尤其不能重启——那会拉出第二个实例）/
			// The main app is alive and monitoring — it cleans the workspace
			// once this process exits. Do nothing here (above all no relaunch —
			// that would spawn a second instance)
		}
		Outcome::Aborted => {
			// 无人善后（主程序死了，也不会重启任何东西）——尽力自清，
			// runner 副本自身删不掉，残留于系统临时目录由 OS 最终清扫 /
			// Nobody is left to clean up (the main app is dead and nothing
			// will be relaunched) — best-effort self-clean; the runner copy
			// itself cannot be deleted and stays in the system temp for the
			// OS to eventually sweep
			clean_workspace(&parsed.workspace, &mut log);
		}
	}

	match outcome {
		Outcome::Success => {
			ulog!(log, "done: success");
			ExitCode::SUCCESS
		}
		Outcome::PrepareFailed => {
			ulog!(log, "done: PREPARE FAILED");
			ExitCode::from(2)
		}
		Outcome::Aborted => {
			ulog!(log, "done: ABORTED");
			ExitCode::from(3)
		}
		Outcome::ReplaceFailed => {
			ulog!(log, "done: REPLACE FAILED");
			ExitCode::from(4)
		}
	}
}

/// 更新主流程（不含重启与清理），返回结局分类。
/// The core update flow (excluding relaunch and cleanup); returns the
/// outcome classification.
///
/// Params：
/// - `args` (`&UpdaterArgs`)：启动参数 / Startup parameters
/// - `progress` (`&ProgressWriter`)：进度写入器 / Progress writer
/// - `log` (`&mut Log`)：日志 / Logger
fn run(args: &UpdaterArgs, progress: &ProgressWriter, log: &mut Log) -> Outcome {
	// ── 1. 下载 zip 包（逐 tick 上报进度 + 主进程存活检测；主程序此刻仍
	//    存活，正在向用户展示进度）/
	// Download the zip (progress reported each tick + main-process liveness
	// detection; the main app is still alive at this point, showing progress
	// to the user)
	let package_zip = args.workspace.join("package.zip");
	match download::download_zip(
		&args.url,
		args.proxy.as_deref(),
		&package_zip,
		args.pid,
		args.sha256.as_deref(),
		progress,
		log,
	) {
		DownloadOutcome::Ok => {}
		DownloadOutcome::Failed(e) => {
			ulog!(log, "ERROR: {}", e);
			progress.error(&e, log);
			return Outcome::PrepareFailed;
		}
		DownloadOutcome::Aborted => return Outcome::Aborted,
	}

	// ── 2. 解压到 workspace/staging/，剥掉顶层包名目录（extract_zip 内部
	//    按字节粒度上报 extracting 帧）/
	// Extract into workspace/staging/, stripping the top-level package
	// directory (extract_zip reports extracting frames at byte granularity)
	let staging_dir = args.workspace.join("staging");
	let content_dir = match extract::extract_zip(&package_zip, &staging_dir, progress, log) {
		Ok(d) => d,
		Err(e) => {
			ulog!(log, "ERROR: {}", e);
			progress.error(&e, log);
			return Outcome::PrepareFailed;
		}
	};

	// ── 3. ready 前最后一次存活检查：覆盖解压窗口——若主程序在解压期间
	//    死亡，按中止处理而不是继续交接（否则被用户关掉的程序会僵尸复活）/
	// Final liveness check before ready: covers the extraction window — if
	// the main app died during extraction, abort instead of completing the
	// handover (otherwise a user-closed app would come back zombie-like)
	if !wait::process_alive(args.pid) {
		ulog!(
			log,
			"main process {} died before ready — aborting",
			args.pid
		);
		return Outcome::Aborted;
	}

	// ── 4. 上报就绪，等待主程序自行退出（它看到 ready 后会先给用户展示
	//    完成态再退出；超时也继续——文件锁探测与复制回退仍能兜底）/
	// Report ready and wait for the main app to exit by itself (upon seeing
	// ready it shows the completion state to the user before exiting; a
	// timeout is non-fatal — the file-lock probe and copy fallbacks remain)
	progress.ready(log);
	ulog!(log, "ready — waiting for main process {} to exit", args.pid);
	wait::wait_for_exit(args.pid, log);

	// ── 5. 清理上一轮更新的 .old 残留（占用进程此时多半已退出）/
	// Clean .old leftovers from previous updates (their holders have exited by now)
	replace::clean_old_leftovers(&args.target, log);

	// ── 6. 文件锁探测（超时也继续——复制阶段有 rename 回退兜底）/
	// File-lock probing (timeout is non-fatal — the rename fallback handles stragglers)
	let pairs = replace::list_targets(&content_dir, &args.target);
	if pairs.is_empty() {
		let msg = "更新包内容为空或结构异常 / staging appears empty or misplaced";
		ulog!(log, "ERROR: {}", msg);
		// 注意：这是交接后失败——主程序已退出，必须走回滚+重启路径。
		// 但此刻还没动过任何文件，直接按替换失败处理即可（replace_all
		// 的回滚对「零替换」同样是安全的空操作）/
		// Note: this is a post-handover failure — the main app has exited,
		// so the rollback+relaunch path applies. Nothing has been touched yet,
		// so treating it as a replace failure is correct (replace_all's
		// rollback is a safe no-op for zero replacements anyway)
		return Outcome::ReplaceFailed;
	}
	// 解锁等待只针对目标中已存在的文件（不存在的文件无锁可等）/
	// The unlock wait only concerns files pre-existing in the target
	// (non-existent files have no lock to wait for)
	let existing: Vec<PathBuf> = pairs
		.iter()
		.map(|(_, d)| d.clone())
		.filter(|d| d.exists())
		.collect();
	let locked = wait::wait_for_unlock(
		&existing,
		std::time::Duration::from_millis(args.unlock_wait_ms),
		log,
	);
	if !locked.is_empty() {
		ulog!(
			log,
			"{} file(s) still locked, rename fallback will engage",
			locked.len()
		);
	}

	// ── 7. 备份 + 替换（失败自动回滚）/ Backup + replace (auto-rollback on failure) ──
	let backup_dir = args.workspace.join("backup");
	match replace::replace_all(&content_dir, &args.target, &backup_dir, log) {
		Ok(()) => Outcome::Success,
		Err(e) => {
			ulog!(log, "ERROR: {}", e);
			Outcome::ReplaceFailed
		}
	}
}

/// 尽力清理 workspace 内容（保留目录壳与 updater runner 自身——
/// Windows 删不掉运行中的自己，由新进程启动后收尾）。
/// Best-effort cleanup of the workspace contents (the directory shell and
/// the updater runner itself remain — Windows cannot delete a running exe;
/// the relaunched app finishes the job).
///
/// Params：
/// - `ws` (`&std::path::Path`)：workspace 目录 / Workspace directory
/// - `log` (`&mut Log`)：日志 / Logger
fn clean_workspace(ws: &std::path::Path, log: &mut Log) {
	let self_exe = std::env::current_exe().ok();
	let Ok(entries) = std::fs::read_dir(ws) else {
		return;
	};
	for entry in entries.flatten() {
		let path = entry.path();
		if Some(&path) == self_exe.as_ref() {
			continue;
		}
		let result = if path.is_dir() {
			std::fs::remove_dir_all(&path)
		} else {
			std::fs::remove_file(&path)
		};
		match result {
			Ok(_) => ulog!(log, "cleaned {}", path.display()),
			Err(e) => ulog!(log, "WARN: cannot clean {}: {}", path.display(), e),
		}
	}
}
