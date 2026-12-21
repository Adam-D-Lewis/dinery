import { test } from "node:test";
import assert from "node:assert/strict";
import { applyPick, commandOnly, enterAction, fileLabel, isWall, primaryButton, splitFiles, suggestionOf, timeBreaks, tokenAt, unseenCount, welcomeOf, withFiles } from "./chat-compose.ts";
import type { ChatItem } from "./types";

const key = (over: Partial<{ key: string; shiftKey: boolean; isComposing: boolean; keyCode: number }> = {}) => ({ key: "Enter", shiftKey: false, isComposing: false, keyCode: 13, ...over });

test("Enter sends on a keyboard; Shift+Enter is left to the box, which makes a new line", () => {
	assert.equal(enterAction(key(), false), "send");
	assert.equal(enterAction(key({ shiftKey: true }), false), null);
	assert.equal(enterAction(key({ key: "a" }), false), null);
});

test("on a touch screen, which has no Shift, Enter makes a new line and the send button sends", () => {
	assert.equal(enterAction(key(), true), null);
});

test("Enter that confirms a word in an input method never sends half a sentence", () => {
	assert.equal(enterAction(key({ isComposing: true }), false), null);
	// Safari ends the composition before the key event and marks the key 229 instead.
	assert.equal(enterAction(key({ keyCode: 229 }), false), null);
});

test("the one button: the microphone while the box is empty, send once something is typed, stop while it works", () => {
	assert.equal(primaryButton({ typed: false, files: 0, uploading: false, working: false }), "mic");
	assert.equal(primaryButton({ typed: true, files: 0, uploading: false, working: false }), "send");
	assert.equal(primaryButton({ typed: false, files: 1, uploading: false, working: false }), "send");
	assert.equal(primaryButton({ typed: false, files: 0, uploading: false, working: true }), "stop");
	// Typing while it works queues the next message: the flow is allowed.
	assert.equal(primaryButton({ typed: true, files: 0, uploading: false, working: true }), "send");
	// No sending until every file is up.
	assert.equal(primaryButton({ typed: true, files: 1, uploading: true, working: false }), "wait");
});

test("a pasted wall of text becomes a file; a few lines stay typed", () => {
	assert.equal(isWall("fix the login bug\nthen open a PR"), false);
	assert.equal(isWall("x".repeat(1999)), false);
	assert.equal(isWall("x".repeat(2000)), true);
	assert.equal(isWall(Array.from({ length: 40 }, (_, i) => `line ${i}`).join("\n")), true);
});

test("files go after the message as a list of their paths, and come back out of it", () => {
	const text = withFiles("look at these", ["/home/dine/uploads/a.png", "/home/dine/uploads/notes.txt"]);
	assert.equal(text, "look at these\n\nAttached files:\n- /home/dine/uploads/a.png\n- /home/dine/uploads/notes.txt");
	assert.deepEqual(splitFiles(text), { text: "look at these", files: ["/home/dine/uploads/a.png", "/home/dine/uploads/notes.txt"] });
	assert.deepEqual(splitFiles(withFiles("", ["/home/dine/uploads/a.png"])), { text: "", files: ["/home/dine/uploads/a.png"] });
	assert.equal(withFiles("no files", []), "no files");
});

test("a message that only mentions attached files in passing keeps all its words", () => {
	const typed = "Attached files:\n- are in the repo\n\nwhat do you think?";
	assert.deepEqual(splitFiles(typed), { text: typed, files: [] });
});

test("the welcome greets by the time of day and the person's name, and nothing more about them", () => {
	assert.equal(welcomeOf("alice", 6), "Good morning, alice.");
	assert.equal(welcomeOf("alice", 11), "Good morning, alice.");
	assert.equal(welcomeOf("alice", 12), "Good afternoon, alice.");
	assert.equal(welcomeOf("alice", 18), "Good evening, alice.");
	assert.equal(welcomeOf("alice", 2), "Good evening, alice.");
	assert.equal(welcomeOf(null, 9), "Good morning.");
});

test("the suggestion in the empty box asks about what needs the owner first, then the running work", () => {
	assert.equal(suggestionOf({ needs: 2, working: 5 }), "What do the 2 agents waiting for me need?");
	assert.equal(suggestionOf({ needs: 1, working: 0 }), "What does the agent waiting for me need?");
	assert.equal(suggestionOf({ needs: 0, working: 3 }), "How are the 3 running agents doing?");
	assert.equal(suggestionOf({ needs: 0, working: 1 }), "How is the running agent doing?");
	assert.equal(suggestionOf({ needs: 0, working: 0 }), "status?");
});

test("a slash at the start of the box opens the commands; an @ after a space opens the agents", () => {
	assert.deepEqual(tokenAt("/sta", 4), { kind: "/", query: "sta", start: 0 });
	assert.deepEqual(tokenAt("tell @a1b", 9), { kind: "@", query: "a1b", start: 5 });
	assert.deepEqual(tokenAt("@", 1), { kind: "@", query: "", start: 0 });
	// Not a command when the slash is inside the text, nor a mention inside an address.
	assert.equal(tokenAt("see a/b", 7), null);
	assert.equal(tokenAt("mail alice@example.com", 22), null);
	// The caret past a space has left the token.
	assert.equal(tokenAt("@a1b ", 5), null);
	assert.equal(tokenAt("/status now", 11), null);
});

test("picking replaces the token with what it inserts and puts the caret after it", () => {
	assert.deepEqual(applyPick("tell @a1b to stop", { kind: "@", query: "a1b", start: 5 }, "@a1b2c3d4:0"), { text: "tell @a1b2c3d4:0 to stop", caret: 17 });
	assert.deepEqual(applyPick("tell @a1b", { kind: "@", query: "a1b", start: 5 }, "@a1b2c3d4:0"), { text: "tell @a1b2c3d4:0 ", caret: 17 });
	assert.deepEqual(applyPick("/sta", { kind: "/", query: "sta", start: 0 }, ""), { text: "", caret: 0 });
	// The rest of the word under the caret goes too.
	assert.deepEqual(applyPick("tell @a1bxyz now", { kind: "@", query: "a1b", start: 5 }, "@a1b2c3d4:0"), { text: "tell @a1b2c3d4:0 now", caret: 17 });
});

const at = (id: number, min: number, over: Partial<ChatItem> = {}): ChatItem => ({ id, rev: id, at_ms: min * 60_000, from: "orchestrator", text: "", ...over });

test("a time shows over the first message and over one that comes after a pause", () => {
	assert.deepEqual(timeBreaks([at(1, 0), at(2, 3), at(3, 20), at(4, 21)]), new Set([1, 3]));
	assert.deepEqual(timeBreaks([]), new Set());
});

test("what arrived while the owner read further up counts, but not their own messages", () => {
	const items = [at(1, 0), at(2, 1, { from: "owner" }), at(3, 2), at(4, 3, { from: "dine" })];
	assert.equal(unseenCount(items, 1), 2);
	assert.equal(unseenCount(items, 4), 0);
});

test("an attached file is shown by the name it was sent with, without the time dine put before it", () => {
	assert.equal(fileLabel("/home/dine/uploads/1797807902977-notes.txt"), "notes.txt");
	assert.equal(fileLabel("/home/dine/uploads/1797807902977-2024-report.pdf"), "2024-report.pdf");
	assert.equal(fileLabel("/srv/plain.txt"), "plain.txt");
});

test("a box holding only an action being typed has nothing to send yet", () => {
	assert.equal(commandOnly("/"), true);
	assert.equal(commandOnly("/sta"), true);
	assert.equal(commandOnly("/status now"), false);
	assert.equal(commandOnly("see a/b"), false);
	assert.equal(commandOnly("status?"), false);
});
