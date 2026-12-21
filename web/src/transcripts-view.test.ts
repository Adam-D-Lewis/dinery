import { test } from "node:test";
import assert from "node:assert/strict";
import { chatItems, entryMarkdown, harnessOf, parseChat, readLog, repoText, shownTranscripts, stepsSummary, transcriptFile, transcriptMarkdown } from "./transcripts-view.ts";
import type { ChatEntry, Transcript } from "./types";
import cases from "./transcript-md-cases.json" with { type: "json" };

const enc = (lines: object[]) => new TextEncoder().encode(lines.map((l) => JSON.stringify(l)).join("\n") + "\n");

const transcript = (id: string, updated_ms: number, more: Partial<Transcript["meta"]> = {}, deleted_ms?: number): Transcript => ({
	meta: {
		workspace: id,
		name: `work ${id}`,
		machine: "m1",
		machine_name: "box",
		projects: [{ name: "widget", repo: "https://github.com/example/widget", branch: "main" }],
		credentials: ["github"],
		agents: [{ index: 0, harness: "claude", title: `Fix ${id}`, prompt: "fix the flaky test", messages: [], final_report: "All green." }],
		artifacts: [],
		...more,
	},
	created_ms: 1,
	updated_ms,
	...(deleted_ms ? { deleted_ms } : {}),
	logs: [
		{ name: "0/chat.jsonl", size: 10 },
		{ name: "0/claude/s.jsonl", size: 20 },
	],
});

test("a chat log's lines become entries, a cut line is skipped", () => {
	const bytes = new Uint8Array([...enc([{ role: "user", kind: "text", text: "hi" }]), ...new TextEncoder().encode('{"role":"assis')]);
	assert.deepEqual(parseChat(bytes), [{ role: "user", kind: "text", text: "hi" }]);
});

test("tool calls, their output and thinking between two things said fold into one item", () => {
	const e: ChatEntry[] = [
		{ role: "user", kind: "text", text: "run the tests" },
		{ role: "assistant", kind: "thinking", text: "Run them." },
		{ role: "assistant", kind: "tool", tool: "Bash", text: "cargo test" },
		{ role: "user", kind: "result", text: "ok" },
		{ role: "assistant", kind: "tool", tool: "Read", text: "src/lib.rs" },
		{ role: "user", kind: "result", text: "fn main" },
		{ role: "assistant", kind: "text", text: "All pass." },
	];
	const items = chatItems(e);
	assert.deepEqual(
		items.map((i) => i.kind),
		["user", "steps", "assistant"],
	);
	const steps = items[1]!.kind === "steps" ? items[1]!.steps : [];
	assert.deepEqual(steps[1], { kind: "tool", tool: "Bash", input: "cargo test", output: "ok" });
	assert.equal(stepsSummary(steps), "2 tool calls: Bash, Read · thinking");
});

test("an entry is written as Markdown as the CLI writes it", () => {
	for (const c of cases) assert.equal(entryMarkdown(c.entry as ChatEntry), c.markdown, JSON.stringify(c.entry));
});

test("a transcript as Markdown names its facts, prompt, chat and messages", () => {
	const t = transcript("ws1", 5);
	t.meta.agents[0]!.messages = [{ id: 1, text: "also push it", from: "owner", queued_ms: 1, delivered_ms: 2, read_ms: 3 }];
	const md = transcriptMarkdown(t, new Map([[0, [{ role: "assistant", kind: "text", text: "Pushed." }]]]));
	assert.match(md, /^# work ws1\n/);
	assert.match(md, /- Project: widget \(https:\/\/github.com\/example\/widget\), branch `main`/);
	assert.match(md, /\*\*Prompt\*\*\n\nfix the flaky test/);
	assert.match(md, /\*\*Assistant\*\*\n\nPushed\./);
	assert.match(md, /- \(read\) also push it/);
});

test("the list filters live and deleted ones and searches prompts, reports and messages", () => {
	const live = transcript("ws1", 5);
	const gone = transcript("ws2", 9, { agents: [{ index: 0, harness: "codex", title: "Docs", prompt: "write the guide", messages: [{ id: 1, text: "use plain words", from: "owner", queued_ms: 1 }], final_report: "Wrote it." }] }, 10);
	assert.deepEqual(
		shownTranscripts([live, gone], "all", "").map((t) => t.meta.workspace),
		["ws2", "ws1"],
	);
	assert.deepEqual(
		shownTranscripts([live, gone], "deleted", "").map((t) => t.meta.workspace),
		["ws2"],
	);
	assert.deepEqual(
		shownTranscripts([live, gone], "live", "").map((t) => t.meta.workspace),
		["ws1"],
	);
	assert.deepEqual(
		shownTranscripts([live, gone], "all", "PLAIN words").map((t) => t.meta.workspace),
		["ws2"],
	);
	assert.deepEqual(
		shownTranscripts([live, gone], "all", "green box").map((t) => t.meta.workspace),
		["ws1"],
	);
	assert.equal(repoText(live), "example/widget");
	assert.deepEqual(harnessOf(gone.meta.agents[0]!), { kind: "codex" });
	assert.deepEqual(harnessOf({ ...gone.meta.agents[0]!, harness: "pi" }), { kind: "preset", id: "pi" });
	assert.equal(transcriptFile(live, "md"), "Fix-ws1-ws1.md");
});

test("a log is read whole in pieces", async () => {
	const all = new TextEncoder().encode("abcdef");
	const asked: number[] = [];
	const bytes = await readLog(async (req) => {
		asked.push(req.offset);
		const piece = all.slice(req.offset, req.offset + 4);
		return { result: "transcript_bytes", data: btoa(String.fromCharCode(...piece)), size: all.length };
	}, "ws1", "0/chat.jsonl");
	assert.equal(new TextDecoder().decode(bytes), "abcdef");
	assert.deepEqual(asked, [0, 4]);
	await assert.rejects(readLog(async () => ({ result: "error", message: "no transcript of ws1" }), "ws1", "0/chat.jsonl"), /no transcript/);
});
