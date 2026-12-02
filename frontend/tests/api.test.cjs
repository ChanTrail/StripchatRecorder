const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const vm = require("node:vm");
const ts = require("typescript");

function createApi() {
	const code = fs.readFileSync(path.join(__dirname, "../src/lib/api.ts"), "utf8");
	const compiled = ts.transpileModule(code, {
		compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2021 },
	}).outputText;
	const streams = [];
	const timers = new Map();
	const intervals = [];
	const storage = new Map();
	let nextTimer = 0;
	let response = async () => {
		throw new Error("network unavailable");
	};
	class FakeEventSource {
		constructor(url) {
			this.url = url;
			streams.push(this);
		}
		close() {
			this.closed = true;
		}
	}
	const context = {
		exports: {},
		EventSource: FakeEventSource,
		localStorage: {
			getItem: (key) => storage.get(key) ?? null,
			setItem: (key, value) => storage.set(key, value),
			removeItem: (key) => storage.delete(key),
		},
		fetch: (...args) => response(...args),
		setTimeout: (callback, delay) => {
			const id = ++nextTimer;
			timers.set(id, { callback, delay });
			return id;
		},
		clearTimeout: (id) => timers.delete(id),
		setInterval: (callback) => {
			intervals.push(callback);
			return intervals.length;
		},
		URLSearchParams,
	};
	vm.runInNewContext(compiled, context);
	return {
		api: context.exports,
		streams,
		timers,
		intervals,
		storage,
		setResponse: (value) => {
			response = value;
		},
		runTimer(delay) {
			const match = [...timers].find(([, timer]) => timer.delay === delay);
			assert.ok(match, "Expected a " + delay + "ms timer");
			timers.delete(match[0]);
			match[1].callback();
		},
	};
}

test("SSE failure releases subscribers and events resume after reconnect", async () => {
	const env = createApi();
	const received = [];
	let reconnects = 0;
	env.api.onSseReconnect(() => reconnects++);
	const subscription = env.api.on("progress", (payload) => received.push(payload.value));
	assert.equal(env.streams.length, 1);
	env.streams[0].onerror();
	const unsubscribe = await subscription;
	assert.equal(env.streams[0].closed, true);
	env.runTimer(3000);
	env.streams[1].onopen();
	env.streams[1].onmessage({
		data: JSON.stringify({ event: "progress", payload: { value: 42 } }),
	});
	assert.deepEqual(received, [42]);
	assert.equal(reconnects, 1);
	unsubscribe();
	env.streams[1].onmessage({
		data: JSON.stringify({ event: "progress", payload: { value: 99 } }),
	});
	assert.deepEqual(received, [42]);
});

test("a stalled initial SSE connection cannot block a subscription indefinitely", async () => {
	const env = createApi();
	let reconnects = 0;
	env.api.onSseReconnect(() => reconnects++);
	const subscription = env.api.on("progress", () => {});
	env.runTimer(2000);
	assert.equal(typeof (await subscription), "function");
	env.streams[0].onopen();
	assert.equal(reconnects, 1);
});

test("token renewal preserves sessions on network errors but removes invalid tokens", async () => {
	const env = createApi();
	env.storage.set("admin_token", "saved-token");
	env.api.startTokenRenew();
	await env.intervals[0]();
	assert.equal(env.storage.get("admin_token"), "saved-token");
	env.setResponse(async () => ({ ok: false, status: 503, text: async () => "unavailable" }));
	await env.intervals[0]();
	assert.equal(env.storage.get("admin_token"), "saved-token");
	env.setResponse(async () => ({ ok: false, status: 401, text: async () => "unauthorized" }));
	await env.intervals[0]();
	assert.equal(env.storage.has("admin_token"), false);
});
