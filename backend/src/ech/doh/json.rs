//! dns-json 通道：HTTPS（type 65）记录查询、文本表示中的 `ech=` /
//! `ipv4hint=` / `ipv6hint=` 参数解析与借用内容提取。
//!
//! dns-json channel: HTTPS (type 65) record queries, parsing of the
//! `ech=` / `ipv4hint=` / `ipv6hint=` parameters in presentation text,
//! and extraction of borrowable content.

use super::endpoints::DOH_TIMEOUT;
use super::extract::build_extract;
use super::record::RecordExtract;
use crate::core::error::{AppError, Result};
use base64::Engine;
use std::net::{IpAddr, SocketAddr};
use wreq::Client;

/// 一条 HTTPS（type 65）记录应答：TTL + 文本表示（`1 . alpn=… ech=…`）。
/// One HTTPS (type 65) record answer: TTL + presentation text.
struct RecordAnswer {
	/// 应答记录 TTL（秒）/ Answer-record TTL in seconds
	ttl: u64,
	/// HTTPS 记录的文本表示 / Presentation text of the HTTPS record
	data: String,
}

/// 向单个 dns-json 端点查询域名的 HTTPS 记录并提取借用内容。
/// Queries one dns-json endpoint for the domain's HTTPS record and extracts
/// the borrowable parts.
///
/// Params：
/// - `client` (`&Client`)：执行 DoH 查询的传输客户端 / Transport client for the DoH query
/// - `endpoint` (`&str`)：dns-json 端点 URL / dns-json endpoint URL
/// - `name` (`&str`)：待查询的借用源域 / Borrow source domain to query
pub(super) async fn query_json(
	client: &Client,
	endpoint: &str,
	name: &str,
) -> Result<Option<RecordExtract>> {
	let records = fetch_https_records(client, endpoint, name).await?;
	extract_record(name, &records)
}

/// 向单个 dns-json 端点查询域名的 HTTPS 记录，只返回原始应答列表。
/// Queries one dns-json endpoint for the domain's HTTPS records and returns
/// the raw answer list.
///
/// Params：
/// - `client` (`&Client`)：执行 DoH 查询的传输客户端 / Transport client for the DoH query
/// - `endpoint` (`&str`)：dns-json 端点 URL / dns-json endpoint URL
/// - `name` (`&str`)：待查询的借用源域 / Borrow source domain to query
async fn fetch_https_records(
	client: &Client,
	endpoint: &str,
	name: &str,
) -> Result<Vec<RecordAnswer>> {
	// 查询参数均为 ASCII 安全字符（域名 + 常量），直接拼接 /
	// query params are all ASCII-safe (a domain name plus constants) —
	// plain concatenation is fine
	let url = format!("{endpoint}?name={name}&type=HTTPS");
	let resp = client
		.get(&url)
		.header(wreq::header::ACCEPT, "application/dns-json")
		.timeout(DOH_TIMEOUT)
		.send()
		.await?;
	let body: serde_json::Value = resp.json().await?;
	// dns-json 应答的 Status 即 RCODE：非 0（如 4=Not Implemented）视为
	// 传输级失败，让调用方换格式/端点重试 / The dns-json Status field IS
	// the RCODE: a non-zero value (e.g. 4=Not Implemented) counts as a
	// transport failure so the caller can retry another flavor/endpoint
	if let Some(rcode) = body["Status"].as_i64()
		&& rcode != 0
	{
		return Err(AppError::Other(format!("DoH Status={rcode}")));
	}

	let mut out = Vec::new();
	let empty = Vec::new();
	for ans in body["Answer"].as_array().unwrap_or(&empty) {
		// 65 = HTTPS 记录 / 65 = HTTPS record
		if ans["type"].as_u64() != Some(65) {
			continue;
		}
		let Some(data) = ans["data"].as_str() else {
			continue;
		};
		out.push(RecordAnswer {
			ttl: ans["TTL"].as_u64().unwrap_or(0),
			data: data.to_string(),
		});
	}
	Ok(out)
}

/// 从记录列表提取借用内容：需至少一条 ech= 且至少一个 IP hint，否则 None。
/// Extracts the borrowable parts from a record list: requires at least one
/// ech= and one IP hint, otherwise None.
///
/// Params：
/// - `name` (`&str`)：记录来源的借用源域 / Borrow source domain this record came from
/// - `records` (`&[RecordAnswer]`)：dns-json 原始 HTTPS 应答列表 / Raw dns-json HTTPS answer list
fn extract_record(name: &str, records: &[RecordAnswer]) -> Result<Option<RecordExtract>> {
	// name 即借用源域，透传给 RecordExtract.source 供竞速探活当 ECH
	// 目标主机 / name IS the borrow source domain — forwarded to
	// RecordExtract.source as the ECH target for race probing
	let mut ttl_min: Option<u64> = None;
	let mut ech_raw: Option<Vec<u8>> = None;
	let mut addrs: Vec<SocketAddr> = Vec::new();
	for rec in records {
		if rec.ttl > 0 {
			ttl_min = Some(ttl_min.map_or(rec.ttl, |m| m.min(rec.ttl)));
		}
		if ech_raw.is_none()
			&& let Some(b64) = extract_svcb_param(&rec.data, "ech=")
			&& let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(b64)
			&& !raw.is_empty()
		{
			ech_raw = Some(raw);
		}
		if let Some(hint) = extract_svcb_param(&rec.data, "ipv4hint=") {
			addrs.extend(
				hint.split(',')
					.filter_map(|s| s.trim().parse::<IpAddr>().ok())
					.map(|ip| SocketAddr::new(ip, 443)),
			);
		}
		if let Some(hint) = extract_svcb_param(&rec.data, "ipv6hint=") {
			addrs.extend(
				hint.split(',')
					.filter_map(|s| s.trim().parse::<IpAddr>().ok())
					.map(|ip| SocketAddr::new(ip, 443)),
			);
		}
	}

	build_extract(ech_raw, addrs, ttl_min, name)
}

/// 从 HTTPS 记录的文本表示中提取某个 SvcParam 值（形如 `key="..."`，兼容
/// 不带引号的形式——dns-json 各家实现不一）。
/// Extracts one SvcParam value from an HTTPS record's presentation text
/// (`key="..."`; also tolerates the unquoted form — dns-json providers differ).
///
/// Params：
/// - `data` (`&'a str`)：HTTPS 记录的文本表示 / Presentation text of the HTTPS record
/// - `key` (`&str`)：待提取的 SvcParam 键（含结尾 `=`）/ SvcParam key to extract (including the trailing `=`)
fn extract_svcb_param<'a>(data: &'a str, key: &str) -> Option<&'a str> {
	let pos = data.find(key)? + key.len();
	let rest = &data[pos..];
	if let Some(quoted) = rest.strip_prefix('"') {
		let end = quoted.find('"')?;
		return Some(&quoted[..end]);
	}
	let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
	Some(&rest[..end]).filter(|s| !s.is_empty())
}
