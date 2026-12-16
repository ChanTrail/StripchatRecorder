//! 构建脚本：前端嵌入目录兜底 + Windows 资源嵌入（exe 图标）/
//! Build script: frontend embed-dir fallback + Windows resource embedding (exe icon)

use std::fs;

fn main() {
	// 确保 build_tmp/frontend/dist/ 目录存在，避免 RustEmbed 在目录不存在时编译报错
	// Ensure build_tmp/frontend/dist/ exists so RustEmbed doesn't fail when the frontend hasn't been built yet
	let _ = fs::create_dir_all("../build_tmp/frontend/dist");

	// Windows 目标嵌入 exe 图标（资源脚本 icon.rc 引用同目录 icon.ico）；
	// 非 Windows 目标为空操作。env 判定用 CARGO_CFG_TARGET_OS——构建脚本为
	// HOST 编译，cfg!(windows) 反映的是宿主而非目标（交叉编译会错判）。
	// Embed the exe icon for Windows targets (the icon.rc resource script
	// references icon.ico next to it); a no-op otherwise. The detection reads
	// CARGO_CFG_TARGET_OS — build scripts compile for the HOST, so
	// cfg!(windows) would reflect the host rather than the target (wrong
	// under cross-compilation).
	if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
		// 返回值仅表资源编译的旁路信息（非 Windows 目标短路），失败路径以 panic 呈现 /
		// the result only conveys bypass information (short-circuit on non-Windows
		// targets); failures surface as panics
		let _ = embed_resource::compile("icon.rc", embed_resource::NONE);
	}
	println!("cargo:rerun-if-changed=icon.rc");
	println!("cargo:rerun-if-changed=icon.ico");
}
