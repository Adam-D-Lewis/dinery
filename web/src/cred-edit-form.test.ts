// The edit form of a credential row as it renders: a token gets a field to
// paste its replacement into, which never holds or shows the old value; an
// account that signs in gets Sign in again instead; the rest get neither.
import { test } from "node:test";
import assert from "node:assert/strict";
import { build } from "esbuild";
import type { CredInfo } from "./types.ts";

const SRC = new URL(".", import.meta.url).pathname;

async function load() {
	const out = await build({
		stdin: { contents: `import { renderToString } from "preact-render-to-string";\nimport { h } from "preact";\nexport { CredEditor } from "./cred-edit";\nexport { renderToString, h };`, resolveDir: SRC, loader: "tsx" },
		bundle: true,
		write: false,
		format: "esm",
		platform: "node",
		jsx: "automatic",
		jsxImportSource: "preact",
		loader: { ".woff2": "empty", ".woff": "empty", ".css": "empty" },
		plugins: [{ name: "no-wasm", setup: (b) => b.onResolve({ filter: /pkg\/dine_web\.js$/ }, () => ({ path: "wasm", namespace: "stub" })) && b.onLoad({ filter: /.*/, namespace: "stub" }, () => ({ contents: "export default () => {}; export const Client = class {};", loader: "js" })) }],
		logLevel: "silent",
	});
	return import(`data:text/javascript;base64,${Buffer.from(out.outputFiles[0].text).toString("base64")}`);
}

const edit = { tags: [], save: async () => true };
const cred = (over: Partial<CredInfo> = {}): CredInfo => ({ name: "claude", id: "claude", env: "CLAUDE_CODE_OAUTH_TOKEN", hosts: ["api.anthropic.com"], identity: { kind: "anthropic_key", ending: "x7Qa", checked: 1 }, ...over }) as CredInfo;
const render = async (c: CredInfo, signIn?: { run: () => void; why?: string }) => {
	const m = await load();
	return m.renderToString(m.h(m.CredEditor, { c, fallback: c.name, edit, signIn, onClose: () => {} })) as string;
};

test("a token's form has an empty password field to paste its replacement into", async () => {
	const html = await render(cred());
	assert.match(html, /Replace token/);
	const input = html.match(/<input[^>]*type="password"[^>]*>/)?.[0] ?? "";
	assert.ok(input, html);
	assert.match(input, /autocomplete="new-password"/);
	assert.doesNotMatch(input, /value="[^"]/);
	assert.match(html, /Leave empty to keep the current one/);
	assert.doesNotMatch(html, /Sign in again/);
});

test("an API key is replaced as a key", async () => {
	assert.match(await render(cred({ name: "openai", id: "openai", env: "OPENAI_API_KEY", hosts: ["api.openai.com"] })), /Replace key/);
});

test("a connected account signs in again instead of taking a pasted value", async () => {
	const connection = { provider: "google", account: "alice@example.com", label: "Google · alice@example.com", access: "Read mail", scopes: [], capabilities: [], needs_reconnect: false };
	const c = cred({ name: "google-1", id: "google-1", env: "GOOGLE_WORKSPACE_CLI_TOKEN", connection, oauth: { scopes: [], expires: 0 } });
	const html = await render(c, { run: () => {} });
	assert.match(html, /Sign in again/);
	assert.doesNotMatch(html, /type="password"/);
	const blocked = await render(c, { run: () => {}, why: "Needs the OAuth client set from this address" });
	assert.match(blocked, /Needs the OAuth client set from this address/);
	assert.doesNotMatch(await render(c), /Sign in again|type="password"/);
});

test("an SSH key, a cluster or a database gets neither", async () => {
	for (const over of [{ ssh: { fingerprint: "SHA256:x", public: "ssh-ed25519 AAAA", hosts: [], known_hosts: [] } }, { kube: { context: "c", server: "https://k.example.com", auth: "token", namespaces: [], read_only: false } }] as Partial<CredInfo>[]) {
		assert.doesNotMatch(await render(cred(over)), /Replace|Sign in again|type="password"/);
	}
});
