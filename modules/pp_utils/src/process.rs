//! ffmpeg/ffprobe 程序解析与媒体探测 / ffmpeg/ffprobe program resolution and media probing
//!
//! 负责读取主程序注入的 PP_FFMPEG / PP_FFPROBE，并通过 ffprobe 获取视频时长、
//! 图片尺寸与视频元数据。
//! Responsible for reading the host-injected PP_FFMPEG / PP_FFPROBE values and
//! probing video duration, image dimensions and video metadata through ffprobe.

use std::env;
use std::ffi::OsString;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};

/// 主程序按 `ffmpeg_preference` 设置解析好的 ffmpeg 程序路径（`PP_FFMPEG`
/// 环境变量），由后端 `exec.rs` 在拉起模块进程时注入——模块侧应与主程序
/// 使用同一个 ffmpeg 副本；未注入（如模块脱离主程序单独手动调用）时回退为
/// 裸命令名，交由操作系统按 PATH 解析。
///
/// The ffmpeg path the host resolved per its `ffmpeg_preference` setting
/// (`PP_FFMPEG` env var), injected by the backend's `exec.rs` when spawning the
/// module — modules should invoke the same ffmpeg copy as the host. Falls back
/// to the bare command name resolved via PATH when unset (e.g. the module is
/// invoked standalone).
pub fn ffmpeg_program() -> OsString {
	env::var_os("PP_FFMPEG")
		.filter(|v| !v.is_empty())
		.unwrap_or_else(|| OsString::from("ffmpeg"))
}

/// 同 [`ffmpeg_program`]，解析 ffprobe（`PP_FFPROBE` 环境变量）。
/// Same as [`ffmpeg_program`], resolving ffprobe (`PP_FFPROBE` env var).
pub fn ffprobe_program() -> OsString {
	env::var_os("PP_FFPROBE")
		.filter(|v| !v.is_empty())
		.unwrap_or_else(|| OsString::from("ffprobe"))
}

/// 使用 ffprobe 获取视频文件的时长（秒）。
/// Get the duration of a video file in seconds using ffprobe.
///
/// # 返回值 / Returns
/// 视频时长（秒），ffprobe 不可用或解析失败时返回 `None`。
/// Video duration in seconds, or `None` if ffprobe is unavailable or parsing fails.
pub fn video_duration(input: &Path) -> Option<f64> {
	let out = Command::new(ffprobe_program())
		.args([
			"-v",
			"error",
			"-show_entries",
			"format=duration",
			"-of",
			"default=noprint_wrappers=1:nokey=1",
		])
		.arg(input)
		.stdout(Stdio::piped())
		.stderr(Stdio::null())
		.output()
		.ok()?;
	String::from_utf8_lossy(&out.stdout)
		.trim()
		.parse::<f64>()
		.ok()
}

/// 使用 ffprobe 获取图片的宽度和高度。
/// Get image width and height using ffprobe.
///
/// # 返回值 / Returns
/// `(width, height)`，失败时返回 `None`。
/// `(width, height)`, or `None` on failure.
pub fn image_dimensions(path: &Path) -> Option<(u32, u32)> {
	use std::process::Command;
	let out = Command::new(ffprobe_program())
		.args([
			"-v",
			"error",
			"-select_streams",
			"v:0",
			"-show_entries",
			"stream=width,height",
			"-of",
			"csv=p=0",
		])
		.arg(path)
		.stdout(Stdio::piped())
		.stderr(Stdio::null())
		.output()
		.ok()?;
	let s = String::from_utf8_lossy(&out.stdout);
	let mut parts = s.trim().splitn(2, ',');
	let w: u32 = parts.next()?.trim().parse().ok()?;
	let h: u32 = parts.next()?.trim().parse().ok()?;
	Some((w, h))
}

/// 使用 ffprobe 获取视频的时长、宽度和高度。
/// Get video duration, width, and height using ffprobe.
///
/// # 返回值 / Returns
/// `(duration_secs, width, height)`，失败时返回 `None`。
/// `(duration_secs, width, height)`, or `None` on failure.
pub fn video_meta(input: &Path) -> Option<(f64, i32, i32)> {
	let out = Command::new(ffprobe_program())
		.args([
			"-v",
			"error",
			"-select_streams",
			"v:0",
			"-show_entries",
			"format=duration:stream=width,height",
			"-of",
			"csv=p=0",
		])
		.arg(input)
		.stdout(Stdio::piped())
		.stderr(Stdio::null())
		.output()
		.ok()?;
	let s = String::from_utf8_lossy(&out.stdout);
	let mut lines = s.lines().filter(|l| !l.trim().is_empty());
	let dims_line = lines.next()?;
	let dur_line = lines.next()?;
	let mut dims = dims_line.splitn(2, ',');
	let w: i32 = dims.next()?.trim().parse().ok()?;
	let h: i32 = dims.next()?.trim().parse().ok()?;
	let dur: f64 = dur_line.trim().parse().ok()?;
	Some((dur, w, h))
}

/// 在独立线程中持续排干一条子进程管道（通常是 stderr），只保留尾部
/// `max_bytes` 字节，返回收集线程的 `JoinHandle`。
///
/// 为什么必须排干：OS 管道缓冲区有限（Linux 64KB、Windows 更小），子进程
/// 写满即阻塞——若父进程此时正阻塞读另一条管道（如 ffmpeg `-progress` 的
/// stdout），双方互等形成死锁：ffmpeg 不再产出 stdout，父进程永远等不到
/// 新行，外在表现就是「进度卡死不动」。`-loglevel error` 在正常文件下输出
/// 很少，但录像分片损坏/时间戳异常时 ffmpeg 会逐帧喷错，stderr 洪泛很快
/// 填满管道——这正是不确定性的「有时候卡住」的根源。
///
/// 为什么截断保留尾部：洪泛场景下无上限收集可能积累数百 MB 文本；尾部是
/// 失败诊断价值最高的部分（崩溃/拒绝原因总在末尾），头部丢弃无损失。
///
/// Drain a child process pipe (usually stderr) continuously on a dedicated
/// thread, keeping only the last `max_bytes` bytes, returning the collector
/// thread's `JoinHandle`.
///
/// Why draining is mandatory: OS pipe buffers are finite (64KB on Linux, less
/// on Windows) and the child blocks once they fill — if the parent is blocked
/// reading the OTHER pipe (e.g. ffmpeg `-progress` on stdout) at that moment,
/// both sides wait on each other in a deadlock: ffmpeg stops producing stdout
/// and the parent waits forever, surfacing as "progress frozen". `-loglevel
/// error` is quiet on healthy files, but corrupt segments/timestamp anomalies
/// make ffmpeg emit per-frame errors, flooding stderr into the pipe in no
/// time — the very source of the nondeterministic "sometimes it just hangs".
///
/// Why truncation keeps the tail: unbounded collection could accumulate
/// hundreds of MB under a flood; the tail carries the highest diagnostic
/// value (crash/refusal reasons always sit at the end) while the head is
/// lossless to drop.
///
/// Params：
/// - `pipe` (`R: Read + Send + 'static`)：待排干的管道读取端 / Pipe reader to drain
/// - `max_bytes` (`usize`)：尾部保留上限（字节）；内部缓冲允许临时涨到
///   2× 再收缩（摊销 memmove 成本），join 返回值保证 ≤ 该上限 /
///   Tail-retention cap in bytes; the internal buffer may temporarily grow to
///   2× before shrinking back (amortizing memmove), but the joined result is
///   guaranteed ≤ this cap
///
/// @returns (`std::thread::JoinHandle<Vec<u8>>`) 收集线程句柄；子进程退出后
/// join 立即返回尾部字节（原始字节，调用方自行做 UTF-8 转换）/
/// Collector thread handle; once the child exits, join returns the tail bytes
/// immediately (raw bytes — the caller performs any UTF-8 conversion)
pub fn drain_pipe_tail<R>(mut pipe: R, max_bytes: usize) -> std::thread::JoinHandle<Vec<u8>>
where
	R: Read + Send + 'static,
{
	std::thread::spawn(move || {
		let mut buf: Vec<u8> = Vec::new();
		let mut chunk = [0u8; 8192];
		loop {
			match pipe.read(&mut chunk) {
				// EOF（子进程关闭写端）或读错误都结束收集；读错误时保留
				// 已收集内容比 panic 更有用 / EOF (child closed the write end)
				// or a read error both end collection; keeping what's already
				// collected on error is more useful than panicking
				Ok(0) | Err(_) => break,
				Ok(n) => {
					buf.extend_from_slice(&chunk[..n]);
					// 摊销截断：超过 2× 上限才收缩回 1×，避免每个 8KB chunk
					// 都 memmove / Amortized truncation: only shrink back to 1×
					// once past 2× the cap, avoiding a memmove per 8KB chunk
					if buf.len() > max_bytes * 2 {
						let excess = buf.len() - max_bytes;
						buf.drain(..excess);
					}
				}
			}
		}
		// 循环结束后再做一次终末截断，保证返回值严格 ≤ max_bytes（摊销
		// 策略允许中途处于 1×..2× 之间）/ One final truncation after the loop
		// so the returned value is strictly ≤ max_bytes (the amortized scheme
		// allows resting anywhere in 1×..2× mid-stream)
		if buf.len() > max_bytes {
			let excess = buf.len() - max_bytes;
			buf.drain(..excess);
		}
		buf
	})
}

#[cfg(test)]
mod tests {
	use super::drain_pipe_tail;
	use std::io::Read;
	use std::process::{Command, Stdio};

	/// 子进程入口：向 stderr 洪泛编号行（父测试以 libtest 子进程方式拉起
	/// 本测试二进制，--nocapture 让 eprintln 直通真实 stderr）。仅在作为
	/// 子进程被显式点名时运行（cargo test 默认跳过 ignored）/
	/// Child-process entry: floods stderr with numbered lines (the parent test
	/// spawns this very test binary as a libtest child; --nocapture lets
	/// eprintln reach the real stderr). Only runs when explicitly named as a
	/// child (plain cargo test skips ignored tests)
	#[test]
	#[ignore]
	fn stderr_flood_child_entry() {
		for i in 0..5000 {
			eprintln!("flood-line-{:05}-padding-padding-padding", i);
		}
	}

	/// 以 libtest 子进程方式产生一个 stderr 洪泛进程，返回其 Child /
	/// Spawn a stderr-flooding process as a libtest child, returning its Child
	fn spawn_flood_child() -> std::process::Child {
		let exe = std::env::current_exe().expect("current test binary");
		Command::new(exe)
			.args([
				"--ignored",
				"--nocapture",
				"stderr_flood_child_entry",
				"--test-threads=1",
			])
			// libtest 自身的运行输出走 stdout，量极小不会堵；这里直接丢弃 /
			// libtest's own runner output goes to stdout — far too little to
			// block anything; discard it outright
			.stdout(Stdio::null())
			.stderr(Stdio::piped())
			.spawn()
			.expect("spawn flood child")
	}

	/// 洪泛不死锁：5000 行（约 190KB，远超 64KB 管道缓冲）的 stderr 必须
	/// 能全部排空、子进程正常退出——没有排干线程时这会双向死锁（测试将
	/// 挂起直至超时，本身就是失败信号）/
	/// Floods don't deadlock: 5000 lines (~190KB, far beyond the 64KB pipe
	/// buffer) must drain completely with the child exiting normally — without
	/// the drain thread this would deadlock both sides (the test would hang
	/// until timed out, itself a failure signal)
	#[test]
	fn flood_does_not_deadlock_and_tail_is_kept() {
		let mut child = spawn_flood_child();
		let drain = drain_pipe_tail(child.stderr.take().expect("stderr piped"), 4096);
		let status = child.wait().expect("wait flood child");
		assert!(status.success(), "flood child should exit successfully");
		let tail = drain.join().expect("join drain thread");
		assert!(
			tail.len() <= 4096,
			"tail within the cap, got {}",
			tail.len()
		);
		let text = String::from_utf8_lossy(&tail);
		// 尾部必须包含末尾行、不得包含开头行 / Tail must contain the last
		// lines and must NOT contain the first ones
		assert!(
			text.contains("flood-line-04999"),
			"tail contains the final line, got: {}",
			&text[text.len().saturating_sub(120)..]
		);
		assert!(
			!text.contains("flood-line-00000"),
			"tail must not contain the flood head"
		);
	}

	/// 小输出完整保留：远低于上限时一字节不丢 /
	/// Small output kept intact: far below the cap, not a byte is lost
	#[test]
	fn small_output_kept_intact() {
		// 用一条静态数据量少的 reader 模拟短输出 / Simulate short output with
		// a small static reader
		let data: &'static [u8] = b"line-one\nline-two\nline-three\n";
		let drain = drain_pipe_tail(data, 4096);
		let got = drain.join().expect("join drain thread");
		assert_eq!(got, data);
	}

	/// 截断发生在字节边界而非行边界：返回值允许从一行中间开始（调用方按
	/// 行解析时应容忍首行残缺）/ Truncation happens on byte boundaries, not
	/// line boundaries: the result may start mid-line (callers parsing lines
	/// should tolerate a partial first line)
	#[test]
	fn truncation_is_byte_exact() {
		let data: &'static [u8] = b"0123456789abcdef";
		let drain = drain_pipe_tail(data, 4);
		let got = drain.join().expect("join drain thread");
		assert_eq!(got, b"cdef");
	}

	/// Read trait 对象兼容性验证：plain reader 直接可用 /
	/// Read-trait object compatibility: a plain reader works directly
	#[test]
	fn works_with_plain_readers() {
		let cursor = std::io::Cursor::new(vec![7u8; 100]);
		let drain = drain_pipe_tail(cursor, 10);
		assert_eq!(drain.join().expect("join").len(), 10);
	}

	/// 读错误容忍：半残 reader 中途失败时保留已收集内容而不是 panic /
	/// Read-error tolerance: a flaky reader failing midway keeps what was
	/// collected instead of panicking
	#[test]
	fn read_error_keeps_partial() {
		struct Flaky {
			sent: usize,
		}
		impl Read for Flaky {
			fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
				if self.sent == 0 {
					self.sent = 3;
					buf[..3].copy_from_slice(b"abc");
					Ok(3)
				} else {
					Err(std::io::Error::other("boom"))
				}
			}
		}
		let drain = drain_pipe_tail(Flaky { sent: 0 }, 16);
		assert_eq!(drain.join().expect("join"), b"abc");
	}
}
