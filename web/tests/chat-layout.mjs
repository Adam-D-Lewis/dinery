// The chat's layout check, run in CI: the orchestrator chat in the demo (?demo=agents), on a desktop (1440 and 1946 wide) and a
// phone (375 wide), light and dark, in each of its states (the setup, empty, a conversation, the orchestrator working,
// the actions menu, files in the box, the control plane restarting). It fails on:
// - text clipped by its box without an ellipsis, or spilling out of it; a short identifier broken across lines;
// - elements that overlap or touch (closer than 2px), and text flush against the edge of the box it sits in;
// - the page scrolling sideways, or content closer than 8px to the window's edge (the bottom too);
// - a missing icon (an icon-only button with no drawn icon, an empty icon);
// - text with contrast below WCAG AA (4.5:1, 3:1 for large text);
// - type off the app's scale: any size that is not one of its tokens, a message's text not at the body size and a line
//   height of about 1.5, a heading larger than the app's page title (a message's larger than a title), a page title of
//   the chat's own;
// - a head that is not one compact row of the page's bar (the agent's logo tile, its state, the model and account
//   pickers on one line on a desk; within 52px on a phone), or a coloured dot for the state;
// - an agent's card on a line with a message's words; text faded by a mask; a message column wider than 768px, not
//   centred, or not lined up with the text box;
// - a raw transport error on screen.
// Usage: node chat-layout.mjs <base-url> [out-dir]
// CHROMIUM=/path/to/chromium uses that browser instead of Playwright's own.
import { chromium } from "playwright";
import { faults } from "./layout-faults.mjs";

const [base, out] = process.argv.slice(2);
const launch = process.env.CHROMIUM ? { executablePath: process.env.CHROMIUM } : {};
const variants = [
	{ name: "desktop-light", viewport: { width: 1440, height: 900 }, scheme: "light" },
	{ name: "desktop-dark", viewport: { width: 1440, height: 900 }, scheme: "dark" },
	{ name: "wide-light", viewport: { width: 1946, height: 1000 }, scheme: "light" },
	{ name: "wide-dark", viewport: { width: 1946, height: 1000 }, scheme: "dark" },
	{ name: "phone-light", viewport: { width: 375, height: 812 }, scheme: "light", touch: true },
	{ name: "phone-dark", viewport: { width: 375, height: 812 }, scheme: "dark", touch: true },
];

const box = (p) => p.locator("#chat-input");
const states = [
	{ name: "setup", url: "/chat?demo=agents&chat=new", ready: (p) => p.getByRole("button", { name: /Start orchestrator|^Start$/ }).waitFor() },
	{ name: "empty", url: "/chat?demo=agents&chat=empty", ready: (p) => box(p).waitFor() },
	{ name: "conversation", url: "/chat?demo=agents", ready: (p) => box(p).waitFor() },
	{
		name: "working",
		url: "/chat?demo=agents",
		ready: async (p) => {
			await box(p).fill("status?");
			await p.getByRole("button", { name: /^Send/ }).click();
			await p.locator(".chat-typing").waitFor();
		},
	},
	{
		name: "actions",
		url: "/chat?demo=agents",
		ready: async (p) => {
			await box(p).fill("");
			await box(p).pressSequentially("/");
			await p.getByRole("listbox").waitFor();
		},
	},
	{
		name: "restarting",
		url: "/chat?demo=agents",
		ready: async (p) => {
			await box(p).waitFor();
			await p.evaluate(() => (window.dineDemoChatDown = true));
			// A message sent meanwhile stays, said so, with Retry.
			await box(p).fill("are you there?");
			await p.getByRole("button", { name: /^Send/ }).click();
			await p
				.getByText(/^Not sent yet/)
				.waitFor({ timeout: 8000 })
				.catch(() => p.evaluate(() => (window.chatLayoutFault = "a message sent while the machine restarts shows no inline state with Retry")));
			// Longer than the chat may stay quiet about it.
			await p.waitForTimeout(23_000);
		},
	},
];

const failures = [];
const browser = await chromium.launch(launch);
for (const v of variants) {
	const ctx = await browser.newContext({ viewport: v.viewport, colorScheme: v.scheme, isMobile: !!v.touch, hasTouch: !!v.touch, serviceWorkers: "block" });
	await ctx.addInitScript((s) => {
		try {
			localStorage.setItem("dine.theme", s);
			localStorage.removeItem("dine.chat.draft");
		} catch {}
	}, v.scheme);
	for (const s of states) {
		const page = await ctx.newPage();
		page.on("pageerror", (e) => failures.push(`${v.name} ${s.name}: page error ${e.message}`));
		await page.goto(`${base}${s.url}`);
		await s.ready(page);
		// The pointer leaves what it clicked: no hover look in the picture.
		await page.mouse.move(1, 1);
		await page.waitForTimeout(600);
		await page.evaluate(() => Promise.all(document.getAnimations().filter((a) => a.effect?.getComputedTiming().iterations !== Infinity).map((a) => a.finished.catch(() => {}))));
		const bad = await page.evaluate(faults);
		if (out) await page.screenshot({ path: `${out}/${v.name}-${s.name}.png` });
		for (const b of bad) failures.push(`${v.name} ${s.name}: ${b}`);
		console.log(`${bad.length ? "FAIL" : "ok  "} ${v.name} ${s.name}${bad.length ? `\n  ${bad.join("\n  ")}` : ""}`);
		await page.close();
	}
	await ctx.close();
}
await browser.close();
if (failures.length) {
	console.error(`\n${failures.length} chat layout fault(s)`);
	process.exit(1);
}
