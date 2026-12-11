//! 首次借用就绪提示的一次性标记：首位成功者输出提示，后续 TTL 刷新静默。
//!
//! One-shot marker for the first borrowed-config-ready notice: the first
//! success emits the notice while later TTL refreshes stay silent.

use std::sync::atomic::{AtomicBool, Ordering};

/// 「首次借到配置」标记：置位前允许输出一次「借用配置就绪」提示，
/// 首次成功后置位，此后的 TTL 刷新全程静默——有问题时警告/错误日志
/// 依旧会暴露。/ "First successful borrow" flag: gates a one-shot
/// "borrowed config ready" notice; set after the first success so every
/// later TTL refresh stays silent — warn/error logs still surface
/// problems.
static BORROWED_LOGGED: AtomicBool = AtomicBool::new(false);

/// 标记借用配置已就绪日志输出完毕，返回此前是否已标记（false = 本次
/// 是首次就绪，调用方应输出就绪提示）。/ Marks the borrowed-config-ready
/// notice as emitted and returns whether it was already marked (false =
/// this is the first ready state, the caller should log it).
pub(in crate::ech) fn mark_borrowed_logged() -> bool {
	BORROWED_LOGGED.swap(true, Ordering::Relaxed)
}
