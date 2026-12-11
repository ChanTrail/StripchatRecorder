<!--
	选择器下拉项组件 / Select dropdown item component

	封装 reka-ui SelectItem，统一项目内的选项样式、选中指示器与
	“仅下拉显示”的 extra 插槽；同时处理语言切换后已选项回显不更新的问题。

	Wraps reka-ui SelectItem to provide the project-wide item styling,
	selection indicator and dropdown-only extra slot; also handles stale
	selected-value echo text after interface language switches.
-->
<script setup lang="ts">
import type { SelectItemProps } from "reka-ui";
import type { HTMLAttributes } from "vue";
import { reactiveOmit } from "@vueuse/core";
import { Check } from "@lucide/vue";
import { SelectItem, SelectItemIndicator, SelectItemText, useForwardProps } from "reka-ui";
import { useI18n } from "vue-i18n";
import { cn } from "@/lib/utils";

const props = defineProps<SelectItemProps & { class?: HTMLAttributes["class"] }>();

const delegatedProps = reactiveOmit(props, "class");

const forwardedProps = useForwardProps(delegatedProps);

// reka-ui 2.12 只在 SelectItemText 挂载时读取一次 textContent，作为关闭状态下
// SelectValue 的回显快照；DOM 文本随后随语言切换而变化时不会重新登记。语言变化时
// 通过 key 重挂载 SelectItemText，让它以新译文重新注册。
// reka-ui 2.12 reads textContent only once when SelectItemText mounts and uses it
// as the closed SelectValue echo snapshot; it is not re-registered when the DOM
// text later changes with the interface language. Remount SelectItemText via key
// on locale changes so it registers again with the new translation.
const { locale } = useI18n();
</script>

<template>
	<SelectItem
		data-slot="select-item"
		v-bind="forwardedProps"
		:class="
			cn(
				'focus:bg-accent focus:text-accent-foreground [&_svg:not([class*=\'text-\'])]:text-muted-foreground relative flex w-full cursor-default items-center gap-2 rounded-sm py-1.5 pr-8 pl-2 text-sm outline-hidden select-none data-[disabled]:pointer-events-none data-[disabled]:opacity-50 [&_svg]:pointer-events-none [&_svg]:shrink-0 [&_svg:not([class*=\'size-\'])]:size-4 *:[span]:last:flex *:[span]:last:items-center *:[span]:last:gap-2',
				props.class,
			)
		"
	>
		<span class="absolute right-2 flex size-3.5 items-center justify-center">
			<SelectItemIndicator>
				<slot name="indicator-icon">
					<Check class="size-4" />
				</slot>
			</SelectItemIndicator>
		</span>

		<SelectItemText :key="locale">
			<slot />
		</SelectItemText>
		<!-- SelectItemText 之外的内容：渲染在下拉项中但不计入选中值的 textContent（即不会回显到触发按钮）。用于"仅下拉显示"的补充信息，如 FFmpeg 版本号。/ Content outside SelectItemText: rendered in the dropdown item but NOT counted in the selected value's textContent (so it never echoes back into the trigger). For dropdown-only extras like the FFmpeg version. -->
		<slot name="extra" />
	</SelectItem>
</template>
