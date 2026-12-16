//! 后台批处理子进程 spawn 工具 / Background batch-process spawn utilities
//!
//! 后处理模块（ffmpeg 合并、缩略图生成等）是典型的**弹性批处理负载**：任务量大、
//! 单任务耗时久、与用户交互体验无关。若以正常优先级运行，大批量并发时会把 CPU
//! 打满——Windows 调度器在同级线程间公平分配时间片，浏览器/UI 线程拿不到爆发式
//! 计算资源，表现为"网页加载不出来、整机卡顿"。
//!
//! 解决方法是为这类子进程设置 **BELOW_NORMAL 优先级**：
//! - CPU 调度：交互进程（浏览器、UI、录制线程）随时抢占，ffmpeg 只消耗真正空闲
//!   的周期——即使总 CPU 100%，机器交互体验也不受影响；
//! - I/O 调度：Windows 的 I/O 优先级跟随线程优先级自动降低，磁盘抢占同样缓解；
//! - 子进程继承：模块拉起的 ffmpeg/ffprobe 孙进程默认继承优先级类，无需逐层设置；
//! - 吞吐无损：机器真正空闲时 ffmpeg 仍可获得全部 CPU——只是永远让位于交互。
//!
//! 这与 AIMD 负载调节互补而非替代：AIMD 控制绝对资源占用（热量/功耗/磁盘寿命），
//! 优先级解决的是瞬时交互响应。
//!
//! Post-processing modules (ffmpeg merges, thumbnail generation, ...) are a typical
//! **elastic batch workload**: large volume, long per-task duration, and unrelated to
//! interactive experience. Running them at normal priority saturates the CPU under
//! mass concurrency — the Windows scheduler timeshares fairly among equal-priority
//! threads, so browser/UI threads can't get bursty compute, presenting as "web pages
//! won't load, the whole machine stutters".
//!
//! The fix is **below-normal priority** for such child processes:
//! - CPU scheduling: interactive processes (browser, UI, recording threads) preempt
//!   at any time; ffmpeg only consumes genuinely idle cycles — even at 100% total CPU
//!   the machine stays responsive;
//! - I/O scheduling: Windows derives I/O priority from thread priority, so disk
//!   preemption eases automatically as well;
//! - child inheritance: ffmpeg/ffprobe grandchildren spawned by modules inherit the
//!   priority class by default — no per-layer setup needed;
//! - no throughput cost: ffmpeg still gets the whole CPU when the machine is truly
//!   idle — it simply always yields to interactive work.
//!
//! This complements rather than replaces AIMD load adjustment: AIMD controls absolute
//! resource usage (heat/power/disk lifetime); priority solves instantaneous
//! interactive responsiveness.

/// Windows BELOW_NORMAL_PRIORITY_CLASS 标志值 / Windows BELOW_NORMAL_PRIORITY_CLASS flag value
#[cfg(target_os = "windows")]
const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x00004000;
/// Windows CREATE_NO_WINDOW 标志值 / Windows CREATE_NO_WINDOW flag value
#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x08000000;

/// 类 Unix 的批处理 nice 级别（正数 = 降优先级；10 是惯例的批处理档——
/// 交互负载随时抢占，机器真正空闲时仍能吃满 CPU）/
/// Unix batch nice level (positive = deprioritized; 10 is the conventional
/// batch notch — interactive load preempts at will, yet the CPU can still
/// saturate when the machine is genuinely idle)
#[cfg(unix)]
const BATCH_NICE_LEVEL: i32 = 10;

/// 为 `std::process::Command` 提供后台批处理 spawn 配置。
/// Provides background batch-process spawn configuration for `std::process::Command`.
pub trait BackgroundSpawnExt {
	/// 配置为后台批处理进程：Windows 上同时设置 CREATE_NO_WINDOW 与
	/// BELOW_NORMAL_PRIORITY_CLASS（creation_flags 是覆盖式赋值，必须一次合并传入）；
	/// 类 Unix 经 pre_exec 的 setpriority 将子进程降为 nice +10（尽力而为——
	/// 优先级设置失败不影响 spawn）。
	///
	/// 注意：与 `crate::core::no_window::NoWindowExt::no_window` 互斥——二者都覆盖
	/// creation_flags，后调用者会抹掉先调用者的标志。本方法已包含 CREATE_NO_WINDOW，
	/// 调用后不要再链式 `.no_window()`。
	///
	/// Configure as a background batch process: on Windows sets CREATE_NO_WINDOW and
	/// BELOW_NORMAL_PRIORITY_CLASS together (creation_flags is an overwriting
	/// assignment and must receive both in one call); on unix deprioritizes the
	/// child to nice +10 via pre_exec setpriority (best-effort — priority failure
	/// never fails the spawn).
	///
	/// Note: mutually exclusive with `crate::core::no_window::NoWindowExt::no_window` —
	/// both overwrite creation_flags and the later call erases the earlier one's flags.
	/// This method already includes CREATE_NO_WINDOW; do not chain `.no_window()`
	/// after it.
	fn background_batch(&mut self) -> &mut Self;
}

impl BackgroundSpawnExt for std::process::Command {
	fn background_batch(&mut self) -> &mut Self {
		#[cfg(target_os = "windows")]
		{
			use std::os::windows::process::CommandExt;
			self.creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);
		}
		#[cfg(unix)]
		{
			use std::os::unix::process::CommandExt;
			// pre_exec 安全性论证：fork 后 exec 前的窗口内只允许 async-signal-safe
			// 操作——setpriority 是直接的 syscall 包装（无分配/无锁/errno 仅线程
			// 本地读取），满足约束。降级优先级无需特权，实践中不会失败；即便失败
			// 也按尽力而为忽略（进程照常启动只是不让路，优于 spawn 直接报错）。/
			// pre_exec safety argument: only async-signal-safe operations may run in
			// the post-fork pre-exec window — setpriority is a direct syscall wrapper
			// (no allocation, no locks, errno read is thread-local), satisfying the
			// constraint. Deprioritizing needs no privileges and cannot fail in
			// practice; even if it did, best-effort ignoring beats failing the spawn
			// outright (the process simply runs unyielding).
			unsafe {
				self.pre_exec(|| {
					libc::setpriority(libc::PRIO_PROCESS, 0, BATCH_NICE_LEVEL);
					Ok(())
				});
			}
		}
		self
	}
}
