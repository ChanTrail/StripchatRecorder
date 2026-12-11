//! ECH 借用配置的 DNS 侧：公共 DoH 端点表（dns-json 与 RFC 8484
//! wire-format 两种格式，按端点声明）、HTTPS（type 65）记录查询、
//! `ech=` / `ipv4hint=` / `ipv6hint=` 解析与「源域 × 端点」借用矩阵。
//!
//! DNS side of the borrowed ECH config: the public DoH endpoint table
//! (both dns-json and RFC 8484 wire-format flavors, declared per endpoint),
//! HTTPS (type 65) record queries, `ech=` / `ipv4hint=` / `ipv6hint=`
//! parsing and the "source domain × endpoint" borrow matrix.
//!
//! 按职责拆分为以下子模块（父模块只做组装与统一再导出，模块内 API 路径不变）：
//!
//! - [`endpoints`]：公共 DoH 端点格式、端点表与单请求超时
//! - [`record`]：借用记录提取结果与竞速共用的 TTL 兜底
//! - [`logged`]：首次借用就绪提示的一次性标记
//! - [`extract`]：JSON/wire 两种通道共用的借用内容收尾构造
//! - [`json`]：dns-json 通道的 HTTPS 记录查询与文本参数解析
//! - [`wire`]：RFC 8484 wire-format 通道的报文编码、应答解析与借用提取
//! - [`lookup`]：借用源域池、「源域 × 端点」查询编排与并行借用入口
//!
//! Split into submodules by concern (the parent only assembles them and
//! re-exports the module-internal API; paths inside the module are unchanged):
//!
//! - [`endpoints`]: public DoH endpoint flavors, endpoint table and per-request timeout
//! - [`record`]: extracted borrowed-record model and the TTL fallback shared by racing
//! - [`logged`]: one-shot marker for the first borrowed-config-ready notice
//! - [`extract`]: shared borrowable-content finalization for the JSON/wire channels
//! - [`json`]: dns-json HTTPS-record queries and presentation-parameter parsing
//! - [`wire`]: RFC 8484 wire-format message encoding, response parsing and extraction
//! - [`lookup`]: borrow-source pool, "source domain × endpoint" orchestration and parallel lookup entry

// ─── 子模块 / Submodules ─────────────────────────────────────────────────────

/// 公共 DoH 端点表与请求格式 / Public DoH endpoint table and request flavors
mod endpoints;
/// JSON/wire 共用的借用内容收尾构造 / Shared borrowable-content finalization for JSON/wire
mod extract;
/// dns-json 查询与文本解析 / dns-json queries and presentation parsing
mod json;
/// 首次借用就绪提示标记 / First borrowed-config-ready notice marker
mod logged;
/// 「源域 × 端点」借用编排 / "Source domain × endpoint" borrow orchestration
mod lookup;
/// 借用记录提取结果与 TTL 兜底 / Borrowed-record extraction result and TTL fallback
mod record;
/// RFC 8484 wire-format 查询与解析 / RFC 8484 wire-format queries and parsing
mod wire;

// ─── 统一再导出（模块内 API 路径保持 crate::ech::doh::* 不变）────────────────
// ─── Unified re-exports (module-internal API paths stay `crate::ech::doh::*`) ─

pub(super) use logged::mark_borrowed_logged;
pub(super) use lookup::lookup_borrowed;
pub(super) use record::{BORROWED_TTL_FALLBACK, RecordExtract};
