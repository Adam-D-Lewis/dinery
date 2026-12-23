// Coming back to the browser tab finds an agent's terminal as it was left. The app attaches again each time (a phone
// drops a page's sockets in the background and tells no one) and says how much of the output it has, so the session
// sends only what is new: the screen stands still, at the line it was scrolled to. The real app over its WebSocket, with
// a machine played by this file; with a plain terminal, an agent's full-screen one, and a session of an older dine-guest,
// which sends everything each time.
// Usage: node terminal-return.mjs <base-url> [out-dir]
// CHROMIUM=/path/to/chromium uses that browser instead of Playwright's own.
import { chromium } from "playwright";
import { encodeFrame, encodeTermFrame, FrameDecoder, TermDecoder } from "../src/codec.ts";

const [base, out] = process.argv.slice(2);
const failures = [];
const check = (ok, msg) => {
	if (!ok) failures.push(msg);
	console.log(`${ok ? "ok  " : "FAIL"} ${msg}`);
};

const MACHINE = { id: "m1", name: "pico", relay: "" };
const AGENT = "a1b2c3d4:0";
const WORKSPACE = {
	id: "a1b2c3d4",
	name: "web",
	state: "running",
	detail: null,
	projects: ["web"],
	agents: [{ id: AGENT, harness: { kind: "claude" }, prompt: "A long conversation", status: { state: "idle" } }],
	ports: [],
	policy: { network: { kind: "open" }, credentials: [], mounts: [], cpus: 2, memory_mib: 2048 },
	browser_port: null,
};
const text = (s) => ({ kind: "data", data: new TextEncoder().encode(s) });
const PAD = "words of the conversation ".repeat(3);
/** When the session's server started. */
const RUN = 1_798_000_000_000;

/** An agent's session, as dine-guest serves one: an attach gets the output it does not have, then the status, then what is new. */
class Session {
	attaches = 0;
	/** The bytes of output the last attach got. */
	sent = 0;
	typed = "";
	/** Holds the reply to the next attach back until `release`. */
	slow = false;
	release = () => {};
	/** The open streams: each can `send` a frame and `close`. */
	streams = new Set();
	printed = new Uint8Array(0);

	constructor(name) {
		this.older = name === "older";
		const full = name === "full-screen";
		const say = (n) => (full ? `\x1b[H\x1b[2Jmessage ${n}\r\n${PAD}\r\n` : `message ${n} ${PAD}\r\n`);
		let all = full ? "\x1b[?1049h" : "";
		for (let n = 1; n <= 400; n++) all += say(n);
		// A full-screen agent scrolls by itself: its person has gone back to message 200.
		this.print(full ? all + say(200) : all);
	}

	/** Prints, and tells every open stream. */
	print(s) {
		const f = text(s);
		this.printed = new Uint8Array([...this.printed, ...f.data]);
		for (const s of this.streams) s.send(f);
	}

	/** Every open stream dies and no one is told. */
	lose() {
		this.streams.clear();
	}

	attach(stream, { cols, rows, from }) {
		this.attaches++;
		const start = !this.older && from?.run === RUN && from.bytes <= this.printed.length ? from.bytes : 0;
		const data = this.printed.slice(start);
		this.sent = data.length;
		if (from && !this.older) stream.send({ kind: "at", at: { run: RUN, bytes: start } });
		stream.send({ kind: "resize", cols, rows });
		if (data.length) stream.send({ kind: "data", data });
		stream.send({ kind: "status", status: { state: "idle" } });
		this.streams.add(stream);
	}

	hear(stream, f) {
		if (f.kind === "hello") return this.attach(stream, f.hello);
		if (!this.streams.has(stream)) return;
		if (f.kind === "data") this.typed += new TextDecoder().decode(f.data);
		if (f.kind === "resize") for (const s of this.streams) s.send(f);
	}
}

/** One WebSocket to the machine: a request and its reply, or the stream it opens. */
const serve = (ws, session) => {
	const reply = (r) => ws.send(Buffer.from(encodeFrame(r)));
	const stream = { send: (f) => ws.send(Buffer.from(encodeTermFrame(f))), close: () => ws.close() };
	const dec = new FrameDecoder();
	const term = new TermDecoder();
	let attached = false;
	ws.onMessage(async (m) => {
		(attached ? term : dec).push(new Uint8Array(m));
		const req = attached ? undefined : dec.next();
		if (req?.op === "watch") {
			reply({ result: "ok" });
			reply({ event: "workspaces", workspaces: [WORKSPACE] });
		} else if (req?.op === "fleet") reply({ result: "fleet", machines: [MACHINE], clients: [] });
		else if (req?.op === "attach") {
			attached = true;
			if (session.slow) await new Promise((r) => (session.release = r));
			reply({ result: "ok" });
			term.push(dec.remainder());
		} else if (req) reply({ result: "error", message: "not played here" });
		for (let f; attached && (f = term.next()); ) session.hear(stream, f);
	});
	ws.onClose(() => session.streams.delete(stream));
};

const rows = (p) => p.locator(".term-host .xterm-rows");
/** The tab goes to the background and comes back, as the browser tells its page. */
const awayAndBack = (p) =>
	p.evaluate(() => {
		for (const state of ["hidden", "visible"]) {
			Object.defineProperty(document, "visibilityState", { configurable: true, get: () => state });
			document.dispatchEvent(new Event("visibilitychange"));
		}
	});
const until = async (ok, ms) => {
	for (const end = Date.now() + ms; !ok() && Date.now() < end; ) await new Promise((r) => setTimeout(r, 25));
	return ok();
};

const browser = await chromium.launch(process.env.CHROMIUM ? { executablePath: process.env.CHROMIUM } : {});
const run = async (name) => {
	const session = new Session(name);
	const full = name === "full-screen";
	const ok = (good, msg) => check(good, `${name}: ${msg}`);
	// The app's service worker would fetch around the routes set here.
	const ctx = await browser.newContext({ viewport: { width: 1280, height: 800 }, serviceWorkers: "block" });
	const p = await ctx.newPage();
	p.on("pageerror", (e) => ok(false, `page error: ${e.message}`));
	await p.route("**/config.json", (r) => r.fulfill({ json: { websocket: "/ws" } }));
	await p.routeWebSocket(/\/ws(\?|$)/, (ws) => serve(ws, session));
	await p.goto(base);
	await p.locator(".app").waitFor();
	await p.evaluate((agent) => dispatchEvent(new CustomEvent("dine:go", { detail: { view: { name: "agent", machine: "m1", agent }, replace: false } })), AGENT);
	await rows(p).filter({ hasText: full ? "message 200" : "message 400" }).waitFor({ timeout: 10_000 });
	/** Pages a plain terminal: a full-screen agent scrolls by itself. */
	const page = async (key, times) => {
		for (let i = 0; !full && i < times; i++) await p.keyboard.press(`Shift+${key}`);
		await p.waitForTimeout(300);
	};
	/** Leaves the tab and comes back, and waits until the terminal is attached anew. */
	const back = async () => {
		const n = session.attaches;
		await awayAndBack(p);
		const again = await until(() => session.attaches === n + 1, 2000);
		await p.waitForTimeout(500);
		return again;
	};
	const has = async (s) => (await rows(p).innerText()).includes(s);

	if (session.older) {
		await page("PageUp", 6);
		ok(await back(), "coming back attaches again");
		ok(session.sent === session.printed.length && (await has("message 400")), "it sends everything, which is drawn once, to its end");
		session.print("message 401\r\n");
		await p.waitForTimeout(300);
		ok(await has("message 401"), "what it prints next is there");
		return ctx.close();
	}

	await page("PageUp", 6);
	const place = await rows(p).innerText();
	ok(/message 2\d\d/.test(place) && !place.includes("message 400"), "the person has gone back in the conversation");
	ok((await back()) && session.sent === 0, `coming back sends nothing again (${session.sent} bytes)`);
	ok((await rows(p).innerText()) === place, "the tab comes back as it was left");
	ok(await until(() => session.streams.size === 1, 3000), "the stream it had is closed");

	// Typed while the new stream is not open yet.
	session.slow = true;
	await awayAndBack(p);
	await p.waitForTimeout(300);
	await p.keyboard.type("hi");
	ok(await until(() => session.typed === "hi", 1000), "what is typed on the way back reaches the agent");
	session.slow = false;
	session.release();
	await p.waitForTimeout(500);
	await p.keyboard.type("yo");
	ok(await until(() => session.typed === "hiyo", 1000), "and what is typed next, on the new stream");
	// Typing took a plain terminal to its end.
	await page("PageUp", 6);

	// The stream died unseen, and the agent printed on.
	session.lose();
	if (!full) session.print("message 401\r\n");
	ok((await back()) && session.sent === (full ? 0 : 13), `after a stream that died, only what is new is sent (${session.sent} bytes)`);
	ok((await rows(p).innerText()) === place, "it is back at the line it was scrolled to");

	// The session ends the stream of a viewer too far behind: no tab switch is needed.
	const n = session.attaches;
	for (const s of session.streams) s.close();
	session.print(full ? "\x1b[Hmessage 402" : "message 402\r\n");
	ok(await until(() => session.attaches === n + 1, 2000), "a stream that ends is attached again by itself");
	await page("PageDown", 8);
	const end = full ? ["message 402"] : ["message 400", "message 401", "message 402"];
	ok((await Promise.all(end.map(has))).every(Boolean), "nothing printed meanwhile is missing");
	if (out) await p.screenshot({ path: `${out}/terminal-return-${name}.png` });
	await ctx.close();
};
await Promise.all(["plain", "full-screen", "older"].map(run));

await browser.close();
if (failures.length) {
	console.log(`\n${failures.length} failed`);
	process.exit(1);
}
console.log("\nall passed");
