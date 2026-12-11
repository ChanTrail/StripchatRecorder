//! HLS 播放列表解析与 Mouflon 解密 / HLS Playlist Parsing and Mouflon Decryption
//!
//! 解析 Stripchat 的 HLS m3u8 播放列表（媒体播放列表和主播放列表两种），提取分片 URL、
//! fMP4 初始化段 URL，以及主播放列表中带宽最高的变体流 URL。
//! 支持 Mouflon 加密系统：用 SHA-256(pdkey) 或直接给定的 keystream 对分片 URL 进行 XOR 解密。
//!
//! 本模块只负责纯文本解析，不涉及任何网络请求——播放列表文本的获取（含多 CDN 竞速）
//! 由 `platform::stripchat::StripchatApi` 负责，解析后再调用本模块的函数。
//!
//! Parses Stripchat's HLS m3u8 playlists (both media playlists and master playlists),
//! extracting segment URLs, fMP4 init segment URLs, and the highest-bandwidth variant
//! stream URL from a master playlist.
//! Supports the Mouflon encryption system: XOR-decrypts segment URLs using SHA-256(pdkey) or a
//! directly given keystream.
//!
//! This module performs pure text parsing only — no network requests. Fetching the
//! playlist text (including multi-CDN racing) is the responsibility of
//! `platform::stripchat::StripchatApi`, which calls into this module's functions
//! once the text is retrieved.
//!
//! 本文件是组装层：按职责声明子模块并原样重导出公开 API，保持
//! `recording::hls::<item>` 路径不变。
//! This file is the assembly layer: it declares responsibility-focused submodules and
//! re-exports the public API unchanged so `recording::hls::<item>` paths stay intact.
//!
//! 子模块划分 / Submodule layout:
//! - `keys`：Mouflon 密钥材料与 keystream 编解码 / Mouflon key material and keystream codecs
//! - `crypto`：加密分片 URL 的内部解密实现 / internal encrypted segment URL decryption
//! - `media`：媒体播放列表与分片解析 / media playlist and segment parsing
//! - `master`：主播放列表变体选择与编码判定 / master playlist variant selection and codec detection
//! - `url`：URL 前缀辅助 / URL prefix helpers

mod crypto;
mod keys;
mod master;
mod media;
mod url;

pub use keys::{MIN_KEYSTREAM_BYTES, MouflonKeys, encode_keystream_hex, parse_keystream_hex};
pub use master::{master_playlist_offers_codec, parse_master_playlist};
pub use media::{HlsSegment, parse_playlist};
pub use url::get_url_prefix;
