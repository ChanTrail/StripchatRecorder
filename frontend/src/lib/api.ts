/**
 * API 通信层 / API Communication Layer
 *
 * 基于 HTTP REST + SSE 实时事件的 Web 通信层。
 * HTTP REST + SSE real-time event communication layer.
 */

type EventCallback = (payload: unknown) => void;

/** SSE 事件监听器映射表：事件名 -> 回调集合 / SSE event listener map: event name -> set of callbacks */
const sseListeners = new Map<string, Set<EventCallback>>();
/** SSE 是否已连接 / Whether SSE is connected */
let sseConnected = false;
/** 首次连接等待有上限，避免 SSE 不可用时阻塞其他请求。 */
let resolveInitialSse: () => void;
const initialSseReady = new Promise<void>((resolve) => {
	resolveInitialSse = resolve;
});
/** SSE 重连事件的回调集合 / Callback set for SSE reconnect events */
let sseReconnectCallbacks: Set<() => void> = new Set();
/** SSE 断开连接事件的回调集合 / Callback set for SSE disconnect events */
let sseDisconnectCallbacks: Set<() => void> = new Set();

/**
 * 注册 SSE 重连回调，返回取消注册函数。
 * Register an SSE reconnect callback, returns an unregister function.
 */
export function onSseReconnect(cb: () => void): () => void {
	sseReconnectCallbacks.add(cb);
	return () => sseReconnectCallbacks.delete(cb);
}

/**
 * 注册 SSE 断开连接回调，返回取消注册函数。
 * Register an SSE disconnect callback, returns an unregister function.
 */
export function onSseDisconnect(cb: () => void): () => void {
	sseDisconnectCallbacks.add(cb);
	return () => sseDisconnectCallbacks.delete(cb);
}

/** Token 自动续期定时器 / Token auto-renew interval */
let renewTimer: ReturnType<typeof setInterval> | null = null;

/**
 * 启动 Token 自动续期：每 30 分钟调用一次 /api/auth/renew。
 * 若续期失败（token 已过期），清除 localStorage token（下次 API 请求会 401）。
 *
 * Start token auto-renew: call /api/auth/renew every 30 minutes.
 * If renewal fails (token expired), clear localStorage so next API call returns 401.
 */
export function startTokenRenew() {
	if (renewTimer) return;
	const INTERVAL_MS = 30 * 60 * 1000; // 30 分钟 / 30 minutes
	renewTimer = setInterval(async () => {
		const token = localStorage.getItem("admin_token");
		if (!token) return;
		try {
			await httpCall("renew_token", {});
		} catch {
			// 仅 401 会在 httpCall 中清除 token；短暂网络故障不应导致登出。
			// httpCall clears invalid tokens on 401; transient network failures must not log users out.
		}
	}, INTERVAL_MS);
}

/**
 * 确保 SSE 连接已建立。
 * 连接断开后每 3 秒自动重连，并触发相应回调。
 *
 * Ensures the SSE connection is established.
 * Auto-reconnects every 3 seconds on disconnect and triggers corresponding callbacks.
 */
function ensureSse() {
	if (sseConnected) return;
	sseConnected = true;
	let isFirstConnect = true;
	let isDisconnected = false;
	let initialWaitExpired = false;
	// Give a healthy SSE connection a moment to open before operations emit events,
	// but never let a slow or blocked stream prevent the rest of the UI from working.
	const initialTimeout = setTimeout(() => {
		initialWaitExpired = true;
		resolveInitialSse();
	}, 2000);

	const connect = () => {
		const es = new EventSource("/api/events");

		es.onopen = () => {
			clearTimeout(initialTimeout);
			resolveInitialSse();
			if (!isFirstConnect || isDisconnected || initialWaitExpired) {
				sseReconnectCallbacks.forEach((cb) => cb());
			}
			isFirstConnect = false;
			isDisconnected = false;
		};

		es.onmessage = (e) => {
			try {
				const { event, payload } = JSON.parse(e.data) as {
					event: string;
					payload: unknown;
				};
				sseListeners.get(event)?.forEach((cb) => cb(payload));
			} catch {}
		};

		es.onerror = () => {
			es.close();
			clearTimeout(initialTimeout);
			resolveInitialSse();
			if (!isDisconnected) {
				isDisconnected = true;
				// 首次连接失败时仍允许使用 REST 页面；已有连接断开则显示遮罩。
				// An initial failure must not block REST pages; notify for established connections.
				if (!isFirstConnect) sseDisconnectCallbacks.forEach((cb) => cb());
			}
			setTimeout(connect, 3000);
		};
	};

	connect();
}

/**
 * 调用后端命令（HTTP REST）。
 * Invoke a backend command via HTTP REST.
 *
 * @param command - 命令名称 / Command name
 * @param args - 命令参数 / Command arguments
 * @returns 命令返回值 / Command return value
 */
export async function call<T = unknown>(
	command: string,
	args?: Record<string, unknown>,
): Promise<T> {
	return httpCall<T>(command, args);
}

/**
 * 订阅后端事件（SSE）。
 * Subscribe to a backend event via SSE.
 *
 * @param event - 事件名称 / Event name
 * @param cb - 事件回调函数 / Event callback function
 * @returns 取消订阅函数 / Unsubscribe function
 */
export async function on(event: string, cb: EventCallback): Promise<() => void> {
	if (!sseListeners.has(event)) sseListeners.set(event, new Set());
	sseListeners.get(event)!.add(cb);
	// 先注册监听器；正常连接会等待建立，失败或超时后不阻塞页面。
	// Register first; wait briefly for a healthy connection, but not indefinitely.
	ensureSse();
	await initialSseReady;
	return () => sseListeners.get(event)?.delete(cb);
}

/**
 * HTTP 命令路由表：将命令名映射到对应的 HTTP 方法、URL 和请求体构造函数。
 * HTTP command routing table: maps command names to HTTP method, URL, and body builder.
 */
const COMMAND_MAP: Record<
	string,
	{
		method: string;
		url: (args: Record<string, unknown>) => string;
		body?: (args: Record<string, unknown>) => unknown;
	}
> = {
	list_streamers: { method: "GET", url: () => "/api/streamers" },
	add_streamer: {
		method: "POST",
		url: () => "/api/streamers",
		body: (a) => ({ usernames: a.usernames }),
	},
	remove_streamer: {
		method: "DELETE",
		url: (a) => `/api/streamers/${a.username}`,
	},
	set_auto_record: {
		method: "POST",
		url: (a) => `/api/streamers/${a.username}/auto-record`,
		body: (a) => ({ enabled: a.enabled }),
	},
	start_recording: {
		method: "POST",
		url: (a) => `/api/streamers/${a.username}/start`,
	},
	stop_recording: {
		method: "POST",
		url: (a) => `/api/streamers/${a.username}/stop`,
	},
	verify_streamer: {
		method: "GET",
		url: (a) => `/api/streamers/${a.username}/verify`,
	},
	// SC 官方分类浏览列表（StripChat 页）/ Official SC category list (StripChat page)
	list_sc_models: {
		method: "GET",
		url: (a) => {
			const p = new URLSearchParams();
			if (a.primaryTag) p.set("primary_tag", String(a.primaryTag));
			if (a.tag) p.set("tag", String(a.tag));
			if (a.sortBy) p.set("sort_by", String(a.sortBy));
			if (a.offset != null) p.set("offset", String(a.offset));
			if (a.limit != null) p.set("limit", String(a.limit));
			return `/api/sc/models?${p.toString()}`;
		},
	},
	get_settings: { method: "GET", url: () => "/api/settings" },
	get_system_info: { method: "GET", url: () => "/api/system-info" },
	// 服务状态页：并行探测后端各依赖的连通性与延时（skip_mirrored=1 跳过一次性的镜像条目）
	// Service status page: parallel connectivity+latency probes of backend
	// dependencies (skip_mirrored=1 skips one-shot mirror-routed items)
	service_status: {
		method: "GET",
		url: (a) =>
			a?.skip_mirrored ? "/api/service-status?skip_mirrored=1" : "/api/service-status",
	},
	// 资源占用页：本进程及其后代（ffmpeg、后处理模块等）的 CPU/内存快照
	// Resource usage page: CPU/memory snapshot of this process and its
	// descendants (ffmpeg, post-process modules, ...)
	process_usage: {
		method: "GET",
		url: () => "/api/process-usage",
	},
	save_settings_cmd: {
		method: "POST",
		url: () => "/api/settings",
		body: (a) => a.newSettings,
	},
	list_mouflon_keys: { method: "GET", url: () => "/api/mouflon-keys" },
	add_mouflon_key: {
		method: "POST",
		url: () => "/api/mouflon-keys",
		body: (a) => ({ pkey: a.pkey, pdkey: a.pdkey, keystream: a.keystream }),
	},
	remove_mouflon_key: {
		method: "DELETE",
		url: (a) => `/api/mouflon-keys/${a.pkey}`,
	},
	sync_mouflon_keys: {
		method: "POST",
		url: () => "/api/mouflon-keys/sync",
	},
	get_disk_space: { method: "GET", url: () => "/api/disk-space" },
	list_dir: {
		method: "GET",
		url: (a) => `/api/fs/list-dir?path=${encodeURIComponent(String(a.path ?? ""))}`,
	},
	list_drives: {
		method: "GET",
		url: () => "/api/fs/list-drives",
	},
	create_dir: {
		method: "POST",
		url: () => "/api/fs/create-dir",
		body: (a) => ({ parent: a.parent, name: a.name }),
	},
	list_recordings: { method: "GET", url: () => "/api/recordings" },
	get_merging_dirs: { method: "GET", url: () => "/api/recordings/merging" },
	delete_recording: {
		method: "POST",
		url: () => "/api/recordings/delete",
		body: (a) => ({ path: a.path }),
	},
	run_postprocess_cmd: {
		method: "POST",
		url: () => "/api/recordings/postprocess",
		body: (a) => ({ path: a.path }),
	},
	cancel_postprocess: {
		method: "POST",
		url: () => "/api/recordings/postprocess-cancel",
		body: (a) => ({ path: a.path }),
	},
	open_recording: {
		method: "POST",
		url: () => "/api/recordings/open",
		body: (a) => ({ path: a.path }),
	},
	open_output_dir: { method: "POST", url: () => "/api/recordings/open-dir" },
	get_pipeline: { method: "GET", url: () => "/api/pipeline" },
	save_pipeline: {
		method: "POST",
		url: () => "/api/pipeline",
		body: (a) => a.pipeline,
	},
	list_modules: { method: "GET", url: () => "/api/modules" },
	get_postprocess_tasks: { method: "GET", url: () => "/api/postprocess-tasks" },
	get_module_outputs: {
		method: "POST",
		url: () => "/api/recordings/module-outputs",
		body: (a) => ({ path: a.path }),
	},
	list_relay_sessions: {
		method: "GET",
		url: () => "/api/relay/sessions",
	},
	stop_relay: {
		method: "POST",
		url: (a) => `/api/relay/${a.username}/stop`,
	},
	change_password: {
		method: "POST",
		url: () => "/api/auth/change-password",
		body: (a) => ({ old_password: a.old_password, new_password: a.new_password }),
	},
	renew_token: {
		method: "POST",
		url: () => "/api/auth/renew",
	},
	install_community_module: {
		method: "POST",
		url: () => "/api/community-modules/install",
		body: (a) => a.module,
	},
	get_install_tasks: {
		method: "GET",
		url: () => "/api/community-modules/tasks",
	},
	uninstall_community_module: {
		method: "POST",
		url: () => "/api/community-modules/uninstall",
		body: (a) => ({ module_id: a.moduleId }),
	},
	get_notifications: {
		method: "GET",
		url: () => "/api/notifications",
	},
	mark_notifications_read: {
		method: "POST",
		url: () => "/api/notifications/read",
		body: (a) => ({ ids: a.ids }),
	},
	get_update_info: {
		method: "GET",
		url: () => "/api/update/info",
	},
	get_update_status: {
		method: "GET",
		url: () => "/api/update/status",
	},
	get_ffmpeg_status: {
		method: "GET",
		url: () => "/api/ffmpeg/status",
	},
	get_ffmpeg_locations: {
		method: "GET",
		url: () => "/api/ffmpeg/locations",
	},
	download_ffmpeg: {
		method: "POST",
		url: () => "/api/ffmpeg/download",
		body: (a) => ({ platform: a.platform, variant: a.variant }),
	},
	start_update_download: {
		method: "POST",
		url: () => "/api/update/download",
		body: (a) => ({ download_url: a.download_url }),
	},
};

/**
 * 通过 HTTP 执行命令。
 * Execute a command via HTTP.
 *
 * @param command - 命令名称，必须在 COMMAND_MAP 中定义 / Command name, must be defined in COMMAND_MAP
 * @param args - 命令参数 / Command arguments
 * @returns 解析后的响应数据 / Parsed response data
 * @throws 命令未知或 HTTP 请求失败时抛出错误 / Throws on unknown command or HTTP failure
 */
async function httpCall<T>(command: string, args: Record<string, unknown> = {}): Promise<T> {
	const def = COMMAND_MAP[command];
	if (!def) throw new Error(`Unknown command: ${command}`);

	const url = def.url(args);
	const hasBody = def.body !== undefined;

	// 从 localStorage 取 token，注入 Authorization 头
	// Inject Authorization header from localStorage token
	const token = localStorage.getItem("admin_token");
	const headers: Record<string, string> = {};
	if (hasBody) headers["Content-Type"] = "application/json";
	if (token) headers["Authorization"] = `Bearer ${token}`;

	const res = await fetch(url, {
		method: def.method,
		headers: Object.keys(headers).length ? headers : undefined,
		body: hasBody ? JSON.stringify(def.body!(args)) : undefined,
	});

	if (!res.ok) {
		if (res.status === 401) {
			// Token 失效，清除本地 token，router 守卫会在下次导航时检测到并跳转登录页
			// Token invalid; clear local token — router guard will redirect on next navigation
			localStorage.removeItem("admin_token");
		}
		const text = await res.text().catch(() => res.statusText);
		throw new Error(text);
	}

	const text = await res.text();
	if (!text) return undefined as T;
	return JSON.parse(text) as T;
}
