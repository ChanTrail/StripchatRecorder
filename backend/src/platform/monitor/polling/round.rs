//! 一轮并发轮询的编排子模块：过滤出本轮应轮询的主播、以信号量限制并发
//! 派发任务，并把本轮新确认失效的主播合并成一条通知。
//! Per-round orchestration submodule: filters the streamers due this round,
//! dispatches tasks with a semaphore-bounded concurrency, and merges the
//! round's newly confirmed-dead streamers into a single notification.

use super::super::StatusMonitor;
use crate::core::emitter::Emitter;
use crate::core::notifications::NotificationLevel;
use std::sync::Arc;

impl StatusMonitor {
	/// 并发轮询所有追踪主播的状态（通用版本）。
	/// Concurrently poll the status of all tracked streamers (generic version).
	pub async fn poll_all_with_emitter(self: &Arc<Self>, emitter: &Arc<dyn Emitter>) {
		let settings = self.state.get_settings();
		let streamers = self.state.get_streamers();

		if streamers.is_empty() {
			return;
		}

		let api = match self.build_api(emitter) {
			Some(a) => Arc::new(a),
			None => return,
		};

		// schedule 自适应间隔的上限（固定 200 s），下限为用户设置的 base
		// Upper bound for schedule-adaptive interval (fixed 200 s); lower bound = user base
		const SCHEDULE_MAX_SECS: u64 = 200;
		let base_secs = settings.poll_interval_secs;
		let now = std::time::Instant::now();

		// 限制同时进行中的 API 请求数，避免主播过多时同时打出大量请求触发限流。
		// 5 路并发足以在正常延迟下及时完成一轮轮询，同时对 SC 服务器友好。
		//
		// Limit concurrent in-flight API requests to prevent rate-limiting when
		// there are many tracked streamers. 5 concurrent requests is enough to
		// finish a round quickly under normal latency while remaining polite to SC.
		const POLL_CONCURRENCY: usize = 5;
		let sem = Arc::new(tokio::sync::Semaphore::new(POLL_CONCURRENCY));

		let active_streamers: Vec<_> = streamers
			.into_iter()
			// 过滤已确认失效的主播（永久跳过）
			// Filter permanently-dead streamers
			.filter(|s| !self.dead_streamers.read().contains(&s.username))
			// Schedule 自适应间隔检查：
			// 若距上次轮询尚未到本次应有的间隔，且主播不在录制中，则跳过本轮。
			// 录制中的主播始终参与轮询（检测断流）。
			// 首次轮询（next_poll_at 中无记录）无条件执行。
			//
			// Schedule-adaptive interval check:
			// Skip if the per-streamer interval has not elapsed yet and the
			// streamer is not currently recording. Recording streamers always
			// participate (to detect stream drops). First-ever poll (no entry
			// in next_poll_at) always executes.
			.filter(|s| {
				if self.recorder.is_recording(&s.username) {
					return true;
				}
				match self.next_poll_at.read().get(&s.username) {
					Some(&next) => now >= next,
					None => true, // 从未轮询过，立即执行
				}
			})
			.collect();

		// 每个任务直接返回本轮新确认失效的主播名，等待任务结束时收集。
		// 之前用容量 16 的 channel 收集、且要等所有任务结束后才读取：同一轮新失效的主播
		// 超过 16 个时，第 17 个任务会一直阻塞在 send 上，本轮永远结束不了，轮询整体停摆。
		// 改为从 JoinHandle 取返回值，没有容量上限，也不会互相等待。
		//
		// Each task returns the username newly confirmed dead this round, collected when the
		// task is awaited. Previously a capacity-16 channel was used and only read after all
		// tasks finished: with more than 16 newly-dead streamers in one round, the 17th task
		// blocked on send forever, the round never finished and polling stopped entirely.
		// Taking the value from the JoinHandle has no capacity limit and no mutual waiting.
		let tasks: Vec<_> = active_streamers
			.into_iter()
			.map(|streamer| {
				let api = Arc::clone(&api);
				let monitor = Arc::clone(self);
				let emitter = Arc::clone(emitter);
				let auto_record_global = settings.auto_record;
				let sem = Arc::clone(&sem);

				tokio::spawn(async move {
					// 在发起 API 请求前获取信号量许可，限制并发数
					// Acquire a semaphore permit before making the API request to cap concurrency
					let _permit = sem.acquire().await;
					monitor
						.poll_streamer(
							&api,
							streamer,
							&emitter,
							auto_record_global,
							base_secs,
							SCHEDULE_MAX_SECS,
						)
						.await
				})
			})
			.collect();

		// 收集本轮所有新死亡主播，合并成一条通知
		// Collect all newly-dead streamers and emit a single merged notification
		let mut newly_dead: Vec<String> = Vec::new();
		for t in tasks {
			if let Ok(Some(username)) = t.await {
				newly_dead.push(username);
			}
		}

		if !newly_dead.is_empty() {
			newly_dead.sort();
			use std::collections::HashMap;
			let (message, key, args) = if newly_dead.len() == 1 {
				let mut a = HashMap::new();
				a.insert("username".to_string(), serde_json::json!(&newly_dead[0]));
				(
					format!(
						"Streamer {} cannot be found by username or internal ID (possibly renamed, deleted, or banned). Future polls will be skipped.",
						newly_dead[0]
					),
					"notifications.backend.streamerDeadOne",
					a,
				)
			} else {
				let usernames = newly_dead.join(", ");
				let mut a = HashMap::new();
				a.insert("count".to_string(), serde_json::json!(newly_dead.len()));
				a.insert("usernames".to_string(), serde_json::json!(usernames));
				(
					format!(
						"{} streamers cannot be found (possibly renamed, deleted, or banned). Future polls will be skipped: {}",
						newly_dead.len(),
						newly_dead.join(", ")
					),
					"notifications.backend.streamerDeadMany",
					a,
				)
			};
			self.state.notification_store.emit_i18n_with_action(
				emitter,
				NotificationLevel::Warning,
				"streamer_dead",
				message,
				key,
				Some(args),
				Some(crate::core::notifications::NotificationAction {
					action_type: "remove_streamers".to_string(),
					targets: newly_dead,
				}),
			);
		}
	}
}
