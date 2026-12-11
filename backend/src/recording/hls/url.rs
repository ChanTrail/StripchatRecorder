//! HLS URL 辅助 / HLS URL helpers
//!
//! 提供从完整播放列表 URL 推导相对路径前缀的小型工具。
//! Provides the small helper that derives the relative-path prefix from a full playlist URL.

/// 从完整 URL 中提取 URL 前缀（去掉最后一个路径段）。
/// Extract the URL prefix from a full URL (removes the last path segment).
pub fn get_url_prefix(url: &str) -> String {
	let parts: Vec<&str> = url.split('/').collect();
	if parts.len() > 1 {
		parts[..parts.len() - 1].join("/")
	} else {
		url.to_string()
	}
}
