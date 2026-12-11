//! 逐主机解析与探活：缓存快路径 + 「同主机广播去重、跨主机并行」的
//! 后台解析编排，以及真实的解析本体——确保借用配置 → 按目标构建
//! ECH 客户端 → 逐地址探活（含密钥轮换 retry_configs 就地换新）→
//! 写入正/负缓存条目。
//!
//! Per-host resolution and probing: the cache fast path plus the
//! "same-host broadcast dedup, cross-host parallel" background resolve
//! orchestration, and the real resolution body — ensure the borrowed
//! config → build the per-target ECH client → probe the addresses
//! (swapping keys in place on rotation via retry_configs) → write the
//! positive/negative cache entry.

use super::cache::{ENTRY_NEG_TTL, ENTRY_TTL, Entry, edge_strikes};
use super::{EchClients, EchTarget};
use crate::ech::probe::{ProbeOutcome, probe_ech};
use std::time::{Duration, Instant};
use wreq::Client;

/// ECH 被拒且服务端未附 retry_configs（密钥已轮换、只能走 DoH 重解析）时的
/// 短冷却——给 DNS 记录留出轮换时间，同时防止每个主机都重打一遍 DoH。
/// Short cooldown for "rejected without retry_configs" (key rotated, DoH
/// re-resolve is the only way out) — gives the DNS record time to rotate
/// while keeping every host from re-running DoH.
const ROTATED_STALE_TTL: Duration = Duration::from_secs(60);

/// 逐主机解析流程（缓存编排 + 真实解析本体）/
/// Per-host resolution (cache orchestration + the real resolve body)
impl EchClients {
	/// [`client_for`](crate::ech::EchClients::client_for) 的解析本体：返回该主机条目内的客户端——`Some` 为
	/// 探活通过的 ECH 客户端，`None` 为负缓存/不可用（由上层决定回退
	/// 还是放弃）。快路径只读缓存；未命中走「同主机广播去重 + 跨主机
	/// 并行」——leader 把真实解析 spawn 成不随调用方取消的后台任务，
	/// 完成后广播，大家统一「等广播→读缓存」。旧实现全局锁贯穿解析
	/// 全程，多主机并发 resolve 被整体串行（状态页逐主机 ECH 探测/多
	/// TLD ECH 竞速腿会排队几十秒）。
	/// The resolution core of [`client_for`](crate::ech::EchClients::client_for): returns the host entry's
	/// client — `Some` for a probe-passed ECH client, `None` for
	/// negative-cache/unavailable (the caller decides between falling back
	/// and giving up). The fast path only reads the cache; on a miss it
	/// runs "same-host broadcast dedup + cross-host parallelism" — the
	/// leader spawns a detached task doing the real resolve and
	/// broadcasting on completion; everyone then takes the uniform
	/// "await broadcast → read cache" path. The old version held the
	/// global lock across the whole resolve, serializing concurrent
	/// multi-host resolves (the status page's per-host ECH probes / the
	/// multi-TLD ECH race legs queued for tens of seconds).
	///
	/// Params：
	/// - `host` (`&str`)：目标主机名（内部统一转小写）/ Target host name (lowercased internally)
	pub(super) async fn resolve(&self, host: &str) -> Option<Client> {
		let host = host.to_ascii_lowercase();
		{
			let map = self.map.lock().await;
			if let Some(e) = map.get(&host)
				&& e.expires > Instant::now()
			{
				return e.client.clone();
			}
		}
		let mut rx = {
			let mut inf = self.inflight.lock().await;
			if let Some(tx) = inf.get(&host) {
				tx.subscribe()
			} else {
				let (tx, _) = tokio::sync::broadcast::channel::<()>(1);
				// leader 自己的接收端在 spawn 前创建——保证广播送达 /
				// the leader's own receiver is created before spawn —
				// guaranteed delivery
				let rx = tx.subscribe();
				inf.insert(host.clone(), tx.clone());
				let this = self.clone();
				let h = host.clone();
				tokio::spawn(async move {
					// 等锁期间可能已有别的解析写入（含负缓存），复查再干 /
					// another resolve may have written the entry (even a
					// negative one) while we queued — re-check first
					let cached: Option<Option<Client>> = {
						let map = this.map.lock().await;
						map.get(&h)
							.filter(|e| e.expires > Instant::now())
							.map(|e| e.client.clone())
					};
					let r = match cached {
						Some(c) => c,
						None => this.resolve_slow(&h).await,
					};
					this.inflight.lock().await.remove(&h);
					let _ = tx.send(());
					r
				});
				rx
			}
		};
		// leader 的 sender 掉落（任务 panic）→ recv 返回 Err → 照常读缓存；
		// 无条目则 None 回退 / if the leader's sender drops (task panic),
		// recv errs — the cache read below still runs and a miss falls
		// back to None
		let _ = rx.recv().await;
		let map = self.map.lock().await;
		map.get(&host).and_then(|e| e.client.clone())
	}

	/// 真实的解析/构建/探活流程（resolve 的后台任务体）：确保借用配置 →
	/// 构建目标 TLS → 逐地址探活 → 写缓存条目（正/负）。
	/// The real resolve/build/probe flow (resolve's detached task body):
	/// ensure borrowed config → build target TLS → probe addrs → write the
	/// cache entry (positive or negative).
	///
	/// Params：
	/// - `host` (`&str`)：目标主机名（已转小写）/ Target host name (already lowercased)
	async fn resolve_slow(&self, host: &str) -> Option<Client> {
		let Some(borrowed) = self.ensure_borrowed().await else {
			self.map.lock().await.insert(
				host.to_string(),
				Entry {
					client: None,
					expires: Instant::now() + ENTRY_NEG_TTL,
				},
			);
			return None;
		};

		let mut target = EchTarget {
			host: host.to_string(),
			addrs: borrowed.addrs.clone(),
			ech_list: borrowed.ech_list.clone(),
		};
		// 驱逐后重建：按打击计数轮换钉接地址顺序，新连接与探活都首选另
		// 一条任播 IP——否则同序重连只会落回刚才 403/失败的那条边缘。
		// 借用刷新后地址表变了也无妨，取模轮换只是换个起点。
		// Post-eviction rebuild: rotate the pinned addr order by the strike
		// count so both the probe and the fresh conn prefer another anycast
		// IP — same-order reconnects would land right back on the edge that
		// just 403'd/failed. A changed addr list after a borrow refresh is
		// harmless: the modulo rotation simply picks a different start.
		let strikes = *edge_strikes().lock().await.get(host).unwrap_or(&0);
		let addr_count = target.addrs.len();
		if strikes > 0 && addr_count > 1 {
			target.addrs.rotate_left(strikes % addr_count);
		}
		// 最多两轮：ECH 被拒且服务端附了 retry_configs（密钥轮换）时，就地
		// 换密钥重建客户端再探一次 / Up to two rounds: when ECH is rejected
		// with server retry_configs (key rotation), swap keys in place,
		// rebuild the client and probe once more
		let mut entry_client = None;
		for attempt in 0..2 {
			let client = match (self.build)(&target) {
				Ok(c) => c,
				Err(e) => {
					tracing::warn!(
						"{}",
						crate::tl!("ech.clientBuildFailed", host = host, error = e)
					);
					break;
				}
			};
			match probe_ech(&target.ech_list, host, &target.addrs).await {
				ProbeOutcome::Good => {
					entry_client = Some(client);
					break;
				}
				ProbeOutcome::Rejected(Some(retry_list)) if attempt == 0 => {
					// 规范恢复路径：服务端把新配置直接塞进拒绝里，就地更新
					// 借用槽并换新 ECHConfigList 重试，无需再打 DoH /
					// The spec's recovery path: the server embeds fresh
					// configs in the rejection — update the slot in place
					// and retry with the new ECHConfigList, no extra DoH
					self.apply_retry_configs(&borrowed, &retry_list).await;
					target.ech_list = retry_list;
					continue;
				}
				ProbeOutcome::Rejected(None) => {
					// 密钥轮换但服务端没给新配置：借用配置标为短冷却，让下次
					// client_for 经 DoH 重解析 / Key rotated without retry
					// configs: mark the borrowed config stale for a short
					// cooldown so the next client_for re-resolves via DoH
					self.expire_borrowed(ROTATED_STALE_TTL).await;
					tracing::info!("{}", crate::tl!("ech.probeFailed", host = host));
					break;
				}
				_ => {
					// 连接/TLS/回源失败：目标不在 ECH 边缘或边缘无法回源该
					// 主机（zone-miss → 530）→ 按无 ECH 通道负缓存 /
					// Connect/TLS/origin failure: not an ECH edge, or the edge
					// cannot route this host (zone-miss → 530) —
					// negative-cache as no-ECH
					tracing::info!("{}", crate::tl!("ech.probeFailed", host = host));
					break;
				}
			}
		}
		// 探活通过的条目走固定长寿 ENTRY_TTL，与借用 TTL 解耦——借用
		// 到期只触发后台刷新，不该带着每分钟的条目重建+重探活；条目随
		// 连接错误驱逐，密钥轮换经 Rejected/驱逐路径自愈。失败条目走
		// 固定负缓存 / Passing entries get the fixed ENTRY_TTL, decoupled
		// from the borrow TTL — borrow expiry only kicks a background
		// refresh and shouldn't drag per-minute entry rebuilds+re-probes;
		// entries evict on connect errors and key rotation self-heals via
		// the Rejected/eviction path. Failed entries use the fixed
		// negative TTL.
		let expires = if entry_client.is_some() {
			Instant::now() + ENTRY_TTL
		} else {
			Instant::now() + ENTRY_NEG_TTL
		};
		self.map.lock().await.insert(
			host.to_string(),
			Entry {
				client: entry_client.clone(),
				expires,
			},
		);
		entry_client
	}
}
