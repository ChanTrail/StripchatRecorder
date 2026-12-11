//! ffmpeg stderr 诊断截尾 / ffmpeg stderr diagnostic tail truncation
//!
//! 失败日志只保留 ffmpeg stderr 的末尾若干行：真正的错误总在尾部，前面的警告流
//! 可能刷满整屏。
//!
//! Keeps only the trailing lines of ffmpeg's stderr in failure logs: the real error is
//! always at the tail, while the earlier warning stream can fill the screen.

/// 失败日志保留的 stderr 末尾行数。ffmpeg 的有效错误信息总在尾部；
/// 行数过少可能丢失"多条错误"中的上文，取 12 行兼顾。
/// Number of trailing stderr lines kept in failure logs. ffmpeg's real
/// error is always at the tail; too few lines can drop context when
/// several errors are reported — 12 lines is a reasonable middle ground.
const STDERR_TAIL_LINES: usize = 12;

/// 截取 stderr 末尾 [`STDERR_TAIL_LINES`] 行；被截断时以 `…` 前缀标记，
/// 便于区分"完整输出"与"截尾输出"。
///
/// Keep the last [`STDERR_TAIL_LINES`] lines of `text`; when truncated,
/// a leading `…` marks it so logs distinguish full output from a tail cut.
///
/// Params：
/// - `text` (`&str`)：ffmpeg 的 stderr 文本（已 trim）/ ffmpeg's stderr text (already trimmed)
pub(super) fn stderr_tail(text: &str) -> String {
	let count = text.lines().count();
	if count <= STDERR_TAIL_LINES {
		return text.to_string();
	}
	// 跳过前 count - N 行，取剩余后缀 / Skip the first count - N lines and keep the suffix
	let skip = count - STDERR_TAIL_LINES;
	let start = text
		.match_indices('\n')
		.nth(skip - 1)
		.map(|(i, _)| i + 1)
		.unwrap_or(0);
	format!("…\n{}", &text[start..])
}
