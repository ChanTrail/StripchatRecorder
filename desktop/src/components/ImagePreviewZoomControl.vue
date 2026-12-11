<!--
	图片预览缩放控制组件 / Image Preview Zoom Control Component

	默认仅以紧凑胶囊显示当前缩放百分比；指针悬停、键盘聚焦或触屏点按时，
	胶囊会以类似“灵动岛”的方式横向展开，额外提供对数缩放滑块与重置按钮。
	展开后点击百分比可切换为内联输入框，直接输入目标缩放倍率。组件样式使用
	Tailwind CSS 工具类，展开区域使用宽度与透明度过渡，避免显隐时出现生硬跳变。

	By default the compact pill only shows the current zoom percentage. On hover,
	keyboard focus, or touch activation it expands horizontally like a Dynamic
	Island, revealing a logarithmic zoom slider and a reset button. Clicking the
	percentage while expanded turns it into an inline input for typing a target
	zoom ratio. Component styling uses Tailwind CSS utilities, while width and
	opacity transitions keep expansion/collapse visually smooth.

	Props:
		zoomPercent: number - 当前缩放百分比 / Current zoom percentage

	Emits:
		update:zoomPercent(value: number) - 请求设置缩放百分比 / Request a zoom-percentage change
		reset() - 请求重置缩放与平移 / Request resetting zoom and translation
-->
<script setup lang="ts">
import { computed, nextTick, ref } from "vue";
import { onClickOutside, useEventListener, useFocusWithin } from "@vueuse/core";
import { RotateCcw } from "@lucide/vue";
import { SliderRange, SliderRoot, SliderThumb, SliderTrack } from "reka-ui";
import { useI18n } from "vue-i18n";
import { cn } from "@/lib/utils";
import {
	IMAGE_MAX_ZOOM_PERCENT,
	IMAGE_ZOOM_SLIDER_MAX_POSITION,
	IMAGE_ZOOM_SLIDER_MIN_POSITION,
	IMAGE_ZOOM_SLIDER_STEP_POSITION,
	calculateSteppedImageZoomPercent,
	calculateZoomPercentForSliderPosition,
	calculateZoomSliderPosition,
	parseImageZoomPercentInput,
} from "@/utils/imageZoom";

/** 组件属性 / Component props */
interface Props {
	/** 当前相对图片原始尺寸的整数缩放百分比 / Current integer zoom percentage relative to the image's natural size */
	zoomPercent: number;
}

const props = defineProps<Props>();

const emit = defineEmits<{
	/** 请求把缩放设置为指定百分比 / Request setting zoom to the given percentage */
	"update:zoomPercent": [value: number];
	/** 请求重置缩放与平移 / Request resetting zoom and translation */
	reset: [];
}>();

const { t } = useI18n();

/** 控件根元素引用 / Root element reference */
const rootRef = ref<HTMLElement | null>(null);
/** 百分比按钮引用 / Percentage button reference */
const percentButtonRef = ref<HTMLButtonElement | null>(null);
/** 百分比输入框引用 / Percentage input reference */
const percentInputRef = ref<HTMLInputElement | null>(null);
/** 是否因悬停而展开 / Whether the control is expanded because of hovering */
const hoverExpanded = ref(false);
/** 是否因触屏点按而手动展开 / Whether the control is manually expanded by a touch tap */
const manuallyExpanded = ref(false);
/** 是否正在内联编辑缩放百分比 / Whether the zoom percentage is being edited inline */
const isEditingPercent = ref(false);
/** 当前编辑会话是否由键盘触发；鼠标触发时在移出/提交后不应靠焦点继续撑开 / Whether the current editing session was started from the keyboard; pointer-started editing must not keep the island expanded through focus after pointer exit or commit */
const percentEditingStartedByKeyboard = ref(false);
/** 百分比输入框当前文本 / Current text in the percentage input */
const percentInputValue = ref("");
/** 百分比输入是否处于无效状态 / Whether the percentage input is currently invalid */
const percentInputInvalid = ref(false);
/** 指针按下时控件是否已经展开；click 发生前按钮可能已因聚焦而展开，必须提前捕获 / Whether the control was already expanded when the pointer went down; the button may become focused—and therefore expanded—before click, so this must be captured early */
let percentWasExpandedOnPointerDown = false;
/** 控件内部是否持有键盘焦点 / Whether keyboard focus is inside the control */
const { focused: focusExpanded } = useFocusWithin(rootRef);
/** 当前焦点是否由控件内的指针按下产生；这类焦点不应在鼠标移出后继续撑开胶囊 / Whether the current focus was produced by a pointer press inside the control; such focus must not keep the pill expanded after the pointer leaves */
let pointerDrivenFocusWithin = false;
/** focusin 前是否存在尚未释放的控件内指针按下；reka-ui 会在 pointerdown 阶段同步聚焦滑块 / Whether an unreleased pointer press inside the control exists before focusin; reka-ui focuses the slider synchronously during pointerdown */
let pointerFocusCandidate = false;
/** 在控件内按下且尚未释放的指针 ID；拖拽滑块离开胶囊时要等指针释放后再清理焦点 / Pointer IDs pressed inside the control and not yet released; focus cleanup is deferred until release when a slider drag leaves the pill */
const activeControlPointerIds = new Set<number>();
/** 控件当前是否处于展开状态 / Whether the control is currently expanded */
const isExpanded = computed(
	() => hoverExpanded.value || manuallyExpanded.value || focusExpanded.value,
);

/**
 * 根据倍率文本计算数字列宽度。
 *
 * 外层胶囊已经预留最大宽度；数字列本身则随位数收窄，使“数字 + %”作为整体
 * 在固定宽度内保持视觉居中。宽度以 ch 为基准并增加少量余量，避免四位数在
 * 输入框中紧贴右侧而发生裁剪。
 *
 * Calculate the digit-column width for a zoom text.
 *
 * The outer pill already reserves the maximum width, while the digit column itself
 * narrows with the digit count so “digits + %” remains visually centered inside
 * that fixed width. The width is ch-based with a small allowance, preventing
 * four-digit values from hugging the input's right edge and being clipped.
 *
 * Params：
 * - text: string —— 当前显示或输入的倍率文本 / Current displayed or typed zoom text
 *
 * @returns 可用于 style 绑定的 CSS 宽度 / CSS width suitable for a style binding
 */
function calculateZoomDigitColumnWidth(text: string): string {
	const visibleCharacters = Array.from(text.replace(/[\s%]/g, ""));
	const characterCount = Math.min(
		String(IMAGE_MAX_ZOOM_PERCENT).length,
		Math.max(1, visibleCharacters.length),
	);
	return `calc(${characterCount}ch + 0.2em)`;
}

/** 显示状态数字列样式 / Digit-column style for the display state */
const percentDisplayDigitStyle = computed(() => ({
	width: calculateZoomDigitColumnWidth(String(props.zoomPercent)),
}));
/** 输入状态数字列样式 / Digit-column style for the editing state */
const percentInputDigitStyle = computed(() => ({
	width: calculateZoomDigitColumnWidth(percentInputValue.value),
}));

/**
 * 读取滑块当前应采用的对数位置。
 * Read the logarithmic position currently used by the slider.
 *
 * Params：
 * 无 / None.
 *
 * @returns reka-ui Slider 所需的单值数组 / Single-value array required by the reka-ui Slider
 */
function readSliderPosition(): number[] {
	return [calculateZoomSliderPosition(props.zoomPercent)];
}

/**
 * 把滑块位置转换为缩放百分比并通知父组件。
 * Convert a slider position to a zoom percentage and notify the parent.
 *
 * Params：
 * - value: number[] | undefined —— reka-ui Slider 的单值数组 / Single-value array from the reka-ui Slider
 */
function writeSliderPosition(value: number[] | undefined) {
	const position = value?.[0];
	if (typeof position !== "number" || !Number.isFinite(position)) return;
	emit("update:zoomPercent", calculateZoomPercentForSliderPosition(position, props.zoomPercent));
}

/** 缩放百分比与滑块位置之间的双向桥接 / Two-way bridge between zoom percentage and slider position */
const sliderPositionModel = computed({
	get: readSliderPosition,
	set: writeSliderPosition,
});

/**
 * 实时判断当前设备是否支持稳定悬停。
 *
 * 不缓存 MediaQueryList：Chrome 的移动/触摸仿真可能更新 matchMedia 结果，
 * 但不向仿真前创建的 MediaQueryList 可靠派发 change 事件。
 *
 * Check at runtime whether the current device supports reliable hover.
 *
 * The MediaQueryList result is intentionally not cached: Chrome's mobile/touch
 * emulation can update matchMedia results without reliably dispatching change
 * events to MediaQueryList objects created before emulation began.
 *
 * Params：
 * 无 / None.
 *
 * @returns 支持稳定悬停时为 true / True when reliable hover is supported
 */
function isHoverCapableNow(): boolean {
	return window.matchMedia("(hover: hover) and (pointer: fine)").matches;
}

/**
 * 在没有活动指针按压时移除由鼠标点击产生的内部焦点。
 *
 * 鼠标点击滑块或重置按钮只是瞬时操作；如果把焦点留在控件内，`focus-within`
 * 会在指针移出后继续撑开胶囊。键盘产生的焦点不会走这里，因此键盘用户仍可
 * 依靠焦点保持滑块与重置按钮可达。
 *
 * Remove internal focus produced by mouse clicks when no pointer press is active.
 *
 * Clicking the slider or reset button with a mouse is a transient action; leaving
 * that focus inside the control would keep the pill expanded through `focus-within`
 * after the pointer leaves. Keyboard-produced focus never takes this path, so
 * keyboard users can still rely on focus to keep the slider and reset reachable.
 *
 * Params：
 * 无 / None.
 */
function blurPointerDrivenFocusWhenIdle() {
	if (!pointerDrivenFocusWithin || activeControlPointerIds.size > 0) return;
	const activeElement = document.activeElement;
	if (activeElement instanceof HTMLElement && rootRef.value?.contains(activeElement)) {
		activeElement.blur();
	}
	pointerDrivenFocusWithin = false;
}

/**
 * 在捕获阶段记录控件内按下的指针。
 *
 * 必须在捕获阶段处理：reka-ui 的滑块会在自身 pointerdown 冒泡前同步聚焦拇指，
 * 若等到冒泡阶段再记录，focusin 将无从得知这次焦点来自指针。
 *
 * Record pointer presses inside the control during the capture phase.
 *
 * This must happen in capture phase: reka-ui's slider synchronously focuses its
 * thumb before its own pointerdown bubbles, so waiting for bubble phase would
 * leave focusin unable to tell that the focus came from a pointer.
 *
 * Params：
 * - event: PointerEvent —— 指针按下事件 / Pointer-down event
 */
function onControlPointerDownCapture(event: PointerEvent) {
	activeControlPointerIds.add(event.pointerId);
	pointerFocusCandidate = true;
}

/**
 * 指针释放或取消后清理按压状态，并在胶囊已经失去悬停时补齐焦点清理。
 * Clear press state after pointer release/cancellation and finish deferred focus
 * cleanup when the pill has already lost hover.
 *
 * Params：
 * - event: PointerEvent —— 指针结束事件 / Pointer-finish event
 */
function onWindowPointerFinish(event: PointerEvent) {
	if (!activeControlPointerIds.delete(event.pointerId)) return;
	if (activeControlPointerIds.size === 0) pointerFocusCandidate = false;
	if (!hoverExpanded.value) blurPointerDrivenFocusWhenIdle();
}

useEventListener("pointerup", onWindowPointerFinish, { capture: true, passive: true });
useEventListener("pointercancel", onWindowPointerFinish, { capture: true, passive: true });

/**
 * 根据 focusin 发生前的输入路径标记内部焦点来源。
 * Mark the origin of inner focus from the input path preceding focusin.
 *
 * Params：
 * 无 / None.
 */
function onControlFocusIn() {
	pointerDrivenFocusWithin = pointerFocusCandidate;
}

/**
 * 焦点完全离开控件后重置指针焦点来源，避免影响下一次键盘或脚本聚焦。
 * Reset the pointer-focus origin after focus leaves the control entirely so it
 * cannot affect the next keyboard- or script-driven focus.
 *
 * Params：
 * - event: FocusEvent —— 焦点离开事件 / Focus-out event
 */
function onControlFocusOut(event: FocusEvent) {
	const nextFocusTarget = event.relatedTarget;
	if (!(nextFocusTarget instanceof Node) || !rootRef.value?.contains(nextFocusTarget)) {
		pointerDrivenFocusWithin = false;
	}
}

/**
 * 处理鼠标进入控件；仅在支持稳定悬停的设备上展开。
 * Handle pointer entry; expand only on devices with reliable hover.
 *
 * Params：
 * 无 / None.
 */
function onMouseEnter() {
	if (isHoverCapableNow()) hoverExpanded.value = true;
}

/**
 * 处理鼠标离开控件，结束悬停展开状态。
 * Handle pointer leaving the control and end hover expansion.
 *
 * Params：
 * 无 / None.
 */
function onMouseLeave() {
	hoverExpanded.value = false;
	// 鼠标发起的编辑不应靠输入框焦点把胶囊继续撑开；离开时按失焦规则静默提交合法输入。
	// Pointer-started editing must not keep the pill expanded merely because the input
	// is focused; leaving the control silently commits valid input using the blur rules.
	if (isHoverCapableNow() && isEditingPercent.value && !percentEditingStartedByKeyboard.value) {
		void settlePercentInputSilently();
	}
	if (isHoverCapableNow()) blurPointerDrivenFocusWhenIdle();
}

/**
 * 在百分比按钮的 pointerdown 阶段记录展开状态。
 *
 * 触屏设备首次点按时，浏览器会在 click 之前聚焦按钮；而 focus-within 又会让
 * 控件进入展开状态。如果不提前记录，首次点按会被误判为“展开后的再次点击”。
 *
 * Record the expansion state during the percentage button's pointerdown phase.
 *
 * On touch devices the browser focuses the button before click, and focus-within
 * then expands the control. Without capturing the earlier state, the first tap
 * would be misinterpreted as a second tap on an already-expanded control.
 *
 * Params：
 * 无 / None.
 */
function onPercentPointerDown() {
	percentWasExpandedOnPointerDown = isExpanded.value;
}

/**
 * 开始编辑缩放百分比，并选中当前值便于直接替换。
 * Start editing the zoom percentage and select the current value for easy replacement.
 *
 * Params：
 * - startedByKeyboard: boolean —— 本次编辑是否由键盘触发 / Whether this editing session was triggered from the keyboard
 */
async function startPercentEditing(startedByKeyboard: boolean) {
	percentInputValue.value = String(props.zoomPercent);
	percentInputInvalid.value = false;
	percentEditingStartedByKeyboard.value = startedByKeyboard;
	isEditingPercent.value = true;
	await nextTick();
	percentInputRef.value?.focus();
	percentInputRef.value?.select();
}

/**
 * 读取输入框中解析并限制范围后的缩放百分比。
 * Read the parsed and clamped zoom percentage from the input.
 *
 * Params：
 * 无 / None.
 *
 * @returns 合法整数百分比；输入不是数字时为 null / Valid integer percentage, or null when the input is not numeric
 */
function readParsedPercentInput(): number | null {
	return parseImageZoomPercentInput(percentInputValue.value);
}

/**
 * 关闭百分比编辑器，可按需把焦点返回到百分比按钮。
 * Close the percentage editor and optionally return focus to the percentage button.
 *
 * Params：
 * - refocusButton: boolean —— 是否重新聚焦百分比按钮 / Whether to refocus the percentage button
 */
async function closePercentEditor(refocusButton: boolean) {
	// 只有键盘发起的编辑才恢复按钮焦点；鼠标发起的编辑若恢复焦点，会让
	// focus-within 在鼠标移出后继续撑开胶囊。
	// Only keyboard-started editing restores button focus. Restoring focus after
	// pointer-started editing would keep the pill expanded through focus-within
	// even after the pointer leaves.
	const shouldRefocusButton = refocusButton && percentEditingStartedByKeyboard.value;
	isEditingPercent.value = false;
	percentInputInvalid.value = false;
	percentEditingStartedByKeyboard.value = false;
	if (!shouldRefocusButton) return;
	await nextTick();
	percentButtonRef.value?.focus();
}

/**
 * 提交百分比输入。输入非法时保持编辑状态并选中内容，便于用户立即修正。
 * Commit the percentage input. Invalid input keeps the editor open and selects
 * its content so the user can correct it immediately.
 *
 * Params：
 * - refocusButton: boolean —— 提交成功后是否重新聚焦百分比按钮 / Whether to refocus the percentage button after a successful commit
 *
 * @returns 输入合法并已结束时为 true / True when the input was valid and the editor closed
 */
async function commitPercentInput(refocusButton: boolean): Promise<boolean> {
	const nextPercent = readParsedPercentInput();
	if (nextPercent === null) {
		percentInputInvalid.value = true;
		percentInputRef.value?.focus();
		percentInputRef.value?.select();
		return false;
	}
	if (nextPercent !== props.zoomPercent) emit("update:zoomPercent", nextPercent);
	await closePercentEditor(refocusButton);
	return true;
}

/**
 * 取消百分比输入并恢复显示按钮。
 * Cancel percentage input and restore the display button.
 *
 * Params：
 * 无 / None.
 */
async function cancelPercentInput() {
	await closePercentEditor(true);
}

/**
 * 处理百分比按钮点击。未展开的触屏首次点按只负责展开；展开后的点击则进入
 * 内联编辑。桌面设备通常已通过 hover/focus 展开，因此点击可直接输入。
 *
 * Handle percentage-button clicks. A first touch tap on a collapsed control only
 * expands it; a click while expanded enters inline editing. Desktop devices are
 * normally already expanded through hover/focus, so clicking can edit directly.
 *
 * Params：
 * - event: MouseEvent —— 点击事件 / Click event
 */
function onPercentClick(event: MouseEvent) {
	if (isEditingPercent.value) return;
	// 键盘触发 click 时 detail 为 0；此时按钮必然已因 focus-within 而处于展开状态。
	// Keyboard-triggered clicks have detail 0; in that case the button is already
	// expanded through focus-within.
	const wasExpandedBeforeActivation = event.detail === 0 ? true : percentWasExpandedOnPointerDown;
	if (!wasExpandedBeforeActivation) {
		if (!isHoverCapableNow()) manuallyExpanded.value = true;
		return;
	}
	void startPercentEditing(event.detail === 0);
}

/**
 * 输入内容变化后清除无效状态，让用户继续修正。
 * Clear the invalid state as the input changes so the user can continue correcting it.
 *
 * Params：
 * 无 / None.
 */
function onPercentInput() {
	percentInputInvalid.value = false;
}

/**
 * 处理输入框键盘提交与取消。
 * Handle keyboard commit and cancellation in the input.
 *
 * Params：
 * - event: KeyboardEvent —— 键盘事件 / Keyboard event
 */
function onPercentInputKeydown(event: KeyboardEvent) {
	if (event.key === "Enter") {
		event.preventDefault();
		void commitPercentInput(true);
	} else if (event.key === "Escape") {
		event.preventDefault();
		void cancelPercentInput();
	}
}

/**
 * 静默结束输入：合法输入先提交，非法输入按取消处理，且不恢复内部焦点。
 * Silently finish editing: commit valid input first, treat invalid input as a
 * cancellation, and do not restore focus inside the control.
 *
 * Params：
 * 无 / None.
 */
async function settlePercentInputSilently() {
	const nextPercent = readParsedPercentInput();
	if (nextPercent !== null && nextPercent !== props.zoomPercent) {
		emit("update:zoomPercent", nextPercent);
	}
	await closePercentEditor(false);
}

/**
 * 输入框失焦时静默提交合法输入；非法输入按取消处理，避免打断用户的外部操作。
 * Silently commit valid input when it loses focus; invalid input is treated as a
 * cancellation so it does not interrupt the user's outside interaction.
 *
 * Params：
 * 无 / None.
 */
function onPercentInputBlur() {
	if (!isEditingPercent.value) return;
	void settlePercentInputSilently();
}

/**
 * 点击控件外部时退出触屏手动展开状态，静默提交合法输入，并移除内部焦点。
 * Exit touch-triggered manual expansion, silently commit valid input, and remove
 * inner focus when the user interacts outside the control.
 *
 * Params：
 * 无 / None.
 */
function collapseForOutsideInteraction() {
	if (isEditingPercent.value) void settlePercentInputSilently();
	manuallyExpanded.value = false;
	const activeElement = document.activeElement;
	if (activeElement instanceof HTMLElement && rootRef.value?.contains(activeElement)) {
		activeElement.blur();
	}
}

onClickOutside(rootRef, collapseForOutsideInteraction);

/**
 * 处理控件上的滚轮缩放。控件会拦截滚轮，避免事件继续冒泡到图片视口后
 * 以底部控件位置为锚点缩放；这里改用与图片查看器一致的固定百分点步进。
 *
 * Handle wheel zoom on the control. The control intercepts wheel events so they
 * do not bubble to the image viewport and zoom around the bottom control; the
 * same fixed percentage-point step as the image viewer is used instead.
 *
 * Params：
 * - event: WheelEvent —— 滚轮事件 / Wheel event
 */
function onControlWheel(event: WheelEvent) {
	const nextPercent = calculateSteppedImageZoomPercent(
		props.zoomPercent,
		event.deltaY > 0 ? -1 : 1,
	);
	if (nextPercent !== props.zoomPercent) emit("update:zoomPercent", nextPercent);
}

/**
 * 处理重置按钮点击，通知父组件恢复适配缩放与初始平移。
 * Handle reset-button clicks and ask the parent to restore fit zoom and initial translation.
 *
 * Params：
 * 无 / None.
 */
function onResetClick() {
	emit("reset");
}
</script>

<template>
	<div
		ref="rootRef"
		class="zoom-control flex h-9 items-center overflow-hidden rounded-full border text-white backdrop-blur-sm transition-[background-color,border-color,box-shadow] duration-200"
		:class="
			isExpanded
				? 'is-expanded border-white/15 bg-black/80 shadow-[0_10px_30px_rgba(0,0,0,0.32)]'
				: 'border-white/10 bg-black/60 shadow-[0_8px_24px_rgba(0,0,0,0.24)]'
		"
		@mouseenter="onMouseEnter"
		@mouseleave="onMouseLeave"
		@focusin="onControlFocusIn"
		@focusout="onControlFocusOut"
		@wheel.prevent.stop="onControlWheel"
		@pointerdown.capture="onControlPointerDownCapture"
		@pointerdown.stop
		@pointermove.stop
		@pointerup.stop
		@mousedown.stop
		@mouseup.stop
		@touchstart.stop
		@touchmove.stop
		@touchend.stop
		@click.stop
		@contextmenu.stop
	>
		<!-- 倍率段固定为 4.5rem，足以容纳最大 1000%；显示与输入状态共用同一宽度，避免位数变化导致灵动岛反复伸缩。 / The percentage segment is fixed at 4.5rem, enough for the 1000% maximum; display and editing states share that width so digit-count changes do not resize the island. -->
		<div
			v-if="isEditingPercent"
			class="zoom-percent-editor flex h-full w-[4.5rem] items-center justify-center rounded-l-full rounded-r-none px-2 text-xs leading-none font-medium whitespace-nowrap transition-colors select-none"
			:class="
				percentInputInvalid
					? 'bg-red-500/25 ring-1 ring-red-300/70 ring-inset'
					: 'bg-white/10'
			"
		>
			<input
				ref="percentInputRef"
				v-model="percentInputValue"
				class="zoom-percent-input h-full flex-none border-0 bg-transparent p-0 text-right text-xs font-medium text-white tabular-nums caret-white outline-none placeholder:text-white/40"
				:style="percentInputDigitStyle"
				type="text"
				inputmode="decimal"
				autocomplete="off"
				spellcheck="false"
				enterkeyhint="done"
				:aria-label="t('recordings.zoomPercentInput')"
				:aria-invalid="percentInputInvalid"
				@input="onPercentInput"
				@keydown.stop="onPercentInputKeydown"
				@blur="onPercentInputBlur"
				@click.stop
			/>
			<span class="zoom-percent-sign ml-0.5 flex-none text-white/80" aria-hidden="true"
				>%</span
			>
		</div>
		<button
			v-else
			ref="percentButtonRef"
			type="button"
			:class="
				cn(
					'zoom-percent flex h-full w-[4.5rem] cursor-pointer items-center justify-center px-2 text-xs leading-none font-medium whitespace-nowrap transition-[background-color,border-radius] duration-200 outline-none select-none hover:bg-white/10 focus-visible:ring-2 focus-visible:ring-white/75 focus-visible:ring-inset',
					isExpanded ? 'rounded-l-full rounded-r-none' : 'rounded-full',
				)
			"
			:aria-expanded="isExpanded"
			@pointerdown="onPercentPointerDown"
			@click="onPercentClick"
		>
			<!-- 数字列宽度与输入状态按同一规则随位数变化，既保持整体居中，也确保切换编辑时字形位置不动。 / The digit column follows the same width rule in display and editing states, keeping the value centered while preventing glyph movement when editing starts. -->
			<span
				class="zoom-percent-value flex-none text-right tabular-nums"
				:style="percentDisplayDigitStyle"
				>{{ zoomPercent }}</span
			>
			<span class="zoom-percent-sign ml-0.5 flex-none text-white/80">%</span>
			<span class="sr-only">{{ t("recordings.zoomControl") }}</span>
		</button>

		<div
			class="zoom-details h-full flex-none overflow-hidden transition-[width,opacity] duration-200 ease-[cubic-bezier(0.2,0.8,0.2,1)]"
			:class="
				isExpanded ? 'w-[min(10rem,40vw)] opacity-100' : 'pointer-events-none w-0 opacity-0'
			"
			:aria-hidden="!isExpanded"
			:inert="!isExpanded"
		>
			<div
				class="zoom-details-inner box-border flex h-full w-[min(10rem,40vw)] items-center gap-2 border-l border-white/10 pr-1.5 pl-2.5"
			>
				<SliderRoot
					v-model="sliderPositionModel"
					:min="IMAGE_ZOOM_SLIDER_MIN_POSITION"
					:max="IMAGE_ZOOM_SLIDER_MAX_POSITION"
					:step="IMAGE_ZOOM_SLIDER_STEP_POSITION"
					class="zoom-slider relative flex h-4 min-w-0 flex-1 cursor-pointer touch-none items-center select-none"
				>
					<SliderTrack
						class="zoom-slider-track relative h-1 flex-1 cursor-pointer overflow-hidden rounded-full bg-white/20"
					>
						<SliderRange
							class="zoom-slider-range absolute h-full cursor-pointer rounded-full bg-white/85 transition-colors duration-150"
						/>
					</SliderTrack>
					<SliderThumb
						class="zoom-slider-thumb block size-3 cursor-pointer rounded-full border border-black/20 bg-white shadow-[0_1px_4px_rgba(0,0,0,0.35)] transition-[scale,box-shadow] duration-150 hover:scale-110 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-white/80"
						:aria-label="t('recordings.zoomSlider')"
					/>
				</SliderRoot>

				<!-- 继续传入 pct，以兼容用户已有语言文件中旧版带占位符的重置文案 / Keep passing pct for compatibility with legacy placeholder-based reset strings in existing user locale files -->
				<button
					type="button"
					class="zoom-reset flex size-[1.625rem] flex-none cursor-pointer items-center justify-center rounded-full text-white/80 transition-[background-color,color,transform] duration-150 hover:-rotate-[18deg] hover:bg-white/10 hover:text-white focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-white/75 active:-rotate-[18deg] active:scale-90"
					:aria-label="t('recordings.resetZoom', { pct: zoomPercent })"
					:title="t('recordings.resetZoom', { pct: zoomPercent })"
					@click="onResetClick"
				>
					<RotateCcw class="size-3.5" />
				</button>
			</div>
		</div>
	</div>
</template>
