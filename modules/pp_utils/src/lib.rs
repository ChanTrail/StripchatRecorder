//! 后处理工具库 / Post-processing Utility Library
//!
//! 为所有后处理模块提供共享的工具函数，包括：
//! - 通过 ffprobe 获取视频时长
//! - 格式化时长、文件大小和传输速度
//! - 解析录制文件名中的主播名和时间戳
//! - 查找视频对应的封面图
//! - 向标准输出发送进度信息
//!
//! Provides shared utility functions for all post-processing modules, including:
//! - Getting video duration via ffprobe
//! - Formatting duration, file size, and transfer speed
//! - Parsing streamer name and timestamp from recording filenames
//! - Finding cover images for videos
//! - Emitting progress information to stdout
//!
//! 本文件是组装层：按职责声明子模块并原样重导出公开 API，保持
//! `pp_utils::<item>` 调用路径不变。
//! This file is the assembly layer: it declares responsibility-focused submodules
//! and re-exports the public API unchanged so `pp_utils::<item>` call paths stay intact.
//!
//! 子模块划分 / Submodule layout:
//! - `process`：ffmpeg/ffprobe 路径解析与媒体探测 / ffmpeg/ffprobe resolution and media probing
//! - `format`：格式化与录制文件名解析 / formatting and recording-name parsing
//! - `files`：封面查找与临时目录维护 / cover lookup and tmp-directory maintenance
//! - `progress`：PROGRESS 协议上报 / PROGRESS protocol reporting
//! - `input`：stdin JSON 输入协议 / stdin JSON input protocol
//! - `output`：最终 JSON 输出与 DESCRIBE 版本注入 / final JSON output and DESCRIBE version injection

mod files;
mod format;
mod input;
mod output;
mod process;
mod progress;

pub use files::{cleanup_tmp_dir, find_cover, tmp_dir};
pub use format::{format_bytes, format_duration, format_speed, parse_stem};
pub use input::ModuleInput;
pub use output::{describe_with_version, output_done, output_ok, output_skipped};
pub use process::{
	drain_pipe_tail, ffmpeg_program, ffprobe_program, image_dimensions, video_duration, video_meta,
};
pub use progress::{PROGRESS_SCALE, emit_progress, emit_progress_step};
