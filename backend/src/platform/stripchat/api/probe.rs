//! 服务状态页 API 探测子模块：直连基线腿与严格 ECH 腿各一次计时 GET，
//! 供状态页逐域度量 API 链路（镜像改写与生产 `api_get` 一致）。
//! Status-page API probe submodule: one timed GET each for the direct
//! baseline leg and the strictly-ECH leg, letting the status page measure
//! the API link per domain (the mirror rewrite matches production
//! `api_get`).

use super::super::StripchatApi;
use super::super::net::https_host;
use crate::core::error::{AppError, Result};

impl StripchatApi {
	/// 服务状态页探测：经普通（非 ECH）API 客户端 GET url——镜像改写仍
	/// 生效，但不解析 ECH，与 ECH 腿并列构成非 ECH 基线（对齐分片下载里
	/// 普通腿与 ECH 腿同时竞速的形态）。
	/// Status-page probe: a single timed GET via the plain (non-ECH) API
	/// client — the mirror rewrite still applies, but ECH is not resolved,
	/// forming the non-ECH baseline next to the ECH leg (matching the
	/// segment download's plain + ECH racing legs).
	pub(crate) async fn probe_api_direct(&self, url: &str) -> Result<super::super::ProbeResult> {
		let url = self.api_url(url);
		let t0 = std::time::Instant::now();
		let resp = self
			.api_client
			.get(&url)
			.header("Referer", self.referer_base())
			.timeout(super::super::PROBE_TIMEOUT)
			.send()
			.await?;
		Ok(super::super::ProbeResult {
			status: resp.status().as_u16(),
			elapsed: t0.elapsed(),
			url,
			headers: resp.headers().clone(),
		})
	}

	/// 服务状态页探测：经 API ECH 通道 GET url——镜像改写与生产 `api_get`
	/// 一致（ECH 腿与直连腿测同一条"链接"）。整条腿绝对只走 ECH：
	/// `ech_client_for` 拿不到探活通过的通道就返回 None（记
	/// no-ech-channel 失败腿），**绝不退回普通客户端**；「解析通道 +
	/// 发请求」共享一个探测预算，超出即按「ECH 不通」的超时失败返回——
	/// 状态页把该腿记为失败点（等效超时），而不会拖垮整条目本轮缺席。
	/// Status-page probe: a timed GET via the API ECH channel — the mirror
	/// rewrite matches production `api_get` (both legs measure the same
	/// link). The leg is strictly ECH-only: `ech_client_for` yields None
	/// when no probe-passed channel exists (a no-ech-channel failure leg)
	/// and **never falls back to the plain client**; "resolve channel +
	/// request" share one probe budget — past it the leg returns a
	/// timeout-class failure (the page plots a failure point, equivalent
	/// to a timeout) instead of dragging the whole item past the
	/// collection deadline.
	pub(crate) async fn probe_api_ech(
		&self,
		url: &str,
	) -> Result<Option<super::super::ProbeResult>> {
		let url = self.api_url(url);
		let (Some(ech), Some(host)) = (&self.api_ech, https_host(&url)) else {
			return Ok(None);
		};
		tokio::time::timeout(super::super::PROBE_TIMEOUT, async {
			let Some(client) = ech.ech_client_for(&host).await else {
				return Ok(None);
			};
			let t0 = std::time::Instant::now();
			let resp = client
				.get(&url)
				.header("Referer", self.referer_base())
				.send()
				.await?;
			Ok(Some(super::super::ProbeResult {
				status: resp.status().as_u16(),
				elapsed: t0.elapsed(),
				url,
				headers: resp.headers().clone(),
			}))
		})
		.await
		.map_err(|_| AppError::Other("ECH 探测超时 / ECH probe timed out".into()))?
	}
}
