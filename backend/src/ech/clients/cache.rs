//! 逐主机条目缓存：缓存条目类型与寿命常量、进程级边缘驱逐计数，以及
//! 连接层错误驱逐、5xx 负缓存、403 驱逐三个缓存维护方法。条目正缓存
//! 与借用配置 TTL 解耦，随连接错误驱逐；负缓存防止对无 ECH 通道的
//! 主机反复探活。
//!
//! Per-host entry cache: the entry type and lifetime constants, the
//! process-global edge eviction strikes, and the three cache-maintenance
//! methods — connect-error eviction, 5xx negative caching and 403
//! eviction. Positive entries are decoupled from the borrowed config's
//! TTL and evicted on connect errors; negative entries keep no-ECH hosts
//! from being re-probed constantly.

use super::EchClients;
use std::collections::HashMap;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use wreq::Client;

/// 单个主机探活/构建失败的负缓存时长 / Negative-cache TTL for per-host probe/build failures
pub(super) const ENTRY_NEG_TTL: Duration = Duration::from_secs(300);
/// 探活通过的主机条目寿命：与借用配置的 TTL 解耦——旧实现条目随借用
/// 配置每分钟到期重建+重新探活（一次真实握手），在坏链路上是周期性
/// 抖动源。条目本就随连接错误驱逐，固定长寿即可。
/// Lifetime of a probe-passing host entry: decoupled from the borrowed
/// config's TTL — entries used to die and re-probe (a real handshake)
/// every time the borrow expired, a periodic churn on bad links. Entries
/// are already evicted on connect errors, so a fixed lifetime is fine.
pub(super) const ENTRY_TTL: Duration = Duration::from_secs(600);

/// 主机条目缓存：`client: Some` = 探活通过的 ECH 客户端；`None` = 不可用
/// （负缓存），访问该主机回退基础客户端。
/// Host entry cache: `client: Some` = probe-passing ECH client; `None` =
/// unavailable (negative cache — the base client is used).
pub(super) struct Entry {
	/// 探活通过的 ECH 客户端；`None` 为负缓存 / Probe-passed ECH client; `None` for negative cache
	pub(super) client: Option<Client>,
	/// 条目过期时刻 / Entry expiry instant
	pub(super) expires: Instant,
}

/// 进程级按主机驱逐计数：403/连接错误每驱逐一次 +1，`resolve_slow` 重建
/// 时把钉接地址左旋该计数——同列表同序重建只会让新连接落回刚才失败
/// 的那条边缘（403 原样复发），轮换后首选另一条任播 IP，才是真正的
/// 边缘重掷。跨实例共享（与借用槽位同理）：relay worker、监控
/// 等各自持有独立条目缓存，但任一处驱逐后，其它实例下次重建也换边。
/// Process-global per-host eviction counter: +1 per 403/connect-error
/// eviction; `resolve_slow` left-rotates the pinned addrs by this count on
/// rebuild — rebuilding with the same addr order lands the fresh conn on
/// the same failing edge (the 403 recurs), while rotation prefers another
/// anycast IP, a real edge re-roll. Shared across instances (like the
/// borrowed slot): relay workers, the monitor etc. keep separate entry
/// caches, but a strike recorded anywhere rotates everyone's next rebuild.
pub(super) fn edge_strikes() -> &'static Mutex<HashMap<String, usize>> {
	/// 驱逐计数的进程级单例存储 / Process-global singleton storage of the strike counts
	static MAP: std::sync::OnceLock<Mutex<HashMap<String, usize>>> = std::sync::OnceLock::new();
	MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 逐主机缓存的维护方法：驱逐与负缓存 / Per-host cache maintenance: eviction and negative caching
impl EchClients {
	/// 该主机的 ECH 客户端出现连接层错误（TLS 失败、ECH 密钥轮换被拒等）：
	/// 驱逐条目，下次 client_for 重新探活——若密钥已轮换，探活路径会用
	/// retry_configs 自动换新。仅 ECH 条目可驱逐，负缓存/缺失不受影响。
	/// A connect-level error on the host's ECH client (TLS failure, ECH
	/// key-rotation rejection, etc.): evicts the entry so the next
	/// client_for re-probes — on rotation the probe path swaps in
	/// retry_configs automatically. Only ECH entries can be evicted;
	/// negative-cache/missing entries are untouched.
	///
	/// Params：
	/// - `host` (`&str`)：出现连接层错误的目标主机名 / Target host whose ECH client hit a connect-level error
	pub async fn evict(&self, host: &str) {
		let host = host.to_ascii_lowercase();
		let mut map = self.map.lock().await;
		if matches!(map.get(&host), Some(e) if e.client.is_some()) {
			map.remove(&host);
			// 记一次打击：重建时轮换钉接地址，别落回同一条边缘 /
			// record a strike so the rebuild rotates pinned addrs off the
			// same edge
			*edge_strikes().lock().await.entry(host).or_default() += 1;
		}
	}

	/// 该主机的 ECH 请求返回了服务端错误（5xx，如 CF 530 zone-miss——边缘
	/// 能解密但无法回源）：按无 ECH 通道负缓存，TTL 内不再为该主机启用 ECH。
	/// An ECH request to the host returned a server error (5xx, e.g. CF 530
	/// zone-miss — the edge decrypts but cannot route): negative-caches the
	/// host as no-ECH; ECH stays off for this host within the TTL.
	///
	/// Params：
	/// - `host` (`&str`)：返回服务端错误的目标主机名 / Target host whose ECH request returned a server error
	pub async fn note_server_error(&self, host: &str) {
		let host = host.to_ascii_lowercase();
		let mut map = self.map.lock().await;
		if matches!(map.get(&host), Some(e) if e.client.is_some()) {
			tracing::info!("{}", crate::tl!("ech.edgeErrorDemoted", host = host));
			map.insert(
				host,
				Entry {
					client: None,
					expires: Instant::now() + ENTRY_NEG_TTL,
				},
			);
		}
	}

	/// 该主机的请求返回 403（CF WAF 拦截）。实测该拦截按「连接所落的
	/// CF 边缘节点」标记——同一出口下不同连接落不同边缘、命中率各异，
	/// 而 ECH 长连接落上坏边缘会一直 403 到重建。因此驱逐该主机条目：
	/// 下次 client_for 重新探活并新建连接（重掷边缘抽签），而不是降级
	/// 回普通路径（普通路径的 403 率反而更高）。仅在该主机确实持有
	/// ECH 客户端时动作；普通客户端路径的 403 不触发任何状态变化。
	/// A request to the host returned 403 (CF WAF block). Measurements
	/// show the block is keyed on the CF edge node the connection landed
	/// on — conns from the same egress land on different edges with
	/// different hit rates, and an ECH long-lived conn on a bad edge
	/// keeps 403ing until rebuilt. So the entry is evicted plus a strike
	/// recorded: the next client_for rebuild rotates the pinned addr order
	/// so the fresh conn prefers another anycast IP (a real edge re-roll —
	/// same-order rebuilds just landed back on the same 403ing edge),
	/// rather than demoting to the plain path (which blocks even more).
	/// Only acts when the host actually holds an ECH client; 403s on the
	/// plain path change nothing.
	///
	/// Params：
	/// - `host` (`&str`)：返回 403 的目标主机名 / Target host whose request returned 403
	pub async fn note_forbidden(&self, host: &str) -> bool {
		let host = host.to_ascii_lowercase();
		let mut map = self.map.lock().await;
		if matches!(map.get(&host), Some(e) if e.client.is_some()) {
			tracing::warn!("{}", crate::tl!("ech.forbiddenOverEch", host = host));
			map.remove(&host);
			*edge_strikes().lock().await.entry(host).or_default() += 1;
			true
		} else {
			false
		}
	}
}
