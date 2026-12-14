//! Mouflon 在线 KPA 恢复编排 / Mouflon online KPA recovery orchestration
//!
//! 本模块负责筛选缺失 pkey、冷却失败尝试、拉取目标/参照媒体清单并调用纯 KPA
//! 对齐逻辑；持久化由上层（录制或 Relay 轮询）完成。
//! This module selects missing pkeys, throttles failed attempts, fetches
//! target/reference media playlists and invokes the pure KPA alignment logic;
//! persistence is performed by the caller (recording or relay polling).

use super::super::StripchatApi;
use super::cache::cached_master_mouflon_pairs;
use super::playlist_url::{
	playlist_url_pkey, playlist_url_with_mouflon_pair, playlist_url_with_pkey,
	playlist_url_without_mouflon_query,
};
use crate::core::error::Result as AppResult;
use crate::recording::hls::{mouflon_playlist_pkeys, recover_keystream_from_playlists};
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

/// 未知 pkey 恢复尝试的重试间隔；成功也保留一个短窗口，避免写盘失败时下一轮
/// 立即重复拉取参照清单。
/// Retry interval for unknown-pkey recovery attempts; a short window is kept even
/// after success so a persistence failure does not immediately fetch the reference
/// playlist again on the next poll.
const MOUFLON_KPA_RETRY_AFTER: Duration = Duration::from_secs(60);

/// 进程级恢复尝试表：录制与多个 Relay 会话共享，避免同一未知 pkey 在不同
/// `StripchatApi` 实例里并发重复恢复。
/// Process-wide recovery-attempt table shared by recording and multiple relay
/// sessions, preventing the same unknown pkey from being recovered concurrently
/// in separate `StripchatApi` instances.
static MOUFLON_KPA_ATTEMPTS: LazyLock<Mutex<HashMap<String, Instant>>> =
	LazyLock::new(|| Mutex::new(HashMap::new()));

/// 一份待恢复的目标媒体清单 / One target media playlist awaiting recovery
#[derive(Debug)]
struct MouflonTargetPlaylist {
	/// 目标 pkey / Target pkey
	pkey: String,
	/// 拉取该目标清单使用的 URL / URL used to fetch the target playlist
	playlist_url: String,
	/// 目标媒体清单文本 / Target media playlist text
	playlist_text: String,
}

/// 一次在线 KPA 恢复得到的未知 keystream / Unknown keystream recovered by one online KPA pass
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveredMouflonKeystream {
	/// 被恢复的未知 pkey / Unknown pkey that was recovered
	pub pkey: String,
	/// 恢复出的 keystream 前缀 / Recovered key-stream prefix
	pub keystream: Vec<u8>,
	/// 提供已知明文的参照 pkey / Reference pkey that supplied the known plaintext
	pub reference_pkey: String,
	/// 用于恢复的分片序号 / Segment sequence used for recovery
	pub sequence: String,
}

/// 清理过期恢复尝试记录。
/// Prune expired recovery-attempt records.
///
/// Params：
/// - `attempts` (`&mut HashMap<String, Instant>`)：恢复尝试表 / Recovery-attempt table
/// - `now` (`Instant`)：当前时间 / Current time
fn prune_kpa_attempts(attempts: &mut HashMap<String, Instant>, now: Instant) {
	attempts.retain(|_, last| now.saturating_duration_since(*last) < MOUFLON_KPA_RETRY_AFTER);
}

/// 判断目标 pkey 是否仍处于恢复冷却期。
/// Whether a target pkey is still inside the recovery cooldown.
///
/// Params：
/// - `pkey` (`&str`)：目标 pkey / Target pkey
fn mouflon_kpa_in_cooldown(pkey: &str) -> bool {
	let now = Instant::now();
	let mut attempts = MOUFLON_KPA_ATTEMPTS.lock();
	prune_kpa_attempts(&mut attempts, now);
	attempts.contains_key(pkey)
}

/// 记录一次目标 pkey 恢复尝试，用于目标清单本身拉取失败等无法进入批量恢复
/// 流程的失败场景。
/// Record a target-pkey recovery attempt; used for failures such as target-playlist
/// fetch errors that never reach the batch recovery flow.
///
/// Params：
/// - `pkey` (`&str`)：目标 pkey / Target pkey
fn mark_mouflon_kpa_attempt(pkey: &str) {
	MOUFLON_KPA_ATTEMPTS
		.lock()
		.insert(pkey.to_string(), Instant::now());
}

/// 按目标清单实际声明提取 pkey，并把 URL query 中的 pkey（若确有声明）排到最前。
/// Extract the pkeys actually declared by a target playlist, moving the URL-query
/// pkey first when the playlist really declares it.
///
/// Params：
/// - `playlist_url` (`&str`)：目标媒体清单 URL / Target media playlist URL
/// - `playlist_text` (`&str`)：目标媒体清单文本 / Target media playlist text
fn ordered_declared_pkeys(playlist_url: &str, playlist_text: &str) -> Vec<String> {
	let mut targets = mouflon_playlist_pkeys(playlist_text);
	if let Some(query_pkey) = playlist_url_pkey(playlist_url)
		&& let Some(index) = targets.iter().position(|pkey| pkey == &query_pkey)
	{
		// URL 中的 pkey 只用于把清单实际声明的同一 pkey 排到最前；若清单没有
		// 声明它，则不能把它当作恢复目标，否则会先尝试一个根本没有密文的目标。
		// The URL pkey only reorders a pkey actually declared by the playlist; if
		// the playlist does not declare it, it cannot be a recovery target because
		// there is no ciphertext grouped under it.
		let query_pkey = targets.remove(index);
		targets.insert(0, query_pkey);
	}
	targets
}

impl StripchatApi {
	/// 判断本地是否存在至少一个可充当已知明文来源的非空 pdkey。
	/// Whether at least one non-empty local pdkey can serve as a known-plaintext source.
	fn has_known_pdkey(&self) -> bool {
		self.mouflon_keys
			.pdkeys
			.values()
			.any(|pdkey| !pdkey.trim().is_empty())
	}

	/// 对一批已拉取的目标媒体清单执行在线 KPA。`preferred_reference_pkeys` 中的
	/// 本地非空 pdkey 会优先作为参照，其余本地非空 pdkey 按字典序补充，保证同一
	/// 输入下选择稳定。
	///
	/// Run online KPA for a batch of already fetched target media playlists.
	/// Locally non-empty pdkeys listed in `preferred_reference_pkeys` are tried
	/// first as references, followed by the remaining local non-empty pdkeys in
	/// lexical order, keeping the choice deterministic for the same input.
	///
	/// Params：
	/// - `targets` (`Vec<MouflonTargetPlaylist>`)：已拉取的目标媒体清单 / Already fetched target media playlists
	/// - `preferred_reference_pkeys` (`&[String]`)：优先参照 pkey（通常为 master 声明且本地有 pdkey 的项）/
	///   preferred reference pkeys (usually entries advertised by the master playlist that also have local pdkeys)
	async fn recover_mouflon_keystream_batch(
		&self,
		targets: Vec<MouflonTargetPlaylist>,
		preferred_reference_pkeys: &[String],
	) -> Vec<RecoveredMouflonKeystream> {
		// 去重后只保留本地没有可用密钥材料的 pkey。空白 pdkey 不能解密，因此视同缺失。
		// Deduplicate, then keep only pkeys without usable local key material. A blank
		// pdkey cannot decrypt anything and is therefore treated as missing.
		let mut seen_targets = HashSet::new();
		let mut targets: Vec<MouflonTargetPlaylist> = targets
			.into_iter()
			.filter(|target| seen_targets.insert(target.pkey.clone()))
			.filter(|target| !self.mouflon_keys.contains(&target.pkey))
			.collect();
		if targets.is_empty() {
			return Vec::new();
		}
		// 未知 pkey 的恢复尝试带冷却；否则每次清单轮询都会对同一失败目标
		// 再拉一遍参照清单，请求量会随录制/转发会话放大。
		// Unknown-pkey recovery has a cooldown; otherwise every playlist poll
		// would fetch reference playlists again for the same failed target,
		// multiplying request volume across recording/relay sessions.
		{
			let now = Instant::now();
			let mut attempts = MOUFLON_KPA_ATTEMPTS.lock();
			prune_kpa_attempts(&mut attempts, now);
			targets.retain(|target| !attempts.contains_key(&target.pkey));
		}
		if targets.is_empty() {
			return Vec::new();
		}

		// 只有非空 pdkey 才能提供已知明文。master 中声明过的参照优先，其余排序补充。
		// Only non-empty pdkeys can provide known plaintext. References advertised by
		// the master playlist are preferred; the rest are appended in sorted order.
		let mut reference_seen = HashSet::new();
		let mut reference_pkeys = Vec::new();
		for pkey in preferred_reference_pkeys {
			let usable = self
				.mouflon_keys
				.pdkeys
				.get(pkey)
				.is_some_and(|pdkey| !pdkey.trim().is_empty());
			if usable && reference_seen.insert(pkey.clone()) {
				reference_pkeys.push(pkey.clone());
			}
		}
		let mut remaining_references: Vec<String> = self
			.mouflon_keys
			.pdkeys
			.iter()
			.filter(|(_, pdkey)| !pdkey.trim().is_empty())
			.map(|(pkey, _)| pkey.clone())
			.collect();
		remaining_references.sort();
		for pkey in remaining_references {
			if reference_seen.insert(pkey.clone()) {
				reference_pkeys.push(pkey);
			}
		}
		if reference_pkeys.is_empty() {
			return Vec::new();
		}

		let mut recovered = Vec::new();
		let mut reference_playlists: HashMap<(String, String), Result<String, String>> =
			HashMap::new();
		for target in targets {
			{
				let now = Instant::now();
				let mut attempts = MOUFLON_KPA_ATTEMPTS.lock();
				prune_kpa_attempts(&mut attempts, now);
				if attempts.contains_key(&target.pkey) {
					continue;
				}
				attempts.insert(target.pkey.clone(), now);
			}

			let mut target_match = None;
			for reference_pkey in &reference_pkeys {
				if reference_pkey == &target.pkey {
					continue;
				}
				let reference_url = playlist_url_with_pkey(&target.playlist_url, reference_pkey);
				// 参照清单缓存按 `(参照 pkey, 去除 Mouflon 参数的变体 URL)` 索引，
				// 使同一变体上的多个目标可共享一次参照拉取。
				// Reference playlists are cached by `(reference pkey, variant URL without
				// Mouflon params)` so multiple targets on the same variant can share one fetch.
				let cache_key = (
					reference_pkey.clone(),
					playlist_url_without_mouflon_query(&target.playlist_url),
				);
				let reference_text = match reference_playlists.get(&cache_key) {
					Some(Ok(text)) => Some(text.clone()),
					Some(Err(_)) => None,
					None => {
						let result = self
							.fetch_playlist(&reference_url)
							.await
							.map_err(|e| e.to_string());
						let text = result.as_ref().ok().cloned();
						reference_playlists.insert(cache_key, result);
						text
					}
				};
				let Some(reference_text) = reference_text else {
					continue;
				};
				let Some(reference_key_stream) = self.mouflon_keys.key_stream(reference_pkey)
				else {
					continue;
				};
				if let Ok(found) = recover_keystream_from_playlists(
					&target.playlist_text,
					&reference_text,
					&target.pkey,
					reference_pkey,
					&reference_key_stream,
				) {
					target_match = Some(RecoveredMouflonKeystream {
						pkey: target.pkey.clone(),
						keystream: found.keystream,
						reference_pkey: reference_pkey.clone(),
						sequence: found.sequence,
					});
					break;
				}
			}
			if let Some(found) = target_match {
				// 成功也保留本次冷却：上层尚未完成持久化，若写盘失败，下一轮不能
				// 立刻再次拉取参照清单。持久化成功后 API 会在下轮自然重建密钥快照。
				// Keep the cooldown even on success: persistence has not completed
				// yet, so a save failure must not trigger another reference fetch on
				// the next poll. Once persistence succeeds, the API key snapshot is
				// naturally rebuilt on the next loop.
				recovered.push(found);
			}
		}
		recovered
	}

	/// 用本地已知 pdkey 对媒体清单中实际声明的未知 pkey 做在线已知明文恢复。
	/// 每个缺失的 pkey 最多返回一条恢复结果；失败只返回更少结果，不把清单
	/// 拉取/对齐失败升级为整轮录制错误。
	///
	/// Perform online known-plaintext recovery for unknown pkeys actually declared
	/// in a media playlist using locally known pdkeys. At most one result is returned
	/// for each missing pkey; failures only reduce the result list and are not
	/// escalated into a whole poll-round error.
	///
	/// Params：
	/// - `playlist_url` (`&str`)：实际拉取到的目标媒体清单 URL / Target media playlist URL actually fetched
	/// - `playlist_text` (`&str`)：目标媒体清单文本 / Target media playlist text
	pub(crate) async fn recover_missing_mouflon_keystreams(
		&self,
		playlist_url: &str,
		playlist_text: &str,
	) -> Vec<RecoveredMouflonKeystream> {
		let targets = ordered_declared_pkeys(playlist_url, playlist_text)
			.into_iter()
			.map(|pkey| MouflonTargetPlaylist {
				pkey,
				playlist_url: playlist_url.to_string(),
				playlist_text: playlist_text.to_string(),
			})
			.collect();
		self.recover_mouflon_keystream_batch(targets, &[]).await
	}

	/// 以最近一次 `_auto.m3u8` 的完整 pkey 声明为准，恢复其中所有本地缺少可用
	/// 密钥的 pkey。当前媒体清单中额外声明的 pkey 也会保留原有的直接恢复路径；
	/// 若没有 master 快照（例如手工 URL），自动退化为该直接路径。
	///
	/// Recover every pkey advertised by the latest `_auto.m3u8` for which local
	/// usable key material is missing. Pkeys additionally declared by the current
	/// media playlist still use the original direct recovery path; when no master
	/// snapshot exists (for example for a manual URL), the method degrades to that
	/// direct path automatically.
	///
	/// Params：
	/// - `playlist_url` (`&str`)：当前媒体清单 URL / Current media playlist URL
	/// - `playlist_text` (`&str`)：当前媒体清单文本 / Current media playlist text
	pub async fn recover_master_missing_mouflon_keystreams(
		&self,
		playlist_url: &str,
		playlist_text: &str,
	) -> Vec<RecoveredMouflonKeystream> {
		let Some(master_pairs) = cached_master_mouflon_pairs(playlist_url) else {
			return self
				.recover_missing_mouflon_keystreams(playlist_url, playlist_text)
				.await;
		};
		// 没有非空 pdkey 就没有已知明文来源；此时连目标清单都不必额外拉取。
		// Without a non-empty pdkey there is no known-plaintext source, so even the
		// extra target playlists are not worth fetching.
		if !self.has_known_pdkey() {
			return Vec::new();
		}

		// 当前清单的声明优先，确保正在使用的加密 key 最先恢复；随后补充 master
		// 中其余本地缺失的 pkey。
		// Declarations in the current playlist come first so the key in active use is
		// recovered before the other missing pkeys advertised by the master playlist.
		let mut jobs = Vec::new();
		let mut job_pkeys = HashSet::new();
		for pkey in ordered_declared_pkeys(playlist_url, playlist_text) {
			if job_pkeys.insert(pkey.clone()) {
				jobs.push(MouflonTargetPlaylist {
					pkey,
					playlist_url: playlist_url.to_string(),
					playlist_text: playlist_text.to_string(),
				});
			}
		}

		// master 中出现且本地有非空 pdkey 的项最可能仍被 CDN 接受，作为优先参照。
		// Entries advertised by the master playlist that also have non-empty local
		// pdkeys are most likely to be accepted by the CDN, so they are preferred references.
		let mut preferred_reference_pkeys = Vec::new();
		let mut reference_seen = HashSet::new();
		for (_, pkey) in &master_pairs {
			let usable = self
				.mouflon_keys
				.pdkeys
				.get(pkey)
				.is_some_and(|pdkey| !pdkey.trim().is_empty());
			if usable && reference_seen.insert(pkey.clone()) {
				preferred_reference_pkeys.push(pkey.clone());
			}
		}

		let mut fetch_jobs = Vec::new();
		for (psch, pkey) in master_pairs {
			if job_pkeys.contains(&pkey)
				|| self.mouflon_keys.contains(&pkey)
				|| mouflon_kpa_in_cooldown(&pkey)
			{
				continue;
			}
			fetch_jobs.push((psch, pkey));
		}

		// 目标清单适度并发拉取：串行拉多份低延迟清单会让最早的目标窗口滑出
		// 参照清单的重叠范围；限制为 3 避免一次性打满 CDN。
		// Fetch target playlists with bounded concurrency: serially fetching several
		// low-latency playlists can slide the earliest target window out of overlap
		// with the reference playlist, while the limit of 3 avoids bursting the CDN.
		use futures_util::StreamExt;
		const TARGET_FETCH_CONCURRENCY: usize = 3;
		let fetched_targets: Vec<(String, String, AppResult<String>)> =
			futures_util::stream::iter(fetch_jobs.into_iter().map(|(psch, pkey)| {
				let target_url = playlist_url_with_mouflon_pair(playlist_url, &psch, &pkey);
				async move {
					let result = self.fetch_playlist(&target_url).await;
					(pkey, target_url, result)
				}
			}))
			.buffered(TARGET_FETCH_CONCURRENCY)
			.collect()
			.await;

		for (pkey, target_url, result) in fetched_targets {
			match result {
				Ok(target_text) => {
					job_pkeys.insert(pkey.clone());
					jobs.push(MouflonTargetPlaylist {
						pkey,
						playlist_url: target_url,
						playlist_text: target_text,
					});
				}
				Err(_) => {
					// 目标清单本身拉不到也记入冷却，否则低延迟轮询会每隔一两秒
					// 为同一 pkey 重复请求 CDN。
					// A target-playlist fetch failure also enters the cooldown; otherwise
					// low-latency polling would repeat the CDN request for the same pkey
					// every second or two.
					mark_mouflon_kpa_attempt(&pkey);
				}
			}
		}

		self.recover_mouflon_keystream_batch(jobs, &preferred_reference_pkeys)
			.await
	}
}
