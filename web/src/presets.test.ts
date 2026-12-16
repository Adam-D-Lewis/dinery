import { test } from "node:test";
import assert from "node:assert/strict";
import { agentFor, cannotStart, checkAlert, credentialsOff, requiredSignIn, knownPresets, lastAgent, loadPresets, rememberAgent, signInKind, startBlocker } from "./presets.ts";
import { harnessName } from "./model.ts";
import type { PresetInfo, Request, Response } from "./types";

const preset = (id: string, more: Partial<PresetInfo> = {}): PresetInfo => ({
	id,
	name: id,
	vendor: "",
	install: "baked",
	warning: null,
	credential: null,
	status: "activity",
	browser: false,
	resume: false,
	prompt: true,
	ready: true,
	not_ready: null,
	...more,
});

const answering = (r: Response | Error) => async (_req: Request) => {
	if (r instanceof Error) throw r;
	return r;
};

test("an older machine that does not know the request offers Claude Code, Codex and any command", async () => {
	for (const reply of [new Error("the stream closed"), { result: "error", message: "unknown request" } as Response]) {
		const list = await loadPresets("old", answering(reply));
		assert.deepEqual(
			list.map((p) => [p.id, p.name, p.vendor]),
			[
				["claude", "Claude Code", "Anthropic"],
				["codex", "Codex", "OpenAI"],
				["command", "Any command", ""],
			],
		);
	}
});

test("a machine's own preset list is used as it sends it", async () => {
	const sent = [preset("claude", { name: "Claude Code" }), preset("pi", { name: "Pi", install: "on_demand" }), preset("command", { name: "Any command" })];
	const list = await loadPresets("new", answering({ result: "presets", presets: sent }));
	assert.deepEqual(list, sent);
});

test("agents are named by what their machine's preset list calls them, and by a built-in name before any list arrives", async () => {
	const agent = (id: string) => ({ id: "a", harness: { kind: "preset" as const, id }, prompt: null, status: { state: "idle" as const } });
	assert.equal(harnessName(agent("copilot")), "GitHub Copilot CLI");
	assert.equal(harnessName(agent("zed")), "zed");
	await loadPresets("m", answering({ result: "presets", presets: [preset("zed", { name: "Zed Agent" }), preset("copilot", { name: "Copilot CLI" })] }));
	assert.equal(harnessName(agent("zed")), "Zed Agent");
	assert.equal(harnessName(agent("copilot")), "Copilot CLI");
	assert.equal(harnessName({ ...agent("x"), harness: { kind: "claude" } }), "Claude Code");
});

test("a machine's last list is at hand without asking again, and an older machine's fallback is too", async () => {
	assert.equal(knownPresets("fresh"), null);
	const sent = [preset("claude"), preset("command")];
	await loadPresets("fresh", answering({ result: "presets", presets: sent }));
	assert.deepEqual(knownPresets("fresh"), sent);
	await loadPresets("older", answering(new Error("closed")));
	assert.deepEqual(knownPresets("older")?.map((p) => p.id), ["claude", "codex", "command"]);
});

test("Claude Code and Codex start as their own harnesses, any command as its line, the rest by preset id", () => {
	assert.deepEqual(agentFor(preset("claude"), "", "Fix it").harness, { kind: "claude" });
	assert.deepEqual(agentFor(preset("codex"), "", "Fix it").harness, { kind: "codex" });
	assert.deepEqual(agentFor(preset("pi"), "", "Fix it").harness, { kind: "preset", id: "pi" });
	assert.deepEqual(agentFor(preset("command"), "  cargo test ", "").harness, { kind: "command", line: "cargo test" });
});

test("a preset that cannot take a first prompt starts without one", () => {
	assert.equal(agentFor(preset("pi"), "", "  Fix the build ").prompt, "Fix the build");
	assert.equal(agentFor(preset("pi"), "", "  ").prompt, null);
	assert.equal(agentFor(preset("aider", { prompt: false }), "", "Fix the build").prompt, null);
});

test("a preset that is not ready cannot start, and says why; any command needs its line", () => {
	assert.equal(cannotStart(preset("pi"), ""), null);
	assert.equal(cannotStart(preset("cursor", { ready: false, not_ready: "Its sign-in is not supported yet." }), ""), "Its sign-in is not supported yet.");
	assert.equal(cannotStart(preset("cursor", { ready: false, not_ready: null }), ""), "This machine cannot start it yet.");
	assert.equal(cannotStart(preset("command"), "  "), "Type the command to run.");
	assert.equal(cannotStart(preset("command"), "make"), null);
});

test("an agent gets its own sign-in by default, not other agents' sign-ins; credentials no agent signs in with stay on", () => {
	const list = [preset("claude", { credential: "claude" }), preset("codex", { credential: "openai" }), preset("pi", { credential: "anthropic" }), preset("qwen"), preset("command")];
	const stored = ["claude", "openai", "anthropic", "github", "npm-token"].map((name) => ({ name }));
	const off = (id: string, creds = stored) => [...credentialsOff(list.find((p) => p.id === id)!, creds, list)].sort();
	assert.deepEqual(off("codex"), ["anthropic", "claude"]);
	assert.deepEqual(off("pi"), ["claude", "openai"]);
	// No sign-in of its own: every credential, as before presets.
	assert.deepEqual(off("qwen"), []);
	assert.deepEqual(off("command"), []);
	// Its own sign-in not stored: still never another agent's.
	assert.deepEqual(off("claude", stored.filter((c) => c.name !== "claude")), ["anthropic", "openai"]);
});

test("Google Antigravity keeps both of its sign-ins on and never gets Claude's", () => {
	const list = [preset("claude", { credential: "claude" }), preset("antigravity", { credential: "gemini", sign_ins: ["antigravity", "gemini"] }), preset("command")];
	const stored = [
		{ name: "claude", env: "CLAUDE_CODE_OAUTH_TOKEN" },
		{ name: "antigravity-alice-example-com", env: "ANTIGRAVITY_OAUTH_TOKEN" },
		{ name: "gemini", env: "GEMINI_API_KEY" },
		{ name: "github", env: "GH_TOKEN" },
	];
	const agy = list[1];
	assert.deepEqual([...credentialsOff(agy, stored, list)], ["claude"]);
	assert.deepEqual([...credentialsOff(list[0], stored, list)].sort(), ["antigravity-alice-example-com", "gemini"]);
	// The sign-in Access requires: the connection when stored, else the key.
	assert.equal(requiredSignIn(agy, stored), "ANTIGRAVITY_OAUTH_TOKEN");
	assert.equal(requiredSignIn(agy, stored.filter((c) => c.env !== "ANTIGRAVITY_OAUTH_TOKEN")), "GEMINI_API_KEY");
	assert.equal(requiredSignIn(list[2], stored), null);
});

test("Codex signs in with a ChatGPT connection before an OpenAI API key, keeps both on, and no other agent gets either", () => {
	// As a current machine lists them: Codex's ChatGPT connection preferred.
	const list = [preset("claude", { credential: "claude" }), preset("codex", { credential: "openai", sign_ins: ["chatgpt", "openai"] }), preset("antigravity", { credential: "gemini", sign_ins: ["antigravity", "gemini"] }), preset("command")];
	const [claude, codex, agy, command] = list;
	const chatgpt = { name: "chatgpt-alice-example-com-codex", env: "CODEX_CHATGPT_OAUTH_TOKEN" };
	const stored = [{ name: "claude", env: "CLAUDE_CODE_OAUTH_TOKEN" }, chatgpt, { name: "openai", env: "OPENAI_API_KEY" }, { name: "github", env: "GH_TOKEN" }];
	assert.deepEqual([...credentialsOff(codex, stored, list)], ["claude"]);
	assert.deepEqual([...credentialsOff(claude, stored, list)].sort(), [chatgpt.name, "openai"]);
	assert.deepEqual([...credentialsOff(agy, stored, list)].sort(), [chatgpt.name, "claude", "openai"]);
	assert.deepEqual([...credentialsOff(command, stored, list)], []);
	// The sign-in Access requires: the connection when stored, else the key; with neither, the preferred one.
	assert.equal(requiredSignIn(codex, stored), "CODEX_CHATGPT_OAUTH_TOKEN");
	assert.equal(requiredSignIn(codex, stored.filter((c) => c !== chatgpt)), "OPENAI_API_KEY");
	assert.equal(requiredSignIn(codex, [stored[3]]), "CODEX_CHATGPT_OAUTH_TOKEN");
	// A machine from before the ChatGPT sign-in lists only Codex's key.
	assert.equal(requiredSignIn(preset("codex", { credential: "openai" }), stored), "OPENAI_API_KEY");
	assert.deepEqual(signInKind("chatgpt"), { env: "CODEX_CHATGPT_OAUTH_TOKEN", label: "ChatGPT connection" });
});

test("the agent last started on this device is chosen next time; before any, Claude Code", () => {
	const store = new Map<string, string>();
	(globalThis as any).localStorage = { getItem: (k: string) => store.get(k) ?? null, setItem: (k: string, v: string) => void store.set(k, v) };
	try {
		assert.equal(lastAgent(), "claude");
		rememberAgent("pi");
		assert.equal(lastAgent(), "pi");
	} finally {
		delete (globalThis as any).localStorage;
	}
	assert.equal(lastAgent(), "claude");
});

test("Start says why it cannot start: no machine, an offline one, a list not yet in, a bad address, then the preset's own reason", () => {
	const online = { name: "machine-a", link: "online" };
	const base = { machine: online, none: "A is offline.", presets: [preset("claude")], preset: preset("claude"), command: "", repo: "" };
	assert.equal(startBlocker(base), null);
	assert.equal(startBlocker({ ...base, machine: undefined }), "A is offline.");
	assert.equal(startBlocker({ ...base, machine: { name: "machine-b", link: "offline" } }), "machine-b is offline. Pick another machine.");
	assert.equal(startBlocker({ ...base, presets: null, preset: undefined }), "Waiting for machine-a to list the agents it can start.");
	assert.equal(startBlocker({ ...base, repo: "https://example.com/a/b example.com/a/c" }), "Fix the repository address first: it needs https://.");
	assert.equal(startBlocker({ ...base, preset: preset("command") }), "Type the command to run.");
	assert.equal(startBlocker({ ...base, presets: [], preset: undefined }), "machine-a cannot start any agent yet.");
});

test("the agent form alerts only on an agent installed at first start whose checks failed, never on one in the base image", () => {
	const caveat = "Its vendor publishes no source to check it against.";
	assert.equal(checkAlert(preset("antigravity", { install: "baked", warning: caveat })), null);
	assert.equal(checkAlert(preset("claude", { install: "baked" })), null);
	assert.equal(checkAlert(preset("cursor", { install: "on_demand", warning: caveat })), caveat);
	assert.equal(checkAlert(preset("pi", { install: "on_demand" })), null);
});
