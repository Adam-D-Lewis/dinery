// On a phone, an agent's terminal takes a finger as the terminal apps do (Termius, Blink): a tap on a link opens it, a
// long press selects a word with a handle at each end and a Copy toolbar, a handle drags the selection further, Copy
// copies it, and a swipe still scrolls, selecting nothing. The demo agent (?demo=agents) prints a PR address, a local
// dev server's address, a published document's address and an OSC 8 hyperlink, with the mouse turned on as an agent's TUI does. At 390 x 844, touch.
// Usage: node term-touch.mjs <base-url> [screenshot-dir]   (scripts/e2e-term-touch.sh serves web/dist)
import { chromium } from "playwright";

const [base, shots] = process.argv.slice(2);
const failures = [];
const check = (ok, msg) => {
	if (!ok) failures.push(msg);
	console.log(`${ok ? "ok  " : "FAIL"} ${msg}`);
};

const browser = await chromium.launch(process.env.CHROMIUM ? { executablePath: process.env.CHROMIUM } : {});
const ctx = await browser.newContext({ viewport: { width: 390, height: 844 }, deviceScaleFactor: 2, isMobile: true, hasTouch: true, colorScheme: "dark" });
await ctx.grantPermissions(["clipboard-read", "clipboard-write"], { origin: new URL(base).origin });
// Every page the app opens is noted instead: its address, or a blank tab and the address it is sent to.
await ctx.addInitScript(() => {
	window.__opened = [];
	window.open = (url) => {
		const tab = { closed: false, close() {}, location: {} };
		let href = url;
		Object.defineProperty(tab.location, "href", { get: () => href, set: (u) => window.__opened.push((href = u)) });
		window.__opened.push(url);
		return tab;
	};
});
const p = await ctx.newPage();
p.on("pageerror", (e) => check(false, `page error: ${e.message}`));
const cdp = await ctx.newCDPSession(p);
const touch = (type, x, y) => cdp.send("Input.dispatchTouchEvent", { type, touchPoints: type === "touchEnd" ? [] : [{ x, y, id: 1 }] });
const tap = async ({ x, y }) => {
	await touch("touchStart", x, y);
	await touch("touchEnd", x, y);
	await p.waitForTimeout(400);
};
const hold = async ({ x, y }) => {
	await touch("touchStart", x, y);
	await p.waitForTimeout(700);
	await touch("touchEnd", x, y);
	await p.waitForTimeout(200);
};
const opened = () => p.evaluate(() => window.__opened.splice(0));
const clipboard = () => p.evaluate(() => navigator.clipboard.readText());

/** The middle of the `at`-th character of `text` where the terminal shows it, in page pixels. */
const where = (text, at = 0) =>
	p.evaluate(
		([text, at]) => {
			const row = [...document.querySelectorAll(".term-host .xterm-rows > div")].find((r) => r.textContent.includes(text));
			if (!row) return null;
			let i = row.textContent.indexOf(text) + at;
			const walk = document.createTreeWalker(row, NodeFilter.SHOW_TEXT);
			for (let n = walk.nextNode(); n; n = walk.nextNode()) {
				if (i < n.length) {
					const range = document.createRange();
					range.setStart(n, i);
					range.setEnd(n, i + 1);
					const r = range.getBoundingClientRect();
					return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
				}
				i -= n.length;
			}
			return null;
		},
		[text, at],
	);

await p.goto(`${base}/?demo=agents`);
await p.locator(".app").waitFor();
await p.evaluate(() => dispatchEvent(new CustomEvent("dine:go", { detail: { view: { name: "agent", machine: "m-workstation", agent: "a1b2c3d4:0" }, replace: false } })));
await p.locator(".term-host .xterm-rows").waitFor();
await p.getByText("Run it against staging").first().waitFor();
await p.waitForTimeout(500);

// Links.
// At 52 columns the PR address wraps onto a second row: it opens whole from either.
await tap(await where("github.com/example-org", 4));
check((await opened()).join() === "https://github.com/example-org/api-server/pull/42", "a tap on a PR address opens it in the browser");
await tap((await p.evaluate(() => [...document.querySelectorAll(".term-host .xterm-rows > div")].findIndex((r) => r.textContent.endsWith("/pull/")))) >= 0 ? await where("42", 0) : null);
check((await opened()).join() === "https://github.com/example-org/api-server/pull/42", "and from the row it wraps onto");
await tap(await where("http://localhost:5173/", 8));
// A preview opens a blank tab during the tap, for the page the machine then sends it to (the demo leaves it blank).
const preview = (await opened()).join();
check(preview === "about:blank", `a tap on a local dev server's address opens it as the sandbox's preview, not as localhost (${preview})`);
await tap(await where("docs are", 1));
const docs = (await opened()).join();
check(docs === "https://docs.example.com/billing", `a tap on an OSC 8 hyperlink opens its address (${docs})`);
await tap(await where("The migration is ready", 6));
check((await opened()).length === 0, "a tap on plain text opens nothing");
check((await p.locator(".tsel-bar").count()) === 0, "and selects nothing");

// A published document's address (what `dine artifact publish` prints, on this machine's own address) opens its page
// in the app, wherever the app runs: not a preview of port 7433 and not a browser tab.
await tap(await where("artifacts/0a1b", 3));
await p.waitForTimeout(300);
check(new URL(p.url()).pathname === "/artifacts/0a1b2c3d4e5f6071" && (await opened()).length === 0, `a tap on a published document's address opens its page in the app (${p.url()})`);
await p.locator(".run-head h1", { hasText: "Billing migration report" }).waitFor();
await p.goBack();
await p.locator(".term-host .xterm-rows").waitFor();
await p.getByText("Run it against staging").first().waitFor();
await p.waitForTimeout(500);

// Selection.
await hold(await where("The migration is ready", 6));
check(await p.locator(".tsel-bar").isVisible(), "a long press shows the Copy toolbar");
check((await p.locator(".tsel-handle:not([hidden])").count()) === 2, "with a handle at each end of the selection");
if (shots) await p.screenshot({ path: `${shots}/touch-select-word.png` });
await p.locator(".tsel-bar").getByRole("button", { name: "Copy" }).click();
await p.waitForTimeout(300);
check((await clipboard()) === "migration", `Copy copies the word that was pressed (${JSON.stringify(await clipboard())})`);
check((await p.locator(".tsel-bar").count()) === 0 && (await p.locator(".tsel-handle:not([hidden])").count()) === 0, "and the toolbar and handles go");

await hold(await where("The migration is ready", 6));
{
	const h = await p.locator(".tsel-end").boundingBox();
	const end = await where("against staging", 6);
	const x0 = h.x + h.width / 2;
	const y0 = h.y + h.height + 8;
	await touch("touchStart", x0, y0);
	for (let k = 1; k <= 5; k++) await touch("touchMove", x0 + ((end.x - x0) * k) / 5, y0 + ((end.y + 14 - y0) * k) / 5);
	await touch("touchEnd", end.x, end.y);
	await p.waitForTimeout(200);
}
if (shots) await p.screenshot({ path: `${shots}/touch-select-drag.png` });
await p.locator(".tsel-bar").getByRole("button", { name: "Copy" }).click();
await p.waitForTimeout(300);
const dragged = await clipboard();
check(dragged.startsWith("migration is ready and the tests pass") && dragged.endsWith("against"), `dragging the end handle extends the selection (${JSON.stringify(dragged)})`);

await hold(await where("The migration is ready", 6));
await tap(await where("Welcome to Claude Code", 2));
check((await p.locator(".tsel-bar").count()) === 0, "a tap elsewhere ends the selection");

// A swipe goes to scrolling (here, as wheel steps to the agent, which has the mouse): no selection, nothing opened.
await p.evaluate(() => {
	window.__wheels = 0;
	document.querySelector(".term-host .xterm").addEventListener("wheel", () => window.__wheels++, true);
});
{
	const s = await where("The migration is ready", 6);
	await touch("touchStart", s.x, s.y);
	for (let k = 1; k <= 8; k++) await touch("touchMove", s.x, s.y + k * 25);
	await p.waitForTimeout(600);
	await touch("touchEnd", s.x, s.y + 200);
	await p.waitForTimeout(300);
}
check((await p.evaluate(() => window.__wheels)) > 0, "a swipe still scrolls");
check((await p.locator(".tsel-bar").count()) === 0 && (await opened()).length === 0, "a swipe that pauses selects nothing and opens nothing");

// More's menu copies what the terminal shows.
await p.locator(".page-bar [aria-label^='More']").click();
await p.getByRole("menuitem", { name: "Copy visible text" }).click();
await p.waitForTimeout(300);
const visible = await clipboard();
check(visible.replace(/\s+/g, " ").includes("Run it against staging") && visible.includes("Yes, run it on staging"), "More > Copy visible text copies the screen");

await browser.close();
if (failures.length) {
	console.log(`\n${failures.length} failed`);
	process.exit(1);
}
console.log("\nall passed");
