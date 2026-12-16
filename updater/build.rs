//! 构建脚本：Windows 资源嵌入（exe 图标）/
//! Build script: Windows resource embedding (exe icon)

fn main() {
	// 与 backend/build.rs 同一机制与判定理由 / Same mechanism and detection
	// rationale as backend/build.rs
	if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
		// 返回值仅表资源编译的旁路信息（非 Windows 目标短路），失败路径以 panic 呈现 /
		// the result only conveys bypass information (short-circuit on non-Windows
		// targets); failures surface as panics
		let _ = embed_resource::compile("icon.rc", embed_resource::NONE);
	}
	println!("cargo:rerun-if-changed=icon.rc");
	println!("cargo:rerun-if-changed=icon.ico");
}
