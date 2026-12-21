// Signs a real browser in to the app the way docs/quickstart.md says: open
// the app, read the code its sign-in screen shows, approve it on the
// machine with `dine device approve`, and wait for the app to show the
// machine. Drives an installed Chrome over the DevTools protocol, with
// Node's own fetch and WebSocket, so it needs no npm package.
//
//   node scripts/quickstart-signin.mjs http://127.0.0.1:7433/
//
// CHROME names the browser (default google-chrome).
import { execFileSync, spawn } from "node:child_process";
import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const url = process.argv[2] ?? "http://127.0.0.1:7433/";
const port = 9333;
const chrome = spawn(process.env.CHROME ?? "google-chrome", [
	"--headless=new",
	`--remote-debugging-port=${port}`,
	`--user-data-dir=${mkdtempSync(join(tmpdir(), "quickstart-chrome-"))}`,
	"--no-first-run",
	"about:blank",
], { stdio: ["ignore", "ignore", "pipe"] });
// What Chrome said, for when it does not come up.
let chromeErr = "";
chrome.stderr.on("data", (d) => { chromeErr = (chromeErr + d).slice(-4000); });
let chromeExit = null;
chrome.on("exit", (code, signal) => { chromeExit = signal ?? code; });
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const fail = (why) => {
	console.error(`quickstart-signin: ${why}`);
	chrome.kill();
	process.exit(1);
};

async function page() {
	// A cold Chrome on a busy machine can take well over 10 seconds.
	for (let i = 0; i < 300 && chromeExit === null; i++) {
		try {
			const tabs = await (await fetch(`http://127.0.0.1:${port}/json/list`)).json();
			const tab = tabs.find((t) => t.type === "page");
			if (tab) return tab.webSocketDebuggerUrl;
		} catch {}
		await sleep(200);
	}
	fail(`Chrome did not start${chromeExit === null ? " in 60 s" : ` (exited: ${chromeExit})`}; it said:\n${chromeErr}`);
}

const ws = new WebSocket(await page());
await new Promise((ok, bad) => {
	ws.onopen = ok;
	ws.onerror = bad;
});
let next = 0;
const waiting = new Map();
ws.onmessage = (m) => {
	const msg = JSON.parse(m.data);
	waiting.get(msg.id)?.(msg);
	waiting.delete(msg.id);
};
const send = (method, params = {}) =>
	new Promise((ok) => {
		const id = ++next;
		waiting.set(id, ok);
		ws.send(JSON.stringify({ id, method, params }));
	});
const value = async (expr) => (await send("Runtime.evaluate", { expression: expr, returnByValue: true })).result?.result?.value;
async function until(what, expr, secs) {
	for (let i = 0; i < secs * 2; i++) {
		const v = await value(expr);
		if (v) return v;
		await sleep(500);
	}
	fail(`${what} after ${secs} s; the page shows: ${await value("document.body.innerText")}`);
}

await send("Page.navigate", { url });
const code = await until("no sign-in code", `document.querySelector("[data-user-code]")?.dataset.userCode`, 90);
const shown = `${code.slice(0, 4)}-${code.slice(4)}`;
console.log(`the sign-in screen shows ${shown}; running: dine device approve ${shown}`);
console.log(execFileSync("dine", ["device", "approve", shown], { encoding: "utf8" }).trim());
// Signed in: the app's shell, whose sidebar counts the machines online
// (the app opens on the chat, not the agent list).
await until("still on the sign-in screen", `!document.querySelector(".signin-screen") && /of \\d+ machines? online/.test(document.body.innerText)`, 90);
console.log("signed in: the app shows its machines online");
ws.close();
chrome.kill();
