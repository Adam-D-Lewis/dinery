// A published PDF in the built app's demo (?demo=agents): its page says it is a PDF and offers a Download, and
// nothing of it is shown or opened inside the app (no frame, embed, object or page of it), since a PDF can carry
// scripts (docs/artifacts.md, Safe to open). Download saves the PDF's own bytes as a .pdf file. The Artifacts page
// lists it as a PDF.
// Usage: node artifact-pdf.mjs <base-url>
// CHROMIUM=/path/to/chromium uses that browser instead of Playwright's own.
import { chromium } from "playwright";
import { readFileSync } from "node:fs";

const [base] = process.argv.slice(2);
const failures = [];
const check = (ok, msg) => {
	if (!ok) failures.push(msg);
	console.log(`${ok ? "ok  " : "FAIL"} ${msg}`);
};

const browser = await chromium.launch(process.env.CHROMIUM ? { executablePath: process.env.CHROMIUM } : {});
const ctx = await browser.newContext({ viewport: { width: 1280, height: 900 }, acceptDownloads: true });
const p = await ctx.newPage();
p.on("pageerror", (e) => check(false, `page error: ${e.message}`));
const pdfLoads = [];
p.on("request", (r) => (r.resourceType() === "document" || r.url().startsWith("blob:")) && pdfLoads.push(r.url()));
await p.goto(`${base}/artifacts/3d4e5f6071829304?demo=agents`);
await p.locator(".run-head h1", { hasText: "Invoice summary" }).waitFor();
const facts = await p.locator(".run-facts").textContent();
check(facts.includes("PDF"), `its page says it is a PDF (${facts})`);
check((await p.locator("iframe, embed, object, .artifact-body").count()) === 0, "nothing of it is shown inside the app's page");
const saved = p.waitForEvent("download");
await p.getByRole("button", { name: "Download the PDF" }).click();
const d = await saved;
const bytes = readFileSync(await d.path());
check(d.suggestedFilename().endsWith(".pdf") && bytes.subarray(0, 5).toString() === "%PDF-", `Download saves the PDF itself (${d.suggestedFilename()}, ${bytes.subarray(0, 8)})`);
check(p.url().endsWith("/artifacts/3d4e5f6071829304") && ctx.pages().length === 1, `and opens nothing (${p.url()}, ${ctx.pages().length} pages)`);
check(pdfLoads.length === 1, `no page of it is loaded (${JSON.stringify(pdfLoads)})`);

await p.goto(`${base}/artifacts?demo=agents`);
const row = p.locator(".arts-row", { hasText: "Invoice summary" });
await row.waitFor();
check((await row.locator(".arts-tile.is-pdf").textContent()) === "PDF" && (await row.textContent()).includes("PDF"), "the Artifacts page lists it as a PDF");

await browser.close();
if (failures.length) {
	console.log(`\n${failures.length} failed`);
	process.exit(1);
}
console.log("\nall passed");
