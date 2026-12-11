//! 录制实时统计落盘子模块：分片计数/文件大小写入 meta、管理器缓存与前端事件。
//!
//! 主循环在有分片回报或滑窗缺口时调用 [`RecorderManager::flush_live_stats`]
//! 刷新实时统计（含下载速率估算与 `recording-file-update` 事件）；退出前经
//! [`RecorderManager::persist_final_stats`] 补写末轮计数，避免「分片缺失但
//! 失败数没写入」的统计漏洞。
//!
//! Live recording-stats persistence submodule: writes segment counts/file
//! size into meta, the manager cache and frontend events.
//!
//! The main loop calls [`RecorderManager::flush_live_stats`] whenever segment
//! reports or window gaps arrived (including the download-speed estimate and
//! the `recording-file-update` event); on exit it backfills the final counts
//! via [`RecorderManager::persist_final_stats`], closing the "segments
//! missing but no failed count" gap.

use super::super::RecorderManager;
use crate::core::emitter::{Emitter, EmitterExt};
use crate::recording::ffmpeg_util::dir_size_bytes;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

impl RecorderManager {
	/// 刷新实时统计：计算目录大小与下载速率，把大小/分片计数写入 meta JSON
	/// 与管理器缓存，并向前端发射 `recording-file-update` 事件。
	///
	/// Flush live stats: measure the directory size and download speed, write
	/// size/segment counts into the meta JSON and the manager cache, and emit
	/// the `recording-file-update` event to the frontend.
	///
	/// Params：
	/// - `session_dir` (`&PathBuf`)：当前会话目录 / current session directory
	/// - `segment_count` (`usize`)：已处理分片条数（含失败预标记）/
	///   handled segment count (including failed marks)
	/// - `total_downloaded` (`u64`)：累计成功下载分片数 / total downloaded segments
	/// - `total_failed` (`u64`)：累计失败分片数 / total failed segments
	/// - `last_size_snapshot` (`&mut Option<(u64, Instant)>`)：上次目录大小快照（速率估算用，随调用更新）/
	///   previous size snapshot for the speed estimate (updated in place)
	/// - `emitter` (`&Arc<dyn Emitter>`)：事件发射器 / event emitter
	pub(super) fn flush_live_stats(
		&self,
		session_dir: &PathBuf,
		segment_count: usize,
		total_downloaded: u64,
		total_failed: u64,
		last_size_snapshot: &mut Option<(u64, Instant)>,
		emitter: &Arc<dyn Emitter>,
	) {
		let size_bytes = dir_size_bytes(session_dir).unwrap_or(0);
		let now = Instant::now();
		let speed_bps = last_size_snapshot.map(|(prev_size, prev_time)| {
			let dt = now.duration_since(prev_time).as_secs_f64();
			let ds = size_bytes.saturating_sub(prev_size) as f64;
			if dt > 0.0 { ds / dt } else { 0.0 }
		});
		*last_size_snapshot = Some((size_bytes, now));

		// session_dir 路径同时用于 meta 更新和前端匹配
		// session_dir path is used for both meta update and frontend matching
		let session_dir_str = session_dir.to_string_lossy().to_string();

		// 将实时文件大小和分片统计写入 meta JSON
		// Write real-time file size and segment stats to meta JSON
		if let Some(mut meta) = crate::recording::meta::read_meta(session_dir) {
			let mut changed = false;
			if meta.size_bytes != size_bytes {
				meta.size_bytes = size_bytes;
				changed = true;
			}
			if meta.segments_downloaded != Some(total_downloaded) {
				meta.segments_downloaded = Some(total_downloaded);
				changed = true;
			}
			if meta.segments_failed != Some(total_failed) {
				meta.segments_failed = Some(total_failed);
				changed = true;
			}
			if changed {
				crate::recording::meta::write_meta(session_dir, &meta);
			}
		}

		// 更新管理器中的实时分片统计 / Update real-time segment stats in manager
		self.segment_stats
			.write()
			.insert(session_dir_str.clone(), (total_downloaded, total_failed));

		let mut payload = serde_json::json!({
			"path": session_dir_str,
			"segment_count": segment_count,
			"size_bytes": size_bytes,
			"segments_downloaded": total_downloaded,
			"segments_failed": total_failed,
		});
		if let Some(spd) = speed_bps {
			payload["speed_bps"] = serde_json::json!(spd);
		}
		emitter.emit("recording-file-update", &payload);
	}

	/// 收尾统计落盘：退出前把末轮的成功/失败计数补写进 meta JSON 与管理器
	/// 缓存（此前只有脏标记轮才触发写盘，末轮计数可能尚未持久化）。
	///
	/// Final stats flush on exit: backfills the last rounds' success/failure
	/// counts into the meta JSON and the manager cache (only dirty rounds used
	/// to trigger writes, so the final counts may not be persisted yet).
	///
	/// Params：
	/// - `session_dir` (`&Path`)：当前会话目录 / current session directory
	/// - `total_downloaded` (`u64`)：累计成功下载分片数 / total downloaded segments
	/// - `total_failed` (`u64`)：累计失败分片数 / total failed segments
	pub(super) fn persist_final_stats(
		&self,
		session_dir: &Path,
		total_downloaded: u64,
		total_failed: u64,
	) {
		let session_dir_str = session_dir.to_string_lossy().to_string();
		if let Some(mut meta) = crate::recording::meta::read_meta(session_dir) {
			let mut changed = false;
			if meta.segments_downloaded != Some(total_downloaded) {
				meta.segments_downloaded = Some(total_downloaded);
				changed = true;
			}
			if meta.segments_failed != Some(total_failed) {
				meta.segments_failed = Some(total_failed);
				changed = true;
			}
			if changed {
				crate::recording::meta::write_meta(session_dir, &meta);
			}
		}
		self.segment_stats
			.write()
			.insert(session_dir_str, (total_downloaded, total_failed));
	}
}
