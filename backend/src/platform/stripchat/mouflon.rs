//! Mouflon 未知 keystream 的在线恢复 / Online recovery of unknown Mouflon keystreams
//!
//! `_auto.m3u8` 会声明本轮可用的全部 pkey。只要其中存在本地没有可用密钥的
//! pkey，且本地至少还有一个非空 pdkey 可提供已知明文，就应在同一变体上拉取
//! 目标/参照媒体清单做在线 KPA；两份清单中相同序号分片的明文相同，因此可通过
//! XOR 恢复目标 keystream 前缀，再由上层持久化/立即用于解密。
//!
//! `_auto.m3u8` declares every pkey currently usable for the stream. Whenever any
//! advertised pkey has no usable local key material and at least one non-empty
//! local pdkey can supply known plaintext, target/reference media playlists for
//! the same variant are fetched for online KPA. The plaintext for the same
//! sequence is identical in both playlists, so XOR recovers a prefix of the
//! target key stream, which the caller can persist and use immediately.

mod cache;
mod playlist_url;
mod recovery;

pub(crate) use cache::remember_master_mouflon_pairs;
pub use recovery::RecoveredMouflonKeystream;
