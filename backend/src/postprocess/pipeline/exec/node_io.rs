//! 子进程 stdout/stderr 读取线程与协议行解析 / Child stdout/stderr Reader Threads
//! and Protocol-Line Parsing
//!
//! 本模块是 [`super::node`] 的 I/O 辅助层，包含两类职责：
//! 1. 读取线程：子进程的 stdout/stderr 各由一个独立线程逐行读取，
//!    通过 mpsc 通道以 [`StreamEvent`] 事件形式发给主线程，避免两条流互相阻塞
//!    （若主线程先读完 stdout 再读 stderr，子进程写满 stderr 管道缓冲区后会死锁）。
//! 2. 协议行解析：把 stdout 的每一行分类为模块协议事件（最终结果 JSON、
//!    `PROGRESS:{done}/{total}` 进度行、`STATUS:{text}` 状态行、普通日志行），
//!    以及过滤 stderr 中的噪声行。
//!
//! This module is the I/O helper layer for [`super::node`] and has two responsibilities:
//! 1. Reader threads: the child's stdout/stderr are each read line-by-line on a
//!    dedicated thread, forwarded to the main thread as [`StreamEvent`]s over an mpsc
//!    channel, so the two streams can never block each other (draining stdout fully
//!    before stderr would deadlock once the child fills the stderr pipe buffer).
//! 2. Protocol-line parsing: classifying each stdout line into a module-protocol event
//!    (final result JSON, `PROGRESS:{done}/{total}` progress line, `STATUS:{text}`
//!    status line, plain log line), and filtering noise lines out of stderr.
//!
//! 模块协议本身的说明见 `pipeline.rs` 的模块文档。
//! See `pipeline.rs`'s module documentation for the module protocol itself.

use super::super::model::ModuleOutput;
use std::io::{BufRead, BufReader};
use std::process::{ChildStderr, ChildStdout};
use std::sync::mpsc::Sender;
use std::thread;

/// stdout/stderr 读取线程发往主线程的流事件。
/// Stream event sent by the stdout/stderr reader threads to the main thread.
///
/// 每行一个 `Line` 事件，流结束时发一个对应的 `Eof` 事件；
/// 主线程收齐两个 `Eof`（或通道断开）即退出事件循环。
/// One `Line` event per line, plus the matching `Eof` event when the stream ends;
/// the main loop exits once both `Eof`s arrive (or the channel disconnects).
pub(super) enum StreamEvent {
	/// stdout 的一行 / One line from stdout
	StdoutLine(String),
	/// stderr 的一行 / One line from stderr
	StderrLine(String),
	/// stdout 已到达末尾 / stdout reached end-of-file
	StdoutEof,
	/// stderr 已到达末尾 / stderr reached end-of-file
	StderrEof,
}

/// 拉起 stdout 读取线程：逐行读取并发送 [`StreamEvent::StdoutLine`]，
/// 流结束后发送 [`StreamEvent::StdoutEof`]。发送失败（主线程已退出事件循环、
/// 接收端已 drop）时线程直接结束。
///
/// Spawn the stdout reader thread: forwards each line as [`StreamEvent::StdoutLine`]
/// and emits [`StreamEvent::StdoutEof`] once the stream ends. If sending fails (the
/// main thread has left its event loop and dropped the receiver), the thread exits.
///
/// Params：
/// - `stdout` (`ChildStdout`)：子进程 stdout 管道（已 pipe 化）/ Child stdout pipe (already piped)
/// - `tx` (`Sender<StreamEvent>`)：事件通道发送端 / Sending end of the event channel
pub(super) fn spawn_stdout_reader(stdout: ChildStdout, tx: Sender<StreamEvent>) {
	thread::spawn(move || {
		for line in BufReader::new(stdout).lines().map_while(Result::ok) {
			if tx.send(StreamEvent::StdoutLine(line)).is_err() {
				return;
			}
		}
		let _ = tx.send(StreamEvent::StdoutEof);
	});
}

/// 拉起 stderr 读取线程：逐行读取并发送 [`StreamEvent::StderrLine`]，
/// 流结束后发送 [`StreamEvent::StderrEof`]。发送失败（主线程已退出事件循环、
/// 接收端已 drop）时线程直接结束。
///
/// Spawn the stderr reader thread: forwards each line as [`StreamEvent::StderrLine`]
/// and emits [`StreamEvent::StderrEof`] once the stream ends. If sending fails (the
/// main thread has left its event loop and dropped the receiver), the thread exits.
///
/// Params：
/// - `stderr` (`ChildStderr`)：子进程 stderr 管道（已 pipe 化）/ Child stderr pipe (already piped)
/// - `tx` (`Sender<StreamEvent>`)：事件通道发送端 / Sending end of the event channel
pub(super) fn spawn_stderr_reader(stderr: ChildStderr, tx: Sender<StreamEvent>) {
	thread::spawn(move || {
		for line in BufReader::new(stderr).lines().map_while(Result::ok) {
			if tx.send(StreamEvent::StderrLine(line)).is_err() {
				return;
			}
		}
		let _ = tx.send(StreamEvent::StderrEof);
	});
}

/// stdout 协议行分类结果（零拷贝，字符串借用自被分类的行）。
/// Classification of a stdout protocol line (zero-copy; strings borrow from the
/// classified line).
///
/// 分类是互斥的，优先级从高到低：最终结果 JSON > 进度行 > 状态行 > 普通日志行 > 空行。
/// 注意进度行一旦命中 `PROGRESS:` 前缀即被协议"吞掉"——即使数字无法解析也不会
/// 再落入普通日志行，与拆分前 `run_node` 内联实现的行为完全一致。
///
/// Classification is mutually exclusive, in descending priority: final result JSON >
/// progress line > status line > plain log line > empty line.
/// Note that once a line carries the `PROGRESS:` prefix it is "swallowed" by the
/// protocol — even if its numbers fail to parse it does NOT fall through to a plain
/// log line, exactly matching the behavior of the pre-split inline `run_node`.
pub(super) enum StdoutLineKind<'a> {
	/// 最终结果 JSON（`{` 开头且能反序列化为 [`ModuleOutput`]）/
	/// Final result JSON (starts with `{` and deserializes into [`ModuleOutput`])
	FinalJson(ModuleOutput),
	/// 进度行：`PROGRESS:{done}/{total}`；`Some((done, total))` 为解析成功，
	/// `None` 表示数字缺失或无法解析（仍被协议吞掉，不作为日志输出）。
	/// Progress line: `PROGRESS:{done}/{total}`; `Some((done, total))` when parsed,
	/// `None` when numbers are missing or unparseable (still swallowed by the
	/// protocol, never logged).
	Progress(Option<(u32, u32)>),
	/// 状态行：`STATUS:{text}`，内容已裁剪空白 / Status line: `STATUS:{text}`, content trimmed
	Status(&'a str),
	/// 普通日志行（非空、不匹配任何协议前缀）/ Plain log line (non-empty, matches no protocol prefix)
	Log(&'a str),
	/// 空行（裁剪后无内容）/ Empty line (nothing left after trimming)
	Empty,
}

/// 把一行已裁剪空白的 stdout 文本分类为模块协议事件。
/// Classify one whitespace-trimmed stdout line into a module-protocol event.
///
/// Params：
/// - `trimmed` (`&str`)：已 `trim()` 的 stdout 行 / A stdout line with `trim()` already applied
pub(super) fn classify_stdout_line(trimmed: &str) -> StdoutLineKind<'_> {
	// 最终结果 JSON 仅在 `{` 开头且反序列化成功时成立；解析失败按普通行继续走协议判断
	// Final result JSON only holds when the line starts with `{` and deserializes;
	// a failed parse falls through to the regular protocol checks as a plain line
	if trimmed.starts_with('{')
		&& let Ok(out) = serde_json::from_str::<ModuleOutput>(trimmed)
	{
		return StdoutLineKind::FinalJson(out);
	}
	if let Some(rest) = trimmed.strip_prefix("PROGRESS:") {
		let mut parts = rest.splitn(2, '/');
		// 数字缺失或无法解析时该行仍被协议吞掉（Progress(None)），不落入日志
		// A line with missing/unparseable numbers is still swallowed by the
		// protocol (Progress(None)) and never reaches the log path
		let parsed = match (parts.next(), parts.next()) {
			(Some(d), Some(t)) => match (d.trim().parse::<u32>(), t.trim().parse::<u32>()) {
				(Ok(done), Ok(total)) => Some((done, total)),
				_ => None,
			},
			_ => None,
		};
		return StdoutLineKind::Progress(parsed);
	}
	if let Some(st) = trimmed.strip_prefix("STATUS:") {
		return StdoutLineKind::Status(st.trim());
	}
	if !trimmed.is_empty() {
		return StdoutLineKind::Log(trimmed);
	}
	StdoutLineKind::Empty
}

/// 判断一行已裁剪空白的 stderr 文本是否为应丢弃的噪声行：
/// 空行，或 Rust panic 输出末尾的 `note: run with \`RUST_BACKTRACE...\`` 提示
/// （对定位问题没有信息量，且会把真正有价值的 stderr 行挤掉）。
///
/// Check whether one whitespace-trimmed stderr line is noise to be discarded:
/// an empty line, or the `note: run with \`RUST_BACKTRACE...\`` hint trailing a
/// Rust panic (carries no diagnostic value and would crowd out the stderr lines
/// that actually matter).
///
/// Params：
/// - `t` (`&str`)：已 `trim()` 的 stderr 行 / A stderr line with `trim()` already applied
pub(super) fn is_stderr_noise(t: &str) -> bool {
	t.is_empty() || t.starts_with("note: run with `RUST_BACKTRACE")
}
