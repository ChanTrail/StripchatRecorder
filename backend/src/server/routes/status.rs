//! 服务状态探测端点 / Service-status probing endpoint
//!
//! `GET /api/service-status`：并行测量各后端依赖的连通性与延时——SC API
//! （镜像改写生效）、SC 浏览页、GitHub、以及按角色分组的 CDN 域（列表
//! 域/分片域/节点分片/图片域）。每条目返回「普通腿 + ECH 腿」两个并行
//! 探测结果（对齐分片下载双腿竞速的形态）：普通腿走非 ECH 通道（有代理
//! 时经代理），ECH 腿走借用 ECH 通道（未启用时整条缺席）。CDN 提供商仅凭响应头内置识别
//! （各地区解析到的厂商可能不同）。浏览器侧的目标（camgirlfinder 前端
//! 直连）由状态页在前端自测，不在此端点内。
//!
//! `GET /api/service-status`: parallel connectivity + latency probes for
//! every backend dependency — the SC API (mirror rewrite applied), the SC
//! browse page, GitHub, and CDN domains grouped by role (playlist /
//! segment / node-segment / thumbnails). Each item returns two parallel
//! probe results — a plain leg (non-ECH channel, proxy-aware) plus an ECH leg (borrowed
//! ECH channel, absent entirely when disabled) — matching the segment
//! download's dual-leg race. CDN providers are identified from response
//! headers only (the answering vendor can differ per region). Browser-side
//! targets (the frontend's direct camgirlfinder link) are probed by the
//! status page itself, not here.
//!
//! 本文件只负责组装：请求/响应 DTO、axum handler 与对外再导出。
//! This file only does the assembly: request/response DTOs, the axum handler and the
//! public re-exports.
//!
//! 子模块划分 / Submodule layout:
//! - `model`：探测腿、展示条目与条目静态描述等数据模型，及宽松布尔反序列化 /
//!   data models (probe legs, display items, item descriptors) and lenient bool parsing
//! - `targets`：探测目标 URL、CDN 目标枚举、提供商识别与主机名提取 /
//!   probe target URLs, CDN target enumeration, provider detection and host extraction
//! - `probe`：单次探测与结果折算（腿、条目、GitHub 客户端、计时 GET）/
//!   single probes and result folding (legs, items, GitHub client, timed GET)
//! - `collect`：并行调度全部探测并收集结果（handler 与桌面命令共用）/
//!   parallel scheduling and collection of all probes (shared by the handler and desktop)

use crate::server::router::ServerState;
use axum::{
	Json,
	extract::{Query, State},
};
use serde::{Deserialize, Serialize};

mod collect;
mod model;
mod probe;
mod targets;

pub use collect::collect_service_status;
use model::{StatusItem, de_boolish};

/// `GET /api/service-status` 的查询参数 / Query params for `GET /api/service-status`
#[derive(Deserialize)]
pub struct StatusQuery {
	/// 跳过走镜像的条目（scApi 走 sc_mirror_url 时、scBrowse 走
	/// sc_browse_mirror_url 时不重复探测）/ skip mirror-routed items
	/// (scApi when sc_mirror_url is set; scBrowse when sc_browse_mirror_url
	/// is set — they were already probed in the first round)
	#[serde(default, deserialize_with = "de_boolish")]
	skip_mirrored: bool,
}

/// 响应体 / Response payload
#[derive(Serialize)]
pub struct ServiceStatusResp {
	/// 整轮探测耗时（并行执行，约等于最慢一项）/ overall probe elapsed
	/// (parallel — roughly the slowest probe)
	elapsed_ms: u64,
	/// 全部条目 / every probed item
	items: Vec<StatusItem>,
}

/// `GET /api/service-status`：并行探测全部后端依赖并返回条目清单。
/// `skip_mirrored=1` 时跳过走镜像的条目（前端首轮全量探测后改走此参，
/// 镜像条目不重复探测以省流量）。
/// `GET /api/service-status`: probes every backend dependency in parallel
/// and returns the item list. `skip_mirrored=1` skips mirror-routed items
/// (the frontend switches to it after the first full round — mirrored
/// entries need only a single probe, saving traffic).
///
/// Params：
/// - `State(s)` (`State<ServerState>`)：服务器共享状态 / Shared server state
/// - `Query(q)` (`Query<StatusQuery>`)：查询参数 / Query parameters
pub async fn get_service_status(
	State(s): State<ServerState>,
	Query(q): Query<StatusQuery>,
) -> Json<ServiceStatusResp> {
	Json(collect_service_status(&s.app_state, q.skip_mirrored).await)
}
