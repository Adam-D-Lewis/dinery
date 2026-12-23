import { test } from "node:test";
import assert from "node:assert/strict";
import { groupRows } from "./agent-groups.ts";
import type { Bucket } from "./route.ts";

interface R {
	id: string;
	repos: string[];
	bucket: Bucket | null;
}
const row = (id: string, repos: string[], bucket: Bucket | null): R => ({ id, repos, bucket });
const group = (rows: R[]) => groupRows(rows, (r) => r.repos, (r) => r.bucket);

test("agents group by the set of repositories their sandbox holds, whatever the order or case", () => {
	const gs = group([row("a", ["acme/api"], "idle"), row("b", ["acme/web", "acme/api"], "idle"), row("c", ["Acme/API"], "idle"), row("d", ["acme/api", "acme/web"], "idle")]);
	assert.deepEqual(
		gs.map((g) => [g.repos, g.rows.map((r) => r.id)]),
		[
			[["acme/api"], ["a", "c"]],
			[["acme/api", "acme/web"], ["b", "d"]],
		],
	);
});

test("groups that need you come first, then those working, then the rest by name", () => {
	const gs = group([row("a", ["acme/zeta"], "idle"), row("b", ["acme/beta"], "working"), row("c", ["acme/omega"], "needs"), row("d", ["acme/alpha"], "stopped"), row("e", ["acme/beta"], "working"), row("f", ["acme/gamma"], "working")]);
	assert.deepEqual(
		gs.map((g) => g.repos[0]),
		["acme/omega", "acme/beta", "acme/gamma", "acme/alpha", "acme/zeta"],
	);
});

test("a group counts its agents by state; shells are listed but not counted", () => {
	const [g] = group([row("a", ["acme/api"], "working"), row("b", ["acme/api"], "needs"), row("c", ["acme/api"], "working"), row("s", ["acme/api"], null)]);
	assert.deepEqual(g.counts, { needs: 1, working: 2, idle: 0, stopped: 0 });
	assert.equal(g.rows.length, 4);
});

test("a sandbox with no repository is its own group, last", () => {
	const gs = group([row("a", [], "working"), row("b", ["acme/api"], "idle")]);
	assert.deepEqual(
		gs.map((g) => g.repos),
		[["acme/api"], []],
	);
});

test("a group name of its owner's stands in place of the repositories, whatever the case; unnamed sandboxes keep theirs", () => {
	const named: Record<string, string> = { a: "Billing", b: "billing", c: "Docs" };
	const gs = groupRows([row("a", ["work"], "idle"), row("b", ["acme/api"], "idle"), row("c", [], "idle"), row("d", ["acme/api"], "idle"), row("e", [], "idle")], (r) => r.repos, (r) => r.bucket, (r) => (named[r.id] ? { name: named[r.id] } : undefined));
	assert.deepEqual(
		gs.map((g) => [g.name ?? null, g.repos, g.rows.map((r) => r.id)]),
		[
			[null, ["acme/api"], ["d"]],
			["Billing", ["acme/api", "work"], ["a", "b"]],
			["Docs", [], ["c"]],
			[null, [], ["e"]],
		],
	);
});

test("one person's group name never gathers another person's sandboxes", () => {
	const owner: Record<string, string> = { a: "alice@example.com", b: "bob@example.com", c: "alice@example.com" };
	const gs = groupRows([row("a", ["acme/api"], "idle"), row("b", ["acme/web"], "idle"), row("c", ["acme/web"], "idle")], (r) => r.repos, (r) => r.bucket, (r) => ({ name: "Billing", owner: owner[r.id] }));
	assert.deepEqual(
		gs.map((g) => g.rows.map((r) => r.id)),
		[["a", "c"], ["b"]],
	);
});
