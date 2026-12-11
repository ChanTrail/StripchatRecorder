//! 服务状态数据模型子模块：探测腿结果、展示条目、条目静态描述，以及查询参数用的
//! 宽松布尔反序列化。字段名与 serde 属性即前端 JSON 契约，不可随意改动。
//! Service-status data-model submodule: probe-leg outcomes, display items, static item
//! descriptors, and the lenient bool deserializer used by the query params. Field names
//! and serde attributes form the JSON contract with the frontend — do not change lightly.

use serde::{Deserialize, Serialize};

/// 一条探测腿的结果（普通或 ECH）/ one probe leg's outcome (plain or ECH)
#[derive(Serialize)]
pub(super) struct LegStat {
	/// 连通性：拿到 <500 的 HTTP 应答即视为可达 /
	/// reachable: any HTTP response with status <500 counts
	pub(super) ok: bool,
	/// 耗时毫秒（失败项为 null）/ elapsed ms (null on failure)
	pub(super) latency_ms: Option<u64>,
	/// 详情：HTTP 状态或错误摘要 / detail: HTTP status or error summary
	pub(super) detail: String,
}

/// 单个探测条目：普通腿与 ECH 腿同时返回（对齐分片下载双腿竞速的形态，
/// 前端并列显示）/ One probed item: plain + ECH legs returned together
/// (matching the segment download's dual-leg race — the frontend shows
/// them side by side)
#[derive(Serialize)]
pub(super) struct StatusItem {
	/// 稳定 id（前端 i18n 键后缀）/ stable id (frontend i18n key suffix)
	pub(super) id: &'static str,
	/// 分组：backend（后端服务）/ cdn（CDN 域）/ group id: `backend` or `cdn`
	pub(super) group: &'static str,
	/// CDN 条目角色（仅 CDN 组）：playlist/media/node/thumb/ech /
	/// CDN item role (cdn group only): playlist/media/node/thumb/ech
	#[serde(skip_serializing_if = "Option::is_none")]
	pub(super) role: Option<&'static str>,
	/// 实际请求的 URL（镜像改写后）/ effective probed URL (post mirror)
	pub(super) url: String,
	/// 目标主机 / target host
	pub(super) host: String,
	/// 提供商键（前端翻译；空串 = 未识别，不显示徽标）/ provider key
	/// (translated by the frontend; empty = unrecognized, badge hidden)
	pub(super) provider: &'static str,
	/// 普通腿（生产配置下的非 ECH 通道，有代理时经代理）/ plain leg (the
	/// non-ECH channel under the production config — proxy-aware)
	pub(super) direct: LegStat,
	/// ECH 腿：ECH 未启用/不适用 → null（前端隐藏该腿）；启用但主机无
	/// 通道 → no-ech-channel 失败腿；有通道 → 独立计时结果。整条腿绝对
	/// 只走 ECH、绝不退回普通客户端；「解析通道 + 发请求」共享探测预算，
	/// 超时按失败腿呈现（等效超时）/ ECH leg: null when ECH is off or
	/// not applicable (the frontend hides it); a `no-ech-channel` failure
	/// leg when enabled but the host has no usable channel; an
	/// independently timed result otherwise. The leg is strictly ECH-only
	/// — never falls back to the plain client; "resolve channel + request"
	/// share the probe budget, and overrunning it is reported as a
	/// timeout-class failure leg
	#[serde(skip_serializing_if = "Option::is_none")]
	pub(super) ech: Option<LegStat>,
	/// 一次性探测项（走镜像的条目前端只测一轮即冻结，省流量）/
	/// one-shot probe item (mirror-routed entries are probed in the first
	/// round only — the frontend freezes them afterwards to save traffic)
	pub(super) once: bool,
	/// 展示排序（前端按 group+order 排）/ display order (frontend sorts by group+order)
	#[serde(skip)]
	pub(super) order: u16,
}

/// 宽松布尔反序列化：serde_urlencoded 原生只认 "true"/"false"，这里额外
/// 接受 "1"/"yes"/"on"——URL 查询串惯用 `?flag=1` /
/// Lenient bool deserialization: serde_urlencoded natively accepts only
/// "true"/"false"; this additionally takes "1"/"yes"/"on" — the `?flag=1`
/// convention common in query strings
///
/// Params：
/// - `d` (`D: serde::Deserializer<'de>`)：serde 反序列化器 / serde deserializer
pub(super) fn de_boolish<'de, D>(d: D) -> std::result::Result<bool, D::Error>
where
	D: serde::Deserializer<'de>,
{
	Ok(matches!(
		String::deserialize(d)?.as_str(),
		"1" | "true" | "yes" | "on"
	))
}

/// 条目静态描述（探测前已知的信息）/ Static item descriptor (everything
/// known before the probe runs)
pub(super) struct ItemSpec<'a> {
	/// 条目 id（前端 i18n）/ item id (frontend i18n)
	pub(super) id: &'static str,
	/// 分组 / group
	pub(super) group: &'static str,
	/// CDN 角色（非 CDN 组为 None）/ CDN role (None outside the cdn group)
	pub(super) role: Option<&'static str>,
	/// 探测目标 URL 提示（失败回退展示）/ probe target URL hint
	/// (fallback display on failure)
	pub(super) url_hint: &'a str,
	/// 静态提供商键 / static provider key
	pub(super) provider: &'static str,
	/// 是否一次性探测项 / one-shot probe item
	pub(super) once: bool,
}
