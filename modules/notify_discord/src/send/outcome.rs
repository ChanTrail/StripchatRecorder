//! 发送结果分类 / Send outcome classification
//!
//! 定义单次 Webhook 请求的失败类型与 HTTP 状态码的投递结论，并在读取响应后
//! 把状态码映射为发送结果。
//!
//! Defines the failure kinds of a single webhook request and the delivery verdict of an
//! HTTP status code, and maps the status to a send result after reading the response.

use crate::http::read_http_response;
use std::io::Read;

/// 一次 Webhook 请求的失败类型。Discord Webhook 没有幂等键，同一请求重发就会多一条消息，
/// 所以要区分"服务端肯定没处理"和"服务端可能已处理"。
///
/// Failure kind of a single webhook request. Discord webhooks have no idempotency key, so
/// re-sending the same request posts another message; we must tell "certainly not processed"
/// apart from "possibly processed".
#[derive(Debug)]
pub(crate) enum SendError {
	/// 请求未被处理（未完整写出、连接失败、4xx 拒绝，或 502/503/504 网关/服务不可用），
	/// 可以重试。
	/// The request was not processed (not fully written, connect failure, a 4xx rejection, or
	/// a 502/503/504 gateway/service-unavailable response); safe to retry.
	NotDelivered(String),
	/// 请求已完整写出但结果未知（读响应失败、其他 5xx、状态码无法解析），重试可能重复发消息。
	/// The request was fully written but the outcome is unknown (response read failure, other
	/// 5xx, unparseable status); retrying may post a duplicate.
	Uncertain(String),
}

impl SendError {
	/// 错误信息文本 / Error message text
	pub(crate) fn message(&self) -> &str {
		match self {
			SendError::NotDelivered(m) | SendError::Uncertain(m) => m,
		}
	}
}

/// HTTP 状态码对应的投递结论 / Delivery verdict derived from an HTTP status code
#[derive(Debug, PartialEq, Eq)]
enum StatusOutcome {
	/// 2xx：已送达 / 2xx: delivered
	Delivered,
	/// 4xx（含 429）：服务端明确拒绝，消息未发出 / 4xx (incl. 429): explicitly rejected, nothing posted
	Rejected,
	/// 502/503/504：网关错误或服务暂不可用，通常是请求没有到达 Discord 的应用层（由
	/// Cloudflare 或代理直接返回），按可重试处理；极少数情况下可能已处理而导致重复一条。
	/// 502/503/504: gateway error or service temporarily unavailable; the request usually never
	/// reached Discord's application layer (answered by Cloudflare or the proxy), so it is
	/// treated as retryable; in rare cases it may already have been processed and post a duplicate.
	Unavailable,
	/// 其他 5xx、0（无法解析）及其他：可能已处理 / Other 5xx, 0 (unparseable) and others: possibly processed
	Uncertain,
}

/// 根据状态码判断投递结论 / Classify delivery outcome by status code
///
/// Params：
/// - `status` (`u16`)：HTTP 状态码（0 表示无法解析） / HTTP status code (0 means unparseable)
fn status_outcome(status: u16) -> StatusOutcome {
	match status {
		200..=299 => StatusOutcome::Delivered,
		400..=499 => StatusOutcome::Rejected,
		502..=504 => StatusOutcome::Unavailable,
		_ => StatusOutcome::Uncertain,
	}
}

/// 读取响应并按状态码转换为发送结果；读响应失败说明请求已写出但结果未知。
/// Read the response and map its status to a send result; a read failure means the request
/// was written but its outcome is unknown.
///
/// Params：
/// - `stream` (`&mut dyn Read`)：已完整写出请求的 TCP/TLS 流 / TCP/TLS stream the request was fully written to
pub(super) fn finish_response(stream: &mut dyn Read) -> Result<(), SendError> {
	let (status, body) = read_http_response(stream).map_err(SendError::Uncertain)?;
	match status_outcome(status) {
		StatusOutcome::Delivered => Ok(()),
		// 502/503/504 与 4xx 一样按可重试处理 / 502/503/504 are retried just like 4xx
		StatusOutcome::Rejected | StatusOutcome::Unavailable => Err(SendError::NotDelivered(
			format!("Discord returned {}: {}", status, body),
		)),
		StatusOutcome::Uncertain => Err(SendError::Uncertain(format!(
			"Discord returned {}: {}",
			status, body
		))),
	}
}
