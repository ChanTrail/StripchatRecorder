//! FLV 元素切分与关键帧判定 / FLV element chunking and keyframe detection
//!
//! relay worker 在线阶段把 converter ffmpeg 输出的连续 FLV 字节流交给本模块
//! 按元素边界切分：每个广播块都是一个完整的 FLV 元素（文件头块或完整标签），
//! 并判定视频关键帧标签，作为新订阅播放器的对齐起点。纯函数、无 IO。
//!
//! Live-phase helper of the relay worker: re-chunks the continuous FLV byte
//! stream emitted by the converter ffmpeg at element boundaries, so every
//! broadcast chunk is one complete FLV element (the file header block or a
//! whole tag), and flags video keyframe tags as alignment points for newly
//! subscribed players. Pure functions, no IO.

/// 计算 FLV 流中下一个完整元素的长度；`header_done` 表示 13 字节的文件头块
/// （FLV 签名+版本+标志+DataOffset+PrevTagSize0）已被切出。`None` 表示头部
/// 字节不足、需等待更多数据。
///
/// Return the length of the next complete element in an FLV stream;
/// `header_done` marks the 13-byte file header block (FLV signature + version +
/// flags + DataOffset + PrevTagSize0) as already consumed. `None` means the
/// header bytes are incomplete and more data is needed.
///
/// Params：
/// - `buf` (`&[u8]`)：尚未切分的残留字节缓冲 / Leftover byte buffer not yet chunked
/// - `header_done` (`bool`)：13 字节文件头块是否已被切出 /
///   Whether the 13-byte file header block has already been cut out
pub(super) fn flv_element_len(buf: &[u8], header_done: bool) -> Option<usize> {
	if !header_done {
		return Some(13);
	}
	if buf.len() < 11 {
		return None;
	}
	// 标签头第 1..4 字节为 DataSize；元素总长 = 11B 头 + 载荷 + 4B PrevTagSize /
	// Bytes 1..4 of the tag header hold DataSize; total element length =
	// 11B header + payload + 4B PrevTagSize
	let data_size = u32::from_be_bytes([0, buf[1], buf[2], buf[3]]) as usize;
	Some(11 + data_size + 4)
}

/// 判定一个完整 FLV 元素是否为视频关键帧标签，用于新订阅的播放起点对齐。
/// `preceded_by_header` 为 false 表示该元素本身是文件头块。
///
/// Whether a complete FLV element is a video keyframe tag, used to align the
/// playback start point of new subscriptions. `preceded_by_header` is false
/// when the element is the file header block itself.
///
/// Params：
/// - `elem` (`&[u8]`)：一个完整的 FLV 元素 / One complete FLV element
/// - `preceded_by_header` (`bool`)：元素之前是否已有文件头块（false 表示元素本身即文件头块）/
///   Whether a file header block precedes the element (false means the element is the header block itself)
pub(super) fn flv_is_video_keyframe(elem: &[u8], preceded_by_header: bool) -> bool {
	// 视频标签类型为 0x09；最短需要头 11B + 载荷 2B + PrevTagSize 4B /
	// Video tag type is 0x09; minimum is 11B header + 2B payload + 4B PrevTagSize
	if !preceded_by_header || elem.len() < 17 || elem[0] != 0x09 {
		return false;
	}
	let data = &elem[11..];
	// 载荷首字节高 4 位为 FrameType，1 = keyframe /
	// The high nibble of the first payload byte is FrameType; 1 = keyframe
	if data[0] >> 4 != 1 {
		return false;
	}
	match data[0] & 0x0F {
		// Enhanced-RTMP（HEVC/AV1/VP9）：低 4 位为 PacketType，1=CodedFrames、
		// 2=CodedFramesX，均携带无序列头的帧数据 /
		// Enhanced-RTMP (HEVC/AV1/VP9): low nibble is PacketType —
		// 1=CodedFrames, 2=CodedFramesX, both carrying plain frame data
		1 | 2 => true,
		// 传统编码（AVC=7、旧式 HEVC=12）：次字节 PacketType 1 = NALU 载荷
		//（0 为序列头，非关键帧画面）/
		// Legacy codecs (AVC=7, legacy HEVC=12): the next byte's PacketType
		// 1 = NALU payload (0 is the sequence header, not a keyframe picture)
		7 | 12 => data[1] == 0x01,
		_ => false,
	}
}
