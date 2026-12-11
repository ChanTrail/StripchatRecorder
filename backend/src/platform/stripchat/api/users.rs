//! user-ids 端点子模块：按用户名查询主播内部 ID，服务于添加主播时的
//! 用户名校验（成功时顺带返回 model_id 供持久化，供日后改名反查）。
//! The user-ids endpoint submodule: looks up a streamer's internal ID by
//! username, serving the username validation on add (the model_id comes
//! back on success for persistence, enabling future rename lookups).

use super::super::{StripchatApi, is_api_error_body};
use crate::core::error::{AppError, Result};

impl StripchatApi {
	/// 通过 `/api/front/users/user-ids/{username}` 获取主播的内部 ID。
	///
	/// 专用于添加主播时的用户名校验，返回值直接是数字 ID，
	/// 避免从嵌套 JSON 中查找 `modelId` 字段。
	///
	/// 主播不存在时 Stripchat 返回（username 为数字时形如 `User 259975465 not found`）：
	///   `{"title":"An error occurred","description":"User {username} not found"}`
	/// 仅该响应映射为 `UserNotFound`（description 中的用户名不区分大小写比较）；
	/// 其他非 2xx 均视为网络/API 错误。
	///
	/// Fetch a streamer's internal ID via `/api/front/users/user-ids/{username}`.
	///
	/// Intended for username validation on add; the response is a plain `{"id": N}`
	/// with no nesting, so there's no need to dig for a `modelId` field.
	///
	/// Stripchat returns the following when the streamer does not exist
	/// (e.g. `User 259975465 not found` for a numeric username):
	///   `{"title":"An error occurred","description":"User {username} not found"}`
	/// Only that precise body maps to `UserNotFound` (the username in the
	/// description is compared case-insensitively); any other non-2xx is treated
	/// as a network/API error.
	async fn fetch_model_id_by_username(&self, username: &str) -> Result<i64> {
		let path = format!("/api/front/users/user-ids/{}", username);
		let url = self.api_url(&format!("https://stripchat.com{}", path));

		let resp = self.api_get(&url, &path).await?;

		let status = resp.status();
		let bytes = resp.bytes().await?;

		if !status.is_success() {
			// 匹配"用户不存在"响应：description 为 "User {username} not found"（不区分大小写）
			// Match "user not found": description is "User {username} not found" (case-insensitive)
			let expected_desc = format!("User {} not found", username);
			if is_api_error_body(&bytes, &[expected_desc.as_str()]) {
				return Err(AppError::UserNotFound(format!(
					"User {} not found",
					username
				)));
			}
			return Err(AppError::Other(format!(
				"API return {} ({})",
				status.as_u16(),
				username
			)));
		}

		let json: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| {
			AppError::Other(format!("API return {} ({})", status.as_u16(), username))
		})?;

		json["id"].as_i64().ok_or_else(|| {
			AppError::Other(format!(
				"missing id field in user-ids response ({})",
				username
			))
		})
	}

	/// 验证主播用户名是否存在，仅发一次轻量请求，不解析直播状态。
	/// 专用于添加主播时的用户名校验，成功时返回该主播的 model_id，
	/// 供添加流程持久化，用于日后改名反查。
	///
	/// Verify whether a streamer username exists with a single lightweight request,
	/// without parsing any live status. Intended for username validation on add.
	/// On success, returns the streamer's model_id for the add flow to persist,
	/// enabling future rename lookups.
	pub async fn verify_user_exists(&self, username: &str) -> Result<i64> {
		self.fetch_model_id_by_username(username).await
	}
}
