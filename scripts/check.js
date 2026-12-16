#!/usr/bin/env node
/**
 * 检查所有目标的类型/编译错误 / Check all targets for type and compile errors
 *
 * 1. 安装前端依赖
 * 2. 前端 vue-tsc 类型检查
 * 3. 后端 cargo check + clippy
 * 4. 所有模块 cargo check + clippy
 * 5. updater cargo check + clippy
 *
 * Usage: pnpm run check
 */

"use strict";

const {
	FRONTEND,
	NESTED,
	BACKEND_MANIFEST,
	BACKEND_TARGET,
	nativeCargoEnv,
	step,
	header,
	run,
	checkModules,
	checkUpdater,
	checkDl,
	installFrontend,
} = require("./common");

const TOTAL = 5;
header(
	"Check",
	"frontend types · backend · modules · updater（各含 check + clippy / each with check + clippy）",
);

// ── Step 1: 安装依赖 / Install dependencies ──────────────────────────────────
step(1, TOTAL, "Installing frontend dependencies");
installFrontend();

// ── Step 2: 前端 / Frontend ──────────────────────────────────────────────────
step(2, TOTAL, "Checking frontend (vue-tsc)");
run("pnpm exec vue-tsc --noEmit", { cwd: FRONTEND });

// ── Step 3: 后端检查 / Backend check ─────────────────────────────────────────
step(3, TOTAL, "Checking backend (cargo check + clippy)");
run(`cargo check --manifest-path "${BACKEND_MANIFEST}"`, {
	env: nativeCargoEnv({ CARGO_TARGET_DIR: BACKEND_TARGET }),
});
run(`cargo clippy --manifest-path "${BACKEND_MANIFEST}" -- -D warnings`, {
	env: nativeCargoEnv({ CARGO_TARGET_DIR: BACKEND_TARGET }),
});

// ── Step 4: 模块检查 / Modules check ────────────────────────────────────────
step(4, TOTAL, "Checking modules (cargo check + clippy)");
checkModules();

// ── Step 5: updater 检查 / Updater check ─────────────────────────────────────
step(5, TOTAL, "Checking updater (cargo check + clippy)");
checkUpdater();
checkDl();

// ── 完成 / Done ──────────────────────────────────────────────────────────────
const indent = NESTED ? "    " : "";
console.log(`\n${indent}All checks passed.`);
