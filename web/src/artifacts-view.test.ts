import { test } from "node:test";
import assert from "node:assert/strict";
import { artifactDays, downloadName, kindCounts, kindText, merged, ofRun, ofSandbox, readWhole, sizeText } from "./artifacts-view.ts";
import type { Artifact } from "./types";

const doc = (id: string, created_ms: number, more: Partial<Artifact> = {}): Artifact => ({ id, title: `Doc ${id}`, format: "markdown", size: 10, created_ms, workspace: "ws000001", agent: "ws000001", agent_title: "Report", owner: null, ...more });

test("documents from every machine are listed together, newest first, each with its machine", () => {
	const all = merged([
		["m1", [doc("a", 1), doc("c", 3)]],
		["m2", [doc("b", 2)]],
	]);
	assert.deepEqual(
		all.map((k) => [k.machine, k.artifact.id]),
		[
			["m1", "c"],
			["m2", "b"],
			["m1", "a"],
		],
	);
});

test("a sandbox's documents are those it published on its own machine", () => {
	const all = merged([
		["m1", [doc("a", 1), doc("b", 2, { workspace: "other001" })]],
		// The same sandbox id on another machine is another sandbox.
		["m2", [doc("c", 3)]],
	]);
	assert.deepEqual(ofSandbox(all, "m1", "ws000001").map((k) => k.artifact.id), ["a"]);
});

test("a run's documents are those its sandbox published; a workflow's, those of all its runs", () => {
	const all = merged([["m1", [doc("a", 1, { run: { schedule: "agent:triage", run: "r1" } }), doc("b", 2, { run: { schedule: "agent:triage", run: "r2" } }), doc("c", 3)]]]);
	assert.deepEqual(ofRun(all, "agent:triage", "r1").map((k) => k.artifact.id), ["a"]);
	assert.deepEqual(ofRun(all, "agent:triage").map((k) => k.artifact.id), ["b", "a"]);
});

test("a download is named after the document's title, with its own extension", () => {
	assert.equal(downloadName(doc("0123456789abcdef", 1, { title: "Q3 / sales: final?" }), "md"), "Q3-sales-final-0123456789abcdef.md");
	assert.equal(downloadName(doc("0123456789abcdef", 1, { title: "///" }), "html"), "document-0123456789abcdef.html");
});

test("sizes read in the unit that suits them", () => {
	assert.equal(sizeText(512), "512 B");
	assert.equal(sizeText(2048), "2.0 KiB");
	assert.equal(sizeText(3 << 20), "3.0 MiB");
});

/** A machine keeping `body` that answers reads in pieces of `piece` bytes, as dined does. */
function machine(body: Uint8Array, piece: number, versions: string[] = ["v1"]) {
	const asked: unknown[] = [];
	let n = 0;
	const ask = async (req: { op: "artifact_read"; id: string; offset: number; version?: string }) => {
		asked.push(req);
		const version = versions[Math.min(n++, versions.length - 1)];
		if (req.version && req.version !== version) return { result: "error" as const, message: "the document changed while it was read; open it again" };
		const data = Buffer.from(body.subarray(req.offset, req.offset + piece)).toString("base64");
		return { result: "artifact_bytes" as const, data, size: body.length, version };
	};
	return { ask, asked };
}

test("a document is read in pieces until all of it is there, byte for byte", async () => {
	const body = new Uint8Array(10_007).map((_, i) => i % 251);
	const m = machine(body, 4096);
	const got = await readWhole(m.ask, "0123456789abcdef");
	assert.deepEqual(got, body);
	assert.deepEqual(
		m.asked.map((r) => [(r as { offset: number }).offset, (r as { version?: string }).version]),
		[
			[0, undefined],
			[4096, "v1"],
			[8192, "v1"],
		],
	);
});

test("a document that changes while it is read is read again from the start, never spliced", async () => {
	const body = new TextEncoder().encode("x".repeat(9000));
	const m = machine(body, 4096, ["v1", "v2", "v2", "v2"]);
	assert.deepEqual(await readWhole(m.ask, "0123456789abcdef"), body);
	assert.equal((m.asked[2] as { offset: number }).offset, 0);
});

test("a machine that refuses, or stops short, is an error, not a short document", async () => {
	await assert.rejects(readWhole(async () => ({ result: "error", message: "no such document" }), "a"), /no such document/);
	await assert.rejects(readWhole(async () => ({ result: "artifact_bytes", data: "", size: 5, version: "v" }), "a"), /ended early/);
});

test("one of a document's images is read the same way, by its path", async () => {
	const body = new Uint8Array([137, 80, 78, 71]);
	const m = machine(body, 4096);
	assert.deepEqual(await readWhole(m.ask, "0123456789abcdef", "img/a.png"), body);
	assert.equal((m.asked[0] as { path?: string }).path, "img/a.png");
});

const item = (id: string, title: string, format: "markdown" | "html" | "image" | "pdf", created_ms: number, size = 10) => ({ machine: "m", artifact: { id, title, format, size, created_ms, workspace: "w", agent: null, agent_title: "a", owner: null } });

test("the artifacts page counts each kind for its tabs", () => {
	const list = [item("1", "a", "markdown", 1), item("2", "b", "html", 2), item("3", "c", "markdown", 3), item("4", "d", "pdf", 4)];
	assert.deepEqual(kindCounts(list), { all: 4, markdown: 2, html: 1, image: 0, pdf: 1 });
});

test("a PDF is named a PDF and saved as .pdf", () => {
	const pdf = item("0123456789abcdef", "Q3 report", "pdf", 1).artifact;
	assert.equal(kindText({ ...pdf, media: "application/pdf" }), "PDF");
	assert.equal(downloadName(pdf, "pdf"), "Q3-report-0123456789abcdef.pdf");
});

test("newest first groups the documents by day: today, yesterday, then each older day", () => {
	const now = new Date(2026, 11, 7, 18, 0).getTime();
	const at = (d: number, h: number) => new Date(2026, 11, d, h).getTime();
	const list = [item("1", "a", "markdown", at(7, 9)), item("2", "b", "html", at(7, 17)), item("3", "c", "markdown", at(6, 12)), item("4", "d", "html", at(2, 8)), item("5", "e", "html", at(2, 20))];
	const days = artifactDays(list, { kind: "all", sort: "newest" }, now);
	assert.deepEqual(days.map((d) => d.label.startsWith("Today") || d.label.startsWith("Yesterday") ? d.label : "older"), ["Today", "Yesterday", "older"]);
	assert.deepEqual(days.map((d) => d.items.map((k) => k.artifact.id)), [["2", "1"], ["3"], ["5", "4"]]);
	assert.deepEqual(artifactDays(list, { kind: "all", sort: "oldest" }, now).map((d) => d.items.map((k) => k.artifact.id)), [["4", "5"], ["3"], ["1", "2"]]);
});

test("a kind tab keeps only that kind, and sorting by name or size is one list with no days", () => {
	const now = new Date(2026, 11, 7, 18, 0).getTime();
	const list = [item("1", "beta", "markdown", 1, 50), item("2", "Alpha", "html", 2, 90), item("3", "gamma", "markdown", 3, 5)];
	assert.deepEqual(artifactDays(list, { kind: "markdown", sort: "newest" }, now).flatMap((d) => d.items.map((k) => k.artifact.id)), ["3", "1"]);
	const byName = artifactDays(list, { kind: "all", sort: "name" }, now);
	assert.equal(byName.length, 1);
	assert.equal(byName[0].label, "");
	assert.deepEqual(byName[0].items.map((k) => k.artifact.id), ["2", "1", "3"]);
	assert.deepEqual(artifactDays(list, { kind: "all", sort: "size" }, now)[0].items.map((k) => k.artifact.id), ["2", "1", "3"]);
	assert.deepEqual(artifactDays([], { kind: "all", sort: "newest" }, now), []);
});
