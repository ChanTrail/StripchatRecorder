//! 借用记录模型：HTTPS 记录提取出的 ECH 配置、钉接地址、来源域与 TTL，
//! 以及竞速胜组缺省 TTL 的模块间共享兜底。
//!
//! Borrowed-record model: the ECH config, pin addresses, source domain and
//! TTL extracted from an HTTPS record, plus the module-shared fallback TTL
//! for a race-winning group without one.

use std::net::SocketAddr;
use std::time::Duration;

/// 记录未给 TTL 时的默认缓存时长；竞速胜组无 TTL 时亦用 /
/// Default TTL when the record gives none; also the race pick's fallback
pub(in crate::ech) const BORROWED_TTL_FALLBACK: Duration = Duration::from_secs(300);

/// 从 HTTPS 记录提取出的可借用内容：ECH 配置 + 钉接地址 + TTL。
/// What an HTTPS record yields for borrowing: the ECH config, pin
/// addresses, and the TTL.
pub(in crate::ech) struct RecordExtract {
	/// `ipv4hint=` / `ipv6hint=` 钉接地址（含 :443 端口）/
	/// Pin addresses from the `ipv4hint=` / `ipv6hint=` params (`:443`)
	pub(in crate::ech) addrs: Vec<SocketAddr>,
	/// 建议缓存时长（经上下限钳制）/ Suggested cache TTL (clamped)
	pub(in crate::ech) ttl: Duration,
	/// 记录来源的借用源域（竞速探活时作为 ECH 目标主机——本 zone 必然
	/// 可回源，不会 zone-miss）/ The source domain this record came from
	/// (used as the ECH target host when race-probing — its own zone is
	/// always routable, so no zone-miss)
	pub(in crate::ech) source: String,
	/// 原始 ECHConfigList 字节：既是按密钥分组的键，也是直接喂给
	/// `SSL_set1_ech_config_list` 的负载（实测 12/13 个源域发布的是同一
	/// 份 CF 全网共享配置）/ Raw ECHConfigList bytes: doubles as the
	/// key-grouping key and the payload fed straight to
	/// `SSL_set1_ech_config_list` (12/13 sources measured publishing
	/// literally the same CF network-wide config)
	pub(in crate::ech) ech_raw: Vec<u8>,
}
