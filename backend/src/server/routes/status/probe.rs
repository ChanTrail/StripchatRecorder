//! 单次探测子模块：探测超时、GitHub 探测客户端与通用计时 GET，以及把探测结果折算为
//! 探测腿 / 展示条目（含错误摘要与提供商识别顺序）。
//! Single-probe submodule: the probe timeout, the GitHub probe client and the generic
//! timed GET, plus folding probe results into probe legs / display items (including error
//! summaries and the provider-detection order).

use super::model::{ItemSpec, LegStat, StatusItem};
use super::targets::{host_of, provider_from_headers};
use crate::core::error::Result;
use crate::platform::stripchat::ProbeResult;
use std::time::{Duration, Instant};

/// 探测请求超时（远小于生产客户端的 30s——状态页要快速判定）/
/// Probe request timeout (well under the production client's 30s — the
/// status page wants a quick verdict)
const PROBE_TIMEOUT: Duration = Duration::from_secs(8);

/// 错误摘要：取首行、截 160 字符 / Error summary: first line, capped at 160 chars
///
/// Params：
/// - `e` (`&crate::core::error::AppError`)：探测或构建错误 / Probe or build error
pub(super) fn short_err(e: &crate::core::error::AppError) -> String {
	let s = e.to_string();
	let line = s.lines().next().unwrap_or(&s);
	line.chars().take(160).collect()
}

/// 探测结果 → 一条腿：成功记状态码与耗时，失败记错误摘要 /
/// Maps a probe result to one leg: success records the status code and
/// elapsed; failure records the error summary
///
/// Params：
/// - `res` (`Result<ProbeResult>`)：单腿探测结果 / Single-leg probe result
fn leg_of(res: Result<ProbeResult>) -> LegStat {
	match res {
		Ok(p) => LegStat {
			ok: p.status < 500,
			latency_ms: Some(p.elapsed.as_millis() as u64),
			detail: format!("HTTP {}", p.status),
		},
		Err(e) => LegStat {
			ok: false,
			latency_ms: None,
			detail: short_err(&e),
		},
	}
}

/// ECH 探测结果 → (ECH 腿, 提供商提示)：ECH 未启用 → (None, None)
/// （前端隐藏该腿）；启用但主机无通道（借用失败/探活被拒负缓存）→
/// no-ech-channel 失败腿；有通道 → 独立计时结果（CDN 根路径正常回
/// 403/404 同样证明通道可路由，<500 即记连通）。
/// 提供商提示取 ECH 应答的响应头——借道边缘只是转发 TLS，应答仍由
/// 目标主机所在 CDN 签名，普通腿失败/签名缺失时它是有效的识别途径。
/// Maps the ECH probe to (ECH leg, provider hint): (None, None) when ECH
/// is off (frontend hides the leg); a `no-ech-channel` failure leg when
/// enabled but the host has no usable channel (borrow failed / probe-
/// rejected and negative-cached); an independently timed result
/// otherwise — CDN roots legitimately answer 403/404 which still proves
/// the channel routes, so <500 counts as reachable. The provider hint
/// reads the ECH answer's headers — the borrowed edge only forwards TLS,
/// so the answer is still signed by the target host's real CDN, a valid
/// identification path when the plain leg fails or lacks a signature.
///
/// Params：
/// - `res` (`Result<Option<ProbeResult>>`)：ECH 腿探测结果（`None` = 无可用通道）/
///   ECH-leg probe result (`None` = no usable channel)
/// - `ech_enabled` (`bool`)：设置中是否启用 ECH / Whether ECH is enabled in settings
pub(super) fn ech_leg(
	res: Result<Option<ProbeResult>>,
	ech_enabled: bool,
) -> (Option<LegStat>, Option<&'static str>) {
	if !ech_enabled {
		return (None, None);
	}
	match res {
		Ok(Some(p)) => {
			let prov = provider_from_headers(&p.headers);
			(Some(leg_of(Ok(p))), prov)
		}
		Ok(None) => (
			Some(LegStat {
				ok: false,
				latency_ms: None,
				detail: "no-ech-channel".to_string(),
			}),
			None,
		),
		Err(e) => (
			Some(LegStat {
				ok: false,
				latency_ms: None,
				detail: short_err(&e),
			}),
			None,
		),
	}
}

/// 探测结果 → 展示条目：普通腿折算结果；提供商按「普通腿响应头 →
/// ECH 腿应答头 → 静态键」顺序识别（普通腿失败时同样用 ECH 应答头
/// 兜底），ECH 腿原样附带。
/// Maps a probe result to a display item: the plain leg is folded from
/// the probe result; the provider is identified in the order "plain-leg
/// headers → ECH-leg headers → static key" (the ECH headers also cover
/// a failed plain leg); the ECH leg is attached as built.
///
/// Params：
/// - `spec` (`ItemSpec<'_>`)：条目静态描述 / Static item descriptor
/// - `order` (`u16`)：展示排序 / Display order
/// - `res` (`Result<ProbeResult>`)：普通腿探测结果 / Plain-leg probe result
/// - `ech` (`(Option<LegStat>, Option<&'static str>)`)：[`ech_leg`] 的输出（ECH 腿, 提供商提示）/
///   Output of [`ech_leg`] (ECH leg, provider hint)
pub(super) fn to_item(
	spec: ItemSpec<'_>,
	order: u16,
	res: Result<ProbeResult>,
	ech: (Option<LegStat>, Option<&'static str>),
) -> StatusItem {
	let (ech, ech_provider) = ech;
	match res {
		Ok(p) => {
			let provider = provider_from_headers(&p.headers)
				.or(ech_provider)
				.unwrap_or(spec.provider);
			let host = if p.url.is_empty() {
				host_of(spec.url_hint)
			} else {
				host_of(&p.url)
			};
			StatusItem {
				id: spec.id,
				group: spec.group,
				role: spec.role,
				url: p.url.clone(),
				host,
				provider,
				direct: leg_of(Ok(p)),
				ech,
				once: spec.once,
				order,
			}
		}
		Err(e) => StatusItem {
			id: spec.id,
			group: spec.group,
			role: spec.role,
			url: spec.url_hint.to_string(),
			host: host_of(spec.url_hint),
			// 普通腿失败也可用 ECH 应答头兜底识别（借道边缘的应答
			// 仍由目标主机所在 CDN 签名）/ the ECH answer's headers
			// still identify the provider when the plain leg fails
			// (the borrowed edge's answer is signed by the target's CDN)
			provider: ech_provider.unwrap_or(spec.provider),
			direct: leg_of(Err(e)),
			ech,
			once: spec.once,
			order,
		},
	}
}

/// GitHub 探测客户端：沿用 api_proxy_url（更新检查同路径），显式禁用
/// 环境代理避免意外回落 / Probe client for GitHub: rides api_proxy_url
/// (same path as the update check) and explicitly disables env proxies
/// when unset — no surprising fallback
///
/// Params：
/// - `proxy` (`Option<&str>`)：api_proxy_url 代理地址（空或 `None` = 直连）/
///   api_proxy_url proxy address (empty or `None` = direct)
pub(super) fn github_client(proxy: Option<&str>) -> reqwest::Client {
	let mut builder = reqwest::Client::builder()
		.user_agent("stripchat-recorder")
		.timeout(PROBE_TIMEOUT)
		.no_proxy();
	if let Some(p) = proxy.filter(|s| !s.is_empty())
		&& let Ok(px) = reqwest::Proxy::all(p)
	{
		builder = builder.proxy(px);
	}
	builder.build().unwrap_or_default()
}

/// 通用计时 GET（GitHub 等不走 StripchatApi 通道的目标）/
/// Generic timed GET (for targets not riding a StripchatApi channel)
///
/// Params：
/// - `client` (`&reqwest::Client`)：发起请求的 HTTP 客户端 / HTTP client issuing the request
/// - `url` (`&str`)：探测目标 URL / Probe target URL
pub(super) async fn probe_get(client: &reqwest::Client, url: &str) -> Result<ProbeResult> {
	let t0 = Instant::now();
	let resp = client.get(url).timeout(PROBE_TIMEOUT).send().await?;
	Ok(ProbeResult {
		status: resp.status().as_u16(),
		elapsed: t0.elapsed(),
		url: url.to_string(),
		headers: resp.headers().clone(),
	})
}
