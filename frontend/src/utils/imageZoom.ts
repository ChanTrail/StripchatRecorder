/**
 * 图片缩放倍率计算工具 / Image zoom-ratio calculation helpers
 *
 * 仅包含与 DOM 无关的纯计算逻辑，便于在 composable 与回归测试中复用。
 * Contains only DOM-independent pure calculations so the composable and regression
 * tests can share the same semantics.
 */

/** 滚轮缩放步进（百分点）/ Mouse-wheel zoom step in percentage points */
export const IMAGE_ZOOM_STEP_PERCENT = 5;
/** 最小缩放百分比 / Minimum zoom percentage */
export const IMAGE_MIN_ZOOM_PERCENT = 5;
/** 最大缩放百分比 / Maximum zoom percentage */
export const IMAGE_MAX_ZOOM_PERCENT = 1000;
/** 缩放滑块最小位置（对数映射域）/ Minimum zoom-slider position (logarithmic mapping domain) */
export const IMAGE_ZOOM_SLIDER_MIN_POSITION = 0;
/** 缩放滑块最大位置（对数映射域）/ Maximum zoom-slider position (logarithmic mapping domain) */
export const IMAGE_ZOOM_SLIDER_MAX_POSITION = 1000;
/** 缩放滑块步进位置；10 个位置约等于视觉轨道上的 1% / Zoom-slider position step; ten positions are about 1% of the visual track */
export const IMAGE_ZOOM_SLIDER_STEP_POSITION = 10;

/**
 * 计算图片当前相对原始像素尺寸的缩放百分比。
 *
 * 100% 表示图片按自然尺寸显示（一个图片像素对应一个 CSS 像素）。当图片为了适配
 * 视口而缩小时，即使内部 transform 缩放仍为 1，显示倍率也应小于 100%，与
 * BandiView 等图片查看器的口径一致。
 *
 * Calculate the current zoom percentage relative to the image's natural pixel size.
 *
 * 100% means the image is shown at natural size (one image pixel per CSS pixel). When
 * the image is shrunk to fit the viewport, the displayed ratio must be below 100% even
 * if the internal transform scale is still 1, matching the semantics used by image
 * viewers such as BandiView.
 *
 * Params：
 * - layoutWidth: number —— 图片元素未应用 transform 前的布局宽度（CSS px）/ Layout width before transform (CSS px)
 * - layoutHeight: number —— 图片元素未应用 transform 前的布局高度（CSS px）/ Layout height before transform (CSS px)
 * - naturalWidth: number —— 图片原始宽度（像素）/ Natural image width in pixels
 * - naturalHeight: number —— 图片原始高度（像素）/ Natural image height in pixels
 * - transformScale: number —— 当前附加在适配结果上的 transform 缩放 / Transform scale applied on top of the fitted layout
 *
 * @returns 四舍五入后的缩放百分比 / Rounded zoom percentage
 */
export function calculateImageZoomPercent(
	layoutWidth: number,
	layoutHeight: number,
	naturalWidth: number,
	naturalHeight: number,
	transformScale: number,
): number {
	const fallbackPercent = Math.round(transformScale * 100);
	if (
		!Number.isFinite(naturalWidth) ||
		!Number.isFinite(naturalHeight) ||
		naturalWidth <= 0 ||
		naturalHeight <= 0 ||
		!Number.isFinite(transformScale) ||
		transformScale <= 0
	) {
		return fallbackPercent;
	}

	const ratios = [layoutWidth / naturalWidth, layoutHeight / naturalHeight].filter(
		(ratio) => Number.isFinite(ratio) && ratio > 0,
	);
	// object-fit: contain 以宽度与高度中更受限的一侧决定实际倍率；若某侧尚未测得，
	// 则退而使用另一侧。
	// object-fit: contain is limited by the more constrained of width and height; if one
	// side has not been measured yet, fall back to the other side.
	const baseRatio = ratios.length > 0 ? Math.min(...ratios) : Number.NaN;

	if (!Number.isFinite(baseRatio) || baseRatio <= 0) return fallbackPercent;
	return Math.round(baseRatio * transformScale * 100);
}

/**
 * 按固定百分点计算下一次滚轮缩放百分比。
 *
 * 以当前界面显示的整数百分比为基准增加或减少固定百分点，而不是对内部 transform
 * 做相对乘法，因此从 40% 放大一步会变为 45%，而不是 44%。
 *
 * Calculate the next wheel zoom percentage using a fixed percentage-point step.
 *
 * The integer percentage shown in the UI is used as the baseline instead of applying
 * a relative multiplication to the internal transform, so zooming in once from 40%
 * produces 45%, not 44%.
 *
 * Params：
 * - currentPercent: number —— 当前缩放百分比 / Current zoom percentage
 * - direction: number —— 缩放方向，正值放大、负值缩小 / Zoom direction; positive zooms in and negative zooms out
 *
 * @returns 限制在允许范围内的下一次缩放百分比 / Next zoom percentage clamped to the supported range
 */
export function calculateSteppedImageZoomPercent(
	currentPercent: number,
	direction: number,
): number {
	const safeCurrent = Number.isFinite(currentPercent) ? Math.round(currentPercent) : 100;
	const step = direction >= 0 ? IMAGE_ZOOM_STEP_PERCENT : -IMAGE_ZOOM_STEP_PERCENT;
	return Math.min(IMAGE_MAX_ZOOM_PERCENT, Math.max(IMAGE_MIN_ZOOM_PERCENT, safeCurrent + step));
}

/**
 * 解析用户在缩放倍率输入框中输入的百分比。
 *
 * 允许输入整数、小数以及末尾可选的 `%`；解析结果会四舍五入为整数，并限制在
 * 图片查看器支持的缩放范围内。超出范围的输入按边界收敛，避免用户输入 0 或
 * 极大数字后产生不可恢复的变换状态。
 *
 * Parse a percentage typed into the zoom-percentage input.
 *
 * Integers, decimals, and an optional trailing `%` are accepted. The result is
 * rounded to an integer and clamped to the zoom range supported by the image
 * viewer. Out-of-range input is clamped instead of rejected so typing 0 or a very
 * large number cannot create an unrecoverable transform state.
 *
 * Params：
 * - input: string —— 用户原始输入 / Raw user input
 *
 * @returns 解析并限制范围后的整数百分比；输入不是数字时为 null / Parsed clamped integer percentage, or null when the input is not numeric
 */
export function parseImageZoomPercentInput(input: string): number | null {
	if (typeof input !== "string") return null;
	const match = /^\s*(\d+(?:\.\d+)?|\.\d+)\s*%?\s*$/.exec(input);
	if (!match) return null;
	const numericValue = Number(match[1]);
	if (!Number.isFinite(numericValue)) return null;
	const roundedValue = Math.round(numericValue);
	return Math.min(IMAGE_MAX_ZOOM_PERCENT, Math.max(IMAGE_MIN_ZOOM_PERCENT, roundedValue));
}

/**
 * 将缩放百分比映射为对数滑块位置。
 *
 * 缩放感知本身是倍率型的：从 10% 到 20% 与从 100% 到 200% 都是“放大一倍”。
 * 因此滑块使用对数映射，避免 5%–1000% 的宽范围在线性轨道上把常用倍率挤到最左端。
 *
 * Map a zoom percentage to a logarithmic slider position.
 *
 * Zoom perception is multiplicative: 10% to 20% and 100% to 200% are both one
 * doubling. A logarithmic mapping prevents the wide 5%–1000% range from squeezing
 * commonly used ratios into the far left of a linear track.
 *
 * Params：
 * - zoomPercent: number —— 相对图片原始尺寸的缩放百分比 / Zoom percentage relative to natural image size
 *
 * @returns 限制在滑块位置域内的整数位置 / Integer position clamped to the slider position domain
 */
export function calculateZoomSliderPosition(zoomPercent: number): number {
	if (!Number.isFinite(zoomPercent)) return IMAGE_ZOOM_SLIDER_MIN_POSITION;
	const clampedZoom = Math.min(
		IMAGE_MAX_ZOOM_PERCENT,
		Math.max(IMAGE_MIN_ZOOM_PERCENT, zoomPercent),
	);
	const zoomRatio = IMAGE_MAX_ZOOM_PERCENT / IMAGE_MIN_ZOOM_PERCENT;
	const logarithmicRatio = Math.log(clampedZoom / IMAGE_MIN_ZOOM_PERCENT) / Math.log(zoomRatio);
	const positionRange = IMAGE_ZOOM_SLIDER_MAX_POSITION - IMAGE_ZOOM_SLIDER_MIN_POSITION;
	const position = IMAGE_ZOOM_SLIDER_MIN_POSITION + logarithmicRatio * positionRange;
	return Math.min(
		IMAGE_ZOOM_SLIDER_MAX_POSITION,
		Math.max(IMAGE_ZOOM_SLIDER_MIN_POSITION, Math.round(position)),
	);
}

/**
 * 将对数滑块位置映射回整数缩放百分比。
 * Map a logarithmic slider position back to an integer zoom percentage.
 *
 * Params：
 * - position: number —— 滑块位置域内的位置 / Position inside the slider position domain
 * - currentZoomPercent: number | undefined —— 可选当前百分比，用于避免低倍率端四舍五入后方向性移动被吞掉 / Optional current percentage used to prevent directional movement from being swallowed by rounding at the low-zoom end
 *
 * @returns 限制在缩放范围内并四舍五入后的百分比 / Rounded percentage clamped to the zoom range
 */
export function calculateZoomPercentForSliderPosition(
	position: number,
	currentZoomPercent?: number,
): number {
	if (!Number.isFinite(position)) return IMAGE_MIN_ZOOM_PERCENT;
	const clampedPosition = Math.min(
		IMAGE_ZOOM_SLIDER_MAX_POSITION,
		Math.max(IMAGE_ZOOM_SLIDER_MIN_POSITION, position),
	);
	const positionRange = IMAGE_ZOOM_SLIDER_MAX_POSITION - IMAGE_ZOOM_SLIDER_MIN_POSITION;
	const normalizedPosition = (clampedPosition - IMAGE_ZOOM_SLIDER_MIN_POSITION) / positionRange;
	const zoomRatio = IMAGE_MAX_ZOOM_PERCENT / IMAGE_MIN_ZOOM_PERCENT;
	const zoomPercent = IMAGE_MIN_ZOOM_PERCENT * Math.pow(zoomRatio, normalizedPosition);
	const roundedZoom = Math.min(
		IMAGE_MAX_ZOOM_PERCENT,
		Math.max(IMAGE_MIN_ZOOM_PERCENT, Math.round(zoomPercent)),
	);
	if (typeof currentZoomPercent !== "number" || !Number.isFinite(currentZoomPercent)) {
		return roundedZoom;
	}

	// 对数滑块在低倍率端的一个键盘步进不足 0.5 个百分点（如 5% → 约 5.27%），
	// 直接四舍五入会得到原值，导致 ArrowRight/ArrowLeft 看似失效。这里只在位置
	// 确实发生方向性变化、且四舍五入没有体现该方向时补偿 1 个百分点。
	// One keyboard step at the low end of the logarithmic slider is smaller than
	// 0.5 percentage point (for example 5% → about 5.27%), so plain rounding returns
	// the original value and ArrowRight/ArrowLeft appears dead. Compensate by one
	// percentage point only when the position really moved in a direction that the
	// rounded result failed to represent.
	const currentZoom = Math.min(
		IMAGE_MAX_ZOOM_PERCENT,
		Math.max(IMAGE_MIN_ZOOM_PERCENT, Math.round(currentZoomPercent)),
	);
	const currentPosition = calculateZoomSliderPosition(currentZoom);
	if (clampedPosition > currentPosition && roundedZoom <= currentZoom) {
		return Math.min(IMAGE_MAX_ZOOM_PERCENT, currentZoom + 1);
	}
	if (clampedPosition < currentPosition && roundedZoom >= currentZoom) {
		return Math.max(IMAGE_MIN_ZOOM_PERCENT, currentZoom - 1);
	}
	return roundedZoom;
}

/**
 * 将绝对缩放百分比换算为作用在适配布局上的 transform 倍率。
 *
 * Convert an absolute zoom percentage into the transform scale applied on top of the
 * viewport-fitted layout.
 *
 * Params：
 * - zoomPercent: number —— 相对图片原始尺寸的缩放百分比 / Zoom percentage relative to natural image size
 * - fitRatio: number —— 未应用 transform 时的适配倍率 / Fit ratio before transform
 *
 * @returns 应应用的 transform 倍率；输入无效时返回 1 / Transform scale to apply, or 1 for invalid input
 */
export function calculateTransformScaleForZoomPercent(
	zoomPercent: number,
	fitRatio: number,
): number {
	if (
		!Number.isFinite(zoomPercent) ||
		!Number.isFinite(fitRatio) ||
		zoomPercent <= 0 ||
		fitRatio <= 0
	) {
		return 1;
	}
	// 限制到小数点后 6 位，避免 0.8749999999999999 这类浮点噪声进入 CSS 与测试。
	// Round to six decimal places so floating-point noise such as
	// 0.8749999999999999 does not leak into CSS or tests.
	return Math.round((zoomPercent / 100 / fitRatio) * 1_000_000) / 1_000_000;
}
