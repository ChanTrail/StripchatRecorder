//! 服务状态页 CDN 探测子模块：直连基线腿与严格 ECH 腿各一次计时 GET，
//! 供状态页逐域度量 CDN 链路（不走 `cdn_get` 的 TLD 竞速）。
//! Status-page CDN probe submodule: one timed GET each for the direct
//! baseline leg and the strictly-ECH leg, letting the status page measure
//! the CDN link per domain (no `cdn_get` TLD race).

use super::super::StripchatApi;
use super::super::net::https_host;
use crate::core::error::{AppError, Result};

impl StripchatApi {
	/// 服务状态页探测：经 CDN 普通客户端 GET url——非 ECH 基线腿，一次
	/// 计时请求（不走 cdn_get 的 TLD 竞速——状态页要逐域单独度量）。
	/// Status-page probe: a single timed GET via the plain CDN client —
	/// the non-ECH baseline leg (no cdn_get TLD race — the status page
	/// measures each domain alone).
	pub(crate) async fn probe_cdn_direct(&self, url: &str) -> Result<super::super::ProbeResult> {
		let t0 = std::time::Instant::now();
		let resp = self
			.cdn_client
			.get(url)
			.header("Referer", self.referer_base())
			.timeout(super::super::PROBE_TIMEOUT)
			.send()
			.await?;
		Ok(super::super::ProbeResult {
			status: resp.status().as_u16(),
			elapsed: t0.elapsed(),
			url: url.to_string(),
			headers: resp.headers().clone(),
		})
	}

	/// 服务状态页探测：经 CDN ECH 通道 GET url——整条腿绝对只走 ECH：
	/// `ech_client_for` 拿不到探活通过的通道就返回 None（记
	/// no-ech-channel 失败腿），**绝不退回普通客户端**；「解析通道 +
	/// 发请求」共享一个探测预算，超出即按「ECH 不通」的超时失败返回——
	/// 状态页把该腿记为失败点（等效超时），而不会拖垮整条目本轮缺席。
	/// Status-page probe: a timed GET via the CDN ECH channel — the leg is
	/// strictly ECH-only: `ech_client_for` yields None when no
	/// probe-passed channel exists (a no-ech-channel failure leg) and
	/// **never falls back to the plain client**; "resolve channel +
	/// request" share one probe budget — past it the leg returns a
	/// timeout-class failure (the page plots a failure point, equivalent
	/// to a timeout) instead of dragging the whole item past the
	/// collection deadline.
	pub(crate) async fn probe_cdn_ech(
		&self,
		url: &str,
	) -> Result<Option<super::super::ProbeResult>> {
		let (Some(ech), Some(host)) = (&self.cdn_ech, https_host(url)) else {
			return Ok(None);
		};
		tokio::time::timeout(super::super::PROBE_TIMEOUT, async {
			let Some(client) = ech.ech_client_for(&host).await else {
				return Ok(None);
			};
			let t0 = std::time::Instant::now();
			let resp = client
				.get(url)
				.header("Referer", self.referer_base())
				.send()
				.await?;
			Ok(Some(super::super::ProbeResult {
				status: resp.status().as_u16(),
				elapsed: t0.elapsed(),
				url: url.to_string(),
				headers: resp.headers().clone(),
			}))
		})
		.await
		.map_err(|_| AppError::Other("ECH 探测超时 / ECH probe timed out".into()))?
	}
}
