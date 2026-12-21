// The model pickers (docs/design/models.md) on the demo data (?demo=agents), on a phone and a desktop, light and dark:
// New agent's Model field and an agent header's model switch. Checks that the list opens inside the screen, every
// option's provider mark and name start at one x, a model that cannot be used yet says why, choosing a Fireworks model
// picks Pi and says the credential it uses, the header switch fits its line, and no page scrolls sideways. Saves a
// screenshot of each state next to New agent as it was, for review.
// Usage: node model-picker.mjs <base-url> <out-dir>
// CHROMIUM=/path/to/chromium uses that browser instead of Playwright's own.
import { chromium } from "playwright";

const [base, out] = process.argv.slice(2);
const variants = [
	{ name: "phone-light", viewport: { width: 390, height: 844 }, theme: "light", phone: true },
	{ name: "phone-dark", viewport: { width: 390, height: 844 }, theme: "dark", phone: true },
	{ name: "desktop-light", viewport: { width: 1280, height: 860 }, theme: "light" },
	{ name: "desktop-dark", viewport: { width: 1280, height: 860 }, theme: "dark" },
];
const failures = [];
const check = (v, ok, msg) => {
	if (!ok) failures.push(`${v.name}: ${msg}`);
	console.log(`${ok ? "ok  " : "FAIL"} ${v.name} ${msg}`);
};

/** The open list's problems, as sentences: outside the screen, marks or names off their column, sideways scroll. */
function listProblems() {
	const bad = [];
	const pop = document.querySelector(".cbx-pop, .cbx-sheet");
	if (!pop) return ["the list did not open"];
	const r = pop.getBoundingClientRect();
	if (r.left < -1 || r.right > innerWidth + 1 || r.top < -1 || r.bottom > innerHeight + 1) bad.push(`the list sits outside the screen (${Math.round(r.left)},${Math.round(r.top)} to ${Math.round(r.right)},${Math.round(r.bottom)})`);
	const xs = (sel) => [...pop.querySelectorAll(sel)].map((e) => Math.round(e.getBoundingClientRect().left)).filter((x, i, a) => a.indexOf(x) === i);
	const marks = xs(".cbx-opt .cbx-lead");
	if (marks.length !== 1) bad.push(`provider marks start at ${marks.length} different x: ${marks.join(", ")}`);
	const names = xs(".cbx-opt .cbx-name");
	if (names.length !== 1) bad.push(`model names start at ${names.length} different x: ${names.join(", ")}`);
	if (document.documentElement.scrollWidth > innerWidth + 1) bad.push("the page scrolls sideways");
	return bad;
}

/** Types `text` into the open list's search field (a phone's sheet keeps it unfocused until tapped). */
async function search(p, text) {
	const field = p.locator(".cbx-pop input, .cbx-sheet input").first();
	await field.click();
	await field.fill(text);
	await p.waitForTimeout(250);
}

const browser = await chromium.launch(process.env.CHROMIUM ? { executablePath: process.env.CHROMIUM } : {});
for (const v of variants) {
	const ctx = await browser.newContext({ viewport: v.viewport, isMobile: !!v.phone, hasTouch: !!v.phone });
	await ctx.addInitScript((t) => localStorage.setItem("dine.theme", t), v.theme);
	const p = await ctx.newPage();
	p.on("pageerror", (e) => check(v, false, `page error: ${e.message}`));
	const go = (view) => p.evaluate((x) => dispatchEvent(new CustomEvent("dine:go", { detail: { view: x, replace: false } })), view);
	await p.goto(`${base}/?demo=agents`);
	await p.waitForLoadState("networkidle");

	// New agent, settings open, Model closed: the form as it was, with one more row.
	await go({ name: "new" });
	await p.locator(".na-settings-toggle").click();
	await p.waitForTimeout(400);
	await p.screenshot({ path: `${out}/${v.name}-new-agent.png`, fullPage: true });
	const row = p.locator('.disclosure[data-section="model"]');
	check(v, (await row.count()) === 1, "New agent has a Model row");
	if (!(await row.evaluate((e) => e.classList.contains("open")))) await row.locator("button").first().click();
	await p.waitForTimeout(300);
	await p.screenshot({ path: `${out}/${v.name}-new-agent-model.png`, fullPage: true });

	// The list, searched for the ultrafast router.
	await p.locator("#na-model").click();
	await p.waitForTimeout(400);
	for (const b of await p.evaluate(listProblems)) check(v, false, `New agent's list: ${b}`);
	await p.screenshot({ path: `${out}/${v.name}-model-list.png` });
	const missing = p.locator(".cbx-opt", { hasText: "GPT-5 Mini" });
	check(v, (await missing.getAttribute("aria-disabled")) === "true" && /No OPENAI_API_KEY credential/.test(await missing.innerText()), "a model with no credential is listed, disabled, saying why");
	await search(p, "ultra");
	await p.screenshot({ path: `${out}/${v.name}-model-search.png` });
	await p.locator(".cbx-opt", { hasText: "Ultra-fast" }).click();
	await p.waitForTimeout(300);
	const needs = (await p.locator(".mp-needs").innerText()).trim();
	check(v, needs === "Uses credential fireworks.", `the chosen model says what it uses ("${needs}")`);
	const summary = (await p.locator(".start-summary").innerText()).trim();
	check(v, summary.startsWith("Pi"), `choosing a Fireworks model picks Pi ("${summary.slice(0, 40)}")`);
	await p.screenshot({ path: `${out}/${v.name}-new-agent-chosen.png`, fullPage: true });

	// An agent's page: the model switch in its header, and its list.
	await go({ name: "agent", machine: "m-workstation", agent: "a1b2c3d4:0" });
	await p.waitForTimeout(800);
	const sw = p.locator(".mp-switch");
	if ((await sw.count()) === 1) {
		// Its item sits on the line as the others do (same top and bottom), inside the line, and nothing scrolls sideways.
		const fits = await sw.evaluate((e) => {
			const item = e.closest(".term-sub-item")?.getBoundingClientRect();
			const head = e.closest(".term-sub")?.getBoundingClientRect();
			const other = e.closest(".term-sub")?.querySelector(".term-sub-item:not(.term-model)")?.getBoundingClientRect();
			if (!item || !head || !other) return false;
			return item.width > 0 && item.right <= head.right + 1 && Math.abs(item.top - other.top) <= 1 && Math.abs(item.bottom - other.bottom) <= 1 && document.documentElement.scrollWidth <= innerWidth + 1;
		});
		check(v, fits, "the header's model switch fits its line");
		await p.screenshot({ path: `${out}/${v.name}-agent-header.png` });
		await sw.click();
		await p.waitForTimeout(400);
		for (const b of await p.evaluate(listProblems)) check(v, false, `the header's list: ${b}`);
		await p.screenshot({ path: `${out}/${v.name}-agent-switch-list.png` });
		await search(p, "ultra");
		const fw = p.locator(".cbx-opt", { hasText: "Ultra-fast" });
		check(v, /Runs in Pi/.test(await fw.innerText()), "for a Claude Code agent, a Fireworks model says Pi runs it");
		await p.keyboard.press("Escape");
		await p.waitForTimeout(300);
		await sw.click();
		await p.waitForTimeout(300);
		await search(p, "sonnet");
		const sonnet = p.locator(".cbx-opt:not([aria-disabled])", { hasText: "Claude Sonnet 5.5" });
		if ((await sonnet.count()) !== 1) console.log(await p.evaluate(() => [...document.querySelectorAll(".cbx-opt")].map((o) => `${o.id} ${o.getAttribute("aria-disabled")} ${o.innerText.replace(/\n/g, " | ")}`).join("\n")));
		await sonnet.click();
		await p.waitForTimeout(400);
		check(v, (await p.locator(".mp-dialog").count()) === 1, "choosing a model asks first, saying the agent restarts");
		await p.screenshot({ path: `${out}/${v.name}-agent-switch-dialog.png` });
		await p.locator(".mp-dialog .btn-primary").click();
		await p.waitForTimeout(600);
		check(v, (await sw.locator(".mark-anthropic").count()) === 1 && (v.phone || /Sonnet/.test(await sw.innerText())), "after Move the header shows the new model (its mark, and its name where the line has room)");
	} else check(v, false, "the agent's header has a model switch");
	// Settings > Providers: the hand-made provider listed as it is; one added from the form joins the list.
	await p.evaluate(() => dispatchEvent(new CustomEvent("dine:go", { detail: { view: { name: "config", section: "providers" }, replace: false } })));
	await p.waitForTimeout(600);
	check(v, /from Pi models\.json/.test(await p.locator(".content").innerText()), "the hand-made provider is listed, saying where it comes from");
	await p.screenshot({ path: `${out}/${v.name}-providers.png`, fullPage: true });
	await p.getByRole("button", { name: "Add provider" }).click();
	await p.locator("#prov-id").fill("lab");
	await p.locator("#prov-url").fill("https://llm.lan.example.com/v1");
	await p.getByRole("button", { name: "Fetch from its /models" }).click();
	await p.waitForTimeout(300);
	check(v, /gpu-big/.test(await p.locator("#prov-models").inputValue()), "Fetch fills in the provider's models");
	await p.screenshot({ path: `${out}/${v.name}-provider-form.png`, fullPage: true });
	await p.locator(".panel .btn-primary", { hasText: "Save" }).click();
	await p.waitForTimeout(500);
	check(v, (await p.locator(".srow", { hasText: "lab" }).count()) >= 1, "a saved provider joins the list");
	if (await p.evaluate(() => document.documentElement.scrollWidth > innerWidth + 1)) check(v, false, "Providers scrolls sideways");
	await ctx.close();
}
await browser.close();
if (failures.length) {
	console.log(`\n${failures.length} failed:\n${failures.join("\n")}`);
	process.exit(1);
}
