<script setup lang="ts">
/**
 * StripChat 官方分类浏览页 / StripChat official category browse page
 *
 * 数据源为后端 `GET /api/sc/models`（v1 `/api/front/models` 平铺分页接口，
 * 经应用代理/ECH 通道访问）。一级分类（girls/couples/men/trans）+ 二级
 * 标签（filterGroupTags，均为对线上接口实测有效的 slug）+ 排序，无限滚动
 * 加载（IntersectionObserver 哨兵）。
 *
 * Data comes from backend `GET /api/sc/models` (the v1 `/api/front/models`
 * flat paginated endpoint, fetched through the app's proxy/ECH channel).
 * Top-level categories (girls/couples/men/trans) + second-level tags
 * (filterGroupTags — every slug below was verified live) + sort, with
 * IntersectionObserver-driven infinite scroll.
 */
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from "vue";
import { useI18n } from "vue-i18n";
import { ArrowDownUp, Check, Eye, EyeOff, Loader2, Play, Plus, Users, Vibrate } from "@lucide/vue";
import { call } from "@/lib/api";
import { toast } from "@/composables/useNotify";
import { useScrollbar } from "@/composables/useScrollbar";
import { useStreamersStore } from "@/stores/streamers";
import { useSettingsStore } from "@/stores/settings";
import { Button } from "@/components/ui/button";
import {
	Select,
	SelectContent,
	SelectItem,
	SelectTrigger,
	SelectValue,
} from "@/components/ui/select";

const { t } = useI18n();
const streamersStore = useStreamersStore();
const settingsStore = useSettingsStore();

// ─── 类型 / Types ───────────────────────────────────────────────────────────

/** 后端精简后的模型卡片字段 / Slim model-card fields normalized by the backend */
interface ScModel {
	username: string;
	model_id: number;
	status: string;
	viewers: number;
	country: string;
	is_hd: boolean;
	is_new: boolean;
	is_vr: boolean;
	is_mobile: boolean;
	is_non_nude: boolean;
	has_toy: boolean;
	preview: string | null;
	avatar: string | null;
	gender_group: string;
}

interface ScModelsResp {
	models: ScModel[];
	total: number;
	filtered: number;
}

// ─── 常量 / Constants ───────────────────────────────────────────────────────

/** 每页数量（上游 limit 上限 ~80，超限返回空）/ Page size (upstream limit caps ~80; beyond that it returns empty) */
const PAGE_SIZE = 40;

/** 一级分类（SC 官方 primaryTag——实测「男生」为 men，guys 会 400）/
 * Top-level categories (official SC primaryTag — "men" is correct; "guys" 400s) */
const PRIMARY_TAGS = ["girls", "couples", "men", "trans"] as const;

/** 二级标签 slug：外观/特质组（全部对线上接口实测返回非空）/
 * Second-level tag slugs — traits group (all verified non-empty against the live API) */
const TAG_SLUGS = [
	"ageTeen",
	"ageYoung",
	"ageMilf",
	"ageMature",
	"ethnicityAsian",
	"ethnicityWhite",
	"ethnicityEbony",
	"ethnicityLatino",
	"ethnicityIndian",
	"ethnicityMiddleEastern",
	"bodyTypePetite",
	"bodyTypeAthletic",
	"bodyTypeCurvy",
	"bodyTypeBBW",
	"specificsBigTits",
	"specificsBigAss",
	"specificsBigCock",
	"hairColorBlonde",
	"hairColorBlack",
	"hairColorRed",
	"subcultureGoth",
	"subcultureRomantic",
	"subcultureAnime",
	"subcultureStudent",
] as const;

/** 二级标签 slug：语言组（tagLanguage 前缀，实测在线数>0 的有效 slug）/
 * Second-level tag slugs — language group (tagLanguage-prefixed; only slugs
 * verified to return nonzero counts against the live API) */
const LANG_SLUGS = [
	"tagLanguageChinese",
	"tagLanguageJapanese",
	"tagLanguageKorean",
	"tagLanguageTaiwanese",
	"tagLanguageVietnamese",
	"tagLanguageThai",
	"tagLanguageFilipino",
	"tagLanguageHindi",
	"tagLanguageBengali",
	"tagLanguageUkrainian",
	"tagLanguageRomanian",
	"tagLanguageFrench",
	"tagLanguageItalian",
	"tagLanguageTurkish",
	"tagLanguageSpanish",
	"tagLanguageHungarian",
	"tagLanguageDutch",
	"tagLanguagePolish",
	"tagLanguageCzech",
	"tagLanguagePortuguese",
	"tagLanguageGreek",
] as const;

/** 直播状态 → 状态点颜色 / Live status → status-dot color */
function statusColor(status: string): string {
	if (status === "public") return "bg-green-500";
	if (status === "groupShow" || status === "ticketShow") return "bg-amber-500";
	if (status === "private" || status === "p2p" || status === "spy") return "bg-violet-500";
	return "bg-muted-foreground";
}

/** 原始 status → i18n key（stripchat.status.*）；未收录值回退原文 /
 * Raw status → i18n key (stripchat.status.*); unlisted values fall back to raw */
const STATUS_KEYS: Record<string, string> = {
	public: "stripchat.status.public",
	private: "stripchat.status.private",
	virtualPrivate: "stripchat.status.virtualPrivate",
	groupShow: "stripchat.status.groupShow",
	ticketShow: "stripchat.status.ticketShow",
	p2p: "stripchat.status.p2p",
	p2pVoice: "stripchat.status.p2pVoice",
	spy: "stripchat.status.spy",
	idle: "stripchat.status.idle",
	off: "stripchat.status.off",
};

function statusLabel(status: string): string {
	const key = STATUS_KEYS[status];
	return key ? t(key) : status || "—";
}

// ─── 状态 / State ───────────────────────────────────────────────────────────

const primaryTag = ref<(typeof PRIMARY_TAGS)[number]>("girls");
const tag = ref<string | null>(null);
const sortBy = ref<"stripRanking" | "trending">("stripRanking");
/** 仅看带互动玩具的主播：服务端过滤（上游 autoTagInteractiveToy 自动标签），
 *  与二级标签以 AND 叠加 / Toyed streamers only: server-side filter (upstream
 *  autoTagInteractiveToy auto-tag), ANDed with the second-level tag */
const toyOnly = ref(false);

const models = ref<ScModel[]>([]);
const loading = ref(false);
const loadingMore = ref(false);
const hasMore = ref(true);
const error = ref<string | null>(null);
const sentinel = ref<HTMLElement | null>(null);
/** 本页根滚动容器：页面在 App 外层滚动容器内又自成一层（h-full 阻断外层
 *  滚动），因此必须自行挂 overlay 滚动条样式与滚动显隐监听 /
 * This page's own root scroller: nested inside the App-level scroller (h-full
 * blocks the outer one from ever scrolling), so it must carry the overlay
 * scrollbar styling and its own reveal-on-scroll listener */
const scrollEl = ref<HTMLElement | null>(null);
useScrollbar(scrollEl);
const addingSet = ref<Set<string>>(new Set());
/** 已消耗的上游位次游标：按上游原始返回数推进，与去重后的展示列表长度
 *  解耦——排行榜实时变动，若用 models.length 作 offset，去重收缩后分页
 *  窗口会与上游位次错位重叠，重复反而越滤越多 /
 * Upstream position cursor, advanced by the RAW upstream count and decoupled
 * from the deduped list length — the ranking shifts live, so using
 * models.length as the offset would misalign and overlap pagination windows
 * once dedup shrinks the list, amplifying duplicates instead of removing them */
const nextOffset = ref(0);
/** 过滤条件世代号：每次切换分类/标签/排序递增。响应落地时世代不匹配
 *  即整体丢弃——切换标签无论在飞什么请求都视作作废，只有最新世代的
 *  结果能进入列表 /
 * Filter generation: bumped on every category/tag/sort change. Responses whose
 * captured generation no longer matches are discarded wholesale — switching
 * tags voids whatever is in flight, and only the latest generation's results
 * may enter the list */
let generation = 0;
/** 当前持有在飞请求的世代（-1 = 无在飞请求）。同世代内序列化分页请求，
 *  跨世代允许并存——旧世代请求的结果落地即丢弃，不阻塞新世代的 reset /
 * Generation owning the in-flight request (-1 = none). Serializes paginated
 * requests within one generation while allowing overlap across generations —
 * stale-generation responses are discarded on landing and never block the new
 * generation's reset */
let inflightGen = -1;
let observer: IntersectionObserver | null = null;

// ─── 隐私模式（本页独立键，与主页互不影响）/ Privacy mode (page-specific key, independent from the homepage) ───

type PrivacyMode = "off" | "live" | "all";
const PRIVACY_MODE_KEY = "sc.privacyMode.stripchat";
const privacyMode = ref<PrivacyMode>(
	(() => {
		// 未设置/非法值默认仅直播画面模糊（本页全部是在线卡片，live/all 等效）
		// Unset/invalid defaults to live-only blur (every card here is live, so
		// live/all are equivalent on this page)
		const v = localStorage.getItem(PRIVACY_MODE_KEY);
		return v === "off" || v === "all" ? v : "live";
	})(),
);
watch(privacyMode, (v) => localStorage.setItem(PRIVACY_MODE_KEY, v));

/** 已手动解除模糊的卡片（会话级，切过滤/刷新自然重置）/
 * Cards manually unblurred (session-scoped; resets on filter change) */
const unblurredSet = ref<Set<number>>(new Set());

/** 该卡片当前是否模糊（本页皆在线：live/all 均生效，off 不生效）/
 * Whether this card is blurred (all cards here are live: live/all both apply,
 * off disables) */
function shouldBlur(m: ScModel): boolean {
	return privacyMode.value !== "off" && !unblurredSet.value.has(m.model_id);
}

/** 隐私模式是否作用于本页（off 时连眼睛按钮都不显示）/
 * Whether privacy mode applies on this page (no eye button at all when off) */
const privacyApplies = computed(() => privacyMode.value !== "off");

function toggleBlur(m: ScModel) {
	const next = new Set(unblurredSet.value);
	if (next.has(m.model_id)) next.delete(m.model_id);
	else next.add(m.model_id);
	unblurredSet.value = next;
}

// ─── 缩略图 TLD 竞速（与主页 useFastThumbnail 同思路，但全列表共享一次结果）/
// Thumbnail TLD race (same idea as the homepage useFastThumbnail, but one
// winner shared by the whole list) ───

const CDN_TLDS = ["doppiocdn.net", "doppiocdn.com", "doppiocdn.org", "doppiocdn.live"];
/** 竞速胜出的 thumbs 主机 / Winning thumbs host from the TLD race */
const thumbsTld = ref<string | null>(null);

/** 用首张预览图竞速各 TLD，先加载成功者为赢家（全失败保持原样）/
 * Race all TLDs with the first preview URL — first to load wins
 * (keeps the original host when every TLD fails) */
function raceThumbsTld(sampleUrl: string) {
	if (thumbsTld.value) return;
	CDN_TLDS.forEach((tld) => {
		const img = new Image();
		img.onload = () => {
			if (!thumbsTld.value) thumbsTld.value = tld;
		};
		img.src = sampleUrl.replace(/doppiocdn\.[a-z]+/, `doppiocdn.${tld}`);
	});
}

/** 卡片预览地址：竞速完成后把 thumbs 主机替换成赢家 TLD /
 * Card preview URL: after the race, rewrite the thumbs host to the winner TLD */
function previewSrc(m: ScModel): string | null {
	const p = m.preview ?? m.avatar;
	if (!p) return null;
	if (thumbsTld.value && p.includes("doppiocdn.")) {
		return p.replace(/doppiocdn\.[a-z]+/, `doppiocdn.${thumbsTld.value}`);
	}
	return p;
}

// ─── 缩略图 / Thumbnails ─────────────────────────────────────────────────────

// ─── 加载 / Loading ─────────────────────────────────────────────────────────

/** 去重键：username 小写（上游唯一标识；小写防御大小写差异）/
 * Dedup key: lowercase username (upstream-unique; lowercase guards case variance) */
function dedupKey(m: ScModel): string {
	return m.username.toLowerCase();
}

async function loadPage(reset: boolean) {
	// 世代在入口捕获：此后异步等待期间用户可能切换过滤，落地时比对 /
	// The generation is captured at entry: the user may switch filters during
	// the await, and it is compared again on landing
	const gen = generation;
	// 同世代已有请求在飞 → 直接复用结果（等它落地即可），不再并发；
	// 旧世代请求在飞不拦截——它落地即被丢弃，本请求是新世代合法持有者 /
	// Same-generation request already in flight → reuse it (wait for its
	// landing) instead of firing a parallel one; an in-flight OLD-generation
	// request doesn't block — it's discarded on landing, and this request is
	// the new generation's legitimate owner
	if (inflightGen === gen) return;
	if (!reset && !hasMore.value) return;
	inflightGen = gen;
	if (reset) {
		loading.value = true;
		error.value = null;
		// reset 接管后旧世代续载的旋转圈不再有意义（其结果必被丢弃）/
		// Once a reset takes over, a stale generation's continue-load spinner is
		// meaningless (its result is guaranteed to be discarded)
		loadingMore.value = false;
	} else {
		loadingMore.value = true;
	}
	const offset = reset ? 0 : nextOffset.value;
	try {
		// 参数用 camelCase：Tauri invoke 自动转 snake_case 匹配 Rust 参数；
		// web 端由 COMMAND_MAP 显式映射到 snake_case query 参数
		// Args are camelCase: Tauri invoke auto-converts to snake_case for Rust
		// params; the web side maps them explicitly to snake_case query params
		// via COMMAND_MAP
		const res = await call<ScModelsResp>("list_sc_models", {
			primaryTag: primaryTag.value,
			tag: tag.value,
			sortBy: sortBy.value,
			offset,
			limit: PAGE_SIZE,
			toyOnly: toyOnly.value,
		});
		// 落地前世代已变迁（等待期间用户切换了过滤）→ 整体丢弃：
		// 不写列表、不动游标、不改 hasMore，全部交给新世代的请求处理 /
		// Generation moved on while awaiting (the user switched filters) →
		// discard wholesale: don't touch the list, the cursor, or hasMore —
		// everything is left to the new generation's request
		if (gen !== generation) return;
		const list = res.models ?? [];
		// 排行榜实时变动：同一主播可能跨页重复返回——第一页末尾的主播滑出
		// 名次后会在第二页开头再出现（用户看到「连着重复」），甚至同页内
		// 也可能重复。按 username 去重，页内/跨页一并过滤 /
		// The ranking shifts live: the same streamer can be returned across
		// pages — one sliding out of page one's tail reappears at page two's
		// head (the back-to-back duplicates users see), and even within a
		// single page. Dedupe by username, covering both cases
		const seen = new Set(reset ? [] : models.value.map(dedupKey));
		const fresh: ScModel[] = [];
		for (const m of list) {
			const k = dedupKey(m);
			if (seen.has(k)) continue;
			seen.add(k);
			fresh.push(m);
		}
		models.value = reset ? fresh : [...models.value, ...fresh];
		// 游标按原始返回数推进（非去重后的新增数），否则窗口错位重叠 /
		// Advance the cursor by the RAW count (not the deduped additions) —
		// otherwise windows misalign and overlap
		nextOffset.value = offset + list.length;
		// 返回不足一页即到底（上游 filteredCount 有封顶，不作依据；判定用
		// 原始页长——整页都是重复不代表上游到底）
		// Fewer than a page returned = end reached (upstream filteredCount is
		// capped, so it can't be trusted as the stop signal; the check uses
		// the RAW page length — a full page of duplicates doesn't mean the
		// upstream catalog is exhausted)
		hasMore.value = list.length >= PAGE_SIZE;
		// 首批预览图到位后启动 TLD 竞速（仅首次生效）
		// Kick off the TLD race once the first previews arrive (first call wins)
		const sample = list.find((m) => m.preview?.includes("doppiocdn."))?.preview;
		if (sample) raceThumbsTld(sample);
	} catch (e) {
		// 过期世代的错误同样丢弃——不能覆盖新世代正在加载的状态 /
		// Stale-generation errors are discarded too — they must not overwrite
		// the state of the new generation's in-flight load
		if (gen !== generation) return;
		error.value = e instanceof Error ? e.message : String(e);
		if (reset) {
			models.value = [];
			nextOffset.value = 0;
		}
		hasMore.value = false;
	} finally {
		// 只有持有者本人才能放下旗帜与转圈——旧世代请求后到时不得
		// 清掉新世代请求的加载态 / Only the owner may release the flags — a
		// stale request landing later must not clear the new generation's
		// loading state
		if (inflightGen === gen) {
			inflightGen = -1;
			loading.value = false;
			loadingMore.value = false;
		}
	}
}

/** 过滤条件变化 → 世代递增并同步复位分页状态（无论之前在加载什么都直接
 * 作废），然后从最新过滤条件从头加载；完成后同样补一次续载检查。
 * flush:'sync' 让世代在赋值当刻递增，关闭与续载循环交错的窗口 /
 * Filter changed → bump the generation and synchronously reset pagination
 * state (whatever was loading is voided), then reload from scratch with the
 * latest filters and re-run the fill check afterwards. flush:'sync' bumps the
 * generation the instant the ref is assigned, closing the interleaving window
 * with continue-load loops */
watch(
	[primaryTag, tag, sortBy, toyOnly],
	() => {
		generation++;
		hasMore.value = true;
		models.value = [];
		nextOffset.value = 0;
		void loadPage(true).then(() => fillViewport());
	},
	{ flush: "sync" },
);

// ─── 添加 / Add ─────────────────────────────────────────────────────────────

function isAdded(username: string): boolean {
	return streamersStore.streamers.some(
		(s) => s.username.toLowerCase() === username.toLowerCase(),
	);
}

async function addToRecord(username: string) {
	if (addingSet.value.has(username)) return;
	addingSet.value.add(username);
	try {
		await streamersStore.addStreamers([username]);
		toast(t("stripchat.addedToast", { username }), "success");
	} catch (e) {
		toast(e instanceof Error ? e.message : String(e), "error");
	} finally {
		addingSet.value.delete(username);
	}
}

// ─── 系统播放器播放转发流 / Play relay stream in the system player ──────────

/** 正在唤起播放器的卡片（防连点重复唤起）/ Cards currently launching a player (prevents double-click duplicates) */
const playingSet = ref<Set<string>>(new Set());

/** 点卡片：启动本地 /stream 转发监听并用系统播放器打开该主播的转发流 /
 * Card click: lazily start the local /stream listener and open the streamer's
 * relay stream in the system player */
async function playRelay(m: ScModel) {
	if (playingSet.value.has(m.username)) return;
	playingSet.value.add(m.username);
	try {
		await call<{ url: string; player: string }>("open_relay_stream", {
			username: m.username,
		});
	} catch (e) {
		const msg = e instanceof Error ? e.message : String(e);
		// 未找到播放器时给安装提示，自定义路径失效时给重选提示，其余错误原样透出 /
		// show an install hint when no player was found, a reselect hint when the
		// custom path is gone; surface other errors as-is
		toast(
			msg === "no_player"
				? t("stripchat.noPlayer")
				: msg === "player_missing"
					? t("stripchat.playerMissing")
					: t("stripchat.playFailed", { message: msg }),
			"error",
		);
	} finally {
		playingSet.value.delete(m.username);
	}
}

// ─── 状态轮询 / Status polling ──────────────────────────────────────────────

/** 单轮最多回刷的页数（逐页请求上游；限制深滚动时的请求量）/
 * Max pages refreshed per tick (fetched page-by-page upstream; bounds request
 * volume for deeply scrolled lists) */
const MAX_REFRESH_PAGES = 5;

/** 静默回刷已加载卡片的直播状态：按 username 合并字段，不重排列表、不动
 * 滚动位置（顺带更新预览图——缩略图本身随直播画面变化，等同「画面刷新」）。
 * Silently refresh live status of loaded cards: merge fresh fields by
 * username — no reordering, scroll position untouched (previews update too,
 * effectively a thumbnail refresh since they follow the live feed). */
async function refreshStatuses() {
	if (loading.value || loadingMore.value || models.value.length === 0) return;
	// 世代捕获：并发回刷耗时较长，期间用户切换过滤则结果整体作废，
	// 避免旧过滤的数据合并进新列表 / Capture the generation: the parallel
	// refresh takes a while, and if the user switches filters in the meantime
	// the result is voided wholesale — stale-filter data must not merge into
	// the new list
	const gen = generation;
	// 覆盖范围按已消耗的上游位次（nextOffset）而非去重后的展示长度——
	// 去重收缩后后者小于前者，用它会漏刷尾部主播的状态 /
	// Coverage follows the consumed upstream positions (nextOffset), not the
	// deduped list length — dedup shrinks the latter below the former, which
	// would leave tail streamers unrefreshed
	const pages = Math.min(Math.ceil(nextOffset.value / PAGE_SIZE), MAX_REFRESH_PAGES);
	const results = await Promise.allSettled(
		Array.from({ length: pages }, (_, i) =>
			call<ScModelsResp>("list_sc_models", {
				primaryTag: primaryTag.value,
				tag: tag.value,
				sortBy: sortBy.value,
				offset: i * PAGE_SIZE,
				limit: PAGE_SIZE,
				toyOnly: toyOnly.value,
			}),
		),
	);
	if (gen !== generation) return;
	const fresh = new Map<string, ScModel>();
	for (const r of results) {
		if (r.status === "fulfilled") {
			for (const m of r.value.models ?? []) fresh.set(m.username, m);
		}
	}
	if (fresh.size === 0) return;
	models.value = models.value.map((m) => fresh.get(m.username) ?? m);
}

let statusPollTimer: ReturnType<typeof setInterval> | null = null;

/** 按设置的轮询间隔（秒）重启定时器 / Restart the timer per the configured poll interval (seconds) */
function restartStatusPoll() {
	if (statusPollTimer) clearInterval(statusPollTimer);
	// 下限 10s 防止误配过密请求上游 / 10s floor guards against over-frequent upstream requests
	const secs = Math.max(10, settingsStore.settings.poll_interval_secs || 30);
	statusPollTimer = setInterval(() => void refreshStatuses(), secs * 1000);
}

/** 轮询间隔被改动（含设置跨端同步）→ 重启定时器 /
 * Poll interval changed (incl. settings synced from another client) → restart */
watch(() => settingsStore.settings.poll_interval_secs, restartStatusPoll);

// ─── 无限滚动 / Infinite scroll ─────────────────────────────────────────────

/** 无限滚动预载边距（px，与 IntersectionObserver 的 rootMargin 一致）/
 * Infinite-scroll prefetch margin in px (matches the observer's rootMargin) */
const PRELOAD_MARGIN = 600;

/** 哨兵是否仍在预载边距内：以滚动容器（哨兵的父元素）下缘为根计算，
 *  等价于 Observer 的 isIntersecting 判定 / Whether the sentinel is still
 *  inside the prefetch margin — measured against the bottom edge of the
 *  scroll container (the sentinel's parent), matching the observer's
 *  isIntersecting semantics */
function sentinelInMargin(): boolean {
	const el = sentinel.value;
	if (!el) return false;
	const rootBottom = el.parentElement?.getBoundingClientRect().bottom ?? window.innerHeight;
	return el.getBoundingClientRect().top <= rootBottom + PRELOAD_MARGIN;
}

/** 哨兵还压在预载边距内就续载下一页，直到被顶出边距或数据到底。
 *  IntersectionObserver 只在「交叉状态变化」时回调：首屏加载期间其首次
 *  回调被 `loading` 守卫早退后不会再触发；内容撑不满视口（大窗口/缩小
 *  页面）时哨兵始终留在边距内同样无回调——即「无法滚动 → 无法续载」的
 *  断档。滚动路径仍由 Observer 驱动，本函数兜住断档并统一续载逻辑。
 * Keep loading pages while the sentinel stays inside the prefetch margin,
 * until it is pushed out or the data is exhausted. IntersectionObserver only
 * reports crossing *changes*: its first callback can be early-returned by the
 * `loading` guard during the initial load and never refires, and when content
 * can't overflow the viewport (large window / zoomed-out page) the sentinel
 * stays inside the margin with no callbacks at all — the "can't scroll →
 * can't load" dead end. Scrolling stays observer-driven; this covers the gap
 * and unifies the continue-loading logic. */
async function fillViewport() {
	// 世代捕获：循环跨多次 await，期间切换过滤后本循环立即退出——
	// 续载决策交由新世代自己的 fill 链 / Capture the generation: the loop
	// spans multiple awaits, and once the user switches filters it exits
	// immediately — continue-loading decisions belong to the new generation's
	// own fill chain
	const gen = generation;
	await nextTick();
	while (
		gen === generation &&
		hasMore.value &&
		!loading.value &&
		!loadingMore.value &&
		sentinelInMargin()
	) {
		await loadPage(false);
		await nextTick();
	}
}

onMounted(() => {
	// 首屏后补一次续载：IO 首次回调可能已在 loading 中被消耗 /
	// Post-first-load fill: the IO's first callback may already have been
	// consumed while loading was true
	void loadPage(true).then(() => fillViewport());
	// 直接进入本页时设置可能尚未加载——先取设置再按其间隔启动轮询 /
	// Settings may be unloaded when landing here directly — fetch first so the
	// configured interval is used for the status poll
	if (!settingsStore.loaded) void settingsStore.fetchSettings();
	restartStatusPoll();
	observer = new IntersectionObserver(
		(entries) => {
			if (entries[0]?.isIntersecting) void fillViewport();
		},
		{ rootMargin: `${PRELOAD_MARGIN}px` },
	);
	if (sentinel.value) observer.observe(sentinel.value);
	// 窗口尺寸/页面缩放变化可能让内容重新装得下 → 补一次续载检查 /
	// Window resizes / page zoom can make content fit again → re-run the fill check
	window.addEventListener("resize", fillViewport);
});

onUnmounted(() => {
	observer?.disconnect();
	window.removeEventListener("resize", fillViewport);
	if (statusPollTimer) clearInterval(statusPollTimer);
});
</script>

<template>
	<!-- 根滚动容器：scrollbar-overlay 统一项目的隐藏式细滚动条（否则这里
		出现的是浏览器原生粗滚动条，与其他页面风格不一）；scrollbar-gutter
		恒定预留滚动条槽位——加载态（无溢出、无滚动条）与加载完（溢出、
		滚动条出现）之间容器宽度不再变化，右对齐控件组与 flex-wrap 标签
		不再跳动重排（与 SetupView 同一先例）/
		Root scroller: scrollbar-overlay unifies the project's auto-hiding thin
		scrollbar (otherwise this page shows the browser's native chunky
		scrollbar, inconsistent with every other page); scrollbar-gutter
		permanently reserves the scrollbar lane — the container width no longer
		changes between the loading state (no overflow, no scrollbar) and the
		loaded state (overflow, scrollbar present), so the right-aligned
		controls and flex-wrap tags stop jumping and reflowing (same precedent
		as SetupView) -->
	<div
		ref="scrollEl"
		class="flex h-full min-h-0 flex-col gap-4 overflow-y-auto [scrollbar-gutter:stable] scrollbar-overlay px-6 pt-6 pb-6"
	>
		<!-- 固定页头区：标题+一级页签随滚动钉在顶部。滚动容器带 pt-6 时，
			sticky top:0 钉在 padding 下缘，滑过的内容会在上方 padding 条带
		 透出——-top-6（钉点上移）+ -mt-6（吃掉容器 padding）+ pt-6（内部
		 补回）让底色向上铺满该条带；横向同理 -mx-6 px-6 /
			Pinned header zone: title + primary tabs stick while content
			scrolls. With a padded scroll container, sticky top:0 anchors below
			the padding band, letting scrolled content bleed through that strip —
			-top-6 (raises the anchor) + -mt-6 (absorbs the container padding)
			+ pt-6 (restores inner spacing) extends the background over it;
			-mx-6 px-6 does the same horizontally -->
		<div class="bg-background sticky -top-6 z-20 -mx-6 -mt-6 flex flex-col gap-4 px-6 pt-6">
			<!-- 页头：窄屏（<640px）改纵向——标题行在上、控件逐行全宽在下，
				标题不被挤压；宽屏保持左右布局 / Header: vertical below 640 px —
				title on top, controls stacked full-width below so the title isn't
				squeezed; wide screens keep the side-by-side layout -->
			<header class="flex flex-col gap-4 sm:flex-row sm:items-end sm:justify-between">
				<div>
					<h1 class="text-xl font-bold mb-0.5">{{ t("stripchat.title") }}</h1>
					<p class="text-sm text-muted-foreground">
						{{ t("stripchat.description") }}
					</p>
				</div>
				<div class="flex flex-col items-stretch gap-2 sm:flex-row sm:items-center">
					<!-- 互动玩具筛选开关：服务端过滤（上游 autoTagInteractiveToy 自动
						标签，与二级标签 AND 叠加）。激活态切换为实心 default
						变体——outline 上叠加 bg-primary/10 会被其 dark:bg-input/30
						变体盖掉且 10% 透明度本身也难以察觉。default 变体没有
						边框而 outline 有 1px 边框——激活态补 border-primary
						（与底色同色，不可见）占位，否则切换时宽度跳动 2px /
						Toy filter toggle: server-side filter (upstream
						autoTagInteractiveToy auto-tag, ANDed with the
						second-level tag). The active state switches to the solid
						default variant — bg-primary/10 layered on outline gets
						overridden by its dark:bg-input/30 variant and is too
						faint at 10% opacity anyway. The default variant has no
						border while outline carries a 1px one — the active state
						adds border-primary (same color as the background,
						invisible) to occupy the lane, otherwise toggling shifts
						the width by 2px -->
					<Button
						:variant="toyOnly ? 'default' : 'outline'"
						class="w-full cursor-pointer sm:w-auto sm:shrink-0"
						:class="toyOnly ? 'border border-primary' : ''"
						:aria-pressed="toyOnly"
						@click="toyOnly = !toyOnly"
					>
						<Vibrate class="size-4" />
						{{ t("stripchat.toyOnly") }}
					</Button>
					<Select v-model="privacyMode">
						<SelectTrigger
							class="w-full cursor-pointer sm:w-auto sm:shrink-0"
							:title="t('home.privacy.label')"
						>
							<EyeOff class="size-4 shrink-0 text-muted-foreground mr-1" />
							<SelectValue />
						</SelectTrigger>
						<SelectContent>
							<SelectItem value="off" class="cursor-pointer">{{
								t("home.privacy.off")
							}}</SelectItem>
							<SelectItem value="live" class="cursor-pointer">{{
								t("home.privacy.live")
							}}</SelectItem>
							<SelectItem value="all" class="cursor-pointer">{{
								t("home.privacy.all")
							}}</SelectItem>
						</SelectContent>
					</Select>
					<Select v-model="sortBy">
						<SelectTrigger class="w-full cursor-pointer gap-2 sm:w-auto sm:shrink-0">
							<ArrowDownUp class="size-4 shrink-0 text-muted-foreground mr-1" />
							<SelectValue />
						</SelectTrigger>
						<SelectContent>
							<SelectItem value="stripRanking" class="cursor-pointer">
								{{ t("stripchat.sort.stripRanking") }}
							</SelectItem>
							<SelectItem value="trending" class="cursor-pointer">
								{{ t("stripchat.sort.trending") }}
							</SelectItem>
						</SelectContent>
					</Select>
				</div>
			</header>

			<!-- 一级分类页签 / Primary-category tabs -->
			<div class="flex gap-1 border-b border-border shrink-0">
				<Button
					v-for="pt in PRIMARY_TAGS"
					:key="pt"
					variant="ghost"
					class="px-4 py-2 text-sm font-medium transition-colors border-b-2 -mb-px rounded-none cursor-pointer"
					:class="
						primaryTag === pt
							? 'border-primary text-foreground'
							: 'border-transparent text-muted-foreground hover:text-foreground'
					"
					@click="primaryTag = pt"
				>
					{{ t(`stripchat.tabs.${pt}`) }}
				</Button>
			</div>
		</div>
		<!-- /固定页头区 sticky header zone -->

		<!-- 二级标签（flex-wrap 换行平铺——桌面端横滚不易用，全部 chip 直接可见可点）
		     Second-level tags (flex-wrap layout — horizontal scrolling is awkward on
		     desktop, so all chips stay directly visible and clickable) -->
		<div class="flex shrink-0 flex-col gap-1.5 pb-1">
			<!-- 特征组 / Traits group -->
			<div class="flex flex-wrap items-center gap-1.5">
				<span class="text-xs text-muted-foreground">{{
					t("stripchat.groups.traits")
				}}</span>
				<button
					class="shrink-0 cursor-pointer rounded-full border px-3 py-1 text-xs transition-colors"
					:class="
						tag === null
							? 'border-primary bg-primary/10 text-primary'
							: 'border-border text-muted-foreground hover:border-primary/50 hover:text-foreground'
					"
					@click="tag = null"
				>
					{{ t("stripchat.tags.all") }}
				</button>
				<button
					v-for="slug in TAG_SLUGS"
					:key="slug"
					class="shrink-0 cursor-pointer rounded-full border px-3 py-1 text-xs transition-colors"
					:class="
						tag === slug
							? 'border-primary bg-primary/10 text-primary'
							: 'border-border text-muted-foreground hover:border-primary/50 hover:text-foreground'
					"
					@click="tag = tag === slug ? null : slug"
				>
					{{ t(`stripchat.tags.${slug}`) }}
				</button>
			</div>
			<!-- 语言组 / Language group -->
			<div class="flex flex-wrap items-center gap-1.5">
				<span class="text-xs text-muted-foreground">{{ t("stripchat.groups.langs") }}</span>
				<button
					v-for="slug in LANG_SLUGS"
					:key="slug"
					class="shrink-0 cursor-pointer rounded-full border px-3 py-1 text-xs transition-colors"
					:class="
						tag === slug
							? 'border-primary bg-primary/10 text-primary'
							: 'border-border text-muted-foreground hover:border-primary/50 hover:text-foreground'
					"
					@click="tag = tag === slug ? null : slug"
				>
					{{ t(`stripchat.tags.${slug}`) }}
				</button>
			</div>
		</div>

		<!-- 错误 / Error -->
		<p v-if="error" class="text-sm text-destructive">
			{{ t("stripchat.error", { message: error }) }}
		</p>

		<!-- 初次加载 / Initial loading -->
		<div v-if="loading" class="flex flex-1 items-center justify-center text-muted-foreground">
			<Loader2 class="h-6 w-6 animate-spin" />
		</div>

		<!-- 空态 / Empty -->
		<div
			v-else-if="models.length === 0 && !error"
			class="flex flex-1 items-center justify-center text-sm text-muted-foreground"
		>
			{{ t("stripchat.empty") }}
		</div>

		<!-- 网格 / Grid -->
		<div v-else class="grid grid-cols-[repeat(auto-fill,minmax(220px,1fr))] gap-3">
			<div
				v-for="m in models"
				:key="`${m.model_id}-${m.username}`"
				class="group relative cursor-pointer overflow-hidden rounded-lg border bg-card transition-shadow hover:shadow-md"
				:title="t('stripchat.play')"
				@click="playRelay(m)"
			>
				<!-- 预览图：contextmenu 仅在模糊时拦截（防止保存被模糊的原图），
					未模糊时保留正常菜单 / Preview image: context menu is suppressed
					only while blurred (keeps the original from being saved); the
					normal menu still works when visible -->
				<div
					class="relative aspect-video overflow-hidden bg-muted select-none"
					@contextmenu="shouldBlur(m) && $event.preventDefault()"
				>
					<!-- 模糊容器：blur-2xl + scale-110 掩盖羽化边缘 / Blur container: blur-2xl + scale-110 hides feathered edges -->
					<div
						class="absolute inset-0 transition-[filter,transform] duration-300"
						:class="shouldBlur(m) ? 'blur-2xl scale-110' : ''"
					>
						<img
							v-if="previewSrc(m)"
							:src="previewSrc(m)!"
							:alt="m.username"
							loading="lazy"
							class="h-full w-full object-cover [-webkit-touch-callout:none]"
						/>
						<div
							v-else
							class="flex h-full w-full items-center justify-center text-muted-foreground"
						>
							<Users class="h-8 w-8 opacity-40" />
						</div>
					</div>

					<!-- 播放浮层：悬停浮现的中央播放键；pointer-events-none 不拦截
						点击（整卡可点），唤起期间转圈 / Play overlay: a center play
						button fading in on hover; pointer-events-none keeps the whole
						card clickable, spinner shows while the player is launching -->
					<div
						class="pointer-events-none absolute inset-0 z-10 flex items-center justify-center opacity-0 transition-opacity group-hover:opacity-100"
					>
						<span
							class="flex size-12 items-center justify-center rounded-full bg-black/60 text-white"
						>
							<Loader2
								v-if="playingSet.has(m.username)"
								class="size-6 animate-spin"
							/>
							<Play v-else class="size-6 fill-current" />
						</span>
					</div>

					<!-- 隐私模式眼睛按钮：模糊适用时常驻，点击在模糊/清晰之间切换；
						位于添加按钮左侧（右下角已被占用）/
					     Privacy eye button: pinned while privacy mode applies; click
					     toggles blur on/off; sits left of the add button (bottom-right is
					     taken) -->
					<button
						v-if="privacyApplies"
						type="button"
						class="absolute bottom-2 right-11 z-10 size-7 rounded-md bg-black/55 text-white/90 flex items-center justify-center opacity-100 transition-opacity hover:bg-black/75 cursor-pointer"
						:title="
							shouldBlur(m)
								? t('streamerCard.revealImage')
								: t('streamerCard.blurImage')
						"
						@click.stop.prevent="toggleBlur(m)"
					>
						<Eye v-if="shouldBlur(m)" class="size-4" />
						<EyeOff v-else class="size-4" />
					</button>

					<!-- 左上：状态点 + 状态文字 / Top-left: status dot + label -->
					<div
						class="absolute left-2 top-2 flex items-center gap-1.5 rounded bg-black/60 px-1.5 py-0.5 text-[11px] text-white"
					>
						<span class="h-1.5 w-1.5 rounded-full" :class="statusColor(m.status)" />
						{{ statusLabel(m.status) }}
					</div>

					<!-- 右上：徽标 / Top-right: badges -->
					<div class="absolute right-2 top-2 flex gap-1">
						<span
							v-if="m.has_toy"
							class="flex items-center gap-0.5 rounded bg-pink-600/90 px-1.5 py-0.5 text-[10px] font-semibold text-white"
							:title="t('stripchat.toy')"
							><Vibrate class="h-3 w-3" />TOY</span
						>
						<span
							v-if="m.is_new"
							class="rounded bg-emerald-600/90 px-1.5 py-0.5 text-[10px] font-semibold text-white"
							>NEW</span
						>
						<span
							v-if="m.is_hd"
							class="rounded bg-black/60 px-1.5 py-0.5 text-[10px] font-semibold text-white"
							>HD</span
						>
						<span
							v-if="m.is_vr"
							class="rounded bg-violet-600/90 px-1.5 py-0.5 text-[10px] font-semibold text-white"
							>VR</span
						>
					</div>

					<!-- 底部信息条 / Bottom info bar -->
					<div
						class="absolute inset-x-0 bottom-0 flex items-end justify-between gap-2 bg-gradient-to-t from-black/80 via-black/40 to-transparent px-2.5 pb-2 pt-8"
					>
						<div class="min-w-0">
							<p class="truncate text-sm font-semibold text-white">
								{{ m.username }}
							</p>
							<p class="flex items-center gap-1 text-[11px] text-white/80">
								<Eye class="h-3 w-3" />
								{{ m.viewers.toLocaleString() }}
								<span v-if="m.country" class="uppercase"> · {{ m.country }} </span>
							</p>
						</div>
						<Button
							v-if="!isAdded(m.username)"
							size="icon"
							class="h-7 w-7 shrink-0 rounded-full"
							:title="t('stripchat.add')"
							:disabled="addingSet.has(m.username)"
							@click.stop="addToRecord(m.username)"
						>
							<Loader2
								v-if="addingSet.has(m.username)"
								class="h-3.5 w-3.5 animate-spin"
							/>
							<Plus v-else class="h-3.5 w-3.5" />
						</Button>
						<span
							v-else
							class="flex h-7 w-7 shrink-0 items-center justify-center rounded-full bg-emerald-600/80 text-white"
							:title="t('stripchat.added')"
						>
							<Check class="h-3.5 w-3.5" />
						</span>
					</div>
				</div>
			</div>
		</div>

		<!-- 无限滚动哨兵 / Infinite-scroll sentinel -->
		<div ref="sentinel" class="flex h-10 shrink-0 items-center justify-center">
			<Loader2 v-if="loadingMore" class="h-5 w-5 animate-spin text-muted-foreground" />
			<span v-else-if="!hasMore && models.length > 0" class="text-xs text-muted-foreground">
				{{ t("stripchat.end") }}
			</span>
		</div>
	</div>
</template>
