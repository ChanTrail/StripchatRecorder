//! 借用配置的多候选竞速：按 ECH 密钥分组候选，对全池 hint 地址并发实测
//! 吞吐（而非仅握手延迟），胜出密钥组的地址池按评分排序截取，供首次
//! 内联借用与后台刷新构建 [`Borrowed`]。全部探活失败时退回首个候选，
//! 由逐主机探活兜底。
//!
//! Multi-candidate race of borrowed configs: groups candidates by ECH key,
//! speed-probes the pooled hint addresses concurrently with real
//! throughput (not just handshake latency), and truncates the winning key
//! group's score-sorted address pool — shared by the inline first borrow
//! and the background refresh to build a [`Borrowed`]. When every probe
//! fails the caller falls back to the first candidate, still guarded by
//! per-host probing.

use super::borrowed::Borrowed;
use crate::ech::doh;
use crate::ech::probe::probe_addr_speed;
use std::net::SocketAddr;
use std::time::{Duration, Instant};
use wreq::Client;

/// 竞速后保留的钉接地址数（按实测速度排序）/
/// Pin addresses kept after the race (sorted by measured speed)
const RACE_KEEP_ADDRS: usize = 8;
/// 体数据达到该字节数即按真实吞吐计分，否则降级为握手延迟样本 /
/// Bodies reaching this size are scored by real throughput, otherwise the
/// sample degrades to handshake latency
const RACE_SPEED_MIN_BYTES: usize = 64 * 1024;

/// 竞速评分：Speed 层（读到足够体数据，按 B/s 排序）永远优于 Latency
/// 层（只拿到握手延迟，按 RTT 排序）——握手快不等于下载快，实测过
/// 532ms 握手的路径吞吐 <35KB/s。/ Race score: the Speed tier (enough
/// body read → ranked by B/s) always outranks the Latency tier (handshake
/// only → ranked by RTT) — a fast handshake proved not to mean a fast
/// download (a 532ms-handshake path measured <35KB/s).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum RaceScore {
	/// 仅握手延迟（毫秒，小者优）/ Handshake latency only (ms, lower wins)
	Latency(u128),
	/// 实测吞吐（字节/秒，大者优）/ Measured throughput (bytes/s, higher wins)
	Speed(u128),
}

impl RaceScore {
	/// 由 (耗时, 字节数) 计算评分 / Scores one (elapsed, bytes) sample
	///
	/// Params：
	/// - `elapsed` (`Duration`)：样本全程耗时（连接+握手+读体）/ Total sample time (connect + handshake + body read)
	/// - `bytes` (`usize`)：读到的体数据字节数 / Body bytes read
	fn of(elapsed: Duration, bytes: usize) -> Self {
		if bytes >= RACE_SPEED_MIN_BYTES {
			RaceScore::Speed(bytes as u128 * 1000 / elapsed.as_millis().max(1))
		} else {
			RaceScore::Latency(elapsed.as_millis())
		}
	}
	/// 排序键：Speed 降序优先、Latency 升序次优 /
	/// Sort key: Speed descending first, Latency ascending second
	fn sort_key(&self) -> (std::cmp::Reverse<u8>, std::cmp::Reverse<u128>, u128) {
		match self {
			RaceScore::Speed(bps) => (std::cmp::Reverse(1), std::cmp::Reverse(*bps), 0),
			RaceScore::Latency(ms) => (std::cmp::Reverse(0), std::cmp::Reverse(0), *ms),
		}
	}
}

/// 竞速样本的日志展示值：Speed 档 `{MB/s}-{ms}ms`（速度-全程耗时），
/// Latency 档 `{ms}ms`（无吞吐可报时单列耗时）。/ Display value of a
/// race sample: Speed tier `{MB/s}-{ms}ms` (throughput-total time),
/// Latency tier `{ms}ms` (total time alone when no throughput is known).
///
/// Params：
/// - `score` (`RaceScore`)：样本评分 / Sample score
/// - `elapsed` (`Duration`)：样本全程耗时 / Total sample time
fn race_score_text(score: RaceScore, elapsed: Duration) -> String {
	match score {
		RaceScore::Speed(bps) => {
			format!(
				"{:.2}MB/s-{}ms",
				bps as f64 / 1048576.0,
				elapsed.as_millis()
			)
		}
		RaceScore::Latency(ms) => format!("{ms}ms"),
	}
}

/// 借用配置竞速结果：胜出的密钥组（ech + 按速度排好的地址池 + TTL +
/// 展示用标签）。/ Race outcome: the winning key group (ech + speed-ranked
/// addr pool + TTL + display label).
struct RacePick {
	ech_list: Vec<u8>,
	addrs: Vec<SocketAddr>,
	ttl: Duration,
	/// 日志用：胜出地址来自的源域 / For logging: the source domain of the
	/// winning address
	source: String,
	/// 日志用：胜出地址 / For logging: the winning address
	best_addr: SocketAddr,
	/// 日志用：胜出评分（吞吐 B/s 或延迟 ms）/ For logging: the winning
	/// score (throughput B/s or latency ms)
	best: RaceScore,
	/// 日志用：胜出样本全程耗时（连接+握手+读体）/ For logging: the
	/// winning sample's total probe time (connect + handshake + body read)
	elapsed: Duration,
}

/// 完整解析一份借用配置：DoH 多源域查询 → 密钥分组地址池竞速 → Borrowed。
/// 供首次内联借用与后台刷新共用；不写槽位，由调用方决定落盘时机。
/// Resolves a full borrowed config: multi-source DoH lookup → key-group
/// addr-pool race → Borrowed. Shared by the inline first borrow and the
/// background refresh; does not touch the slot — the caller decides when
/// to write.
///
/// Params：
/// - `doh_client` (`&Client`)：执行 DoH 查询的传输客户端 / Transport client for the DoH lookup
pub(super) async fn resolve_borrowed(doh_client: &Client) -> Option<Borrowed> {
	let cands = doh::lookup_borrowed(doh_client).await;
	if cands.is_empty() {
		return None;
	}

	// 候选竞速：按 ECH 密钥分组后对全池 hint 地址并发测速（真实吞吐），
	// 胜组地址池按评分排序截取；全灭则退回首个候选——与旧「按序取首」
	// 语义一致，per-host 探活仍会兜底 / Candidate race: group by ECH
	// key, then speed-probe the pooled hint addresses concurrently
	// (real throughput); the winning group's pool is score-sorted and
	// truncated. If every probe dies, fall back to the first candidate —
	// same as the old first-in-order semantics, and per-host probing
	// still guards
	let (ech_cfg, addrs, ttl) = match race_borrowed(&cands).await {
		Some(p) => {
			tracing::info!(
				"{}",
				crate::tl!(
					"ech.borrowedPicked",
					source = p.source,
					addr = p.best_addr.to_string(),
					score = race_score_text(p.best, p.elapsed)
				)
			);
			(p.ech_list, p.addrs, p.ttl)
		}
		None => {
			let rec = cands.into_iter().next().expect("non-empty");
			(rec.ech_raw, rec.addrs, rec.ttl)
		}
	};
	// 就绪提示仅在首次借到配置时输出；此后 TTL 刷新静默，
	// 失败路径仍由警告日志暴露 / The ready notice is logged
	// only on the first successful borrow; later TTL refreshes
	// stay silent while failures still surface via warnings
	if !doh::mark_borrowed_logged() {
		tracing::info!("{}", crate::tl!("ech.borrowedReady"));
	}
	Some(Borrowed {
		ech_list: ech_cfg,
		addrs,
		expires: Instant::now() + ttl,
	})
}

/// 多候选借用配置竞速：先按 ECH 密钥把候选分组（同密钥组的 hint 地址
/// 可互相混用——实测绝大多数源域发布的是 CF 全网共享的同一份配置），
/// 对全池地址并发 `probe_addr_speed`（统一打 speed.cloudflare.com 的
/// 测速对象，实测吞吐而非仅握手延迟），取评分最高的地址所在密钥组，
/// 其地址池按评分排序后截断保留 [`RACE_KEEP_ADDRS`] 个。
/// 全部探活失败返回 None（调用方退回首个候选——与旧「按序取首」语义
/// 一致，per-host 探活仍会兜底）。
/// Race across borrowed-config candidates: group by ECH key first (hint
/// addresses within one key group are interchangeable — most sources
/// measured publishing literally the same CF network-wide config), then
/// run `probe_addr_speed` on the pooled addresses (all hitting the same
/// speed.cloudflare.com object — real throughput, not just handshake
/// RTT). The winning key group is whichever produced the best-scoring
/// address; its pooled addresses are sorted by score and truncated to
/// [`RACE_KEEP_ADDRS`]. None when every probe fails (the caller falls
/// back to the first candidate — same as the old first-in-order
/// semantics, and per-host probing still guards).
///
/// Params：
/// - `cands` (`&[doh::RecordExtract]`)：DoH 查得的借用候选记录 / Borrowed candidate records from the DoH lookup
async fn race_borrowed(cands: &[doh::RecordExtract]) -> Option<RacePick> {
	use std::collections::HashSet;

	// 1) 对全部 (候选, hint地址) 并发测速；同一地址只探一次 /
	// 1) Speed-probe every (candidate, hint addr) concurrently; each
	// unique address only once
	let mut set = tokio::task::JoinSet::new();
	let mut seen: HashSet<SocketAddr> = HashSet::new();
	for (i, c) in cands.iter().enumerate() {
		for addr in &c.addrs {
			if !seen.insert(*addr) {
				continue;
			}
			let ech_list = c.ech_raw.clone();
			let addr = *addr;
			set.spawn(async move {
				probe_addr_speed(&ech_list, addr)
					.await
					.map(|s| (i, addr, s))
			});
		}
	}
	// 2) 收集全部样本（首个通过即返回会退化成握手竞速——速度层要等读体，
	// 收集完排序更准）/ 2) Collect ALL samples (returning at the first
	// success would degrade to a handshake race — the Speed tier needs the
	// body read, so rank after collection)
	let mut samples: Vec<(usize, SocketAddr, Duration, usize)> = Vec::new();
	while let Some(joined) = set.join_next().await {
		if let Ok(Some((i, a, (el, n)))) = joined {
			samples.push((i, a, el, n));
		}
	}
	if samples.is_empty() {
		return None;
	}
	// 3) 全局最优地址 → 其密钥组（同 ech_raw 的候选可互换 hint 地址）/
	// 3) Global best address → its key group (same-ech_raw candidates can
	// interchange hint addresses)
	samples.sort_by_key(|x| RaceScore::of(x.2, x.3).sort_key());
	// 逐样本列出实测值（按评分排序，最快在前）；探活失败的地址不在
	// 样本里、无法展示。样本逐条较啰嗦，降为 debug——info 只保留
	// borrowedPicked 胜出记录 / List every sample in score order
	// (fastest first); failed probes never became samples and can't be
	// shown. Per-sample lines are noisy — demoted to debug; info keeps
	// only the borrowedPicked winner record
	for (i, a, el, n) in &samples {
		tracing::debug!(
			"{}",
			crate::tl!(
				"ech.borrowedRaceSample",
				source = cands[*i].source,
				addr = a.to_string(),
				score = race_score_text(RaceScore::of(*el, *n), *el)
			)
		);
	}
	let (win_i, win_addr, win_el, win_bytes) = samples[0];
	let key = &cands[win_i].ech_raw;

	// 4) 胜组地址池 = 组内全部候选的 hint 并集，按已测样本排序、未测排尾 /
	// 4) Winning group's addr pool = union of its candidates' hints, sorted
	// by measured sample, unprobed last
	let mut pool: Vec<(SocketAddr, RaceScore)> = Vec::new();
	let mut pool_seen: HashSet<SocketAddr> = HashSet::new();
	for c in cands.iter().filter(|c| c.ech_raw == *key) {
		for a in &c.addrs {
			if pool_seen.insert(*a) {
				let sc = samples
					.iter()
					.find(|(_, sa, _, _)| sa == a)
					.map(|(_, _, el, n)| RaceScore::of(*el, *n))
					.unwrap_or(RaceScore::Latency(u128::MAX));
				pool.push((*a, sc));
			}
		}
	}
	pool.sort_by_key(|(_, s)| s.sort_key());
	let mut addrs: Vec<SocketAddr> = pool.iter().map(|(a, _)| *a).collect();
	addrs.truncate(RACE_KEEP_ADDRS);
	// 胜出地址置首（双保险：排序后本来就该在首）/ Winner first (belt &
	// braces — sorting should already put it there)
	if let Some(p) = addrs.iter().position(|a| *a == win_addr) {
		addrs.swap(0, p);
	}
	let ttl = cands
		.iter()
		.filter(|c| c.ech_raw == *key)
		.map(|c| c.ttl)
		.min()
		.unwrap_or(doh::BORROWED_TTL_FALLBACK);
	Some(RacePick {
		ech_list: cands[win_i].ech_raw.clone(),
		addrs,
		ttl,
		source: cands[win_i].source.clone(),
		best_addr: win_addr,
		best: RaceScore::of(win_el, win_bytes),
		elapsed: win_el,
	})
}
