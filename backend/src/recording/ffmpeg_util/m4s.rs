//! 录制分片 remux 为 fMP4（.m4s）/ Remux recording segments into fMP4 (.m4s)
//!
//! 通过 stdin 管道把下载到的 fMP4 数据交给 ffmpeg remux 为自初始化 fMP4 分片，
//! 失败时截取 stderr 尾部作诊断，成功后委托 [`super::tfdt`] 改写 tfdt 时间轴。
//!
//! Pipes downloaded fMP4 data into ffmpeg to remux it into a self-initializing fMP4
//! segment, keeping the stderr tail for diagnostics on failure and delegating the tfdt
//! timeline rewrite to [`super::tfdt`] on success.

use super::stderr::stderr_tail;
use super::tfdt::patch_m4s_tfdt;
use crate::core::error::{AppError, Result};
use crate::core::no_window::NoWindowExt;
use std::path::PathBuf;
use std::process::Stdio;

/// 使用 ffmpeg 将 fMP4 数据 remux 为 fragmented-MP4 分片（通过 stdin 管道传入）。
///
/// 历史沿革：早期产物是 MPEG-TS（`-f mpegts`），但 TS 没有官方 AV1 codec
/// 注册、AV1 变体流直接无法封装，故改存原生 fMP4——mp4 对
/// h264/H.265/AV1 全兼容。真正修复"时间码错乱"的并不是换容器，而是
/// ffmpeg 非 copyts 默认重基线（每分片归零）；fMP4 分片的时间轴由 tfdt
/// 承载，remux 后由 [`patch_m4s_tfdt`] 改写为该分片在清单里的累计位置，
/// 合并端获得确定性连续时间轴。
///
/// 录制分片转码是实时路径，不受后处理并发许可约束——后处理任务的并发由
/// `PpQueue` 的任务级许可统一控制，录制完整性优先，不与排队任务竞争。
///
/// Remux fMP4 data into a fragmented-MP4 segment via ffmpeg (piped via stdin).
///
/// History: segments used to be converted to MPEG-TS (`-f mpegts`), but TS
/// has no official AV1 codec registration — AV1 variant streams cannot be
/// muxed at all, so we now store native fMP4 (h264/H.265/AV1 all fit).
/// What actually fixed the "timestamp disorder" was never the container
/// swap but ffmpeg's default non-copyts rebase (zeroing each segment);
/// an fMP4 segment's timeline rides on tfdt, which [`patch_m4s_tfdt`]
/// rewrites to the segment's cumulative playlist position after remux,
/// giving the merge side a deterministic continuous timeline.
///
/// Segment remuxing is on the real-time recording path and is not subject
/// to post-processing concurrency permits — PP concurrency is controlled at
/// the task level by `PpQueue`; recording integrity takes priority and never
/// competes with queued tasks.
///
/// Params：
/// - `fmp4_data` (`Vec<u8>`)：待 remux 的 fMP4 原始数据，经 stdin 管道写入 ffmpeg /
///   Raw fMP4 data to remux, piped into ffmpeg via stdin
/// - `m4s_path` (`&PathBuf`)：输出的 .m4s 分片路径 / Output .m4s segment path
/// - `tfdt_offset_secs` (`f64`)：该分片在会话清单中的累计时间轴位置（秒），用于 tfdt 补丁 /
///   Cumulative timeline position of this segment in the session playlist (seconds),
///   used for tfdt patching
pub(crate) async fn convert_to_m4s(
	fmp4_data: Vec<u8>,
	m4s_path: &PathBuf,
	tfdt_offset_secs: f64,
) -> Result<()> {
	// 标记 ffmpeg 使用中，阻止自动更新在转码期间替换二进制
	// Mark ffmpeg in use so auto-update won't swap the binary mid-transcode
	let _ffmpeg_guard = crate::ffmpeg::in_use();
	let mut child = tokio::process::Command::new(crate::ffmpeg::ffmpeg_program())
		// -hide_banner -v warning：stderr 只留警告/错误，去掉版本横幅与 Input #0
		// 探测信息——失败日志不再被整版 banner/config 淹没。
		// -hide_banner -v warning keeps stderr to warnings/errors only —
		// drops the version banner and the Input #0 probe dump so failure
		// logs aren't drowned in pages of banner/config noise.
		//
		// 输出为自初始化 fMP4 分片：ftyp+moov(empty)+moof+mdat，每文件自带
		// 完整 trak 定义，HLS 清单无需 EXT-X-MAP 即可被 ffmpeg demuxer /
		// 浏览器 MSE 消费。
		// Output is a self-initializing fMP4 segment:
		// ftyp+moov(empty)+moof+mdat — each file carries full track
		// definitions so the playlist needs no EXT-X-MAP for the ffmpeg
		// demuxer or browser MSE to consume it.
		.args([
			"-hide_banner",
			"-v",
			"warning",
			"-y",
			"-i",
			"pipe:0",
			"-c",
			"copy",
			"-f",
			"mp4",
			"-movflags",
			"frag_keyframe+empty_moov+default_base_moof",
		])
		.arg(m4s_path)
		.stdin(Stdio::piped())
		.stdout(Stdio::null())
		.stderr(Stdio::piped()) // 捕获 stderr，失败时记录原因 / Capture stderr for failure diagnostics
		.no_window()
		.spawn()
		.map_err(|e| AppError::Other(format!("Failed to spawn ffmpeg: {}", e)))?;

	// 写入 stdin：写完后必须主动 drop 关闭管道，ffmpeg 才能感知到 EOF 并继续处理。
	// 若 ffmpeg 在写完前就因输入非法而提前退出，write_all 会收到 Broken pipe——
	// 这是 ffmpeg 自身检测到数据问题的信号，不应立即返回错误，而是继续 wait()
	// 获取真实的退出码和 stderr，再决定如何上报。
	//
	// Write to stdin: must explicitly drop (close) the pipe after writing so ffmpeg
	// sees EOF and can continue. If ffmpeg exits early due to invalid input, write_all
	// returns Broken pipe — this signals a data problem detected by ffmpeg itself.
	// Don't return immediately; instead fall through to wait() to get the real exit
	// code and stderr before deciding how to report the error.
	let write_err = if let Some(mut stdin) = child.stdin.take() {
		use tokio::io::AsyncWriteExt;
		let result = stdin.write_all(&fmp4_data).await;
		// drop(stdin) 隐式发生在这里，关闭管道写端，ffmpeg 收到 EOF
		// drop(stdin) happens implicitly here, closing the write end so ffmpeg gets EOF
		result.err()
	} else {
		None
	};

	// 同时等待进程退出并收集 stderr / Wait for exit and collect stderr concurrently
	let output = child
		.wait_with_output()
		.await
		.map_err(|e| AppError::Other(format!("ffmpeg wait: {}", e)))?;

	if !output.status.success() {
		// 优先展示 ffmpeg 自身的错误信息，方便排查数据问题；只取末尾几行——
		// 真正的错误总在尾部，前面的警告流（异常时间戳等）可能刷满整屏
		// Prefer ffmpeg's own message for diagnosing data issues; keep only
		// the tail lines — the real error is always at the end while the
		// earlier warning stream (bad timestamps etc.) can fill the screen
		let stderr = String::from_utf8_lossy(&output.stderr);
		let stderr = stderr.trim();
		let detail = if !stderr.is_empty() {
			stderr_tail(stderr)
		} else if let Some(e) = write_err {
			format!("stdin write: {}", e)
		} else {
			format!("exit {}", output.status)
		};
		return Err(AppError::Other(format!("ffmpeg: {}", detail)));
	}

	// 进程成功退出，但写入时发生过错误（理论上不应出现，防御性处理）
	// Process exited successfully but a write error occurred (shouldn't happen; defensive)
	if let Some(e) = write_err {
		tracing::warn!("{}", crate::tl!("ffmpegUtil.stdinWriteIgnored", error = e));
	}

	// 把 moof/traf/tfdt 改写为清单累计位置：remux 的非 copyts 重基线只负责
	// 把分片归零，段间连续时间轴必须由我们显式写入——否则 fmp4 合并端按
	// tfdt 排时间轴，全 0 的分片会塌缩叠在同一位置。
	// Rewrite moof/traf/tfdt to the cumulative playlist position: remux's
	// non-copyts rebase only zeroes each segment — the cross-segment
	// continuous timeline must be written explicitly, otherwise the fmp4
	// merge demuxer lays segments by tfdt and all-zero segments collapse
	// onto one spot.
	if let Err(e) = patch_m4s_tfdt(m4s_path, tfdt_offset_secs) {
		// 补丁失败不致命：文件本身仍是合法 fMP4，只是合并时间轴可能偏移
		// Patching failure is non-fatal: the file is still valid fMP4,
		// only the merged timeline may be off
		tracing::warn!("{}", crate::tl!("ffmpegUtil.tfdtPatchFailed", error = e));
	}

	Ok(())
}
