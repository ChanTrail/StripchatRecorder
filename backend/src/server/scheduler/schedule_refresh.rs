//! CGF schedule 定时刷新调度器 / CGF Schedule Periodic Refresh Scheduler
//!
//! 启动后先执行一次全量刷新，之后每天本地时间 00:00 刷新；单轮刷新以有界并发
//! 查询所有非失效主播的 CGF schedule。
//!
//! Runs one full refresh after launch and then daily at local 00:00; each pass
//! queries CGF schedules for all non-dead streamers with bounded concurrency.

use super::time::secs_until_midnight;
use crate::config::app_state::AppState;
use std::sync::Arc;

/// 对所有非失效主播并发执行一轮 CGF schedule 刷新。
///
/// 并发度上限为 5（`CGF_REFRESH_CONCURRENCY`），以避免触发 CGF 免费 API 的 rate limit。
/// 每个请求在获取信号量后立即发出，完成后释放，下一个等待中的请求随即开始。
/// 代理配置在每次 pass 开始前从 AppState 读取一次。
///
/// Run one full CGF schedule refresh pass for all non-dead streamers with bounded concurrency.
///
/// At most `CGF_REFRESH_CONCURRENCY` (= 5) requests run in parallel to avoid
/// triggering CGF's rate limits. Each request acquires the semaphore before sending
/// and releases it on completion, allowing the next waiting request to start immediately.
/// The proxy URL is read from AppState once at the start of each pass.
///
/// Params：
/// - `app_state` (`&Arc<AppState>`)：共享应用状态引用（读取主播与代理配置、写回 schedule） /
///   Shared application-state reference (reads streamers/proxy config and writes back schedules)
async fn run_schedule_refresh_pass(app_state: &Arc<AppState>) {
	/// 最大并发请求数 / Maximum concurrent requests
	const CGF_REFRESH_CONCURRENCY: usize = 5;

	let proxy = app_state.get_settings().cgf_proxy_url;

	let usernames: Vec<String> = app_state
		.get_streamers()
		.into_iter()
		.filter(|s| !s.is_dead)
		.map(|s| s.username)
		.collect();

	if usernames.is_empty() {
		return;
	}

	tracing::info!(
		"{}",
		crate::tl!("scheduler.cgfRefreshStart", count = usernames.len())
	);

	let sem = Arc::new(tokio::sync::Semaphore::new(CGF_REFRESH_CONCURRENCY));
	let mut tasks = tokio::task::JoinSet::new();

	for username in usernames {
		let permit = Arc::clone(&sem)
			.acquire_owned()
			.await
			.expect("semaphore closed");
		let app_state = Arc::clone(app_state);
		let proxy_owned = proxy.clone();

		tasks.spawn(async move {
			let _permit = permit; // 持有信号量直到请求完成 / Hold the permit until the request completes
			if let Some(sched) =
				crate::platform::monitor::cgf_fetch_schedule(&username, proxy_owned.as_deref())
					.await
			{
				app_state.set_schedule(&username, sched);
				tracing::info!(
					"{}",
					crate::tl!("scheduler.cgfRefreshUpdated", username = username)
				);
			} else {
				tracing::warn!(
					"{}",
					crate::tl!("scheduler.cgfRefreshUnavailable", username = username)
				);
			}
		});
	}

	// 等待所有任务完成
	// Wait for all tasks to complete
	while tasks.join_next().await.is_some() {}

	tracing::info!("{}", crate::tl!("scheduler.cgfRefreshDone"));
}

/// 启动 CGF schedule 定时刷新任务。
///
/// 执行策略：
/// 1. 启动即执行一次全量刷新（主流程初始化在 start_all 调用点前已完成）。
/// 2. 之后每天本地时间 00:00 再执行一次全量刷新，保持 schedule 数据与 CGF 同步。
///
/// 全量刷新对所有非失效主播并发发起请求（最多 5 个，见 `CGF_REFRESH_CONCURRENCY`），
/// 快速完成整轮刷新同时不触发 CGF 免费 API 的 rate limit。
///
/// Starts the CGF schedule periodic refresh task.
///
/// Strategy:
/// 1. One full-refresh pass right at launch (main-flow init is already done by then).
/// 2. Then a full-refresh pass daily at local 00:00, keeping schedule data in sync with CGF.
///
/// Each pass fires requests concurrently (up to 5 at a time, see `CGF_REFRESH_CONCURRENCY`)
/// for fast completion while staying within CGF's free API rate limits.
///
/// Params：
/// - `app_state` (`Arc<AppState>`)：共享应用状态 / Shared application state
pub fn start_schedule_refresh(app_state: Arc<AppState>) {
	tokio::spawn(async move {
		// 启动即执行一次全量刷新：主流程初始化在 start_all 调用点前已完成 /
		// One full refresh right away: main-flow init is complete before
		// start_all is invoked
		run_schedule_refresh_pass(&app_state).await;

		// 之后每天本地时间 00:00 执行，复用 secs_until_midnight()
		// Then run daily at local midnight, reusing secs_until_midnight()
		loop {
			tokio::time::sleep(secs_until_midnight()).await;
			run_schedule_refresh_pass(&app_state).await;
		}
	});
}
