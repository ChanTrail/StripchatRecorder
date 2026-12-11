//! v2/models/{model_id}/cam 端点子模块：groupShow 秀类型详情、离线预览图
//! 获取与改名反查共用同一端点，避免重复请求逻辑。
//! The v2/models/{model_id}/cam endpoint submodule: group-show detail,
//! offline-preview fetching and rename reverse-lookup share one endpoint,
//! avoiding duplicate request logic.

use super::super::StripchatApi;

impl StripchatApi {
	/// 查询主播在 groupShow 状态时的具体秀类型，通过 v2/models/{model_id}/cam 接口获取。
	/// 返回 show.mode，以及 ticket/perMinute 子类型（仅 groupShow mode 时有值）。
	///
	/// Query the specific show type when a streamer is in groupShow status,
	/// via the v2/models/{model_id}/cam endpoint.
	/// Returns the show.mode and ticket/perMinute subtype (only present in groupShow mode).
	pub(crate) async fn get_group_show_detail(
		&self,
		username: &str,
		model_id: i64,
	) -> Option<String> {
		let json = self.fetch_cam_json(username, model_id).await?;
		let show = &json["cam"]["show"];
		if show.is_null() || !show.is_object() {
			return None;
		}
		let mode = show["mode"].as_str()?;
		if mode == "groupShow" {
			let subtype = show["details"]["groupShow"]["type"]
				.as_str()
				.unwrap_or("")
				.to_string();
			return Some(format!("groupShow:{}", subtype));
		}
		Some(mode.to_string())
	}

	/// 从 v2/models/{model_id}/cam 接口获取主播的离线预览图 URL（previewUrl），与在线状态无关。
	/// 状态轮询用它每天为每个主播刷新 `cached_preview_url`；`get_stream_info` 在
	/// `fetch_offline_preview=true` 且主播离线时也会调用。请求失败或没有该字段时返回 None。
	///
	/// Fetch the offline preview image URL (previewUrl) from the v2/models/{model_id}/cam
	/// endpoint, regardless of online status. Status polling uses it to refresh each streamer's
	/// `cached_preview_url` daily; `get_stream_info` also calls it when
	/// `fetch_offline_preview=true` and the streamer is offline. Returns None when the request
	/// fails or the field is absent.
	pub async fn get_cam_preview_url(&self, username: &str, model_id: i64) -> Option<String> {
		let json = self.fetch_cam_json(username, model_id).await?;
		json["user"]["user"]["previewUrl"]
			.as_str()
			.map(|s| s.to_string())
	}

	/// 请求 v2/models/{model_id}/cam 接口，返回解析后的 JSON。
	/// 供 get_group_show_detail 和 get_cam_preview_url 共用，避免重复请求逻辑。
	///
	/// 端点已由 Stripchat 从按用户名查询（v2/models/username/{username}/cam）改为
	/// 按内部 ID 查询（v2/models/{model_id}/cam）——`username` 参数仅用于日志和
	/// Referer 头，不再出现在请求路径中。
	///
	/// Fetch and parse the v2/models/{model_id}/cam endpoint JSON.
	/// Shared by get_group_show_detail and get_cam_preview_url to avoid duplicate request logic.
	///
	/// Stripchat changed this endpoint from username-based lookup
	/// (v2/models/username/{username}/cam) to internal-ID-based lookup
	/// (v2/models/{model_id}/cam) — the `username` parameter is only used for logging
	/// and the Referer header, no longer appearing in the request path.
	async fn fetch_cam_json(&self, _username: &str, model_id: i64) -> Option<serde_json::Value> {
		let path = format!("/api/front/v2/models/{}/cam", model_id);
		let url = self.api_url(&format!("https://stripchat.com{}", path));
		let resp = self.api_get(&url, &path).await.ok()?;
		if !resp.status().is_success() {
			return None;
		}
		resp.json().await.ok()
	}

	/// 通过缓存的 model_id 反查主播当前的真实用户名（用于改名检测）。
	///
	/// 当 v1/broadcasts/{旧用户名} 查询不到该主播时，说明用户名可能已变更（Stripchat
	/// 允许主播随时修改显示用户名，但内部 model_id 保持不变）。用之前缓存的
	/// model_id 请求 v2/models/{model_id}/cam，若返回数据中的 `user.user.username`
	/// 与旧用户名不同，即可确认是改名而非账号被删除/封禁，返回新用户名。
	///
	/// Look up a streamer's current real username via a cached model_id (for rename
	/// detection).
	///
	/// When v1/broadcasts/{old_username} can't find the streamer, the username may have
	/// changed (Stripchat lets streamers change their display username at any time,
	/// but the internal model_id stays fixed). Using the previously cached model_id to
	/// query v2/models/{model_id}/cam, if the returned `user.user.username` differs
	/// from the old username, this confirms a rename (rather than the account being
	/// deleted/banned) and returns the new username.
	pub async fn lookup_username_by_model_id(&self, model_id: i64) -> Option<String> {
		let url = self.api_url(&format!(
			"https://stripchat.com/api/front/v2/models/{}/cam",
			model_id
		));
		let path = format!("/api/front/v2/models/{}/cam", model_id);
		let resp = self.api_get(&url, &path).await.ok()?;
		if !resp.status().is_success() {
			return None;
		}
		let json: serde_json::Value = resp.json().await.ok()?;
		json["user"]["user"]["username"]
			.as_str()
			.map(|s| s.to_string())
	}
}
