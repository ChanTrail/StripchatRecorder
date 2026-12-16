//! GitHub Release 查询与响应类型。
//! GitHub release queries and response types.
//!
//! `check_prerelease = true` 时改用 `/releases?per_page=10` 取最新的一条（含 prerelease）；
//! `check_prerelease = false` 时使用 `/releases/latest`（仅正式版）。
//! With `check_prerelease = true` the query uses `/releases?per_page=10` and takes
//! the newest entry (pre-releases included); `false` uses `/releases/latest`
//! (stable only).

use serde::Serialize;

use super::{APP_VERSION, OWNER, REPO, platform::current_platform};

/// Release asset 的匹配方式：不同分发形态（服务端 zip / 桌面便携版 zip）
/// 在同一个 Release 里共存，按各自的前后缀规则挑选下载目标。
/// How release assets are matched: multiple distribution shapes (server zip /
/// desktop portable zip) coexist in one release, each picked by its own
/// prefix/suffix rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssetKind {
	/// 服务端 zip：`StripchatRecorder-server-{platform}[-{version}].zip` /
	/// Server zip asset
	Server,
	/// 桌面便携版 zip：`StripchatRecorder-desktop-{platform}-{version}-portable.zip` /
	/// Desktop portable zip asset
	DesktopPortable,
}

impl AssetKind {
	/// 判断 asset 文件名是否属于本分发形态。
	/// `platform` 取自 [`current_platform`]（如 `windows-x86_64`）。
	///
	/// Whether an asset file name belongs to this distribution shape.
	/// `platform` comes from [`current_platform`] (e.g. `windows-x86_64`).
	///
	/// Params：
	/// - `asset_name` (`&str`)：Release 中的 asset 文件名 / Asset file name in the release
	/// - `platform` (`&str`)：编译目标平台字符串 / Compile-target platform string
	fn matches(&self, asset_name: &str, platform: &str) -> bool {
		match self {
			// 服务端：前缀 + `.zip` 后缀；注意便携版 zip 也以 .zip 结尾，
			// 但前缀 server-/desktop- 不同，互不误匹配
			// Server: prefix + `.zip` suffix; portable zips also end in .zip
			// but the server-/desktop- prefixes keep them disjoint
			AssetKind::Server => {
				asset_name.starts_with(&format!("StripchatRecorder-server-{}", platform))
					&& asset_name.ends_with(".zip")
			}
			// 桌面便携版：前缀 + `-portable.zip` 后缀，与同前缀的 NSIS
			// 安装包 `.exe` 及模块包 `modules-{platform}.zip` 区分开
			// Desktop portable: prefix + `-portable.zip` suffix, distinct from
			// the same-prefix NSIS installer `.exe` and `modules-{platform}.zip`
			AssetKind::DesktopPortable => {
				asset_name.starts_with(&format!("StripchatRecorder-desktop-{}", platform))
					&& asset_name.ends_with("-portable.zip")
			}
		}
	}
}

/// GitHub Release 信息（仅包含前端需要的字段）
/// GitHub release info (only the fields the frontend needs)
#[derive(Debug, Serialize)]
pub struct ReleaseInfo {
	pub latest_version: String,
	pub release_url: String,
	pub release_notes: String,
	pub published_at: String,
	pub download_url: Option<String>,
	pub download_size: Option<u64>,
}

/// GET /api/update/info 的完整响应结构
/// Full response shape of GET /api/update/info
#[derive(Debug, Serialize)]
pub struct UpdateInfo {
	pub current_version: String,
	pub platform: String,
	pub is_docker: bool,
	/// 当前运行的是预发布版本（版本号含 `-beta`，如 `0.4.0-beta`）。
	/// Whether the currently running build is a pre-release (version string contains `-beta`).
	pub is_beta: bool,
	pub release: Option<ReleaseInfo>,
	pub asset_names: Vec<String>,
}

/// 解析 GitHub 访问通道（更新检查/下载、连通性探测）应使用的代理。
/// Resolve which proxy the GitHub access channel (update check/download,
/// connectivity probes) should use.
///
/// 就是 `community_proxy_url`：其语义即「GitHub 访问代理」（社区模块下载与
/// 应用更新同为 GitHub 网络诉求）。为空时**直连，不回退** `api_proxy_url`——
/// 那是 Stripchat API 的专用代理，与 GitHub 无关。空字符串按未设置处理。
/// Simply `community_proxy_url`: its semantics are "the GitHub access proxy"
/// (community module downloads and app updates share the same network
/// requirement). When empty, connect **directly — no fallback** to
/// `api_proxy_url`, which is Stripchat-API-specific and unrelated to GitHub.
/// Empty strings count as unset.
///
/// Params：
/// - `community_proxy_url` (`Option<&str>`)：社区模块代理 / Community module proxy
///
/// Returns：生效的代理地址（未设置时为 None = 直连）/
/// The effective proxy (None when unset = direct connection)
pub fn resolve_github_proxy(community_proxy_url: Option<&str>) -> Option<String> {
	community_proxy_url
		.map(str::trim)
		.filter(|v| !v.is_empty())
		.map(str::to_string)
}

/// 向 GitHub API 查询最新 Release，使用可选的代理地址。
///
/// `asset_kind` 决定 `download_url`/`download_size` 匹配哪种分发形态的 asset
/// （服务端 zip 或桌面便携版 zip），与平台字符串共同组成匹配规则。
///
/// Query the GitHub API for the latest release, optionally through a proxy.
///
/// `asset_kind` selects which distribution shape `download_url`/`download_size`
/// are matched against (server zip or desktop portable zip), combined with the
/// platform string.
///
/// Params：
/// - `proxy_url` (`Option<&str>`)：可选代理地址 / Optional proxy URL
/// - `check_prerelease` (`bool`)：是否包含预发布版 / Whether to include pre-releases
/// - `asset_kind` (`AssetKind`)：下载 asset 的分发形态 / Distribution shape of the download asset
pub async fn fetch_latest_release(
	proxy_url: Option<&str>,
	check_prerelease: bool,
	asset_kind: AssetKind,
	mirror_url: Option<&str>,
) -> crate::core::error::Result<ReleaseInfo> {
	let (info, _) =
		fetch_latest_release_with_assets(proxy_url, check_prerelease, asset_kind, mirror_url)
			.await?;
	Ok(info)
}

/// 向 GitHub API 查询最新 Release，同时返回所有 asset 名称列表（用于调试）。
///
/// `check_prerelease = true` 时改用 `/releases?per_page=10` 取最新的一条（含 prerelease）；
/// `check_prerelease = false` 时使用 `/releases/latest`（仅正式版）。
/// `asset_kind` 决定 `download_url`/`download_size` 匹配哪种分发形态的 asset。
///
/// Query the GitHub API for the latest release, also returning every asset name
/// (for debugging). When `check_prerelease = true`, uses `/releases?per_page=10`
/// to get the most recent release including pre-releases; when `false`, uses
/// `/releases/latest` (stable only). `asset_kind` selects which distribution
/// shape `download_url`/`download_size` are matched against.
///
/// Params：
/// - `proxy_url` (`Option<&str>`)：可选代理地址 / Optional proxy URL
/// - `check_prerelease` (`bool`)：是否包含预发布版 / Whether to include pre-releases
/// - `asset_kind` (`AssetKind`)：下载 asset 的分发形态 / Distribution shape of the download asset
pub async fn fetch_latest_release_with_assets(
	proxy_url: Option<&str>,
	check_prerelease: bool,
	asset_kind: AssetKind,
	mirror_url: Option<&str>,
) -> crate::core::error::Result<(ReleaseInfo, Vec<String>)> {
	let api_url = if check_prerelease {
		format!(
			"https://api.github.com/repos/{}/{}/releases?per_page=10",
			OWNER, REPO
		)
	} else {
		format!(
			"https://api.github.com/repos/{}/{}/releases/latest",
			OWNER, REPO
		)
	};

	let mut builder = reqwest::Client::builder()
		.user_agent(format!("StripchatRecorder/{}", APP_VERSION))
		.timeout(std::time::Duration::from_secs(15));

	if let Some(proxy) = proxy_url.filter(|s| !s.is_empty()) {
		let p = reqwest::Proxy::all(proxy)
			.map_err(|e| crate::core::error::AppError::Other(format!("代理配置错误: {}", e)))?;
		builder = builder.proxy(p);
	}

	let client = builder.build().map_err(|e| {
		crate::core::error::AppError::Other(format!("HTTP 客户端初始化失败: {}", e))
	})?;

	let resp = client
		.get(&api_url)
		.header("Accept", "application/vnd.github+json")
		.send()
		.await
		.map_err(|e| crate::core::error::AppError::Other(format!("GitHub API 请求失败: {}", e)))?;

	if !resp.status().is_success() {
		return Err(crate::core::error::AppError::Other(format!(
			"GitHub API 返回 {}",
			resp.status()
		)));
	}

	let json: serde_json::Value = resp
		.json()
		.await
		.map_err(|e| crate::core::error::AppError::Other(format!("解析响应失败: {}", e)))?;

	// check_prerelease 模式下返回数组，取第一个（GitHub 按发布时间倒序，第一个即最新）；
	// 否则直接使用对象（/releases/latest 返回单个对象）。
	//
	// In check_prerelease mode the response is an array; take the first element
	// (GitHub returns releases in reverse chronological order).
	let release_obj = if check_prerelease {
		match json.as_array().and_then(|arr| arr.first()) {
			Some(obj) => obj.clone(),
			None => {
				return Err(crate::core::error::AppError::Other(
					"GitHub API 未返回任何 Release".to_string(),
				));
			}
		}
	} else {
		json
	};

	let latest_version = release_obj["tag_name"]
		.as_str()
		.unwrap_or("")
		.trim_start_matches('v')
		.to_string();
	let release_url = release_obj["html_url"].as_str().unwrap_or("").to_string();
	let release_notes = release_obj["body"].as_str().unwrap_or("").to_string();
	let published_at = release_obj["published_at"]
		.as_str()
		.unwrap_or("")
		.to_string();

	// asset 命名规则按分发形态区分（见 AssetKind）：服务端
	// `StripchatRecorder-server-{platform}[-{version}].zip`，桌面便携版
	// `StripchatRecorder-desktop-{platform}-{version}-portable.zip`。
	// 用前缀+后缀匹配，兼容带版本号和不带版本号两种命名。
	// Asset naming depends on the distribution shape (see AssetKind): server
	// `StripchatRecorder-server-{platform}[-{version}].zip`, desktop portable
	// `StripchatRecorder-desktop-{platform}-{version}-portable.zip`.
	// Matched by prefix + suffix to tolerate both versioned and unversioned names.
	let platform = current_platform();

	let asset_names: Vec<String> = release_obj["assets"]
		.as_array()
		.map(|assets| {
			assets
				.iter()
				.filter_map(|a| a["name"].as_str().map(|s| s.to_string()))
				.collect()
		})
		.unwrap_or_default();

	let (download_url, download_size) = release_obj["assets"]
		.as_array()
		.and_then(|assets| {
			assets.iter().find(|a| {
				a["name"]
					.as_str()
					.map(|n| asset_kind.matches(n, platform))
					.unwrap_or(false)
			})
		})
		.map(|a| {
			// 镜像站加速：github.com 资产 URL 加镜像前缀（与 FFmpeg/社区模块
			// 同一语义）；空镜像原样直连。镜像站不支持 Range 时下载引擎
			// 自动退化单流，无需在此干预 /
			// Mirror acceleration: prepend the mirror prefix to github.com
			// asset URLs (same semantics as FFmpeg/community modules); empty
			// mirror means direct. When a mirror lacks Range support the
			// download engine degrades to single-stream on its own
			let url = crate::postprocess::community::apply_mirror(
				a["browser_download_url"].as_str().unwrap_or(""),
				mirror_url,
			);
			let size = a["size"].as_u64();
			(Some(url), size)
		})
		.unwrap_or((None, None));

	Ok((
		ReleaseInfo {
			latest_version,
			release_url,
			release_notes,
			published_at,
			download_url,
			download_size,
		},
		asset_names,
	))
}
