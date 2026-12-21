import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { DEV_HOSTS } from "./network.ts";
import { blankDef, netWords, capabilities, withCredential, credFacts, oauthLine, defRunKey, defOfRunKey, readOnly, scopeTag, shortScope, slugId, warnings, type DefDraft } from "./agent-defs.ts";
import type { CredInfo } from "./types";

const cases = JSON.parse(readFileSync(new URL("./agent-warning-cases.json", import.meta.url), "utf8"));

test("least-privilege warnings match the cases dined is tested against", () => {
	for (const c of cases.cases) {
		const def: DefDraft = { ...blankDef(), ...c.def };
		assert.deepEqual(
			warnings(def, c.creds).map((w) => w.code),
			c.expect,
			c.about,
		);
	}
});

test("a warning names the credential and the scopes that can change things", () => {
	const def = { ...blankDef(), untrusted_input: true, network: { allowlist: true, allow: [], deny: [] }, credentials: ["google"] };
	const [w] = warnings(def, [{ id: "google", name: "work mail", hosts: ["gmail.googleapis.com"], scopes: ["https://www.googleapis.com/auth/gmail.send"] }]);
	assert.equal(w.level, "warn");
	assert.match(w.text, /^work mail can change things, not only read \(gmail\.send\)/);
	assert.match(w.text, /gmail\.readonly/);
});

test("credentials become the facts the rules need: OAuth scopes, and whether it is a model sign-in", () => {
	const creds: CredInfo[] = [
		{ name: "google", id: "google", env: "GOOGLE_WORKSPACE_CLI_TOKEN", hosts: ["gmail.googleapis.com"], oauth: { scopes: ["https://www.googleapis.com/auth/gmail.readonly"], expires: 0 } },
		{ name: "claude", env: "CLAUDE_CODE_OAUTH_TOKEN", hosts: ["api.anthropic.com"] },
		{ name: "github", id: "u-1-github", env: "GH_TOKEN", hosts: ["github.com"] },
	];
	assert.deepEqual(credFacts(creds), [
		{ id: "google", name: "google", hosts: ["gmail.googleapis.com"], scopes: ["https://www.googleapis.com/auth/gmail.readonly"], sign_in: false },
		{ id: "claude", name: "claude", hosts: ["api.anthropic.com"], scopes: null, sign_in: true },
		{ id: "u-1-github", name: "github", hosts: ["github.com"], scopes: null, sign_in: false },
	]);
});

test("scopes read as people write them, and a token is read-only only when every scope is", () => {
	assert.equal(shortScope("https://www.googleapis.com/auth/gmail.readonly"), "gmail.readonly");
	assert.equal(shortScope("openid"), "openid");
	assert.ok(readOnly("https://www.googleapis.com/auth/gmail.metadata"));
	assert.ok(!readOnly("https://www.googleapis.com/auth/gmail.modify"));
	assert.equal(scopeTag(["https://www.googleapis.com/auth/gmail.readonly", "openid"]), "read-only");
	assert.equal(scopeTag(["https://www.googleapis.com/auth/gmail.readonly", "https://www.googleapis.com/auth/gmail.send"]), "can change");
});

test("a new definition's id comes from its name and never takes one in use", () => {
	assert.equal(slugId("Inbox triage!", []), "inbox-triage");
	assert.equal(slugId("Inbox triage", ["inbox-triage"]), "inbox-triage-2");
	assert.equal(slugId("  ", []), "agent");
	assert.ok(slugId("x".repeat(80), []).length <= 40);
});

test("a definition's starts are kept under their own run list", () => {
	assert.equal(defRunKey("inbox-triage"), "agent:inbox-triage");
	assert.equal(defOfRunKey("agent:inbox-triage"), "inbox-triage");
	assert.equal(defOfRunKey("abc123"), null);
});

test("an OAuth credential's row says its scopes and whether the machine's refresh works", () => {
	const scopes = ["https://www.googleapis.com/auth/gmail.readonly"];
	assert.equal(oauthLine({ scopes, expires: 1000 + 42 * 60 }, 1000), "gmail.readonly · access token renewed by the machine, valid for 42 min");
	assert.equal(oauthLine({ scopes, expires: 500 }, 1000), "gmail.readonly · access token expired; the machine renews it when an agent needs it");
	assert.equal(oauthLine({ scopes, expires: 500, error: "Google refused the refresh token (invalid_grant)" }, 1000), "gmail.readonly · Renewing failed: Google refused the refresh token (invalid_grant)");
});

test("each agent's warnings come from the machine it is pinned to, where its credentials are", async () => {
	const { warningsByMachine } = await import("./agent-defs.ts");
	const w = (code: string) => ({ code, level: "warn" as const, text: code });
	const defs = [
		{ ...blankDef(), id: "pinned", machine: "m-atlas" },
		{ ...blankDef(), id: "anywhere", machine: null },
		{ ...blankDef(), id: "offline", machine: "m-off" },
	];
	const answers = new Map([
		["m-here", { pinned: [w("unknown-credential:google")], anywhere: [w("open-network")], offline: [w("unknown-credential:x")] }],
		["m-atlas", { pinned: [w("google-apis")], anywhere: [w("open-network")], offline: [] }],
	]);
	assert.deepEqual(warningsByMachine(defs, answers, "m-here"), {
		pinned: [w("google-apis")],
		anywhere: [w("open-network")],
		offline: [],
	});
});

test("a workflow's capabilities read in plain words: agent, machine, credentials with scopes, hosts, starting agents", () => {
	const def = { ...blankDef(), harness: { kind: "preset" as const, id: "pi" }, model: "local/qwen3-coder", machine: "m1", credentials: ["google"], untrusted_input: true, network: { allowlist: true, allow: ["gmail.googleapis.com"], deny: [] } };
	const creds: CredInfo[] = [{ name: "google", id: "google", env: "GOOGLE_WORKSPACE_CLI_TOKEN", hosts: ["gmail.googleapis.com", "www.googleapis.com"], oauth: { scopes: ["https://www.googleapis.com/auth/gmail.readonly"], expires: 0 } }];
	assert.deepEqual(capabilities(def, creds, { m1: "studio" }), [
		{ topic: "agent", text: "Runs Pi with the model local/qwen3-coder." },
		{ topic: "machine", text: "Runs on studio." },
		{ topic: "repos", text: "Starts in an empty project, with no repository." },
		{ topic: "credential", text: "Uses google, read-only: gmail.readonly." },
		{ topic: "network", text: "Can reach only gmail.googleapis.com, www.googleapis.com and its model server. Everything else is blocked." },
		{ topic: "agents", text: "Cannot start other agents." },
	]);
});

test("what lets a workflow change things or reach further is marked as a risk", () => {
	const def = { ...blankDef(), credentials: ["google-send", "github"], delegate: true, repos: ["https://github.com/acme/widget"], network: { allowlist: false, allow: [], deny: ["evil.example.com"] } };
	const creds: CredInfo[] = [
		{ name: "google-send", id: "google-send", env: "GOOGLE_WORKSPACE_CLI_TOKEN", hosts: ["gmail.googleapis.com"], oauth: { scopes: ["https://www.googleapis.com/auth/gmail.readonly", "https://www.googleapis.com/auth/gmail.send"], expires: 0 } },
		{ name: "github", env: "GH_TOKEN", hosts: ["api.github.com", "github.com"] },
	];
	assert.deepEqual(capabilities(def, creds, {}), [
		{ topic: "agent", text: "Runs Claude Code with its default model." },
		{ topic: "machine", text: "Runs on whichever machine starts it, if that machine holds its credentials." },
		{ topic: "repos", text: "Works in https://github.com/acme/widget." },
		{ topic: "credential", text: "Uses google-send, which can change things: gmail.send.", risk: true },
		{ topic: "credential", text: "Uses github on api.github.com, github.com." },
		{ topic: "network", text: "Can reach the whole internet, except 1 blocked host.", risk: true },
		{ topic: "agents", text: "Can start other agents, which get the machine's default credentials and network.", risk: true },
	]);
});

test("credentials not listed yet are named; one the machine does not hold is a risk to fix", () => {
	const def = { ...blankDef(), machine: "m1", credentials: ["google"], network: { allowlist: true, allow: [], deny: [] } };
	const caps = (creds: CredInfo[] | null) => capabilities(def, creds, { m1: "studio" }).filter((c) => c.topic === "credential" || c.topic === "network");
	assert.deepEqual(caps(null), [
		{ topic: "credential", text: "Uses google." },
		{ topic: "network", text: "Can reach nothing but its model server. Everything else is blocked." },
	]);
	assert.deepEqual(caps([])[0], { topic: "credential", text: "Needs google, which studio does not hold yet.", risk: true });
	assert.deepEqual(capabilities({ ...blankDef() }, [], {}).find((c) => c.topic === "credential"), { topic: "credential", text: "Holds no credentials." });
	assert.deepEqual(capabilities({ ...blankDef(), harness: { kind: "command", line: "make digest" } }, [], {})[0], { topic: "agent", text: "Runs the command make digest." });
});

const connection = (scopes: string[], caps: { service: string; read_only: boolean }[], hosts: string[], id = "u-1a2b3c4d-google-1"): CredInfo => ({
	name: "google-1",
	id,
	env: "GOOGLE_WORKSPACE_CLI_TOKEN",
	hosts,
	oauth: { scopes, expires: 0 },
	connection: { provider: "google", account: "alice@example.com", label: "Google · alice@example.com · Gmail read-only", scopes, capabilities: caps, needs_reconnect: false },
});

test("a connection in a workflow says what each service allows and whose account it is", () => {
	const gmail = connection(["gmail.readonly"], [{ service: "Gmail", read_only: true }], ["gmail.googleapis.com", "www.googleapis.com"]);
	const def = { ...blankDef(), credentials: [gmail.id!] };
	const line = capabilities(def, [gmail], {}).find((c) => c.topic === "credential")!;
	assert.deepEqual(line, { topic: "credential", text: "Uses Google · alice@example.com · Gmail read-only. Gmail: read-only (alice@example.com)." });
	const docs = connection(["documents"], [{ service: "Docs", read_only: false }], ["docs.googleapis.com", "www.googleapis.com"]);
	const risky = capabilities({ ...def, credentials: [docs.id!] }, [docs], {}).find((c) => c.topic === "credential")!;
	assert.equal(risky.risk, true);
	assert.match(risky.text, /Docs: read and write \(alice@example.com\)/);
});

test("choosing a connection lists the hosts its scopes need; removing it takes off only those no other credential needs", () => {
	const gmail = connection(["gmail.readonly"], [{ service: "Gmail", read_only: true }], ["gmail.googleapis.com", "www.googleapis.com"], "g1");
	const drive = connection(["drive.readonly"], [{ service: "Drive", read_only: true }], ["www.googleapis.com"], "g2");
	const creds = [gmail, drive];
	let d = { ...blankDef(), network: { allowlist: true, allow: ["example.org"], deny: [] } };
	d = withCredential(d, gmail, true, creds);
	assert.deepEqual(d.credentials, ["g1"]);
	assert.deepEqual(d.network.allow, ["example.org", "gmail.googleapis.com", "www.googleapis.com"]);
	d = withCredential(d, drive, true, creds);
	assert.deepEqual(d.network.allow, ["example.org", "gmail.googleapis.com", "www.googleapis.com"]);
	d = withCredential(d, gmail, false, creds);
	assert.deepEqual(d.credentials, ["g2"]);
	assert.deepEqual(d.network.allow, ["example.org", "www.googleapis.com"]);
	// The whole internet stays the whole internet; a plain key adds no hosts.
	const open = withCredential({ ...blankDef(), network: { allowlist: false, allow: [], deny: [] } }, gmail, true, creds);
	assert.deepEqual(open.network, { allowlist: false, allow: [], deny: [] });
	const key: CredInfo = { name: "k", env: "X_API_KEY", hosts: ["api.example.com"] };
	assert.deepEqual(withCredential(blankDef(), key, true, [key]).network.allow, []);
});

test("a network holding every dev host reads as the dev choice, not a count of hosts", () => {
	assert.equal(netWords({ allowlist: true, allow: [...DEV_HOSTS], deny: [] }), "Common dev hosts");
	assert.equal(netWords({ allowlist: true, allow: [...DEV_HOSTS, "lab.example.com"], deny: [] }), "Common dev hosts plus 1 host");
	assert.equal(netWords({ allowlist: true, allow: ["a.example.com", "b.example.com", "c.example.com"], deny: [] }), "Only 3 listed hosts");
	assert.equal(netWords({ allowlist: true, allow: ["gmail.googleapis.com"], deny: [] }), "Only gmail.googleapis.com");
});
