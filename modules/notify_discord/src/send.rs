//! Discord Webhook 发送 / Discord webhook sending
//!
//! 执行单次 Webhook 请求，并把结果分类为"可安全重试"或"结果未知"，
//! 供上层决定是否重试。本文件只做装配：声明子模块并对外导出入口。
//!
//! Performs a single webhook request and classifies its failure as "safe to retry" or
//! "outcome unknown" so the caller can decide whether to retry. This file only assembles:
//! it declares the submodules and re-exports their entry points.
//!
//! 子模块划分 / Submodule layout:
//! - `outcome`：失败类型、状态码分类与响应收尾 / Failure kinds, status classification and response finishing
//! - `request`：构建并发送单次 Webhook 请求（含封面图或纯文字） / Build and send one webhook request (with cover or text only)

mod outcome;
mod request;

pub(crate) use outcome::SendError;
pub(crate) use request::send_once;
