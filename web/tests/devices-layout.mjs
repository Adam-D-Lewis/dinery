// The Devices list's layout check, run in CI: Profile > Devices in the demo (?demo=agents), on a desktop (1440 wide)
// and a phone (375 wide), light and dark. It fails on what layout-faults.mjs finds in the list (clipped, spilling,
// overlapping or touching text and controls, sideways scroll, missing icons, contrast below WCAG AA), and when:
// - the devices are not in order of last use, most recent first, with those never used last;
// - a device does not show its kind's icon (a smartphone for the iPhone app and simulator, a globe for a browser, a terminal
//   for the CLI, a server for a LAN gateway, a monitor for anything else);
// - Sign out does not show the log-out icon, or is not on the row's right beside its text (on a phone: the icon alone,
//   its label and tooltip "Sign out <name>");
// - this device has no "This device" chip by its name, one never used does not say "Never used", or a last use does not say
//   "Last used ... ago" with the exact time on hover (its title) and, on a touch screen, after a long press;
// - a row has more than two lines of detail, or (on a desk) rows differ in height.
// Usage: node devices-layout.mjs <base-url> [out-dir]
// CHROMIUM=/path/to/chromium uses that browser instead of Playwright's own.
import { chromium } from "playwright";
import { faults } from "./layout-faults.mjs";

const [base, out] = process.argv.slice(2);
const launch = process.env.CHROMIUM ? { executablePath: process.env.CHROMIUM } : {};
const variants = [
	{ name: "desktop-light", viewport: { width: 1440, height: 1000 }, scheme: "light" },
	{ name: "desktop-dark", viewport: { width: 1440, height: 1000 }, scheme: "dark" },
	{ name: "phone-light", viewport: { width: 375, height: 1100 }, scheme: "light", touch: true },
	{ name: "phone-dark", viewport: { width: 375, height: 1100 }, scheme: "dark", touch: true },
];
// The demo's devices (src/demo.ts), in the order they must show, and the icon each must have.
const WANT = [
	["iPhone browser", "globe"],
	["iPhone app", "smartphone"],
	["CLI on studio", "square-terminal"],
	["workstation LAN gateway", "server"],
	["Mac browser", "globe"],
	["Linux desktop app", "monitor"],
	["iPhone Simulator (studio)", "smartphone"],
];
const LIST = ".devices-list";

const failures = [];
const browser = await chromium.launch(launch);
for (const v of variants) {
	const ctx = await browser.newContext({ viewport: v.viewport, colorScheme: v.scheme, isMobile: !!v.touch, hasTouch: !!v.touch, serviceWorkers: "block" });
	await ctx.addInitScript((s) => {
		try {
			localStorage.setItem("dine.theme", s);
		} catch {}
	}, v.scheme);
	const page = await ctx.newPage();
	page.on("pageerror", (e) => failures.push(`${v.name}: page error ${e.message}`));
	await page.goto(`${base}/?demo=agents&usage=still`);
	await page.waitForFunction(() => document.querySelector(".main, .content"));
	await page.evaluate(() => dispatchEvent(new CustomEvent("dine:go", { detail: { view: { name: "profile" }, replace: false } })));
	await page.locator(`${LIST} .srow`).first().waitFor();
	await page.locator(LIST).scrollIntoViewIfNeeded();
	await page.mouse.move(1, 1);
	await page.waitForTimeout(400);
	const bad = await page.evaluate(faults, LIST);
	const seen = await page.evaluate((sel) =>
		[...document.querySelectorAll(`${sel} .srow`)].map((r) => ({
			name: r.querySelector(".srow-name")?.textContent ?? "",
			badge: r.querySelector(".srow-title .you")?.textContent ?? null,
			icon: [...(r.querySelector(".srow-mark svg")?.classList ?? [])].find((c) => c.startsWith("lucide-"))?.slice(7) ?? null,
			signOut: [...(r.querySelector(".srow-actions .btn svg")?.classList ?? [])].find((c) => c.startsWith("lucide-"))?.slice(7) ?? null,
			button: (() => {
				const b = r.querySelector(".srow-actions .btn");
				if (!b) return null;
				const br = b.getBoundingClientRect();
				const mr = r.querySelector(".srow-main").getBoundingClientRect();
				return { text: b.textContent.trim(), label: b.getAttribute("aria-label"), title: b.getAttribute("title"), beside: br.left >= mr.right - 1 && br.top < mr.bottom && br.bottom > mr.top };
			})(),
			subs: [...r.querySelectorAll(".row-sub")].map((s) => s.textContent),
			title: r.querySelector("time.row-sub")?.getAttribute("title") ?? null,
			height: Math.round(r.getBoundingClientRect().height),
		})),
	LIST);
	const names = seen.map((r) => r.name);
	if (JSON.stringify(names) !== JSON.stringify(WANT.map(([n]) => n))) bad.push(`devices not in order of last use: ${names.join(", ")}`);
	for (const [n, icon] of WANT) {
		const r = seen.find((x) => x.name === n);
		if (!r) continue;
		if (r.icon !== icon) bad.push(`${n} shows the ${r.icon} icon, not ${icon}`);
		if (r.subs.length > 2) bad.push(`${n} has ${r.subs.length} lines of detail`);
	}
	const first = seen[0];
	if (first && first.badge !== "This device") bad.push(`the device in use is not marked "This device" (${first.badge})`);
	if (first && !first.subs[0]?.startsWith("Last used")) bad.push(`the device in use does not say when it was last used ("${first.subs[0]}")`);
	if (seen.some((r) => r !== first && r.badge !== null)) bad.push("a device not in use is marked as this one");
	if (seen.slice(1).some((r) => r.signOut !== "log-out")) bad.push(`Sign out does not show the log-out icon (${seen.map((r) => r.signOut).join(", ")})`);
	for (const r of seen.slice(1)) {
		const b = r.button;
		if (!b) continue;
		// Sign out stays on the row, at its right, beside the name and details: never under them.
		if (!b.beside) bad.push(`${r.name}: Sign out is not beside the row's text`);
		// A phone: the icon alone, named for the device in its label and tooltip.
		if (v.touch && (b.text !== "" || b.label !== `Sign out ${r.name}` || b.title !== `Sign out ${r.name}`)) bad.push(`${r.name}: on a phone Sign out is not the icon alone named "Sign out ${r.name}" (text "${b.text}", label "${b.label}", title "${b.title}")`);
		if (!v.touch && b.text !== "Sign out") bad.push(`${r.name}: Sign out reads "${b.text}"`);
	}
	const never = seen.find((x) => x.name === "iPhone Simulator (studio)");
	if (never && never.subs[0] !== "Never used") bad.push(`a device never used says "${never.subs[0]}"`);
	const app = seen.find((x) => x.name === "iPhone app");
	if (app && app.subs[0] !== "Last used 3 min ago on workstation, through the relay") bad.push(`the iPhone app's last use reads "${app.subs[0]}"`);
	if (app && !(app.title && /\d/.test(app.title))) bad.push(`the iPhone app's last use has no exact time on hover (${app.title})`);
	// On a desk every row is one height; a phone may wrap a long last use onto a second line.
	// (The last row has no divider under it: 1px less.)
	const heights = seen.map((r) => r.height);
	if (!v.touch && Math.max(...heights) - Math.min(...heights) > 1) bad.push(`rows are of different heights: ${[...new Set(heights)].join(", ")}`);
	if (out) await page.locator(LIST).screenshot({ path: `${out}/devices-${v.name}.png` });
	if (out) await page.screenshot({ path: `${out}/profile-${v.name}.png`, fullPage: true });
	if (v.touch) {
		// A long press shows the exact time in place of the line.
		const when = page.locator(`${LIST} .srow`, { hasText: "iPhone app" }).locator("time");
		await when.dispatchEvent("pointerdown", { pointerType: "touch", isPrimary: true });
		await page.waitForTimeout(700);
		await when.dispatchEvent("pointerup", { pointerType: "touch", isPrimary: true });
		const text = await when.textContent();
		if (text !== `Last used ${app?.title}`) bad.push(`a long press on a last use shows "${text}", not the exact time "${app?.title}"`);
	}
	for (const b of bad) failures.push(`${v.name}: ${b}`);
	console.log(`${bad.length ? "FAIL" : "ok  "} ${v.name}${bad.length ? `\n  ${bad.join("\n  ")}` : ""}`);
	await ctx.close();
}
await browser.close();
if (failures.length) {
	console.error(`\n${failures.length} devices layout fault(s)`);
	process.exit(1);
}
