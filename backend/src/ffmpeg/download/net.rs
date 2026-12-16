//! FFmpeg 下载网络层 / FFmpeg Download Networking
//!
//! 大文件压缩包与校验文件的下载本体已全部迁至 `stripchat-dl` 共享引擎
//! （多线程分块 + 跨次断点续传 + sha256 内建校验，与 updater 同一实现）；
//! 本模块只剩代理通道解析。
//! The archive and checksum downloads themselves have all moved to the
//! shared `stripchat-dl` engine (multi-threaded chunking + cross-attempt
//! resume + built-in sha256 verification — the same implementation as the
//! updater); only the proxy-channel resolution remains here.

use crate::config::app_state::Settings;

/// 下载使用的代理：仅社区模块代理（非空时生效）。API 代理、系统/环境变量
/// 代理均不适用于 FFmpeg 下载（与镜像配合，下载通道统一走社区配置）。
/// Proxy for downloads: the community-module proxy only (when non-empty).
/// The API proxy and system/env proxies do not apply to FFmpeg downloads
/// (paired with the mirror, the download channel uniformly follows the
/// community configuration).
pub(super) fn download_proxy(settings: &Settings) -> Option<String> {
	settings
		.community_proxy_url
		.clone()
		.filter(|s| !s.is_empty())
}
