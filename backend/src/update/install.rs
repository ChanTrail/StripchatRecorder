//! 更新交接状态与主流程。
//! Update handover state and the main driver.
//!
//! 全程接管式 updater 架构（server 与 desktop 便携版共用）的协作模型：
//! 1. 校验程序目录里的本地 updater 存在
//! 2. 建立 workspace，把 updater 复制进去（runner 副本——从 workspace 运行的
//!    它不再锁定安装目录里那份，更新甚至可以干净地覆盖 updater 自身）
//! 3. 以 `--url` 启动 runner——此后**本进程保持运行**，进入监控循环：
//!    轮询 workspace 里的 progress.json，把 updater 的下载/解压进度实时
//!    翻译为 SSE 事件展示给用户
//! 4. updater 上报 ready（下载解压全部完成）后，本进程才广播 Done 并退出——
//!    用户全程看得见进度，旧程序只在新版本完全就绪后才结束
//! 5. updater 上报 error（下载/解压失败）后，本进程广播 Error、清理
//!    workspace 并继续运行——此时什么都没被动过，程序安全无损
//!
//! The collaboration model of the full-takeover updater architecture (shared
//! by server and desktop portable):
//! 1. Validate the local updater next to the program binary
//! 2. Create the workspace and copy the updater into it (the runner copy —
//!    running from the workspace means it no longer locks the install-dir one,
//!    so updates can even cleanly overwrite the updater itself)
//! 3. Launch the runner with `--url` — this process then **keeps running**,
//!    entering the monitor loop: polling progress.json in the workspace and
//!    translating the updater's download/extraction progress into SSE events
//!    for the user in real time
//! 4. Only after the updater reports ready (download and extraction complete)
//!    does this process broadcast Done and exit — the user sees progress
//!    throughout, and the old program only ends once the new version is
//!    fully prepared
//! 5. When the updater reports error (download/extraction failed), this
//!    process broadcasts Error, cleans the workspace and keeps running —
//!    nothing has been touched, the app is safe and intact
//!
//! 设计取舍说明：更新包（zip）内是否携带 updater 与本流程无关——用的永远是
//! 本地这份。本地 updater 缺失是唯一的硬错误（首代新架构用户经旧版原地流程
//! 迁移后即具备；此后 zip 内的新版 updater 随替换不断刷新本地副本）。
//! Design note: whether the package zip carries an updater is irrelevant to
//! this flow — the local one is always used. A missing local updater is the
//! only hard error (first-generation users gain it through the legacy in-place
//! migration update; afterwards each update refreshes the local copy with the
//! zip's newer one).

use parking_lot::RwLock;
use serde::Serialize;
use std::sync::Arc;

/// updater 二进制文件名（按目标平台编译期确定）/
/// File name of the updater binary (compile-time per target platform)
#[cfg(windows)]
pub const UPDATER_BIN_NAME: &str = "StripchatRecorderUpdater.exe";
/// updater 二进制文件名（unix）/
/// File name of the updater binary (unix)
#[cfg(not(windows))]
pub const UPDATER_BIN_NAME: &str = "StripchatRecorderUpdater";

/// 进度文件名（与 updater `progress.rs` 的契约常量保持一致）/
/// Progress file name (kept in lockstep with the contract constant in the
/// updater's progress.rs)
const PROGRESS_FILE_NAME: &str = "progress.json";

/// 进度轮询间隔 /
/// Progress poll interval
const POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(250);

/// progress.json 心跳停滞上限：updater 在下载期间每 250ms 重写一次，
/// 超过此时长无更新即判定卡死（解压是唯一的无写入窗口，但即使机械硬盘
/// + 杀软实时扫描也以十秒计，120s 足够宽容）/
///   Heartbeat staleness limit for progress.json: the updater rewrites it every
///   250ms during download, so no update for this long means it is stuck
///   (extraction is the only write-free window, but even an HDD plus real-time
///   antivirus scanning measures in tens of seconds — 120s is generous enough)
const STALENESS_LIMIT: std::time::Duration = std::time::Duration::from_secs(120);

/// 更新交接的进度状态，通过 SSE `update-progress` 事件广播给前端。
/// Update handover progress, broadcast to the frontend via SSE
/// `update-progress`.
///
/// 状态机映射（updater progress.json → 本枚举）：
/// - downloading → Downloading（字节数与百分比实时推进）
/// - extracting → Installing（解压耗时以秒计，无细粒度进度）
/// - ready → Done（随后进程退出交接）
/// - error → Error（进程继续运行，用户可重试）
///
/// State machine mapping (updater progress.json → this enum):
/// - downloading → Downloading (byte counts and percentage advance live)
/// - extracting → Installing (extraction takes seconds, no granular progress)
/// - ready → Done (the process exits for the handover right after)
/// - error → Error (the process keeps running; the user may retry)
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum UpdateProgress {
	Idle,
	Downloading {
		downloaded: u64,
		total: u64,
		pct: Option<u8>,
		/// 瞬时下载速度（字节/秒，滑窗计算）/
		/// Instantaneous download speed (bytes/sec, sliding window)
		speed: u64,
	},
	Installing {
		extracted: u64,
		total: u64,
		pct: Option<u8>,
	},
	Done,
	Error {
		message: String,
	},
}

/// 共享的进度状态存储（RwLock 包装，多任务读写）/
/// Shared progress store (RwLock-wrapped for concurrent access)
pub type UpdateStateStore = Arc<RwLock<UpdateProgress>>;

/// 新建一份初始为 Idle 的进度状态存储 /
/// Create a new progress store initialized to Idle
pub fn new_update_state() -> UpdateStateStore {
	Arc::new(RwLock::new(UpdateProgress::Idle))
}

/// 从 progress.json 文本提取 phase 字段（手写微型解析——避免为单字段
/// 引入完整 JSON 反序列化结构；契约文件由同版本 updater 写入，形状可信）。
/// Extract the phase field from progress.json text (hand-rolled micro-parsing
/// — avoiding a full JSON deserialization structure for a single field; the
/// contract file is written by the same-version updater, so its shape is trusted).
///
/// Params：
/// - `json` (`&str`)：progress.json 内容 / progress.json content
///
/// 返回：phase 字符串切片 / The phase string slice
fn parse_phase(json: &str) -> Option<&str> {
	let key = "\"phase\":\"";
	let start = json.find(key)? + key.len();
	let end = json[start..].find('"')? + start;
	Some(&json[start..end])
}

/// 从 progress.json 文本提取 u64 字段 /
/// Extract a u64 field from progress.json text
///
/// Params：
/// - `json` (`&str`)：progress.json 内容 / progress.json content
/// - `key` (`&str`)：字段名 / Field name
fn parse_u64_field(json: &str, key: &str) -> Option<u64> {
	let pat = format!("\"{}\":", key);
	let start = json.find(&pat)? + pat.len();
	let end = json[start..]
		.find(|c: char| !c.is_ascii_digit())
		.map(|i| i + start)
		.unwrap_or(json.len());
	json[start..end].parse().ok()
}

/// 从 progress.json 文本提取 message 字符串字段（处理转义字符）/
/// Extract the message string field from progress.json text (handles escapes)
///
/// Params：
/// - `json` (`&str`)：progress.json 内容 / progress.json content
fn parse_message(json: &str) -> Option<String> {
	let key = "\"message\":\"";
	let start = json.find(key)? + key.len();
	let mut out = String::new();
	let mut chars = json[start..].chars();
	while let Some(c) = chars.next() {
		match c {
			'"' => return Some(out),
			'\\' => match chars.next() {
				Some('n') => out.push('\n'),
				Some('r') => out.push('\r'),
				Some('t') => out.push('\t'),
				Some(other) => out.push(other),
				None => break,
			},
			c => out.push(c),
		}
	}
	None
}

/// 校验本地 updater、复制 runner 到 workspace、启动并监控至交接。
/// Validate the local updater, copy the runner into the workspace, launch it
/// and monitor through the handover.
///
/// 本进程**不做**下载/解压/替换中的任何一项——全部交给 updater；本进程的
/// 职责是监控与呈现：把 progress.json 的进度实时广播给用户，在 ready 后
/// 退出完成交接，在 error/卡死/崩溃时清理现场继续运行。
/// This process performs NONE of download/extract/replace — everything belongs
/// to the updater; this process monitors and presents: broadcasting
/// progress.json updates to the user in real time, exiting for the handover
/// upon ready, and cleaning up to keep running upon error/stall/crash.
///
/// Params：
/// - `download_url` (`String`)：zip 资产下载地址（原样交给 updater）/
///   Zip asset download URL (handed to the updater verbatim)
/// - `proxy_url` (`Option<String>`)：可选代理（原样交给 updater）/
///   Optional proxy (handed to the updater verbatim)
/// - `state_store` (`UpdateStateStore`)：进度状态存储 / Progress state store
/// - `emitter` (`Arc<dyn Emitter>`)：事件广播器 / Event broadcaster
pub async fn launch_update(
	download_url: String,
	proxy_url: Option<String>,
	state_store: UpdateStateStore,
	emitter: Arc<dyn crate::core::emitter::Emitter>,
) {
	use crate::core::emitter::EmitterExt;

	macro_rules! emit_state {
		($s:expr) => {{
			*state_store.write() = $s.clone();
			emitter.emit("update-progress", &$s);
		}};
	}

	macro_rules! bail {
		($msg:expr) => {{
			let e = UpdateProgress::Error {
				message: $msg.to_string(),
			};
			emit_state!(e);
			return;
		}};
	}

	// ── 1. 定位安装目录与本地 updater /
	// Resolve the install directory and the local updater ──
	let exe_path = match std::env::current_exe() {
		Ok(p) => p,
		Err(e) => bail!(format!(
			"无法获取当前可执行文件路径 / cannot resolve current exe path: {}",
			e
		)),
	};
	let exe_dir = match exe_path.parent() {
		Some(d) => d.to_path_buf(),
		None => bail!("无法获取可执行文件所在目录 / cannot resolve exe directory"),
	};
	let local_updater = exe_dir.join(UPDATER_BIN_NAME);
	if !local_updater.is_file() {
		bail!(format!(
			"程序目录缺少更新程序 {}，无法执行更新（请重新安装）/ updater binary {} missing from the program directory; cannot update (please reinstall)",
			UPDATER_BIN_NAME, UPDATER_BIN_NAME
		));
	}

	// ── 2. 建立 workspace（系统临时目录；错误路径靠 TempDir drop 自动清理，
	//    交接路径 persist 转交 updater/重启后的新进程清理）/
	// Create the workspace in the system temp (error paths rely on TempDir's
	// drop for automatic cleanup; the handover path persists it for the
	// updater / the relaunched process)
	let workspace = match tempfile::Builder::new()
		.prefix("stripchat-update-")
		.tempdir()
	{
		Ok(w) => w,
		Err(e) => bail!(format!(
			"创建更新临时目录失败 / workspace creation failed: {}",
			e
		)),
	};

	// ── 3. 复制 updater 为 runner（从 workspace 运行——这样替换阶段它不占
	//    安装目录里那份的锁，updater 二进制自身也能被干净覆盖）/
	// Copy the updater as the runner (running from the workspace — so it does
	// not hold a lock on the install-dir copy during replacement, letting even
	// the updater binary itself be cleanly overwritten)
	let runner = workspace.path().join(UPDATER_BIN_NAME);
	if let Err(e) = std::fs::copy(&local_updater, &runner) {
		bail!(format!("复制更新程序失败 / copying updater failed: {}", e));
	}

	// unix 上 zip 解出/复制链路权限位通常已保留，这里补执行位兜底 /
	// On unix the permission bits normally survive the zip/copy chain; add the
	// exec bit anyway as a belt-and-braces fallback
	#[cfg(unix)]
	{
		use std::os::unix::fs::PermissionsExt;
		if let Ok(meta) = std::fs::metadata(&runner) {
			let mut perms = meta.permissions();
			perms.set_mode(perms.mode() | 0o111);
			let _ = std::fs::set_permissions(&runner, perms);
		}
	}

	// ── 4. 启动 runner / Launch the runner ──
	let app_args: Vec<String> = std::env::args().skip(1).collect();

	tracing::info!(
		"{}",
		crate::tl!(
			"update.launching",
			exe = runner.display(),
			args = format!("{:?}", app_args)
		)
	);

	// ── 3.5 sha256 校验文件获取（尽力而为）——更新链的完整性信任锚。
	// 镜像场景天然兼容：download_url 已是镜像改写形态，追加 .sha256 后
	// 内层仍是合法 github URL，镜像照常代理。404/网络失败 = 降级跳过校验
	// （≤0.5.x 的旧 release 没有校验文件，不能因此堵死更新/降级）/
	// ── 3.5 Best-effort sha256 checksum fetch — the integrity trust anchor
	// of the update chain. Mirror scenarios compose naturally: download_url
	// is already mirror-rewritten, and appending .sha256 keeps the inner URL
	// a valid github one that the mirror proxies as usual. 404/network
	// failure = degraded skip (releases older than this mechanism ship no
	// checksums and must not be blocked)
	let sha256 = {
		let checksum_url = format!("{}.sha256", download_url);
		let proxy_for_dl = proxy_url.clone();
		let fetched = tokio::task::spawn_blocking(move || {
			stripchat_dl::download_text(&checksum_url, proxy_for_dl.as_deref())
		})
		.await;
		match fetched {
			Ok(Ok(text)) => {
				let parsed = stripchat_dl::parse_sha256_file(&text);
				if parsed.is_none() {
					tracing::warn!("{}", crate::tl!("update.checksumMalformed"));
				}
				parsed
			}
			Ok(Err(e)) => {
				tracing::info!("{}", crate::tl!("update.checksumUnavailable", error = e));
				None
			}
			Err(e) => {
				tracing::warn!("{}", crate::tl!("update.checksumTaskFailed", error = e));
				None
			}
		}
	};

	let mut cmd = std::process::Command::new(&runner);
	cmd.arg("--target")
		.arg(&exe_dir)
		.arg("--url")
		.arg(&download_url)
		.arg("--pid")
		.arg(std::process::id().to_string())
		.arg("--relaunch")
		.arg(&exe_path)
		.arg("--workspace")
		.arg(workspace.path());

	// 代理：仅在非空时透传 / Proxy: only passed when non-empty
	if let Some(proxy) = proxy_url.as_deref().filter(|s| !s.is_empty()) {
		cmd.arg("--proxy").arg(proxy);
	}

	// sha256：取得时透传（updater 交给下载引擎拼接后校验，不符即失败
	// 不重启）/ sha256: passed when obtained (the updater hands it to the
	// download engine for post-concatenation verification — a mismatch
	// fails without relaunching)
	if let Some(hash) = sha256.as_deref() {
		cmd.arg("--sha256").arg(hash);
	}

	cmd.arg("--")
		.args(&app_args)
		.stdin(std::process::Stdio::null());

	// stdio 与控制台策略按平台分化 / Platform-diverged stdio and console strategy
	#[cfg(windows)]
	{
		// DETACHED_PROCESS：updater 不附着本进程控制台——主程序退出时若它是
		// 控制台唯一属主，控制台关闭事件不会波及 updater（否则更新随主程序
		// 退出而夭折）；stdio 全部 null（updater 的日志走文件）/
		// DETACHED_PROCESS: the updater does not attach to this process's
		// console — when the main app exits as the console's sole owner, the
		// console-close event cannot take the updater down with it (otherwise
		// the update dies alongside the main app); stdio is fully nulled
		// (the updater logs to a file)
		use std::os::windows::process::CommandExt;
		const DETACHED_PROCESS: u32 = 0x0000_0008;
		cmd.creation_flags(DETACHED_PROCESS)
			.stdout(std::process::Stdio::null())
			.stderr(std::process::Stdio::null());
	}
	#[cfg(not(windows))]
	{
		// Unix：stdout/stderr 继承——updater 自身不写它们，但 relaunch 的新程序
		// 会继续继承，终端/systemd/docker 的输出目的地由此一路延续。管道场景
		// 无死锁风险：updater 不写一个字节 / Unix: stdout/stderr inherited —
		// the updater never writes to them, but the relaunched app keeps
		// inheriting, so terminal/systemd/docker output destinations carry
		// through the whole chain. No pipe deadlock risk: the updater does not
		// write a single byte
		cmd.stdout(std::process::Stdio::inherit())
			.stderr(std::process::Stdio::inherit());
	}

	let mut child = match cmd.spawn() {
		Ok(child) => {
			tracing::info!("{}", crate::tl!("update.launchSuccess", pid = child.id()));
			child
		}
		Err(e) => {
			// runner 启动失败——还没有任何文件被动过，程序完整无缺，
			// 报告错误后安全返回继续运行 /
			// Runner launch failed — nothing has been touched and the app is
			// fully intact; report the error and keep running
			tracing::error!("{}", crate::tl!("update.launchFailed", error = e));
			bail!(format!(
				"启动更新程序失败 / launching updater failed: {}",
				e
			));
		}
	};

	// ── 5. 监控循环：轮询 progress.json，翻译为 SSE 事件直至终态 /
	// Monitor loop: poll progress.json and translate into SSE events until
	// a terminal state ──

	// 立即进入下载态：updater 的第一帧进度最迟在数百毫秒内到达，
	// 先让 UI 有反馈 / Enter the downloading state immediately: the updater's
	// first frame arrives within a few hundred milliseconds at most — give
	// the UI feedback right away
	// 初始帧 total 为 0（不定态）——真实总大小由 updater probe 后经
	// progress.json 回报 / The initial frame carries total 0 (indeterminate) —
	// the real total is probed by the updater and reported via progress.json
	emit_state!(UpdateProgress::Downloading {
		downloaded: 0,
		total: 0,
		pct: None,
		speed: 0,
	});

	let progress_file = workspace.path().join(PROGRESS_FILE_NAME);
	// 去重键：phase:downloaded——未变化时不重复广播 / Dedup key:
	// phase:downloaded — no rebroadcast while unchanged
	let mut last_key = String::new();
	// staleness 看门狗：mtime 最后一次变化的时间点 / Staleness watchdog: the
	// instant the mtime last changed
	let mut last_mtime: Option<std::time::SystemTime> = None;
	let mut last_change = std::time::Instant::now();

	loop {
		tokio::time::sleep(POLL_INTERVAL).await;

		// ── 读取进度文件（updater 原子写，读到的必是完整 JSON）/
		// Read the progress file (the updater writes atomically — whatever
		// is read is a complete JSON)
		let content = std::fs::read_to_string(&progress_file).ok();

		// staleness 看门狗计数 / Staleness watchdog bookkeeping
		let mtime = std::fs::metadata(&progress_file)
			.and_then(|m| m.modified())
			.ok();
		if mtime != last_mtime {
			last_mtime = mtime;
			last_change = std::time::Instant::now();
		}

		if let Some(json) = content.as_deref() {
			match parse_phase(json) {
				Some("downloading") => {
					let downloaded = parse_u64_field(json, "downloaded").unwrap_or(0);
					let total = parse_u64_field(json, "total").unwrap_or(0);
					let speed = parse_u64_field(json, "speed").unwrap_or(0);
					let key = format!("downloading:{}", downloaded);
					if key != last_key {
						last_key = key;
						let pct = if total > 0 {
							Some(((downloaded.saturating_mul(100)) / total.max(1)).min(100) as u8)
						} else {
							None
						};
						emit_state!(UpdateProgress::Downloading {
							downloaded,
							total,
							pct,
							speed,
						});
					}
				}
				Some("extracting") => {
					let extracted = parse_u64_field(json, "extracted").unwrap_or(0);
					let total = parse_u64_field(json, "total").unwrap_or(0);
					let key = format!("extracting:{}", extracted);
					if key != last_key {
						last_key = key;
						let pct = if total > 0 {
							Some(((extracted.saturating_mul(100)) / total.max(1)).min(100) as u8)
						} else {
							None
						};
						emit_state!(UpdateProgress::Installing {
							extracted,
							total,
							pct,
						});
					}
				}
				Some("ready") => {
					// 新版本已完全就绪：广播 Done，给 SSE 一点时间送达后退出——
					// updater 检测到本进程退出即开始替换，完成后拉起新版本 /
					// The new version is fully prepared: broadcast Done, give
					// SSE a moment to deliver, then exit — the updater starts
					// the replacement upon detecting this process's exit and
					// relaunches the new version when done
					emit_state!(UpdateProgress::Done);
					tracing::info!("{}", crate::tl!("update.installDone"));
					let _persisted = workspace.keep();
					tokio::time::sleep(std::time::Duration::from_secs(1)).await;
					std::process::exit(0);
				}
				Some("error") => {
					// 准备失败：updater 随即自行退出；等它完全退出后清理
					// workspace（runner exe 在其存活期间被锁定），广播错误，
					// 程序继续运行 /
					// Prepare failure: the updater exits on its own right
					// after; wait for it to fully exit, then clean the
					// workspace (the runner exe is locked while it lives),
					// broadcast the error and keep running
					let message = parse_message(json)
						.unwrap_or_else(|| "未知错误 / unknown error".to_string());
					wait_child_exit(&mut child).await;
					clean_workspace_dir(&workspace);
					// 先绑定再广播：emit_state! 展开会两次引用表达式，内联构造会重复移动 String /
					// Bind before broadcasting: emit_state! expands to two references
					// of the expression — inline construction would move the String twice
					let state = UpdateProgress::Error { message };
					emit_state!(state);
					return;
				}
				_ => {}
			}
		}

		// ── 崩溃检测：updater 退出却未留下终态进度（panic/被杀）/
		// Crash detection: the updater exited without leaving a terminal
		// progress state (panic/killed)
		match child.try_wait() {
			Ok(Some(status)) => {
				// error/ready 路径已在上方处理并返回/退出——走到这里说明
				// updater 死得不明不白 / The error/ready paths are handled
				// above with return/exit — reaching here means the updater
				// died inexplicably
				clean_workspace_dir(&workspace);
				emit_state!(UpdateProgress::Error {
					message: format!(
						"更新程序意外退出（{:?}），更新未完成 / updater exited unexpectedly ({:?}), update incomplete",
						status.code(),
						status.code()
					),
				});
				return;
			}
			Ok(None) => {}
			Err(_) => {}
		}

		// ── 卡死看门狗：心跳停滞超时，杀掉 updater 报错 /
		// Stall watchdog: heartbeat stale beyond the limit — kill the updater
		// and report
		if last_change.elapsed() > STALENESS_LIMIT {
			tracing::error!("{}", crate::tl!("update.progressStalled"));
			let _ = child.kill();
			wait_child_exit(&mut child).await;
			clean_workspace_dir(&workspace);
			emit_state!(UpdateProgress::Error {
				message: "更新程序无响应，已中止 / updater unresponsive, aborted".to_string(),
			});
			return;
		}
	}
}

/// 等待子进程退出（最多 5 秒；updater 在上报 error 后会立即自行退出，
/// 正常路径远快于此上限）。
/// Wait for the child process to exit (5 seconds at most; the updater exits
/// on its own right after reporting error, so the normal path is far faster
/// than this limit).
///
/// Params：
/// - `child` (`&mut std::process::Child`)：updater 子进程 / Updater child process
async fn wait_child_exit(child: &mut std::process::Child) {
	for _ in 0..50 {
		if matches!(child.try_wait(), Ok(Some(_))) {
			return;
		}
		tokio::time::sleep(std::time::Duration::from_millis(100)).await;
	}
}

/// 尽力清理 workspace（准备失败/崩溃/卡死路径）。runner exe 的锁在
/// updater 退出后释放，带少量重试；最终失败也无妨——残余在系统临时目录。
/// Best-effort workspace cleanup (prepare-failure/crash/stall paths). The
/// runner exe lock releases once the updater exits, hence the few retries;
/// an ultimate failure is harmless — leftovers sit in the system temp.
///
/// Params：
/// - `workspace` (`&tempfile::TempDir`)：更新 workspace / Update workspace
fn clean_workspace_dir(workspace: &tempfile::TempDir) {
	for attempt in 0..3 {
		match std::fs::remove_dir_all(workspace.path()) {
			Ok(()) => return,
			Err(e) => {
				if attempt == 2 {
					tracing::warn!(
						"{}",
						crate::tl!(
							"update.workspaceCleanupFailed",
							path = workspace.path().display(),
							error = e
						)
					);
				} else {
					std::thread::sleep(std::time::Duration::from_millis(200));
				}
			}
		}
	}
}

/// 更新重启后的启动收尾：清理 updater 留下的 workspace。
/// Startup follow-up after an update restart: clean up the workspace the updater left.
///
/// 安全约束：仅当路径直接位于系统临时目录且名字带 `stripchat-update-` 前缀时才删除，
/// 防止环境变量被意外/恶意设置成任意目录造成误删。
/// Safety constraints: deletion only happens when the path sits directly inside
/// the system temp dir AND carries the `stripchat-update-` prefix, so an
/// accidentally or maliciously set variable cannot wipe arbitrary directories.
pub fn cleanup_update_workspace() {
	let Ok(ws) = std::env::var("STRIPCHAT_UPDATE_WORKSPACE") else {
		return;
	};
	let ws_path = std::path::Path::new(&ws);
	let in_temp = ws_path.parent() == Some(std::env::temp_dir().as_path());
	let prefixed = ws_path
		.file_name()
		.is_some_and(|n| n.to_string_lossy().starts_with("stripchat-update-"));
	if in_temp && prefixed && ws_path.exists() {
		tracing::info!("{}", crate::tl!("update.workspaceCleaning", path = ws));
		if let Err(e) = std::fs::remove_dir_all(ws_path) {
			tracing::warn!(
				"{}",
				crate::tl!("update.workspaceCleanupFailed", path = ws, error = e)
			);
		}
	}
}
