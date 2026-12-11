//! Stripchat 前端 API 请求通道与各端点（cam、user-ids、浏览列表）。
//! Stripchat frontend API plumbing and endpoints (cam, user-ids, browse list).
//!
//! 子模块划分 / Submodule layout:
//! - `api::cam`：v2/models/{model_id}/cam 端点族（秀类型详情、离线预览图、改名反查）/
//!   the cam endpoint family (group-show detail, offline preview, rename lookup)
//! - `api::users`：user-ids 端点与用户名存在性校验 / the user-ids endpoint and
//!   username-existence validation
//! - `api::browse`：官方分类浏览列表端点 / the official category browse-list endpoint
//! - `api::probe`：服务状态页 API 探测腿 / status-page API probe legs
//!
//! 本文件保留各端点共用的请求通道：ECH/直连客户端选择、ECH 结果反馈与
//! 带重试的 `api_get`，以及 broadcasts 响应的统一解析。
//! This file keeps the request channel shared by all endpoints: ECH/direct
//! client selection, ECH result feedback, the retrying `api_get`, and the
//! uniform broadcast-response parsing.

mod browse;
mod cam;
mod probe;
mod users;

use super::net::https_host;
use super::{BROADCAST_GONE_DESCRIPTIONS, StripchatApi, is_api_error_body};
use crate::core::error::{AppError, Result};

impl StripchatApi {
	/// 返回访问该 URL 应使用的 API 客户端：ECH 开启且该主机持有探活通过
	/// 的通道时走 ECH 腿，否则走直连基线（两腿同为 wreq+Chrome 指纹）。
	/// The API client to use for this URL: the ECH leg when ECH is enabled
	/// and the host holds a probe-passed channel; otherwise the direct
	/// baseline (both legs are wreq + Chrome fingerprint).
	async fn api_client_for(&self, url: &str) -> wreq::Client {
		match (&self.api_ech, https_host(url)) {
			(Some(ech), Some(host)) => ech
				.ech_client_for(&host)
				.await
				.unwrap_or_else(|| self.api_client.clone()),
			_ => self.api_client.clone(),
		}
	}

	/// 将一次经 ECH 通道的请求结果反馈给 ECH 缓存：
	/// - 响应 5xx（CF 边缘→源站失败，如 530 zone-miss）→ 该主机降级回退普通连接
	/// - 连接层错误（TLS 失败、ECH 密钥轮换被拒等）→ 驱逐条目以便下次重建
	///
	/// 仅当该主机确实持有 ECH 客户端时才动作；`ech` 为 None（ECH 关闭）或
	/// 普通客户端路径的异常不触发任何状态变化。
	///
	/// Feeds a request result on the ECH path back into the ECH cache:
	/// - a 5xx response (CF edge→origin failure, e.g. 530 zone-miss) demotes
	///   the host to the plain client
	/// - connect-level errors (TLS failure, ECH key-rotation rejection) evict
	///   the entry so the next lookup rebuilds it
	///
	/// No-ops unless the host actually holds an ECH client; `ech` None (ECH
	/// disabled) or plain-client anomalies change nothing.
	///
	/// 返回 true = 这是一次「ECH 通道上的 403」且条目已被驱逐（调用方
	/// 可换条新连接重掷边缘抽签重试）。
	/// Returns true = this was a "403 over ECH" and the entry was evicted
	/// (the caller may retry on a fresh connection for a new edge lottery).
	async fn note_ech_result(
		ech: &Option<crate::ech::EchClients>,
		url: &str,
		result: &std::result::Result<wreq::Response, wreq::Error>,
	) -> bool {
		let (Some(ech), Some(host)) = (ech, https_host(url)) else {
			return false;
		};
		match result {
			Ok(resp) if resp.status().is_server_error() => {
				ech.note_server_error(&host).await;
				false
			}
			Ok(resp) if resp.status() == wreq::StatusCode::FORBIDDEN => {
				// 403 = CF WAF 拦截：若该主机持有 ECH 客户端，说明 ECH 也
				// 被拦——驱逐并报告，供调用方换新连接重试 / 403 = CF WAF
				// block: if the host holds an ECH client the block happened
				// over ECH — evict and report so the caller can retry on a
				// fresh connection
				ech.note_forbidden(&host).await
			}
			Err(e) if e.is_connect() => {
				ech.evict(&host).await;
				false
			}
			_ => false,
		}
	}

	/// 发送一个经 API 客户端的 GET 请求（统一附带 `Priority` / `Referer`
	/// 头，`path` 即 Referer 所用的 API 路径）：
	/// - 5xx / 连接错误走 ECH 结果反馈（负缓存降级 / 驱逐重建）
	/// - 403 且该主机持有 ECH 客户端：连接落上了被标记的 CF 边缘——反馈
	///   会驱逐条目，随后换新连接重掷边缘抽签**重试一次**（普通路径的 403
	///   不重试——换不换连接都一样会被拦）
	///
	/// Sends a GET through the API client (`Priority` / `Referer` attached
	/// uniformly; `path` is the API path used as Referer):
	/// - 5xx / connect errors feed the ECH cache (negative-cache demotion /
	///   eviction for rebuild)
	/// - on 403 while the host holds an ECH client: the conn landed on a
	///   flagged CF edge — the feedback evicts the entry, then the request
	///   is **retried once** on a fresh connection (a new edge lottery;
	///   plain-path 403s don't retry — a new conn changes nothing)
	pub(super) async fn api_get(&self, url: &str, path: &str) -> Result<wreq::Response> {
		let referer = self.referer_for_path(path);
		for attempt in 0..2 {
			let result = self
				.api_client_for(url)
				.await
				.get(url)
				.header("Priority", "u=0, i")
				.header("Referer", &referer)
				.send()
				.await;
			let evicted_on_403 = Self::note_ech_result(&self.api_ech, url, &result).await;
			if !(attempt == 0 && evicted_on_403) {
				return result.map_err(AppError::from);
			}
		}
		unreachable!("两轮内必然返回 / returns within two rounds")
	}

	/// 解析 v1/broadcasts/{username} 响应，统一处理"用户不存在"判定。
	///
	/// 主播不存在时，Stripchat 固定返回：
	///   `{"title":"An error occurred","description":"Entity \"Model\" not found"}`
	/// 主播账号已被删除时返回：
	///   `{"title":"An error occurred","description":"model already deleted"}`
	/// 两者同样视为 `UserNotFound`；其他任何非 2xx（包括 404、429、5xx 等）
	/// 均视为网络/API 错误，不会被误判为"用户不存在"。
	///
	/// Parse the v1/broadcasts/{username} response, uniformly handling "user not
	/// found" detection.
	///
	/// When a streamer does not exist, Stripchat always returns exactly:
	///   `{"title":"An error occurred","description":"Entity \"Model\" not found"}`
	/// When the streamer's account has been deleted, it returns:
	///   `{"title":"An error occurred","description":"model already deleted"}`
	/// Both map to `UserNotFound`; any other non-2xx response (404, 429, 5xx, etc.)
	/// is treated as a network/API error and is NOT misclassified as "user not found".
	pub(super) async fn parse_broadcast_response(
		resp: wreq::Response,
		username: &str,
	) -> Result<serde_json::Value> {
		let status = resp.status();
		let bytes = resp.bytes().await?;

		// 先检查 HTTP 状态：非 2xx 时，仅精确匹配已知的"用户不存在"body，
		// 否则一律视为网络/API 错误。
		// Check HTTP status first: for non-2xx, only the exact known "user not
		// found" body maps to UserNotFound; everything else is a network/API error.
		if !status.is_success() {
			// 精确匹配已知的"用户不存在/已删除"响应形状
			// Exact match for the known "user not found / deleted" response shapes
			if is_api_error_body(&bytes, BROADCAST_GONE_DESCRIPTIONS) {
				return Err(AppError::UserNotFound(format!(
					"Model {} not found",
					username
				)));
			}
			return Err(AppError::Other(format!(
				"API return {} ({})",
				status.as_u16(),
				username
			)));
		}

		// 2xx：正常解析 JSON
		// 2xx: parse JSON normally
		let json: serde_json::Value = match serde_json::from_slice(&bytes) {
			Ok(v) => v,
			Err(_) => {
				return Err(AppError::Other(format!(
					"API return {} ({})",
					status.as_u16(),
					username
				)));
			}
		};

		Ok(json)
	}
}
