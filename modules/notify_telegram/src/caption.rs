//! Telegram 消息文字内容与格式化实体构建 / Telegram message text and formatting entity construction
//!
//! 按 Telegram 消息实体的 UTF-16 偏移规则，构建带粗体标签、Hashtag、代码块和
//! 引用块的说明文字。
//!
//! Builds caption text with bold labels, hashtags, code blocks and a blockquote,
//! following Telegram's UTF-16 offset rules for message entities.

use grammers_client::tl;

/// 计算字符串的 UTF-16 编码长度（Telegram 消息实体使用 UTF-16 偏移量）。
/// Calculate the UTF-16 encoded length of a string (Telegram message entities use UTF-16 offsets).
///
/// Params：
/// - `s` (`&str`)：待计算长度的字符串 / String whose length is calculated
fn utf16_len(s: &str) -> usize {
	s.encode_utf16().count()
}

/// 构建 Telegram 消息的文字内容和格式化实体（粗体标签、Hashtag、代码块、引用块）。
/// Build the text content and formatting entities for a Telegram message
/// (bold labels, hashtag, code blocks, blockquote).
///
/// Params：
/// - `model_name` (`&str`): 主播名（用作 Hashtag）/ Model name (used as hashtag)
/// - `timestamp` (`&str`): 录制时间戳字符串 / Recording timestamp string
/// - `duration_str` (`&str`): 格式化后的时长字符串 / Formatted duration string
/// - `file_name` (`&str`): 文件名 / Filename
/// - `file_size` (`&str`): 格式化后的文件大小字符串 / Formatted file size string
/// - `part_label` (`Option<(usize, usize)>`): 分片标签（当前/总数），None 表示不分片 / Part label (current/total), None if not split
pub(crate) fn build_caption(
	model_name: &str,
	timestamp: &str,
	duration_str: &str,
	file_name: &str,
	file_size: &str,
	part_label: Option<(usize, usize)>,
) -> (String, Vec<tl::enums::MessageEntity>) {
	let mut text = String::new();
	let mut entities: Vec<tl::enums::MessageEntity> = Vec::new();

	// 宏：添加一行"粗体标签: 值"并附加对应的格式化实体
	// Macro: add a "bold label: value" line with corresponding formatting entities
	macro_rules! push_line {
		($label:expr, $value:expr, $entity:expr) => {{
			let bold_start = utf16_len(&text) as i32;
			text.push_str(&format!("{}: ", $label));
			let bold_end = utf16_len(&text) as i32;
			entities.push(
				tl::types::MessageEntityBold {
					offset: bold_start,
					length: bold_end - bold_start,
				}
				.into(),
			);
			let val_start = utf16_len(&text) as i32;
			text.push_str($value);
			let val_end = utf16_len(&text) as i32;
			entities.push($entity(val_start, val_end - val_start));
		}};
	}

	// 第一行：主播名作为 Hashtag / First line: model name as hashtag
	let hashtag_value = format!("#{}", model_name);
	push_line!("ModelName", &hashtag_value, |offset, length| {
		tl::types::MessageEntityHashtag { offset, length }.into()
	});

	// 后续行：时间戳、时长、文件名、文件大小（代码格式）
	// Subsequent lines: timestamp, duration, filename, file size (code format)
	for (label, value) in &[
		("Timestamp", timestamp),
		("Duration", duration_str),
		("FileName", file_name),
		("FileSize", file_size),
	] {
		text.push('\n');
		push_line!(label, value, |offset, length| {
			tl::types::MessageEntityCode { offset, length }.into()
		});
	}

	// 可选的分片标签 / Optional part label
	if let Some((cur, total)) = part_label {
		let part_value = format!("{}/{}", cur, total);
		text.push('\n');
		push_line!("Part", &part_value, |offset, length| {
			tl::types::MessageEntityCode { offset, length }.into()
		});
	}

	// 将整个消息包裹在引用块中 / Wrap the entire message in a blockquote
	let total_len = utf16_len(&text) as i32;
	entities.push(
		tl::types::MessageEntityBlockquote {
			collapsed: false,
			offset: 0,
			length: total_len,
		}
		.into(),
	);
	(text, entities)
}
