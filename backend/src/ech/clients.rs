//! 按主机名缓存的 ECH 客户端集合：借用配置槽位、逐主机探活与
//! 负缓存回退（fail-open）。
//!
//! Per-hostname cache of ECH clients: the borrowed-config slot, per-host
//! probing and negative-cache fallback (fail-open).
//!
//! 按职责拆分为以下子模块（父模块只做共享类型、构造与统一再导出，
//! 外部 API 路径不变）：
//!
//! - [`tls`]：借用式 ECH 的 TLS 侧组装——Chrome 指纹 TLS 选项注入
//!   ECHConfigList、目标主机及 www↔apex 配对钉接（对外即 [`apply_ech`]）
//! - [`borrowed`]：进程级借用配置槽位——stale-while-revalidate 借用、
//!   后台刷新与密钥轮换时的槽位就地更新/失效
//! - [`race`]：借用配置的多候选竞速——按 ECH 密钥分组、全池地址实测
//!   吞吐排序，产出胜组钉接地址池
//! - [`cache`]：逐主机条目缓存——条目类型与寿命、进程级边缘驱逐计数、
//!   驱逐/5xx 负缓存/403 驱逐维护方法
//! - [`resolve`]：逐主机解析与探活——同主机广播去重的后台解析编排 +
//!   「借用 → 构建 → 探活 → 写缓存」真实流程
//!
//! Split into submodules by concern (the parent only holds shared types,
//! the constructor and unified re-exports; external API paths unchanged):
//!
//! - [`tls`]: TLS-side assembly of borrowed ECH — Chrome-fingerprint TLS
//!   options with the injected ECHConfigList, pinning the target host and
//!   its www↔apex counterpart (exposed as [`apply_ech`])
//! - [`borrowed`]: process-global borrowed-config slot —
//!   stale-while-revalidate borrowing, background refresh and in-place
//!   slot update/expiry on key rotation
//! - [`race`]: multi-candidate race of borrowed configs — grouping by ECH
//!   key and ranking pooled addresses by measured throughput into the
//!   winning pin pool
//! - [`cache`]: per-host entry cache — entry type and lifetimes,
//!   process-global edge eviction strikes, eviction/5xx-negative-cache/403
//!   maintenance methods
//! - [`resolve`]: per-host resolution and probing — same-host broadcast
//!   dedup orchestration plus the real "borrow → build → probe → cache"
//!   flow

// ─── 子模块 / Submodules ─────────────────────────────────────────────────────

/// 进程级借用配置槽位 / Process-global borrowed-config slot
mod borrowed;
/// 逐主机条目缓存与维护 / Per-host entry cache and maintenance
mod cache;
/// 借用配置的多候选竞速 / Multi-candidate race of borrowed configs
mod race;
/// 逐主机解析与探活 / Per-host resolution and probing
mod resolve;
/// 借用式 ECH 的 TLS 侧组装 / TLS-side assembly of borrowed ECH
mod tls;

// ─── 统一再导出（外部 API 路径保持 crate::ech::* 不变）───────────────────────
// ─── Unified re-exports (external API paths stay `crate::ech::*`) ───────────

pub use tls::apply_ech;

use crate::core::error::Result;
use cache::Entry;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::sync::Mutex;
use wreq::Client;

/// 单个 ECH 客户端的连接目标：`resolve_to_addrs(host, addrs)` + 待注入的
/// ECHConfigList。/ Connection target for one ECH client:
/// `resolve_to_addrs(host, addrs)` plus the ECHConfigList to inject.
#[derive(Clone)]
pub struct EchTarget {
	/// 目标主机名（TLS ServerName / inner SNI / Host 头，同时是 DNS 覆盖键）
	/// Target hostname (TLS ServerName / inner SNI / Host header — also the
	/// resolve-override key)
	pub host: String,
	/// 钉到的 CF 边缘地址（含端口，通常 :443）/ Pinned CF edge addresses (with port, usually :443)
	pub addrs: Vec<SocketAddr>,
	/// 借用的 ECHConfigList 原始字节（握手前经 `SSL_set1_ech_config_list`
	/// 注入）/ Borrowed ECHConfigList raw bytes (injected via
	/// `SSL_set1_ech_config_list` before the handshake)
	pub ech_list: Vec<u8>,
}

/// 按目标重建同类客户端的构建器类型 /
/// Builder type that rebuilds a same-flavored client for a target
type ClientBuilder = Arc<dyn Fn(&EchTarget) -> Result<Client> + Send + Sync>;

/// 按主机名缓存的 ECH 客户端集合。
///
/// API 与 CDN 各持一份（两者基础客户端的代理/超时/H2 参数不同）。`base`
/// 一身三用：回退目标、DoH 传输、以及借用配置失败时的兜底。
///
/// Per-hostname cache of ECH clients.
///
/// The API and CDN sides each hold one (their base clients differ in
/// proxy/timeout/H2 settings). `base` serves as the fallback client when
/// ECH is unavailable and doubles as the DoH transport for borrowed-config
/// lookups.
#[derive(Clone)]
pub struct EchClients {
	/// 基础客户端：回退目标（无 ECH / 负缓存时的兜底），兼作 DoH 传输 /
	/// Base client: fallback target (when ECH is unavailable or
	/// negative-cached), doubling as the DoH transport
	base: Client,
	/// 以给定目标重建同类客户端（闭包内捕获了代理等参数）/
	/// Rebuilds a same-flavored client for the given target (the closure
	/// captures proxy and other parameters)
	build: ClientBuilder,
	/// host -> 条目 / host -> entry
	/// 借用槽为进程级共享（`borrowed_slot()`），不入字段 /
	/// The borrowed slot is process-global (`borrowed_slot()`), not a field
	map: Arc<Mutex<HashMap<String, Entry>>>,
	/// 同主机解析在飞去重表：host → 完成广播（leader spawn 的后台任务写完
	/// 缓存后广播；跟随者订阅后读回缓存）。跨主机不互斥——修复旧实现
	/// 「全局锁贯穿解析全程」导致多主机并发 resolve 全部串行的问题。
	/// Per-host in-flight resolve dedup: host → completion broadcast (the
	/// leader's detached task writes the cache then broadcasts; followers
	/// subscribe and read the cache back). No cross-host mutual exclusion —
	/// fixes the old "global lock held across the entire resolve" that
	/// serialized every concurrent multi-host resolve.
	inflight: Arc<Mutex<HashMap<String, tokio::sync::broadcast::Sender<()>>>>,
}

/// 构造与公共入口：缓存命中/回退策略在子模块的解析与维护方法里 /
/// Construction and public entry points: hit/fallback policy lives in the
/// submodules' resolve and maintenance methods
impl EchClients {
	/// 创建集合：`base` 为回退客户端并兼作 DoH 传输，`build` 为按目标重建的函数。
	/// Create the set: `base` is the fallback client and doubles as the DoH
	/// transport; `build` rebuilds a client for a target.
	///
	/// Params：
	/// - `base` (`Client`)：回退客户端，兼作 DoH 传输 / Fallback client, doubling as the DoH transport
	/// - `build` (`impl Fn(&EchTarget) -> Result<Client> + Send + Sync + 'static`)：按目标重建同类客户端的闭包 / Closure rebuilding a same-flavored client for a target
	pub fn new(
		base: Client,
		build: impl Fn(&EchTarget) -> Result<Client> + Send + Sync + 'static,
	) -> Self {
		Self {
			base,
			build: Arc::new(build),
			map: Arc::new(Mutex::new(HashMap::new())),
			inflight: Arc::new(Mutex::new(HashMap::new())),
		}
	}

	/// 返回访问该主机应使用的客户端。
	///
	/// 命中缓存直接用；未命中先确保借用配置（Cloudflare 源域），再按目标
	/// 主机构建 ECH 客户端并探活；任何失败都回退 `base`（fail-open）。互斥
	/// 锁贯穿全程，顺带对同一主机的并发解析/构建去重。
	///
	/// Returns the client to use for this host.
	///
	/// Cache hit → stored entry; miss → ensure the borrowed config (from a
	/// Cloudflare source domain), build a per-host ECH client, and probe it;
	/// any failure falls back to `base` (fail-open). The mutex spans the whole
	/// sequence, deduplicating concurrent resolves/builds for one host.
	///
	/// Params：
	/// - `host` (`&str`)：目标主机名 / Target host name
	pub async fn client_for(&self, host: &str) -> Client {
		self.resolve(host)
			.await
			.unwrap_or_else(|| self.base.clone())
	}

	/// 仅在该主机确实持有探活通过的 ECH 客户端时返回 `Some`；负缓存、借用
	/// 失败、探活未过等一切回退场景都返回 `None`。未命中时的解析/构建/
	/// 探活流程与 [`client_for`](Self::client_for) 相同，只是调用方拿不到 `base` 兜底——用于
	/// 「无 ECH 通道就不该发起请求」的场合（如 CDN 兜底竞速里的 ECH 候选：
	/// 用 base 重发一遍已失败的直连只是浪费，还会污染错误清单）。
	/// Returns `Some` only when the host actually holds a probe-passed ECH
	/// client; every fallback case (negative cache, borrow failure, failed
	/// probe) returns `None`. On a miss it runs the same
	/// resolve/build/probe flow as [`client_for`](Self::client_for), minus the `base`
	/// fallback — for callers that shouldn't issue a request at all when no
	/// ECH channel exists (e.g. the CDN fallback race's ECH candidate:
	/// re-sending the already-failed direct request over `base` is wasted
	/// work and pollutes the error list).
	///
	/// Params：
	/// - `host` (`&str`)：目标主机名 / Target host name
	pub async fn ech_client_for(&self, host: &str) -> Option<Client> {
		self.resolve(host).await
	}
}
