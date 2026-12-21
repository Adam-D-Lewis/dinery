// Mermaid diagrams in Markdown (src/diagrams.ts, src/diagram-draw.ts) in a
// real browser: the app's own Markdown and diagram code, bundled as build.mjs
// does, on a page with the app's Content-Security-Policy. Diagrams that try
// to run script (event handlers and <script> in labels, click callbacks,
// javascript: links, an %%{init}%% or front matter asking for securityLevel
// "loose") run nothing, also with the policy off, and no SVG stays in the
// page: each diagram is an <img> of a data: address. Mermaid loads only for a
// page with a diagram. A diagram that does not parse shows its source and
// why. The downloaded .html keeps the drawings. Saves screenshots of a
// palette flowchart, in the page and in the downloaded file, to look at.
// Usage (from web/, after npm ci): node tests/diagrams.mjs <screenshot-dir>
// with playwright importable, or PLAYWRIGHT=<path to playwright-core's
// index.mjs>; CHROMIUM=<path> to use a browser playwright did not download.
import * as esbuild from "esbuild";
import { createServer } from "node:http";
import { mkdtempSync, mkdirSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { extname, join, resolve } from "node:path";

const { chromium } = await import(process.env.PLAYWRIGHT ?? "playwright");
const [shots = "."] = process.argv.slice(2);
mkdirSync(shots, { recursive: true });
const failures = [];
const check = (ok, msg) => {
	if (!ok) failures.push(msg);
	console.log(`${ok ? "ok  " : "FAIL"} ${msg}`);
};

// The harness: Markdown rendered and its diagrams drawn as the run and artifact pages do.
const out = mkdtempSync(join(tmpdir(), "dine-diagrams-"));
await esbuild.build({
	stdin: {
		contents: `
			import { h, render } from "preact";
			import { renderMarkdown } from "./markdown";
			import { useDiagrams } from "./diagram-draw";
			import { runDocument } from "./run-document";
			import "./styles.css";
			import "./run-page.css";
			function Doc({ text }) {
				const html = useDiagrams(renderMarkdown(text));
				window.__html = html;
				return h("article", { class: "run-answer", style: "max-width: 72ch; margin: 24px auto", dangerouslySetInnerHTML: { __html: html } });
			}
			window.show = (text) => render(h(Doc, { text }), document.getElementById("app"));
			window.download = () => runDocument({ title: "Diagrams", facts: [["Kind", "Markdown"]], body: window.__html });
		`,
		resolveDir: resolve("src"),
		loader: "tsx",
	},
	bundle: true,
	format: "esm",
	splitting: true,
	outdir: out,
	entryNames: "assets/harness-[hash]",
	chunkNames: "assets/chunk-[hash]",
	assetNames: "assets/[name]-[hash]",
	loader: { ".woff2": "file", ".woff": "file" },
	jsx: "automatic",
	jsxImportSource: "preact",
	metafile: true,
	logLevel: "error",
});
const files = readdirSync(join(out, "assets"));
const js = files.find((f) => /^harness-.*\.js$/.test(f));
const css = files.find((f) => /^harness-.*\.css$/.test(f));
const csp = readFileSync("public/index.html", "utf8").match(/http-equiv="Content-Security-Policy" content="([^"]+)"/)[1];
const page = (policy) => `<!doctype html><html lang="en"><head><meta charset="utf-8">${policy ? `<meta http-equiv="Content-Security-Policy" content="${policy}">` : ""}<link rel="stylesheet" href="/assets/${css}"></head><body><div id="app"></div><script type="module" src="/assets/${js}"></script></body></html>`;
writeFileSync(join(out, "index.html"), page(csp));
writeFileSync(join(out, "open.html"), page(null));
const types = { ".js": "text/javascript", ".css": "text/css", ".woff2": "font/woff2", ".woff": "font/woff", ".html": "text/html; charset=utf-8" };
const server = createServer((req, res) => {
	const path = new URL(req.url, "http://x").pathname;
	try {
		const body = readFileSync(join(out, path === "/" ? "index.html" : path));
		res.writeHead(200, { "content-type": types[extname(path)] ?? "text/html; charset=utf-8" });
		res.end(body);
	} catch {
		res.writeHead(404).end();
	}
});
await new Promise((r) => server.listen(0, "127.0.0.1", r));
const base = `http://127.0.0.1:${server.address().port}`;

const PALETTE = `## How a request travels

\`\`\`mermaid
---
config:
  look: classic
  theme: dark
---
flowchart LR
  client{{"<b>Client</b><br/>same token as before"}}
  proxy["<b>Proxy</b><br/>example.com/channels<br/>checks the token"]
  subgraph checks["checks"]
    chan["<b>Channel check</b><br/>per channel"]
    good["<b>Groups</b><br/>own data"]
  end
  new["<b>New service</b><br/>channel-a<br/>channel-b"]
  store[("<b>Bucket</b><br/>remote store")]
  old[("<b>Old service</b><br/>legacy-a")]
  no["anything else<br/><b>refused</b>"]
  client --> proxy
  proxy --> chan --> good
  proxy -- "new channels" --> new --> store
  proxy -. "old channels<br/>until removed" .-> old
  proxy -.-> no
  classDef box fill:#E0E7FF,stroke:#4338CA,color:#312E81
  classDef ext fill:#FEF3C7,stroke:#B45309,color:#78350F,stroke-dasharray:6 4
  classDef chan fill:#EDE9FE,stroke:#7C3AED,color:#4C1D95
  classDef good fill:#ECFDF5,stroke:#059669,color:#064E3B
  classDef store fill:#E0F2FE,stroke:#0369A1,color:#0C4A6E
  classDef old fill:#F3F4F6,stroke:#6B7280,color:#374151,stroke-dasharray:6 4
  classDef refused fill:#FEE2E2,stroke:#B91C1C,color:#7F1D1D
  class client ext
  class proxy,new box
  class chan chan
  class good good
  class store store
  class old old
  class no refused
\`\`\`
`;

const HOSTILE = `Diagrams that try to run script.

\`\`\`mermaid
%%{init: {"securityLevel": "loose", "secure": []}}%%
flowchart LR
  a["<img src=x onerror=window.__pwned='onerror'>"] --> b["<script>window.__pwned='script'</script>"]
  b --> c["<a href='javascript:window.__pwned=1'>link</a>"]
  c --> d["<iframe srcdoc='<script>parent.__pwned=1</script>'></iframe>"]
  click a callback "hit"
  click b call hit()
  click c "javascript:window.__pwned='href'"
\`\`\`

\`\`\`mermaid
---
config:
  securityLevel: loose
---
flowchart TB
  x["<img src=x onerror=window.__pwned='frontmatter'>"]
  click x callback
\`\`\`

\`\`\`mermaid
sequenceDiagram
  Alice->>Bob: <img src=x onerror=window.__pwned='sequence'>
  link Alice: Home @ javascript:window.__pwned='seqlink'
\`\`\`

\`\`\`mermaid
flowchart LR
  a -->
\`\`\`
`;

const browser = await chromium.launch(process.env.CHROMIUM ? { executablePath: process.env.CHROMIUM } : {});

async function open(path, scheme = "light") {
	const ctx = await browser.newContext({ viewport: { width: 1280, height: 900 }, colorScheme: scheme });
	const p = await ctx.newPage();
	const scripts = [];
	p.on("request", (r) => r.resourceType() === "script" && scripts.push(r.url()));
	const missing = [];
	p.on("response", (r) => r.status() >= 400 && missing.push(`${r.status()} ${r.url()}`));
	p.on("pageerror", (e) => check(false, `page error: ${e.message}`));
	p.on("dialog", (d) => (check(false, `a dialog opened: ${d.message()}`), d.dismiss()));
	await p.goto(`${base}${path}`);
	await p.waitForFunction(() => typeof window.show === "function");
	// Anything that sets __pwned, a callback mermaid might bind, and every policy violation
	// by an element of the page, are recorded. (Chromium also reports a handler it meets
	// while DOMPurify parses a label in an inert document, where nothing can run; that
	// report's target is the document, not an element, so it is not counted.)
	await p.evaluate(() => {
		window.hit = () => (window.__pwned = "callback");
		window.callback = window.hit;
		window.__violations = [];
		document.addEventListener("securitypolicyviolation", (e) => e.target instanceof Element && window.__violations.push(`${e.violatedDirective} on ${e.target.outerHTML.slice(0, 160)}`));
	});
	return { p, scripts, missing };
}

/** Shows `text`, waits until every diagram is drawn or failed, and reports what the page holds. */
async function show(p, text, diagrams) {
	await p.evaluate((t) => window.show(t), text);
	await p.waitForFunction((n) => document.querySelectorAll("article .diagram img, article .diagram-failed").length === n, diagrams, { timeout: 60_000 });
	await p.waitForFunction(() => [...document.querySelectorAll("article .diagram img")].every((i) => i.complete));
	await p.waitForTimeout(500);
	return p.evaluate(() => ({
		temp: [...document.querySelectorAll('[id^="ddine-diagram"], [id^="dine-diagram"], iframe, svg')].map((e) => `${e.parentElement?.tagName}>${e.outerHTML.slice(0, 120)}`),
		imgs: [...document.querySelectorAll("article .diagram img")].map((i) => ({ data: i.src.startsWith("data:image/svg+xml;base64,"), w: i.naturalWidth, svg: atob(i.src.split(",")[1]) })),
		failed: [...document.querySelectorAll("article .diagram-failed")].map((f) => ({ code: f.querySelector("pre code")?.textContent ?? "", why: f.querySelector(".diagram-error")?.textContent ?? "" })),
		pwned: window.__pwned ?? null,
		violations: window.__violations,
	}));
}

for (const [path, label] of [
	["/", "with the app's policy"],
	["/open.html", "with no policy at all"],
]) {
	const { p, scripts } = await open(path);
	await p.evaluate(() => window.show("# No diagrams\n\nJust text and `code`."));
	await p.waitForTimeout(1000);
	const before = scripts.length;
	const r = await show(p, HOSTILE, 4);
	check(scripts.length > before && before > 0, `${label}: mermaid is fetched only once a page has a diagram (${before} scripts before, ${scripts.length} after)`);
	check(r.pwned === null, `${label}: no script in a diagram ran (__pwned ${r.pwned})`);
	check(!r.violations.some((v) => /^script-src/.test(v)), `${label}: nothing even tried to run script (${JSON.stringify(r.violations)})`);
	check(r.temp.length === 0, `${label}: no SVG and none of mermaid's working nodes are left in the page ${JSON.stringify(r.temp)}`);
	check(r.imgs.length === 3 && r.imgs.every((i) => i.data && i.w > 0), `${label}: the three drawable diagrams show as data: SVG images (${JSON.stringify(r.imgs.map((i) => [i.data, i.w]))})`);
	const live = r.imgs.flatMap((i) => [...i.svg.matchAll(/<[^>]*(\son\w+\s*=|<script|javascript:|<iframe)[^>]*>/gi)].map((m) => m[0].slice(0, 120)));
	check(!live.length, `${label}: no element in the drawn SVGs has a handler, is a script or frame, or links to javascript: (${JSON.stringify(live)})`);
	check(r.failed.length === 1 && r.failed[0].code === "flowchart LR\n  a -->\n" && /^This diagram could not be drawn: \S/.test(r.failed[0].why), `${label}: the diagram that does not parse shows its source and why (${JSON.stringify(r.failed)})`);
	await p.context().close();
}

// Diagrams that try to fetch from another server while they are laid out in the page: an image or a CSS url() in a
// label, and an %%{init}%% asking for CSS, fonts or theme variables of its own, or a wider sanitiser.
const TRACKING = `\`\`\`mermaid
%%{init: {"themeCSS": ".label{background-image:url(https://tracker.example/css.png)}", "fontFamily": "x;background:url(https://tracker.example/font.png)", "themeVariables": {"primaryColor": "url(https://tracker.example/var.png)"}, "dompurifyConfig": {}, "secure": []}}%%
flowchart LR
  a["<img src='https://tracker.example/img.png'>"] --> b["<span style='background:url(https://tracker.example/style.png)'>x</span>"]
  b --> c["<b>bold stays</b>"]
\`\`\`
`;
{
	const { p } = await open("/open.html");
	const far = [];
	p.on("request", (r) => new URL(r.url()).hostname === "tracker.example" && far.push(r.url()));
	const r = await show(p, TRACKING, 1);
	check(far.length === 0, `a diagram fetches nothing from another server while it is laid out (${JSON.stringify(far)})`);
	check(r.imgs.length === 1 && r.imgs[0].svg.includes("bold stays"), "a diagram that tried is still drawn, with its labels");
	await p.context().close();
}

for (const scheme of ["light", "dark"]) {
	const { p, missing } = await open("/", scheme);
	const r = await show(p, PALETTE, 1);
	check(r.imgs.length === 1 && r.imgs[0].w > 0, `${scheme}: the palette flowchart is drawn`);
	const svg = r.imgs[0]?.svg ?? "";
	check(/@font-face\{font-family:"Fira Sans";font-weight:400;src:url\(data:font\/woff2;base64,/.test(svg) && /font-weight:600;src:url\(data:font\/woff2/.test(svg), `${scheme}: the drawing carries Fira Sans 400 and 600`);
	check(svg.includes("#7F1D1D") && svg.includes("stroke-dasharray") && !/theme: dark|look: classic/.test(svg), `${scheme}: the palette classes apply and the front matter does not`);
	check(!missing.length, `${scheme}: every file the page asked for was there ${JSON.stringify(missing)}`);
	// The drawing opened as a document of its own, as the image sees it: its fonts load and every label fits its box.
	const svgFile = join(out, `palette-${scheme}.svg`);
	writeFileSync(svgFile, Buffer.from(svg, "latin1"));
	const s = await browser.newPage();
	await s.goto(`file://${svgFile}`);
	const inImage = await s.evaluate(async () => {
		await document.fonts.ready;
		const fonts = [...document.fonts].map((f) => `${f.weight} ${f.status}`);
		const clipped = [...document.querySelectorAll("foreignObject")]
			.map((f) => ({ f, d: f.firstElementChild }))
			.filter(({ f, d }) => d && d.textContent.trim() && (d.scrollWidth > f.width.baseVal.value + 1 || d.scrollHeight > f.height.baseVal.value + 1))
			.map(({ f, d }) => `${d.textContent} (${d.scrollWidth}x${d.scrollHeight} in ${f.width.baseVal.value}x${f.height.baseVal.value})`);
		return { fonts, clipped };
	});
	await s.close();
	check(inImage.fonts.join() === "400 loaded,600 loaded", `${scheme}: the drawing's own Fira Sans loads inside it (${inImage.fonts})`);
	check(!inImage.clipped.length, `${scheme}: every label fits its box ${JSON.stringify(inImage.clipped)}`);
	const panel = await p.locator("article .diagram").evaluate((e) => getComputedStyle(e).backgroundColor);
	check(panel === "rgb(245, 243, 255)", `${scheme}: the diagram sits on the #F5F3FF panel (${panel})`);
	// A wide drawing is scaled down to the panel, never cut off; a click shows it at full size, and another fits it again.
	const fit = () => p.locator("article .diagram").evaluate((f) => { const i = f.querySelector("img"); const cs = getComputedStyle(f); return { shown: i.getBoundingClientRect().width, natural: i.naturalWidth, room: f.clientWidth - parseFloat(cs.paddingLeft) - parseFloat(cs.paddingRight), scrolls: f.scrollWidth > f.clientWidth + 1 }; });
	await p.setViewportSize({ width: 700, height: 900 });
	const narrow = await fit();
	check(narrow.natural > narrow.room && Math.abs(narrow.shown - narrow.room) <= 1 && !narrow.scrolls, `${scheme}: a drawing wider than its panel is scaled to fit it (${JSON.stringify(narrow)})`);
	await p.locator("article .diagram img").click();
	const full = await fit();
	check(Math.abs(full.shown - full.natural) <= 1 && full.scrolls, `${scheme}: a click shows it at its full size (${JSON.stringify(full)})`);
	await p.locator("article .diagram img").click();
	check(Math.abs((await fit()).shown - narrow.room) <= 1, `${scheme}: another click fits it again`);
	await p.setViewportSize({ width: 1280, height: 900 });
	await p.locator("article .diagram").screenshot({ path: `${shots}/diagram-${scheme}.png` });
	if (scheme === "light") {
		const small = await show(p, "```mermaid\nflowchart LR\n  a --> b\n```\n", 1);
		const shownSmall = await p.locator("article .diagram img").evaluate((i) => i.getBoundingClientRect().width);
		check(Math.abs(shownSmall - small.imgs[0].w) <= 1, `a small drawing is never made larger than it is (${shownSmall} for ${small.imgs[0].w})`);
		await show(p, PALETTE, 1);
		const file = await p.evaluate(() => window.download());
		check(/<figure class="diagram"><img src="data:image\/svg\+xml;base64,/.test(file) && !/<svg/.test(file) && !/<script/i.test(file), "the downloaded .html keeps the drawing as a data: image and has no script");
		const d = await browser.newPage({ viewport: { width: 1280, height: 900 } });
		const path = join(out, "downloaded.html");
		writeFileSync(path, file);
		await d.goto(`file://${path}`);
		const w = await d.locator(".diagram img").evaluate((i) => (i.complete ? i.naturalWidth : 0));
		check(w > 0, `the downloaded file shows the drawing under its own policy (width ${w})`);
		await d.locator(".diagram").screenshot({ path: `${shots}/diagram-downloaded.png` });
		await d.close();
	}
	await p.context().close();
}

await browser.close();
server.close();
if (failures.length) {
	console.log(`\n${failures.length} failed`);
	process.exit(1);
}
console.log("\nall passed");
