import { test } from "node:test";
import assert from "node:assert/strict";
import { addTag, changes, editRequests, replaceLabel, shownName, suggestions } from "./cred-edit-logic.ts";
import type { CredInfo } from "./types";

const cred = (over: Partial<CredInfo> = {}): CredInfo => ({ name: "aws-111122223333", id: "aws-111122223333", env: "", hosts: [], ...over }) as CredInfo;

test("a name of its own shows first, with the account as the secondary line", () => {
	assert.deepEqual(shownName(cred({ label: "aws-personal" }), "AWS 111122223333"), { title: "aws-personal", sub: "AWS 111122223333" });
	assert.deepEqual(shownName(cred(), "AWS 111122223333"), { title: "AWS 111122223333", sub: null });
	assert.deepEqual(shownName(cred({ label: "  " }), "x"), { title: "x", sub: null });
});

test("suggestions are the fleet's other tags, prefix matches first", () => {
	const all = ["client", "dev", "personal", "prod", "studio-exp", "work"];
	assert.deepEqual(suggestions("p", ["work"], all), ["personal", "prod", "studio-exp"]);
	assert.deepEqual(suggestions("", ["work", "dev"], all), ["client", "personal", "prod", "studio-exp"]);
	assert.deepEqual(suggestions("x", [], all), ["studio-exp"]);
	assert.deepEqual(suggestions("WO", [], all), ["work"]);
});

test("a typed tag is added by the machine's rule", () => {
	assert.deepEqual(addTag(["work"], " Personal "), { tags: ["work", "personal"] });
	assert.deepEqual(addTag(["work"], "work"), { tags: ["work"] });
	assert.match(addTag([], "two words").error ?? "", /one word/);
	assert.match(addTag(Array.from({ length: 16 }, (_, i) => `t${i}`), "more").error ?? "", /at most 16/);
	assert.match(addTag([], "a".repeat(33)).error ?? "", /at most 32/);
});

test("only what changed is sent", () => {
	const c = cred({ label: "aws-personal", tags: ["work"] });
	assert.deepEqual(changes(c, "aws-personal", ["work"]), {});
	assert.deepEqual(changes(c, " ", ["work"]), { label: null });
	assert.deepEqual(changes(c, "aws-work", ["work", "prod"]), { label: "aws-work", tags: ["work", "prod"] });
	assert.deepEqual(changes(cred(), "", []), {});
});

test("a pasted token is replaced in words that match its kind; what signs in again is not", () => {
	assert.equal(replaceLabel(cred({ env: "CLAUDE_CODE_OAUTH_TOKEN", hosts: ["api.anthropic.com"] })), "Replace token");
	assert.equal(replaceLabel(cred({ env: "GH_TOKEN" })), "Replace token");
	assert.equal(replaceLabel(cred({ env: "OPENAI_API_KEY" })), "Replace key");
	assert.equal(replaceLabel(cred({ env: "STRIPE_KEY" })), "Replace key");
	assert.equal(replaceLabel(cred({ env: "SMTP_PASSWORD" })), "Replace password");
	assert.equal(replaceLabel(cred({ env: "WEBHOOK_SECRET" })), "Replace secret");
	assert.equal(replaceLabel(cred({ env: "GITLAB_PAT" })), "Replace token");
	const oauth = { scopes: [], expires: 0 };
	const connection = { provider: "google", account: "alice@example.com", label: "Google", access: "", scopes: [], capabilities: [], needs_reconnect: false };
	for (const over of [{ oauth }, { connection }, { ssh: {} }, { kube: {} }, { db: {} }, { cloud: { provider: "aws" } }, { plugin: { plugin: "redis", fields: {}, secrets: ["password"] } }] as Partial<CredInfo>[]) {
		assert.equal(replaceLabel(cred({ env: "X_TOKEN", ...over })), null, JSON.stringify(over));
	}
});

test("saving sends the new value first, trimmed, then only the name and tags that changed", () => {
	const c = cred({ name: "claude", id: "claude", label: "work", tags: ["a"] });
	assert.deepEqual(editRequests(c, "work", ["a"], ""), []);
	assert.deepEqual(editRequests(c, "work", ["a"], "   "), []);
	assert.deepEqual(editRequests(c, "work", ["a"], " sk-new \n"), [{ op: "cred_set_value", name: "claude", value: "sk-new" }]);
	assert.deepEqual(editRequests(c, "home", ["a", "b"], "sk-new"), [
		{ op: "cred_set_value", name: "claude", value: "sk-new" },
		{ op: "cred_rename", name: "claude", label: "home" },
		{ op: "cred_tags", name: "claude", tags: ["a", "b"] },
	]);
	assert.deepEqual(editRequests(c, "", ["a"], ""), [{ op: "cred_rename", name: "claude" }]);
});
