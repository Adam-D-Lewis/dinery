// A document's images over a slow or broken connection, in the built app's demo (?demo=agents): the HTML document of
// 16 page images (4.8 MB, demo-artifacts.ts) with every reply sent at &net=<n>k and image 5 lost (&imgfail=5) or
// lost once (&imgflaky=5). Each image must show as it arrives with a placeholder until then, never as a broken
// image; one that fails must not take the others with it and must say so; Download .html must wait for the images
// and keep all 16, or say which are missing and keep nothing.
// Then a link whose address dined removed (the audit page's "download the raw report") reads as plain text.
// Usage: node artifact-loading.mjs <base-url> [screenshot-dir]
// CHROMIUM=/path/to/chromium uses that browser instead of Playwright's own.
import { chromium } from "playwright";
import { mkdirSync, readFileSync } from "node:fs";

const [base, shots] = process.argv.slice(2);
if (shots) mkdirSync(shots, { recursive: true });
const failures = [];
const check = (ok, msg) => {
	if (!ok) failures.push(msg);
	console.log(`${ok ? "ok  " : "FAIL"} ${msg}`);
};

const browser = await chromium.launch(process.env.CHROMIUM ? { executablePath: process.env.CHROMIUM } : {});
const PAGES = 16;

/** How the document's images look now: shown, waiting in a placeholder, broken (given an address the browser could not show and not said so), or said to have failed. */
const look = (p) =>
	p.evaluate(() => {
		const imgs = [...document.querySelectorAll(".artifact-body img")];
		return {
			all: imgs.length,
			shown: imgs.filter((i) => i.complete && i.naturalWidth > 0 && !i.classList.contains("is-loading")).length,
			waiting: imgs.filter((i) => i.classList.contains("is-loading")).length,
			boxed: imgs.filter((i) => i.classList.contains("is-loading") && i.getBoundingClientRect().height > 40).length,
			broken: imgs.filter((i) => !i.classList.contains("is-loading") && !i.classList.contains("is-failed") && (!i.complete || i.naturalWidth === 0)).length,
			failed: [...document.querySelectorAll(".artifact-img-failed")].map((b) => b.textContent),
		};
	});

async function open(query) {
	const ctx = await browser.newContext({ viewport: { width: 1280, height: 900 }, acceptDownloads: true });
	const p = await ctx.newPage();
	p.on("pageerror", (e) => check(false, `page error: ${e.message}`));
	await p.goto(`${base}/artifacts/2c3d4e5f60718293?demo=agents${query}`);
	await p.locator(".run-head h1", { hasText: "Signed supplier contract" }).waitFor();
	await p.locator(".artifact-body img").first().waitFor({ state: "attached" });
	return { p, ctx };
}

/** Polls `look` until `done` holds or `ms` pass; returns the last look. */
async function until(p, done, ms) {
	const end = Date.now() + ms;
	let l = await look(p);
	while (!done(l) && Date.now() < end) {
		await p.waitForTimeout(200);
		l = await look(p);
	}
	return l;
}

// A fast connection: all 16 show.
{
	const { p, ctx } = await open("");
	const l = await until(p, (l) => l.shown === PAGES, 10_000);
	check(l.all === PAGES && l.shown === PAGES && l.broken === 0, `fast: all ${PAGES} show (${JSON.stringify(l)})`);
	await ctx.close();
}

// 500 KB/s: about 10 s for all. Each shows as it arrives; the rest wait in a placeholder, none broken.
{
	const { p, ctx } = await open("&net=500k");
	const early = await until(p, (l) => l.shown >= 1, 4_000);
	check(early.shown >= 1 && early.shown < PAGES, `500 KB/s: the first images show before the last has arrived (${JSON.stringify(early)})`);
	check(early.waiting === PAGES - early.shown && early.boxed === early.waiting && early.broken === 0, `500 KB/s: the others wait in a placeholder, none broken (${JSON.stringify(early)})`);
	if (shots) await p.screenshot({ path: `${shots}/loading-500k.png`, fullPage: true });
	// Download .html before they are all here: it waits, then keeps every image.
	const saved = p.waitForEvent("download", { timeout: 30_000 });
	await p.getByRole("button", { name: "Download .html" }).click();
	await p.waitForTimeout(300);
	const label = await p.locator(".run-actions").textContent();
	check(/Waiting for \d+ of 16 images/.test(label), `500 KB/s: Download .html says it waits for the images (${label.trim()})`);
	const file = readFileSync(await (await saved).path(), "utf8");
	const inFile = (file.match(/<img src="data:image\/svg\+xml;base64,/g) ?? []).length;
	check(inFile === PAGES, `500 KB/s: the saved file keeps all ${PAGES} images (${inFile})`);
	const l = await until(p, (l) => l.shown === PAGES, 20_000);
	check(l.shown === PAGES && l.broken === 0, `500 KB/s: all ${PAGES} show in the end (${JSON.stringify(l)})`);
	await ctx.close();
}

// 125 KB/s: about 40 s for all. The first image shows after about 2.4 s, not after the last.
{
	const { p, ctx } = await open("&net=125k");
	const early = await until(p, (l) => l.shown >= 1, 8_000);
	check(early.shown >= 1 && early.waiting === PAGES - early.shown && early.broken === 0, `125 KB/s: the first image shows in seconds, the rest wait in a placeholder (${JSON.stringify(early)})`);
	await ctx.close();
}

// One of the 16 lost for good: the other 15 show, it says it failed, and Download .html says which is missing.
{
	const { p, ctx } = await open("&imgfail=5");
	const l = await until(p, (l) => l.shown === PAGES - 1 && l.failed.length === 1, 15_000);
	check(l.shown === PAGES - 1 && l.broken === 0, `one lost: the other ${PAGES - 1} show (${JSON.stringify(l)})`);
	check(l.failed.length === 1 && l.failed[0].includes("pages/page-05.svg did not load"), `one lost: it says it did not load, with a retry (${JSON.stringify(l.failed)})`);
	check(l.waiting === 0, `one lost: nothing is left waiting (${JSON.stringify(l)})`);
	if (shots) await p.screenshot({ path: `${shots}/one-failed.png`, fullPage: true });
	let downloaded = false;
	p.on("download", () => (downloaded = true));
	await p.getByRole("button", { name: "Download .html" }).click();
	const toast = await p.getByText(/Not downloaded: 1 of 16 images did not load \(pages\/page-05\.svg\)/).first().waitFor({ timeout: 15_000 }).then(
		() => true,
		() => false,
	);
	check(toast && !downloaded, `one lost: Download .html says which image is missing and keeps no file without it (toast ${toast}, downloaded ${downloaded})`);
	await ctx.close();
}

// One lost once: tried again, all 16 show.
{
	const { p, ctx } = await open("&imgflaky=5");
	const l = await until(p, (l) => l.shown === PAGES, 15_000);
	check(l.shown === PAGES && l.failed.length === 0 && l.broken === 0, `one lost once: it is tried again and all ${PAGES} show (${JSON.stringify(l)})`);
	await ctx.close();
}

// A link with its address removed reads as the text around it, a kept one as a link.
{
	const ctx = await browser.newContext({ viewport: { width: 1280, height: 900 } });
	const p = await ctx.newPage();
	await p.goto(`${base}/artifacts/1b2c3d4e5f607182?demo=agents`);
	const gone = p.locator(".artifact-body a", { hasText: "download the raw report" });
	await gone.waitFor();
	const style = (l) => l.evaluate((e) => ({ color: getComputedStyle(e).color, line: getComputedStyle(e).textDecorationLine }));
	const [dead, live, text] = [await style(gone), await style(p.locator(".artifact-body a", { hasText: "the full audit" })), await style(p.locator(".artifact-body p", { hasText: "download the raw report" }))];
	check(dead.color === text.color && dead.line === "none" && live.color !== text.color, `a link without its address reads as plain text (${JSON.stringify({ dead, live, text })})`);
	await ctx.close();
}

await browser.close();
if (failures.length) {
	console.log(`\n${failures.length} failed`);
	process.exit(1);
}
console.log("\nall passed");
