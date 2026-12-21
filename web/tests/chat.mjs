// The orchestrator chat, driven in the demo (?demo=agents) on a desktop and a phone, light and dark: the composer
// practices of "the life of a composer" (composer.pablostanley.com) as a person meets them, with a screenshot of each
// step, and the chat beside the Agents page so the two can be compared.
// Usage: node chat.mjs <base-url> <out-dir>
// CHROMIUM=/path/to/chromium uses that browser instead of Playwright's own.
import { chromium } from "playwright";

const [base, out] = process.argv.slice(2);
const launch = process.env.CHROMIUM ? { executablePath: process.env.CHROMIUM } : {};
const variants = [
	{ name: "desktop-light", viewport: { width: 1440, height: 900 }, scheme: "light" },
	{ name: "desktop-dark", viewport: { width: 1440, height: 900 }, scheme: "dark" },
	{ name: "phone-light", viewport: { width: 390, height: 844 }, scheme: "light", touch: true },
	{ name: "phone-dark", viewport: { width: 390, height: 844 }, scheme: "dark", touch: true },
];

const failures = [];
const check = (v, what, ok, detail = "") => {
	if (!ok) failures.push(`${v.name}: ${what}${detail ? ` (${detail})` : ""}`);
	console.log(`${ok ? "ok  " : "FAIL"} ${v.name} ${what}${!ok && detail ? `: ${detail}` : ""}`);
};

const browser = await chromium.launch(launch);
for (const v of variants) {
	const ctx = await browser.newContext({ viewport: v.viewport, colorScheme: v.scheme, isMobile: !!v.touch, hasTouch: !!v.touch, serviceWorkers: "block" });
	await ctx.addInitScript((s) => {
		try {
			localStorage.setItem("dine.theme", s);
			localStorage.removeItem("dine.chat.draft");
		} catch {}
	}, v.scheme);
	const page = await ctx.newPage();
	page.on("pageerror", (e) => failures.push(`${v.name}: page error ${e.message}`));
	const shot = (step) => page.screenshot({ path: `${out}/${v.name}-${step}.png` });
	const box = page.locator("#chat-input");
	const height = () => box.evaluate((e) => e.getBoundingClientRect().height);

	// All agents and one agent's page, to set beside the chat.
	await page.goto(`${base}/?demo=agents&filter=all`);
	await page.locator("[data-agent]").first().waitFor();
	await page.waitForTimeout(500);
	await shot("agents");
	await page.goto(`${base}/a/m-workstation/a1b2c3d4:0?demo=agents`);
	await page.locator(".term-screen").waitFor();
	await page.waitForTimeout(800);
	await shot("agent");
	await page.goto(`${base}/chat?demo=agents`);
	await page.locator("#chat-input").waitFor();
	await page.waitForTimeout(800);
	await shot("chat");
	// The three side by side, in one picture.
	const pics = await Promise.all(["chat", "agents", "agent"].map(async (n) => `data:image/png;base64,${(await import("node:fs")).readFileSync(`${out}/${v.name}-${n}.png`).toString("base64")}`));
	const board = await ctx.newPage();
	await board.setViewportSize({ width: v.viewport.width * 3 + 40, height: v.viewport.height + 56 });
	await board.setContent(`<body style="margin:0;background:#888;font:14px system-ui;display:flex;gap:10px;padding:10px">${pics.map((p, i) => `<figure style="margin:0"><figcaption style="color:#fff;padding:0 0 6px">${["Chat", "All agents", "One agent"][i]}</figcaption><img src="${p}" width="${v.viewport.width}"></figure>`).join("")}</body>`);
	await board.screenshot({ path: `${out}/${v.name}-side-by-side.png`, fullPage: true });
	await board.close();
	check(v, "the page's bar names the orchestrator as an agent's page does: its logo tile and its state", (await page.locator(".page-bar-lead .kind-tile").count()) === 1 && (await page.locator(".page-bar .term-title .glyph").count()) === 1);
	check(v, "an agent named in a message gets the agent's card", (await page.locator(".chat-answer .agent-card").count()) >= 3);
	// The account it signs in with shows in the head; changing it there moves it onto the one picked.
	const account = page.locator(".chat-account");
	check(v, "the head shows the account it signs in with", (await account.textContent())?.includes("claude-work") ?? false);
	await account.click();
	await page.getByRole("option", { name: /personal/ }).click();
	await page.waitForFunction(() => !document.querySelector(".chat-account")?.textContent?.includes("claude-work"));
	check(v, "picking another account moves it there", !((await account.textContent()) ?? "").includes("claude-work"));
	check(v, "the page's head stays in view with the chat at its latest message", await page.locator(".page-bar .term-title").isVisible());
	check(v, "the window itself does not scroll: the messages do", await page.evaluate(() => document.scrollingElement.scrollHeight <= innerHeight + 1));

	// 14. Where the box lives: in the middle of an empty page, under a welcome.
	await page.goto(`${base}/chat?demo=agents&chat=empty`);
	await box.waitFor();
	await page.waitForTimeout(500);
	check(v, "the sidebar shows Chat as the current page", (await page.locator("#side-nav [aria-current=page]").first().textContent())?.includes("Chat") ?? false);
	const mid = await page.locator(".chat-dock").evaluate((e) => {
		const r = e.getBoundingClientRect();
		return (r.top + r.bottom) / 2 / innerHeight;
	});
	check(v, "the empty chat has its box in the middle of the page", mid > 0.3 && mid < 0.7, `at ${Math.round(mid * 100)}% of the height`);
	check(v, "a welcome greets the owner by name", /^Good (morning|afternoon|evening), alice\.$/.test((await page.locator(".chat-welcome h2").textContent()) ?? ""));
	// 1. 16px words, so a phone does not zoom in.
	check(v, "the box's words are 16px", (await box.evaluate((e) => getComputedStyle(e).fontSize)) === "16px");
	// 7. Empty: the one button is the microphone.
	check(v, "the empty box's button is the microphone", await page.getByRole("button", { name: "Dictate" }).isVisible());
	check(v, "no send button while empty", (await page.getByRole("button", { name: "Send message" }).count()) === 0);
	await shot("empty");

	const oneLine = await height();
	if (!v.touch) {
		// 21. The suggestion in the placeholder is taken with Tab.
		const suggested = await box.getAttribute("placeholder");
		await box.focus();
		await page.keyboard.press("Tab");
		check(v, "Tab takes the suggestion", (await box.inputValue()) === suggested, `${await box.inputValue()} vs ${suggested}`);
		check(v, "with words in, the button is Send", await page.getByRole("button", { name: "Send message" }).isVisible());
		await page.keyboard.press("ControlOrMeta+A");
		await page.keyboard.press("Backspace");
	}

	// 10. Enter sends on a keyboard; Shift+Enter, and Enter on a phone, make a new line.
	await box.focus();
	await page.keyboard.type("first line");
	if (v.touch) await page.keyboard.press("Enter");
	else await page.keyboard.press("Shift+Enter");
	await page.keyboard.type("second line");
	check(v, v.touch ? "Enter on a phone makes a new line" : "Shift+Enter makes a new line", (await box.inputValue()) === "first line\nsecond line", JSON.stringify(await box.inputValue()));
	// 11. The box grows with the words, then stops at five lines and scrolls.
	check(v, "the box grows with a second line", (await height()) > oneLine);
	// The words keep their place between + and the button as the box grows: nothing jumps.
	await box.fill("one line");
	const at = await box.evaluate((e) => e.getBoundingClientRect().left);
	await box.fill("first line\nsecond line");
	check(v, "the words keep their place as the box grows", (await box.evaluate((e) => e.getBoundingClientRect().left)) === at);
	await box.fill(Array.from({ length: 12 }, (_, i) => `line ${i + 1}`).join("\n"));
	const capped = await box.evaluate((e) => ({ h: e.getBoundingClientRect().height, scroll: e.scrollHeight > e.clientHeight }));
	check(v, "twelve lines stop at five and scroll", capped.h <= 5 * 24 + 18 && capped.scroll, `${capped.h}px`);
	await shot("long");

	// 10. Enter that confirms an input method's word never sends.
	await box.fill("こんにちは");
	await box.evaluate((e) => e.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", isComposing: true, bubbles: true, cancelable: true })));
	check(v, "Enter confirming an input method's word keeps the words", (await box.inputValue()) === "こんにちは");

	// 24. "/" at the start opens the actions, in the + menu's words; Escape closes it.
	await box.fill("");
	await box.focus();
	await page.keyboard.type("/");
	const menu = page.getByRole("listbox", { name: "Actions" });
	check(v, "/ opens the actions", await menu.isVisible());
	check(v, "the box says which action is picked", (await box.getAttribute("aria-activedescendant")) === "chat-menu-0");
	await page.waitForTimeout(300);
	await shot("slash");
	await page.keyboard.press("Escape");
	check(v, "Escape closes the actions", !(await menu.isVisible()));
	// 24. "@" names an agent; the pick becomes part of the sentence.
	await box.fill("");
	await page.keyboard.type("tell @kimi");
	const agents = page.getByRole("listbox", { name: "Agents" });
	check(v, "@ opens the agents", await agents.isVisible());
	await page.waitForTimeout(300);
	await shot("mention");
	await page.keyboard.press("Enter");
	check(v, "picking an agent puts its id in the sentence", /^tell @\S+ $/.test(await box.inputValue()), JSON.stringify(await box.inputValue()));

	// 12. A pasted wall of text becomes a file inside the box, not a box full of words.
	await box.fill("");
	await box.evaluate((e) => {
		const dt = new DataTransfer();
		dt.setData("text/plain", "the whole brief\n".repeat(200));
		e.dispatchEvent(new ClipboardEvent("paste", { clipboardData: dt, bubbles: true, cancelable: true }));
	});
	const chip = page.locator(".chat-files li").first();
	await chip.waitFor();
	check(v, "a pasted wall of text becomes a file chip", (await chip.textContent())?.includes("Pasted text.txt") ?? false);
	check(v, "the box stays empty of the pasted words", (await box.inputValue()) === "");
	await page.getByRole("button", { name: "Remove Pasted text.txt" }).waitFor();
	check(v, "once up, the file has its x", true);
	// 12. A file dropped anywhere on the page joins the message.
	await page.locator("main.chat").evaluate((e) => {
		const dt = new DataTransfer();
		dt.items.add(new File(["hello"], "notes.txt", { type: "text/plain" }));
		e.dispatchEvent(new DragEvent("dragenter", { dataTransfer: dt, bubbles: true, cancelable: true }));
		e.dispatchEvent(new DragEvent("drop", { dataTransfer: dt, bubbles: true, cancelable: true }));
	});
	await page.getByRole("button", { name: "Remove notes.txt" }).waitFor();
	check(v, "a file dropped on the page becomes a chip", (await page.locator(".chat-files li").count()) === 2);
	await shot("files");
	await page.getByRole("button", { name: "Remove Pasted text.txt" }).click();

	// 14, 15. The first message: the box slides to the foot; while it works the box's button stops it.
	await box.fill("look at this");
	await page.getByRole("button", { name: "Send message" }).click();
	await page.locator(".chat-row.from-owner").first().waitFor();
	check(v, "the sent message shows with its file", (await page.locator(".chat-sent-files").first().textContent())?.includes("notes.txt") ?? false);
	check(v, "after sending, the box is empty and keeps the keyboard", (await box.inputValue()) === "" && (await box.evaluate((e) => document.activeElement === e)));
	await page.locator(".chat-typing").waitFor();
	const foot = await page.locator(".chat-dock").evaluate((e) => e.getBoundingClientRect().bottom / innerHeight);
	check(v, "with a conversation, the box sits at the foot", foot > 0.9, `${Math.round(foot * 100)}%`);
	check(v, "while it works, the typing line says what it does", (await page.locator(".chat-typing").getAttribute("aria-label"))?.startsWith("Your orchestrator:") ?? false);
	const stop = page.getByRole("button", { name: "Stop its turn" });
	check(v, "while it works, the empty box's button is Stop", await stop.isVisible());
	await shot("working");
	await stop.click();
	await page.locator(".chat-typing").waitFor({ state: "detached" });
	check(v, "Stop ends its turn", true);

	// 27. Every icon-only button has a name, and a finger-sized target on a phone.
	const unnamed = await page.locator(".chat-compose button").evaluateAll((bs) => bs.filter((b) => b.offsetParent && !(b.getAttribute("aria-label") || b.textContent?.trim())).length);
	check(v, "every button in the box has a name", unnamed === 0, `${unnamed} without`);
	if (v.touch) {
		const small = await page.locator(".chat-box button").evaluateAll((bs) => bs.filter((b) => b.offsetParent && b.getBoundingClientRect().height < 44).map((b) => b.getAttribute("aria-label")));
		check(v, "the box's buttons are 44px for a finger", small.length === 0, small.join(", "));
	}
	await box.focus();
	check(v, "the box shows where the keyboard is", (await page.locator(".chat-box").evaluate((e) => getComputedStyle(e).boxShadow)) !== "none");

	// The control plane restarts (a self-update): a message sent meanwhile stays on screen, said so, with Retry; no raw
	// error shows; once it answers again the message goes by itself.
	await page.evaluate(() => (window.dineDemoChatDown = true));
	await box.fill("are you there?");
	await page.getByRole("button", { name: /^Send/ }).click();
	await page.getByText(/^Not sent yet/).waitFor();
	check(v, "a message the machine never got says so, with Retry", await page.getByRole("button", { name: "Retry sending" }).isVisible());
	check(v, "no raw transport error shows", !/closed before reply|Reconnecting:/.test(await page.locator("main.chat").innerText()));
	await page.evaluate(() => (window.dineDemoChatDown = false));
	await page.getByText(/^Not sent yet/).waitFor({ state: "detached", timeout: 30_000 });
	check(v, "once the machine is back the message goes by itself", (await page.locator(".chat-bubble", { hasText: "are you there?" }).count()) === 1);

	// Scrolling: up to read, a button back down counts what arrived meanwhile.
	await page.goto(`${base}/chat?demo=agents`);
	await box.waitFor();
	await page.waitForTimeout(500);
	const pane = page.locator(".chat-scroll");
	const atFoot = await pane.evaluate((e) => e.scrollHeight - e.scrollTop - e.clientHeight < 4);
	check(v, "the chat opens at its latest message", atFoot);
	if (await pane.evaluate((e) => e.scrollHeight > e.clientHeight + 100)) {
		await pane.evaluate((e) => e.scrollTo({ top: 0, behavior: "instant" }));
		const jump = page.locator(".chat-jump");
		await jump.waitFor();
		await shot("scrolled-up");
		await jump.click();
		await page.waitForFunction(() => {
			const e = document.querySelector(".chat-scroll");
			return e.scrollHeight - e.scrollTop - e.clientHeight < 4;
		});
		check(v, "the jump button goes back to the latest message", true);
	} else check(v, "the conversation fits: no jump button", (await page.locator(".chat-jump").count()) === 0);

	await ctx.close();
}
await browser.close();
if (failures.length) {
	console.error(`\n${failures.length} chat fault(s)\n${failures.join("\n")}`);
	process.exit(1);
}
