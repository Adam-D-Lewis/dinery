import { test } from "node:test";
import assert from "node:assert/strict";
import { encodeFrame, encodeTermFrame, FrameDecoder, TermDecoder } from "./codec.ts";
import { SignedOutError, websocketUrl, WsTransport, type SocketLike } from "./ws-transport.ts";

/** An in-memory WebSocket: the test plays dined. */
class FakeSocket implements SocketLike {
	binaryType = "blob";
	readyState = 0;
	sent: Uint8Array[] = [];
	onopen: (() => void) | null = null;
	onmessage: ((e: { data: unknown }) => void) | null = null;
	onclose: (() => void) | null = null;
	onerror: (() => void) | null = null;
	url: string;
	constructor(url: string) {
		this.url = url;
	}
	send(b: Uint8Array) {
		if (this.readyState !== 1) throw new Error("not open");
		this.sent.push(new Uint8Array(b));
	}
	close() {
		if (this.readyState === 3) return;
		this.readyState = 3;
		queueMicrotask(() => this.onclose?.());
	}
	// What dined does.
	accept() {
		this.readyState = 1;
		this.onopen?.();
	}
	reply(...parts: Uint8Array[]) {
		for (const p of parts) this.onmessage?.({ data: p.slice().buffer });
	}
	hangUp() {
		this.readyState = 3;
		this.onclose?.();
	}
}

/** How the proxy answers a plain request to the WebSocket's address. */
type Probe = { status: number; type: string } | "unreachable";

function setup(probe: Probe = { status: 400, type: "basic" }) {
	const sockets: FakeSocket[] = [];
	const probes: string[] = [];
	const t = new WsTransport(
		"wss://dine.example.com/ws",
		(url) => {
			const s = new FakeSocket(url);
			sockets.push(s);
			return s;
		},
		async (url) => {
			probes.push(url);
			if (probe === "unreachable") throw new TypeError("Failed to fetch");
			return probe;
		},
	);
	let taken = 0;
	/** The next socket the transport opens, once it has. */
	const next = async () => {
		while (sockets.length === taken) await new Promise((r) => setTimeout(r, 0));
		return sockets[taken++];
	};
	return { t, next, sockets, probes };
}

const machine = { id: "m1", name: "pico", relay: "" };
const tick = () => new Promise((r) => setTimeout(r, 0));
const frames = (s: FakeSocket) => {
	const d = new FrameDecoder();
	for (const b of s.sent) d.push(b);
	return d;
};

test("a request sends one request frame and returns the reply, however it is split", async () => {
	const { t, next } = setup();
	const pending = t.request(machine, { op: "list" });
	const s = await next();
	assert.equal(s.url, "wss://dine.example.com/ws?machine=m1");
	s.accept();
	await tick();
	assert.equal(s.binaryType, "arraybuffer");
	assert.deepEqual(frames(s).next(), { op: "list" });
	const reply = encodeFrame({ result: "workspaces", workspaces: [] });
	s.reply(reply.slice(0, 3), reply.slice(3));
	assert.deepEqual(await pending, { result: "workspaces", workspaces: [] });
	assert.equal(s.readyState, 3);
});

test("every stream names its machine, and a machine not yet known by id is the one at the address", async () => {
	const { t, next } = setup();
	const other = { id: "k2 /+", name: "b", relay: "" };
	void t.request(other, { op: "list" });
	assert.equal((await next()).url, "wss://dine.example.com/ws?machine=k2+%2F%2B");
	void t.watch(other);
	assert.equal((await next()).url, "wss://dine.example.com/ws?machine=k2+%2F%2B");
	void t.attach(other, "ab12cd34", 80, 24, { run: 0, bytes: 0 });
	assert.equal((await next()).url, "wss://dine.example.com/ws?machine=k2+%2F%2B");
	void t.tunnel(other, "ab12cd34", 3000);
	assert.equal((await next()).url, "wss://dine.example.com/ws?machine=k2+%2F%2B");
	void t.request({ id: "", name: "dine.example.com", relay: "" }, { op: "fleet" });
	assert.equal((await next()).url, "wss://dine.example.com/ws");
});

test("a request fails when dined closes before replying or cannot be reached", async () => {
	const { t, next } = setup();
	const closed = t.request(machine, { op: "list" });
	const s = await next();
	s.accept();
	await tick();
	s.hangUp();
	await assert.rejects(closed, /closed before reply/);

	const unreachable = t.request(machine, { op: "list" });
	(await next()).hangUp();
	await assert.rejects(unreachable, /cannot reach/);
});

test("a streamed request yields every reply frame until the last, and close hangs up", async () => {
	const { t, next } = setup();
	const pending = t.requestStream(machine, { op: "propose", text: "fix the docs", catalog: { machines: [], repos: [], agents: [], credentials: [], connectors: [], workflows: [], pages: [], browser_profiles: [] }, stream: true });
	const s = await next();
	s.accept();
	const r = await pending;
	assert.equal((frames(s).next() as { op: string; stream: boolean }).stream, true);
	const both = [...encodeFrame({ result: "propose_step", step: { kind: "answering" } }), ...encodeFrame({ result: "proposal", action: { kind: "none" }, model: "x/y" })];
	s.reply(new Uint8Array(both.slice(0, 7)), new Uint8Array(both.slice(7)));
	assert.deepEqual(await r.next(), { result: "propose_step", step: { kind: "answering" } });
	assert.equal((await r.next())?.result, "proposal");
	r.close();
	assert.equal(await r.next(), undefined);
	await tick();
	assert.equal(s.readyState, 3);
});

test("a watch waits for Ok, then yields each event until the stream ends", async () => {
	const { t, next } = setup();
	const pending = t.watch(machine);
	const s = await next();
	s.accept();
	await tick();
	assert.deepEqual(frames(s).next(), { op: "watch", usage: true });
	const ev = { event: "workspaces", workspaces: [] };
	s.reply(new Uint8Array([...encodeFrame({ result: "ok" }), ...encodeFrame(ev)]));
	const w = await pending;
	assert.deepEqual(await w.next(), ev);
	s.reply(encodeFrame(ev));
	assert.deepEqual(await w.next(), ev);
	s.hangUp();
	assert.equal(await w.next(), undefined);
});

test("a watch refused by dined fails with its message", async () => {
	const { t, next } = setup();
	const pending = t.watch(machine);
	const s = await next();
	s.accept();
	await tick();
	s.reply(encodeFrame({ result: "error", message: "not allowed" }));
	await assert.rejects(pending, /not allowed/);
});

test("reset ends open watches, so the page can watch again after the background", async () => {
	const { t, next } = setup();
	const pending = t.watch(machine);
	const s = await next();
	s.accept();
	await tick();
	s.reply(encodeFrame({ result: "ok" }));
	const w = await pending;
	t.reset();
	assert.equal(await w.next(), undefined);
});

test("attach sends hello after Ok, then carries terminal frames both ways", async () => {
	const { t, next } = setup();
	const pending = t.attach(machine, "ab12cd34:0", 80, 24, { run: 7, bytes: 5 });
	const s = await next();
	s.accept();
	await tick();
	// Output that arrived with the Ok is not lost.
	s.reply(new Uint8Array([...encodeFrame({ result: "ok" }), ...encodeTermFrame({ kind: "data", data: new Uint8Array([104, 105]) })]));
	const term = await pending;
	const d = frames(s);
	assert.deepEqual(d.next(), { op: "attach", agent: "ab12cd34:0" });
	const sent = new TermDecoder();
	sent.push(d.remainder());
	assert.deepEqual(sent.next(), { kind: "hello", hello: { interactive: true, cols: 80, rows: 24, from: { run: 7, bytes: 5 } } });

	const first = await term.next();
	assert.equal(first?.kind, "data");
	assert.deepEqual([...first!.data], [104, 105]);
	s.reply(encodeTermFrame({ kind: "status", status: { state: "idle" } }), encodeTermFrame({ kind: "exit", code: 2 }));
	const st = await term.next();
	assert.equal(st?.kind, "status");
	assert.deepEqual(JSON.parse(st!.status), { state: "idle" });
	const ex = await term.next();
	assert.equal(ex?.kind, "exit");
	assert.equal(ex?.code, 2);
	// The session tells every viewer the size it takes, in line with its output.
	s.reply(encodeTermFrame({ kind: "resize", cols: 40, rows: 30 }));
	const rs = await term.next();
	assert.equal(rs?.kind, "resize");
	assert.deepEqual([rs?.cols, rs?.rows], [40, 30]);
	s.reply(encodeTermFrame({ kind: "at", at: { run: 7, bytes: 9 } }), encodeTermFrame({ kind: "at", at: { run: 7, bytes: 20, modes: "ab" } }));
	const at = await term.next();
	assert.deepEqual([at?.kind, at?.run, at?.bytes, at?.data.length], ["at", 7, 9, 0]);
	const later = await term.next();
	assert.deepEqual([later?.bytes, [...later!.data]], [20, [97, 98]]);

	await term.write(new Uint8Array([7]));
	await term.resize(100, 30);
	const out = new TermDecoder();
	for (const b of s.sent.slice(2)) out.push(b);
	assert.deepEqual(out.next(), { kind: "data", data: new Uint8Array([7]) });
	assert.deepEqual(out.next(), { kind: "resize", cols: 100, rows: 30 });

	await term.close();
	assert.equal(s.readyState, 3);
	assert.equal(await term.next(), undefined);
	await assert.rejects(term.write(new Uint8Array([1])), /closed/);
});

test("a terminal that takes its output far slower than it comes gets no more, but what is typed still gets through", async () => {
	const { t, next } = setup();
	const pending = t.attach(machine, "ab12cd34:0", 80, 24, { run: 0, bytes: 0 });
	const s = await next();
	s.accept();
	await tick();
	s.reply(encodeFrame({ result: "ok" }));
	const term = await pending;
	const mib = encodeTermFrame({ kind: "data", data: new Uint8Array(1 << 20) });
	for (let i = 0; i < 4; i++) {
		for (let n = 0; n < 7; n++) s.reply(mib);
		for (let n = 0; n < 7; n++) assert.equal((await term.next())?.data.length, 1 << 20, "one that keeps up may take any amount");
	}
	for (let n = 0; n < 9; n++) s.reply(mib);
	assert.equal(await term.next(), undefined);
	const sent = s.sent.length;
	await term.write(new Uint8Array([3]));
	assert.equal(s.sent.length, sent + 1);
	await term.close();
	assert.equal(s.readyState, 3);
});

test("a tunnel switches to raw bytes after Ok, keeping bytes that came with it", async () => {
	const { t, next } = setup();
	const pending = t.tunnel(machine, "ab12cd34", 3000);
	const s = await next();
	s.accept();
	await tick();
	s.reply(new Uint8Array([...encodeFrame({ result: "ok" }), 1, 2]));
	const tun = await pending;
	assert.deepEqual(frames(s).next(), { op: "tunnel", workspace: "ab12cd34", port: 3000 });
	assert.deepEqual([...(await tun.read())!], [1, 2]);
	s.reply(new Uint8Array([3]));
	assert.deepEqual([...(await tun.read())!], [3]);
	await tun.write(new Uint8Array([9, 9]));
	assert.deepEqual([...s.sent[1]], [9, 9]);
	s.hangUp();
	assert.equal(await tun.read(), undefined);
});

test("the websocket address is absolute, or relative to the page with ws or wss to match it", () => {
	const https = new URL("https://dine.example.com/app/");
	const http = new URL("http://10.0.0.5:8080/");
	assert.equal(websocketUrl({ websocket: "/ws" }, https), "wss://dine.example.com/ws");
	assert.equal(websocketUrl({ websocket: "/ws" }, http), "ws://10.0.0.5:8080/ws");
	assert.equal(websocketUrl({ websocket: "ws" }, https), "wss://dine.example.com/app/ws");
	assert.equal(websocketUrl({ websocket: "wss://other.example.org/ws" }, http), "wss://other.example.org/ws");
	assert.equal(websocketUrl({ websocket: "https://other.example.org/ws" }, https), null);
	assert.equal(websocketUrl({ websocket: "" }, https), null);
	assert.equal(websocketUrl({ previewOrigin: "https://p.example.com" }, https), null);
	assert.equal(websocketUrl(null, https), null);
});

test("a socket refused because the sign-in session is gone fails as signed out, and no socket opens after", async () => {
	for (const proxy of [{ status: 401, type: "basic" }, { status: 0, type: "opaqueredirect" }]) {
		const { t, next, sockets, probes } = setup(proxy);
		const pending = t.watch(machine);
		(await next()).hangUp();
		await assert.rejects(pending, SignedOutError);
		assert.deepEqual(probes, ["https://dine.example.com/ws?machine=m1"]);
		await assert.rejects(t.request(machine, { op: "list" }), SignedOutError);
		await assert.rejects(t.attach(machine, "ab12cd34:0", 80, 24, { run: 0, bytes: 0 }), SignedOutError);
		assert.equal(sockets.length, 1);
		assert.equal(probes.length, 1);
	}
});

test("a socket that cannot open while still signed in is an ordinary failure, and the next try opens a socket", async () => {
	for (const proxy of [{ status: 400, type: "basic" }, { status: 502, type: "basic" }, "unreachable" as const]) {
		const { t, next, sockets } = setup(proxy);
		const first = t.watch(machine);
		(await next()).hangUp();
		await assert.rejects(first, (e) => !(e instanceof SignedOutError) && /cannot reach/.test(String(e)));
		void t.watch(machine);
		await next();
		assert.equal(sockets.length, 2);
	}
});

test("a socket that opened and then closed asks nothing about the session", async () => {
	const { t, next, probes } = setup({ status: 401, type: "basic" });
	const pending = t.request(machine, { op: "list" });
	const s = await next();
	s.accept();
	await tick();
	s.hangUp();
	await assert.rejects(pending, /closed before reply/);
	assert.deepEqual(probes, []);
});
