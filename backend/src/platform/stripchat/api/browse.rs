//! 官方分类浏览列表端点子模块：v1 平铺分页接口的查询参数白名单钳制与
//! 卡片渲染字段精简。
//! The official category browse-list endpoint submodule: allowlist clamping
//! of the v1 flat paginated endpoint's query parameters and slimming down
//! to card-render fields.

use super::super::StripchatApi;
use crate::core::error::Result;

impl StripchatApi {
	/// 官方分类浏览列表：`GET /api/front/models`（v1 平铺分页接口，
	/// `v2/models` 是首页分块推荐流、不适合无限滚动）。返回精简后的
	/// `{models:[…], total, filtered}`，模型项仅保留卡片渲染所需字段。
	///
	/// Official category browse list: `GET /api/front/models` (the v1 flat
	/// paginated endpoint — `v2/models` returns the homepage blocks feed and
	/// is unsuitable for infinite scroll). Returns a slimmed
	/// `{models:[…], total, filtered}` keeping only card-render fields.
	///
	/// ## 参数 / Parameters
	/// - `primary_tag`：SC 一级分类 `girls|couples|men|trans`（非法值回退 girls）
	/// - `tag`：二级标签 slug（如 `ageYoung`、`ethnicityAsian`、`tagLanguageChinese`），映射到
	///   `filterGroupTags=[["slug"]]`；None/空串不加过滤
	/// - `sort_by`：`stripRanking|trending`（非法值回退 stripRanking；
	///   注意上游对未知 sortBy 直接返回空列表，因此这里做白名单钳制）
	/// - `offset`/`limit`：分页；limit 钳制 1..=80（上游超过 ~80 返回空）
	/// - `toy_only`：仅返回带互动玩具的主播。上游无专用参数，但实测自动标签
	///   `autoTagInteractiveToy` 精确覆盖 isLovense/isKiiroo（官网首页 HTML
	///   可证该 slug 存在；过滤后 40/40 均带玩具 vs 基线 33/40）。
	///   `filterGroupTags` 外层数组是 AND、内层是 OR（均实测），因此玩具组
	///   必须作为**独立内层组**追加，与二级标签组并存而不是并入。
	///
	/// - `primary_tag`: SC top-level category `girls|couples|men|trans`
	///   (invalid values fall back to girls)
	/// - `tag`: second-level tag slug (e.g. `ageYoung`, `ethnicityAsian`,
	///   `tagLanguageChinese`),
	///   mapped to `filterGroupTags=[["slug"]]`; None/empty disables filtering
	/// - `sort_by`: `stripRanking|trending` (invalid falls back to
	///   stripRanking — upstream returns an EMPTY list for unknown sortBy
	///   values, so it is allowlist-clamped here)
	/// - `offset`/`limit`: pagination; limit clamped to 1..=80 (upstream
	///   returns empty beyond ~80)
	/// - `toy_only`: keep only streamers with an interactive toy. Upstream has
	///   no dedicated parameter, but the auto-tag `autoTagInteractiveToy`
	///   empirically covers exactly isLovense/isKiiroo (the slug is attested
	///   in the official homepage HTML; filtered pages measure 40/40 toyed
	///   vs a 33/40 baseline). `filterGroupTags` is AND across the outer
	///   array and OR inside each inner array (both verified), so the toy
	///   group must be appended as its OWN inner group alongside the tag
	///   group rather than merged into it.
	pub async fn list_models(
		&self,
		primary_tag: &str,
		tag: Option<&str>,
		sort_by: &str,
		offset: u32,
		limit: u32,
		toy_only: bool,
	) -> Result<serde_json::Value> {
		// 实测合法值仅 girls/couples/men/trans（「男生」是 men，guys 会 400）
		// Verified values are only girls/couples/men/trans ("guys" returns 400)
		let primary_tag = match primary_tag {
			"couples" | "men" | "trans" => primary_tag,
			_ => "girls",
		};
		let sort_by = match sort_by {
			"trending" => "trending",
			_ => "stripRanking",
		};
		let limit = limit.clamp(1, 80);

		let mut path = format!(
			"/api/front/models?limit={}&offset={}&primaryTag={}&sortBy={}",
			limit, offset, primary_tag, sort_by
		);
		// filterGroupTags 组装：外层 AND / 内层 OR。二级标签与互动玩具各占一个
		// 独立内层组；slug 仅放行字母数字（防注入）/
		// filterGroupTags assembly: AND across the outer array, OR inside each
		// inner group. The second-level tag and the interactive toy each occupy
		// their own inner group; slugs are alphanumeric-only (injection-safe)
		let mut groups: Vec<Vec<&str>> = Vec::new();
		if let Some(t) =
			tag.filter(|t| !t.is_empty() && t.chars().all(|c| c.is_ascii_alphanumeric()))
		{
			groups.push(vec![t]);
		}
		if toy_only {
			groups.push(vec!["autoTagInteractiveToy"]);
		}
		if !groups.is_empty() {
			path.push_str(&format!(
				"&filterGroupTags={}",
				encode_filter_group_tags(&groups)
			));
		}

		let url = self.api_url(&format!("https://stripchat.com{}", path));
		let resp = self.api_get(&url, &path).await?;
		let json: serde_json::Value = resp.json().await?;

		let models: Vec<serde_json::Value> = json["models"]
			.as_array()
			.map(|arr| {
				arr.iter()
					.map(|m| {
						// 预览图优先实时快照（thumbs/{snapshot_ts}/{stream_name}，
						// 与 get_stream_info 同一构造），保证卡片显示直播画面；
						// 缺字段时回退 previewUrlThumbSmall（静态封面，常为旧图）
						// Prefer the live snapshot (thumbs/{snapshot_ts}/
						// {stream_name}, same as get_stream_info) so cards show
						// the live frame; fall back to previewUrlThumbSmall
						// (a static cover, often stale)
						let snap_ts = m["snapshotTimestamp"]
							.as_i64()
							.or_else(|| {
								m["snapshotTimestamp"].as_str().and_then(|s| s.parse().ok())
							})
							.unwrap_or(0);
						let stream_name = m["streamName"].as_str().unwrap_or("");
						let preview = if snap_ts > 0 && !stream_name.is_empty() {
							serde_json::json!(format!(
								"https://img.doppiocdn.net/thumbs/{snap_ts}/{stream_name}"
							))
						} else {
							m["previewUrlThumbSmall"].clone()
						};
						serde_json::json!({
							"username": m["username"],
							"model_id": m["id"],
							"status": m["status"],
							"viewers": m["viewersCount"],
							"country": m["country"],
							"is_hd": m["isHd"],
							"is_new": m["isNew"],
							"is_vr": m["isVr"],
							"is_mobile": m["isMobile"],
							"is_non_nude": m["isNonNude"],
							// 互动玩具：上游 isLovense / isKiiroo 任一即视为有玩具
							// Interactive toy: upstream isLovense or isKiiroo both count
							"has_toy": m["isLovense"].as_bool().unwrap_or(false)
								|| m["isKiiroo"].as_bool().unwrap_or(false),
							"preview": preview,
							"avatar": m["avatarUrl"],
							"gender_group": m["genderGroup"],
						})
					})
					.collect()
			})
			.unwrap_or_default();

		Ok(serde_json::json!({
			"models": models,
			"total": json["totalCount"],
			"filtered": json["filteredCount"],
		}))
	}
}

/// 把 `filterGroupTags` 的嵌套数组结构序列化为查询参数值：外层数组各组之间
/// 是 AND、内层数组成员之间是 OR（均对上游实测）。slug 假定已做字母数字
/// 白名单过滤，结构字符手工百分号编码，因此编码产物只含 `%` 转义与字母
/// 数字 slug，无注入面。
///
/// Serializes the nested `filterGroupTags` array into a query-parameter value:
/// groups in the outer array are ANDed, members inside each inner array are
/// ORed (both verified against upstream). Slugs are assumed already
/// alphanumeric-allowlisted; structural characters are percent-encoded by
/// hand, so the output only ever contains `%` escapes plus alphanumeric
/// slugs — no injection surface.
///
/// Params：
/// - `groups` (`&[Vec<&str>]`)：外层 AND 组，每个内层 Vec 是一组 OR slug /
///   Outer AND groups; each inner Vec is one OR group of slugs
///
/// @returns (`String`) 编码后的查询参数值（不含 `filterGroupTags=` 前缀）/
///   Encoded query value (without the `filterGroupTags=` prefix)
fn encode_filter_group_tags(groups: &[Vec<&str>]) -> String {
	let json = format!(
		"[{}]",
		groups
			.iter()
			.map(|g| format!(
				"[{}]",
				g.iter()
					.map(|s| format!("\"{}\"", s))
					.collect::<Vec<_>>()
					.join(",")
			))
			.collect::<Vec<_>>()
			.join(",")
	);
	json.chars()
		.flat_map(|c| match c {
			'[' => "%5B".chars().collect::<Vec<_>>(),
			']' => "%5D".chars().collect(),
			'"' => "%22".chars().collect(),
			',' => "%2C".chars().collect(),
			c => vec![c],
		})
		.collect()
}

#[cfg(test)]
mod tests {
	use super::encode_filter_group_tags;

	/// 单标签组必须与历史硬编码格式逐字一致（上游实测可用的编码形态）/
	/// A single tag group must match the historically hardcoded format exactly
	/// (the encoding shape verified live against upstream)
	#[test]
	fn single_tag_group_matches_legacy_format() {
		assert_eq!(
			encode_filter_group_tags(&[vec!["ageYoung"]]),
			"%5B%5B%22ageYoung%22%5D%5D"
		);
	}

	/// 标签组 + 玩具组并存：两个独立内层组（AND 语义），逗号同样编码 /
	/// Tag group + toy group coexist as two independent inner groups
	/// (AND semantics), with the comma encoded as well
	#[test]
	fn tag_and_toy_groups_are_independent() {
		assert_eq!(
			encode_filter_group_tags(&[vec!["ageYoung"], vec!["autoTagInteractiveToy"]]),
			"%5B%5B%22ageYoung%22%5D%2C%5B%22autoTagInteractiveToy%22%5D%5D"
		);
	}

	/// 仅玩具组 / Toy group alone
	#[test]
	fn toy_group_alone() {
		assert_eq!(
			encode_filter_group_tags(&[vec!["autoTagInteractiveToy"]]),
			"%5B%5B%22autoTagInteractiveToy%22%5D%5D"
		);
	}
}
