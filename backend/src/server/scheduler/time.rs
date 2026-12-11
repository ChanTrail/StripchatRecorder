//! 调度器共享时间计算辅助 / Shared Scheduler Time Helpers
//!
//! 提供多个周期性调度器共用的本地时间计算逻辑，避免在各任务实现中重复。
//!
//! Provides local-time calculation logic shared by multiple periodic schedulers,
//! avoiding duplication across task implementations.

/// 计算从现在到本地时区次日 00:00:00 的剩余时长。
/// 若时钟异常导致结果为零，回退为 24 小时。
///
/// Compute the duration from now to the next local midnight (00:00:00).
/// Falls back to 24 hours if the result is zero due to clock anomalies.
pub(super) fn secs_until_midnight() -> tokio::time::Duration {
	use chrono::{Local, Timelike};
	let now = Local::now();
	let tomorrow_midnight = (now + chrono::Duration::days(1))
		.with_hour(0)
		.unwrap()
		.with_minute(0)
		.unwrap()
		.with_second(0)
		.unwrap()
		.with_nanosecond(0)
		.unwrap();
	let secs = (tomorrow_midnight - now).num_seconds().max(0) as u64;
	tokio::time::Duration::from_secs(if secs == 0 { 86400 } else { secs })
}
