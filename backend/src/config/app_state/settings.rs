//! 用户设置的读取、更新与整体落盘（`AppState` 方法，操作 `data.settings`）：
//! `save` 把当前 `AppData` 拆分序列化写入各配置文件，是所有写路径共用的持久化
//! 原语；`update_settings` 负责入参归一化、ffmpeg/auth 镜像同步、segment_merge
//! 输出目录联动与各类变更通知。
//! User-settings access, update and whole-config persistence (`AppState` methods
//! over `data.settings`): `save` serializes the current `AppData` into the split
//! config files and is the shared persistence primitive of every write path;
//! `update_settings` sanitizes its input, syncs the ffmpeg/auth mirrors, cascades
//! the segment_merge output-dir derivation and fires the change notifications.

use super::{AppState, Settings};
use crate::core::error::Result;
use std::fs;

impl AppState {
	/// 将当前 `AppData` 拆分序列化并分别写入各配置文件。
	/// Serialize the current `AppData` into split config files.
	pub fn save(&self) -> Result<()> {
		let data = self.data.read();
		let dir = &self.config_dir;
		fs::write(
			dir.join("settings.json"),
			serde_json::to_string_pretty(&data.settings)?,
		)?;
		fs::write(
			dir.join("streamers.json"),
			serde_json::to_string_pretty(&data.streamers)?,
		)?;
		fs::write(
			dir.join("mouflon_keys.json"),
			serde_json::to_string_pretty(&data.mouflon_keys)?,
		)?;
		fs::write(
			dir.join("pipeline.json"),
			serde_json::to_string_pretty(&data.pipeline)?,
		)?;
		Ok(())
	}

	/// 获取当前设置的克隆副本。
	/// Get a cloned copy of the current settings.
	pub fn get_settings(&self) -> Settings {
		self.data.read().settings.clone()
	}

	/// 更新设置并保存到磁盘，同时确保新输出目录存在。
	/// 若 poll_interval_secs 发生变化，通知监控器立即以新间隔重新计时。
	/// 若 mouflon_sync_url 或 mouflon_sync_token 发生变化，通知同步调度器立即触发一次同步。
	///
	/// Update settings and save to disk, also ensuring the new output directory exists.
	/// If poll_interval_secs changed, notify the monitor to restart its timer with the new interval.
	/// If mouflon_sync_url or mouflon_sync_token changed, notify the sync scheduler to trigger immediately.
	///
	/// Params：
	/// - `settings` (`Settings`)：待写入的新设置（写入前先归一化）/
	///   New settings to persist (sanitized before being written)
	pub fn update_settings(&self, mut settings: Settings) -> Result<()> {
		// 归一化入参：客户端回传的旧值（如 beta 上的 check_prerelease=false）
		// 在这里收敛为实际生效值，写盘后配置文件与行为一致，自愈
		// Sanitize the input: stale values posted by clients (e.g.
		// check_prerelease=false on beta) are converged to the effective
		// value here, so the persisted file matches actual behavior
		settings.sanitize();
		fs::create_dir_all(&settings.output_dir)?;
		let old = self.data.read().settings.clone();
		let poll_interval_changed = old.poll_interval_secs != settings.poll_interval_secs;
		let mouflon_sync_changed = old.mouflon_sync_url != settings.mouflon_sync_url
			|| old.mouflon_sync_token != settings.mouflon_sync_token;
		let pp_concurrent_changed = old.max_pp_concurrent != settings.max_pp_concurrent;
		let new_pp_concurrent = settings.max_pp_concurrent;
		let output_dir_changed = old.output_dir != settings.output_dir;
		let new_output_dir = settings.output_dir.clone();
		let old_output_dir = old.output_dir.clone();
		let new_ffmpeg_preference = settings.ffmpeg_preference;
		let new_setup_done = settings.setup_done;
		self.data.write().settings = settings;
		// 同步 FFmpeg 位置首选项镜像——下一次 ffmpeg 调用即用新选择
		// Sync the FFmpeg preference mirror — the next ffmpeg call uses it
		crate::ffmpeg::set_preference(new_ffmpeg_preference);
		// 同步 setup_done 镜像——向导完成后立即恢复鉴权（以及反向重置时立即放行）
		// Sync the setup_done mirror — auth resumes as soon as the wizard
		// completes (and releases immediately when it is reset)
		crate::server::auth::set_setup_done(new_setup_done);
		self.save()?;

		// 若分片输出目录发生变化，检查 segment_merge 节点的合并输出目录是否遵循
		// "与分片目录同级的 recordings 子目录"的默认关系；若是则联动更新，
		// 若用户已手动配置为其他路径则保持不变。
		//
		// If the segment output directory changed, check whether the segment_merge
		// node's output_dir follows the default convention of "a 'recordings'
		// sibling of the segment dir"; if so, update it to match the new
		// location. If the user configured a custom path, leave it unchanged.
		if output_dir_changed {
			let old_default = std::path::PathBuf::from(&old_output_dir)
				.parent()
				.map(|p| p.join("recordings"));
			let mut pipeline = self.data.read().pipeline.clone();
			let mut pipeline_changed = false;
			for node in &mut pipeline.nodes {
				if node.module_id != crate::postprocess::pipeline::SEGMENT_MERGE_MODULE_ID {
					continue;
				}
				let current_ts_out = node
					.params
					.get("output_dir")
					.and_then(|v| v.as_str())
					.map(|s| std::path::PathBuf::from(s.trim()));
				// 仅当当前值等于旧的默认推导路径时才联动更新
				// Only update when the current value equals the old default-derived path
				if let (Some(old_def), Some(current)) = (&old_default, &current_ts_out)
					&& current == old_def
				{
					let new_default = std::path::PathBuf::from(&new_output_dir)
						.parent()
						.map(|p| p.join("recordings"))
						.unwrap_or_else(|| std::path::PathBuf::from(&new_output_dir));
					node.params.insert(
						"output_dir".to_string(),
						serde_json::json!(new_default.to_string_lossy()),
					);
					pipeline_changed = true;
					tracing::info!(
						"{}",
						crate::tl!(
							"scheduler.mergeOutputDirSynced",
							old = old_def.display(),
							new = new_default.display()
						)
					);
				}
			}
			if pipeline_changed {
				self.data.write().pipeline = pipeline;
				self.save()?;
			}
		}

		if poll_interval_changed && let Some(tx) = self.poll_interval_notify_tx.read().as_ref() {
			let _ = tx.try_send(());
		}
		if mouflon_sync_changed && let Some(tx) = self.mouflon_sync_notify_tx.read().as_ref() {
			let _ = tx.try_send(());
		}
		if pp_concurrent_changed {
			self.pp_queue.set_concurrency(new_pp_concurrent);
		}
		Ok(())
	}
}
