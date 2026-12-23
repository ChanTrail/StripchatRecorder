/**
 * 录制文件分组折叠偏好存储 / Recording Group Collapse Preference Storage
 *
 * 仅持久化用户显式折叠的主播分组；未出现在存储中的分组默认展开。
 * 该偏好属于浏览器本地状态，不写入后端，也不在多客户端之间同步。
 *
 * Persists only streamer groups explicitly collapsed by the user; any group
 * absent from storage is expanded by default. This preference is local to the
 * browser, is not written to the backend, and is not synchronized across clients.
 */

/** localStorage 键：已折叠的录制文件分组用户名数组 / localStorage key: array of collapsed recording group usernames */
const COLLAPSED_GROUPS_KEY = "sc.recordings.collapsedGroups";

/**
 * 从存储值中提取合法用户名集合。
 * 非数组、非字符串或空字符串均会被丢弃，避免损坏数据影响页面渲染。
 *
 * Extract valid usernames from a stored value.
 * Non-array values, non-string entries and empty strings are discarded so
 * corrupted data cannot affect page rendering.
 *
 * Params：
 * - `value` (`unknown`)：从 localStorage 反序列化出的原始值 / Raw value deserialized from localStorage
 *
 * Returns：
 * - `Set<string>`：去重后的合法用户名集合 / Deduplicated set of valid usernames
 */
function parseCollapsedGroups(value: unknown): Set<string> {
	if (!Array.isArray(value)) return new Set();
	return new Set(
		value.filter(
			(username): username is string => typeof username === "string" && username.length > 0,
		),
	);
}

/**
 * 读取已折叠的录制文件分组用户名集合。
 * 数据缺失、JSON 损坏或 localStorage 不可用时均返回空集合，即默认全部展开。
 *
 * Read the set of collapsed recording group usernames.
 * Missing data, corrupted JSON or unavailable localStorage all produce an
 * empty set, meaning every group is expanded by default.
 *
 * Returns：
 * - `Set<string>`：已折叠分组用户名集合 / Set of collapsed group usernames
 */
export function loadCollapsedRecordingGroups(): Set<string> {
	try {
		const raw = localStorage.getItem(COLLAPSED_GROUPS_KEY);
		if (!raw) return new Set();
		return parseCollapsedGroups(JSON.parse(raw));
	} catch {
		return new Set();
	}
}

/**
 * 保存已折叠的录制文件分组用户名集合。
 * 用户名会按字典序排序后写入，保证存储内容稳定；集合为空时移除整个键。
 * localStorage 不可用或写入超限时静默失败，不影响当前会话内的折叠状态。
 *
 * Save the set of collapsed recording group usernames.
 * Usernames are sorted before writing so the stored content stays stable; an
 * empty set removes the key entirely. Unavailable localStorage or quota errors
 * fail silently and do not affect the collapse state in the current session.
 *
 * Params：
 * - `usernames` (`Iterable<string>`)：当前已折叠的分组用户名 / Currently collapsed group usernames
 */
export function saveCollapsedRecordingGroups(usernames: Iterable<string>): void {
	try {
		const sorted = [...new Set(usernames)]
			.filter((username) => username.length > 0)
			.sort((a, b) => a.localeCompare(b));
		if (sorted.length === 0) {
			localStorage.removeItem(COLLAPSED_GROUPS_KEY);
		} else {
			localStorage.setItem(COLLAPSED_GROUPS_KEY, JSON.stringify(sorted));
		}
	} catch {}
}

/**
 * 从折叠偏好中移除指定主播。
 * 仅在主播确实存在于存储中时重写 localStorage，避免无意义写入。
 *
 * Remove a streamer from the collapse preference.
 * localStorage is rewritten only when the streamer was actually present,
 * avoiding meaningless writes.
 *
 * Params：
 * - `username` (`string`)：需要移除的主播用户名 / Streamer username to remove
 */
export function removeCollapsedRecordingGroup(username: string): void {
	const collapsedGroups = loadCollapsedRecordingGroups();
	if (!collapsedGroups.delete(username)) return;
	saveCollapsedRecordingGroups(collapsedGroups);
}
