//! ffmpeg/ffprobe 底层工具函数 / Low-level ffmpeg/ffprobe Utility Functions
//!
//! 提供分片 remux（fMP4→fMP4/.m4s，含 tfdt 补丁）、m3u8 维护、目录大小
//! 计算、视频时长/分辨率探测等纯 ffmpeg/ffprobe 操作，不涉及录制会话
//! 生命周期管理（会话生命周期见 `recording::recorder`）。
//!
//! Provides low-level ffmpeg/ffprobe operations: segment remuxing
//! (fMP4→fMP4/.m4s with tfdt patching), m3u8 maintenance, directory size
//! calculation, and video duration/resolution probing. Does not manage
//! recording session lifecycle (see `recording::recorder` for that).
//!
//! 本文件只做组装（子模块声明与再导出），外部路径
//! `recording::ffmpeg_util::*` 保持不变。
//! This file only assembles (submodule declarations and re-exports); the external
//! `recording::ffmpeg_util::*` paths stay unchanged.
//!
//! 子模块划分 / Submodule layout:
//! - `m4s`：录制分片经 ffmpeg remux 为 fMP4（.m4s）/ remux segments into fMP4 (.m4s) via ffmpeg
//! - `tfdt`：fMP4 盒子解析与 tfdt 时间轴补丁 / fMP4 box parsing and tfdt timeline patching
//! - `stderr`：ffmpeg stderr 诊断截尾 / ffmpeg stderr diagnostic tail truncation
//! - `m3u8`：playlist.m3u8 写锁与按序插入 / playlist.m3u8 write lock and sorted insertion
//! - `dir_size`：目录文件总大小统计 / total file size of a directory
//! - `probe`：ffprobe 时长/分辨率探测 / ffprobe duration/resolution probing

mod dir_size;
mod m3u8;
mod m4s;
mod probe;
mod stderr;
mod tfdt;

pub use dir_size::dir_size_bytes;
pub(crate) use m3u8::insert_to_m3u8_sorted;
pub(crate) use m4s::convert_to_m4s;
pub use probe::{get_video_duration, get_video_resolution};

/// 检查 ffmpeg 与 ffprobe 是否可用（lib 目录副本优先，其次 PATH）。
/// 实际检测逻辑在 `crate::ffmpeg::ffmpeg_available`。
///
/// Check whether ffmpeg and ffprobe are usable (lib-dir copy first, then PATH).
/// The actual check lives in `crate::ffmpeg::ffmpeg_available`.
pub fn ffmpeg_available() -> bool {
	crate::ffmpeg::ffmpeg_available()
}
