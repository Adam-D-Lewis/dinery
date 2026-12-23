import { test } from "node:test";
import assert from "node:assert/strict";
import { accessSummary, defParts, defSubtitle, defSummary, editorSummaries, machineSummary } from "./form-summary.ts";
import { DEV_HOSTS } from "./network.ts";
import { blankDef } from "./agent-defs.ts";
import type { Candidate } from "./machine-choice.ts";
import type { AccessRow } from "./cred-groups.ts";

const gh = { name: "github", env: "GH_TOKEN", hosts: ["github.com"], identity: { kind: "github", login: "octocat", status: "ok", checked: 0 } } as const;
const claude = { name: "claude", env: "CLAUDE_CODE_OAUTH_TOKEN", hosts: ["api.anthropic.com"] };
const hf = { name: "hf", env: "HF_TOKEN", hosts: ["huggingface.co"] };
const on = (account: string, required = false): AccessRow => ({ account, on: true, required });
const off = (account: string): AccessRow => ({ account, on: false, required: false });

test("access names each kind the agent gets, its account when known, and how many of the kinds", () => {
	const s = accessSummary({ creds: [gh, claude, hf] as never, rows: { GH_TOKEN: on("github"), CLAUDE_CODE_OAUTH_TOKEN: on("claude", true), HF_TOKEN: off("hf") } });
	assert.equal(s.text, "GitHub @octocat, Claude · 2 of 3 credentials");
	assert.equal(s.attention, null);
});

test("an SSH key given reads as its label", () => {
	const key = { name: "lab-server", env: "SSH_AUTH_SOCK", hosts: [], ssh: { label: "Lab server", public: "", fingerprint: "", hosts: ["lab.example.com"], known_hosts: [] } };
	assert.equal(accessSummary({ creds: [gh, key] as never, rows: { GH_TOKEN: off("github"), "SSH_AUTH_SOCK/lab-server": on("lab-server") } }).text, "SSH key Lab server · 1 of 2 credentials");
});

test("access with every switch off, nothing stored, or the list still coming says so in words", () => {
	assert.equal(accessSummary({ creds: [gh, hf] as never, rows: { GH_TOKEN: off("github"), HF_TOKEN: off("hf") } }).text, "No credentials · 0 of 2");
	assert.equal(accessSummary({ creds: [], rows: {} }).text, "None stored on this machine");
	assert.equal(accessSummary({ creds: null, rows: {} }).text, "Loading credentials…");
});

test("access opens by itself when the chosen agent signs in with a kind the machine does not store", () => {
	const needs = { agent: "Codex", credentials: ["openai"] };
	const s = accessSummary({ creds: [gh] as never, rows: { GH_TOKEN: on("github") }, needs });
	assert.equal(s.attention, "Codex signs in with an OpenAI API key, and none is stored on this machine.");
	assert.equal(accessSummary({ creds: null, rows: {}, needs }).attention, null, "not before the list arrives");
	const key = { name: "openai", env: "OPENAI_API_KEY", hosts: ["api.openai.com"] };
	assert.equal(accessSummary({ creds: [gh, key] as never, rows: { GH_TOKEN: on("github"), OPENAI_API_KEY: on("openai", true) }, needs }).attention, null);
});

test("access opens by itself when a credential it gives was refused by its service", () => {
	const bad = { ...gh, identity: { ...gh.identity, status: "invalid" } };
	assert.equal(accessSummary({ creds: [bad] as never, rows: { GH_TOKEN: on("github") } }).attention, "GitHub @octocat is invalid or expired.");
	assert.equal(accessSummary({ creds: [bad] as never, rows: { GH_TOKEN: off("github") } }).attention, null, "not when it is switched off");
});

const usage = (free: number) => ({ memory: { used_mib: 0, cap_mib: null, host_total_mib: 64_000, host_available_mib: free, committed_mib: 0, limit_mib: 0 }, sandboxes: [] }) as never;
const box = (id: string, link: Candidate["link"], free = 0): Candidate => ({ machine: { id, name: id[0].toUpperCase() + id.slice(1) }, link, usage: usage(free) });

test("machine names the machine and, when nobody picked it, why it was chosen", () => {
	const fleet = [box("atlas", "online", 9000), box("paris", "online", 100)];
	assert.equal(machineSummary(fleet, { picked: null, held: null, last: null }).text, "Atlas (most free memory)");
	assert.equal(machineSummary(fleet, { picked: null, held: null, last: "paris" }).text, "Paris (last used)");
	assert.equal(machineSummary(fleet, { picked: null, held: "atlas", last: "paris" }).text, "Atlas (most free memory)", "the default held before the last pick came back");
	assert.equal(machineSummary(fleet, { picked: "paris", held: "atlas", last: null }).text, "Paris");
	assert.equal(machineSummary(fleet, { picked: "any", held: null, last: null }).text, "Any machine with room");
	assert.equal(machineSummary(fleet, { picked: null, held: null, last: null }).attention, null);
});

test("machine opens by itself when the picked machine is offline, or none is online", () => {
	const s = machineSummary([box("atlas", "online", 9000), box("paris", "offline")], { picked: "paris", held: null, last: null });
	assert.deepEqual(s, { text: "Paris, offline", attention: "Paris is offline. Pick another machine." });
	assert.deepEqual(machineSummary([box("paris", "offline")], { picked: null, held: null, last: null }), { text: "No machine online", attention: "Paris is offline." });
});

test("a custom agent's locked settings read as one line, and open when it needs setup or a warning fires", () => {
	const def = { ...blankDef(), name: "Inbox triage", harness: { kind: "claude" as const }, credentials: ["gws"], network: { allowlist: true, allow: ["gmail.googleapis.com"], deny: [] } };
	assert.deepEqual(defSummary(def, []), { text: "Claude Code · gws · Only gmail.googleapis.com", attention: null }, "a credential this machine does not hold keeps its id");
	assert.equal(defSummary({ ...def, credentials: [] }, []).text, "Claude Code · No credentials · Only gmail.googleapis.com");
	assert.equal(defSummary({ ...def, setup: "Add a Google credential first." }, []).attention, "Add a Google credential first.");
	const warn = { code: "send", level: "warn" as const, text: "It can send mail." };
	assert.equal(defSummary(def, [{ code: "n", level: "note", text: "fyi" }]).attention, null, "a note alone keeps it folded");
	assert.equal(defSummary(def, [warn]).attention, "It can send mail.");
});

const sshKey = { name: "lab-server", env: "SSH_AUTH_SOCK", hosts: [], tags: ["personal"], ssh: { label: "Lab server", public: "ssh-ed25519 AAAA", fingerprint: "SHA256:abc", hosts: ["lab.example.com"], known_hosts: [] } };
const serverCheck = { ...blankDef(), name: "Server check", harness: { kind: "preset" as const, id: "claude" }, machine: "m1", credentials: ["github", "claude", "lab-server"], network: { allowlist: true, allow: [...DEV_HOSTS], deny: [] } };

test("a workflow's credentials read by their service, with their tags, and its network by what it is", () => {
	const creds = [{ ...gh, tags: ["work"] }, claude, sshKey];
	assert.deepEqual(defParts(serverCheck, creds), {
		agent: "Claude Code",
		creds: [
			{ ref: "github", title: "GitHub", tags: ["work"] },
			{ ref: "claude", title: "Claude", tags: [] },
			{ ref: "lab-server", title: "SSH key Lab server", tags: ["personal"] },
		],
		network: "Common dev hosts",
	});
	assert.equal(defSummary(serverCheck, [], creds).text, "Claude Code · GitHub + Claude + SSH key Lab server · Common dev hosts");
});

test("New agent's subtitle says what a workflow fixes: its agent, machine, credentials and network", () => {
	const creds = [gh, claude, sshKey];
	assert.equal(defSubtitle(serverCheck, creds, "Atlas"), "Uses Server check's settings: Claude Code on Atlas, GitHub + Claude + SSH key Lab server, common dev hosts.");
	assert.equal(defSubtitle({ ...serverCheck, machine: null, credentials: [] }, creds, null), "Uses Server check's settings: Claude Code, no credentials, common dev hosts.", "an unpinned workflow starts on the machine picked below");
});

test("the workflow editor's folded sections: each one line, opening by itself where a warning points", () => {
	const def = { ...blankDef(), machine: "m1", credentials: ["google"], untrusted_input: true, delegate: true, network: { allowlist: false, allow: [], deny: [] }, size: { cpus: 2, memory_mib: 4096 } };
	const creds = [{ name: "google", env: "GOOGLE_WORKSPACE_CLI_TOKEN", hosts: ["gmail.googleapis.com"], oauth: { scopes: ["https://www.googleapis.com/auth/gmail.send"], expires: 0 } }];
	const warn = (code: string, text: string) => ({ code, level: "warn" as const, text });
	const s = editorSummaries(def, creds, [warn("open-network", "Open net."), warn("can-send:google", "Google can send."), warn("delegates", "Starts agents.")], { m1: "studio" });
	assert.deepEqual(s, {
		machine: { text: "studio", attention: null },
		repos: { text: "An empty project", attention: null },
		credentials: { text: "google, can change things", attention: "Google can send." },
		network: { text: "Open internet", attention: "Open net." },
		size: { text: "2 CPUs, 4 GB", attention: null },
		behaviour: { text: "Reads untrusted content · may start agents", attention: "Starts agents." },
	});
	const plain = editorSummaries({ ...blankDef(), repos: ["https://github.com/acme/widget"] }, null, [], {});
	assert.equal(plain.machine.text, "Any machine that holds its credentials");
	assert.equal(plain.repos.text, "https://github.com/acme/widget");
	assert.equal(plain.credentials.text, "None");
	assert.equal(plain.size.text, "As New agent gives");
	assert.equal(plain.behaviour.text, "Trusted content only · cannot start agents");
	assert.equal(editorSummaries({ ...blankDef(), notify: true }, null, [], {}).behaviour.text, "Trusted content only · cannot start agents · notifies you when done");
	assert.equal(editorSummaries({ ...blankDef(), credentials: ["google"] }, null, [], {}).credentials.text, "google");
});

test("an agent with two ways to sign in warns only when neither is stored", () => {
	const needs = { agent: "Google Antigravity", credentials: ["antigravity", "gemini"] };
	const agy = { name: "antigravity-alice-example-com", env: "ANTIGRAVITY_OAUTH_TOKEN", hosts: ["cloudcode-pa.googleapis.com"] };
	const key = { name: "gemini", env: "GEMINI_API_KEY", hosts: ["generativelanguage.googleapis.com"] };
	assert.equal(accessSummary({ creds: [gh, agy] as never, rows: { GH_TOKEN: on("github"), ANTIGRAVITY_OAUTH_TOKEN: on(agy.name, true) }, needs }).attention, null);
	assert.equal(accessSummary({ creds: [gh, key] as never, rows: { GH_TOKEN: on("github"), GEMINI_API_KEY: on("gemini", true) }, needs }).attention, null);
	assert.equal(
		accessSummary({ creds: [gh, claude] as never, rows: { GH_TOKEN: on("github") }, needs }).attention,
		"Google Antigravity signs in with a Google Antigravity connection or a Google AI (Gemini) API key, and neither is stored on this machine.",
	);
});

test("Codex's ChatGPT connection counts as its sign-in, though each connection is a group of its own", () => {
	const needs = { agent: "Codex", credentials: ["chatgpt", "openai"] };
	const chatgpt = { name: "chatgpt-alice-example-com-codex", env: "CODEX_CHATGPT_OAUTH_TOKEN", hosts: ["api.openai.com"], connection: { provider: "chatgpt", account: "alice@example.com", label: "ChatGPT (Codex) · alice@example.com · Codex" } };
	assert.equal(accessSummary({ creds: [gh, chatgpt] as never, rows: { GH_TOKEN: on("github"), [`CODEX_CHATGPT_OAUTH_TOKEN/${chatgpt.name}`]: on(chatgpt.name, true) }, needs }).attention, null);
	assert.equal(accessSummary({ creds: [gh, claude] as never, rows: { GH_TOKEN: on("github") }, needs }).attention, "Codex signs in with a ChatGPT connection or an OpenAI API key, and neither is stored on this machine.");
});
