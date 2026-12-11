//! segment_merge 自定义输出目录提取 / Extraction of segment_merge's custom output dir
//!
//! 从流水线配置中读取 segment_merge 节点的 `output_dir` 参数，作为独立视频文件的
//! 唯一已知输出位置，供 meta 扫描重建时纳入扫描范围。
//!
//! Reads the segment_merge node's `output_dir` param from the pipeline config — the
//! only known output location of standalone video files — so meta scanning can include
//! it in the rebuild scope.

/// 从流水线配置中提取 segment_merge 节点的 `output_dir` 参数（非空时才返回）。
/// 若开启了 `split_by_streamer`，返回该目录本身（按主播分子目录时根目录就是扫描起点）。
/// 若未开启，直接返回固定的自定义输出目录。
/// 这是独立视频文件的唯一已知输出路径，用于 meta 扫描重建。
///
/// Extract the scan root from the segment_merge node's params in the pipeline config.
/// - `split_by_streamer=true`: returns `output_dir` (the root to scan for per-streamer subdirs)
/// - `split_by_streamer=false`: returns `output_dir` directly as the flat output location
///
/// Returns `None` if the node is absent, disabled, or `output_dir` is empty.
///
/// Params：
/// - `state` (`&crate::config::app_state::AppState`)：应用状态（读取流水线配置） /
///   Application state (reads the pipeline config)
///
/// 注：函数声明为 `pub` 以便 `scan` 模块根通过 `pub use` 原样再导出，
/// 保持对外路径 `scan::segment_merge_output_dir` 不变。
/// Note: declared `pub` so the `scan` module root can re-export it verbatim via
/// `pub use`, keeping the external path `scan::segment_merge_output_dir` unchanged.
pub fn segment_merge_output_dir(
	state: &crate::config::app_state::AppState,
) -> Option<std::path::PathBuf> {
	let pipeline = state.get_pipeline();
	let node = pipeline.nodes.iter().find(|n| {
		(n.module_id == crate::postprocess::pipeline::SEGMENT_MERGE_MODULE_ID) && n.enabled
	})?;
	let dir = node.params.get("output_dir")?.as_str()?.trim();
	if dir.is_empty() {
		None
	} else {
		Some(std::path::PathBuf::from(dir))
	}
}
