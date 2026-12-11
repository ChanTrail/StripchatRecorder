<!--
    应用设置页面 / Application Settings View

    提供录制器的全局配置界面，包括：
    - TS 流输出目录（支持系统目录选择器）
    - 最大并发录制数、轮询间隔
    - 网络代理：API 代理、Stripchat 镜像站、CDN 代理
    - Mouflon HLS 解密密钥管理（pkey/pdkey 对）

    大多数设置在失焦或按回车时自动保存；
    部分设置（轮询间隔、并发数）通过 watch 自动保存。
    支持多客户端实时同步：其他客户端修改设置时自动更新表单。

    Provides global recorder configuration UI including:
    - TS stream output directory (with system directory picker)
    - Max concurrent recordings, poll interval
    - Network proxies: API proxy, Stripchat mirror, CDN proxy
    - Mouflon HLS decryption key management (pkey/pdkey pairs)

    Most settings auto-save on blur or Enter key;
    some settings (poll interval, concurrency) auto-save via watch.
    Supports real-time multi-client sync: form updates when another client changes settings.
-->
<script setup lang="ts">
import { onMounted, onUnmounted, reactive, ref, watch, nextTick, computed } from "vue";
import { call, on } from "@/lib/api";
import { useSettingsStore, type Settings, type MouflonKeysStore } from "../stores/settings";
import { useSystemStore } from "../stores/system";
import { useAuthStore } from "../stores/auth";
import { useNotify } from "../composables/useNotify";
import { useMobileLayout } from "../composables/useMobileLayout";
import { useRouter } from "vue-router";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Switch } from "@/components/ui/switch";
import SchemeUrlInput from "@/components/SchemeUrlInput.vue";
import DurationHmsInput from "@/components/DurationHmsInput.vue";
import FFmpegDownloadChoiceDialog from "@/components/FFmpegDownloadChoiceDialog.vue";
import { requestFFmpegDownload } from "@/composables/useFFmpegDownload";
import {
	NumberField,
	NumberFieldContent,
	NumberFieldDecrement,
	NumberFieldIncrement,
	NumberFieldInput,
} from "@/components/ui/number-field";
import { useI18n } from "vue-i18n";
import { loadLocaleFromServer } from "@/i18n";
import { useModuleLocaleStore } from "@/stores/moduleLocale";
import { useLocalesStore } from "@/stores/locales";
import {
	Select,
	SelectContent,
	SelectItem,
	SelectTrigger,
	SelectValue,
} from "@/components/ui/select";
import { RadioGroup, RadioGroupItem } from "@/components/ui/radio-group";
import {
	Dialog,
	DialogContent,
	DialogHeader,
	DialogTitle,
	DialogDescription,
	DialogFooter,
} from "@/components/ui/dialog";
import { useDirectoryBrowser } from "@/composables/useDirectoryBrowser";
import { FolderOpen, Eye, EyeOff, Check, Loader2, Download } from "@lucide/vue";

const store = useSettingsStore();
const systemStore = useSystemStore();
const { toast, confirm } = useNotify();
/** 移动端（UA 判定）下字段行上下堆叠 / UA-detected mobile: stack field rows vertically */
const { isMobile } = useMobileLayout();
const { t, locale } = useI18n();
const moduleLocaleStore = useModuleLocaleStore();
const localesStore = useLocalesStore();
const authStore = useAuthStore();
const router = useRouter();

const resolutionDirections = ["lower", "higher"] as const;

/** 可选的首选视频编码：value 即请求中 preferredVideoCodec 的取值，label 为界面显示名
 * Selectable preferred video codecs: value is what goes into the preferredVideoCodec request
 * parameter, label is the display name */
const videoCodecs = [
	{ value: "h264", label: "H.264" },
	{ value: "H265", label: "H.265" },
	{ value: "AV1", label: "AV1" },
] as const;

/** 下拉框当前值：不区分大小写匹配设置里的编码，空或不认识的值显示为"默认"
 * (SelectItem 的 value 不能为空串，故用 "default" 表示未指定)
 * Current dropdown value: matches the stored codec case-insensitively; empty or unknown shows
 * as "default" (a SelectItem value cannot be an empty string, so "default" stands for unspecified) */
const codecSelectValue = computed(() => {
	const stored = (form.preferred_codec ?? "").trim().toLowerCase();
	return videoCodecs.find((c) => c.value.toLowerCase() === stored)?.value ?? "default";
});

/** 可用语言列表（从共享 store 读取，由 App.vue 统一维护）
 * Available locales (from shared store, maintained by App.vue) */
// 直接使用 store 的 ref，保持响应式；不能赋给普通变量（会丢失响应式）
// Use the store's ref directly to keep reactivity; assigning to a plain variable breaks it

async function setLocale(lang: string) {
	// 先加载消息，再切换 locale，避免 vue-i18n 在消息就绪前以 fallback 语言渲染
	// Load messages first, then switch locale to avoid vue-i18n rendering with fallback
	const { modules: moduleLocales, warning } = await loadLocaleFromServer(lang);
	locale.value = lang;
	localStorage.setItem("locale", lang);
	// 将语言写入 settings 持久化（标题栏指示）/ Persist language to settings (header indicator)
	form.language = lang;
	await saveWithIndicator();
	moduleLocaleStore.setLocales(lang, moduleLocales);
	if (warning) {
		toast(
			t("settings.localeFileInvalid", { file: `${lang}.json` }) + ": " + warning,
			"warning",
		);
	}
}

/** 表单响应式数据（与 store.settings 保持同步）。
 *  初始值直接展开 store 当前设置：已加载过（SPA 内再次进入本页）时首帧
 *  即是真实值，不会先以硬编码默认值绘制再跳变（如开关从开跳到关）；
 *  未加载时等同于原硬编码默认值（store 初始对象），且此时模板门控
 *  （!store.loaded）保证表单根本不渲染 /
 * Reactive form data (synced with store.settings). Initial values spread
 * directly from the store's current settings: when they were already loaded
 * (re-entering this page within the SPA) the very first frame carries real
 * values instead of painting hardcoded defaults that then visibly flip (e.g.
 * a switch jumping from on to off); when unloaded this is equivalent to the
 * old hardcoded defaults (the store's initial object), and the template gate
 * (!store.loaded) keeps the form unrendered in that state anyway */
const form = reactive<Settings>({ ...store.settings });

// 保存各代理字段的原始值，用于检测是否有实际变更
// Store original values for proxy fields to detect actual changes
const originalOutputDir = ref("");
const originalApiProxy = ref<string | null>(null);
const originalCdnProxy = ref<string | null>(null);
const originalScMirror = ref<string | null>(null);
const originalMouflonSyncUrl = ref<string | null>(null);
const originalMouflonSyncToken = ref<string | null>(null);
const originalCommunityProxy = ref<string | null>(null);
const originalCommunityMirror = ref<string | null>(null);
const originalCgfProxy = ref<string | null>(null);
const originalScBrowseProxy = ref<string | null>(null);
const originalScBrowseMirror = ref<string | null>(null);
/** 是否已完成初始化（防止初始化时触发自动保存）/ Whether initialization is complete (prevents auto-save during init) */
let initialized = false;

const unlisteners: (() => void)[] = [];

onMounted(async () => {
	await store.initListeners();
	// 系统信息探测改非阻塞：其结果只喂并发上限等辅助展示且自身响应式，
	// 若与 fetchSettings 一起 await，它的网络往返会在 loading=false 与
	// Object.assign 之间撑开宏任务间隙——浏览器得以先以默认值绘制表单，
	// 再在赋值后跳变（开关肉眼可见地从开跳到关）/
	// System-info probing is now non-blocking: its result only feeds auxiliary
	// displays like the concurrency cap and is itself reactive. Awaiting it
	// together with fetchSettings would stretch a macrotask gap between
	// loading=false and Object.assign — letting the browser paint the form
	// with default values first, then flip (a switch visibly jumping from on
	// to off)
	void systemStore.fetchSystemInfo();
	// 拉取失败时：从未成功加载过则停在加载态并提示——绝不能以默认值渲染
	// 表单，否则用户一次保存就会把真实配置覆盖成默认值；若已有上次成功
	// 加载的真实值（SPA 内再次进入），则降格为后台刷新失败，表单继续可用 /
	// On fetch failure: if nothing was ever loaded, stay in the loading state
	// and toast — rendering the form with default values is never acceptable,
	// because a single save would overwrite the real configuration with those
	// defaults; if a previous successful load exists (re-entering within the
	// SPA), degrade to a background-refresh failure and keep the form usable
	try {
		await store.fetchSettings();
	} catch (e) {
		toast(t("settings.loadFailed") + ": " + String(e), "error");
		if (!store.loaded) return;
	}
	// 紧跟 fetch 完成后同步表单，不给浏览器留出以默认值绘制的间隙 /
	// Populate the form immediately after the fetch completes, leaving no gap
	// for the browser to paint default values
	Object.assign(form, store.settings);
	originalOutputDir.value = form.output_dir;
	originalApiProxy.value = form.api_proxy_url;
	originalCdnProxy.value = form.cdn_proxy_url;
	originalScMirror.value = form.sc_mirror_url;
	originalMouflonSyncUrl.value = form.mouflon_sync_url;
	originalMouflonSyncToken.value = form.mouflon_sync_token;
	originalCommunityProxy.value = form.community_proxy_url;
	originalCommunityMirror.value = form.community_mirror_url;
	originalCgfProxy.value = form.cgf_proxy_url;
	originalScBrowseProxy.value = form.sc_browse_proxy_url;
	originalScBrowseMirror.value = form.sc_browse_mirror_url;
	await nextTick();
	initialized = true;
	await loadKeys();
	// 探测两位置 FFmpeg 版本供首选项展示（后台异步，不阻塞页面）/ Probe FFmpeg versions at both locations for the preference display (background, non-blocking)
	void loadFFmpegLocations();

	// 监听其他客户端的 Mouflon 密钥更新 / Listen for Mouflon key updates from other clients
	unlisteners.push(
		await on("mouflon-keys-updated", (payload) => {
			const store = payload as MouflonKeysStore;
			mouflonStore.value = store;
			toast(t("settings.mouflonUpdatedByOther"), "info");
		}),
	);

	// 待完成的 tools 下载：install done 时才把 tools 写入首选项（auto-save
	// watcher 持久化）；error 保持 pending 供重试 / Pending tools download:
	// the tools preference is committed only on the install `done` event
	// (the auto-save watcher persists it); `error` keeps it pending for retry
	unlisteners.push(
		await on("ffmpeg-progress", (payload) => {
			const p = payload as FFmpegProgressLite;
			if (p.kind === "install" && p.state === "done") {
				// tools 安装完成后刷新版本显示（新二进制版本可能不同）/ Refresh versions after a tools install completes (the new binaries may differ)
				void loadFFmpegLocations();
				if (pendingToolsDownload.value) {
					commitFFmpegPreference(1);
				}
			}
		}),
	);
});

onUnmounted(() => {
	unlisteners.forEach((fn) => fn());
	clearTimeout(saveTimer);
	clearTimeout(savedHideTimer);
});

// ── 自动保存（防抖 + 标题栏状态指示）/ Auto-save (debounced + header status) ──
/** 正在执行自动保存 / An auto-save is in flight */
const autoSaving = ref(false);
/** 至少完成过一次自动保存（用于显示"已保存"，数秒后自动隐藏）/ At least one auto-save succeeded ("saved" chip, auto-hides after a few seconds) */
const autoSaved = ref(false);
/** "已保存"指示自动隐藏计时器（每次保存重置）/ Auto-hide timer for the "saved" chip (reset on each save) */
let savedHideTimer: ReturnType<typeof setTimeout> | undefined;
/** 防抖计时器 / Debounce timer */
let saveTimer: ReturnType<typeof setTimeout> | undefined;
/** 是否有待保存的变更（含保存进行中又来了新变更）/ Pending changes (incl. edits arriving mid-save) */
let dirtyPending = false;

/** 防抖调度自动保存 / Schedule a debounced auto-save */
function scheduleAutosave() {
	if (!initialized) return;
	dirtyPending = true;
	clearTimeout(saveTimer);
	saveTimer = setTimeout(() => void flushAutosave(), 600);
}

/** 执行自动保存：成功点亮"已保存"指示，失败弹错误 toast /
 *  Run the auto-save: light the "saved" indicator on success, toast on error */
async function flushAutosave() {
	if (!dirtyPending) return;
	dirtyPending = false;
	await saveWithIndicator();
	// 保存进行中又来了变更 → 再补一轮防抖保存 /
	// Changes arrived during the save → schedule another round
	if (dirtyPending) scheduleAutosave();
}

/**
 * 保存当前表单并在标题栏显示状态（保存中转圈 → 成功亮"已保存"），失败弹错误 toast。
 * Save the current form with the header status indicator (spinner → "saved"),
 * toasting on failure. Returns whether the save succeeded.
 */
async function saveWithIndicator(): Promise<boolean> {
	autoSaving.value = true;
	try {
		await store.saveSettings({ ...form });
		autoSaved.value = true;
		// 3 秒后淡出"已保存"，连续保存时重置计时 / Fade the "saved" chip after 3s; consecutive saves reset the timer
		clearTimeout(savedHideTimer);
		savedHideTimer = setTimeout(() => (autoSaved.value = false), 3000);
		return true;
	} catch (e: unknown) {
		toast(t("settings.saveFailed") + ": " + String(e), "error");
		return false;
	} finally {
		autoSaving.value = false;
	}
}

// 监听不需要确认的设置字段，变更时自动保存
// Watch settings fields that don't require confirmation, auto-save on change
watch(
	() => ({
		poll_interval_secs: form.poll_interval_secs,
		auto_record: form.auto_record,
		max_recording_duration_secs: form.max_recording_duration_secs,
		preferred_resolution: form.preferred_resolution,
		resolution_preference: form.resolution_preference,
		preferred_codec: form.preferred_codec,
		max_tmp_dir_gb: form.max_tmp_dir_gb,
		sc_mirror_scheme: form.sc_mirror_scheme,
		max_pp_concurrent: form.max_pp_concurrent,
		check_prerelease: form.check_prerelease,
		ffmpeg_auto_update: form.ffmpeg_auto_update,
		ffmpeg_preference: form.ffmpeg_preference,
		ech_enabled: form.ech_enabled,
	}),
	scheduleAutosave,
	{ deep: true },
);

// 监听 ffmpeg 相关设置被本端其他入口（如首选项向导）改动后同步到表单；
// 本页自己的保存因值相同直接跳过，不会触发上面的自动保存
// Sync ffmpeg settings changed elsewhere in this client (e.g. the preference
// wizard) into the form; saves from this page are skipped because the values
// already match, so the auto-save watcher above never re-fires
watch(
	() => [store.settings.ffmpeg_preference, store.settings.ffmpeg_auto_update] as const,
	([pref, auto]) => {
		if (!initialized) return;
		if (pref === form.ffmpeg_preference && auto === form.ffmpeg_auto_update) return;
		initialized = false;
		form.ffmpeg_preference = pref;
		form.ffmpeg_auto_update = auto;
		nextTick(() => {
			initialized = true;
		});
	},
);

/** FFmpeg 位置探测结果（与后端 `FFmpegLocations` 对应的精简字段）/ Minimal probe fields mirroring the backend `FFmpegLocations` payload */
interface FFmpegLocationProbeLite {
	/** ffmpeg 是否存在 / Whether ffmpeg exists */
	ffmpeg: boolean;
	/** ffprobe 是否存在 / Whether ffprobe exists */
	ffprobe: boolean;
	/** ffplay 是否存在 / Whether ffplay exists */
	ffplay: boolean;
	/** `ffmpeg -version` 的版本号字段（缺失/失败为 null）/ Version token from `ffmpeg -version` (null when absent/failed) */
	ffmpeg_version: string | null;
}
/** 两个位置的探测结果 / Probe results for both locations */
interface FFmpegLocationsLite {
	/** 系统 PATH 探测结果 / System PATH probe result */
	system: FFmpegLocationProbeLite;
	/** tools 目录探测结果 / Tools directory probe result */
	tools: FFmpegLocationProbeLite;
	/** 可下载构建选项（不支持下载的平台为 null/缺省）/ Downloadable build options (null/absent on unsupported platforms) */
	download_options?: { platforms: string[]; variants: string[] } | null;
	/** tools 副本的已安装构建信息（本程序下载的标记；手动放置/标记损坏为 null/缺省）/
	 *  Build info of the installed tools copy (our download marker; absent/null for manual or corrupt-marked copies) */
	tools_build?: { platform: string; variant: string } | null;
}

/** 位置是否组件齐全（ffmpeg + ffprobe + ffplay 都在）/ Whether a location has the full component set (ffmpeg + ffprobe + ffplay) */
const locationComplete = (p: FFmpegLocationProbeLite) => p.ffmpeg && p.ffprobe && p.ffplay;

/** 两位置的探测结果（进入页面即拉取，供首选项 Select 展示各位置版本号）/ Probe results for both locations (fetched on mount to show per-location versions in the preference Select) */
const ffmpegLocations = ref<FFmpegLocationsLite | null>(null);
/** 探测两位置组件与版本；失败静默——版本号仅作展示，缺省退化为纯选项名 /
 *  Probe both locations for components and versions; failures are silent —
 *  versions are display-only and the options degrade to bare labels */
async function loadFFmpegLocations() {
	try {
		ffmpegLocations.value = await call<FFmpegLocationsLite>("get_ffmpeg_locations");
	} catch {
		/* 静默失败 / fail silently */
	}
}

/**
 * FFmpeg 首选项 Select 的强制重挂载计数器。
 * reka-ui Select 在点击选项时内部即更新显示状态；当提交值与当前值相同
 * （如取消/回滚后恢复为原值）prop 不变，内部状态不会回同步，显示会卡在
 * 未提交的选项上。每次提交后递增 key 强制重挂载，使显示始终等于已提交值。
 * Force-remount counter for the FFmpeg preference Select.
 * reka-ui Select updates its display state internally on click; when the
 * committed value equals the current one (e.g. reverts after cancel) the
 * prop never changes so the internal state never re-syncs and the display
 * stays stuck on the uncommitted option. Bumping this key after every
 * commit remounts the Select so its display always equals the committed value.
 */
const ffmpegPrefSelectKey = ref(0);
/** 待完成的 tools 下载：确认"下载"后置位，install `done` 事件时才把 tools
 * 写入首选项（失败/取消不污染配置）/ Pending tools download: set after the
 * Download confirm; the tools preference is only written when the install
 * `done` event arrives (failures/cancels never touch the config) */
const pendingToolsDownload = ref(false);
/** tools 缺失时的下载确认对话框开关 / Download-confirm dialog open state (tools incomplete) */
const ffmpegDownloadChoiceOpen = ref(false);
/** 随对话框透传的可下载构建矩阵（来自切换首选项时的探测）/ Build matrix passed into the dialog (from the probe made when switching preference) */
const pendingDownloadOptions = ref<{ platforms: string[]; variants: string[] } | null>(null);
/** 下载对话框模式：false=首选项切换（取消回退 PATH、install done 才提交 tools），
 *  true=手动下载（取消仅关闭；首选项本就是 tools，不涉及提交）/
 *  Choice-dialog mode: false = preference-switch flow (cancel reverts to PATH,
 *  tools committed on install done), true = manual download (cancel only
 *  closes — the preference is already tools, nothing to persist) */
const manualDownloadMode = ref(false);
/** tools 三组件是否齐全（决定按钮文案「下载 / 更换版本」）/ Whether the tools set is complete (drives the button label Download / Change version) */
const toolsComplete = computed(
	() => ffmpegLocations.value != null && locationComplete(ffmpegLocations.value.tools),
);
/**
 * 当前生效的 FFmpeg 版本标签——镜像后端 `program_by_preference` 的解析：
 * 所选位置组件齐全时用所选位置；所选不齐或未设置时回落
 * 「tools 有 ffmpeg 用 tools，否则 PATH」。探测中为「…」；
 * 生效位置无 ffmpeg 显示「未安装」；有 ffmpeg 但 -version 失败只显示来源。
 * Label for the currently effective FFmpeg version — mirrors the backend's
 * `program_by_preference` resolution: the chosen location when its set is
 * complete; an incomplete choice or an unset preference falls back to
 * "tools when ffmpeg exists there, else PATH". "…" while probing;
 * "not installed" when the resolved location has no ffmpeg; source only
 * when ffmpeg exists but `-version` failed.
 */
const currentFFmpegLabel = computed(() => {
	const loc = ffmpegLocations.value;
	if (!loc) return "…";
	const pref = form.ffmpeg_preference;
	const useTools =
		pref === 1 && locationComplete(loc.tools)
			? true
			: pref === 0 && locationComplete(loc.system)
				? false
				: loc.tools.ffmpeg;
	const probe = useTools ? loc.tools : loc.system;
	if (!probe.ffmpeg) return t("settings.ffmpegPreference.notInstalled");
	const src = t(
		useTools ? "settings.ffmpegPreference.tools" : "settings.ffmpegPreference.system",
	);
	// 本程序下载的 tools 副本附带构建轨×形态（如 windows-x86_64-legacy-shared）；
	// 手动放置的副本无标记不附 / Our downloaded tools copy also shows its
	// track×variant (e.g. windows-x86_64-legacy-shared); manually placed
	// copies carry no marker and show nothing extra
	const build =
		useTools && loc.tools_build
			? ` · ${loc.tools_build.platform}${loc.tools_build.variant}`
			: "";
	return probe.ffmpeg_version ? `${probe.ffmpeg_version}（${src}${build}）` : `${src}${build}`;
});
/** ffmpeg-progress 事件载荷（与后端 serde 输出一致，此处只需 state/kind）/ ffmpeg-progress payload (matches backend serde; only state/kind needed here) */
interface FFmpegProgressLite {
	state: string;
	kind?: string;
}

/**
 * 提交 FFmpeg 首选项并联动自动更新：选择系统环境变量（0）时 `ffmpeg_auto_update`
 * 写为 false（PATH 中的 FFmpeg 由用户自管），选回 tools（1）时自动写为 true，
 * 使配置文件与实际行为一致；写表单即触发上方自动保存 watcher 持久化。
 * Commit the FFmpeg preference with auto-update linkage: choosing the system
 * PATH (0) writes `ffmpeg_auto_update: false` (the user's own FFmpeg is theirs
 * to manage) and switching to tools (1) writes `true`, keeping the config file
 * consistent with behavior; mutating the form triggers the auto-save watcher.
 *
 * @param n - 首选项值（0=系统 PATH，1=tools 文件夹）/ Preference value (0=system PATH, 1=tools folder)
 */
function commitFFmpegPreference(n: number) {
	pendingToolsDownload.value = false;
	form.ffmpeg_preference = n;
	form.ffmpeg_auto_update = n !== 0;
	// 强制 Select 重挂载，显示与提交值对齐（同值提交时 prop 不变，reka 内部状态不会自行回同步）
	// Force-remount the Select so its display matches the committed value (same-value commits never re-sync reka's internal state)
	ffmpegPrefSelectKey.value += 1;
}

/**
 * FFmpeg 首选项变更处理：提交前先探测目标位置的组件完整性——
 * - 选 PATH 但组件不齐 → 弹单确认框告知后自动改回 tools；
 * - 选 tools 但组件不齐 → 询问是否下载：确认→保存 tools 并触发下载（全局强制进度窗口），取消→改回 PATH；
 * - 组件齐全或探测失败 → 按原样提交（探测失败不阻塞选择）。
 * FFmpeg preference change handler: the target location is probed for a
 * complete component set before committing —
 * - PATH selected but incomplete → notify via a confirm-only dialog, then auto-revert to tools;
 * - tools selected but incomplete → ask whether to download: confirm commits tools and triggers the download (global forced progress window), cancel reverts to PATH;
 * - complete set or probe failure → committed as-is (a failed probe never blocks the choice).
 *
 * @param v - Select 组件发出的新值 / New value emitted by the Select
 */
async function onFFmpegPreferenceChange(v: unknown) {
	const n = Number(v);
	if (!Number.isFinite(n)) return;
	// 探测两个位置的组件完整性；失败时 probe 为 null，按原样提交
	// Probe both locations; on failure probe stays null and the choice is committed as-is
	let probe: FFmpegLocationsLite | null = null;
	try {
		probe = await call<FFmpegLocationsLite>("get_ffmpeg_locations");
	} catch {
		probe = null;
	}
	if (probe && n === 0 && !locationComplete(probe.system)) {
		// PATH 缺组件 → 仅可确认，确认后自动改回 tools
		// PATH incomplete → confirm-only dialog, then auto-revert to tools
		await confirm({
			title: t("settings.ffmpegPreference.pathMissingTitle"),
			message: t("settings.ffmpegPreference.pathMissingDesc"),
			confirmText: t("common.confirm"),
			hideCancelButton: true,
		});
		commitFFmpegPreference(1);
		return;
	}
	if (probe && n === 1 && !locationComplete(probe.tools)) {
		// tools 缺组件 → 弹下载确认对话框（含构建选择）；确认→下载，取消→改回 PATH
		// tools incomplete → open the download-confirm dialog (with build
		// selection); confirm downloads, cancel reverts to PATH
		manualDownloadMode.value = false;
		pendingDownloadOptions.value = probe.download_options ?? null;
		ffmpegDownloadChoiceOpen.value = true;
		return;
	}
	commitFFmpegPreference(n);
}

/**
 * 下载确认对话框 confirm：标记待下载并把首选项 Select 显示弹回已提交值（install
 * `done` 事件里才真正提交 tools），携带构建选择启动下载。手动下载不再按 PATH
 * 首选项拦截（明确意图），无需先落配置。
 * Choice-dialog confirm: mark the pending download and snap the preference
 * Select back to the committed value (tools is only committed on the install
 * `done` event), then start the download with the chosen build. The manual
 * download is not gated on the PATH preference (an explicit click is intent),
 * so no pre-save is needed.
 *
 * @param choice - 对话框中选定的构建（platform 轨 + variant 后缀）/ build choice from the dialog (platform track + variant suffix)
 */
async function onFFmpegDownloadConfirm(choice: { platform: string; variant: string }) {
	// 手动模式：首选项已是 tools，只按所选构建下载，不涉及首选项提交/Select 弹回 /
	// Manual mode: the preference is already tools — just download the chosen
	// build, no preference commit or Select snap-back involved
	if (manualDownloadMode.value) {
		manualDownloadMode.value = false;
		try {
			await requestFFmpegDownload(choice);
		} catch {
			toast(t("settings.ffmpegPreference.downloadStartFailed"), "error");
		}
		return;
	}
	pendingToolsDownload.value = true;
	ffmpegPrefSelectKey.value += 1;
	try {
		await requestFFmpegDownload(choice);
	} catch {
		pendingToolsDownload.value = false;
		toast(t("settings.ffmpegPreference.downloadStartFailed"), "error");
	}
}

/** 下载确认对话框取消 → 回退 PATH 首选项（手动模式仅关闭）/ Choice-dialog cancel → revert to the PATH preference (manual mode only closes) */
function onFFmpegDownloadCancel() {
	if (manualDownloadMode.value) {
		manualDownloadMode.value = false;
		return;
	}
	commitFFmpegPreference(0);
}

/**
 * 手动下载入口（仅 tools 首选项下显示）：把已探测的构建矩阵透传给共用的
 * 下载确认对话框并标记手动模式。覆盖两个场景——替换已安装的构建版本，
 * 以及 tools 组件缺失时（如关掉了启动/首选项弹窗）的补救下载。
 * Manual download entry (shown only under the tools preference): hands the
 * probed build matrix to the shared choice dialog in manual mode. Covers
 * both cases — replacing the installed build and refilling a missing tools
 * set (e.g. after dismissing the startup/preference prompt).
 */
function openFFmpegManualDownload() {
	manualDownloadMode.value = true;
	pendingDownloadOptions.value = ffmpegLocations.value?.download_options ?? null;
	ffmpegDownloadChoiceOpen.value = true;
}

// 监听 store.settings 变化（来自其他客户端），同步到表单
// Watch store.settings changes (from other clients) and sync to form
watch(
	() => store.settings,
	(newSettings) => {
		if (!initialized || store.isSavingLocally) return;
		initialized = false;
		Object.assign(form, newSettings);
		originalOutputDir.value = newSettings.output_dir;
		originalApiProxy.value = newSettings.api_proxy_url;
		originalCdnProxy.value = newSettings.cdn_proxy_url;
		originalScMirror.value = newSettings.sc_mirror_url;
		originalMouflonSyncUrl.value = newSettings.mouflon_sync_url;
		originalMouflonSyncToken.value = newSettings.mouflon_sync_token;
		originalCommunityProxy.value = newSettings.community_proxy_url;
		originalCommunityMirror.value = newSettings.community_mirror_url;
		originalCgfProxy.value = newSettings.cgf_proxy_url;
		originalScBrowseProxy.value = newSettings.sc_browse_proxy_url;
		originalScBrowseMirror.value = newSettings.sc_browse_mirror_url;
		nextTick(() => {
			initialized = true;
		});
		toast(t("settings.updatedByOther"), "info");
	},
	{ deep: true },
);

/**
 * 保存代理相关字段（仅在值有实际变更时保存）。
 * Save a proxy-related field (only if the value actually changed).
 *
 * @param field - 要保存的设置字段名 / Settings field name to save
 */
async function saveProxy(
	field:
		| "api_proxy_url"
		| "cdn_proxy_url"
		| "sc_mirror_url"
		| "mouflon_sync_url"
		| "mouflon_sync_token"
		| "community_proxy_url"
		| "community_mirror_url"
		| "cgf_proxy_url"
		| "sc_browse_proxy_url"
		| "sc_browse_mirror_url",
) {
	if (!initialized) return;
	const originalMap = {
		api_proxy_url: originalApiProxy,
		cdn_proxy_url: originalCdnProxy,
		sc_mirror_url: originalScMirror,
		mouflon_sync_url: originalMouflonSyncUrl,
		mouflon_sync_token: originalMouflonSyncToken,
		community_proxy_url: originalCommunityProxy,
		community_mirror_url: originalCommunityMirror,
		cgf_proxy_url: originalCgfProxy,
		sc_browse_proxy_url: originalScBrowseProxy,
		sc_browse_mirror_url: originalScBrowseMirror,
	};
	const original = originalMap[field];
	if (form[field] === original.value) return;
	// 保存成功才更新基线值，失败留待下次失焦重试（标题栏指示已覆盖反馈）
	// Update baseline only on success; failure retries on next blur (header chip covers feedback)
	if (await saveWithIndicator()) original.value = form[field];
}

/**
 * 保存输出目录（需要用户确认，因为会影响正在进行的录制）。
 * Save the output directory (requires user confirmation as it affects ongoing recordings).
 */
async function saveOutputDir() {
	if (!initialized) return;
	if (form.output_dir === originalOutputDir.value) return;
	const ok = await confirm({
		title: t("settings.outputDir.changeTitle"),
		message: t("settings.outputDir.changeMessage", { dir: form.output_dir }),
		confirmText: t("settings.outputDir.changeConfirm"),
	});
	if (ok) {
		if (await saveWithIndicator()) originalOutputDir.value = form.output_dir;
	} else {
		// 用户取消时恢复原始值 / Restore original value if user cancels
		form.output_dir = originalOutputDir.value;
	}
}

const { open: openDirectoryBrowser } = useDirectoryBrowser();

/**
 * 打开全局目录浏览器选择输出目录，选中后走与手动输入相同的确认保存流程。
 * Open the global directory browser to pick the output directory; the selection goes
 * through the same confirm-and-save flow as manual input.
 */
function browseOutputDir() {
	openDirectoryBrowser(form.output_dir, (picked) => {
		form.output_dir = picked;
		saveOutputDir();
	});
}

/** Mouflon 密钥存储（含时间戳）/ Mouflon key store (with timestamps) */
const mouflonStore = ref<MouflonKeysStore>({
	keys: {},
	keystreams: {},
	synced_hash: null,
	auto_synced_at: null,
	manual_updated_at: null,
});

/** 密钥表的行：pdkey 表与 keystream 表中出现过的所有 pkey，按 pkey 排序
 * Rows of the key table: every pkey that appears in the pdkey or keystream table, sorted by pkey */
const mouflonRows = computed(() => {
	const keys = mouflonStore.value.keys ?? {};
	const keystreams = mouflonStore.value.keystreams ?? {};
	return [...new Set([...Object.keys(keys), ...Object.keys(keystreams)])]
		.sort()
		.map((pkey) => ({ pkey, pdkey: keys[pkey] ?? "", keystream: keystreams[pkey] ?? "" }));
});

/** 新密钥表单：pkey 输入值 / New key form: pkey input value */
const newPkey = ref("");
/** 新密钥表单：pdkey 输入值 / New key form: pdkey input value */
const newPdkey = ref("");
/** 新密钥表单：keystream（十六进制）输入值 / New key form: keystream (hex) input value */
const newKeystream = ref("");
/** 密钥添加错误信息 / Key addition error message */
const keyError = ref("");
/** 是否正在手动同步 / Whether manual sync is in progress */
const syncing = ref(false);
/** 是否显示 token 明文 / Whether the sync token is visible */
const showToken = ref(false);

/**
 * 从后端加载 Mouflon 密钥列表。
 * Load the Mouflon key list from the backend.
 */
async function loadKeys() {
	mouflonStore.value = await call<MouflonKeysStore>("list_mouflon_keys");
}

/**
 * 添加新的 Mouflon 密钥：pkey 加 pdkey 或 keystream（至少填一个）。
 * Add a new Mouflon key: a pkey plus a pdkey or a keystream (at least one).
 */
async function addKey() {
	keyError.value = "";
	const pkey = newPkey.value.trim();
	const pdkey = newPdkey.value.trim();
	const keystream = newKeystream.value.trim();
	if (!pkey || (!pdkey && !keystream)) {
		keyError.value = t("settings.keyError.needKey");
		return;
	}
	try {
		await call("add_mouflon_key", {
			pkey,
			pdkey: pdkey || undefined,
			keystream: keystream || undefined,
		});
		newPkey.value = "";
		newPdkey.value = "";
		newKeystream.value = "";
		await loadKeys();
	} catch (e: any) {
		keyError.value = String(e);
	}
}

/**
 * 删除指定的 Mouflon 密钥。
 * Remove a specific Mouflon key.
 *
 * @param pkey - 要删除的密钥标识符 / Key identifier to remove
 */
async function removeKey(pkey: string) {
	await call("remove_mouflon_key", { pkey });
	await loadKeys();
}

/**
 * 手动触发一次从同步 URL 拉取密钥。
 * Manually trigger a key sync from the configured URL.
 */
async function syncKeys() {
	syncing.value = true;
	try {
		const updated = await call<boolean>("sync_mouflon_keys");
		await loadKeys();
		toast(
			updated ? t("settings.mouflonSyncDone") : t("settings.mouflonSyncUpToDate"),
			"success",
		);
	} catch (e: any) {
		toast(t("settings.mouflonSyncFailed", { error: String(e) }), "error");
	} finally {
		syncing.value = false;
	}
}

/** 格式化 RFC 3339 时间戳为本地时间字符串 / Format RFC 3339 timestamp to local time string */
function formatTs(ts: string | null): string {
	if (!ts) return t("settings.mouflonNever");
	return new Date(ts).toLocaleString();
}

// ── 当前可见 section 追踪 / Active section tracking ────────────────────────
/** section key → 显示名称的映射（顺序即为 DOM 顺序）/ Section key to display name map (in DOM order) */
const SECTION_KEYS = ["language", "recording", "network", "mouflonKeys", "security"] as const;

/** 当前运行的是预发布版本（版本号以 `-beta` 结尾，如 `0.4.0-beta`）时为 true，此时强制开启检查预发布更新。
 * True when running a pre-release build (version string ends with `-beta`); forces check_prerelease on. */
const isBeta = computed(() => __APP_VERSION__.endsWith("-beta"));
type SectionKey = (typeof SECTION_KEYS)[number];
/** 当前滚动到的 section key / Currently visible section key */
const activeSection = ref<SectionKey | null>(null);
/** 各 section 的 h2 元素 ref map / h2 element refs for each section */
const sectionRefs = ref<Partial<Record<SectionKey, HTMLElement>>>({});
let sectionObserver: IntersectionObserver | null = null;

function initSectionObserver() {
	if (sectionObserver) sectionObserver.disconnect();
	// 用 rootMargin 让 h2 进入顶部 sticky header 高度以下就触发
	// Use rootMargin so the h2 triggers as it approaches the sticky header
	sectionObserver = new IntersectionObserver(
		(entries) => {
			for (const entry of entries) {
				const key = entry.target.getAttribute("data-section") as SectionKey;
				if (entry.isIntersecting) {
					activeSection.value = key;
				}
			}
		},
		// 当 h2 上边缘越过视口顶部 -110px（sticky header + pills 高度）时触发
		{ rootMargin: "-110px 0px -80% 0px", threshold: 0 },
	);
	for (const key of SECTION_KEYS) {
		const el = sectionRefs.value[key];
		if (el) sectionObserver.observe(el);
	}
}

/** 点击分区 pill 平滑滚动到对应 section（立即高亮，observer 随后确认）/
 *  Scroll smoothly to a section on pill click (highlight at once; observer confirms) */
function scrollToSection(key: SectionKey) {
	activeSection.value = key;
	sectionRefs.value[key]?.scrollIntoView({ behavior: "smooth", block: "start" });
}

// 初始化后启动 observer（门控改用 store.loaded——表单在首次加载完成前
// 不渲染，observer 同节奏初始化）/ Start observer after initialization (the
// gate now uses store.loaded — the form doesn't render before the first load
// completes, and the observer initializes in the same rhythm)
watch(
	() => store.loaded,
	(loaded) => {
		if (loaded) nextTick(initSectionObserver);
	},
	{ immediate: true },
);

onUnmounted(() => {
	sectionObserver?.disconnect();
});

// ── 修改密码 / Change password ──────────────────────────────────────────
const changePwdForm = reactive({ oldPwd: "", newPwd: "", setPwd: "" });
const changePwdError = ref("");
const changePwdLoading = ref(false);
/** 移除密码进行中 / Removing password in flight */
const removePwdLoading = ref(false);
/** 初始设置密码进行中 / Initial password setup in flight */
const setPwdLoading = ref(false);

onMounted(() => {
	// 同步密码设置状态，决定安全区显示改密/移除 还是 初始设密表单 /
	// sync password state so the security section shows either
	// change/remove or the initial set-password form
	authStore.fetchStatus().catch(() => {});
});

async function submitChangePassword() {
	changePwdError.value = "";
	if (!changePwdForm.oldPwd || !changePwdForm.newPwd) {
		changePwdError.value = t("login.passwordRequired");
		return;
	}
	const newPwd = changePwdForm.newPwd;
	if (
		newPwd.length < 6 ||
		!/[a-zA-Z]/.test(newPwd) ||
		!/[0-9]/.test(newPwd) ||
		!/[^a-zA-Z0-9]/.test(newPwd)
	) {
		changePwdError.value = t("login.passwordStrength");
		return;
	}
	changePwdLoading.value = true;
	try {
		await call("change_password", {
			old_password: changePwdForm.oldPwd,
			new_password: changePwdForm.newPwd,
		});
		toast(t("login.changePassword.success"), "success");
		// 修改成功：清除 token，跳转登录页
		// Password changed: clear token and redirect to login
		await authStore.logout();
		router.replace("/login");
	} catch (e: unknown) {
		const msg = String(e);
		changePwdError.value =
			msg.includes("旧密码") || msg.includes("Wrong current")
				? t("login.changePassword.wrongOld")
				: msg;
	} finally {
		changePwdLoading.value = false;
	}
}

// ── 移除密码（进入无密码模式）/ Remove password (enter no-password mode) ──
/** 移除确认弹窗开关 / Removal confirmation dialog open state */
const removePwdOpen = ref(false);
/** 弹窗内独立的当前密码输入（不复用改密表单，避免误填新密码框）/
 * Dedicated current-password input inside the dialog (not shared with the
 * change-password form so users don't type into the wrong field) */
const removePwdInput = ref("");
/** 弹窗内错误提示 / Error shown inside the dialog */
const removePwdError = ref("");

/** 打开移除确认弹窗（重置输入与错误）/ Open the removal dialog (reset input and error) */
function openRemovePwdDialog() {
	removePwdInput.value = "";
	removePwdError.value = "";
	removePwdOpen.value = true;
}

/** 弹窗确认移除：验证当前密码 → 清密码并进入无密码模式 /
 * Dialog confirm: verify current password → clear it and enter no-password mode */
async function confirmRemovePassword() {
	removePwdError.value = "";
	if (!removePwdInput.value) {
		removePwdError.value = t("login.passwordRequired");
		return;
	}
	removePwdLoading.value = true;
	try {
		await authStore.removePassword(removePwdInput.value);
		removePwdOpen.value = false;
		changePwdForm.oldPwd = "";
		changePwdForm.newPwd = "";
		toast(t("login.removePassword.success"), "success");
	} catch (e: unknown) {
		const msg = String(e);
		removePwdError.value =
			msg.includes("密码错误") || msg.includes("Wrong password")
				? t("login.changePassword.wrongOld")
				: msg;
	} finally {
		removePwdLoading.value = false;
	}
}

// ── 初始设置密码（无密码模式下）/ Set initial password (in no-password mode) ──
async function submitSetPassword() {
	changePwdError.value = "";
	const pwd = changePwdForm.setPwd.trim();
	if (!pwd) {
		changePwdError.value = t("login.passwordRequired");
		return;
	}
	if (
		pwd.length < 6 ||
		!/[a-zA-Z]/.test(pwd) ||
		!/[0-9]/.test(pwd) ||
		!/[^a-zA-Z0-9]/.test(pwd)
	) {
		changePwdError.value = t("login.passwordStrength");
		return;
	}
	setPwdLoading.value = true;
	try {
		await authStore.initPassword(pwd);
		await authStore.login(pwd);
		changePwdForm.setPwd = "";
		toast(t("login.changePassword.success"), "success");
	} catch (e: unknown) {
		changePwdError.value = String(e);
	} finally {
		setPwdLoading.value = false;
	}
}
</script>

<template>
	<div class="flex flex-col">
		<!-- sticky 标题区 / Sticky header zone -->
		<header class="bg-background sticky top-0 z-20 px-6 border-b shrink-0 pt-6 pb-3">
			<div class="flex items-center justify-between gap-4">
				<h1 class="text-xl font-bold">{{ t("settings.title") }}</h1>
				<!-- 自动保存状态指示：保存中转圈、保存过显示对勾 / Auto-save
					status: spinner while saving, check after a successful save -->
				<span
					class="flex items-center gap-1.5 text-xs text-muted-foreground h-4 shrink-0 transition-opacity duration-500"
					:class="{ 'opacity-0': !autoSaving && !autoSaved }"
				>
					<Loader2 v-if="autoSaving" class="size-3.5 animate-spin" />
					<Check
						v-else-if="autoSaved"
						class="size-3.5 text-green-600 dark:text-green-500"
					/>
					{{ autoSaving ? t("settings.saving") : autoSaved ? t("settings.saved") : "" }}
				</span>
			</div>
			<!-- 分区锚点导航 / Section anchor navigation -->
			<nav class="mt-2.5 flex items-center gap-1 overflow-x-auto">
				<button
					v-for="key in SECTION_KEYS"
					:key="key"
					type="button"
					class="shrink-0 rounded-full px-2.5 py-1 text-xs font-medium transition-colors"
					:class="
						activeSection === key
							? 'bg-primary text-primary-foreground'
							: 'text-muted-foreground hover:bg-accent hover:text-foreground'
					"
					@click="scrollToSection(key)"
				>
					{{ t(`settings.sections.${key}`) }}
				</button>
			</nav>
		</header>

		<!-- 左右两栏布局：左侧设置名+描述，右侧控件（移动端 UA 下上下堆叠）/
			Two-column layout: name+description left, control right (stacks on mobile UA) -->
		<div class="flex flex-col gap-5 px-6 pt-5 pb-6">
			<!-- 门控用 loaded 而非 loading：首次成功加载前表单一律不渲染，
				根除「先以默认值绘出、真实值到达后跳变」的窗口；已加载后的
				后台刷新不再打断表单交互 / Gate on loaded rather than loading:
				the form never renders before the first successful fetch,
				eradicating the "painted with defaults, then flipped" window;
				later background refreshes no longer interrupt form interaction -->
			<div v-if="!store.loaded" class="text-muted-foreground">
				{{ t("settings.loading") }}
			</div>

			<section v-else class="flex flex-col gap-7">
				<section class="flex flex-col gap-3.5">
					<h2
						:ref="
							(el) => {
								if (el) sectionRefs.language = el as HTMLElement;
							}
						"
						data-section="language"
						class="text-xs font-bold uppercase tracking-widest text-muted-foreground pb-2 border-b scroll-mt-28"
					>
						{{ t("settings.sections.language") }}
					</h2>
					<div class="flex items-center justify-between gap-4">
						<Label>{{ t("settings.language.label") }}</Label>
						<Select
							class="shrink-0"
							:model-value="String(locale)"
							@update:model-value="(v) => v && setLocale(String(v))"
						>
							<SelectTrigger class="w-48">
								<SelectValue />
							</SelectTrigger>
							<SelectContent>
								<SelectItem
									v-for="loc in localesStore.locales"
									:key="loc.code"
									:value="loc.code"
								>
									{{ loc.name }}
								</SelectItem>
							</SelectContent>
						</Select>
					</div>
				</section>

				<section class="flex flex-col gap-3.5">
					<h2
						:ref="
							(el) => {
								if (el) sectionRefs.recording = el as HTMLElement;
							}
						"
						data-section="recording"
						class="text-xs font-bold uppercase tracking-widest text-muted-foreground pb-2 border-b scroll-mt-28"
					>
						{{ t("settings.sections.recording") }}
					</h2>

					<div
						:class="
							isMobile
								? 'flex flex-col gap-1.5'
								: 'flex items-center justify-between gap-6'
						"
					>
						<div class="flex min-w-0 flex-col gap-0.5">
							<Label>{{ t("settings.outputDir.label") }}</Label>
							<p class="text-xs text-muted-foreground">
								{{ t("settings.outputDir.hint") }}
							</p>
						</div>
						<div
							:class="
								isMobile
									? 'flex w-full items-center gap-1.5'
									: 'flex w-96 shrink-0 items-center gap-1.5'
							"
						>
							<Input
								v-model="form.output_dir"
								:placeholder="t('settings.outputDir.placeholder')"
								autocomplete="off"
								class="flex-1"
								@keyup.enter="saveOutputDir"
								@blur="saveOutputDir"
							/>
							<Button
								type="button"
								variant="outline"
								size="icon"
								:title="t('settings.outputDir.pick')"
								@click="browseOutputDir"
							>
								<FolderOpen class="size-4" />
							</Button>
						</div>
					</div>

					<div class="flex items-center justify-between gap-4">
						<div class="flex min-w-0 flex-col gap-0.5">
							<Label for="auto-record-default" class="cursor-pointer">
								{{ t("settings.autoRecordDefault.label") }}
							</Label>
							<p class="text-xs text-muted-foreground">
								{{ t("settings.autoRecordDefault.hint") }}
							</p>
						</div>
						<!-- 自动保存已由监听 form.auto_record 的统一 watcher 承担 /
						     Auto-save is handled by the shared watcher already covering form.auto_record -->
						<Switch
							id="auto-record-default"
							class="shrink-0"
							:model-value="form.auto_record"
							@update:model-value="(v) => (form.auto_record = !!v)"
						/>
					</div>

					<div class="flex items-center justify-between gap-4">
						<div class="flex min-w-0 flex-col gap-0.5">
							<Label>{{ t("settings.preferredResolution.label") }}</Label>
							<p class="text-xs text-muted-foreground">
								{{ t("settings.preferredResolution.hint") }}
							</p>
						</div>
						<Select
							class="shrink-0"
							:model-value="String(form.preferred_resolution)"
							@update:model-value="form.preferred_resolution = Number($event ?? 0)"
						>
							<SelectTrigger class="w-48">
								<SelectValue />
							</SelectTrigger>
							<SelectContent>
								<SelectItem value="0">{{
									t("settings.preferredResolution.original")
								}}</SelectItem>
								<SelectItem
									v-for="res in [2160, 1440, 1080, 720, 540, 480, 360, 240]"
									:key="res"
									:value="String(res)"
								>
									{{ res }}p
								</SelectItem>
							</SelectContent>
						</Select>
					</div>

					<div
						v-if="form.preferred_resolution > 0"
						class="flex items-center justify-between gap-4"
					>
						<div class="flex min-w-0 flex-col gap-0.5">
							<Label>{{ t("settings.resolutionPreference.label") }}</Label>
							<p class="text-xs text-muted-foreground">
								{{ t("settings.resolutionPreference.hint") }}
							</p>
						</div>
						<RadioGroup
							:model-value="form.resolution_preference"
							class="flex shrink-0 flex-row gap-4"
							@update:model-value="
								(v) => v && (form.resolution_preference = v as 'lower' | 'higher')
							"
						>
							<div
								v-for="dir in resolutionDirections"
								:key="dir"
								class="flex items-center gap-2"
							>
								<RadioGroupItem :id="`resolution-${dir}`" :value="dir" />
								<Label :for="`resolution-${dir}`" class="cursor-pointer">
									{{ t(`settings.resolutionPreference.${dir}`) }}
								</Label>
							</div>
						</RadioGroup>
					</div>

					<div class="flex items-center justify-between gap-4">
						<div class="flex min-w-0 flex-col gap-0.5">
							<Label>{{ t("settings.preferredCodec.label") }}</Label>
							<p class="text-xs text-muted-foreground">
								{{ t("settings.preferredCodec.hint") }}
							</p>
						</div>
						<Select
							class="shrink-0"
							:model-value="codecSelectValue"
							@update:model-value="
								form.preferred_codec = $event === 'default' ? '' : String($event)
							"
						>
							<SelectTrigger class="w-48">
								<SelectValue />
							</SelectTrigger>
							<SelectContent>
								<SelectItem value="default">{{
									t("settings.preferredCodec.default")
								}}</SelectItem>
								<SelectItem
									v-for="c in videoCodecs"
									:key="c.value"
									:value="c.value"
								>
									{{ c.label }}
								</SelectItem>
							</SelectContent>
						</Select>
					</div>

					<div class="flex items-center justify-between gap-4">
						<div class="flex min-w-0 flex-col gap-0.5">
							<Label>{{ t("settings.recordingDuration.label") }}</Label>
							<p class="text-xs text-muted-foreground">
								{{ t("settings.recordingDuration.hint") }}
							</p>
						</div>
						<!-- 时/分/秒单控件：显示 HH:MM:SS，点击弹出三列滚轮选择器 /
						Single H/M/S control: displays HH:MM:SS, opens a three-column
						scroll picker on click -->
						<DurationHmsInput
							v-model="form.max_recording_duration_secs"
							class="w-40 shrink-0"
						/>
					</div>

					<div class="flex items-center justify-between gap-4">
						<div class="flex min-w-0 flex-col gap-0.5">
							<Label>{{ t("settings.maxPpConcurrent.label") }}</Label>
							<p class="text-xs text-muted-foreground">
								{{ t("settings.maxPpConcurrent.hint") }}
							</p>
						</div>
						<NumberField
							:model-value="form.max_pp_concurrent"
							:min="0"
							:max="
								systemStore.maxPpConcurrentCap > 0
									? systemStore.maxPpConcurrentCap
									: undefined
							"
							class="w-40 shrink-0"
							@update:model-value="
								(v) => v !== undefined && (form.max_pp_concurrent = v)
							"
						>
							<NumberFieldContent>
								<NumberFieldDecrement />
								<NumberFieldInput />
								<NumberFieldIncrement />
							</NumberFieldContent>
						</NumberField>
					</div>

					<div class="flex items-center justify-between gap-4">
						<Label>{{ t("settings.pollInterval.label") }}</Label>
						<NumberField
							:model-value="form.poll_interval_secs"
							:min="10"
							:max="300"
							class="w-40 shrink-0"
							@update:model-value="
								(v) => v !== undefined && (form.poll_interval_secs = v)
							"
						>
							<NumberFieldContent>
								<NumberFieldDecrement />
								<NumberFieldInput />
								<NumberFieldIncrement />
							</NumberFieldContent>
						</NumberField>
					</div>

					<div class="flex items-center justify-between gap-4">
						<div class="flex min-w-0 flex-col gap-0.5">
							<Label>{{ t("settings.maxTmpDirGb.label") }}</Label>
							<p class="text-xs text-muted-foreground">
								{{ t("settings.maxTmpDirGb.hint") }}
							</p>
						</div>
						<NumberField
							:model-value="form.max_tmp_dir_gb"
							:min="0"
							:step="0.5"
							class="w-40 shrink-0"
							@update:model-value="
								(v) => v !== undefined && (form.max_tmp_dir_gb = v)
							"
						>
							<NumberFieldContent>
								<NumberFieldDecrement />
								<NumberFieldInput />
								<NumberFieldIncrement />
							</NumberFieldContent>
						</NumberField>
					</div>

					<div class="flex items-center justify-between gap-4">
						<div class="flex min-w-0 flex-col gap-0.5">
							<Label
								for="check-prerelease"
								:class="isBeta ? 'cursor-default opacity-60' : 'cursor-pointer'"
							>
								{{ t("settings.checkPrerelease.label") }}
							</Label>
							<p class="text-xs text-muted-foreground">
								<!-- 不用 <template v-if>：template 元素嵌在 <p> 里会让解析器吞掉 </p>，
								导致其后整页 DOM 错嵌（span 是合法 phrasing content）/
								No <template v-if> here: a <template> inside <p> makes the parser
								swallow the </p> and mis-nest the rest of the page -->
								<span v-if="isBeta">{{
									t("settings.checkPrerelease.hintBeta")
								}}</span>
								<span v-else>{{ t("settings.checkPrerelease.hint") }}</span>
							</p>
						</div>
						<Switch
							id="check-prerelease"
							class="shrink-0"
							:model-value="isBeta ? true : form.check_prerelease"
							:disabled="isBeta"
							@update:model-value="(v) => !isBeta && (form.check_prerelease = !!v)"
						/>
					</div>

					<div class="flex items-center justify-between gap-4">
						<div class="flex min-w-0 flex-col gap-0.5">
							<Label>{{ t("settings.ffmpegPreference.label") }}</Label>
							<p class="text-xs text-muted-foreground">
								{{ t("settings.ffmpegPreference.hint") }}
							</p>
							<!-- 选中系统环境变量时提示自动更新被禁用；始终渲染（invisible 占位）避免提示出现时下方内容上跳 / Warn that auto-update is disabled while the system PATH is chosen; always rendered (invisible placeholder) so content below doesn't jump when it appears -->
							<p
								class="text-xs text-amber-600 dark:text-amber-500"
								:class="form.ffmpeg_preference === 0 ? '' : 'invisible'"
								:aria-hidden="form.ffmpeg_preference !== 0"
							>
								{{ t("settings.ffmpegPreference.systemNoAutoUpdate") }}
							</p>
							<!-- 当前生效的 FFmpeg 版本与来源（随首选项解析；探测中显示省略号）/
								Currently effective FFmpeg version and its source (follows
								the resolved preference; ellipsis while probing) -->
							<p class="text-xs text-muted-foreground">
								{{ t("settings.ffmpegPreference.currentVersion") }}：{{
									currentFFmpegLabel
								}}
							</p>
						</div>
						<Select
							:key="ffmpegPrefSelectKey"
							class="shrink-0"
							:model-value="
								form.ffmpeg_preference == null
									? undefined
									: String(form.ffmpeg_preference)
							"
							@update:model-value="onFFmpegPreferenceChange"
						>
							<SelectTrigger class="w-48">
								<SelectValue :placeholder="t('settings.ffmpegPreference.unset')" />
							</SelectTrigger>
							<SelectContent>
								<SelectItem value="0">
									{{ t("settings.ffmpegPreference.system") }}
									<!-- 版本放 #extra：仅下拉项显示，不回显到折叠的触发按钮 / Version in #extra: dropdown-only, never echoed into the collapsed trigger -->
									<template #extra>
										<!-- 该位置的 ffmpeg 版本；无 ffmpeg 显示未安装；探测未完成/失败不显示 / The location's ffmpeg version; "not installed" when ffmpeg is absent; nothing while probing or on failure -->
										<span
											v-if="ffmpegLocations?.system.ffmpeg_version"
											class="font-mono text-muted-foreground"
											>（{{ ffmpegLocations.system.ffmpeg_version }}）</span
										>
										<span
											v-else-if="
												ffmpegLocations && !ffmpegLocations.system.ffmpeg
											"
											class="text-muted-foreground"
											>（{{
												t("settings.ffmpegPreference.notInstalled")
											}}）</span
										>
									</template>
								</SelectItem>
								<SelectItem value="1">
									{{ t("settings.ffmpegPreference.tools") }}
									<template #extra>
										<span
											v-if="ffmpegLocations?.tools.ffmpeg_version"
											class="font-mono text-muted-foreground"
											>（{{ ffmpegLocations.tools.ffmpeg_version }}）</span
										>
										<span
											v-else-if="
												ffmpegLocations && !ffmpegLocations.tools.ffmpeg
											"
											class="text-muted-foreground"
											>（{{
												t("settings.ffmpegPreference.notInstalled")
											}}）</span
										>
									</template>
								</SelectItem>
							</SelectContent>
						</Select>
					</div>

					<!-- 手动下载 FFmpeg（仅 tools 首选项且主机支持下载时显示）：替换已装版本
						或补装缺失组件 / Manual FFmpeg download (shown only under the tools
						preference on a downloadable host): replace the installed build
						or refill missing components -->
					<div
						v-if="form.ffmpeg_preference === 1 && ffmpegLocations?.download_options"
						class="flex items-center justify-between gap-4"
					>
						<div class="flex min-w-0 flex-col gap-0.5">
							<Label>{{ t("settings.ffmpegDownload.label") }}</Label>
							<p class="text-xs text-muted-foreground">
								{{ t("settings.ffmpegDownload.hint") }}
							</p>
						</div>
						<Button
							variant="outline"
							size="sm"
							class="shrink-0"
							@click="openFFmpegManualDownload"
						>
							<Download class="size-3.5" />
							{{
								toolsComplete
									? t("settings.ffmpegDownload.replace")
									: t("settings.ffmpegDownload.download")
							}}
						</Button>
					</div>

					<div class="flex items-center justify-between gap-4">
						<div class="flex min-w-0 flex-col gap-0.5">
							<Label for="ffmpeg-auto-update" class="cursor-pointer">
								{{ t("settings.ffmpegAutoUpdate.label") }}
							</Label>
							<p class="text-xs text-muted-foreground">
								{{ t("settings.ffmpegAutoUpdate.hint") }}
							</p>
						</div>
						<!-- 选用系统 PATH 时 FFmpeg 由用户自管：开关禁用且显示为关（不改存储值，切回 tools 恢复）/ While the system PATH is chosen the user's own FFmpeg is theirs to manage: the switch is disabled and shows off (stored value untouched, restored when switching back to tools) -->
						<Switch
							id="ffmpeg-auto-update"
							class="shrink-0"
							:model-value="
								form.ffmpeg_preference === 0 ? false : form.ffmpeg_auto_update
							"
							:disabled="form.ffmpeg_preference === 0"
							@update:model-value="(v) => (form.ffmpeg_auto_update = !!v)"
						/>
					</div>
				</section>

				<section class="flex flex-col gap-3.5">
					<h2
						:ref="
							(el) => {
								if (el) sectionRefs.network = el as HTMLElement;
							}
						"
						data-section="network"
						class="text-xs font-bold uppercase tracking-widest text-muted-foreground pb-2 border-b scroll-mt-28"
					>
						{{ t("settings.sections.network") }}
					</h2>
					<div
						:class="
							isMobile
								? 'flex flex-col gap-1.5'
								: 'flex items-center justify-between gap-6'
						"
					>
						<div class="flex min-w-0 flex-col gap-0.5">
							<Label>{{ t("settings.apiProxy.label") }}</Label>
							<p class="text-xs text-muted-foreground">
								{{ t("settings.apiProxy.hint") }}
							</p>
						</div>
						<SchemeUrlInput
							kind="proxy"
							:class="isMobile ? 'w-full' : 'w-96 shrink-0'"
							:model-value="form.api_proxy_url"
							:placeholder="t('settings.apiProxy.placeholder')"
							@update:model-value="form.api_proxy_url = $event"
							@commit="saveProxy('api_proxy_url')"
						/>
					</div>
					<div
						:class="
							isMobile
								? 'flex flex-col gap-1.5'
								: 'flex items-center justify-between gap-6'
						"
					>
						<div class="flex min-w-0 flex-col gap-0.5">
							<Label>{{ t("settings.scMirror.label") }}</Label>
							<p class="text-xs text-muted-foreground">
								{{ t("settings.scMirror.hint") }}
							</p>
						</div>
						<div
							:class="
								isMobile
									? 'flex w-full items-center gap-1.5'
									: 'flex w-96 shrink-0 items-center gap-1.5'
							"
						>
							<Select
								:model-value="form.sc_mirror_scheme"
								class="w-28 shrink-0"
								@update:model-value="
									(v) => v && (form.sc_mirror_scheme = String(v))
								"
							>
								<SelectTrigger class="w-28 shrink-0">
									<SelectValue />
								</SelectTrigger>
								<SelectContent>
									<SelectItem value="https">https</SelectItem>
									<SelectItem value="http">http</SelectItem>
								</SelectContent>
							</Select>
							<Input
								:model-value="form.sc_mirror_url ?? ''"
								:placeholder="t('settings.scMirror.placeholder')"
								autocomplete="off"
								class="flex-1"
								@update:model-value="
									form.sc_mirror_url = ($event as string) || null
								"
								@keyup.enter="saveProxy('sc_mirror_url')"
								@blur="saveProxy('sc_mirror_url')"
							/>
						</div>
					</div>
					<div
						:class="
							isMobile
								? 'flex flex-col gap-1.5'
								: 'flex items-center justify-between gap-6'
						"
					>
						<div class="flex min-w-0 flex-col gap-0.5">
							<Label>{{ t("settings.scBrowseProxy.label") }}</Label>
							<p class="text-xs text-muted-foreground">
								{{ t("settings.scBrowseProxy.hint") }}
							</p>
						</div>
						<SchemeUrlInput
							kind="proxy"
							:class="isMobile ? 'w-full' : 'w-96 shrink-0'"
							:model-value="form.sc_browse_proxy_url"
							:placeholder="t('settings.scBrowseProxy.placeholder')"
							@update:model-value="form.sc_browse_proxy_url = $event"
							@commit="saveProxy('sc_browse_proxy_url')"
						/>
					</div>
					<div
						:class="
							isMobile
								? 'flex flex-col gap-1.5'
								: 'flex items-center justify-between gap-6'
						"
					>
						<div class="flex min-w-0 flex-col gap-0.5">
							<Label>{{ t("settings.scBrowseMirror.label") }}</Label>
							<p class="text-xs text-muted-foreground">
								{{ t("settings.scBrowseMirror.hint") }}
							</p>
						</div>
						<SchemeUrlInput
							kind="mirror"
							:class="isMobile ? 'w-full' : 'w-96 shrink-0'"
							:model-value="form.sc_browse_mirror_url"
							:placeholder="t('settings.scBrowseMirror.placeholder')"
							@update:model-value="form.sc_browse_mirror_url = $event"
							@commit="saveProxy('sc_browse_mirror_url')"
						/>
					</div>
					<div
						:class="
							isMobile
								? 'flex flex-col gap-1.5'
								: 'flex items-center justify-between gap-6'
						"
					>
						<div class="flex min-w-0 flex-col gap-0.5">
							<Label>{{ t("settings.cdnProxy.label") }}</Label>
							<p class="text-xs text-muted-foreground">
								{{ t("settings.cdnProxy.hint") }}
							</p>
						</div>
						<SchemeUrlInput
							kind="proxy"
							:class="isMobile ? 'w-full' : 'w-96 shrink-0'"
							:model-value="form.cdn_proxy_url"
							:placeholder="t('settings.cdnProxy.placeholder')"
							@update:model-value="form.cdn_proxy_url = $event"
							@commit="saveProxy('cdn_proxy_url')"
						/>
					</div>
					<div
						:class="
							isMobile
								? 'flex flex-col gap-1.5'
								: 'flex items-center justify-between gap-6'
						"
					>
						<div class="flex min-w-0 flex-col gap-0.5">
							<Label>{{ t("settings.communityProxy.label") }}</Label>
							<p class="text-xs text-muted-foreground">
								{{ t("settings.communityProxy.hint") }}
							</p>
						</div>
						<SchemeUrlInput
							kind="proxy"
							:class="isMobile ? 'w-full' : 'w-96 shrink-0'"
							:model-value="form.community_proxy_url"
							:placeholder="t('settings.communityProxy.placeholder')"
							@update:model-value="form.community_proxy_url = $event"
							@commit="saveProxy('community_proxy_url')"
						/>
					</div>
					<div
						:class="
							isMobile
								? 'flex flex-col gap-1.5'
								: 'flex items-center justify-between gap-6'
						"
					>
						<div class="flex min-w-0 flex-col gap-0.5">
							<Label>{{ t("settings.communityMirror.label") }}</Label>
							<p class="text-xs text-muted-foreground">
								{{ t("settings.communityMirror.hint") }}
							</p>
						</div>
						<SchemeUrlInput
							kind="mirror"
							:class="isMobile ? 'w-full' : 'w-96 shrink-0'"
							:model-value="form.community_mirror_url"
							:placeholder="t('settings.communityMirror.placeholder')"
							@update:model-value="form.community_mirror_url = $event"
							@commit="saveProxy('community_mirror_url')"
						/>
					</div>
					<div
						:class="
							isMobile
								? 'flex flex-col gap-1.5'
								: 'flex items-center justify-between gap-6'
						"
					>
						<div class="flex min-w-0 flex-col gap-0.5">
							<Label>{{ t("settings.cgfProxy.label") }}</Label>
							<p class="text-xs text-muted-foreground">
								{{ t("settings.cgfProxy.hint") }}
							</p>
						</div>
						<SchemeUrlInput
							kind="proxy"
							:class="isMobile ? 'w-full' : 'w-96 shrink-0'"
							:model-value="form.cgf_proxy_url"
							:placeholder="t('settings.cgfProxy.placeholder')"
							@update:model-value="form.cgf_proxy_url = $event"
							@commit="saveProxy('cgf_proxy_url')"
						/>
					</div>
					<div class="flex items-center justify-between gap-4">
						<div class="flex min-w-0 flex-col gap-0.5">
							<Label for="ech-enabled" class="cursor-pointer">{{
								t("settings.echEnabled.label")
							}}</Label>
							<p class="text-xs text-muted-foreground">
								{{ t("settings.echEnabled.hint") }}
							</p>
						</div>
						<Switch
							id="ech-enabled"
							class="shrink-0"
							:model-value="form.ech_enabled"
							@update:model-value="(v) => (form.ech_enabled = !!v)"
						/>
					</div>
				</section>

				<section class="flex flex-col gap-3.5">
					<h2
						:ref="
							(el) => {
								if (el) sectionRefs.mouflonKeys = el as HTMLElement;
							}
						"
						data-section="mouflonKeys"
						class="text-xs font-bold uppercase tracking-widest text-muted-foreground pb-2 border-b scroll-mt-28"
					>
						{{ t("settings.sections.mouflonKeys") }}
					</h2>
					<p class="text-xs text-muted-foreground leading-relaxed">
						{{ t("settings.mouflonKeysDesc") }}
						<code class="bg-muted px-1 py-0.5 rounded text-xs font-mono"
							>pkey → pdkey</code
						>
					</p>

					<!-- 同步配置 / Sync configuration -->
					<div
						:class="
							isMobile
								? 'flex flex-col gap-1.5'
								: 'flex items-center justify-between gap-6'
						"
					>
						<Label class="min-w-0 flex-1">{{
							t("settings.mouflonSyncUrl.label")
						}}</Label>
						<Input
							:model-value="form.mouflon_sync_url ?? ''"
							:placeholder="t('settings.mouflonSyncUrl.placeholder')"
							autocomplete="url"
							:class="isMobile ? 'w-full' : 'w-96 shrink-0'"
							@update:model-value="form.mouflon_sync_url = ($event as string) || null"
							@keyup.enter="saveProxy('mouflon_sync_url')"
							@blur="saveProxy('mouflon_sync_url')"
						/>
					</div>
					<div
						:class="
							isMobile
								? 'flex flex-col gap-1.5'
								: 'flex items-center justify-between gap-6'
						"
					>
						<Label class="min-w-0 flex-1">{{
							t("settings.mouflonSyncToken.label")
						}}</Label>
						<div
							:class="
								isMobile
									? 'flex w-full items-center gap-1.5'
									: 'flex w-96 shrink-0 items-center gap-1.5'
							"
						>
							<Input
								:model-value="form.mouflon_sync_token ?? ''"
								:placeholder="t('settings.mouflonSyncToken.placeholder')"
								:type="showToken ? 'text' : 'password'"
								autocomplete="off"
								class="flex-1"
								@update:model-value="
									form.mouflon_sync_token = ($event as string) || null
								"
								@keyup.enter="saveProxy('mouflon_sync_token')"
								@blur="saveProxy('mouflon_sync_token')"
							/>
							<Button
								type="button"
								variant="outline"
								size="icon"
								:title="showToken ? t('common.hide') : t('common.show')"
								@click="showToken = !showToken"
							>
								<EyeOff v-if="showToken" class="size-4" />
								<Eye v-else class="size-4" />
							</Button>
						</div>
					</div>

					<!-- 同步状态 + 手动同步按钮 / Sync status + manual sync button -->
					<div
						class="flex items-center justify-between gap-4 text-xs text-muted-foreground"
					>
						<div class="flex flex-col gap-0.5">
							<span
								>{{ t("settings.mouflonAutoSyncedAt")
								}}{{ formatTs(mouflonStore.auto_synced_at) }}</span
							>
							<span
								>{{ t("settings.mouflonManualUpdatedAt")
								}}{{ formatTs(mouflonStore.manual_updated_at) }}</span
							>
						</div>
						<Button
							type="button"
							variant="outline"
							size="sm"
							:disabled="syncing || !form.mouflon_sync_url"
							@click="syncKeys"
						>
							{{ syncing ? t("settings.mouflonSyncing") : t("settings.mouflonSync") }}
						</Button>
					</div>

					<!-- overflow-x-auto：窄屏时表格内部横向滚动，避免撑破整页产生全局横向滚动 /
					overflow-x-auto lets the table scroll internally on narrow screens instead of forcing page-level horizontal scroll -->
					<div v-if="mouflonRows.length" class="overflow-x-auto">
						<table class="w-full text-xs border-collapse">
							<thead>
								<tr>
									<th
										class="text-left px-2 py-1.5 border-b text-muted-foreground font-semibold"
									>
										{{ t("settings.mouflonTable.pkey") }}
									</th>
									<th
										class="text-left px-2 py-1.5 border-b text-muted-foreground font-semibold"
									>
										{{ t("settings.mouflonTable.pdkey") }}
									</th>
									<th
										class="text-left px-2 py-1.5 border-b text-muted-foreground font-semibold"
									>
										{{ t("settings.mouflonTable.keystream") }}
									</th>
									<th class="border-b"></th>
								</tr>
							</thead>
							<tbody>
								<tr v-for="row in mouflonRows" :key="row.pkey">
									<td
										class="px-2 py-1.5 border-b font-mono max-w-40 truncate"
										:title="row.pkey"
									>
										{{ row.pkey }}
									</td>
									<td
										class="px-2 py-1.5 border-b font-mono max-w-48 truncate"
										:title="row.pdkey"
									>
										{{ row.pdkey || "-" }}
									</td>
									<td
										class="px-2 py-1.5 border-b font-mono max-w-48 truncate"
										:title="row.keystream"
									>
										{{ row.keystream || "-" }}
									</td>
									<td class="px-2 py-1.5 border-b">
										<Button
											type="button"
											variant="destructive"
											size="sm"
											class="h-6 text-xs px-2"
											@click="removeKey(row.pkey)"
										>
											{{ t("common.delete") }}
										</Button>
									</td>
								</tr>
							</tbody>
						</table>
					</div>
					<p v-else class="text-xs text-muted-foreground">{{ t("settings.noKeys") }}</p>

					<!-- 移动端纵向排列保证输入框可用宽度；桌面端 flex-wrap 防横向溢出 /
					stack vertically on mobile so inputs keep usable width; flex-wrap on desktop prevents horizontal overflow -->
					<div
						:class="
							isMobile ? 'flex flex-col gap-2' : 'flex flex-wrap gap-2 items-center'
						"
					>
						<Input
							v-model="newPkey"
							placeholder="pkey"
							autocomplete="off"
							:class="
								isMobile
									? 'w-full font-mono text-xs'
									: 'min-w-24 flex-1 font-mono text-xs'
							"
						/>
						<Input
							v-model="newPdkey"
							placeholder="pdkey"
							autocomplete="off"
							:class="
								isMobile
									? 'w-full font-mono text-xs'
									: 'min-w-24 flex-2 font-mono text-xs'
							"
						/>
						<Input
							v-model="newKeystream"
							placeholder="keystream (hex)"
							autocomplete="off"
							:class="
								isMobile
									? 'w-full font-mono text-xs'
									: 'min-w-24 flex-2 font-mono text-xs'
							"
						/>
						<Button
							type="button"
							variant="outline"
							:class="isMobile ? 'w-full' : ''"
							@click="addKey"
							>{{ t("settings.addKey") }}</Button
						>
					</div>
					<p class="text-xs text-muted-foreground">
						{{ t("settings.mouflonKeystreamHint") }}
					</p>
					<p v-if="keyError" class="text-xs text-destructive">{{ keyError }}</p>
				</section>

				<section class="flex flex-col gap-3.5">
					<h2
						:ref="
							(el) => {
								if (el) sectionRefs.security = el as HTMLElement;
							}
						"
						data-section="security"
						class="text-xs font-bold uppercase tracking-widest text-muted-foreground pb-2 border-b scroll-mt-28"
					>
						{{ t("settings.sections.security") }}
					</h2>
					<p class="text-xs text-muted-foreground">
						{{ t("login.passwordStrengthHint") }}
					</p>
					<!-- 已设密码：修改 + 移除（无密码模式）/
					Password set: change + remove (no-password mode) -->
					<form
						v-if="authStore.passwordSet !== false"
						class="flex flex-col gap-3.5"
						@submit.prevent="submitChangePassword"
					>
						<input
							type="text"
							name="username"
							value="admin"
							autocomplete="username"
							class="sr-only"
							aria-hidden="true"
							tabindex="-1"
						/>
						<div
							:class="
								isMobile
									? 'flex flex-col gap-1.5'
									: 'flex items-center justify-between gap-6'
							"
						>
							<Label class="min-w-0 flex-1">{{
								t("login.changePassword.oldLabel")
							}}</Label>
							<Input
								v-model="changePwdForm.oldPwd"
								type="password"
								autocomplete="current-password"
								:class="isMobile ? 'w-full' : 'w-96 shrink-0'"
								:placeholder="t('login.changePassword.oldPlaceholder')"
							/>
						</div>
						<div
							:class="
								isMobile
									? 'flex flex-col gap-1.5'
									: 'flex items-center justify-between gap-6'
							"
						>
							<Label class="min-w-0 flex-1">{{
								t("login.changePassword.newLabel")
							}}</Label>
							<Input
								v-model="changePwdForm.newPwd"
								type="password"
								autocomplete="new-password"
								:class="isMobile ? 'w-full' : 'w-96 shrink-0'"
								:placeholder="t('login.changePassword.newPlaceholder')"
							/>
						</div>
						<p v-if="changePwdError" class="text-xs text-destructive">
							{{ changePwdError }}
						</p>
						<div
							:class="
								isMobile
									? 'flex flex-col gap-2 sm:flex-row sm:justify-end'
									: 'flex justify-end gap-3'
							"
						>
							<!-- 移除密码=进入无密码模式（免登录），弹窗内输当前密码确认 /
							Removing the password enters no-password mode (no login) — the dialog asks for the current password -->
							<Button
								type="button"
								variant="outline"
								class="text-destructive hover:text-destructive"
								@click="openRemovePwdDialog"
							>
								{{ t("login.removePassword.submit") }}
							</Button>
							<Button type="submit" variant="outline" :disabled="changePwdLoading">
								{{
									changePwdLoading
										? t("login.changePassword.submitting")
										: t("login.changePassword.submit")
								}}
							</Button>
						</div>
					</form>
					<!-- 无密码模式：初始设置密码（找回鉴权）/
					No-password mode: initial set-password form (re-enable auth) -->
					<form v-else class="flex flex-col gap-3.5" @submit.prevent="submitSetPassword">
						<p class="text-xs text-muted-foreground">
							{{ t("login.setPassword.noPasswordHint") }}
						</p>
						<input
							type="text"
							name="username"
							value="admin"
							autocomplete="username"
							class="sr-only"
							aria-hidden="true"
							tabindex="-1"
						/>
						<div
							:class="
								isMobile
									? 'flex flex-col gap-1.5'
									: 'flex items-center justify-between gap-6'
							"
						>
							<Label class="min-w-0 flex-1">{{
								t("login.setPassword.newLabel")
							}}</Label>
							<Input
								v-model="changePwdForm.setPwd"
								type="password"
								autocomplete="new-password"
								:class="isMobile ? 'w-full' : 'w-96 shrink-0'"
								:placeholder="t('login.changePassword.newPlaceholder')"
							/>
						</div>
						<p v-if="changePwdError" class="text-xs text-destructive">
							{{ changePwdError }}
						</p>
						<div :class="isMobile ? 'flex' : 'flex justify-end'">
							<Button type="submit" variant="outline" :disabled="setPwdLoading">
								{{
									setPwdLoading
										? t("login.setPassword.submitting")
										: t("login.setPassword.submit")
								}}
							</Button>
						</div>
					</form>
				</section>
			</section>
		</div>
		<!-- /scroll body -->

		<!-- 移除密码确认弹窗：输当前密码二次确认，防止越权解除鉴权 /
			Remove-password confirmation dialog: re-enter the current password
			to prevent unauthorized removal of auth -->
		<Dialog v-model:open="removePwdOpen">
			<DialogContent class="max-w-sm">
				<DialogHeader>
					<DialogTitle class="text-base">{{
						t("login.removePassword.dialogTitle")
					}}</DialogTitle>
					<DialogDescription class="text-sm">
						{{ t("login.removePassword.dialogDesc") }}
					</DialogDescription>
				</DialogHeader>
				<form class="flex flex-col gap-3" @submit.prevent="confirmRemovePassword">
					<input
						type="text"
						name="username"
						value="admin"
						autocomplete="username"
						class="sr-only"
						aria-hidden="true"
						tabindex="-1"
					/>
					<div class="flex flex-col gap-1.5">
						<Label for="remove-pwd-confirm">{{
							t("login.changePassword.oldLabel")
						}}</Label>
						<Input
							id="remove-pwd-confirm"
							v-model="removePwdInput"
							type="password"
							autocomplete="current-password"
							:placeholder="t('login.changePassword.oldPlaceholder')"
							autofocus
						/>
					</div>
					<p class="min-h-5 text-xs text-destructive">{{ removePwdError }}</p>
					<DialogFooter class="gap-2">
						<Button
							type="button"
							variant="outline"
							:disabled="removePwdLoading"
							@click="removePwdOpen = false"
						>
							{{ t("common.cancel") }}
						</Button>
						<Button type="submit" variant="destructive" :disabled="removePwdLoading">
							{{
								removePwdLoading
									? t("login.removePassword.submitting")
									: t("login.removePassword.submit")
							}}
						</Button>
					</DialogFooter>
				</form>
			</DialogContent>
		</Dialog>

		<!-- tools 缺组件的首选项确认 + 手动下载共用的 FFmpeg 下载对话框（含构建选择）；
			手动模式换标题/描述（取消不回退 PATH）/ Shared FFmpeg download dialog for
			the incomplete-tools preference confirm and manual downloads (with build
			selection); manual mode swaps title/desc (cancel doesn't revert to PATH) -->
		<FFmpegDownloadChoiceDialog
			v-model:open="ffmpegDownloadChoiceOpen"
			:download-options="pendingDownloadOptions"
			:title="manualDownloadMode ? t('settings.ffmpegDownload.dialogTitle') : undefined"
			:desc="manualDownloadMode ? t('settings.ffmpegDownload.dialogDesc') : undefined"
			@confirm="onFFmpegDownloadConfirm"
			@cancel="onFFmpegDownloadCancel"
		/>
	</div>
</template>
