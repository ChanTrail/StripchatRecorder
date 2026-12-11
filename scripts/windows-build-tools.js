/**
 * Windows 构建工具引导 / Windows build-tool bootstrap
 *
 * btls-sys 在 Windows x64 上构建 BoringSSL 时默认启用 NASM 汇编路径；若宿主
 * 机没有安装 NASM，CMake 会以 `No CMAKE_ASM_NASM_COMPILER could be found`
 * 失败。本模块在不改动系统环境的前提下，将固定版本、固定哈希的便携版
 * NASM 下载到 `build_tmp/build-tools/`，并仅为 Cargo/CMake 子进程 prepend PATH。
 *
 * btls-sys enables BoringSSL's NASM assembly path by default when building on
 * Windows x64; without NASM, CMake fails with
 * `No CMAKE_ASM_NASM_COMPILER could be found`. This module downloads a
 * pinned-version, pinned-hash portable NASM copy into `build_tmp/build-tools/`
 * without changing system state, and prepends PATH only for Cargo/CMake child
 * processes.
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
 * 使用 Windows PowerShell 解压 zip 文件。
 * Extract a zip archive with Windows PowerShell.
 *
 * Params：
 * - {string} archive zip 文件路径 / Zip archive path
 * - {string} destination 解压目标目录 / Extraction destination directory
 * @returns {void}
 */
function expandZip(archive, destination) {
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
	const nasmDir = nasmBootstrapDir(env);
	if (!nasmDir) return env;

	const key = pathEnvKey(env);
	env[key] = env[key] ? `${nasmDir}${path.delimiter}${env[key]}` : nasmDir;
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
