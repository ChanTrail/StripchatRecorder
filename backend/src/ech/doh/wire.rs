//! RFC 8484 wire-format 通道：DNS 查询报文编码、应答报文解析、SVCB
//! 参数提取与借用内容构造。
//!
//! RFC 8484 wire-format channel: DNS query-message encoding, response-message
//! parsing, SVCB parameter extraction and borrowable-content construction.

use super::endpoints::DOH_TIMEOUT;
use super::extract::build_extract;
use super::record::RecordExtract;
use crate::core::error::{AppError, Result};
use base64::Engine;
use std::net::{IpAddr, SocketAddr};
use wreq::Client;

/// 向单个 wire-format 端点查询域名的 HTTPS 记录并提取借用内容。
/// Queries one wire-format endpoint for the domain's HTTPS record and
/// extracts the borrowable parts.
///
/// Params：
/// - `client` (`&Client`)：执行 DoH 查询的传输客户端 / Transport client for the DoH query
/// - `endpoint` (`&str`)：wire-format 端点 URL / wire-format endpoint URL
/// - `name` (`&str`)：待查询的借用源域 / Borrow source domain to query
pub(super) async fn query_wire(
	client: &Client,
	endpoint: &str,
	name: &str,
) -> Result<Option<RecordExtract>> {
	let records = fetch_wire_records(client, endpoint, name).await?;
	extract_wire_records(name, &records)
}

// ---- RFC 8484 wire-format 通道 / wire-format channel ----

/// 一条 wire-format HTTPS RR 中已解析出的借用素材。
/// Borrowable pieces already parsed out of one wire-format HTTPS RR.
struct WireAnswer {
	/// 应答记录 TTL（秒）/ Answer-record TTL in seconds
	ttl: u64,
	/// 原始 ECHConfigList 字节 / Raw ECHConfigList bytes
	ech: Option<Vec<u8>>,
	/// `ipv4hint` / `ipv6hint` 钉接地址（含 :443 端口）/
	/// Pin addresses from `ipv4hint` / `ipv6hint` (`:443`)
	addrs: Vec<SocketAddr>,
}

/// DNS 查询报文里固定的 16 位 ID（DoH 走 TLS 无欺骗风险，固定值只用于
/// 校验应答确属本查询）。/ Fixed 16-bit query ID (DoH rides TLS so spoofing
/// is a non-issue — the constant only lets us verify the response belongs
/// to our query).
const WIRE_QUERY_ID: u16 = 0x5CA7;
/// DNS type HTTPS / DNS type HTTPS
const QTYPE_HTTPS: u16 = 65;
/// DNS class IN / DNS class IN
const QCLASS_IN: u16 = 1;
/// SVCB param key：ech / SVCB param key: ech
const SVC_KEY_ECH: u16 = 5;
/// SVCB param key：ipv4hint / SVCB param key: ipv4hint
const SVC_KEY_IPV4HINT: u16 = 4;
/// SVCB param key：ipv6hint / SVCB param key: ipv6hint
const SVC_KEY_IPV6HINT: u16 = 6;

/// 向单个 wire-format 端点查询域名的 HTTPS 记录：手工编码查询报文 →
/// `GET ?dns=<base64url>` → 解析应答里的全部 type-65 RR。
/// Queries one wire-format endpoint for the domain's HTTPS records:
/// hand-encode the query message → `GET ?dns=<base64url>` → parse every
/// type-65 RR in the answer.
///
/// Params：
/// - `client` (`&Client`)：执行 DoH 查询的传输客户端 / Transport client for the DoH query
/// - `endpoint` (`&str`)：wire-format 端点 URL / wire-format endpoint URL
/// - `name` (`&str`)：待查询的借用源域 / Borrow source domain to query
async fn fetch_wire_records(
	client: &Client,
	endpoint: &str,
	name: &str,
) -> Result<Vec<WireAnswer>> {
	let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(wire_query(name));
	// base64url 输出不含特殊字符，直接拼接 / base64url output needs no
	// escaping — plain concatenation
	let url = format!("{endpoint}?dns={encoded}");
	let resp = client
		.get(&url)
		.header(wreq::header::ACCEPT, "application/dns-message")
		.timeout(DOH_TIMEOUT)
		.send()
		.await?;
	let body = resp.bytes().await?;
	parse_dns_message(&body)
}

/// 编码最小 DNS 查询报文：header（RD 位置位、QD=1）+ 一个 type-65
/// question。/ Encodes a minimal DNS query message: header (RD bit set,
/// QD=1) + one type-65 question.
///
/// Params：
/// - `name` (`&str`)：待编码进 question 的域名 / Domain name to encode into the question
fn wire_query(name: &str) -> Vec<u8> {
	let mut q = Vec::with_capacity(name.len() + 18);
	q.extend_from_slice(&WIRE_QUERY_ID.to_be_bytes());
	q.extend_from_slice(&0x0100u16.to_be_bytes()); // flags: RD
	q.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT
	q.extend_from_slice(&[0u8; 6]); // AN/NS/AR = 0
	for label in name.split('.') {
		q.push(label.len() as u8);
		q.extend_from_slice(label.as_bytes());
	}
	q.push(0); // root
	q.extend_from_slice(&QTYPE_HTTPS.to_be_bytes());
	q.extend_from_slice(&QCLASS_IN.to_be_bytes());
	q
}

/// 顺序跳过一个 DNS 域名并返回其结束位置；压缩指针（0xC0）合法地终止
/// 域名，只跳 2 字节不展开。/ Sequentially skips a DNS name and returns the
/// position just past it; a compression pointer (0xC0) legally terminates
/// the name — skipped as 2 bytes without being followed.
///
/// Params：
/// - `msg` (`&[u8]`)：完整 DNS 报文 / Complete DNS message
/// - `pos` (`usize`)：域名起始偏移 / Starting offset of the name
fn skip_name(msg: &[u8], mut pos: usize) -> Option<usize> {
	loop {
		let b = *msg.get(pos)?;
		if b == 0 {
			return Some(pos + 1);
		}
		if b & 0xC0 == 0xC0 {
			return (pos + 2 <= msg.len()).then_some(pos + 2);
		}
		if b & 0xC0 != 0 {
			return None; // 非法标签位模式 / illegal label-bit pattern
		}
		pos += 1 + b as usize;
		if pos > msg.len() {
			return None;
		}
	}
}

/// 解析 DNS 应答报文：校验 ID 回显与 QR/RCODE，跳过 question 区，收集
/// answer 区全部 type-65 RR（TTL + 解析后的 SVCB 借用素材）。
/// Parses a DNS response message: verifies the ID echo plus QR/RCODE, skips
/// the question section and collects every type-65 RR in the answer
/// section (TTL + already-parsed SVCB borrow pieces).
///
/// Params：
/// - `msg` (`&[u8]`)：待解析的 DNS 应答报文 / DNS response message to parse
fn parse_dns_message(msg: &[u8]) -> Result<Vec<WireAnswer>> {
	let id = WIRE_QUERY_ID.to_be_bytes();
	if msg.len() < 12 || msg[0] != id[0] || msg[1] != id[1] || msg[2] & 0x80 == 0 {
		return Err(AppError::Other("非 DNS 应答 / not a DNS response".into()));
	}
	let rcode = msg[3] & 0x0F;
	let qdcount = u16::from_be_bytes([msg[4], msg[5]]) as usize;
	let ancount = u16::from_be_bytes([msg[6], msg[7]]) as usize;
	// 怪癖宽容：doh.360.cn 实测返回 RCODE=5(REFUSED) 却仍带完整应答——
	// 有答案就解析，空答案的非零 RCODE（SERVFAIL/REFUSED）才算失败 /
	// Quirk tolerance: doh.360.cn was observed returning RCODE=5 (REFUSED)
	// while still carrying a full answer — parse whatever answers exist and
	// only treat a non-zero RCODE with an EMPTY answer section as failure
	if rcode != 0 && ancount == 0 {
		return Err(AppError::Other(format!("DNS RCODE={rcode}")));
	}
	let mut pos = 12;
	for _ in 0..qdcount {
		pos = skip_name(msg, pos)
			.and_then(|p| (p + 4 <= msg.len()).then_some(p + 4)) // + QTYPE/QCLASS
			.ok_or_else(|| AppError::Other("DNS question 截断 / truncated DNS question".into()))?;
	}
	let mut out = Vec::new();
	for _ in 0..ancount {
		let Some(rh) = skip_name(msg, pos) else { break };
		if rh + 10 > msg.len() {
			break;
		}
		let rtype = u16::from_be_bytes([msg[rh], msg[rh + 1]]);
		let ttl = u32::from_be_bytes(msg[rh + 4..rh + 8].try_into().unwrap()) as u64;
		let rdlen = u16::from_be_bytes([msg[rh + 8], msg[rh + 9]]) as usize;
		let rd_start = rh + 10;
		if rd_start + rdlen > msg.len() {
			break;
		}
		if rtype == QTYPE_HTTPS {
			let (ech, addrs) = parse_svcb_rdata(&msg[rd_start..rd_start + rdlen]);
			out.push(WireAnswer { ttl, ech, addrs });
		}
		pos = rd_start + rdlen;
	}
	Ok(out)
}

/// 解析一条 SVCB RDATA：priority(2) + target_name + svcparams 列表，
/// 只提取 ech(key 5) 与 ipv4hint/ipv6hint(key 4/6)。
/// Parses one SVCB RDATA: priority(2) + target_name + the svcparams list —
/// only ech (key 5) and ipv4hint/ipv6hint (keys 4/6) are extracted.
///
/// Params：
/// - `rd` (`&[u8]`)：一条 HTTPS RR 的 SVCB RDATA / SVCB RDATA of one HTTPS RR
fn parse_svcb_rdata(rd: &[u8]) -> (Option<Vec<u8>>, Vec<SocketAddr>) {
	let mut ech = None;
	let mut addrs = Vec::new();
	let Some(mut pos) = skip_name(rd, 2) else {
		return (ech, addrs);
	};
	while pos + 4 <= rd.len() {
		let key = u16::from_be_bytes([rd[pos], rd[pos + 1]]);
		let len = u16::from_be_bytes([rd[pos + 2], rd[pos + 3]]) as usize;
		pos += 4;
		if pos + len > rd.len() {
			break;
		}
		let val = &rd[pos..pos + len];
		match key {
			SVC_KEY_IPV4HINT => {
				for c in val.as_chunks::<4>().0 {
					addrs.push(SocketAddr::new(
						IpAddr::V4(std::net::Ipv4Addr::from(*c)),
						443,
					));
				}
			}
			SVC_KEY_IPV6HINT => {
				for c in val.as_chunks::<16>().0 {
					addrs.push(SocketAddr::new(
						IpAddr::V6(std::net::Ipv6Addr::from(*c)),
						443,
					));
				}
			}
			SVC_KEY_ECH if ech.is_none() && !val.is_empty() => ech = Some(val.to_vec()),
			_ => {}
		}
		pos += len;
	}
	(ech, addrs)
}

/// wire 应答列表 → 借用内容：逻辑同 `extract_record`，只是数据已是
/// 解析好的二进制而非文本表示。/ Wire answer list → borrowable parts: same
/// logic as `extract_record`, but the data arrives already parsed as
/// binary rather than presentation text.
///
/// Params：
/// - `name` (`&str`)：记录来源的借用源域 / Borrow source domain this record came from
/// - `records` (`&[WireAnswer]`)：wire-format HTTPS 应答列表 / wire-format HTTPS answer list
fn extract_wire_records(name: &str, records: &[WireAnswer]) -> Result<Option<RecordExtract>> {
	let mut ttl_min: Option<u64> = None;
	let mut ech_raw: Option<Vec<u8>> = None;
	let mut addrs: Vec<SocketAddr> = Vec::new();
	for rec in records {
		if rec.ttl > 0 {
			ttl_min = Some(ttl_min.map_or(rec.ttl, |m| m.min(rec.ttl)));
		}
		if ech_raw.is_none()
			&& let Some(raw) = &rec.ech
		{
			ech_raw = Some(raw.clone());
		}
		addrs.extend(rec.addrs.iter().copied());
	}
	build_extract(ech_raw, addrs, ttl_min, name)
}
