//! CDN 请求：直取 → 多 TLD 形态感知竞速（每候选各带一条 ECH 腿），
//! 维护节点首选 TLD 记录，供播放列表与分片下载共用。
//! CDN fetching: direct try → grammar-aware multi-TLD race (one ECH leg
//! per candidate), tracking the per-node preferred TLD; shared by playlist
//! and segment downloads.
//!
//! 子模块划分 / Submodule layout:
//! - `cdn::race`：`cdn_get` 直取 + 竞速核心与胜负判定 / the `cdn_get` direct-try
//!   plus racing core and its verdict logic
//! - `cdn::grammar`：media-hls 系 URL 的形态解析与 TLD 改写 / grammar parsing and
//!   TLD rewriting of media-hls-family URLs
//! - `cdn::probe`：服务状态页 CDN 探测腿 / status-page CDN probe legs
//!
//! 本文件保留对外的播放列表/分片下载入口（`cdn_get` 的薄封装）。
//! This file keeps the public playlist/segment download entry points
//! (thin wrappers over `cdn_get`).

mod grammar;
mod probe;
mod race;

use super::StripchatApi;
use crate::core::error::Result;

impl StripchatApi {
	/// 下载 HLS 播放列表文本内容。
	/// Download the HLS playlist text content.
	pub async fn fetch_playlist(&self, playlist_url: &str) -> Result<String> {
		let resp = self.cdn_get(playlist_url).await?;
		Ok(resp.text().await?)
	}

	/// 下载单个 HLS 分片的字节数据。
	/// Download the byte data of a single HLS segment.
	pub async fn download_segment(&self, url: &str) -> Result<Vec<u8>> {
		let resp = self.cdn_get(url).await?;
		Ok(resp.bytes().await?.to_vec())
	}
}
