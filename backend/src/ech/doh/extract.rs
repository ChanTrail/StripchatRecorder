//! JSON/wire 两种应答通道共用的借用内容收尾：齐备性判断与 TTL 钳制。
//!
//! Shared finalization of borrowable content for both JSON and wire answer
//! channels: completeness checks and TTL clamping.

use super::record::{BORROWED_TTL_FALLBACK, RecordExtract};
use crate::core::error::Result;
use std::net::SocketAddr;
use std::time::Duration;

/// 借用配置正缓存下限（ECH 公钥轮换快，太短没意义）/
/// Borrowed-config cache floor (ECH keys rotate quickly; shorter buys little)
const BORROWED_TTL_MIN: Duration = Duration::from_secs(60);
/// 借用配置正缓存上限 / Borrowed-config cache cap
const BORROWED_TTL_MAX: Duration = Duration::from_secs(3600);
/// 记录未给 TTL 时的默认缓存时长 / Default TTL when the record gives none
const BORROWED_TTL_DEFAULT: Duration = BORROWED_TTL_FALLBACK;

/// 两种格式的共用收尾：ech 原文 + hint 地址齐全才构造
/// `EchConfig`（TTL 取记录最小值并钳制）。
/// Shared tail for both flavors: only builds the `EchConfig` when raw ech
/// bytes and at least one hint address exist (TTL = record minimum, clamped).
///
/// Params：
/// - `ech_raw` (`Option<Vec<u8>>`)：原始 ECHConfigList 字节（缺省则不可借用）/ Raw ECHConfigList bytes (absence means not borrowable)
/// - `addrs` (`Vec<SocketAddr>`)：`ipv4hint=` / `ipv6hint=` 钉接地址 / Pin addresses from `ipv4hint=` / `ipv6hint=`
/// - `ttl_min` (`Option<u64>`)：记录给出的最小 TTL 秒数 / Minimum TTL seconds given by the records
/// - `source` (`&str`)：记录来源的借用源域 / Borrow source domain this record came from
pub(super) fn build_extract(
	ech_raw: Option<Vec<u8>>,
	addrs: Vec<SocketAddr>,
	ttl_min: Option<u64>,
	source: &str,
) -> Result<Option<RecordExtract>> {
	let (Some(raw), false) = (ech_raw, addrs.is_empty()) else {
		return Ok(None);
	};
	// 合法性不在此校验：raw 原样进 `SSL_set1_ech_config_list`，格式非法
	// 会在握手时报错、被探活判 Bad / Validity is not checked here: the raw
	// bytes go straight into `SSL_set1_ech_config_list`; malformed input
	// fails the handshake and the probe marks it Bad
	let ttl = ttl_min
		.map(Duration::from_secs)
		.unwrap_or(BORROWED_TTL_DEFAULT)
		.clamp(BORROWED_TTL_MIN, BORROWED_TTL_MAX);
	Ok(Some(RecordExtract {
		addrs,
		ttl,
		source: source.to_string(),
		ech_raw: raw,
	}))
}
