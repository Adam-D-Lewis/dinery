import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { beyondDefault, capBadge, chatgptBegin, codeBlockReason, codeLeft, deviceBlockReason, deviceFlow, flowState, modelServices, needsClient, pollOutcome, accountChoice, blockReason, installedParam, rememberInstall, renewalLine, takeInstall, clientChoice, clientUse, tokenBlockReason, callbackParams, callbackUri, capabilityLine, initialPick, pickedLabel, rememberFlow, takeFlow, togglePreset, writesIn } from "./connectors-view.ts";
import type { ConnectionInfo, ConnectorProvider, CredInfo, Response, TokenProvider } from "./types.ts";

// The same catalogue dined serves: crates/dine-proto/src/connectors.json.
const catalogue = JSON.parse(readFileSync(new URL("../../crates/dine-proto/src/connectors.json", import.meta.url), "utf8"));
const google: ConnectorProvider = catalogue.providers.find((p: ConnectorProvider) => p.id === "google");

test("the picker opens on the read-only default and a write scope must be confirmed", () => {
	const pick = initialPick(google);
	assert.deepEqual([...pick], ["gmail.readonly"]);
	assert.equal(blockReason(google, pick, false), null);
	assert.equal(pickedLabel(google, pick), "Gmail read-only");

	const docs = google.presets.find((p) => p.id === "docs")!;
	const both = togglePreset(google, pick, docs);
	assert.deepEqual(writesIn(google, both).map((s) => s.id), ["documents"]);
	assert.match(blockReason(google, both, false) ?? "", /can change/);
	assert.equal(blockReason(google, both, true), null);
	// Off again: back to read-only, nothing to confirm.
	assert.equal(blockReason(google, togglePreset(google, both, docs), false), null);
	assert.match(blockReason(google, new Set(), true) ?? "", /Choose/);
});

test("the redirect URI is this app's callback, and only the provider's answer is read from it", () => {
	assert.equal(callbackUri("https://dine.example.com"), "https://dine.example.com/connectors/callback");
	assert.deepEqual(callbackParams("?state=s1&code=c1&scope=x"), { state: "s1", code: "c1", error: null });
	assert.deepEqual(callbackParams("?state=s1&error=access_denied"), { state: "s1", code: null, error: "access_denied" });
	assert.equal(callbackParams("?code=c1"), null, "no state: not ours");
});

test("the machine a flow began on is remembered for its state, once", () => {
	const m = new Map<string, string>();
	const store = { getItem: (k: string) => m.get(k) ?? null, setItem: (k: string, v: string) => void m.set(k, v), removeItem: (k: string) => void m.delete(k) };
	rememberFlow(store, "https://accounts.example/auth?state=abc&x=1", "machine-1");
	assert.equal(takeFlow(store, "abc"), "machine-1");
	assert.equal(takeFlow(store, "abc"), null);
});

test("a workflow's capability line says what each service allows and whose account it is", () => {
	const c: ConnectionInfo = {
		provider: "google",
		account: "alice@example.com",
		label: "Google · alice@example.com · Gmail read-only",
		scopes: ["gmail.readonly", "documents"],
		capabilities: [
			{ service: "Gmail", read_only: true },
			{ service: "Docs", read_only: false },
		],
		needs_reconnect: false,
	};
	assert.equal(capabilityLine(c), "Gmail: read-only, Docs: read and write (alice@example.com)");
});

test("an account picker names each connection by its email and access, the dine name below", () => {
	const c = (account: string, named?: string): ConnectionInfo => ({ provider: "google", account, label: "", named, access: "Gmail read-only", scopes: ["gmail.readonly"], capabilities: [{ service: "Gmail", read_only: true }], needs_reconnect: false });
	assert.deepEqual(accountChoice("google-alice-example-com-gmail-read", c("alice@example.com")), { label: "alice@example.com · Gmail read-only", detail: "google-alice-example-com-gmail-read" });
	assert.deepEqual(accountChoice("google-bob-example-org-gmail-read", { ...c("bob@example.org", "Work mail"), needs_reconnect: true }), { label: "bob@example.org · Gmail read-only", detail: "Work mail · needs reconnecting" });
});

test("an account picker says when a token connection is about to stop working, or has", () => {
	const now = 1_800_000_000;
	const cf = (expires?: number): ConnectionInfo => ({ provider: "cloudflare", account: "API token", label: "Cloudflare · Deploys", named: "Deploys", access: "As the token's permissions allow", scopes: ["token"], capabilities: [{ service: "Cloudflare", read_only: false }], needs_reconnect: false, expires });
	assert.equal(accountChoice("cloudflare-deploys", cf(), now).detail, "Deploys");
	assert.equal(accountChoice("cloudflare-deploys", cf(now + 60 * 86400), now).detail, "Deploys");
	assert.equal(accountChoice("cloudflare-deploys", cf(now + 2 * 86400), now).detail, "Deploys · expires in 2 days");
	assert.equal(accountChoice("cloudflare-deploys", cf(now - 1), now).detail, "Deploys · expired");
});

// A service the owner added (crates/dine-proto/tests/fixtures), as the machine serves it.
const wiki: TokenProvider = JSON.parse(readFileSync(new URL("../../crates/dine-proto/tests/fixtures/token-providers.json", import.meta.url), "utf8")).token_providers[0];

test("an API token form opens on the read-only scope and a writing token must be confirmed", () => {
	assert.equal(wiki.default_scope, "read");
	assert.match(tokenBlockReason(wiki, "", "read", false) ?? "", /Paste the Wiki token/);
	assert.match(tokenBlockReason(wiki, "two words", "read", false) ?? "", /one line/);
	assert.equal(tokenBlockReason(wiki, "wiki_placeholder", "read", false), null);
	assert.match(tokenBlockReason(wiki, "wiki_placeholder", "read_write", false) ?? "", /confirm/);
	assert.equal(tokenBlockReason(wiki, "wiki_placeholder", "read_write", true), null);
});

test("a token connection reads as its service and access in workflows", () => {
	const c: ConnectionInfo = { provider: "wiki", account: "dine agents", label: "Wiki · dine agents · Read-only", access: "Read-only", scopes: ["read"], capabilities: [{ service: "Wiki", read_only: true }], needs_reconnect: false };
	assert.equal(capabilityLine(c), "Wiki: read-only (dine agents)");
});

const oauthClient = (id: string, label: string, accounts: string[] = []) => ({ id, label, client_id: `${id}.apps.example`, redirect_uri: callbackUri("https://dine.example.com"), accounts });

test("one OAuth client asks nothing; several ask which, and none is picked on a guess", () => {
	assert.deepEqual(clientChoice([]), { ask: false, client: null });
	assert.deepEqual(clientChoice([oauthClient("default", "Default")]), { ask: false, client: "default" });
	const clients = [oauthClient("default", "Default", ["alice@example.com"]), oauthClient("work", "Work", ["bob@example.org"])];
	const two = clientChoice(clients);
	assert.equal(two.ask, true);
	// No account named: the person chooses; the default is not slipped in.
	assert.equal(two.client, null);
	assert.deepEqual(
		two.ask ? two.options : [],
		[
			{ id: "default", label: "Default", detail: "client …mple, used by alice@example.com" },
			{ id: "work", label: "Work", detail: "client …mple, used by bob@example.org" },
		],
	);
	// An account of a domain a client already connects: that client.
	assert.equal(clientChoice(clients, "carol@example.org").client, "work");
	assert.equal(clientChoice(clients, "dave@example.com").client, "default");
	// A domain named in a client's label: that client.
	const labelled = [oauthClient("default", "Default"), oauthClient("acme", "Work (Acme)")];
	assert.equal(clientChoice(labelled, "erin@acme.example").client, "acme");
	// No match, or more than one: the person chooses.
	assert.equal(clientChoice(clients, "frank@example.net").client, null);
	assert.equal(clientChoice([...clients, oauthClient("old", "Old work", ["gina@example.org"])], "carol@example.org").client, null);
});

test("a client says which accounts connect through it", () => {
	assert.equal(clientUse(oauthClient("w", "Work")), "No account connected through it yet");
	assert.equal(clientUse(oauthClient("w", "Work", ["alice@example.com"])), "Used by alice@example.com");
	assert.equal(clientUse(oauthClient("w", "Work", ["alice@example.com", "bob@example.org", "carol@example.net"])), "Used by alice@example.com, bob@example.org and carol@example.net");
});

test("GitHub's return after installing the app names the installation, with or without a state", () => {
	assert.equal(installedParam("?installation_id=42&setup_action=install"), 42);
	assert.equal(installedParam("?installation_id=42&setup_action=install&state=s1"), 42);
	assert.equal(installedParam("?installation_id=abc"), null);
	assert.equal(installedParam("?state=s1&code=c1"), null);
	// GitHub sends no state of dine's, so the browser remembers which machine is installing, once.
	const store = new Map<string, string>();
	const s = { getItem: (k: string) => store.get(k) ?? null, setItem: (k: string, v: string) => void store.set(k, v), removeItem: (k: string) => void store.delete(k) };
	rememberInstall(s, "m-1");
	assert.equal(takeInstall(s), "m-1");
	assert.equal(takeInstall(s), null);
});

test("a renewed connection says when it was last renewed and when it next is, in words", () => {
	const now = 1_000_000;
	// Renewed 10 minutes before it expires.
	assert.equal(renewalLine({ scopes: [], expires: now + 50 * 60, renewed: now - 10 * 60 }, now), "Renewed automatically 10 min ago · next in 40 min");
	assert.equal(renewalLine({ scopes: [], expires: now + 50 * 60 }, now), "Renewed automatically · next in 40 min");
	assert.equal(renewalLine({ scopes: [], expires: now - 60, renewed: now - 2 * 3600 }, now), "Renewed automatically 2 h ago · next due now");
	// A refused one is not renewing: the row says why instead.
	assert.equal(renewalLine({ scopes: [], expires: now + 600, refused: true }, now), null);
});

test("a pasted-code flow is finished with the state in the address the machine sent the browser to", () => {
	assert.equal(flowState("https://accounts.google.com/o/oauth2/auth?client_id=x&redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback&state=st-1&code_challenge=c"), "st-1");
	assert.equal(flowState("https://accounts.google.com/o/oauth2/auth?client_id=x"), null, "no state: nothing to finish");
	assert.equal(flowState("not a url"), null);
});

test("a provider dine has its own client for connects at once; any other needs the owner's OAuth client first", () => {
	const antigravity: ConnectorProvider = catalogue.providers.find((p: ConnectorProvider) => p.id === "antigravity");
	assert.equal(needsClient(antigravity), false);
	assert.equal(needsClient(google), true);
});

test("a pasted code must be there and be one piece; spaces around it are fine", () => {
	assert.match(codeBlockReason("") ?? "", /Paste the code/);
	assert.match(codeBlockReason("   ") ?? "", /Paste the code/);
	assert.match(codeBlockReason("4/0Ab cd") ?? "", /no spaces/);
	assert.equal(codeBlockReason("  4/0AbCd-ef_12  "), null);
});

test("a model sign-in's access reads as a sign-in, not as read and write", () => {
	const cap = { service: "Antigravity", read_only: false };
	assert.deepEqual(capBadge(cap, true), { text: "Antigravity: model sign-in", tone: "neutral" });
	assert.deepEqual(capBadge(cap, false), { text: "Antigravity: read and write", tone: "bad" });
	assert.deepEqual(capBadge({ service: "Gmail", read_only: true }, false), { text: "Gmail: read-only", tone: "ro" });
});

const chatgpt: ConnectorProvider = catalogue.providers.find((p: ConnectorProvider) => p.id === "chatgpt");

test("ChatGPT signs in with a device code: no OAuth client, and Codex alone unless the apps are chosen and confirmed", () => {
	assert.equal(chatgpt.device_code, true);
	assert.equal(needsClient(chatgpt), false);
	const scopes = (id: string) => chatgpt.presets.find((x) => x.id === id)!.scopes;
	assert.deepEqual(chatgptBegin(scopes(chatgpt.default_preset)), { op: "chatgpt_connect_begin", apps: false });
	assert.deepEqual(chatgptBegin(scopes("codex-apps")), { op: "chatgpt_connect_begin", apps: true });
	// Reconnecting keeps the access the connection has.
	assert.deepEqual(chatgptBegin(["codex", "apps"]), { op: "chatgpt_connect_begin", apps: true });
	// The apps reach further than signing Codex in: they are named, and confirmed first.
	assert.deepEqual(beyondDefault(chatgpt, "codex"), []);
	assert.deepEqual(beyondDefault(chatgpt, "codex-apps").map((s) => s.id), ["apps"]);
	assert.equal(deviceBlockReason(chatgpt, "codex", false), null);
	assert.equal(deviceBlockReason(chatgpt, "codex-apps", false), "Confirm first: ChatGPT apps can reach everything connected to the account.");
	assert.equal(deviceBlockReason(chatgpt, "codex-apps", true), null);
	assert.match(deviceBlockReason(chatgpt, "gone", true) ?? "", /Choose/);
	assert.equal(pickedLabel(chatgpt, new Set(scopes("codex-apps"))), "Codex and ChatGPT apps");
});

const code = (more: Partial<Extract<Response, { result: "chatgpt_device_code" }>> = {}): Response => ({ result: "chatgpt_device_code", state: "st-1", verification_url: "https://auth.openai.com/codex/device", user_code: "ABCD-1234", interval: 5, ...more });

test("a device-code sign-in shows the machine's https page and code, asks as often as it says, for 15 minutes", () => {
	assert.deepEqual(deviceFlow(code(), 1000), { state: "st-1", url: "https://auth.openai.com/codex/device", code: "ABCD-1234", interval: 5, until: 1900 });
	// An interval it cannot use: every 5 seconds; never slower than once a minute.
	assert.equal(deviceFlow(code({ interval: 0 }), 0).interval, 5);
	assert.equal(deviceFlow(code({ interval: 600 }), 0).interval, 60);
	assert.throws(() => deviceFlow({ result: "error", message: "OpenAI refused: device code sign-in is off for this account" }, 0), /device code sign-in is off/);
	// A machine from before the request: what to do instead.
	assert.throws(() => deviceFlow({ result: "error", message: "unknown variant `chatgpt_connect_begin`, expected one of …" }, 0), /dine connect chatgpt/);
	assert.throws(() => deviceFlow(code({ verification_url: "javascript:alert(1)" }), 0), /not https/);
	assert.throws(() => deviceFlow(code({ verification_url: "http://auth.openai.com/codex/device" }), 0), /not https/);
	assert.throws(() => deviceFlow(code({ verification_url: "" }), 0), /no address/);
	assert.throws(() => deviceFlow({ result: "ok" }, 0), /unexpected reply/);
});

test("each ask's answer: wait while not approved or unanswered, then connected, refused, or expired at 15 minutes", () => {
	const f = deviceFlow(code(), 1000);
	const cred: CredInfo = { name: "chatgpt-alice-example-com-codex", env: "CODEX_CHATGPT_OAUTH_TOKEN", hosts: ["chatgpt.com"] };
	assert.deepEqual(pollOutcome({ result: "chatgpt_pending" }, f, 1005), { next: "wait" });
	assert.deepEqual(pollOutcome(null, f, 1005), { next: "wait" });
	assert.deepEqual(pollOutcome({ result: "chatgpt_pending" }, f, 1900), { next: "stop", why: "The code expired before it was approved.", expired: true });
	// Approved at the last moment still counts.
	assert.deepEqual(pollOutcome({ result: "connected", credential: cred }, f, 1900), { next: "done", credential: cred });
	assert.deepEqual(pollOutcome({ result: "error", message: "OpenAI refused the sign-in (access_denied)" }, f, 1005), { next: "stop", why: "OpenAI refused the sign-in (access_denied)", expired: false });
	assert.deepEqual(pollOutcome({ result: "ok" }, f, 1005), { next: "stop", why: "unexpected reply", expired: false });
	assert.equal(codeLeft(f, 1000), "15 min left");
	assert.equal(codeLeft(f, 1001), "15 min left");
	assert.equal(codeLeft(f, 1841), "under a minute left");
	assert.equal(codeLeft(f, 1900), "expired");
});

test("only what signs an agent in to its model reads as a model sign-in: ChatGPT apps read as access", () => {
	const antigravity: ConnectorProvider = catalogue.providers.find((p: ConnectorProvider) => p.id === "antigravity");
	assert.deepEqual([...modelServices(antigravity)], ["Antigravity"]);
	assert.deepEqual([...modelServices(chatgpt)], ["Codex"]);
	const caps = [{ service: "Codex", read_only: false }, { service: "ChatGPT apps", read_only: false }];
	assert.deepEqual(caps.map((c) => capBadge(c, modelServices(chatgpt).has(c.service)).text), ["Codex: model sign-in", "ChatGPT apps: read and write"]);
});
