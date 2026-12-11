//! 管理员密码的设置、清除、模式查询与校验（`AppState` 方法，操作
//! `data.settings.admin_password_hash` 与 `data.settings.admin_password_disabled`）；
//! 哈希使用 Argon2id 默认参数，PHC 格式持久化。
//! Admin-password setup, clearing, mode query and verification (`AppState` methods
//! over `data.settings.admin_password_hash` and `data.settings.admin_password_disabled`);
//! hashes use Argon2id default params and persist in PHC format.

use super::AppState;
use crate::core::error::{AppError, Result};

// ─── 管理员密码 / Admin password ──────────────────────────────────────────

impl AppState {
	/// 返回是否已设置管理员密码。
	/// Returns whether an admin password has been configured.
	pub fn has_admin_password(&self) -> bool {
		self.data.read().settings.admin_password_hash.is_some()
	}

	/// 将明文密码哈希后保存。使用 Argon2id 默认参数。
	/// 设置密码即退出无密码模式（`admin_password_disabled` 复位）。
	///
	/// Hash the given plaintext password and persist it. Uses Argon2id default
	/// params. Setting a password also exits no-password mode
	/// (`admin_password_disabled` resets to false).
	///
	/// Params：
	/// - `password` (`&str`)：待哈希保存的明文密码 / Plaintext password to hash and persist
	pub fn set_admin_password(&self, password: &str) -> Result<()> {
		use argon2::{Argon2, password_hash::PasswordHasher};
		let hash = Argon2::default()
			.hash_password(password.as_bytes())
			.map_err(|e| AppError::Other(format!("密码哈希失败: {e}")))?
			.to_string();
		let mut data = self.data.write();
		data.settings.admin_password_hash = Some(hash);
		data.settings.admin_password_disabled = false;
		drop(data);
		self.save()
	}

	/// 清除管理员密码并标记无密码模式（`admin_password_disabled = true`）——
	/// 之后鉴权中间件整体放行，前端路由直接进首页而非登录页。
	///
	/// Clear the admin password and flag no-password mode
	/// (`admin_password_disabled = true`) — the auth middleware then passes
	/// every request and the frontend router goes straight to home instead
	/// of the login page.
	pub fn clear_admin_password(&self) -> Result<()> {
		let mut data = self.data.write();
		data.settings.admin_password_hash = None;
		data.settings.admin_password_disabled = true;
		drop(data);
		self.save()
	}

	/// 返回用户是否显式选择了无密码模式。
	/// Returns whether the user explicitly opted into no-password mode.
	pub fn admin_password_disabled(&self) -> bool {
		self.data.read().settings.admin_password_disabled
	}

	/// 验证明文密码是否与存储的哈希匹配。
	/// 未设置密码时返回 false。
	///
	/// Verify a plaintext password against the stored hash.
	/// Returns false if no password has been set.
	///
	/// Params：
	/// - `password` (`&str`)：待验证的明文密码 / Plaintext password to verify
	pub fn verify_admin_password(&self, password: &str) -> bool {
		use argon2::{
			Argon2,
			password_hash::{PasswordVerifier, phc::PasswordHash},
		};
		let hash_str = match self.data.read().settings.admin_password_hash.clone() {
			Some(h) => h,
			None => return false,
		};
		let parsed = match PasswordHash::new(&hash_str) {
			Ok(p) => p,
			Err(_) => return false,
		};
		Argon2::default()
			.verify_password(password.as_bytes(), &parsed)
			.is_ok()
	}
}
