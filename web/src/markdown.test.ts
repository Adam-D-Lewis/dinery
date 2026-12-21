import { test } from "node:test";
import assert from "node:assert/strict";
import { previewText, renderMarkdown } from "./markdown.ts";

test("an agent's raw HTML is shown as text, never run", () => {
	const html = renderMarkdown('<script>alert(1)</script>\n\n<img src=x onerror="alert(2)">\n\nHi <b onclick="x()">there</b>');
	assert.doesNotMatch(html, /<script/i);
	assert.doesNotMatch(html, /<img/i);
	assert.doesNotMatch(html, /<b[\s>]/i);
	assert.match(html, /&lt;script&gt;alert\(1\)&lt;\/script&gt;/);
});

test("script links are not links; others open in a new tab without a handle on this page", () => {
	const html = renderMarkdown("[a](javascript:alert(1)) [b](vbscript:x) [c](data:text/html,<script>x</script>) [d](https://example.com/x) and https://example.org");
	assert.doesNotMatch(html, /href="(javascript|vbscript|data):/i);
	assert.match(html, /<a href="https:\/\/example\.com\/x" target="_blank" rel="noopener noreferrer">d<\/a>/);
	assert.match(html, /<a href="https:\/\/example\.org" target="_blank" rel="noopener noreferrer">/);
});

test("headings, lists, tables and code blocks render as their elements", () => {
	const html = renderMarkdown("## Tests\n\n- one\n- two\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n```rust\nfn main() {}\n```");
	assert.match(html, /<h2>Tests<\/h2>/);
	assert.match(html, /<ul>\s*<li>one<\/li>/);
	assert.match(html, /<table>[\s\S]*<td>1<\/td>/);
	assert.match(html, /<pre><code class="language-rust">fn main\(\) \{\}/);
});

test("a preview is the first lines as plain text, without Markdown marks", () => {
	assert.equal(previewText("## Tests\n\nAll **12** passed, see [the log](https://example.com).\n\n- one\n- two"), "Tests · All 12 passed, see the log.");
	assert.equal(previewText("```\ncode only\n```"), "code only");
	assert.equal(previewText("word ".repeat(100)).length <= 160, true);
	assert.equal(previewText("   "), "");
});

test("a bare agent's bare addresses stay text, while a link it wrote out is still checked and opened apart", () => {
	const html = renderMarkdown("see https://example.org and [d](https://example.com/x)", { untrusted: true });
	assert.ok(!html.includes('href="https://example.org"'));
	assert.ok(html.includes("https://example.org"));
	assert.ok(html.includes('href="https://example.com/x" target="_blank" rel="noopener noreferrer"'));
	assert.ok(renderMarkdown("see https://example.org").includes('href="https://example.org"'));
});

test("an SVG image may be inline, as an image only; a data: address is never a link", () => {
	const svg = "data:image/svg+xml;base64,PHN2Zz48c2NyaXB0PmFsZXJ0KDEpPC9zY3JpcHQ+PC9zdmc+";
	const html = renderMarkdown(`![flow](${svg}) [open](${svg}) [png](data:image/png;base64,AAAA)`);
	assert.ok(html.includes(`<img src="${svg}" alt="flow">`), html);
	assert.doesNotMatch(html, /href="data:/i);
	assert.match(html, /<a target="_blank" rel="noopener noreferrer">open<\/a>/);
});

test("a document's own images point where the app keeps them, and no other relative image loads", () => {
	const files = new Map([
		["img/flow.svg", "data:image/svg+xml;base64,PHN2Zy8+"],
		["my chart.png", "https://dine.example.com/ws/artifacts/0123456789abcdef/my%20chart.png?machine=m1"],
	]);
	const html = renderMarkdown("![a](./img/flow.svg) ![b](<my chart.png>) ![c](missing.png) ![d](../img/flow.svg) ![e](https://example.com/e.png)", { files });
	assert.ok(html.includes('<img src="data:image/svg+xml;base64,PHN2Zy8+" alt="a">'), html);
	assert.ok(html.includes('<img src="https://dine.example.com/ws/artifacts/0123456789abcdef/my%20chart.png?machine=m1" alt="b">'), html);
	assert.ok(html.includes('<img alt="c">') && html.includes('<img alt="d">'), html);
	assert.ok(html.includes('<img src="https://example.com/e.png" alt="e">'), html);
	// Run answers name no files: their images are as before.
	assert.ok(renderMarkdown("![x](a.png)").includes('<img src="a.png" alt="x">'));
});

test("in a document, an image that is not https:, data: or one of its own loads nothing, not even from the app's origin", () => {
	const html = renderMarkdown("![a](/ws/artifacts/0123456789abcdef) ![b](//example.com/b.png) ![c](http://example.com/c.png)", { files: new Map() });
	assert.ok(html.includes('<img alt="a">') && html.includes('<img alt="b">') && html.includes('<img alt="c">'), html);
});

test("offline, an image loads from nowhere: only one written into the text itself shows", () => {
	const html = renderMarkdown("![a](https://tracker.example/x.png) ![b](/api/x) ![c](data:image/png;base64,AAAA)", { untrusted: true, offline: true });
	assert.doesNotMatch(html, /tracker\.example|\/api\/x/);
	assert.match(html, /src="data:image\/png;base64,AAAA"/);
});
