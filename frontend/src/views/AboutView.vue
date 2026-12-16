<!--
	关于页面 / About Page

	更新信息通过后端 /api/update/info 获取（后端再查 GitHub API）。
	贡献者列表仍直接调 GitHub API（公开无需鉴权）。
	Docker 环境下不显示更新按钮，提示更新 Docker 镜像。
	非 Docker 环境下触发后端下载 zip、解压替换 exe、自动重启；进度通过 SSE 推送。
-->
<script setup lang="ts">
import { ref, onMounted, onUnmounted, computed } from "vue";
import { useI18n } from "vue-i18n";
import { marked } from "marked";
import {
	Bug,
	ExternalLink,
	Scale,
	Users,
	Link,
	RefreshCw,
	ChevronDown,
	ChevronUp,
	Container,
	Download,
	CheckCircle2,
	AlertCircle,
	Loader2,
	Send,
	Wrench,
} from "@lucide/vue";
import { Button } from "@/components/ui/button";
import { call, on } from "@/lib/api";
import { formatSize } from "@/utils/format";

const { t } = useI18n();

const appName = "StripchatRecorder";
const owner = "ChanTrail";
const repo = "StripchatRecorder";
const repoUrl = `https://github.com/${owner}/${repo}`;
const bugsUrl = `${repoUrl}/issues/new`;
const contributorsUrl = `${repoUrl}/graphs/contributors`;
/** Telegram 频道链接 / Telegram channel link */
const tgUrl = "https://t.me/+HzvDUiJ9ewRlMDk1";
/** FFmpeg 构建项目地址 / FFmpeg builds project URL */
const ffmpegBuildsUrl = "https://github.com/ChanTrail/FFmpeg-Builds-Full";
const currentYear = new Date().getFullYear();

// ── GitHub API 贡献者类型 ─────────────────────────────────────────────────
interface GhContributor {
	login: string;
	avatar_url: string;
	html_url: string;
	contributions: number;
}

// ── 后端返回的更新信息类型 ────────────────────────────────────────────────
interface ReleaseInfo {
	latest_version: string;
	release_url: string;
	release_notes: string;
	published_at: string;
	download_url: string | null;
	download_size: number | null;
}
interface UpdateInfo {
	current_version: string;
	platform: string;
	is_docker: boolean;
	is_beta: boolean;
	release: ReleaseInfo | null;
	asset_names: string[];
}

// ── 后端推送的进度事件类型（与 Rust UpdateProgress serde tag 对应）────────
type UpdateProgressState =
	| { state: "idle" }
	| {
			state: "downloading";
			downloaded: number;
			total: number;
			pct: number | null;
			speed: number;
	  }
	| { state: "installing"; extracted: number; total: number; pct: number | null }
	| { state: "done" }
	| { state: "error"; message: string };

// ── 状态 ──────────────────────────────────────────────────────────────────
const updateInfo = ref<UpdateInfo | null>(null);
const updateLoading = ref(false);
const updateError = ref(false);
const changelogExpanded = ref(false);
const updateProgress = ref<UpdateProgressState>({ state: "idle" });

const contributors = ref<GhContributor[]>([]);
const contributorsLoading = ref(true);
const contributorsError = ref(false);

const licenseName = ref<string | null>(null);

// ── 开发模式测试开关 / Dev-mode test toggle ──────────────────────────────
/** 点击版本号 5 次激活，强制显示更新 UI 以便测试 */
const forceShowUpdate = ref(false);
let tapCount = 0;
let tapTimer: ReturnType<typeof setTimeout> | null = null;
function onVersionTap() {
	tapCount++;
	if (tapTimer) clearTimeout(tapTimer);
	tapTimer = setTimeout(() => {
		tapCount = 0;
	}, 1500);
	if (tapCount >= 5) {
		forceShowUpdate.value = !forceShowUpdate.value;
		tapCount = 0;
	}
}

// ── 计算属性 ──────────────────────────────────────────────────────────────

/**
 * 语义化版本比较：latest > current 时返回 true。
 * 剥除 -beta 等预发布后缀后只比较 major.minor.patch 数字部分，从左到右逐段比较。
 */
function semverGt(latest: string, current: string): boolean {
	const parse = (v: string) =>
		v
			.split("-")[0]
			.split(".")
			.map((n) => parseInt(n, 10));
	const [la, lb, lc] = parse(latest);
	const [ca, cb, cc] = parse(current);
	if ([la, lb, lc, ca, cb, cc].some(isNaN)) return latest !== current;
	if (la !== ca) return la > ca;
	if (lb !== cb) return lb > cb;
	return lc > cc;
}

const hasUpdate = computed(() => {
	if (forceShowUpdate.value) return true;
	if (!updateInfo.value?.release) return false;
	return semverGt(updateInfo.value.release.latest_version, updateInfo.value.current_version);
});

const currentVersion = computed(() => updateInfo.value?.current_version ?? __APP_VERSION__);

/** 拆分版本号的预发布后缀（如 -beta），用于徽章展示 / Splits the prerelease suffix (e.g. -beta) off the version for badge display */
const versionParts = computed(() => {
	const [base, ...rest] = currentVersion.value.split("-");
	return { base, suffix: rest.join("-") };
});

/** 展开的更新日志是否实际可见（驱动加宽布局）/ Whether the expanded changelog is actually shown (drives the widened layout) */
const changelogVisible = computed(
	() => changelogExpanded.value && !!updateInfo.value?.release?.release_notes,
);

/**
 * 切换更新日志展开态。
 * 布局为纯流内两栏（左 1/3 logo / 右 2/3 内容），展开收起只改变右栏内容
 * 高度，卡片内 grid-rows 过渡负责平滑——无需旧版 fixed/grid 布局那套
 * FLIP 位移补偿。
 * Toggles the changelog. The layout is plain in-flow two-column (left 1/3 logo,
 * right 2/3 content); expanding only changes the right column's height and the
 * card's inner grid-rows transition handles the smoothing — no need for the
 * FLIP compensation the old fixed/grid layout required.
 */
function toggleChangelog() {
	changelogExpanded.value = !changelogExpanded.value;
}

/** 将 release_notes Markdown 转为 HTML，供 v-html 渲染 */
const changelogHtml = computed(() => {
	const notes = updateInfo.value?.release?.release_notes;
	if (!notes) return null;
	return marked(notes) as string;
});

// ── API ───────────────────────────────────────────────────────────────────
const GH_API = `https://api.github.com/repos/${owner}/${repo}`;

async function fetchUpdateInfo() {
	updateLoading.value = true;
	updateError.value = false;
	changelogExpanded.value = false;
	try {
		updateInfo.value = await call<UpdateInfo>("get_update_info");
		// 同步拉取当前进度（SSE 重连后恢复）
		const status = await call<UpdateProgressState>("get_update_status");
		updateProgress.value = status;
	} catch {
		updateError.value = true;
	} finally {
		updateLoading.value = false;
	}
}

async function fetchContributors() {
	contributorsLoading.value = true;
	contributorsError.value = false;
	try {
		const res = await fetch(`${GH_API}/contributors?per_page=20&anon=false`, {
			headers: { Accept: "application/vnd.github+json" },
		});
		if (!res.ok) throw new Error(`${res.status}`);
		contributors.value = (await res.json()) as GhContributor[];
	} catch {
		contributorsError.value = true;
	} finally {
		contributorsLoading.value = false;
	}
}

async function fetchLicense() {
	try {
		const res = await fetch(`${GH_API}/license`, {
			headers: { Accept: "application/vnd.github+json" },
		});
		if (!res.ok) return;
		const data = (await res.json()) as { license: { spdx_id: string; name: string } };
		licenseName.value = data.license?.spdx_id ?? data.license?.name ?? null;
	} catch {
		// 静默失败
	}
}

/** 触发后端下载+安装，进度通过 SSE update-progress 回传 */
async function startUpdate() {
	const url = updateInfo.value?.release?.download_url;
	if (!url) return;
	// 初始状态 pct=0，进度条从 0 开始
	updateProgress.value = { state: "downloading", downloaded: 0, total: 0, pct: 0, speed: 0 };
	try {
		await call("start_update_download", { download_url: url });
	} catch (e) {
		updateProgress.value = { state: "error", message: String(e) };
	}
}

// ── SSE 订阅 ──────────────────────────────────────────────────────────────
let unlistenProgress: (() => void) | null = null;

onMounted(async () => {
	fetchUpdateInfo();
	fetchContributors();
	fetchLicense();
	unlistenProgress = await on("update-progress", (payload) => {
		updateProgress.value = payload as UpdateProgressState;
	});
});

onUnmounted(() => {
	unlistenProgress?.();
});
</script>

<template>
	<div class="flex flex-col min-h-full items-center">
		<header class="w-full bg-background sticky top-0 z-20 px-6 border-b shrink-0 pt-6 pb-3">
			<h1 class="text-xl font-bold mb-0.5">{{ t("about.title") }}</h1>
			<p class="text-sm text-muted-foreground h-5"></p>
		</header>

		<!-- 主体两栏版心：w-4/5 居中于页面（根容器 items-center），内部左 1/4 logo / 右侧内容。桌面端两栏均为 sticky 自撑高栏——内容不足一屏时各自垂直居中、不随滚动；展开更新日志后右栏被内容撑高、min-h 不再约束，长内容可正常滚动阅读而 logo 保持视口内居中。移动端纵向堆叠 logo 居顶。sticky 的 top/min-height 扣除 header 实测高（标题 text-xl 28px + mb-0.5 2px + 占位行 h-5 20px + pt-6 24px + pb-3 12px + border 1px ≈ 87px）/ Two-column body centered as a measure: w-4/5 centered on the page (via the root containers items-center), with a 1/4 logo pane on the left and content on the right. On desktop both columns are sticky full-height panes — sub-viewport content centers vertically in each and does not scroll; once the expanded changelog stretches the right column beyond min-h, the long content scrolls normally while the logo stays centered in the viewport. On mobile everything stacks with the logo on top. The sticky top/min-height subtracts the headers measured height (28px title + 2px margin + 20px placeholder line + 24px pt + 12px pb + 1px border ≈ 87px) -->
		<div class="w-4/5 flex flex-col md:flex-row flex-1">
			<!-- 左栏：logo 区占主体 1/4 宽，图标+标题+版本在其中居中；内容恒定矮小故用固定高 md:h / Left column: the logo pane takes 1/4 of the body width with the icon, title and version centered inside; its content is constantly short, hence the fixed md:h -->
			<div
				class="md:w-1/4 shrink-0 flex flex-col items-center justify-center gap-4 px-6 py-12 md:self-start md:sticky md:top-[87px] md:h-[calc(100svh-87px)]"
			>
				<img
					src="/icon.png"
					:alt="appName"
					class="w-24 h-24 rounded-2xl shadow-lg select-none transition-transform duration-300 hover:scale-105"
				/>
				<div class="text-center">
					<h2 class="text-2xl font-bold">{{ appName }}</h2>
					<p
						class="text-sm text-muted-foreground mt-1 cursor-default select-none flex items-center justify-center gap-1.5"
						@click="onVersionTap"
					>
						{{ t("about.version") }} {{ versionParts.base }}
						<span
							v-if="versionParts.suffix"
							class="px-1.5 py-px rounded-md text-[10px] font-semibold uppercase tracking-wide bg-amber-500/15 text-amber-600 dark:text-amber-400 border border-amber-500/30"
							>{{ versionParts.suffix }}</span
						>
					</p>
					<p class="text-xs text-muted-foreground mt-0.5">
						{{ t("about.copyright") }} © {{ currentYear }} ChanTrail
					</p>
					<!-- 测试模式激活时显示 / Shown when test mode is active -->
					<button
						v-if="forceShowUpdate"
						class="mt-2 text-xs px-2 py-0.5 rounded border border-dashed border-green-500 text-green-600 dark:text-green-400"
						@click="forceShowUpdate = false"
					>
						✓ force update · click to disable
					</button>
				</div>
			</div>

			<!-- 右栏：版本更新区+链接区。与左栏同款 sticky 居中——收起态（不足一屏）视觉等同固定高居中、左右对称不随滚动；md:min-h 而非 md:h 是刻意的工程修正：展开更新日志后内容远超一屏，固定高会把溢出部分锁死在视口外永远无法滚动阅读，min-h 则让容器被内容撑开、长内容正常滚动 / Right column: updates and links sections. Same sticky centering as the logo pane — in the collapsed state (sub-viewport) it visually equals fixed-height centering, symmetric with the logo and scroll-free; md:min-h instead of md:h is a deliberate engineering fix: with the changelog expanded the content far exceeds one screen, and a fixed height would lock the overflow outside the viewport with no way to scroll to it, while min-h lets the container stretch so long content scrolls normally -->
			<div
				class="w-full flex flex-col items-center justify-center gap-4 px-6 py-12 md:self-start md:sticky md:top-[87px] md:min-h-[calc(100svh-87px)]"
			>
				<!-- ── 链接区：视觉排在版本更新之后 / Links section — visually ordered after the updates section ── -->
				<div class="flex flex-col gap-2 order-2 w-full max-w-[52rem] mx-auto">
					<p
						class="text-xs font-semibold uppercase tracking-widest text-muted-foreground mb-1"
					>
						{{ t("about.links") }}
					</p>

					<a
						:href="repoUrl"
						target="_blank"
						rel="noopener noreferrer"
						class="flex items-center justify-between gap-3 rounded-lg border px-4 py-3 text-sm hover:bg-muted/50 transition-colors"
					>
						<div class="flex items-center gap-2.5">
							<Link class="size-4 shrink-0 text-muted-foreground" />
							<span>{{ t("about.github") }}</span>
						</div>
						<ExternalLink class="size-3.5 text-muted-foreground shrink-0" />
					</a>

					<a
						:href="ffmpegBuildsUrl"
						target="_blank"
						rel="noopener noreferrer"
						class="flex items-center justify-between gap-3 rounded-lg border px-4 py-3 text-sm hover:bg-muted/50 transition-colors"
					>
						<div class="flex items-center gap-2.5">
							<Wrench class="size-4 shrink-0 text-muted-foreground" />
							<span>{{ t("about.ffmpegBuilds") }}</span>
						</div>
						<ExternalLink class="size-3.5 text-muted-foreground shrink-0" />
					</a>

					<a
						:href="`${repoUrl}/blob/main/LICENSE`"
						target="_blank"
						rel="noopener noreferrer"
						class="flex items-center justify-between gap-3 rounded-lg border px-4 py-3 text-sm hover:bg-muted/50 transition-colors"
					>
						<div class="flex items-center gap-2.5">
							<Scale class="size-4 shrink-0 text-muted-foreground" />
							<span>{{ t("about.license") }}</span>
						</div>
						<span class="text-xs text-muted-foreground">
							{{ licenseName ?? t("about.licenseValue") }}
						</span>
					</a>

					<div class="rounded-lg border px-4 py-3 flex flex-col gap-3">
						<a
							:href="contributorsUrl"
							target="_blank"
							rel="noopener noreferrer"
							class="flex items-center justify-between gap-3 text-sm hover:text-foreground transition-colors"
						>
							<div class="flex items-center gap-2.5">
								<Users class="size-4 shrink-0 text-muted-foreground" />
								<span>{{ t("about.contributors") }}</span>
							</div>
							<ExternalLink class="size-3.5 text-muted-foreground shrink-0" />
						</a>
						<div v-if="contributorsLoading" class="flex gap-2 flex-wrap">
							<div
								v-for="i in 5"
								:key="i"
								class="w-8 h-8 rounded-full bg-muted animate-pulse"
							/>
						</div>
						<div v-else-if="contributorsError" class="text-xs text-muted-foreground">
							{{ t("about.contributorsFailed") }}
						</div>
						<div v-else class="flex gap-1.5 flex-wrap">
							<a
								v-for="c in contributors"
								:key="c.login"
								:href="c.html_url"
								target="_blank"
								rel="noopener noreferrer"
								:title="`${c.login} (${c.contributions})`"
								class="block rounded-full ring-2 ring-transparent hover:ring-ring transition-all"
							>
								<img
									:src="c.avatar_url"
									:alt="c.login"
									class="w-8 h-8 rounded-full"
									loading="lazy"
								/>
							</a>
						</div>
					</div>

					<a
						:href="bugsUrl"
						target="_blank"
						rel="noopener noreferrer"
						class="flex items-center justify-between gap-3 rounded-lg border px-4 py-3 text-sm hover:bg-muted/50 transition-colors"
					>
						<div class="flex items-center gap-2.5">
							<Bug class="size-4 shrink-0 text-muted-foreground" />
							<span>{{ t("about.reportBug") }}</span>
						</div>
						<ExternalLink class="size-3.5 text-muted-foreground shrink-0" />
					</a>

					<a
						:href="tgUrl"
						target="_blank"
						rel="noopener noreferrer"
						class="flex items-center justify-between gap-3 rounded-lg border px-4 py-3 text-sm hover:bg-muted/50 transition-colors"
					>
						<div class="flex items-center gap-2.5">
							<Send class="size-4 shrink-0 text-muted-foreground" />
							<span>{{ t("about.telegram") }}</span>
						</div>
						<ExternalLink class="size-3.5 text-muted-foreground shrink-0" />
					</a>
				</div>

				<!-- ── 版本更新区：视觉排在首位 / Updates section — visually ordered first ── -->
				<div class="flex flex-col gap-2 order-1 w-full max-w-[52rem] mx-auto">
					<p
						class="text-xs font-semibold uppercase tracking-widest text-muted-foreground mb-1"
					>
						{{ t("about.updates") }}
					</p>

					<div class="rounded-lg border overflow-hidden">
						<!-- 加载中 -->
						<div
							v-if="updateLoading"
							class="flex items-center gap-2 px-4 py-3 text-sm text-muted-foreground"
						>
							<RefreshCw class="size-4 animate-spin shrink-0" />
							<span>{{ t("about.updateChecking") }}</span>
						</div>

						<!-- 获取失败 -->
						<div
							v-else-if="updateError"
							class="flex items-center justify-between gap-3 px-4 py-3"
						>
							<span class="text-sm text-muted-foreground">{{
								t("about.updateFailed")
							}}</span>
							<Button variant="outline" size="sm" @click="fetchUpdateInfo">
								<RefreshCw class="size-3.5 mr-1.5" />
								{{ t("about.updateRetry") }}
							</Button>
						</div>

						<!-- 已加载 -->
						<template v-else-if="updateInfo">
							<!-- 头部行：移动端有更新时纵向排列（版本信息在上，更新日志/开始更新按钮整宽排下），md+ 恢复横向 / Header row: on mobile with an update available it stacks vertically (version info on top, changelog/start-update buttons full-width below); md+ restores the horizontal layout -->
							<div
								class="flex gap-3 px-4 py-3"
								:class="
									hasUpdate && updateInfo.release
										? 'flex-col md:flex-row md:items-center md:justify-between'
										: 'items-center justify-between'
								"
							>
								<template v-if="hasUpdate && updateInfo.release">
									<div class="flex flex-col gap-0.5">
										<span class="text-sm font-medium text-foreground">
											{{
												t("about.updateAvailable", {
													version: updateInfo.release.latest_version,
												})
											}}
										</span>
										<span class="text-xs text-muted-foreground">
											{{
												new Date(
													updateInfo.release.published_at,
												).toLocaleDateString()
											}}
										</span>
									</div>
								</template>
								<template v-else>
									<!-- 强制模式下 release 缺失意味着拉取失败而非无更新 / In force mode a missing release means the fetch failed, not "up to date" -->
									<span class="text-sm text-muted-foreground">{{
										forceShowUpdate
											? t("about.updateFailed")
											: t("about.updateNone")
									}}</span>
								</template>

								<!-- 移动端有更新时按钮纵向排列（整宽堆叠），md+ 恢复横向 / Buttons stack vertically (full-width) on mobile when an update is available; md+ restores the horizontal row -->
								<div
									class="flex gap-2 shrink-0"
									:class="
										hasUpdate && updateInfo.release
											? 'flex-col md:flex-row md:items-center'
											: 'items-center'
									"
								>
									<!-- 展开日志 -->
									<Button
										v-if="hasUpdate && updateInfo.release"
										variant="ghost"
										size="sm"
										class="text-muted-foreground"
										@click="toggleChangelog"
									>
										<component
											:is="changelogExpanded ? ChevronUp : ChevronDown"
											class="size-3.5 mr-1"
										/>
										{{ t("about.changelog") }}
									</Button>

									<!-- 刷新（已最新） -->
									<Button
										v-if="!hasUpdate"
										variant="outline"
										size="sm"
										@click="fetchUpdateInfo"
									>
										<RefreshCw class="size-3.5 mr-1.5" />
										{{ t("about.updateCheck") }}
									</Button>

									<!-- Docker 提示 -->
									<template v-if="updateInfo.is_docker">
										<span
											v-if="hasUpdate"
											class="flex items-center gap-1.5 text-xs text-muted-foreground bg-muted rounded-md px-2.5 py-1.5"
										>
											<Container class="size-3.5 shrink-0" />
											{{ t("about.dockerUpdateHint") }}
										</span>
									</template>

									<!-- 非 Docker 更新操作区 -->
									<template v-else-if="hasUpdate && updateInfo.release">
										<!-- 空闲 -->
										<template v-if="updateProgress.state === 'idle'">
											<Button
												v-if="updateInfo.release.download_url"
												size="sm"
												class="bg-green-600 hover:bg-green-700 text-white"
												@click="startUpdate"
											>
												<Download class="size-3.5 mr-1.5" />
												{{ t("about.updateStart") }}
											</Button>
											<a
												v-else
												:href="updateInfo.release.release_url"
												target="_blank"
												rel="noopener noreferrer"
											>
												<Button variant="outline" size="sm">
													<ExternalLink class="size-3.5 mr-1.5" />
													{{ t("about.viewOnGitHub") }}
												</Button>
											</a>
										</template>

										<!-- 下载中 -->
										<span
											v-else-if="updateProgress.state === 'downloading'"
											class="text-xs text-muted-foreground flex items-center gap-1"
										>
											<Loader2 class="size-3.5 animate-spin" />
											{{ t("about.downloading") }}
										</span>

										<!-- 安装中 -->
										<span
											v-else-if="updateProgress.state === 'installing'"
											class="text-xs text-muted-foreground flex items-center gap-1"
										>
											<Loader2 class="size-3.5 animate-spin" />
											{{ t("about.installing") }}
										</span>

										<!-- 出错：重试 -->
										<Button
											v-else-if="updateProgress.state === 'error'"
											variant="outline"
											size="sm"
											@click="startUpdate"
										>
											<RefreshCw class="size-3.5 mr-1.5" />
											{{ t("about.updateRetry") }}
										</Button>
									</template>
								</div>
							</div>

							<!-- 下载进度条 -->
							<div
								v-if="
									updateProgress.state === 'downloading' && !updateInfo.is_docker
								"
								class="px-4 pb-3"
							>
								<div class="w-full h-1.5 bg-muted rounded-full overflow-hidden">
									<div
										class="h-full bg-green-600 rounded-full transition-all duration-300"
										:class="updateProgress.pct === null ? 'animate-pulse' : ''"
										:style="{ width: `${updateProgress.pct ?? 0}%` }"
									/>
								</div>
								<p
									class="mt-1 flex min-h-4 items-baseline justify-between text-xs tabular-nums text-muted-foreground"
								>
									<!-- 左：字节量 · 瞬时速度；右：百分比——与 FFmpeg 下载一致 /
									Left: bytes · instantaneous speed; right: percentage —
									consistent with the FFmpeg download -->
									<span>
										{{
											updateProgress.total > 0
												? `${formatSize(updateProgress.downloaded)} / ${formatSize(updateProgress.total)}`
												: formatSize(updateProgress.downloaded)
										}}<template v-if="updateProgress.speed > 0">
											· {{ formatSize(updateProgress.speed) }}/s</template
										>
									</span>
									<span v-if="updateProgress.pct !== null"
										>{{ updateProgress.pct }}%</span
									>
								</p>
							</div>

							<!-- 安装中提示 -->
							<div
								v-if="updateProgress.state === 'installing'"
								class="border-t px-4 py-3"
							>
								<div class="flex items-center gap-2 text-sm text-muted-foreground">
									<Loader2 class="size-4 shrink-0 animate-spin" />
									{{ t("about.installingHint") }}
								</div>
								<!-- 解压进度条与字节行（与下载同款布局）/
								Extraction progress bar and byte row (same layout as download) -->
								<div
									class="mt-2 w-full h-1.5 bg-muted rounded-full overflow-hidden"
								>
									<div
										class="h-full bg-green-600 rounded-full transition-all duration-300"
										:class="updateProgress.pct === null ? 'animate-pulse' : ''"
										:style="{ width: `${updateProgress.pct ?? 0}%` }"
									/>
								</div>
								<p
									v-if="updateProgress.total > 0"
									class="mt-1 flex min-h-4 items-baseline justify-between text-xs tabular-nums text-muted-foreground"
								>
									<span>
										{{
											updateProgress.total > 0
												? `${formatSize(updateProgress.extracted)} / ${formatSize(updateProgress.total)}`
												: formatSize(updateProgress.extracted)
										}}
									</span>
									<span v-if="updateProgress.pct !== null"
										>{{ updateProgress.pct }}%</span
									>
								</p>
							</div>

							<!-- 完成/重启 -->
							<div
								v-if="updateProgress.state === 'done'"
								class="border-t px-4 py-3 flex flex-col gap-1.5"
							>
								<div
									class="flex items-center gap-2 text-sm text-green-600 dark:text-green-400 font-medium"
								>
									<CheckCircle2 class="size-4 shrink-0" />
									{{ t("about.updateDone") }}
								</div>
								<p class="text-xs text-muted-foreground">
									{{ t("about.updateDoneHint") }}
								</p>
							</div>

							<!-- 错误详情 -->
							<div
								v-if="updateProgress.state === 'error'"
								class="border-t px-4 py-3 flex items-start gap-2 text-sm text-destructive"
							>
								<AlertCircle class="size-4 shrink-0 mt-0.5" />
								<span>{{
									t("about.updateError", { message: updateProgress.message })
								}}</span>
							</div>

							<!-- 无 asset 提示 -->
							<div
								v-if="
									hasUpdate &&
									updateInfo.release &&
									!updateInfo.release.download_url &&
									!updateInfo.is_docker
								"
								class="border-t px-4 py-3"
							>
								<p class="text-xs text-muted-foreground">
									{{ t("about.downloadNoAsset") }}
								</p>
								<!-- force 模式下显示 asset 列表，方便排查命名问题 -->
								<div
									v-if="forceShowUpdate && updateInfo.asset_names.length > 0"
									class="mt-2 space-y-0.5"
								>
									<p class="text-xs text-muted-foreground/60">
										platform: {{ updateInfo.platform }}
									</p>
									<p class="text-xs text-muted-foreground/60">assets:</p>
									<p
										v-for="name in updateInfo.asset_names"
										:key="name"
										class="text-xs font-mono text-muted-foreground/60 pl-2"
									>
										{{ name }}
									</p>
								</div>
							</div>

							<!-- 展开的更新日志：grid-rows 0fr→1fr 高度过渡——卡片只向下平滑长高，非瞬间出现 / Expanded changelog: grid-rows 0fr→1fr height transition — the card grows downward smoothly instead of popping in -->
							<div
								class="grid transition-[grid-template-rows] duration-700 ease-in-out"
								:class="changelogVisible ? 'grid-rows-[1fr]' : 'grid-rows-[0fr]'"
							>
								<div class="overflow-hidden min-h-0">
									<div
										v-if="updateInfo.release?.release_notes"
										class="border-t px-4 py-3"
									>
										<div
											class="text-xs leading-relaxed overflow-x-hidden [&_h1]:text-sm [&_h1]:font-bold [&_h1]:mt-3 [&_h1]:mb-1.5 [&_h2]:text-sm [&_h2]:font-semibold [&_h2]:mt-3 [&_h2]:mb-1.5 [&_h3]:text-xs [&_h3]:font-semibold [&_h3]:mt-2 [&_h3]:mb-1 [&_p]:my-1.5 [&_p]:text-muted-foreground [&_ul]:my-1.5 [&_ul]:pl-4 [&_ul]:list-disc [&_ol]:my-1.5 [&_ol]:pl-4 [&_ol]:list-decimal [&_li]:my-0.5 [&_li]:text-muted-foreground [&_code]:bg-muted [&_code]:px-1 [&_code]:rounded [&_code]:text-xs [&_code]:font-mono [&_pre]:bg-muted [&_pre]:p-2 [&_pre]:rounded [&_pre]:overflow-x-auto [&_pre]:my-1.5 [&_a]:text-primary [&_a]:underline [&_a]:underline-offset-2 [&_hr]:border-border [&_hr]:my-2 [&_table]:my-1.5 [&_table]:block [&_table]:overflow-x-auto [&_table]:border-spacing-0 [&_th]:px-2 [&_th]:py-1 [&_th]:text-left [&_th]:font-semibold [&_th]:text-foreground [&_th]:border-b [&_th]:border-border [&_th]:whitespace-nowrap [&_td]:px-2 [&_td]:py-1 [&_td]:align-top [&_td]:text-muted-foreground [&_td_a]:whitespace-nowrap [&_td_code]:whitespace-nowrap [&_img]:max-w-full [&>*:first-child]:mt-0"
											v-html="changelogHtml"
										/>
										<a
											:href="updateInfo.release.release_url"
											target="_blank"
											rel="noopener noreferrer"
											class="mt-2 text-xs flex items-center gap-1 text-muted-foreground hover:text-foreground transition-colors"
										>
											{{ t("about.viewOnGitHub") }}
											<ExternalLink class="size-3 shrink-0" />
										</a>
									</div>
								</div>
							</div>
						</template>
					</div>
				</div>
			</div>
			<!-- end grid -->
		</div>
	</div>
</template>
