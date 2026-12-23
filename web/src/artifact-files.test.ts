import { test } from "node:test";
import assert from "node:assert/strict";
import { dataUrl, fileUrl, filesBase, fillSlots, slots, slotUrl, withFiles } from "./artifact-files.ts";
import { renderMarkdown } from "./markdown.ts";

test("over the sign-in proxy's port a document's image has its own address there, per machine", () => {
	assert.equal(filesBase("wss://dine.example.com/ws"), "https://dine.example.com/ws/");
	assert.equal(filesBase("ws://10.0.0.5:8080/ws/"), "http://10.0.0.5:8080/ws/");
	assert.equal(fileUrl("https://dine.example.com/ws/", "m1", "0123456789abcdef", "img/my chart?.png"), "https://dine.example.com/ws/artifacts/0123456789abcdef/img/my%20chart%3F.png?machine=m1");
	assert.equal(fileUrl("https://dine.example.com/ws/", "m1", "0123456789abcdef", null), "https://dine.example.com/ws/artifacts/0123456789abcdef?machine=m1");
});

test("an image's bytes become a data: address of its checked type", () => {
	assert.equal(dataUrl("image/svg+xml", new TextEncoder().encode("<svg/>")), "data:image/svg+xml;base64,PHN2Zy8+");
});

test("sanitised HTML's marks for its own images become their addresses; others are dropped, nothing else changes", () => {
	const html = '<p>x src="https://dine-file.invalid/a.png" stays text</p><img src="https://dine-file.invalid/img/my%20chart.png" alt="c"><img src="https://dine-file.invalid/gone.png"><img src="https://example.com/x.png">';
	const files = new Map([
		["img/my chart.png", "data:image/png;base64,AAAA"],
		["a.png", "data:image/png;base64,BBBB"],
	]);
	const out = withFiles(html, files);
	assert.ok(out.includes('<img src="data:image/png;base64,AAAA" alt="c">'), out);
	assert.ok(out.includes("<img>"), out);
	// Another server's image waits for a click, as in Markdown.
	assert.ok(out.includes('<button type="button" class="remote-image" data-src="https://example.com/x.png"') && !out.includes(' src="https://example.com'), out);
	assert.ok(!out.includes("dine-file.invalid/img") && !out.includes("gone.png"), out);
	// An address that could leave the attribute is never written into it.
	const evil = withFiles('<img src="https://dine-file.invalid/a.png">', new Map([["a.png", 'x" onerror="alert(1)']]));
	assert.equal(evil, "<img>");
});

test("an image whose name has characters encodeURIComponent leaves alone still shows", () => {
	const url = fileUrl("https://dine.example.com/ws/", "m1", "0123456789abcdef", "chart(1)!'*.png");
	assert.equal(url, "https://dine.example.com/ws/artifacts/0123456789abcdef/chart%281%29%21%27%2A.png?machine=m1");
	assert.ok(withFiles('<img src="https://dine-file.invalid/chart%281%29%21%27%2A.png">', new Map([["chart(1)!'*.png", url]])).includes(`src="${url}"`));
});

test("an HTML document's image on another server loads only on a click, its attributes kept apart", () => {
	const out = withFiles('<p><img alt="chart &amp; &quot;more&quot;" src="https://tracker.example/p.png?run=42&amp;x=1" width="10"></p>', new Map());
	assert.doesNotMatch(out, /<img/, out);
	assert.ok(out.includes('data-src="https://tracker.example/p.png?run=42&amp;x=1"'), out);
	assert.ok(out.includes('data-alt="chart &amp; &quot;more&quot;"') && out.includes("from tracker.example"), out);
});

test("a document's own images wait in placeholders, Markdown and HTML alike, and only they do", () => {
	const urls = new Map([
		["a.png", slotUrl(0)],
		["img/b.png", slotUrl(1)],
	]);
	const html = slots(withFiles('<p>x</p><img src="https://dine-file.invalid/a.png" alt="A"><img src="https://dine-file.invalid/img/b.png">', urls));
	assert.equal(html, '<p>x</p><img data-slot="0" class="artifact-img is-loading" alt="A"><img data-slot="1" class="artifact-img is-loading">');
	const md = slots(renderMarkdown("![A](a.png) ![B](img/b.png) ![C](dine-file:1)", { files: urls }));
	assert.ok(md.includes('<img data-slot="0" class="artifact-img is-loading" alt="A">') && md.includes('<img data-slot="1" class="artifact-img is-loading" alt="B">'), md);
	// A document that names the placeholder itself gets nothing.
	assert.equal(md.match(/data-slot/g)?.length, 2, md);
	assert.doesNotMatch(md, /dine-file:/, md);
});

test("one file to keep fills every placeholder with its image, and only with an address that cannot leave the attribute", () => {
	const html = '<p>x</p><img data-slot="0" class="artifact-img is-loading" alt="A"><img data-slot="1" class="artifact-img">';
	assert.equal(fillSlots(html, ["data:image/png;base64,AAAA", "data:image/png;base64,BBBB"]), '<p>x</p><img src="data:image/png;base64,AAAA" alt="A"><img src="data:image/png;base64,BBBB">');
	assert.equal(fillSlots('<img data-slot="0" class="artifact-img">', ['x" onerror="alert(1)']), "<img>");
});
