import { test } from "node:test";
import assert from "node:assert/strict";
import { sectionOf } from "./side-sections.ts";

test("each screen lights the sidebar row it belongs to, and screens outside them light none", () => {
	const cases: [Parameters<typeof sectionOf>[0], boolean, ReturnType<typeof sectionOf>][] = [
		[{ name: "chat" }, false, "chat"],
		[{ name: "list" }, false, "agents"],
		[{ name: "agent", machine: "m1", agent: "a1" }, false, "agents"],
		[{ name: "changes", machine: "m1", agent: "a1" }, false, "agents"],
		[{ name: "list" }, true, "hosts"],
		[{ name: "hosts" }, false, "hosts"],
		[{ name: "network" }, false, "network"],
		[{ name: "workflows" }, false, "workflows"],
		[{ name: "workflow-run", id: "w1", run: "r1" }, false, "workflows"],
		[{ name: "artifact", id: "d1" }, false, "artifacts"],
		[{ name: "github-pr", repo: "acme/widget", number: 1 }, false, "github"],
		[{ name: "schedule-edit", id: "s1" }, false, "schedules"],
		[{ name: "new" }, false, null],
		[{ name: "profile" }, false, null],
		[{ name: "config", section: "agent-defaults" }, false, null],
	];
	for (const [view, onHost, row] of cases) assert.equal(sectionOf(view, onHost), row, JSON.stringify(view));
});
