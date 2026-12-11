//! 后处理流水线配置的读取与更新（`AppState` 方法，操作 `data.pipeline`）。
//! Post-processing pipeline configuration access (`AppState` methods over
//! `data.pipeline`).

use super::AppState;
use crate::core::error::Result;

impl AppState {
	/// 获取当前流水线配置的克隆副本。
	/// Get a cloned copy of the current pipeline configuration.
	pub fn get_pipeline(&self) -> crate::postprocess::pipeline::PipelineConfig {
		self.data.read().pipeline.clone()
	}

	/// 更新流水线配置并保存到磁盘。
	/// Update the pipeline configuration and save to disk.
	///
	/// Params：
	/// - `pipeline` (`crate::postprocess::pipeline::PipelineConfig`)：待写入的新流水线配置 /
	///   New pipeline configuration to persist
	pub fn update_pipeline(
		&self,
		pipeline: crate::postprocess::pipeline::PipelineConfig,
	) -> Result<()> {
		self.data.write().pipeline = pipeline;
		self.save()
	}
}
