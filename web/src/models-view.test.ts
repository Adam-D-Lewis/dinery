import { test } from "node:test";
import assert from "node:assert/strict";
import { fitOf, harnessFor, harnessProblem, modelOptions, splitModel } from "./models-view.ts";
import type { ProviderInfo } from "./types.ts";

const fireworks = (credentials: string[] = ["fireworks"]): ProviderInfo => ({
	id: "fireworks",
	name: "Fireworks",
	api: "open_ai",
	base_url: "https://api.fireworks.ai/inference/v1",
	env: "FIREWORKS_API_KEY",
	preset: "fireworks",
	credentials,
	source: "builtin",
	harnesses: ["pi"],
	models: [{ id: "accounts/fireworks/routers/deepseek-v4p1-flash-1017-ultrafast", name: "DeepSeek V4.1 Flash 1017 Ultra-fast", context: 1_000_000 }],
});
const homelab: ProviderInfo = {
	id: "homelab",
	name: "homelab",
	api: "open_ai",
	base_url: "https://llm.example.org/v1",
	credentials: [],
	source: "pi_models",
	harnesses: ["pi"],
	unavailable: "llm.example.org does not resolve on box",
	models: [{ id: "homelab-gpu", name: "homelab-gpu" }],
};
const anthropic: ProviderInfo = { ...fireworks(["claude"]), id: "anthropic", name: "Anthropic", api: "anthropic", env: "ANTHROPIC_API_KEY", preset: "anthropic", harnesses: ["claude", "pi"], models: [{ id: "claude-opus-5-5", name: "Claude Opus 5.5", context: 200_000 }] };
const NAMES = new Map([["pi", "Pi"], ["claude", "Claude Code"]]);
const ULTRA = "fireworks/accounts/fireworks/routers/deepseek-v4p1-flash-1017-ultrafast";

test("a model name splits at its first slash, as dine new --model takes it", () => {
	assert.deepEqual(splitModel(ULTRA), ["fireworks", "accounts/fireworks/routers/deepseek-v4p1-flash-1017-ultrafast"]);
	assert.equal(splitModel("claude-opus-5-5"), null);
});

test("a new agent uses the one credential that fits; a running one is granted it, by name", () => {
	assert.deepEqual(fitOf(fireworks()), { kind: "ready", credential: "fireworks" });
	assert.deepEqual(fitOf(fireworks(), ["anthropic"]), { kind: "grant", credential: "fireworks" });
	assert.deepEqual(fitOf(fireworks(), ["fireworks"]), { kind: "ready", credential: "fireworks" });
	assert.equal(fitOf(fireworks([])).kind, "missing");
	assert.deepEqual(fitOf(fireworks(["a", "b"])), { kind: "several", names: ["a", "b"] });
	assert.deepEqual(fitOf(homelab), { kind: "unavailable", why: "llm.example.org does not resolve on box" });
});

test("every model is listed under its provider, and one that cannot be used says why instead of hiding", () => {
	const opts = modelOptions([anthropic, fireworks([]), homelab]);
	assert.deepEqual(
		opts.map((o) => [o.group, o.value, !!o.disabled]),
		[
			["Anthropic", "anthropic/claude-opus-5-5", false],
			["Fireworks", ULTRA, true],
			["homelab", "homelab/homelab-gpu", true],
		],
	);
	assert.equal(opts[0].detail, "Uses credential claude · 200K context");
	assert.equal(opts[1].detail, "No FIREWORKS_API_KEY credential · 1M context");
	assert.match(opts[2].detail ?? "", /^Unavailable here: llm.example.org does not resolve on box/);
});

test("for a running agent, a model its harness cannot run points at the one that can", () => {
	const opts = modelOptions([anthropic, fireworks()], { held: ["claude"], harness: "claude", names: NAMES });
	const fw = opts.find((o) => o.value === ULTRA)!;
	assert.equal(fw.disabled, true);
	assert.match(fw.detail ?? "", /^Runs in Pi/);
	assert.equal(harnessProblem([anthropic, fireworks()], ULTRA, "claude", NAMES), "Claude Code cannot run Fireworks models; Pi can");
	assert.equal(harnessProblem([anthropic, fireworks()], "anthropic/claude-opus-5-5", "claude", NAMES), null);
});

test("choosing a model picks the agent that runs it first", () => {
	assert.equal(harnessFor([anthropic, fireworks()], ULTRA), "pi");
	assert.equal(harnessFor([anthropic, fireworks()], "anthropic/claude-opus-5-5"), "claude");
	assert.equal(harnessFor([anthropic], "groq/llama"), null);
});
