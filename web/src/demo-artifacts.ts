// Published documents in the demo: the first machine keeps a Markdown
// report, an HTML page (already sanitised, as a machine sends it) and an
// HTML document of 16 page images, 4.8 MB in all, and a PDF.
//
// The connection to it can be slowed and broken, as a relay can: &net=<n>k
// sends every reply at n KB/s, one after another as over one link; &imgfail=<i>
// fails every read of image i (1 to 16); &imgflaky=<i> fails its first.

import type { Artifact, Request, Response } from "./types";

const REPORT = `# Billing migration report

The billing tables moved to the new schema on **staging**.

## What changed

| Table | Rows | Time |
|---|---:|---:|
| invoices | 1,204 | 4.1 s |
| payments | 3,877 | 9.8 s |

- Foreign keys checked: 0 orphans.
- Rollback script: \`migrations/0042_down.sql\`.

\`\`\`sql
ALTER TABLE invoices ADD COLUMN currency text NOT NULL DEFAULT 'GBP';
\`\`\`

> Production is not touched until you approve.
`;

const PAGE = `<h1>Weekly dependency audit</h1><p style="text-align:center">3 packages need an update.</p><table><thead><tr><th>Package</th><th>From</th><th>To</th></tr></thead><tbody><tr><td>left-pad</td><td>1.2.0</td><td>1.3.0</td></tr><tr><td>tiny-glob</td><td>0.2.8</td><td>0.2.9</td></tr></tbody></table><p>See <a href="https://example.com/audit" target="_blank" rel="noopener noreferrer">the full audit</a>, or <a target="_blank" rel="noopener noreferrer">download the raw report</a>.</p>`;

/** The scanned document's pages: SVGs of about 300 KB each (a page and its number, then padding). */
const PAGES = 16;
const PAGE_BYTES = 300_000;
const pagePath = (i: number) => `pages/page-${String(i).padStart(2, "0")}.svg`;
function pageSvg(i: number): string {
	const head = `<svg xmlns="http://www.w3.org/2000/svg" width="420" height="300" viewBox="0 0 420 300"><rect width="420" height="300" fill="hsl(${(i * 47) % 360} 60% 88%)"/><text x="210" y="165" font-family="sans-serif" font-size="40" text-anchor="middle" fill="#312E81">Page ${i}</text>`;
	return `${head}<!--${"x".repeat(PAGE_BYTES - head.length - 13)}--></svg>`;
}
const SCAN = `<h1>Signed supplier contract</h1><p>The scan, one image per page.</p>${Array.from({ length: PAGES }, (_, k) => `<p><img src="https://dine-file.invalid/${pagePath(k + 1)}" alt="Page ${k + 1}"></p>`).join("")}`;

/** A one-page PDF that says hello. */
const PDF = "%PDF-1.4\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] >> endobj\ntrailer << /Root 1 0 R >>\n%%EOF\n";

let kept: { a: Artifact; body: string }[] | null = null;

function seed(): { a: Artifact; body: string }[] {
	const now = Date.now();
	const doc = (id: string, title: string, format: Artifact["format"], body: string, ago: number): { a: Artifact; body: string } => ({
		a: { id, title, format, size: body.length, created_ms: now - ago * 60_000, workspace: "a1b2c3d4", agent: "a1b2c3d4:0", agent_title: "Migrate the billing tables", owner: null },
		body,
	});
	const scan = doc("2c3d4e5f60718293", "Signed supplier contract", "html", SCAN, 30);
	scan.a.files = Array.from({ length: PAGES }, (_, k) => ({ path: pagePath(k + 1), size: PAGE_BYTES, media: "image/svg+xml" }));
	const pdf = doc("3d4e5f6071829304", "Invoice summary", "pdf", PDF, 50);
	pdf.a.media = "application/pdf";
	return [doc("0a1b2c3d4e5f6071", "Billing migration report", "markdown", REPORT, 8), doc("1b2c3d4e5f607182", "Weekly dependency audit", "html", PAGE, 95), scan, pdf];
}

// Read when the app loads, before it moves to another address.
const PARAMS = typeof location === "undefined" ? new URLSearchParams() : new URLSearchParams(location.search);
const param = (name: string) => PARAMS.get(name);
/** When the simulated link is free to send the next reply (&net). */
let linkFree = 0;
const flaked = new Set<number>();

/** `reply`, carrying `bytes`, as the simulated connection delivers it: after the replies before it, at &net's rate. */
function overLink(reply: Response, bytes: number): Response | Promise<Response> {
	const rate = /^(\d+)k$/.exec(param("net") ?? "");
	if (!rate) return reply;
	const now = Date.now();
	linkFree = Math.max(now, linkFree) + (bytes / (Number(rate[1]) * 1000)) * 1000;
	return new Promise((r) => setTimeout(() => r(reply), linkFree - now));
}

/** Whether this read of image `i` (1 to 16) is one the connection loses (&imgfail, &imgflaky). */
function lost(i: number): boolean {
	if (param("imgfail") === String(i)) return true;
	if (param("imgflaky") === String(i) && !flaked.has(i)) return flaked.add(i), true;
	return false;
}

/** The reply to an artifact request on `machine` (the first one keeps them), or null for other requests. */
export function demoArtifacts(req: Request, first: boolean): Response | Promise<Response> | null {
	if (req.op !== "artifact_list" && req.op !== "artifact_get" && req.op !== "artifact_read" && req.op !== "artifact_delete") return null;
	if (!first) return req.op === "artifact_list" ? { result: "artifacts", artifacts: [] } : { result: "error", message: "no such document" };
	kept ??= seed();
	if (req.op === "artifact_list") return { result: "artifacts", artifacts: kept.map((k) => k.a) };
	const k = kept.find((x) => x.a.id === req.id);
	if (!k) return { result: "error", message: "no such document" };
	if (req.op === "artifact_delete") {
		kept = kept.filter((x) => x !== k);
		return { result: "ok" };
	}
	if (req.op === "artifact_read") {
		const page = req.path === undefined ? -1 : Array.from({ length: PAGES }, (_, i) => pagePath(i + 1)).indexOf(req.path) + 1;
		if (req.path !== undefined && (k !== kept.find((x) => x.a.id === "2c3d4e5f60718293") || page < 1)) return { result: "error", message: `no file ${req.path} in this document` };
		if (page > 0 && lost(page)) return overLink({ result: "error", message: "the relay closed the connection" }, 1000);
		const bytes = new TextEncoder().encode(page > 0 ? pageSvg(page) : k.body);
		const piece = bytes.subarray(req.offset, req.offset + (2 << 20));
		return overLink({ result: "artifact_bytes", data: btoa(Array.from(piece, (b) => String.fromCharCode(b)).join("")), size: bytes.length, version: "demo" }, piece.length);
	}
	return { result: "artifact", artifact: k.a, body: k.body };
}
