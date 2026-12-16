//! 探测收集子模块：并行调度全部探测（SC API、CDN 各域、SC 浏览页、GitHub），
//! 按软时限收集结果并排序——axum handler 与桌面 Tauri 命令共用的探测主体。
//! Probe-collection submodule: schedules all probes in parallel (the SC API, every
//! CDN domain, the SC browse page, GitHub), collects results under a soft deadline
//! and sorts them — the probe body shared by the axum handler and the desktop
//! Tauri command.

use super::ServiceStatusResp;
use super::model::{ItemSpec, LegStat, StatusItem};
use super::probe::{ech_leg, github_client, probe_get, short_err, to_item};
use super::targets::{
	GITHUB_API_URL, GITHUB_WEB_URL, SC_API_URL, SC_BROWSE_URL, cdn_targets, host_of,
};
use crate::config::app_state::AppState;
use crate::platform::stripchat::StripchatApi;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// 探测主体（axum handler 与桌面 Tauri 命令共用）：并行探测全部后端依赖
/// 并返回条目清单。`skip_mirrored` 时跳过走镜像的条目（前端首轮全量
/// 探测后改走此参，镜像条目不重复探测以省流量）。
///
/// Probe body shared by the axum handler and the desktop Tauri command:
/// probes every backend dependency in parallel and returns the item list.
/// `skip_mirrored` skips mirror-routed items (the frontend switches to it
/// after the first full round — mirrored entries need only a single probe,
/// saving traffic).
///
/// Params：
/// - `app_state` (`&Arc<AppState>`)：应用共享状态（读取设置并据此构建探测客户端）/
///   Shared application state (settings are read from it to build the probe clients)
/// - `skip_mirrored` (`bool`)：跳过走镜像的一次性条目 /
///   Skip the one-shot mirror-routed items
pub async fn collect_service_status(
	app_state: &Arc<AppState>,
	skip_mirrored: bool,
) -> ServiceStatusResp {
	let settings = app_state.get_settings();
	let t0 = Instant::now();
	let mut set = tokio::task::JoinSet::new();
	let mut order: u16 = 0;
	let mut next_order = || {
		order += 1;
		order
	};

	// 镜像是否生效（非空才算）/ whether a mirror is in effect (non-empty)
	let sc_mirror_set = settings
		.sc_mirror_url
		.as_deref()
		.map(|m| !m.is_empty())
		.unwrap_or(false);
	let browse_mirror_set = settings
		.sc_browse_mirror_url
		.as_deref()
		.map(|m| !m.is_empty())
		.unwrap_or(false);

	// SC API + CDN 普通腿 + CDN ECH 共用一个生产实例（api/cdn 代理与 ECH 开关
	// 均按设置生效，探到的就是录制真实走的通道）/ One StripchatApi covers
	// the SC API, plain-CDN and CDN-ECH probes — its channels already carry
	// the configured proxies and ECH flag, so probes measure the very paths
	// recording uses
	match StripchatApi::new_api_only(
		settings.api_proxy_url.as_deref(),
		settings.cdn_proxy_url.as_deref(),
		settings.sc_mirror_url.as_deref(),
		Some(settings.sc_mirror_scheme.as_str()),
		settings.ech_enabled,
	) {
		Ok(api) => {
			let api = std::sync::Arc::new(api);
			// 镜像改写生效的条目只测一次（skip_mirrored 轮里整项缺席，
			// 前端保留首轮结果冻结展示）/ mirror-routed items are one-shot:
			// absent from skip_mirrored rounds — the frontend keeps the
			// first-round result frozen on screen
			if !(skip_mirrored && sc_mirror_set) {
				let ord = next_order();
				let ech_enabled = settings.ech_enabled;
				set.spawn({
					let api = api.clone();
					async move {
						// 普通腿与 ECH 腿并行探测（对齐分片下载双腿竞速）/
						// plain + ECH legs probed in parallel (matching
						// the segment download's dual-leg race)
						let (ch, ech) = tokio::join!(
							api.probe_api_direct(SC_API_URL),
							api.probe_api_ech(SC_API_URL),
						);
						to_item(
							ItemSpec {
								id: "scApi",
								group: "backend",
								role: None,
								url_hint: SC_API_URL,
								provider: "cloudflare",
								once: sc_mirror_set,
							},
							ord,
							ch,
							ech_leg(ech, ech_enabled),
						)
					}
				});
			}
			// CDN 域（逐域单独度量，不经 cdn_get 竞速；每域的普通腿与
			// ECH 腿并行探测）/ CDN domains (each measured alone — no
			// cdn_get race; each domain's plain + ECH legs probe in
			// parallel)
			for tgt in cdn_targets() {
				let ord = next_order();
				let api = api.clone();
				let ech_enabled = settings.ech_enabled;
				set.spawn(async move {
					let url = format!("https://{}/", tgt.host);
					let (ch, ech) =
						tokio::join!(api.probe_cdn_direct(&url), api.probe_cdn_ech(&url),);
					to_item(
						ItemSpec {
							id: tgt.id,
							group: "cdn",
							role: Some(tgt.role),
							url_hint: &url,
							provider: "",
							once: false,
						},
						ord,
						ch,
						ech_leg(ech, ech_enabled),
					)
				});
			}
		}
		Err(e) => {
			// 客户端构建失败（多为代理串非法）：SC API 与 CDN 组各放一条错误
			// 条目，页面仍能看到其余目标 / Client build failure (usually a
			// malformed proxy string): one error item each for the SC API and
			// the CDN group, other targets still show
			let detail = short_err(&e);
			set.spawn(async move {
				StatusItem {
					id: "scApi",
					group: "backend",
					role: None,
					url: SC_API_URL.to_string(),
					host: host_of(SC_API_URL),
					provider: "cloudflare",
					direct: LegStat {
						ok: false,
						latency_ms: None,
						detail: detail.clone(),
					},
					ech: None,
					once: sc_mirror_set,
					order: 1,
				}
			});
		}
	}

	// SC 浏览页：独立代理/镜像设置（sc_browse_*）/ SC browse page: dedicated
	// proxy/mirror settings (sc_browse_*)
	if !(skip_mirrored && browse_mirror_set) {
		match StripchatApi::new_for_browse(&settings) {
			Ok(api) => {
				let ord = next_order();
				let ech_enabled = settings.ech_enabled;
				set.spawn(async move {
					let (ch, ech) = tokio::join!(
						api.probe_api_direct(SC_BROWSE_URL),
						api.probe_api_ech(SC_BROWSE_URL),
					);
					to_item(
						ItemSpec {
							id: "scBrowse",
							group: "backend",
							role: None,
							url_hint: SC_BROWSE_URL,
							provider: "cloudflare",
							once: browse_mirror_set,
						},
						ord,
						ch,
						ech_leg(ech, ech_enabled),
					)
				});
			}
			Err(e) => {
				let detail = short_err(&e);
				let ord = next_order();
				set.spawn(async move {
					StatusItem {
						id: "scBrowse",
						group: "backend",
						role: None,
						url: SC_BROWSE_URL.to_string(),
						host: host_of(SC_BROWSE_URL),
						provider: "cloudflare",
						direct: LegStat {
							ok: false,
							latency_ms: None,
							detail,
						},
						ech: None,
						once: browse_mirror_set,
						order: ord,
					}
				});
			}
		}
	}

	// GitHub（与更新检查同一代理解析：community_proxy_url，空则直连）/
	// GitHub (same proxy resolution as the update check: community_proxy_url, direct when empty)
	let gh = github_client(
		crate::update::resolve_github_proxy(settings.community_proxy_url.as_deref()).as_deref(),
	);
	for (id, url, ord) in [
		("githubApi", GITHUB_API_URL, next_order()),
		("githubWeb", GITHUB_WEB_URL, next_order()),
	] {
		let gh = gh.clone();
		set.spawn(async move {
			to_item(
				ItemSpec {
					id,
					group: "backend",
					role: None,
					url_hint: url,
					provider: "github",
					once: false,
				},
				ord,
				probe_get(&gh, url).await,
				(None, None),
			)
		});
	}

	// 收集软时限：超时仍在探测的条目本轮缺席——JoinSet drop 会 abort 余下
	// 探测任务，但条目内部派生的 ECH 解析任务不随调用方取消、继续在后台
	// 把通道缓存写热，下一轮照常返回 / Soft collection deadline: items
	// still probing past it are absent this round — dropping the JoinSet
	// aborts the remaining probe tasks, but the detached ECH-resolve tasks
	// inside survive and keep warming the channel cache in the background,
	// so those items land on the next round
	let mut items = Vec::new();
	let deadline = tokio::time::sleep(Duration::from_secs(12));
	tokio::pin!(deadline);
	loop {
		tokio::select! {
			joined = set.join_next() => {
				match joined {
					Some(Ok(item)) => items.push(item),
					Some(_) => {}
					None => break,
				}
			}
			() = &mut deadline => break,
		}
	}
	items.sort_by_key(|i| i.order);
	ServiceStatusResp {
		elapsed_ms: t0.elapsed().as_millis() as u64,
		items,
	}
}
