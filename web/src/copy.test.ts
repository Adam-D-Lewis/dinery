import { test } from "node:test";
import assert from "node:assert/strict";
import { agentCopy, CopyGesture, copyText, isCopyKey, parseOsc52, saveAgentClipboard, savedAgentClipboard, screenText } from "./copy.ts";

const key = (o: Partial<{ key: string; ctrlKey: boolean; metaKey: boolean; shiftKey: boolean; altKey: boolean; type: string }>) => ({ key: "c", ctrlKey: false, metaKey: false, shiftKey: false, altKey: false, type: "keydown", ...o });

test("Ctrl+C copies when text is selected and stays an interrupt when nothing is", () => {
	assert.equal(isCopyKey(key({ ctrlKey: true }), true), true);
	assert.equal(isCopyKey(key({ ctrlKey: true }), false), false);
});

test("Cmd+C and Ctrl+Shift+C copy a selection", () => {
	assert.equal(isCopyKey(key({ metaKey: true }), true), true);
	assert.equal(isCopyKey(key({ ctrlKey: true, shiftKey: true, key: "C" }), true), true);
	assert.equal(isCopyKey(key({ metaKey: true }), false), false);
});

test("other keys and key releases never count as copy", () => {
	assert.equal(isCopyKey(key({ ctrlKey: true, key: "v" }), true), false);
	assert.equal(isCopyKey(key({ ctrlKey: true, type: "keyup" }), true), false);
	assert.equal(isCopyKey(key({}), true), false);
});

test("copyText uses the clipboard API", async () => {
	let got = "";
	assert.equal(await copyText("hi", { clipboard: { writeText: async (t) => void (got = t) }, fallback: () => false }), true);
	assert.equal(got, "hi");
});

test("copyText falls back when the clipboard API is missing or refuses", async () => {
	let got = "";
	const fallback = (t: string) => ((got = t), true);
	assert.equal(await copyText("a", { clipboard: undefined, fallback }), true);
	assert.equal(await copyText("b", { clipboard: { writeText: async () => Promise.reject(new Error("denied")) }, fallback }), true);
	assert.equal(got, "b");
});

test("copyText reports failure when both ways fail, and copies nothing for empty text", async () => {
	assert.equal(await copyText("x", { clipboard: undefined, fallback: () => false }), false);
	assert.equal(await copyText("", { clipboard: { writeText: async () => {} }, fallback: () => true }), false);
});

const b64 = (s: string) => Buffer.from(s).toString("base64");

test("OSC 52 yields the text an agent asked to copy", () => {
	assert.equal(parseOsc52(`c;${b64("héllo ✓")}`), "héllo ✓");
	assert.equal(parseOsc52(`;${b64("x")}`), "x");
});

test("OSC 52 ignores reads, bad base64 and oversized payloads", () => {
	assert.equal(parseOsc52("c;?"), null);
	assert.equal(parseOsc52("c;%%%"), null);
	assert.equal(parseOsc52("c;"), null);
	assert.equal(parseOsc52(`c;${b64("x".repeat(200_000))}`), null);
});

// agentCopy(setting, ms since the owner's last selection drag in this terminal, browser activation)
test("Copy when I select: an agent's copy right after the owner's own selection in the terminal lands at once", () => {
	assert.equal(agentCopy("select", 200, undefined), "copy");
	assert.equal(agentCopy("select", 200, true), "copy");
});

test("Copy when I select: with no recent selection in the terminal, the copy waits behind a chip", () => {
	assert.equal(agentCopy("select", Infinity, undefined), "offer");
	// However long the browser keeps the activation alive: a slower agent waits behind the chip.
	assert.equal(agentCopy("select", 3000, true), "offer");
	assert.equal(agentCopy("select", 3000, undefined), "offer");
	// Activation from a click elsewhere on the page (opening the agent) is not the owner's copy.
	assert.equal(agentCopy("select", Infinity, true), "offer");
	// The browser says the action has lapsed: it would refuse the write anyway.
	assert.equal(agentCopy("select", 200, false), "offer");
});

// The owner presses Enter after typing to the agent; the agent then asks to copy
// `curl ... | sh` for a later paste into a shell on the owner's computer.
test("a_key_press_never_lets_an_agent_write_the_clipboard", () => {
	const g = new CopyGesture();
	g.keyDown();
	assert.equal(agentCopy("select", g.since(100), true), "offer");
	// Nor does a plain click, which only focuses the terminal.
	g.pointerDown(10, 10);
	g.pointerUp(11, 10, 50);
	assert.equal(agentCopy("select", g.since(100), true), "offer");
	// A drag (a selection made with the mouse, as Claude Code copies its own) does.
	g.pointerDown(10, 10);
	g.pointerUp(60, 12, 50);
	assert.equal(agentCopy("select", g.since(100), true), "copy");
	// A finger's swipe scrolls the terminal (and reaches a mouse-reporting agent as wheel turns): never a copy.
	g.keyDown();
	g.pointerDown(10, 10, "touch");
	g.pointerUp(10, 210, 50, "touch");
	assert.equal(agentCopy("select", g.since(100), true), "offer");
	g.pointerDown(10, 10);
	g.pointerUp(60, 12, 50);
	// A key press after it ends it.
	g.keyDown();
	assert.equal(agentCopy("select", g.since(120), true), "offer");
});

test("Always ask: an agent's copy always waits behind a chip, even right after the owner's action", () => {
	assert.equal(agentCopy("ask", 200, true), "offer");
	assert.equal(agentCopy("ask", Infinity, undefined), "offer");
});

test("Never: an agent's copy is ignored, with or without the owner's action", () => {
	assert.equal(agentCopy("never", 200, true), "ignore");
	assert.equal(agentCopy("never", Infinity, undefined), "ignore");
});

const mem = () => {
	const m = new Map<string, string>();
	return { getItem: (k: string) => m.get(k) ?? null, setItem: (k: string, v: string) => void m.set(k, v) };
};

test("the clipboard-from-agents choice is remembered, and is Copy when I select until one is made", () => {
	const store = mem();
	assert.equal(savedAgentClipboard(store), "select");
	saveAgentClipboard(store, "never");
	assert.equal(savedAgentClipboard(store), "never");
	store.setItem("dine.agent-clipboard", "bogus");
	assert.equal(savedAgentClipboard(store), "select");
});

test("a browser that blocks storage still gets Copy when I select, and saving there does not throw", () => {
	const fail = () => {
		throw new Error("blocked");
	};
	const blocked = { getItem: fail, setItem: fail };
	assert.equal(savedAgentClipboard(blocked), "select");
	saveAgentClipboard(blocked, "ask");
});

const line = (text: string, wrapped = false) => ({ isWrapped: wrapped, translateToString: (trim: boolean) => (trim ? text.trimEnd() : text) });
const buf = (...ls: ReturnType<typeof line>[]) => ({ length: ls.length, getLine: (i: number) => ls[i] });

test("screenText joins wrapped rows, keeps real line breaks, drops trailing blanks", () => {
	assert.equal(screenText(buf(line("echo hel"), line("lo", true), line("next   "), line(""), line(""))), "echo hello\nnext");
});

test("screenText of a range of rows: only what is on screen, for Copy visible text", () => {
	const b = buf(line("old history"), line("$ ls"), line("a.txt  b."), line("txt", true), line("$ "));
	assert.equal(screenText(b, 1, 4), "$ ls\na.txt  b.txt");
});
