import { test } from "node:test";
import assert from "node:assert/strict";
import { draftOf, keyChoices, modelIds, providerLine, type ProviderForm } from "./providers-view.ts";
import type { CredInfo, ProviderInfo } from "./types.ts";

const form = (f: Partial<ProviderForm> = {}): ProviderForm => ({ id: "lab", name: "Lab", baseUrl: "https://llm.lan.example.com/v1", api: "open_ai", env: "", models: "gpu-big, gpu-small\ngpu-big", ...f });
const cred = (name: string, env: string, hosts: string[]): CredInfo => ({ name, env, hosts }) as CredInfo;

test("typed models are one per word or comma, each once", () => {
	assert.deepEqual(modelIds(" a, b\n\nc a "), ["a", "b", "c"]);
});

test("a form becomes the provider dined keeps, or says what is wrong in words", () => {
	assert.deepEqual(draftOf(form()), { id: "lab", name: "Lab", api: "open_ai", base_url: "https://llm.lan.example.com/v1", models: [{ id: "gpu-big", name: "gpu-big" }, { id: "gpu-small", name: "gpu-small" }] });
	assert.deepEqual(draftOf(form({ env: "LAB_KEY" })).valueOf(), { ...(draftOf(form()) as object), env: "LAB_KEY" });
	assert.equal((draftOf(form({ id: "Lab Box" })) as { error: string }).error, "The id takes a-z, 0-9 and -.");
	assert.equal((draftOf(form({ baseUrl: "llm.lan.example.com" })) as { error: string }).error, "The base URL starts with https:// or http://.");
	assert.equal((draftOf(form({ models: " " })) as { error: string }).error, "Fetch its models or type at least one.");
	assert.equal((draftOf(form({ id: "fireworks" }), ["fireworks"]) as { error: string }).error, "fireworks is built in; choose another id.");
});

test("only credentials whose hosts include the base URL's are offered as its key", () => {
	const creds = [cred("lab", "LAB_KEY", ["llm.lan.example.com"]), cred("fireworks", "FIREWORKS_API_KEY", ["api.fireworks.ai"]), cred("wild", "W_KEY", ["*.lan.example.com"])];
	assert.deepEqual(
		keyChoices(creds, "https://llm.lan.example.com/v1").map((o) => o.value),
		["", "LAB_KEY", "W_KEY"],
	);
	assert.deepEqual(keyChoices(creds, "not a url").map((o) => o.value), [""]);
});

test("a provider's line says its host, its models and its key", () => {
	const p = { id: "homelab", name: "homelab", api: "open_ai", base_url: "https://llm.lan.example.com/v1", credentials: [], source: "pi_models", harnesses: ["pi"], models: [{ id: "a", name: "a" }] } as ProviderInfo;
	assert.equal(providerLine(p), "llm.lan.example.com · 1 model · no key · from Pi models.json");
	assert.equal(providerLine({ ...p, env: "LAB_KEY", credentials: ["lab"], source: "added", models: [p.models[0], p.models[0]] }), "llm.lan.example.com · 2 models · credential lab");
	assert.equal(providerLine({ ...p, env: "LAB_KEY", credentials: [] }), "llm.lan.example.com · 1 model · no LAB_KEY credential · from Pi models.json");
});
