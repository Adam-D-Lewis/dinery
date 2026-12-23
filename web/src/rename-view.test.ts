import { test } from "node:test";
import assert from "node:assert/strict";
import { groupSandboxes, nameOrClear } from "./rename-view.ts";
import type { Row } from "./model.ts";

const row = (machine: string, workspace: string, agent: string): Row => ({
	machine: { id: machine, name: machine, relay: "r" },
	agent: { id: agent, harness: { kind: "claude" }, prompt: null, status: { state: "idle" } },
	workspace: { id: workspace, name: "work", state: "running", detail: null, projects: ["work"], agents: [], ports: [], browser_port: null, policy: { network: { allowlist: false, allow: [], deny: [] }, credentials: [], mounts: [], cpus: 1, memory_mib: 512 } },
});

test("a group is renamed once per sandbox in it, on its own machine, however many agents and shells it lists", () => {
	const rows = [row("m1", "w1", "a"), row("m1", "w1", "shell"), row("m2", "w1", "b"), row("m1", "w2", "c")];
	assert.deepEqual(
		groupSandboxes(rows).map((r) => `${r.machine.id}:${r.workspace.id}`),
		["m1:w1", "m2:w1", "m1:w2"],
	);
});

test("a blank name clears it; a name is sent without the spaces around it", () => {
	assert.equal(nameOrClear("   "), null);
	assert.equal(nameOrClear(""), null);
	assert.equal(nameOrClear("  Billing fixes "), "Billing fixes");
});
