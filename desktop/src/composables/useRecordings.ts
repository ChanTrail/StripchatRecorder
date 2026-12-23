/**
 * 录制文件管理 Composable / Recording File Management Composable
 *
 * 管理录制文件列表的加载、分组、排序、选择和计时功能。
 * 文件按主播用户名分组，支持多列排序，并为正在录制的文件提供实时计时器。
 * 分组折叠状态仅记录用户收起的主播，并持久化到浏览器 localStorage。
 * 所有状态（录制中/合并中/后处理等）均来自后端 meta 文件的 `status` 字段。
 *
 * Manages loading, grouping, sorting, selection, and timing of recording files.
 * Files are grouped by streamer username, support multi-column sorting,
 * and provide a real-time timer for actively recording files.
 * Group collapse state records only user-collapsed streamers and is persisted
 * in browser localStorage.
 * All status (recording/merging/post-processing etc.) comes from the `status` field in backend meta files.
 */

import { ref, computed } from "vue";
import { call } from "@/lib/api";
import {
	loadCollapsedRecordingGroups,
	saveCollapsedRecordingGroups,
} from "@/lib/collapsedRecordingGroups";
import type { RecordingFile } from "@/types/recordings";
import { ArrowUpDown, ArrowUp, ArrowDown } from "@lucide/vue";

/** 支持的排序字段 / Supported sort keys */
export type SortKey = "started_at" | "size_bytes" | "video_duration_secs";
/** 排序方向 / Sort direction */
export type SortDir = "asc" | "desc";

/** 按主播分组的录制文件组 / Recording file group by streamer */
export interface Group {
	username: string;
	files: RecordingFile[];
	/** 组内所有文件的总大小（字节）/ Total size of all files in the group (bytes) */
	totalSize: number;
	/** 组内是否有正在录制的文件 / Whether any file in the group is currently recording */
	hasRecording: boolean;
}

/**
 * 从录制文件名中提取主播用户名。
 * 文件名格式为 `{username}_{YYYYMMDD}_{HHmmss}.ext`。
 *
 * Extract the streamer username from a recording filename.
 * Filename format: `{username}_{YYYYMMDD}_{HHmmss}.ext`
 */
export function usernameFromFile(f: RecordingFile): string {
	const stem = f.name.replace(/\.[^.]+$/, "");
	const parts = stem.split("_");
	return parts.slice(0, -2).join("_");
}

/**
 * 录制文件列表状态与操作。
 */
export function useRecordings() {
	/** 所有录制文件列表 / All recording files */
	const files = ref<RecordingFile[]>([]);
	/** 是否正在加载 / Whether loading */
	const loading = ref(false);
	/** 各文件的已录制时长（秒，实时递增）/ Elapsed recording duration per file (seconds, increments in real-time) */
	const elapsed = ref<Record<string, number>>({});
	/** 已选中的文件路径集合 / Set of selected file paths */
	const selected = ref<Set<string>>(new Set());
	/**
	 * 已折叠的分组用户名集合。
	 * 初始值来自浏览器 localStorage；未持久化的分组默认展开。
	 *
	 * Set of collapsed group usernames.
	 * The initial value comes from browser localStorage; groups not persisted
	 * there are expanded by default.
	 */
	const collapsedGroups = ref<Set<string>>(loadCollapsedRecordingGroups());
	/**
	 * 各分组当前渲染的行数上限（渐进披露）。大库存量下 DOM 节点数直接决定交互
	 * 延迟——实测 3072 行全渲染产生 ~15.7 万节点，任意点击的渲染耗时 1.6-2.6 秒。
	 * 展开的大分组只渲染前 INITIAL_VISIBLE_ROWS 行，其余通过"显示更多"按需追加。
	 *
	 * Per-group render row caps (progressive disclosure). DOM node count directly
	 * determines interaction latency at library scale — measured: 3072 fully-rendered
	 * rows produce ~157k nodes and any click takes 1.6-2.6 s to paint. Expanded large
	 * groups render only the first INITIAL_VISIBLE_ROWS rows; the rest append on demand.
	 */
	const visibleCounts = ref<Record<string, number>>({});
	/** 当前排序字段 / Current sort key */
	const sortKey = ref<SortKey>("started_at");
	/** 当前排序方向 / Current sort direction */
	const sortDir = ref<SortDir>("desc");

	/** 是否有 load 正在进行（并发守卫）/ Whether a load is in flight (concurrency guard) */
	let loadInFlight = false;
	/** 在 load 进行中是否又有新的加载请求（尾随重跑标记）/ Whether another load was requested mid-flight (trailing rerun flag) */
	let loadQueued = false;
	/** 计时器句柄：每秒递增录制时长 / Timer handle: increments recording duration every second */
	let tickTimer: ReturnType<typeof setInterval> | null = null;
	/** 计时器句柄：防抖刷新文件列表 / Timer handle: debounced file list refresh */
	let dirRefreshTimer: ReturnType<typeof setTimeout> | null = null;

	/**
	 * 后台重载的最小间隔（毫秒）：距上次加载开始不足该间隔时，循环迭代先补足等待。
	 * 后处理churn期间每个任务完成事件、目录 watcher 事件都会触发全量重载——
	 * 不设下限时重载首尾相接（每次都对几千条对象做深度响应式转换 + v-for diff），
	 * 主线程永远占满、点击完全无响应，而服务端也在磁盘争抢下车队化（实测单请求
	 * 可达 28 秒）。2 秒节奏把主线程占用降到个位数百分比，新产物/状态最迟
	 * ~2-3 秒可见，事件驱动的新鲜度不受实质影响。
	 *
	 * Minimum interval (ms) between background reloads: loop iterations first
	 * top up the wait when the previous load started less than this long ago.
	 * During post-processing churn every task-completion event and every
	 * dir-watcher event triggers a full reload — unthrottled, reloads run
	 * back-to-back (each performing deep reactive conversion of thousands of
	 * objects plus v-for diffing), permanently saturating the main thread so
	 * clicks never get through, while server-side requests convoy under disk
	 * contention (measured up to 28s for one request). A 2-second cadence
	 * drops main-thread utilization to single-digit percent; new outputs and
	 * states surface within ~2-3s at worst, leaving event-driven freshness
	 * effectively intact.
	 */
	const MIN_LOAD_INTERVAL_MS = 2000;
	/** 上次加载开始的时间戳（epoch ms），0 表示从未加载 / Timestamp (epoch ms) of the last load start; 0 = never loaded */
	let lastLoadStartAt = 0;

	function toggleSort(key: SortKey) {
		if (sortKey.value === key) {
			sortDir.value = sortDir.value === "desc" ? "asc" : "desc";
		} else {
			sortKey.value = key;
			sortDir.value = "desc";
		}
	}

	function sortIcon(key: SortKey) {
		if (sortKey.value !== key) return ArrowUpDown;
		return sortDir.value === "desc" ? ArrowDown : ArrowUp;
	}

	/**
	 * 按主播分组的文件列表（计算属性）。
	 * 直接按文件名提取用户名分组，无需额外的合并状态过滤。
	 *
	 * Files grouped by streamer (computed property).
	 * Groups directly by username extracted from filename, no merging state filtering needed.
	 */
	const groups = computed<Group[]>(() => {
		const map = new Map<string, RecordingFile[]>();

		for (const f of files.value) {
			const u = usernameFromFile(f);
			if (!map.has(u)) map.set(u, []);
			map.get(u)!.push(f);
		}

		const result: Group[] = [];
		for (const [username, list] of map) {
			const sorted = [...list].sort((a, b) => {
				let av: number, bv: number;
				if (sortKey.value === "started_at") {
					av = new Date(a.started_at).getTime();
					bv = new Date(b.started_at).getTime();
				} else if (sortKey.value === "size_bytes") {
					av = a.size_bytes;
					bv = b.size_bytes;
				} else {
					av = a.video_duration_secs ?? 0;
					bv = b.video_duration_secs ?? 0;
				}
				return sortDir.value === "desc" ? bv - av : av - bv;
			});
			result.push({
				username,
				files: sorted,
				totalSize: list.reduce((s, f) => s + f.size_bytes, 0),
				hasRecording: list.some((f) => f.is_recording),
			});
		}
		result.sort((a, b) => a.username.localeCompare(b.username));
		return result;
	});

	const allSelectableFiles = computed(() => files.value.filter((f) => !f.is_recording));
	const selectedCount = computed(() => selected.value.size);

	function getFileChecked(path: string) {
		return selected.value.has(path);
	}

	function setFileChecked(path: string) {
		// 替换式更新（一致性；单项成本同样从响应式记账中省掉）
		// Replacement-style update (for consistency; even single items save the
		// reactive bookkeeping cost)
		const next = new Set(selected.value);
		if (next.has(path)) next.delete(path);
		else next.add(path);
		selected.value = next;
	}

	function getGroupChecked(group: Group): boolean | "indeterminate" {
		const selectable = group.files.filter((f) => !f.is_recording);
		if (selectable.length === 0) return false;
		const n = selectable.filter((f) => selected.value.has(f.path)).length;
		if (n === 0) return false;
		if (n === selectable.length) return true;
		return "indeterminate";
	}

	function setGroupChecked(group: Group) {
		const selectable = group.files.filter((f) => !f.is_recording);
		const allSel = selectable.every((f) => selected.value.has(f.path));
		// 批量替换而非逐项 mutation：对响应式 Set 逐项 add/delete 会为每一项
		// 触发完整的依赖记账——3072 项分组实测单次点击 ~550ms；构造新集合再整体
		// 替换只触发一次响应式通知，成本降为毫秒级。
		// Batch-replace instead of per-item mutation: each add/delete on a reactive
		// Set triggers full dependency bookkeeping per item — measured ~550 ms per
		// click on a 3072-item group; building a new set and replacing wholesale
		// fires one reactive notification, cutting the cost to milliseconds.
		const next = new Set(selected.value);
		if (allSel) selectable.forEach((f) => next.delete(f.path));
		else selectable.forEach((f) => next.add(f.path));
		selected.value = next;
	}

	function getAllChecked(): boolean | "indeterminate" {
		const selectable = allSelectableFiles.value;
		if (selectable.length === 0) return false;
		const n = selectable.filter((f) => selected.value.has(f.path)).length;
		if (n === 0) return false;
		if (n === selectable.length) return true;
		return "indeterminate";
	}

	function setAllChecked() {
		const selectable = allSelectableFiles.value;
		const allSel = selectable.every((f) => selected.value.has(f.path));
		// 批量替换（原因见 setGroupChecked）/ Batch replacement (see setGroupChecked)
		const next = new Set(selected.value);
		if (allSel) selectable.forEach((f) => next.delete(f.path));
		else selectable.forEach((f) => next.add(f.path));
		selected.value = next;
	}

	/**
	 * 切换指定主播分组的折叠状态，并立即持久化到浏览器。
	 * 只存储当前仍处于折叠状态的用户名；重新展开后会从存储中移除。
	 *
	 * Toggle the collapsed state of a streamer group and immediately persist it
	 * in the browser. Only usernames that remain collapsed are stored; expanding
	 * a group removes it from storage again.
	 *
	 * Params：
	 * - `username` (`string`)：目标分组的主播用户名 / Streamer username of the target group
	 */
	function toggleGroup(username: string) {
		const next = new Set(collapsedGroups.value);
		if (next.has(username)) next.delete(username);
		else next.add(username);
		collapsedGroups.value = next;
		saveCollapsedRecordingGroups(next);
	}

	/** 展开大分组时首轮渲染的行数 / Rows rendered initially when a large group is expanded */
	const INITIAL_VISIBLE_ROWS = 50;
	/** 每次"显示更多"追加的行数 / Rows appended per "show more" click */
	const MORE_ROWS_STEP = 200;

	/**
	 * 分组当前应渲染的文件子集（渐进披露）。
	 * The file subset a group should currently render (progressive disclosure).
	 *
	 * Params：
	 * - `group` (`Group`)：目标分组 / Target group
	 */
	function visibleGroupFiles(group: Group): RecordingFile[] {
		const cap = visibleCounts.value[group.username] ?? INITIAL_VISIBLE_ROWS;
		return group.files.slice(0, cap);
	}

	/**
	 * 分组中尚未渲染的文件数。
	 * Files not yet rendered in a group.
	 *
	 * Params：
	 * - `group` (`Group`)：目标分组 / Target group
	 */
	function hiddenGroupCount(group: Group): number {
		const cap = visibleCounts.value[group.username] ?? INITIAL_VISIBLE_ROWS;
		return Math.max(0, group.files.length - cap);
	}

	/**
	 * 追加渲染更多行。
	 * Render additional rows.
	 *
	 * Params：
	 * - `username` (`string`)：分组用户名 / Group username
	 */
	function showMoreRows(username: string) {
		const cur = visibleCounts.value[username] ?? INITIAL_VISIBLE_ROWS;
		visibleCounts.value = { ...visibleCounts.value, [username]: cur + MORE_ROWS_STEP };
	}

	/**
	 * 渲染该分组全部行（注意：超大分组会显著增加 DOM 规模）。
	 * Render all rows of a group (warning: very large groups inflate DOM scale significantly).
	 *
	 * Params：
	 * - `username` (`string`)：分组用户名 / Group username
	 */
	function showAllRows(username: string, total: number) {
		visibleCounts.value = { ...visibleCounts.value, [username]: total };
	}

	/**
	 * 从后端加载录制文件列表，并重建计时器状态。
	 *
	 * 并发守卫：大库存量下单次加载可达数百毫秒，而后处理 churn 期间事件驱动的
	 * 刷新间隔仅数百毫秒——无守卫时稳定态会有 ~2 个重叠请求（叠加 sse-lagged
	 * 直达调用更多），每个请求都让服务端重复扫描+序列化。串行化后任何时刻最多
	 * 一个请求在飞；在飞期间到达的请求合并为一次尾随重跑（因为首次加载期间的
	 * 数据变化需要重新拉取才能反映）。
	 *
	 * Load recording file list from backend and rebuild timer state.
	 *
	 * Concurrency guard: with large libraries a single load can take hundreds of
	 * milliseconds while event-driven refreshes during pp churn arrive at similar
	 * intervals — unguarded, the steady state holds ~2 overlapping requests (plus
	 * direct sse-lagged calls), each making the server re-scan and re-serialize.
	 * Serialized, at most one request is in flight at any time; requests arriving
	 * mid-flight coalesce into one trailing rerun (needed because data changed
	 * during the first load).
	 */
	async function load() {
		if (loadInFlight) {
			loadQueued = true;
			return;
		}
		loadInFlight = true;
		try {
			do {
				loadQueued = false;
				// 最小间隔节流：距上次开始不足 2s 时先补足等待，churn 期间重载
				// 定速为 0.5 次/秒封顶；首次加载 lastLoadStartAt=0 不等待。
				// Min-interval throttling: when the previous load started less than
				// 2s ago, top up the wait first — reloads are capped at 0.5/s during
				// churn; the first load (lastLoadStartAt=0) never waits.
				const throttleWait = MIN_LOAD_INTERVAL_MS - (Date.now() - lastLoadStartAt);
				if (throttleWait > 0) {
					await new Promise((r) => setTimeout(r, throttleWait));
				}
				lastLoadStartAt = Date.now();
				loading.value = true;
				try {
					files.value = await call<RecordingFile[]>("list_recordings");
					rebuildElapsed();
					const paths = new Set(files.value.map((f) => f.path));
					for (const p of selected.value) {
						if (!paths.has(p)) selected.value.delete(p);
					}
				} finally {
					loading.value = false;
				}
			} while (loadQueued);
		} finally {
			loadInFlight = false;
		}
	}

	function rebuildElapsed() {
		const next: Record<string, number> = {};
		for (const f of files.value) {
			if (f.is_recording) {
				const current = elapsed.value[f.path] ?? 0;
				next[f.path] = Math.max(current, f.record_duration_secs ?? 0);
			}
		}
		elapsed.value = next;
	}

	function startTick() {
		if (tickTimer) return;
		tickTimer = setInterval(() => {
			for (const path of Object.keys(elapsed.value)) elapsed.value[path]++;
		}, 1000);
	}

	function stopTick() {
		if (tickTimer) {
			clearInterval(tickTimer);
			tickTimer = null;
		}
	}

	function scheduleDirRefresh(afterLoad?: () => void) {
		if (dirRefreshTimer) clearTimeout(dirRefreshTimer);
		dirRefreshTimer = setTimeout(async () => {
			dirRefreshTimer = null;
			await load();
			if (files.value.some((f) => f.is_recording)) startTick();
			else stopTick();
			afterLoad?.();
		}, 300);
	}

	function cleanup() {
		stopTick();
		if (dirRefreshTimer) {
			clearTimeout(dirRefreshTimer);
			dirRefreshTimer = null;
		}
	}

	return {
		files,
		loading,
		elapsed,
		selected,
		selectedCount,
		collapsedGroups,
		groups,
		load,
		rebuildElapsed,
		startTick,
		stopTick,
		scheduleDirRefresh,
		cleanup,
		toggleSort,
		sortIcon,
		toggleGroup,
		visibleGroupFiles,
		hiddenGroupCount,
		showMoreRows,
		showAllRows,
		getFileChecked,
		setFileChecked,
		getGroupChecked,
		setGroupChecked,
		getAllChecked,
		setAllChecked,
	};
}
