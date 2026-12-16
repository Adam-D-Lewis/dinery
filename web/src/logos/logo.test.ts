// Every provider and credential kind draws its mark the same way, readable on either theme.
import { test } from "node:test";
import assert from "node:assert/strict";
import { build } from "esbuild";
import { auditKind, LOGO_KINDS, providerKind } from "./kinds.ts";

const SRC = new URL(".", import.meta.url).pathname;

async function load() {
	const out = await build({
		stdin: { contents: `import { renderToString } from "preact-render-to-string";\nimport { h } from "preact";\nexport { ServiceLogo } from "./logo";\nexport { renderToString, h };`, resolveDir: SRC, loader: "tsx" },
		bundle: true,
		write: false,
		format: "esm",
		platform: "node",
		jsx: "automatic",
		jsxImportSource: "preact",
		loader: { ".css": "empty" },
		logLevel: "silent",
	});
	return import(`data:text/javascript;base64,${Buffer.from(out.outputFiles[0].text).toString("base64")}`);
}

test("every kind draws one svg mark on a tile, at the size asked for", async () => {
	const m = await load();
	for (const kind of LOGO_KINDS) {
		const html: string = m.renderToString(m.h(m.ServiceLogo, { kind, size: 18 }));
		assert.match(html, /^<span class="cred-icon [^"]*"[^>]*aria-hidden="true"><svg[^>]*><\/?[a-z]/, kind);
		assert.equal(html.match(/<svg/g)?.length, 1, kind);
		assert.match(html, /<svg[^>]* width="\d+(\.\d+)?" height="\d+(\.\d+)?"/, kind);
	}
});

test("a mark only in fixed brand colours sits on the white chip; a mark drawn partly or wholly in the text colour follows the theme", async () => {
	const m = await load();
	for (const kind of LOGO_KINDS) {
		const html: string = m.renderToString(m.h(m.ServiceLogo, { kind }));
		const fixed = /(fill|stop-color)="#/.test(html);
		const ink = /currentColor/.test(html);
		assert.equal(/class="cred-icon[^"]* logo-chip"/.test(html), fixed && !ink, kind);
	}
	// AWS: the "aws" letters take the text colour (dark on light, light on dark), the smile keeps AWS orange.
	const aws: string = m.renderToString(m.h(m.ServiceLogo, { kind: "aws" }));
	assert.match(aws, /fill="currentColor"/);
	assert.match(aws, /fill="#FF9900"/);
	assert.doesNotMatch(aws, /logo-chip/);
});

test("the official marks are drawn, not stand-in icons", async () => {
	const m = await load();
	const draw = (kind: string) => m.renderToString(m.h(m.ServiceLogo, { kind }));
	for (const kind of ["cloudflare", "grafana", "postgres", "anthropic", "claude", "github", "google", "aws", "gcp", "azure", "kubernetes", "openai", "gemini", "antigravity", "vapi"]) assert.doesNotMatch(draw(kind), /lucide/, kind);
	assert.notEqual(draw("anthropic"), draw("claude"));
	// PostgreSQL's Slonik in full colour (black outline, blue body, white trim), not a one-colour outline.
	assert.equal(new Set(draw("postgres").match(/#[0-9a-f]{6}/gi)?.map((c: string) => c.toLowerCase())).size, 3);
});

test("an audit entry wears the mark of the service it went to", () => {
	assert.deepEqual(["kubernetes", "aws", "sts", "gcp", "azure", "postgres", "cloudflare"].map(auditKind), ["kubernetes", "aws", "aws", "gcp", "azure", "postgres", "cloudflare"]);
	assert.equal(auditKind("something-new"), "key");
});

test("a connector provider wears its own mark when there is one, else a plug", () => {
	assert.equal(providerKind({ id: "google", icon: "google" }), "google");
	assert.equal(providerKind({ id: "cloudflare", icon: "cloud" }), "cloudflare");
	assert.equal(providerKind({ id: "antigravity", icon: "antigravity" }), "antigravity");
	assert.equal(providerKind({ id: "acme", icon: "acme" }), "plug");
	// No mark of its own: the service its icon names (ChatGPT signs in with OpenAI), never a plain icon.
	assert.equal(providerKind({ id: "chatgpt", icon: "openai" }), "openai");
	assert.equal(providerKind({ id: "wiki", icon: "key" }), "plug");
});
