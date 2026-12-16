/**
 * Windows 构建工具引导 / Windows build-tool bootstrap
 *
 * btls-sys 在 Windows x64 上构建 BoringSSL 时默认启用 NASM 汇编路径；若宿主
 * 机没有安装 NASM，CMake 会以 `No CMAKE_ASM_NASM_COMPILER could be found`
 * 失败。而 btls-sys/aws-lc-sys 等原生依赖的构建本身又依赖 CMake——宿主机
 * PATH 上没有 cmake 时构建同样直接失败。本模块在不改动系统环境的前提下：
 *
 * - NASM：下载固定版本、固定哈希的便携版到 `build_tmp/build-tools/`；
 * - CMake：优先探测 Visual Studio（含 BuildTools）自带的 cmake，探测不到
 *   才下载固定版本、固定哈希的便携版；
 * - libclang（bindgen 需要）：优先尊重已有 LIBCLANG_PATH，其次探测系统
 *   LLVM 与 VS LLVM 组件，都没有才下载 PyPI libclang wheel（实质 zip，
 *   固定版本+固定哈希），经 LIBCLANG_PATH 传递给子进程。
 *
 * NASM/CMake 仅为 Cargo/CMake 子进程 prepend PATH，libclang 设置 LIBCLANG_PATH。
 *
 * btls-sys enables BoringSSL's NASM assembly path by default when building on
 * Windows x64; without NASM, CMake fails with
 * `No CMAKE_ASM_NASM_COMPILER could be found`. And the native-dependency
 * builds themselves (btls-sys/aws-lc-sys/…) require CMake — a host without
 * cmake on PATH fails just as hard. Without changing system state, this module:
 *
 * - NASM: downloads a pinned-version, pinned-hash portable copy into
 *   `build_tmp/build-tools/`;
 * - CMake: prefers the copy bundled with Visual Studio (including BuildTools)
 *   and only downloads a pinned-version, pinned-hash portable copy when no
 *   bundled one can be found;
 * - libclang (needed by bindgen): respects an existing LIBCLANG_PATH first,
 *   then probes the system LLVM and the VS LLVM component, and only then
 *   downloads the PyPI libclang wheel (a zip in disguise, pinned version +
 *   pinned hash), passed to child processes via LIBCLANG_PATH.
 *
 * NASM/CMake are prepended to PATH only for Cargo/CMake child processes;
 * libclang is conveyed through LIBCLANG_PATH.
 */

"use strict";

const { execFileSync } = require("child_process");
const crypto = require("crypto");
const fs = require("fs");
const path = require("path");

/** 仓库根目录 / Repository root */
const ROOT = path.resolve(__dirname, "..");

/** 构建工具缓存目录 / Build-tool cache directory */
const BUILD_TOOLS_DIR = path.join(ROOT, "build_tmp", "build-tools");

/** 固定的 NASM 版本；升级时必须同步更新哈希 / Pinned NASM version; update the hash together */
const NASM_VERSION = "3.02";

/** NASM zip 文件名 / NASM zip archive filename */
const NASM_ARCHIVE = `nasm-${NASM_VERSION}-win64.zip`;

/** NASM 官方下载地址 / Official NASM download URL */
const NASM_URL = `https://www.nasm.us/pub/nasm/releasebuilds/${NASM_VERSION}/win64/${NASM_ARCHIVE}`;

/** NASM zip SHA256（用于避免执行未校验的下载物）/ NASM zip SHA256 (prevents executing an unverified download) */
const NASM_SHA256 = "161d0bfaff53c2f9e9f3e69fd0672323ebabafd1268976a5cec11be92a19aee7";

/** zip 解压后的 NASM 目录 / NASM directory after extracting the zip */
const NASM_DIR = path.join(BUILD_TOOLS_DIR, `nasm-${NASM_VERSION}`);

/** 便携版 nasm.exe 路径 / Portable nasm.exe path */
const NASM_EXE = path.join(NASM_DIR, "nasm.exe");

/** 固定的 CMake 版本（下载回退用）；升级时必须同步更新哈希 /
 * Pinned CMake version (download fallback); update the hash together */
const CMAKE_VERSION = "4.5.1";

/** CMake zip 文件名 / CMake zip archive filename */
const CMAKE_ARCHIVE = `cmake-${CMAKE_VERSION}-windows-x86_64.zip`;

/** CMake 官方下载地址 / Official CMake download URL */
const CMAKE_URL = `https://cmake.org/files/v${CMAKE_VERSION.split(".").slice(0, 2).join(".")}/${CMAKE_ARCHIVE}`;

/** CMake zip SHA256（与 cmake.org 官方 SHA-256 清单核对一致）/
 * CMake zip SHA256 (verified against the official cmake.org SHA-256 manifest) */
const CMAKE_SHA256 = "bfe6eadb245dc8213e0d3feea316b520cb2aae92f5667ffd76059ba6b05c430c";

/** zip 解压后的 CMake 目录（顶层目录名与 zip 内一致）/
 * CMake directory after extraction (top-level name mirrors the zip) */
const CMAKE_DIR = path.join(BUILD_TOOLS_DIR, `cmake-${CMAKE_VERSION}-windows-x86_64`);

/** 便携版 cmake.exe 路径 / Portable cmake.exe path */
const CMAKE_EXE = path.join(CMAKE_DIR, "bin", "cmake.exe");

/** 固定的 libclang 版本（bindgen 依赖）；升级时必须同步更新哈希 /
 * Pinned libclang version (required by bindgen); update the hash together */
const LIBCLANG_VERSION = "18.1.1";

/** libclang wheel 文件名（PyPI 的 win_amd64 wheel 实质是 zip，含 clang/native/libclang.dll）/
 * libclang wheel filename (PyPI win_amd64 wheel is a zip carrying clang/native/libclang.dll) */
const LIBCLANG_ARCHIVE = `libclang-${LIBCLANG_VERSION}-py2.py3-none-win_amd64.whl`;

/** libclang wheel 官方下载地址 / Official libclang wheel download URL */
const LIBCLANG_URL = `https://files.pythonhosted.org/packages/0b/2d/3f480b1e1d31eb3d6de5e3ef641954e5c67430d5ac93b7fa7e07589576c7/${LIBCLANG_ARCHIVE}`;

/** libclang wheel SHA256（与 PyPI JSON API 公布值一致）/
 * libclang wheel SHA256 (matches the PyPI JSON API digest) */
const LIBCLANG_SHA256 = "4dd2d3b82fab35e2bf9ca717d7b63ac990a3519c7e312f19fa8e86dcc712f7fb";

/** wheel 解压目录（wheel 无顶层目录，需专属目标文件夹）/
 * Wheel extraction directory (wheels carry no top-level folder — needs its own target) */
const LIBCLANG_DIR = path.join(BUILD_TOOLS_DIR, `libclang-${LIBCLANG_VERSION}`);

/** 便携版 libclang.dll 所在目录（LIBCLANG_PATH 指向目录而非文件）。
 * wheel 内布局为 `<name>-<ver>.data/platlib/clang/native/`（pip 安装时才会
 * 把 platlib 内容平铺进 site-packages，直接解压需按原始布局取）/
 * Directory holding the portable libclang.dll (LIBCLANG_PATH points at
 * directories). The wheel's internal layout is `<name>-<ver>.data/platlib/
 * clang/native/` (pip flattens platlib into site-packages at install time;
 * a raw extraction must follow the original layout) */
const LIBCLANG_BIN_DIR = path.join(
	LIBCLANG_DIR,
	`libclang-${LIBCLANG_VERSION}.data`,
	"platlib",
	"clang",
	"native",
);

/** 便携版 libclang.dll 路径 / Portable libclang.dll path */
const LIBCLANG_DLL = path.join(LIBCLANG_BIN_DIR, "libclang.dll");

/**
 * 找到环境变量对象里实际存在的 PATH 键；Windows 上常见写法有 `PATH` 与 `Path`。
 * Return the actual PATH key present in an environment object; Windows commonly
 * uses either `PATH` or `Path`.
 *
 * Params：
 * - {Record<string,string>} env 环境变量对象 / Environment variable object
 * @returns {string} PATH 键名 / PATH key name
 */
function pathEnvKey(env) {
	return Object.keys(env).find((key) => key.toLowerCase() === "path") || "PATH";
}

/**
 * 检查指定可执行文件是否已经能在给定环境的 PATH 中找到。
 * Check whether the given executable can already be found on the given
 * environment's PATH.
 *
 * Params：
 * - {string} executable 可执行文件名（含扩展名）/ Executable filename including extension
 * - {Record<string,string>} env 环境变量对象 / Environment variable object
 * @returns {boolean} 是否可定位 / Whether it can be located
 */
function executableOnPath(executable, env) {
	const key = pathEnvKey(env);
	const entries = String(env[key] || "").split(path.delimiter);
	for (const rawEntry of entries) {
		// Windows PATH 偶尔包含引号；拼接前先去掉，避免形成无效路径。/
		// Windows PATH entries occasionally contain quotes; strip them before
		// joining so they do not form invalid paths.
		const entry = rawEntry.replace(/^"|"$/g, "");
		if (!entry) continue;
		if (fs.existsSync(path.join(entry, executable))) return true;
	}
	return false;
}

/**
 * 计算文件的 SHA256 十六进制摘要。
 * Calculate a file's SHA256 hex digest.
 *
 * Params：
 * - {string} filePath 文件路径 / File path
 * @returns {string} SHA256 十六进制摘要 / SHA256 hex digest
 */
function sha256File(filePath) {
	return crypto.createHash("sha256").update(fs.readFileSync(filePath)).digest("hex");
}

/**
 * 按 PowerShell 单引号字符串规则转义路径或 URL。
 * Escape a path or URL according to PowerShell single-quoted string rules.
 *
 * Params：
 * - {string} value 待转义值 / Value to escape
 * @returns {string} PowerShell 字符串字面量 / PowerShell string literal
 */
function psQuote(value) {
	return `'${String(value).replace(/'/g, "''")}'`;
}

/**
 * 同步执行一条 PowerShell 命令。使用 `-EncodedCommand` 规避路径空格与引号
 * 的二次解析问题。
 * Run a PowerShell command synchronously. `-EncodedCommand` avoids secondary
 * parsing problems caused by spaces and quotes in paths.
 *
 * Params：
 * - {string} command PowerShell 命令文本 / PowerShell command text
 * @returns {void}
 */
function runPowerShell(command) {
	// 关闭进度流：PowerShell 在非交互输出下会把 Expand-Archive /
	// Invoke-WebRequest 的进度记录序列化成 CLIXML，污染构建日志。/
	// Disable the progress stream: PowerShell serializes Expand-Archive /
	// Invoke-WebRequest progress records as CLIXML for non-interactive output,
	// polluting build logs.
	const quietCommand = `$ProgressPreference = 'SilentlyContinue'; ${command}`;
	const encoded = Buffer.from(quietCommand, "utf16le").toString("base64");
	execFileSync(
		"powershell.exe",
		["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-EncodedCommand", encoded],
		{ stdio: "inherit" },
	);
}

/**
 * 下载文件到临时路径后再原子地替换目标文件；优先使用 Windows 自带 curl，
 * 缺失或失败时回退到 PowerShell `Invoke-WebRequest`。
 * Download a file to a temporary path before atomically replacing the target;
 * prefer Windows' bundled curl and fall back to PowerShell
 * `Invoke-WebRequest` if curl is unavailable or fails.
 *
 * Params：
 * - {string} url 下载地址 / Download URL
 * - {string} destination 目标文件路径 / Destination file path
 * @returns {void}
 */
function downloadFile(url, destination) {
	const temp = `${destination}.download`;
	fs.rmSync(temp, { force: true });
	try {
		execFileSync(
			"curl.exe",
			["--fail", "--location", "--silent", "--show-error", "--output", temp, url],
			{ stdio: "inherit" },
		);
	} catch (curlError) {
		fs.rmSync(temp, { force: true });
		try {
			runPowerShell(`Invoke-WebRequest -Uri ${psQuote(url)} -OutFile ${psQuote(temp)}`);
		} catch (powershellError) {
			fs.rmSync(temp, { force: true });
			throw new Error(
				`NASM 下载失败：${url} / Failed to download NASM: ${url}\n` +
					`curl: ${curlError.message}\nPowerShell: ${powershellError.message}`,
			);
		}
	}
	fs.rmSync(destination, { force: true });
	fs.renameSync(temp, destination);
}

/**
 * 解压 zip 文件。优先使用 Windows 10 1803+ 自带的 `System32\tar.exe`
 * （bsdtar，原生支持 zip）；不可用时回退 PowerShell `Expand-Archive`。
 * Extract a zip archive. Prefers the `System32\tar.exe` bundled since
 * Windows 10 1803 (bsdtar, natively zip-capable); falls back to PowerShell
 * `Expand-Archive` when unavailable.
 *
 * 为什么不用 PATH 上的 tar：MSYS/Git 环境里的 tar 多为 GNU tar，不支持 zip；
 * 为什么不直接用 Expand-Archive：新版 PowerShell（7.x 部分版本）的
 * Expand-Archive 内部 `ExtractToDirectory` 三参重载解析存在回归
 * （MethodCountCouldNotFindBest），且 MSIX 版 PowerShell 可能劫持
 * `powershell.exe` 解析，行为不确定。
 * Why not the tar on PATH: MSYS/Git environments usually ship GNU tar, which
 * cannot read zips. Why not Expand-Archive directly: some newer PowerShell
 * 7.x versions regress on resolving the three-argument `ExtractToDirectory`
 * overload inside Expand-Archive (MethodCountCouldNotFindBest), and MSIX
 * PowerShell may hijack `powershell.exe` resolution, making behavior
 * non-deterministic.
 *
 * Params：
 * - {string} archive zip 文件路径 / Zip archive path
 * - {string} destination 解压目标目录 / Extraction destination directory
 * @returns {void}
 */
function expandZip(archive, destination) {
	const systemTar = path.join(process.env.SystemRoot || "C:\\Windows", "System32", "tar.exe");
	if (fs.existsSync(systemTar)) {
		execFileSync(systemTar, ["-xf", archive, "-C", destination], { stdio: "inherit" });
		return;
	}
	// 无 bsdtar 的老版本 Windows：此时 powershell.exe 一般也是可靠的 5.1 /
	// Older Windows without bsdtar: powershell.exe is typically a reliable 5.1 there
	runPowerShell(
		`Expand-Archive -LiteralPath ${psQuote(archive)} -DestinationPath ${psQuote(destination)} -Force`,
	);
}

/**
 * 判断当前 Cargo 环境是否需要 Windows x64 NASM。交叉到非 Windows 或
 * aarch64-pc-windows-msvc 时不需要；后者在现有流程中使用 no-asm 回避。
 * Determine whether the current Cargo environment needs Windows x64 NASM.
 * Cross-builds to non-Windows targets or aarch64-pc-windows-msvc do not need
 * it; the latter uses the existing no-asm workaround.
 *
 * Params：
 * - {Record<string,string>} env 环境变量对象 / Environment variable object
 * @returns {boolean} 是否需要 NASM / Whether NASM is needed
 */
function shouldBootstrapNasm(env) {
	if (process.platform !== "win32" || process.arch !== "x64") return false;
	const target = String(env.CARGO_BUILD_TARGET || "").toLowerCase();
	if (!target) return true;
	return target.includes("windows") && !target.startsWith("aarch64-");
}

/**
 * 确保便携版 NASM 已下载、校验并解压，返回需要 prepend 到 PATH 的目录。
 * Ensure portable NASM has been downloaded, verified, and extracted, returning
 * the directory that should be prepended to PATH.
 *
 * @returns {string} NASM 所在目录 / Directory containing nasm.exe
 */
function ensureWindowsNasm() {
	if (fs.existsSync(NASM_EXE)) return NASM_DIR;

	fs.mkdirSync(BUILD_TOOLS_DIR, { recursive: true });
	const archive = path.join(BUILD_TOOLS_DIR, NASM_ARCHIVE);
	if (!fs.existsSync(archive) || sha256File(archive) !== NASM_SHA256) {
		console.log(
			`  → NASM 未在 PATH 中找到，下载固定版本 ${NASM_VERSION} / ` +
				`NASM not found on PATH; downloading pinned ${NASM_VERSION}`,
		);
		downloadFile(NASM_URL, archive);
	}

	const actualHash = sha256File(archive);
	if (actualHash !== NASM_SHA256) {
		// 哈希不匹配的压缩包绝不进入解压/执行路径。/
		// An archive whose hash does not match must never reach the
		// extraction/execution path.
		fs.rmSync(archive, { force: true });
		throw new Error(
			`NASM 压缩包 SHA256 不匹配：期望 ${NASM_SHA256}，实际 ${actualHash} / ` +
				`NASM archive SHA256 mismatch: expected ${NASM_SHA256}, got ${actualHash}`,
		);
	}

	fs.rmSync(NASM_DIR, { recursive: true, force: true });
	expandZip(archive, BUILD_TOOLS_DIR);
	if (!fs.existsSync(NASM_EXE)) {
		throw new Error(
			`NASM 解压后未找到 ${NASM_EXE} / NASM executable not found after extraction: ${NASM_EXE}`,
		);
	}
	console.log(`  ✓ NASM ${NASM_VERSION} → ${NASM_DIR}`);
	return NASM_DIR;
}

/**
 * 遍历 Visual Studio（含 BuildTools）惯用安装位置下的 `版本年/版本` 两级
 * 目录，在 `<版本年>/<版本>/<relativeParts>` 中探测 probeFile 是否存在，
 * 返回所在目录。逐层遍历而非依赖 vswhere——vswhere 对部分 BuildTools/
 * 新版安装枚举不全（实测 VS 18 BuildTools 安装后 vswhere 查询为空）。
 * Walk the two `<year>/<edition>` directory levels under the customary
 * Visual Studio (including BuildTools) install locations, probing for
 * probeFile inside `<year>/<edition>/<relativeParts>` and returning its
 * directory. Walking instead of relying on vswhere — vswhere enumeration
 * is incomplete for some BuildTools/newer installs (observed empty results
 * with VS 18 BuildTools installed).
 *
 * Params：
 * - {string[]} relativeParts 版本目录内的相对路径片段 / Relative path segments inside the edition dir
 * - {string} probeFile 判定存在的文件名 / File name whose presence confirms the directory
 * @returns {string|null} 命中目录或 null / Hit directory or null
 */
function scanVsInstallations(relativeParts, probeFile) {
	const programFilesRoots = [
		process.env["ProgramFiles(x86)"] || "C:\\Program Files (x86)",
		process.env.ProgramFiles || "C:\\Program Files",
	];
	for (const root of programFilesRoots) {
		const vsRoot = path.join(root, "Microsoft Visual Studio");
		let yearDirs;
		try {
			yearDirs = fs.readdirSync(vsRoot, { withFileTypes: true });
		} catch {
			continue; // 该根目录没有 VS 安装 / no VS installation under this root
		}
		for (const yearDir of yearDirs) {
			if (!yearDir.isDirectory()) continue;
			let editions;
			try {
				editions = fs.readdirSync(path.join(vsRoot, yearDir.name), { withFileTypes: true });
			} catch {
				continue;
			}
			for (const edition of editions) {
				if (!edition.isDirectory()) continue;
				const dir = path.join(vsRoot, yearDir.name, edition.name, ...relativeParts);
				if (fs.existsSync(path.join(dir, probeFile))) return dir;
			}
		}
	}
	return null;
}

/**
 * 在 Visual Studio（含 BuildTools）中探测自带 cmake 的 bin 目录。
 * Probe Visual Studio (including BuildTools) for the bundled cmake bin directory.
 *
 * @returns {string|null} cmake bin 目录或 null / cmake bin directory or null
 */
function findVsBundledCmakeBin() {
	return scanVsInstallations(
		["Common7", "IDE", "CommonExtensions", "Microsoft", "CMake", "CMake", "bin"],
		"cmake.exe",
	);
}

/**
 * 在 Visual Studio 的 LLVM 组件（C++ Clang tools）中探测 libclang.dll
 * 所在目录。
 * Probe Visual Studio's LLVM component (C++ Clang tools) for the directory
 * containing libclang.dll.
 *
 * @returns {string|null} libclang.dll 所在目录或 null / libclang.dll directory or null
 */
function findVsBundledLibclangDir() {
	return scanVsInstallations(["VC", "Tools", "Llvm", "x64", "bin"], "libclang.dll");
}

/**
 * 确保便携版 CMake 已下载、校验并解压，返回需要 prepend 到 PATH 的 bin 目录。
 * 与 NASM 同样的固定版本+固定哈希策略；仅在 VS 自带 cmake 探测失败后才走到这里。
 * Ensure portable CMake has been downloaded, verified, and extracted, returning
 * the bin directory to prepend to PATH. Same pinned-version + pinned-hash
 * strategy as NASM; only reached when no VS-bundled cmake could be found.
 *
 * @returns {string} cmake bin 目录 / cmake bin directory
 */
function ensureWindowsCmake() {
	if (fs.existsSync(CMAKE_EXE)) return path.join(CMAKE_DIR, "bin");

	fs.mkdirSync(BUILD_TOOLS_DIR, { recursive: true });
	const archive = path.join(BUILD_TOOLS_DIR, CMAKE_ARCHIVE);
	if (!fs.existsSync(archive) || sha256File(archive) !== CMAKE_SHA256) {
		console.log(
			`  → CMake 未在 PATH 与 VS 安装中找到，下载固定版本 ${CMAKE_VERSION} / ` +
				`CMake not found on PATH or in VS installations; downloading pinned ${CMAKE_VERSION}`,
		);
		downloadFile(CMAKE_URL, archive);
	}

	const actualHash = sha256File(archive);
	if (actualHash !== CMAKE_SHA256) {
		// 哈希不匹配的压缩包绝不进入解压/执行路径。/
		// An archive whose hash does not match must never reach the
		// extraction/execution path.
		fs.rmSync(archive, { force: true });
		throw new Error(
			`CMake 压缩包 SHA256 不匹配：期望 ${CMAKE_SHA256}，实际 ${actualHash} / ` +
				`CMake archive SHA256 mismatch: expected ${CMAKE_SHA256}, got ${actualHash}`,
		);
	}

	fs.rmSync(CMAKE_DIR, { recursive: true, force: true });
	expandZip(archive, BUILD_TOOLS_DIR);
	if (!fs.existsSync(CMAKE_EXE)) {
		throw new Error(
			`CMake 解压后未找到 ${CMAKE_EXE} / CMake executable not found after extraction: ${CMAKE_EXE}`,
		);
	}
	console.log(`  ✓ CMake ${CMAKE_VERSION} → ${CMAKE_DIR}`);
	return path.join(CMAKE_DIR, "bin");
}

/**
 * 解析当前环境需要 prepend 的 CMake bin 目录。PATH 已能找到 cmake 时返回
 * null；否则优先用 VS 自带 cmake，都没有才用便携版下载。仅 Windows x64
 * 宿主需要（本模块只服务 Windows 原生构建）。
 * Resolve the CMake bin directory to prepend for the current environment.
 * Returns null when PATH already provides cmake; otherwise prefers the
 * VS-bundled copy and only falls back to the portable download. Only needed
 * on Windows x64 hosts (this module serves Windows native builds only).
 *
 * Params：
 * - {Record<string,string>} env 环境变量对象 / Environment variable object
 * @returns {string|null} cmake bin 目录或 null / cmake bin directory or null
 */
function cmakeBootstrapDir(env) {
	if (process.platform !== "win32" || process.arch !== "x64") return null;
	if (executableOnPath("cmake.exe", env)) return null;
	const bundled = findVsBundledCmakeBin();
	if (bundled) return bundled;
	return ensureWindowsCmake();
}

/**
 * 确保便携版 libclang 已下载、校验并解压，返回 libclang.dll 所在目录。
 * 与 NASM/CMake 同样的固定版本+固定哈希策略。PyPI 的 libclang wheel 是
 * 最紧凑的合法来源（约 26 MB；LLVM 官方安装包高达数百 MB）。
 * Ensure portable libclang has been downloaded, verified, and extracted,
 * returning the directory containing libclang.dll. Same pinned-version +
 * pinned-hash strategy as NASM/CMake. The PyPI libclang wheel is the most
 * compact legitimate source (~26 MB; official LLVM installers run into
 * hundreds of MB).
 *
 * @returns {string} libclang.dll 所在目录 / Directory containing libclang.dll
 */
function ensureWindowsLibclang() {
	if (fs.existsSync(LIBCLANG_DLL)) return LIBCLANG_BIN_DIR;

	fs.mkdirSync(LIBCLANG_DIR, { recursive: true });
	const archive = path.join(BUILD_TOOLS_DIR, LIBCLANG_ARCHIVE);
	if (!fs.existsSync(archive) || sha256File(archive) !== LIBCLANG_SHA256) {
		console.log(
			`  → libclang 未在 PATH/LIBCLANG_PATH/VS 安装中找到，下载固定版本 ${LIBCLANG_VERSION} / ` +
				`libclang not found on PATH/LIBCLANG_PATH or in VS installations; downloading pinned ${LIBCLANG_VERSION}`,
		);
		downloadFile(LIBCLANG_URL, archive);
	}

	const actualHash = sha256File(archive);
	if (actualHash !== LIBCLANG_SHA256) {
		// 哈希不匹配的压缩包绝不进入解压/执行路径。/
		// An archive whose hash does not match must never reach the
		// extraction/execution path.
		fs.rmSync(archive, { force: true });
		throw new Error(
			`libclang 压缩包 SHA256 不匹配：期望 ${LIBCLANG_SHA256}，实际 ${actualHash} / ` +
				`libclang archive SHA256 mismatch: expected ${LIBCLANG_SHA256}, got ${actualHash}`,
		);
	}

	// wheel 无顶层目录：目标文件夹必须先存在（bsdtar -C 要求），
	// 且整体重建以保证幂等 /
	// Wheels carry no top-level folder: the target directory must exist first
	// (bsdtar -C requires it) and is rebuilt wholesale for idempotency
	fs.rmSync(LIBCLANG_DIR, { recursive: true, force: true });
	fs.mkdirSync(LIBCLANG_DIR, { recursive: true });
	expandZip(archive, LIBCLANG_DIR);
	if (!fs.existsSync(LIBCLANG_DLL)) {
		throw new Error(
			`libclang 解压后未找到 ${LIBCLANG_DLL} / libclang.dll not found after extraction: ${LIBCLANG_DLL}`,
		);
	}
	console.log(`  ✓ libclang ${LIBCLANG_VERSION} → ${LIBCLANG_BIN_DIR}`);
	return LIBCLANG_BIN_DIR;
}

/**
 * 解析 bindgen 需要的 libclang 目录。用户已设置有效 LIBCLANG_PATH 时返回
 * null（尊重用户配置）；否则依次探测系统 LLVM 安装、VS LLVM 组件，都没有
 * 才用便携版下载。与 cmake/nasm 不同，libclang 经 LIBCLANG_PATH 环境变量
 * 传递而非 PATH（clang-sys 的文档化行为）。
 * Resolve the libclang directory bindgen needs. Returns null when the user
 * already set a valid LIBCLANG_PATH (user configuration wins); otherwise
 * probes the system LLVM installation then the VS LLVM component, falling
 * back to the portable download. Unlike cmake/nasm, libclang is passed via
 * the LIBCLANG_PATH environment variable rather than PATH (clang-sys's
 * documented behavior).
 *
 * Params：
 * - {Record<string,string>} env 环境变量对象 / Environment variable object
 * @returns {string|null} libclang.dll 所在目录或 null / libclang.dll directory or null
 */
function libclangBootstrapDir(env) {
	if (process.platform !== "win32" || process.arch !== "x64") return null;
	const existing = env.LIBCLANG_PATH;
	if (existing && fs.existsSync(path.join(existing, "libclang.dll"))) return null;
	const systemLlvm = path.join(process.env.ProgramFiles || "C:\\Program Files", "LLVM", "bin");
	if (fs.existsSync(path.join(systemLlvm, "libclang.dll"))) return systemLlvm;
	const vsBundled = findVsBundledLibclangDir();
	if (vsBundled) return vsBundled;
	return ensureWindowsLibclang();
}

/**
 * 解析当前环境需要 prepend 的便携版 NASM 目录。若宿主/目标不需要 NASM，
 * 或 PATH 已能找到 NASM，则返回 null。
 * Resolve the portable NASM directory that must be prepended for the current
 * environment. Returns null when the host/target does not need NASM or when
 * PATH already provides it.
 *
 * Params：
 * - {Record<string,string>} env 环境变量对象 / Environment variable object
 * @returns {string|null} NASM 目录或 null / NASM directory or null
 */
function nasmBootstrapDir(env) {
	if (!shouldBootstrapNasm(env) || executableOnPath("nasm.exe", env)) return null;
	return ensureWindowsNasm();
}

/**
 * 为 Cargo/CMake 子进程构造带 Windows 构建工具的环境。若 PATH 已提供 NASM、
 * 宿主不是 Windows x64，或目标不需要 NASM，则原样返回合并后的环境。
 * Build the environment for Cargo/CMake child processes with Windows build
 * tools applied. If PATH already provides NASM, the host is not Windows x64,
 * or the target does not need NASM, the merged environment is returned as-is.
 *
 * Params：
 * - {Record<string,string>} [extra] 需要叠加的环境变量 / Extra environment variables
 * @returns {Record<string,string>} 子进程环境变量 / Child-process environment variables
 */
function withWindowsBuildToolsEnv(extra = {}) {
	const env = { ...process.env, ...extra };
	// cmake 与 nasm 均需进入子进程 PATH；顺序无关（二者不互相提供文件）/
	// Both cmake and nasm go onto the child PATH; order is irrelevant
	// (neither provides files for the other)
	const prependDirs = [cmakeBootstrapDir(env), nasmBootstrapDir(env)].filter(Boolean);
	if (prependDirs.length) {
		const key = pathEnvKey(env);
		const prefix = prependDirs.join(path.delimiter);
		env[key] = env[key] ? `${prefix}${path.delimiter}${env[key]}` : prefix;
	}

	// libclang 不走 PATH：bindgen/clang-sys 读 LIBCLANG_PATH。
	// libclangBootstrapDir 仅在用户 LIBCLANG_PATH 已有效时返回 null，
	// 其余情况（未设/无效）都应取探测结果覆盖——无效值留着只会必败。
	// libclang does not go through PATH: bindgen/clang-sys reads LIBCLANG_PATH.
	// libclangBootstrapDir only returns null when the user's LIBCLANG_PATH is
	// already valid; every other case (unset/invalid) should take the probed
	// result as an override — keeping an invalid value is a guaranteed failure.
	const libclangDir = libclangBootstrapDir(env);
	if (libclangDir) {
		env.LIBCLANG_PATH = libclangDir;
	}
	return env;
}

/**
 * 将目录追加到 GitHub Actions 的 `GITHUB_PATH` 文件，使后续步骤能在 PATH
 * 中找到该目录。
 * Append a directory to the GitHub Actions `GITHUB_PATH` file so subsequent
 * steps can find it on PATH.
 *
 * Params：
 * - {string} directory 要追加的目录 / Directory to append
 * @returns {void}
 */
function appendToGitHubPath(directory) {
	if (!process.env.GITHUB_PATH) {
		throw new Error(
			"GITHUB_PATH 未设置，无法追加 PATH / GITHUB_PATH is not set; cannot append to PATH",
		);
	}
	fs.appendFileSync(process.env.GITHUB_PATH, `${directory}\n`, "utf8");
	console.log(
		`  ✓ NASM 目录已加入后续步骤 PATH / NASM directory added to PATH for subsequent steps`,
	);
}

/**
 * 命令行入口。`--github-path` 用于 CI：按需引导便携版 NASM，并把目录写入
 * `GITHUB_PATH`；该模式不会修改当前机器的系统环境变量。
 * CLI entry point. `--github-path` is intended for CI: bootstrap portable NASM
 * when needed and write its directory to `GITHUB_PATH`; it does not modify the
 * machine's system environment variables.
 *
 * Params：
 * - {string[]} args 命令行参数 / Command-line arguments
 * @returns {void}
 */
function main(args) {
	if (args.length === 1 && args[0] === "--github-path") {
		const nasmDir = nasmBootstrapDir({ ...process.env });
		if (nasmDir) {
			appendToGitHubPath(nasmDir);
		} else {
			console.log(
				"  → NASM 已可用或当前目标无需 NASM / NASM is already available or not needed for this target",
			);
		}
		return;
	}

	console.error("Usage: node scripts/windows-build-tools.js --github-path");
	process.exitCode = 1;
}

if (require.main === module) {
	main(process.argv.slice(2));
}

module.exports = {
	withWindowsBuildToolsEnv,
};
