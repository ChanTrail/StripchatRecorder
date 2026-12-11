//! fMP4 tfdt 补丁 / fMP4 tfdt patching
//!
//! 解析 ISO-BMFF 盒子结构（moov/trak/mdhd 取 timescale，moof/traf/tfhd/tfdt/trun
//! 取时间信息），就地把每个 `tfdt` 的 `base_media_decode_time` 改写为分片在会话
//! 清单中的累计位置，供合并端获得连续时间轴。
//!
//! Parses the ISO-BMFF box structure (timescales from moov/trak/mdhd, timing from
//! moof/traf/tfhd/tfdt/trun) and rewrites every `tfdt`'s `base_media_decode_time` in place
//! to the segment's cumulative playlist position, giving the merge side a continuous
//! timeline.

use crate::core::error::{AppError, Result};
use std::fs;
use std::path::PathBuf;

/// 就地重写 .m4s 文件内每个 `moof/traf/tfdt` 的 `base_media_decode_time`。
///
/// `offset_secs` 为该分片在会话清单中的累计时间轴位置（秒）。每个轨道的
/// tfdt 按自身 `mdhd` timescale 换算；多 moof（一片多关键帧）时按 trun
/// 样本时长累计推进，保证 fragment 内时间轴连续。
///
/// Rewrite `base_media_decode_time` of every `moof/traf/tfdt` in a .m4s
/// file in place.
///
/// `offset_secs` is the segment's cumulative timeline position within the
/// session playlist (seconds). Each track's tfdt is scaled by its own
/// `mdhd` timescale; for multi-moof files (several keyframes in one
/// segment) the base advances by summed trun sample durations so the
/// in-fragment timeline stays continuous.
///
/// Params：
/// - `path` (`&PathBuf`)：待就地改写的 .m4s 分片路径 /
///   Path of the .m4s segment to rewrite in place
/// - `offset_secs` (`f64`)：该分片在会话清单中的累计时间轴位置（秒）/
///   Cumulative timeline position of the segment within the session playlist (seconds)
pub(super) fn patch_m4s_tfdt(path: &PathBuf, offset_secs: f64) -> Result<()> {
	let mut data = fs::read(path).map_err(|e| AppError::Other(format!("read m4s: {}", e)))?;

	/// ISO-BMFF 顶层盒子迭代：size(4)+type(4)，size==1 用 64 位 largesize，
	/// size==0 表示延伸到文件尾。
	/// Top-level ISO-BMFF box iteration: size(4)+type(4); size==1 uses the
	/// 64-bit largesize, size==0 extends to EOF.
	///
	/// 返回 `(偏移, 盒子总长, 类型, 盒子头长)` 列表 /
	/// Returns a list of `(offset, total box size, type, header length)`.
	///
	/// Params：
	/// - `buf` (`&[u8]`)：完整文件字节 / Full file bytes
	/// - `i` (`usize`)：迭代起始偏移（函数内作游标推进）/ Start offset (advanced as the cursor)
	/// - `end` (`usize`)：迭代结束偏移（不含）/ End offset of the iteration (exclusive)
	fn each_box(buf: &[u8], mut i: usize, end: usize) -> Vec<(usize, usize, [u8; 4], usize)> {
		let mut out = Vec::new();
		while i + 8 <= end {
			let mut size = u32::from_be_bytes(buf[i..i + 4].try_into().unwrap()) as usize;
			let typ: [u8; 4] = buf[i + 4..i + 8].try_into().unwrap();
			let mut hdr = 8usize;
			if size == 1 {
				if i + 16 > end {
					break;
				}
				size = u64::from_be_bytes(buf[i + 8..i + 16].try_into().unwrap()) as usize;
				hdr = 16;
			} else if size == 0 {
				size = end - i;
			}
			if size == 0 {
				break;
			}
			out.push((i, size, typ, hdr));
			i += size;
		}
		out
	}
	// 在偏移 p 处读取大端 u32 / Read a big-endian u32 at offset p
	let u32be =
		|buf: &[u8], p: usize| -> u32 { u32::from_be_bytes(buf[p..p + 4].try_into().unwrap()) };

	// 第一遍：moov 里收集 track_id → mdhd timescale。
	// Pass 1: collect track_id → mdhd timescale from the moov.
	let mut timescales: std::collections::HashMap<u32, u64> = std::collections::HashMap::new();
	for (off, size, typ, hdr) in each_box(&data, 0, data.len()) {
		if &typ != b"moov" {
			continue;
		}
		for (toff, tsize, ttyp, thdr) in each_box(&data, off + hdr, off + size) {
			if &ttyp != b"trak" {
				continue;
			}
			let mut track_id = None;
			let mut tscale = None;
			for (coff, csize, ctyp, chdr) in each_box(&data, toff + thdr, toff + tsize) {
				match &ctyp {
					b"tkhd" => {
						// tkhd: version(1)+flags(3) 后，v0 track_id 在 +12 /
						// after version+flags, v0 track_id sits at +12
						track_id = Some(u32be(&data, coff + chdr + 12));
					}
					b"mdia" => {
						for (doff, _dsize, dtyp, dhdr) in each_box(&data, coff + chdr, coff + csize)
						{
							if &dtyp != b"mdhd" {
								continue;
							}
							// mdhd v0: timescale 在 version+flags 后 +12；
							// v1（64位时间）在 +20
							// mdhd v0: timescale at +12 after version+flags;
							// v1 (64-bit times) at +20
							let ver = data[doff + dhdr];
							tscale = Some(if ver == 1 {
								u32be(&data, doff + dhdr + 20)
							} else {
								u32be(&data, doff + dhdr + 12)
							} as u64);
						}
					}
					_ => {}
				}
			}
			if let (Some(id), Some(ts)) = (track_id, tscale) {
				timescales.insert(id, ts);
			}
		}
	}
	if timescales.is_empty() {
		return Err(AppError::Other("no track timescale found in moov".into()));
	}

	// 第二遍：按序遍历 moof→traf，改写 tfdt 并按 trun 时长推进 elapsed。
	// Pass 2: walk moof→traf in order, rewrite tfdt and advance the
	// per-track elapsed base by summed trun durations.
	let mut elapsed: std::collections::HashMap<u32, u64> = std::collections::HashMap::new();
	let mut patched = 0usize;
	for (off, size, typ, hdr) in each_box(&data, 0, data.len()) {
		if &typ != b"moof" {
			continue;
		}
		for (toff, tsize, ttyp, thdr) in each_box(&data, off + hdr, off + size) {
			if &ttyp != b"traf" {
				continue;
			}
			let mut track_id = None;
			let mut tfdt_pos: Option<(usize, u8)> = None;
			let mut frag_duration: u64 = 0;
			// tfhd 的 default_sample_duration：trun 缺逐样本时长字段时的兜底
			// tfhd's default_sample_duration: fallback when trun omits
			// per-sample durations
			let mut default_dur: Option<u64> = None;
			for (boff, _bsize, btyp, bhdr) in each_box(&data, toff + thdr, toff + tsize) {
				match &btyp {
					b"tfhd" => {
						let flags = u32be(&data, boff + bhdr) & 0x00FF_FFFF;
						track_id = Some(u32be(&data, boff + bhdr + 4));
						// 可选字段按 flag 位顺排：base_data_offset(0x1,8B)、
						// sample_desc_index(0x2,4B)、default_duration(0x8,4B)
						// Optional fields in flag order: base_data_offset
						// (0x1, 8B), sample_desc_index (0x2, 4B),
						// default_sample_duration (0x8, 4B)
						let mut p = boff + bhdr + 8;
						if flags & 0x1 != 0 {
							p += 8;
						}
						if flags & 0x2 != 0 {
							p += 4;
						}
						if flags & 0x8 != 0 && p + 4 <= data.len() {
							default_dur = Some(u32be(&data, p) as u64);
						}
					}
					b"tfdt" => {
						tfdt_pos = Some((boff + bhdr + 4, data[boff + bhdr]));
					}
					b"trun" => {
						frag_duration +=
							trun_duration(&data, boff + bhdr, &u32be, default_dur).unwrap_or(0);
					}
					_ => {}
				}
			}
			let Some(id) = track_id else { continue };
			let Some(&scale) = timescales.get(&id) else {
				continue;
			};
			// 本轨道累计起点 = offset + 该轨道已走过的 fragment 时长；
			// 同 moof 内不同轨道各自独立推进。
			// This track's base = offset + media already consumed by its
			// earlier fragments; tracks inside one moof advance
			// independently.
			let base = elapsed
				.entry(id)
				.or_insert_with(|| (offset_secs.max(0.0) * scale as f64).round() as u64);
			if let Some((pos, ver)) = tfdt_pos {
				if ver == 1 {
					data[pos..pos + 8].copy_from_slice(&base.to_be_bytes());
				} else {
					data[pos..pos + 4].copy_from_slice(&(*base as u32).to_be_bytes());
				}
				patched += 1;
			}
			*base += frag_duration;
		}
	}
	if patched == 0 {
		return Err(AppError::Other("no tfdt box found in m4s".into()));
	}

	fs::write(path, &data).map_err(|e| AppError::Other(format!("write m4s: {}", e)))?;
	Ok(())
}

/// 求 trun 的样本总时长（轨道 timescale 单位）。
///
/// trun 布局：version+flags(4)、sample_count(4)、可选 data_offset(4,
/// flag 0x1)、可选 first_sample_flags(4, flag 0x4)，其后每样本条目按
/// flag 位含 duration(0x100)/size(0x200)/flags(0x400)/cts(0x800)。
/// `tfhd_default` 未携带时退化为 `sample_count × default_sample_duration`
/// 的调用方兜底——此处在 trun 内自足解析，条目不完整则返回 None。
///
/// Total sample duration of a trun box in track-timescale units.
///
/// Layout: version+flags(4), sample_count(4), optional data_offset(4,
/// flag 0x1), optional first_sample_flags(4, flag 0x4), then per-sample
/// entries with duration(0x100)/size(0x200)/flags(0x400)/cts(0x800) by
/// flag bits. Falls back to `sample_count × default_sample_duration` when
/// durations are absent — the caller supplies tfhd's default; returns
/// None on a structurally unreadable box.
///
/// Params：
/// - `buf` (`&[u8]`)：完整文件字节 / Full file bytes
/// - `body` (`usize`)：trun 盒子体（盒子头之后）的起始偏移 /
///   Offset of the trun box body (after the box header)
/// - `u32be` (`&impl Fn(&[u8], usize) -> u32`)：大端 u32 读取函数 / Big-endian u32 reader
/// - `tfhd_default` (`Option<u64>`)：tfhd 的 default_sample_duration（可缺省）/
///   tfhd's default_sample_duration (may be absent)
fn trun_duration(
	buf: &[u8],
	body: usize,
	u32be: &impl Fn(&[u8], usize) -> u32,
	tfhd_default: Option<u64>,
) -> Option<u64> {
	if body + 8 > buf.len() {
		return None;
	}
	let flags = u32be(buf, body) & 0x00FF_FFFF;
	let count = u32be(buf, body + 4) as usize;
	if flags & 0x100 == 0 {
		// 无逐样本时长：sample_count × tfhd 默认值兜底
		// No per-sample durations: fall back to sample_count × tfhd default
		return tfhd_default.map(|d| d * count as u64);
	}
	let mut p = body + 8;
	if flags & 0x1 != 0 {
		p += 4; // 跳过 data_offset / data_offset
	}
	if flags & 0x4 != 0 {
		p += 4; // 跳过 first_sample_flags / first_sample_flags
	}
	// 逐样本条目按 flag 位含 duration(0x100)/size(0x200)/flags(0x400)/
	// cts(0x800)，duration 恒为首字段
	// Per-sample entries carry duration(0x100)/size(0x200)/flags(0x400)/
	// cts(0x800) by flag bits; duration is always the first field
	let per_sample = ((flags & 0x100 != 0) as usize)
		+ ((flags & 0x200 != 0) as usize)
		+ ((flags & 0x400 != 0) as usize)
		+ ((flags & 0x800 != 0) as usize);
	let mut total = 0u64;
	for _ in 0..count {
		if p + per_sample * 4 > buf.len() {
			return None;
		}
		total += u32be(buf, p) as u64;
		p += per_sample * 4;
	}
	Some(total)
}
