import { test } from "node:test";
import assert from "node:assert/strict";
import { answerable, hasPending, heading, mergedApprovals, noun, recipients, stateTone, text } from "./approvals-view.ts";
import type { Approval } from "./types";

const at = (id: string, state: Approval["state"], created_ms: number, cc?: string[]): Approval => ({
	id,
	action: { kind: "mail_send", to: ["bob@example.com"], cc, subject: "Hi", body: "Hello" },
	credential: "google-alice-gmail-send",
	account: "alice@example.com",
	state,
	created_ms,
	workspace: "a1b2c3d4",
	agent: null,
	agent_title: "Inbox",
	owner: null,
});

test("waiting actions come first, then those being sent, then the newest", () => {
	const list = mergedApprovals([
		["m1", [at("a", "done", 30), at("b", "awaiting_approval", 10)]],
		["m2", [at("c", "approved", 5), at("d", "declined", 40)]],
	]);
	assert.deepEqual(
		list.map((k) => k.approval.id),
		["b", "c", "d", "a"],
	);
	assert.equal(list[0].machine, "m1");
	assert.equal(hasPending(list), true);
	assert.equal(hasPending(list.slice(2)), false);
});

test("only a waiting action can be answered, and only by someone who may act", () => {
	assert.equal(answerable(at("a", "awaiting_approval", 1), true), true);
	assert.equal(answerable(at("a", "awaiting_approval", 1), false), false);
	assert.equal(answerable(at("a", "approved", 1), true), false);
	assert.equal(answerable(at("a", "expired", 1), true), false);
	assert.equal(stateTone("failed"), "bad");
});

test("every recipient is shown, Cc too", () => {
	assert.equal(recipients(at("a", "done", 1)), "bob@example.com");
	assert.equal(recipients(at("a", "done", 1, ["carol@example.com"])), "bob@example.com; cc carol@example.com");
});

test("a Slack message names its channel where an email names its recipients", () => {
	const a: Approval = { ...at("s", "awaiting_approval", 1), action: { kind: "slack_post", channel: "#releases", text: "Deploy done" } };
	assert.equal(recipients(a), "#releases");
	assert.equal(heading(a), "Slack message to #releases");
	assert.equal(text(a), "Deploy done");
	assert.equal(heading(at("m", "done", 1)), "Hi");
});

test("a text names its number", () => {
	const a: Approval = { ...at("t", "awaiting_approval", 1), action: { kind: "sms_send", to: "+447700900123", text: "Late" } };
	assert.equal(recipients(a), "+447700900123");
	assert.equal(heading(a), "Text to +447700900123");
	assert.equal(noun(a), "text");
	assert.equal(text(a), "Late");
});
