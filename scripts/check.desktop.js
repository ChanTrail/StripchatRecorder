#!/usr/bin/env node
/**
 * Desktop 类型检查 / Desktop type check
 *
 * 1. 安装 desktop 依赖
 * 2. vue-tsc --noEmit
 * 3. desktop src-tauri cargo check + clippy
 * 4. 所有模块 cargo check + clippy
 * 5. updater cargo check + clippy
 *
 * Usage: pnpm run check:desktop
 */

"use strict";

const path = require("path");
const {
	ROOT,
	DESKTOP,
	DESKTOP_TARGET,
	NESTED,
	nativeCargoEnv,
	step,
	header,
	run,
	checkModules,
	checkUpdater,
	installDesktop,
} = require("./common");

const DESKTOP_MANIFEST = path.join(ROOT, "desktop", "src-tauri", "Cargo.toml");

const TOTAL = 5;
header(
	"Desktop Check",
	"install · vue-tsc · src-tauri · modules · updater（各含 check + clippy / each with check + clippy）",
);

// ── Step 1: 安装依赖 / Install dependencies ──────────────────────────────────
step(1, TOTAL, "Installing desktop dependencies");
installDesktop();

// ── Step 2: 前端类型检查 / Frontend type check ───────────────────────────────
step(2, TOTAL, "Checking desktop frontend (vue-tsc --noEmit)");
run("pnpm exec vue-tsc --noEmit", { cwd: DESKTOP });

// ── Step 3: Tauri 后端检查 / Tauri backend check ─────────────────────────────
step(3, TOTAL, "Checking desktop backend (cargo check + clippy)");
run(`cargo check --manifest-path "${DESKTOP_MANIFEST}"`, {
	env: nativeCargoEnv({ CARGO_TARGET_DIR: DESKTOP_TARGET }),
});
run(`cargo clippy --manifest-path "${DESKTOP_MANIFEST}" -- -D warnings`, {
	env: nativeCargoEnv({ CARGO_TARGET_DIR: DESKTOP_TARGET }),
});

// ── Step 4: 模块检查 / Modules check ────────────────────────────────────────
step(4, TOTAL, "Checking modules (cargo check + clippy)");
checkModules();

// ── Step 5: updater 检查 / Updater check ─────────────────────────────────────
step(5, TOTAL, "Checking updater (cargo check + clippy)");
checkUpdater();

// ── 完成 / Done ──────────────────────────────────────────────────────────────
const indent = NESTED ? "    " : "";
console.log(`\n${indent}Desktop check passed.`);
