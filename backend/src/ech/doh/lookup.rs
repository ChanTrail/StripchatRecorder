//! 借用源域池与查询编排：每个源域按端点链查询，全部源域并行取回候选。
//!
//! Borrow-source pool and query orchestration: each source walks its own
//! endpoint chain while all sources are resolved in parallel into candidates.

use super::endpoints::{DOH_ENDPOINTS, DohEndpoint, DohFlavor};
use super::json::query_json;
use super::record::RecordExtract;
use super::wire::query_wire;
use crate::core::error::Result;
use wreq::Client;

/// ECH 配置的借用源域池（均为实测发布 `ech=` 的 Cloudflare zone，
/// public_name = cloudflare-ech.com；各 zone 的密钥份额可能不同但均被
/// CF 边缘接受）。不是按序回退——`lookup_borrowed` 并行取回全部可用
/// 候选，由 `race_borrowed` 按实测延迟选最优 hint 地址。
/// Pool of domains to borrow the ECH config from (all Cloudflare zones
/// confirmed publishing `ech=`, public_name = cloudflare-ech.com; each
/// zone's keyshare may differ but all are accepted by CF edges). NOT a
/// fallback chain — `lookup_borrowed` fetches every viable candidate in
/// parallel and `race_borrowed` picks the lowest-latency hint address.
const ECH_SOURCE_DOMAINS: &[&str] = &[
	// 以下域均实测（test/echsrc）发布 ech= + ipv4hint/ipv6hint，且 hint
	// IP 集合高度多样（104.18/104.20/104.21/172.66/172.67 多段任播对 +
	// 2606:4700::/3030~3037:: 多段 v6）——竞速探活时等于 40+ 条候选路由。
	// 顺序无关：源域并行查询、按探活延迟选优。
	// 实测排除（test/echspeed）：www.shopify.com 只发 hint 不发 ech=；
	// saas.sin.fan 的 HTTPS 应答 CNAME 到非 CF 的 singnetworkcdn——
	// 均不可借用，勿加回。
	// All domains below confirmed (test/echsrc) to publish ech= +
	// ipv4hint/ipv6hint with highly diverse hint IP sets (104.18/104.20/
	// 104.21/172.66/172.67 anycast pairs + 2606:4700::/3030~3037:: v6) —
	// that's 40+ candidate routes for the race probe. Order is irrelevant:
	// sources resolve in parallel and the lowest-latency probe wins.
	// Measured rejections (test/echspeed): www.shopify.com publishes
	// hints but no ech=; saas.sin.fan's HTTPS answer CNAMEs to the
	// non-CF singnetworkcdn — neither is borrowable; don't re-add.
	"cloudflare-ech.com",
	"crypto.cloudflare.com",
	"encryptedsni.com",
	"icook.hk",
	"cm.edu.kg",
	"godotengine.org",
	"www.britannica.com",
	"www.prometheus.io",
	"www.kyocera.com",
	"celestia.org",
	"lido.fi",
	"0xcaner.top",
	"ech.digital",
];

/// 并行解析**全部**借用源域：每个源域各自走端点链（首个成功端点即停），
/// 返回所有可用候选——由调用方竞速探活选出延迟最低的（ech, addrs）组。
/// 候选集为空 = 借用彻底失败。
/// Resolves **all** borrow source domains in parallel: each walks its own
/// endpoint chain (stops at the first endpoint that answers), returning every
/// viable candidate — the caller race-probes them for the lowest-latency
/// (ech, addrs) pair. An empty result means borrowing failed entirely.
///
/// Params：
/// - `client` (`&Client`)：执行 DoH 查询的传输客户端 / Transport client for the DoH lookups
pub(in crate::ech) async fn lookup_borrowed(client: &Client) -> Vec<RecordExtract> {
	let mut set = tokio::task::JoinSet::new();
	for source in ECH_SOURCE_DOMAINS {
		let client = client.clone();
		set.spawn(async move { lookup_source(&client, source).await });
	}
	let mut out = Vec::new();
	while let Some(joined) = set.join_next().await {
		match joined {
			Ok(Some(rec)) => out.push(rec),
			// 该源所有端点传输失败或权威应答无 ech/hint → 跳过 /
			// All endpoints for this source failed or answered without
			// ech/hints — skip it
			Ok(None) => {}
			// join 失败（panic/abort）按该源不可用处理 / A failed join
			// (panic/abort) counts as that source being unavailable
			Err(_) => {}
		}
	}
	out
}

/// 解析单个借用源域：按端点顺序尝试，首个拿到完整 `ech=` + hint 的端点
/// 即返回；全失败返回 None。/ Resolves one borrow source domain: tries
/// endpoints in order, returning at the first that yields both `ech=` and
/// hints; None when all fail.
///
/// Params：
/// - `client` (`&Client`)：执行 DoH 查询的传输客户端 / Transport client for the DoH query
/// - `source` (`&str`)：待解析的借用源域 / Borrow source domain to resolve
async fn lookup_source(client: &Client, source: &str) -> Option<RecordExtract> {
	for endpoint in DOH_ENDPOINTS {
		match query_endpoint(client, endpoint, source).await {
			Ok(Some(rec)) => return Some(rec),
			// 权威应答但无可用 ech/hint → 该源不可用，直接返回 /
			// Authoritative answer without usable ech/hints — this source
			// is unusable, done
			Ok(None) => break,
			Err(e) => {
				tracing::debug!(
					"{}",
					crate::tl!(
						"ech.dohQueryFailed",
						endpoint = endpoint.url,
						source = source,
						error = e
					)
				);
			}
		}
	}
	None
}

/// 按端点声明的格式查询并提取借用内容：`Both` 先 JSON，传输级失败再试
/// wire-format；`Ok(Some)` = 完整可借用，`Ok(None)` = 权威应答但不可
/// 借用，`Err` = 传输/解析失败（换下个端点）。
/// Queries an endpoint per its declared flavor and extracts the borrowable
/// parts: `Both` tries JSON first and wire-format on transport failure;
/// `Ok(Some)` = fully borrowable, `Ok(None)` = answered fine but not
/// borrowable, `Err` = transport/parse failure (move to the next endpoint).
///
/// Params：
/// - `client` (`&Client`)：执行 DoH 查询的传输客户端 / Transport client for the DoH query
/// - `endpoint` (`&DohEndpoint`)：按声明格式查询的 DoH 端点 / DoH endpoint queried per its declared flavor
/// - `name` (`&str`)：待查询的借用源域 / Borrow source domain to query
async fn query_endpoint(
	client: &Client,
	endpoint: &DohEndpoint,
	name: &str,
) -> Result<Option<RecordExtract>> {
	match endpoint.flavor {
		DohFlavor::Json => query_json(client, endpoint.url, name).await,
		DohFlavor::Wire => query_wire(client, endpoint.url, name).await,
		DohFlavor::Both => match query_json(client, endpoint.url, name).await {
			Err(_) => query_wire(client, endpoint.url, name).await,
			ok => ok,
		},
	}
}
