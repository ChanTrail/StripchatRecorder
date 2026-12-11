//! 后处理进度上报 / Post-processing progress reporting
//!
//! 按模块协议向标准输出写入 PROGRESS 行，支持原始进度与固定步骤进度两种形式。
//! Writes PROGRESS lines to stdout under the module protocol, supporting both raw
//! work counts and fixed-step progress.

/// 进度上报的缩放基数（10000 = 100.00%）。
/// Progress reporting scale base (10000 = 100.00%).
pub const PROGRESS_SCALE: u32 = 10_000;

/// 向标准输出发送进度信息（格式：`PROGRESS:{scaled}/{PROGRESS_SCALE}`）。
/// Emit progress to stdout (format: `PROGRESS:{scaled}/{PROGRESS_SCALE}`).
///
/// # 参数 / Parameters
/// - `done`: 已完成的工作量 / Amount of work done
/// - `total`: 总工作量 / Total amount of work
pub fn emit_progress(done: u32, total: u32) {
	let scaled = if total == 0 {
		0
	} else {
		((done as u64) * (PROGRESS_SCALE as u64) / (total as u64)).min(PROGRESS_SCALE as u64) as u32
	};
	println!("PROGRESS:{}/{}", scaled, PROGRESS_SCALE);
}

/// 按步骤发送进度信息，适用于固定步骤数的任务（四舍五入到最近整数步）。
/// Emit progress by step count, suitable for tasks with a fixed number of steps (rounded to nearest step).
///
/// # 参数 / Parameters
/// - `step`: 当前步骤序号（0-based）/ Current step index (0-based)
/// - `total_steps`: 总步骤数 / Total number of steps
pub fn emit_progress_step(step: u32, total_steps: u32) {
	let scaled = if total_steps == 0 {
		0
	} else {
		(((step as u64) * (PROGRESS_SCALE as u64) + ((total_steps as u64) / 2))
			/ (total_steps as u64))
			.min(PROGRESS_SCALE as u64) as u32
	};
	println!("PROGRESS:{}/{}", scaled, PROGRESS_SCALE);
}
