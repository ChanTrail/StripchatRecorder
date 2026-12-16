//! 进程树资源占用采集 / Process-tree resource usage collection
//!
//! 统计本程序进程及其唤起的全部后代进程（录制用 ffmpeg、后处理模块、
//! 模块再唤起的 ffmpeg 等）的 CPU 与内存占用，供「资源占用」页面展示。
//! 采集方式：枚举全系统进程 → 以自身 PID 为根按父子关系 DFS 出子树。
//!
//! ## 架构：常驻采样器（非按请求采样）
//!
//! CPU/磁盘均为差分指标，且 sysinfo 对进程 CPU 有基线建立门控——
//! 按请求新建 `System` 自闭环时，只有恰好活过单请求窗口（440ms）的
//! 进程才能出数，短寿命进程（ffmpeg 缩略图、ffprobe 探测等）永远读 0，
//! 树总占用随之严重低估。因此改为**常驻采样线程**：
//!
//! - 首个请求到达时启动后台线程，按固定节拍 `CADENCE` 持续刷新同一个
//!   `System` 实例——基线跨周期自然链接，任何活过一个节拍的进程都有
//!   正确的窗口差分值；
//! - CPU 速率不依赖 sysinfo 的 `cpu_usage`（其 Windows 实现对新发现进程
//!   有零基线问题），而是自行差分 `accumulated_cpu_time`（累计 CPU 毫秒，
//!   每次刷新无条件更新、跨平台公开 API）——进程只需活过**一个**窗口
//!   即可出数；
//! - 请求只读最近一次快照（纳秒级返回），稳态下无 450ms 阻塞；
//! - 超过 `IDLE_TIMEOUT` 没有请求（占用页已关闭）线程自动退出，
//!   空闲期零成本；下个请求到来时重启。
//!
//! Collects CPU + memory usage of this process and every descendant it has
//! spawned (recording ffmpeg, post-process modules, ffmpeg spawned by those
//! modules, ...) for the "resource usage" page. The tree is obtained by
//! enumerating all system processes and walking the parent map down from our
//! own PID.
//!
//! ## Architecture: resident sampler (not per-request sampling)
//!
//! CPU/disk are differential metrics and sysinfo gates CPU baseline
//! establishment — with per-request fresh `System` instances only processes
//! that happened to survive the single-request window (440ms) produced
//! values; short-lived processes (ffmpeg contact sheets, ffprobe probes)
//! read 0 forever and the tree total was severely underestimated. Hence a
//! **resident sampler thread**:
//!
//! - Started on the first request, refreshing the same `System` instance at
//!   a fixed `CADENCE` — baselines chain across cycles, so any process
//!   surviving one cadence yields correct windowed values;
//! - CPU rates do not rely on sysinfo's `cpu_usage` (whose Windows impl has
//!   the zero-baseline problem for newly discovered processes) — instead we
//!   diff `accumulated_cpu_time` ourselves (cumulative CPU ms, updated
//!   unconditionally on every refresh, public cross-platform API) — a
//!   process only needs to survive **one** window to produce a value;
//! - Requests just read the latest snapshot (return in nanoseconds) — no
//!   450ms blocking in steady state;
//! - After `IDLE_TIMEOUT` without requests (usage page closed) the thread
//!   exits by itself — zero cost while idle; the next request restarts it.

use parking_lot::Mutex;
use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use sysinfo::{Networks, Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

use crate::postprocess::pipeline::modules_dir;
use crate::system::gpu::GpuSampler;

/// 采样节拍（决定进程可被测出 CPU 的最短寿命，约 1–2 倍节拍。
/// 本实现自行差分 accumulated_cpu_time，不受 sysinfo 200ms need_update
/// 门控约束——该门控只影响 sysinfo 自己的 cpu_usage 字段；节拍下限由
/// 枚举成本与数值噪声权衡决定）/
/// Sampling cadence (sets the shortest process lifetime that yields CPU
/// readings, roughly 1–2× the cadence. This implementation diffs
/// accumulated_cpu_time itself and is NOT bound by sysinfo's 200ms
/// need_update gate — that gate only affects sysinfo's own cpu_usage
/// field; the floor is a cost-vs-noise tradeoff)
const CADENCE: Duration = Duration::from_millis(250);

/// 无请求自动停线程的超时（占用页关闭后采样很快停摆）/
/// Idle timeout after which the sampler thread stops itself (once the
/// usage page is closed, sampling winds down quickly)
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// 冷启动/过期恢复时两段内联刷新之间的间隔（只为建立基线链，取略高于
/// 200ms 门控的值即可）/ Gap between the two inline refreshes on cold
/// start / stale recovery (only needed to establish the baseline chain —
/// slightly above the 200ms gate suffices)
const BASELINE_GAP: Duration = Duration::from_millis(250);

/// 快照新鲜度阈值：超过 2 倍节拍未见刷新即视为过期（采样线程已死或长
/// 时间空闲），请求路径需内联重建基线 / Snapshot freshness threshold:
/// older than 2 cadences means stale (sampler thread dead or long idle) —
/// the request path rebuilds baselines inline
const STALE_AFTER: Duration = Duration::from_millis(500);

/// 单条命令行展示上限（防止超长参数把响应体撑大）/
/// Per-process command line cap (keeps oversized argv from bloating the payload)
const CMD_MAX_LEN: usize = 240;

/// 进程角色（前端以徽标颜色区分）/ Process role (frontend renders as a colored badge)
#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ProcessRole {
	/// 本程序主进程 / The recorder's own main process
	Main,
	/// 后处理模块（modules/ 目录下的可执行文件）/
	/// Post-process module (executable under modules/)
	Module,
	/// ffmpeg 工具链（ffmpeg/ffprobe/ffplay，无论由谁唤起）/
	/// ffmpeg toolchain (ffmpeg/ffprobe/ffplay, regardless of who spawned it)
	FFmpeg,
	/// 其它后代（模块唤起的脚本/子工具等）/
	/// Other descendants (scripts/helpers spawned by modules, etc.)
	Other,
}

/// 单个进程的资源占用条目 / One process' resource usage entry
#[derive(Serialize, Clone)]
pub struct ProcessUsageEntry {
	/// 进程 ID / Process ID
	pub pid: u32,
	/// 父进程 ID（未知为 0）/ Parent PID (0 when unknown)
	pub ppid: u32,
	/// 展示名（可执行文件名，退化为进程名）/ Display name (exe file name, falls back to process name)
	pub name: String,
	/// 可执行文件完整路径 / Full executable path
	pub exe: String,
	/// 截断后的命令行 / Command line (truncated to `CMD_MAX_LEN`)
	pub cmd: String,
	/// 角色分类 / Role classification
	pub role: ProcessRole,
	/// 树深度（主进程为 0，前端用于缩进）/ Tree depth (0 = main; frontend indents by it)
	pub depth: u32,
	/// CPU 使用率（整机口径，与任务管理器一致：100% = 全部核心满载）/
	/// CPU usage (whole-machine scale, same as Task Manager: 100% = all cores fully loaded)
	pub cpu_pct: f32,
	/// 常驻内存字节数 / Resident memory in bytes
	pub mem_bytes: u64,
	/// 磁盘读速率（字节/秒）/ Disk read rate (bytes/s)
	pub disk_read_bps: u64,
	/// 磁盘写速率（字节/秒；Windows 侧为聚合 I/O 计数，
	/// 含 socket/管道流量，是 OS 提供的最接近口径）/
	/// Disk write rate (bytes/s; on Windows these are aggregate I/O
	/// counters incl. sockets/pipes — the closest available)
	pub disk_write_bps: u64,
	/// GPU 引擎利用率（null = 平台不支持或进程无 GPU 活动）/
	/// GPU engine utilization (null = unsupported platform or no GPU activity)
	pub gpu_pct: Option<f32>,
	/// GPU 显存字节（null = 不可得）/ GPU VRAM bytes (null = unavailable)
	pub gpu_mem_bytes: Option<u64>,
	/// 已运行秒数 / Elapsed runtime in seconds
	pub run_secs: u64,
}

/// 一次完整的进程树资源快照 / A full process-tree usage snapshot
#[derive(Serialize, Clone)]
pub struct ProcessUsageSnapshot {
	/// 本进程 PID / Our own PID
	pub self_pid: u32,
	/// 逻辑核数（信息展示用；CPU% 已在后端按整机口径归一，前端无需再换算）/
	/// Logical core count (informational; CPU% is already normalized to the
	/// whole-machine scale in the backend — no further conversion needed)
	pub cpu_count: usize,
	/// CPU 采样窗口毫秒数（该快照的实际差分窗口）/
	/// CPU sampling window in ms (this snapshot's actual differential window)
	pub sample_ms: u64,
	/// 采集完成时刻（unix ms）/ Collection timestamp (unix ms)
	pub collected_at: u64,
	/// 全树 CPU 合计（整机口径，≤100% 即全机满载）/
	/// Tree-wide CPU total (whole-machine scale — 100% means the machine is saturated)
	pub total_cpu_pct: f32,
	/// 全树内存合计 / Tree-wide memory total
	pub total_mem_bytes: u64,
	/// 全树磁盘读速率合计 / Tree-wide disk read rate total
	pub total_disk_read_bps: u64,
	/// 全树磁盘写速率合计 / Tree-wide disk write rate total
	pub total_disk_write_bps: u64,
	/// 全树 GPU 引擎利用率合计（无进程有 GPU 数据时为 null——平台
	/// 不支持或全树无 GPU 活动）/ Tree-wide GPU engine utilization
	/// total (null when no process reports GPU data — platform
	/// unsupported or the whole tree is GPU-idle)
	pub total_gpu_pct: Option<f32>,
	/// 全树显存合计（null = 不可得）/ Tree-wide VRAM total (null = unavailable)
	pub total_gpu_mem_bytes: Option<u64>,
	/// 系统网络下行速率（字节/秒，排除回环口；OS 不按进程归属网络流量，
	/// 只有整机口径）/ System network RX rate (bytes/s, loopback excluded;
	/// the OS doesn't attribute network bytes to processes — whole-machine
	/// scope is all that's available)
	pub net_rx_bps: u64,
	/// 系统网络上行速率 / System network TX rate
	pub net_tx_bps: u64,
	/// 进程条目（DFS 序：主进程在前，子进程按 CPU 降序排于其下）/
	/// Process entries (DFS order: main first, children sorted by CPU desc)
	pub processes: Vec<ProcessUsageEntry>,
}

/// 全零空快照——采集不可用时（join 失败、sysinfo 初始化失败）的统一降级产物。/
/// All-zero empty snapshot — the uniform degradation product when collection is
/// unavailable (join failure, sysinfo init failure).
fn empty_snapshot() -> ProcessUsageSnapshot {
	ProcessUsageSnapshot {
		self_pid: std::process::id(),
		cpu_count: 0,
		sample_ms: 0,
		collected_at: now_unix_ms(),
		total_cpu_pct: 0.0,
		total_mem_bytes: 0,
		total_disk_read_bps: 0,
		total_disk_write_bps: 0,
		total_gpu_pct: None,
		total_gpu_mem_bytes: None,
		net_rx_bps: 0,
		net_tx_bps: 0,
		processes: Vec::new(),
	}
}

/// 常驻采样器状态 / Resident sampler state
struct ProcessSampler {
	/// 持久 sysinfo 实例——差分基线跨刷新链接的关键 /
	/// Persistent sysinfo instance — the key to chaining differential
	/// baselines across refreshes
	sys: Option<System>,
	/// 网络计数器（构造失败为 None，速率保持 0）/
	/// Network counters (None on construction failure — rates stay 0)
	networks: Option<Networks>,
	/// 当前窗口的 GPU 采样器（每个周期 finish 旧的并开新的）/
	/// GPU sampler for the current window (each cycle finishes the old one
	/// and starts a new one)
	gpu: GpuSampler,
	/// 逻辑核数（整机口径归一化除数）/ Logical core count (whole-machine
	/// normalization divisor)
	cpu_count: u32,
	/// 上一周期的累计 CPU 毫秒基线：(pid, start_time) → accumulated_cpu_time。
	/// start_time 参与键控以防 PID 复用串账。/
	/// Last cycle's cumulative-CPU-ms baselines: (pid, start_time) →
	/// accumulated_cpu_time. start_time keys against PID reuse.
	prev_cpu_ms: HashMap<(u32, u64), u64>,
	/// 上次刷新时刻（窗口长度基准）/ Last refresh instant (window length base)
	prev_refresh_at: Option<Instant>,
	/// 最近一次完整快照 / Latest full snapshot
	snapshot: Option<ProcessUsageSnapshot>,
	/// 快照生成的墙钟时刻（新鲜度判定用）/ Wall-clock instant the snapshot
	/// was produced (for freshness checks)
	snapshot_at: Option<Instant>,
	/// 最近一次外部请求时刻（idle 判定）/ Last external request instant
	/// (for idle detection)
	last_request_at: Instant,
	/// 采样线程存活标记 / Sampler-thread liveness flag
	thread_running: bool,
}

impl ProcessSampler {
	/// 构造采样器；sysinfo 初始化失败时 sys 为 None（降级为永远空快照，
	/// 不中断接口）/ Construct the sampler; on sysinfo init failure sys is
	/// None (degrades to permanent empty snapshots rather than breaking the
	/// endpoint)
	fn new() -> Self {
		let sys = match System::new() {
			Ok(sys) => Some(sys),
			Err(e) => {
				tracing::warn!("sysinfo System init failed, usage sampler degraded: {e}");
				None
			}
		};
		let networks = Networks::new_with_refreshed_list()
			.map_err(|e| tracing::warn!("sysinfo Networks init failed, network rates skipped: {e}"))
			.ok();
		let mut gpu = GpuSampler::new();
		gpu.start();
		Self {
			sys,
			networks,
			gpu,
			cpu_count: std::thread::available_parallelism()
				.map(|n| n.get() as u32)
				.unwrap_or(1),
			prev_cpu_ms: HashMap::new(),
			prev_refresh_at: None,
			snapshot: None,
			snapshot_at: None,
			last_request_at: Instant::now(),
			thread_running: false,
		}
	}
}

/// 进程刷新内容（与按请求实现一致）/ Process refresh contents (same as the
/// per-request implementation)
fn refresh_kind() -> ProcessRefreshKind {
	ProcessRefreshKind::nothing()
		.with_cpu()
		.with_memory()
		.with_disk_usage()
		.with_exe(UpdateKind::OnlyIfNotSet)
		.with_cmd(UpdateKind::OnlyIfNotSet)
}

/// 全局采样器单例 / Global sampler singleton
fn sampler() -> &'static Arc<Mutex<ProcessSampler>> {
	static SAMPLER: OnceLock<Arc<Mutex<ProcessSampler>>> = OnceLock::new();
	SAMPLER.get_or_init(|| Arc::new(Mutex::new(ProcessSampler::new())))
}

/// 执行一次采样周期：刷新系统状态 → 自建 CPU 差分 → 建树 → 存快照。
/// 所有差分指标（CPU/磁盘/网络/GPU）的窗口均为「距上一周期」。
///
/// Run one sampling cycle: refresh system state → self-computed CPU deltas →
/// build tree → store snapshot. Every differential metric (CPU/disk/network/
/// GPU) uses "since the previous cycle" as its window.
fn refresh_cycle(s: &mut ProcessSampler) {
	let now = Instant::now();
	let Some(sys) = s.sys.as_mut() else {
		return;
	};
	sys.refresh_processes_specifics(ProcessesToUpdate::All, true, refresh_kind());
	if let Some(n) = s.networks.as_mut() {
		n.refresh(true);
	}
	// GPU：finish 上一窗口并立即开新窗口 / GPU: finish the previous window
	// and immediately open a new one
	let gpu_done = std::mem::take(&mut s.gpu);
	let gpu_map = gpu_done.finish();
	s.gpu.start();

	// 窗口长度：无上一周期（首刷）则所有差分指标为 0 /
	// Window length: without a previous cycle (first refresh) all
	// differential metrics are zero
	let window_secs = s
		.prev_refresh_at
		.map(|t| (now - t).as_secs_f64())
		.filter(|w| *w > 1e-3);
	let window_ms = window_secs.unwrap_or(0.0) * 1000.0;

	// 一遍算出全系统进程的 CPU 速率：自行差分 accumulated_cpu_time（累计
	// CPU 毫秒，每次刷新无条件更新，绕开 sysinfo 新进程零基线问题）。
	//
	// **首见进程的关键洞察**：稳态连续采样下，缺席上一周期 ⟺ 出生于本
	// 窗口内（采样器冷启动已通过内联双刷排除全量首见），因此其全部累计
	// CPU 都是本窗口内的燃烧——acc/window 即正确速率，无需再等一个周期。
	// 这正是否则永远读 0 的短寿命 ffmpeg/探测进程的主要出数路径。
	// 极少数枚举竞态（上轮漏采本轮重现）会导致一次性高估，下周期自校正。
	//
	// Compute CPU rates for all system processes in one pass: diff
	// accumulated_cpu_time ourselves (cumulative CPU ms, updated
	// unconditionally on every refresh — sidesteps sysinfo's zero-baseline
	// problem for new processes).
	//
	// **Key insight for first-seen processes**: in steady-state continuous
	// sampling, absence from the previous cycle ⟺ born within this window
	// (sampler cold start already excludes mass-first-discovery via the
	// inline double refresh), so their entire accumulated CPU burn happened
	// inside this window — acc/window IS the correct rate, no need to wait
	// another cycle. This is the primary path by which short-lived ffmpeg /
	// probe processes — otherwise forever reading 0 — produce values at all.
	// Rare enumeration races (missed one round, reappearing the next) cause a
	// one-off overestimate that self-corrects the following cycle.
	let mut rates: HashMap<u32, f32> = HashMap::new();
	let mut new_prev: HashMap<(u32, u64), u64> = HashMap::new();
	if let Some(wsecs) = window_secs {
		for (pid, proc_) in sys.processes() {
			let key = (pid.as_u32(), proc_.start_time());
			let acc = proc_.accumulated_cpu_time();
			let cpu_ms = if let Some(&prev) = s.prev_cpu_ms.get(&key) {
				// 常规窗口差分 / regular windowed delta
				acc.saturating_sub(prev) as f64
			} else {
				// 首见进程：全部累计即窗口内燃烧（见上方洞察）/
				// first-seen: the entire accumulation is in-window burn
				// (see the insight above)
				acc as f64
			};
			if cpu_ms > 0.0 {
				// 单核时间占比 → 整机百分比 / fraction-of-one-core →
				// whole-machine percent
				let pct = cpu_ms / (wsecs * 1000.0) * 100.0 / f64::from(s.cpu_count);
				rates.insert(pid.as_u32(), pct as f32);
			}
			new_prev.insert(key, acc);
		}
	} else {
		for (pid, proc_) in sys.processes() {
			new_prev.insert(
				(pid.as_u32(), proc_.start_time()),
				proc_.accumulated_cpu_time(),
			);
		}
	}
	s.prev_cpu_ms = new_prev;
	s.prev_refresh_at = Some(now);

	let self_pid = Pid::from_u32(std::process::id());
	let modules_root = normalize_path(&modules_dir());

	// 父 → 子邻接表（快照内已退出的父节点可能缺失，挂空父的节点只要不是
	// 自己就跳过——它们不是我们的后代）/ Parent→children adjacency (a
	// dead parent may be absent from the snapshot; nodes with unknown
	// parents other than ourselves are skipped — not our descendants)
	let mut children: HashMap<Pid, Vec<Pid>> = HashMap::new();
	for (pid, proc_) in sys.processes() {
		if *pid == self_pid {
			continue;
		}
		if let Some(ppid) = proc_.parent() {
			children.entry(ppid).or_default().push(*pid);
		}
	}

	let mut processes = Vec::new();
	let mut stack: Vec<(Pid, u32)> = vec![(self_pid, 0)];
	while let Some((pid, depth)) = stack.pop() {
		let Some(proc_) = sys.process(pid) else {
			continue;
		};
		let exe = proc_.exe().map(normalize_path);
		let gpu = gpu_map.get(pid.as_u32());
		let disk = proc_.disk_usage();
		// 磁盘速率：sysinfo 的差分对新发现进程是「全部累计值」——但依上方
		// 首见洞察，稳态下首见 ⟺ 窗口内出生，恰为正确口径；枚举竞态的
		// 一次性虚高会自校正 / Disk rates: sysinfo's delta for freshly
		// discovered processes is the "entire cumulative total" — but per the
		// first-seen insight above, in steady state first-seen ⟺ born within
		// the window, which makes it exactly correct; one-off inflation from
		// enumeration races self-corrects
		let wsecs = window_secs.unwrap_or(0.0);
		let (disk_read_bps, disk_write_bps) = if wsecs > 0.0 {
			(
				(disk.read_bytes as f64 / wsecs) as u64,
				(disk.written_bytes as f64 / wsecs) as u64,
			)
		} else {
			(0, 0)
		};
		processes.push(ProcessUsageEntry {
			pid: pid.as_u32(),
			ppid: proc_.parent().map(|p| p.as_u32()).unwrap_or(0),
			name: display_name(proc_, exe.as_deref()),
			exe: exe
				.as_ref()
				.map(|p| p.to_string_lossy().into_owned())
				.unwrap_or_default(),
			cmd: truncate(
				&proc_
					.cmd()
					.join(&std::ffi::OsString::from(" "))
					.to_string_lossy(),
				CMD_MAX_LEN,
			),
			role: classify(pid == self_pid, exe.as_deref(), proc_, &modules_root),
			depth,
			// 整机口径速率（自建差分，见上）/ Whole-machine rate (self-computed
			// delta — see above)
			cpu_pct: rates.get(&pid.as_u32()).copied().unwrap_or(0.0),
			mem_bytes: proc_.memory(),
			disk_read_bps,
			disk_write_bps,
			gpu_pct: gpu.map(|g| g.pct),
			gpu_mem_bytes: gpu.and_then(|g| g.mem_bytes),
			run_secs: proc_.run_time(),
		});

		// 子节点按 CPU 降序入栈（stack 后进先出，故反序压栈）/
		// Children ordered by CPU desc (stack is LIFO — push in reverse)
		if let Some(kids) = children.get(&pid) {
			let mut kids: Vec<Pid> = kids.clone();
			kids.sort_by(|a, b| {
				let ca = rates.get(&a.as_u32()).copied().unwrap_or(0.0);
				let cb = rates.get(&b.as_u32()).copied().unwrap_or(0.0);
				cb.partial_cmp(&ca).unwrap_or(std::cmp::Ordering::Equal)
			});
			for kid in kids.into_iter().rev() {
				stack.push((kid, depth + 1));
			}
		}
	}

	let total_cpu_pct = processes.iter().map(|p| p.cpu_pct).sum();
	let total_mem_bytes = processes.iter().map(|p| p.mem_bytes).sum();
	let total_disk_read_bps = processes.iter().map(|p| p.disk_read_bps).sum();
	let total_disk_write_bps = processes.iter().map(|p| p.disk_write_bps).sum();
	// GPU 合计：全 None（无数据）→ null；有数据（含全 0）→ 合计值 /
	// GPU totals: all-None (no data) → null; any data (even all zeros) → sum
	let total_gpu_pct = processes
		.iter()
		.filter_map(|p| p.gpu_pct)
		.reduce(|a, b| a + b);
	let total_gpu_mem_bytes = processes
		.iter()
		.filter_map(|p| p.gpu_mem_bytes)
		.reduce(|a, b| a + b);
	// 系统网络速率：排除回环口（Linux "lo"、macOS "lo0"、Windows "loopback"）/
	// System network rates: exclude loopback (Linux "lo", macOS "lo0*",
	// Windows "*Loopback*")
	let mut net_rx_bps = 0f64;
	let mut net_tx_bps = 0f64;
	if let Some(n) = &s.networks {
		for (name, data) in n.iter() {
			// sysinfo 0.40 起接口名为 OsString，回环判定对乱码字节不敏感，
			// lossy 转换足够 / Interface names are OsString since sysinfo
			// 0.40; loopback detection is insensitive to garbled bytes, so a
			// lossy conversion suffices
			let lname = name.to_string_lossy().to_lowercase();
			if lname == "lo" || lname.starts_with("lo0") || lname.contains("loopback") {
				continue;
			}
			net_rx_bps += data.received() as f64;
			net_tx_bps += data.transmitted() as f64;
		}
	}
	let wsecs = window_secs.unwrap_or(0.0);
	let (net_rx_bps, net_tx_bps) = if wsecs > 0.0 {
		((net_rx_bps / wsecs) as u64, (net_tx_bps / wsecs) as u64)
	} else {
		(0, 0)
	};
	s.snapshot = Some(ProcessUsageSnapshot {
		self_pid: self_pid.as_u32(),
		cpu_count: s.cpu_count as usize,
		sample_ms: window_ms as u64,
		collected_at: now_unix_ms(),
		total_cpu_pct,
		total_mem_bytes,
		total_disk_read_bps,
		total_disk_write_bps,
		total_gpu_pct,
		total_gpu_mem_bytes,
		net_rx_bps,
		net_tx_bps,
		processes,
	});
	s.snapshot_at = Some(now);
}

/// 采样线程主循环：按节拍刷新，超过 IDLE_TIMEOUT 无请求则退出。
/// Sampler thread main loop: refresh on cadence; exit after IDLE_TIMEOUT
/// without requests.
fn sampler_loop(state: Arc<Mutex<ProcessSampler>>) {
	loop {
		std::thread::sleep(CADENCE);
		let mut s = state.lock();
		if s.last_request_at.elapsed() > IDLE_TIMEOUT {
			s.thread_running = false;
			tracing::debug!("usage sampler idle timeout, thread exiting");
			return;
		}
		refresh_cycle(&mut s);
	}
}

/// 采集一次进程树资源快照（异步包装，内部 spawn_blocking）。
/// 稳态下只读最近快照（微秒级返回）；冷启动/快照过期时内联做两次刷新
/// 重建基线链（一次性 ~250ms+ 成本），并确保采样线程存活。
///
/// Collect one process-tree usage snapshot (async wrapper around
/// spawn_blocking). In steady state this only reads the latest snapshot
/// (microsecond return); on cold start / stale snapshot it performs two
/// inline refreshes to rebuild the baseline chain (one-off ~250ms+ cost)
/// and makes sure the sampler thread is alive.
pub async fn collect_process_usage() -> ProcessUsageSnapshot {
	tokio::task::spawn_blocking(collect_process_usage_blocking)
		.await
		.unwrap_or_else(|_| {
			// join 失败（运行时关闭中）时返回空快照而非 panic /
			// Join failure (runtime shutting down): return an empty snapshot instead of panicking
			empty_snapshot()
		})
}

/// 请求路径：按需重建基线 → 保证采样线程运行 → 返回最新快照克隆。
/// Request path: rebuild baselines if needed → ensure the sampler thread is
/// running → return a clone of the latest snapshot.
fn collect_process_usage_blocking() -> ProcessUsageSnapshot {
	let state = Arc::clone(sampler());
	let mut s = state.lock();
	s.last_request_at = Instant::now();

	// 冷启动（无快照）或过期（采样线程死亡/长空闲）——内联两次刷新重建
	// 基线链：第一刷落地基线（差分值为 0），第二刷产出真实短窗口值。
	// sysinfo 初始化失败（sys 为 None）时跳过内联刷新直接降级。
	//
	// Cold start (no snapshot) or stale (sampler dead / long idle) — two
	// inline refreshes rebuild the baseline chain: the first plants baselines
	// (zero deltas), the second yields real short-window values. When sysinfo
	// init failed (sys is None) skip inline refreshes and degrade.
	let stale = s
		.snapshot_at
		.map(|t| t.elapsed() > STALE_AFTER)
		.unwrap_or(true);
	if stale && s.sys.is_some() {
		refresh_cycle(&mut s);
		std::thread::sleep(BASELINE_GAP);
		refresh_cycle(&mut s);
	}

	// 采样线程不在则拉起 / Spawn the sampler thread when absent
	if !s.thread_running && s.sys.is_some() {
		let st = Arc::clone(&state);
		match std::thread::Builder::new()
			.name("usage-sampler".into())
			.spawn(move || sampler_loop(st))
		{
			Ok(_) => s.thread_running = true,
			Err(e) => {
				// 线程拉起失败：退化为纯内联模式（每次过期请求内联双刷），
				// 功能受损但可用 / Thread spawn failure: degrade to pure inline
				// mode (every stale request double-refreshes inline) — impaired
				// but functional
				tracing::warn!("usage sampler thread spawn failed, degraded to inline mode: {e}");
			}
		}
	}

	s.snapshot.clone().unwrap_or_else(empty_snapshot)
}

/// 判定进程角色 / Classify a process' role
fn classify(
	is_self: bool,
	exe: Option<&Path>,
	proc_: &sysinfo::Process,
	modules_root: &Path,
) -> ProcessRole {
	if is_self {
		return ProcessRole::Main;
	}
	let file_stem = exe
		.and_then(|p| p.file_stem())
		.or_else(|| Some(proc_.name()))
		.map(|s| s.to_string_lossy().to_lowercase())
		.unwrap_or_default();
	// ffmpeg 工具链无论由谁唤起都算 ffmpeg（含模块自唤起的）/
	// ffmpeg toolchain counts as ffmpeg no matter who spawned it (incl. modules)
	if ["ffmpeg", "ffprobe", "ffplay"]
		.iter()
		.any(|p| file_stem.starts_with(p))
	{
		return ProcessRole::FFmpeg;
	}
	if let Some(exe) = exe
		&& exe.starts_with(modules_root)
	{
		return ProcessRole::Module;
	}
	ProcessRole::Other
}

/// 展示名：优先可执行文件名，退化到进程名 / Display name: exe file name, falling back to process name
fn display_name(proc_: &sysinfo::Process, exe: Option<&Path>) -> String {
	exe.and_then(|p| p.file_name())
		.map(|s| s.to_string_lossy().into_owned())
		.unwrap_or_else(|| proc_.name().to_string_lossy().into_owned())
}

/// 规范化路径供比较：去除 Windows verbatim 前缀（`\\?\`）。
/// sysinfo 在 Windows 上返回的 exe 路径常带此前缀，直接 starts_with 会失配。
/// Normalize a path for comparison: strip the Windows verbatim prefix
/// (`\\?\`). sysinfo's exe paths on Windows often carry it, which would
/// defeat a plain `starts_with`.
fn normalize_path(p: &Path) -> PathBuf {
	#[cfg(windows)]
	{
		let s = p.to_string_lossy();
		if let Some(rest) = s.strip_prefix(r"\\?\") {
			return PathBuf::from(rest);
		}
	}
	p.to_path_buf()
}

/// 截断到上限（按 char 边界安全截断）/ Truncate to the cap (char-boundary safe)
fn truncate(s: &str, max: usize) -> String {
	if s.len() <= max {
		return s.to_string();
	}
	let mut end = max;
	while !s.is_char_boundary(end) {
		end -= 1;
	}
	format!("{}…", &s[..end])
}

/// 当前 unix 时间戳（毫秒）/ Current unix timestamp (milliseconds)
fn now_unix_ms() -> u64 {
	std::time::SystemTime::now()
		.duration_since(std::time::UNIX_EPOCH)
		.map(|d| d.as_millis() as u64)
		.unwrap_or(0)
}
