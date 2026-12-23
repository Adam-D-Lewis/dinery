import { test } from "node:test";
import assert from "node:assert/strict";
import { activityLine, agentHeading, openOf, agentLookup, offlineText, agentKind, childRows, delegateNote, parentRow, countAgents, logoStack, matches, shares, harnessName, subtitle, fullAsk, branchNote, branchOf, changesTitle, elapsed, lineNote, nextChange, rows, servedPorts, sharedBranch, status, type Row } from "./model.ts";
import type { WorkspaceInfo } from "./types.ts";

test("a line with no agents says why; through a WebSocket gateway it names the address", () => {
	assert.deepEqual(lineNote("offline", "studio", null), { title: "Cannot reach studio", text: "dine keeps trying; agents there keep running." });
	assert.deepEqual(lineNote("offline", "10.0.0.20:7435", "10.0.0.20:7435"), {
		title: "Cannot reach 10.0.0.20:7435",
		text: "This app reaches every machine through this address. Check that this device can reach it; dine reconnects by itself.",
	});
	assert.deepEqual(lineNote("offline", "studio", "10.0.0.20:7435"), { title: "Cannot reach studio", text: "dine keeps trying through 10.0.0.20:7435; agents there keep running." });
	assert.deepEqual(lineNote("connecting", "studio", null), { title: "Connecting to studio", text: "This takes a second or two." });
	assert.deepEqual(lineNote("online", "studio", null), { title: "Nothing running here", text: "No agents on studio right now." });
});

test("an unreachable line that still shows its agents says their states are the last ones seen", () => {
	assert.deepEqual(lineNote("offline", "studio", null, true), { title: "Cannot reach studio", text: "These are the last states dine saw. dine keeps trying; agents there keep running." });
	assert.equal(lineNote("offline", "studio", "10.0.0.20:7435", true).text, "These are the last states dine saw. dine keeps trying through 10.0.0.20:7435; agents there keep running.");
});

const row = (ports: number[], browser_port: number | null, agentStatus: Row["agent"]["status"] = { state: "idle" }): Row => ({
	machine: { id: "m", name: "m", relay: "r" },
	agent: { id: "a1", harness: { kind: "claude" }, prompt: null, status: agentStatus },
	workspace: { id: "w", name: "w", state: "running", detail: null, projects: [], agents: [], ports, browser_port, policy: { network: { allowlist: false, allow: [], deny: [] }, credentials: [], mounts: [], cpus: 1, memory_mib: 512 } },
});

test("the sandbox browser's own port is not offered as a preview", () => {
	assert.deepEqual(servedPorts(row([3000, 9222], 9222)), [3000]);
	assert.deepEqual(servedPorts(row([9222], 9222)), []);
	assert.deepEqual(servedPorts(row([3000, 9222], null)), [3000, 9222]);
});

test("an exit reads exited with its code, as in dine ls: a clean one done, one with an error failed", () => {
	assert.deepEqual(status(row([], null, { state: "exited", code: 0 })), { text: "Exited (code 0)", tone: "done" });
	assert.deepEqual(status(row([], null, { state: "exited", code: 2 })), { text: "Exited (code 2)", tone: "failed" });
});

test("a failed agent sorts right after the ones that need you", () => {
	const r = (id: string, s: Row["agent"]["status"]): Row => ({ ...row([], null, s), agent: { ...row([], null, s).agent, id } });
	const d = { states: new Map([["m", { machine: { id: "m", name: "m", relay: "r" }, workspaces: [{ ...r("x", { state: "idle" }).workspace, agents: [r("a", { state: "working" }).agent, r("b", { state: "exited", code: 1 }).agent, r("c", { state: "needs_input" }).agent] }] }]]) };
	assert.deepEqual(rows(d as never).map((x) => x.agent.id), ["c", "b", "a"]);
});

const NOW = 1_800_000_000_000;
const S = 1000;
const M = 60 * S;
const H = 60 * M;
const D = 24 * H;

test("time in the current status reads in its largest whole unit", () => {
	assert.equal(elapsed(NOW - 12 * S, NOW), "12s");
	assert.equal(elapsed(NOW - (4 * M + 59 * S), NOW), "4m");
	assert.equal(elapsed(NOW - (2 * H + 30 * M), NOW), "2h");
	assert.equal(elapsed(NOW - (3 * D + 5 * H), NOW), "3d");
});

test("a start time ahead of this device's clock reads as just begun, a missing one as nothing", () => {
	assert.equal(elapsed(NOW + 5 * S, NOW), "0s");
	assert.equal(elapsed(null, NOW), null);
	assert.equal(elapsed(undefined, NOW), null);
});

test("the elapsed time redraws exactly when its label would change, and no sooner", () => {
	// Seconds tick every second; minutes at the next whole minute; hours at the next whole hour.
	assert.equal(nextChange(NOW - 12.4 * S, NOW), 0.6 * S);
	assert.equal(nextChange(NOW - (4 * M + 50 * S), NOW), 10 * S);
	assert.equal(nextChange(NOW - (2 * H + 30 * M), NOW), 30 * M);
	assert.equal(nextChange(NOW - (3 * D + 23 * H), NOW), H);
	// Each wait lands on a new label.
	const since = NOW - (59 * M + 59 * S);
	assert.notEqual(elapsed(since, NOW + nextChange(since, NOW)!), elapsed(since, NOW));
});

test("a start ahead of this device's clock waits until it is reached; nothing to show waits forever", () => {
	assert.equal(nextChange(NOW + 5 * S, NOW), 6 * S);
	assert.equal(nextChange(null, NOW), null);
});

test("the activity line is the terminal's line with its spacing tidied", () => {
	assert.equal(activityLine("  Running npm test   (12 passed)\t"), "Running npm test (12 passed)");
	assert.equal(activityLine(null), null);
	assert.equal(activityLine(undefined), null);
	assert.equal(activityLine(" \n "), null);
});

test("a long activity line is cut at a word, with an ellipsis", () => {
	const line = "Editing src/billing/invoice.rs to store every amount as integer cents instead of floats";
	const cut = activityLine(line, 40)!;
	assert.equal(cut, "Editing src/billing/invoice.rs to store…");
	assert.ok([...cut].length <= 40);
});

test("a long activity line without spaces is cut at the limit, never inside a character", () => {
	assert.equal(activityLine("a".repeat(50), 10), `${"a".repeat(9)}…`);
	assert.equal(activityLine("🙂".repeat(20), 5), "🙂🙂🙂🙂…");
});

test("the branch of an agent's project: the first project's, or what they all share", () => {
	const w = (branches?: Record<string, string>) => ({ projects: ["api", "web"], branches }) as Pick<WorkspaceInfo, "projects" | "branches">;
	assert.equal(branchOf(w({ api: "main", web: "main" })), "main");
	assert.equal(branchOf(w({ api: "feature/login", web: "main" })), "feature/login");
	assert.equal(branchOf(w({ web: "main" })), "main");
	assert.equal(branchOf(w()), null);
	assert.equal(branchOf({ projects: ["api"], branches: {} }), null);
	assert.equal(sharedBranch(w({ api: "main", web: "main" })), "main");
	assert.equal(sharedBranch(w({ api: "feature/login", web: "main" })), null);
	assert.equal(branchNote(w({ api: "main", web: "main" })), "on main");
	assert.equal(branchNote(w({ api: "feature/login", web: "main" })), "api on feature/login, web on main");
	assert.equal(branchNote(w()), "");
});

test("the Changes title says which branch the uncommitted changes are on", () => {
	assert.equal(changesTitle(12, "main"), "12 uncommitted changes on main");
	assert.equal(changesTitle(1, "main"), "1 uncommitted change on main");
	assert.equal(changesTitle(0, "main"), "No uncommitted changes on main");
	assert.equal(changesTitle(3, null), "3 uncommitted changes");
	assert.equal(changesTitle(0, null), "No uncommitted changes");
});

const shell = (w: Partial<Row["workspace"]> = {}, a: Partial<Row["agent"]> = {}): Row => {
	const r = row([], null, { state: "working" });
	return { ...r, agent: { ...r.agent, harness: { kind: "command", line: "bash -l" }, ...a }, workspace: { ...r.workspace, ...w } };
};

test("a running shell reads as a shell: no working, idle or needs-you state", () => {
	for (const s of [{ state: "working" }, { state: "idle" }, { state: "needs_input" }, { state: "starting" }] as const) {
		assert.deepEqual(status(shell({}, { status: s })), { text: "Shell", tone: "idle" });
	}
});

test("a shell that exited is closed, whatever its code; a stopped sandbox still says so", () => {
	assert.deepEqual(status(shell({}, { status: { state: "exited", code: 130 } })), { text: "Closed", tone: "done" });
	assert.deepEqual(status(shell({ state: "stopped" })), { text: "Stopped", tone: "idle" });
});

test("a shell is labelled Shell; its program and its prompt do not show", () => {
	assert.equal(subtitle(shell()), "Shell");
	assert.equal(harnessName(shell().agent), "Shell");
	assert.equal(agentKind(shell().agent), "Shell");
});

test("counts leave out shells", () => {
	assert.equal(countAgents([row([], null), shell(), row([], null)]), 2);
	assert.equal(countAgents([shell()]), 0);
});

const sandbox = (machine: string, ws: string, agents: string[], parent?: { machine: string; agent: string }): Row[] => {
	const base = row([], null);
	const workspace = { ...base.workspace, id: ws, projects: [ws], parent: parent && { ...parent, depth: 1 } };
	return agents.map((id) => ({ machine: { id: machine, name: machine, relay: "r" }, workspace, agent: { ...base.agent, id } }));
};

test("an agent's page finds the agent that started its sandbox, on whichever machine it runs", () => {
	const parent = sandbox("lab", "parent01", ["parent01", "parent01.1"]);
	const [child] = sandbox("attic", "child001", ["child001"], { machine: "lab", agent: "parent01.1" });
	const all = [...parent, child];
	assert.equal(parentRow(all, child)?.agent.id, "parent01.1");
	assert.equal(parentRow(all, parent[0]), null);
	// The same ids on another machine are other sandboxes.
	const [stray] = sandbox("attic", "child002", ["child002"], { machine: "attic", agent: "parent01.1" });
	assert.equal(parentRow([...all, stray], stray), null);
});

test("an agent's page lists the sandboxes its sandbox started, one row each", () => {
	const parent = sandbox("lab", "parent01", ["parent01", "parent01.1"]);
	const a = sandbox("attic", "child001", ["child001", "child001.1"], { machine: "lab", agent: "parent01.1" });
	const b = sandbox("lab", "child002", ["child002"], { machine: "lab", agent: "parent01" });
	const grandchild = sandbox("lab", "grand001", ["grand001"], { machine: "attic", agent: "child001" });
	const other = sandbox("lab", "other001", ["other001"]);
	const all = [...parent, ...a, ...b, ...grandchild, ...other];
	for (const r of parent) assert.deepEqual(childRows(all, r).map((c) => c.agent.id), ["child001", "child002"]);
	assert.deepEqual(childRows(all, a[0]).map((c) => c.agent.id), ["grand001"]);
	assert.deepEqual(childRows(all, other[0]), []);
});

const asked = (prompt: string | null): Row => ({ ...row([], null), agent: { ...row([], null).agent, prompt } });

test("an agent's title is the first line of its prompt, cut near 60 characters at a word; the whole prompt stays for the header", () => {
	const long = "machine-b / dine / dine architecture bug, top priority. Requirement from the user: every sandbox must boot fast";
	assert.equal(subtitle(asked(long)), "machine-b / dine / dine architecture bug, top priority.…");
	assert.ok([...subtitle(asked(long))].length <= 60);
	assert.equal(subtitle(asked("\n\n  Fix the login bug  \nThen run the tests and open a PR")), "Fix the login bug");
	assert.equal(subtitle(asked("Fix   the\tlogin bug")), "Fix the login bug");
	assert.equal(subtitle(asked("x".repeat(80))), `${"x".repeat(59)}…`);
	assert.equal(subtitle(asked("   ")), "Claude Code");
	assert.equal(subtitle(asked(null)), "Claude Code");
	assert.equal(fullAsk(asked(`${long}\nmore`)), `${long}\nmore`);
	assert.equal(fullAsk(asked(null)), "Claude Code");
});

/** A fleet as the app knows it: each machine's link and sandboxes, and whether a machine has listed the fleet. */
function fleetOf(machines: { id: string; link: "connecting" | "online" | "offline"; synced: boolean; agents?: string[]; offlineSince?: number }[], fleetKnown: boolean) {
	const states = new Map(
		machines.map((m) => {
			const w = { ...row([], null).workspace, agents: (m.agents ?? []).map((id) => ({ ...row([], null).agent, id })) };
			return [m.id, { machine: { id: m.id, name: m.id, relay: "r" }, link: m.link, reconnecting: false, downSince: null, offlineSince: m.offlineSince ?? null, error: null, synced: m.synced, workspaces: m.agents ? [w] : [] }];
		}),
	);
	return { states, fleetKnown, pending: new Map() } as unknown as Parameters<typeof agentLookup>[0];
}

test("an agent's address waits for its machine instead of falling back to the list", () => {
	// Through the gateway, the other machines are not known until the fleet is listed.
	assert.equal(agentLookup(fleetOf([{ id: "", link: "connecting", synced: false }], false), "machine-b", "a1").kind, "waiting");
	// Known but not answered yet.
	assert.equal(agentLookup(fleetOf([{ id: "machine-b", link: "connecting", synced: false }], true), "machine-b", "a1").kind, "waiting");
	// Online, but its sandboxes have not arrived yet.
	assert.equal(agentLookup(fleetOf([{ id: "machine-b", link: "online", synced: false }], true), "machine-b", "a1").kind, "waiting");
	const off = agentLookup(fleetOf([{ id: "machine-b", link: "offline", synced: false, offlineSince: 5 }], true), "machine-b", "a1");
	assert.equal(off.kind, "waiting");
	assert.equal(off.kind === "waiting" && off.machine?.offlineSince, 5);
});

test("an agent's address opens the agent once its machine lists it, and is missing only once the machine says so", () => {
	const found = agentLookup(fleetOf([{ id: "machine-b", link: "online", synced: true, agents: ["a1"] }], true), "machine-b", "a1");
	assert.equal(found.kind === "found" && found.row.agent.id, "a1");
	assert.equal(agentLookup(fleetOf([{ id: "machine-b", link: "online", synced: true, agents: ["a2"] }], true), "machine-b", "a1").kind, "missing");
	// The fleet was listed and has no such machine.
	assert.equal(agentLookup(fleetOf([{ id: "machine-a", link: "online", synced: true }], true), "machine-b", "a1").kind, "missing");
});

test("an offline machine says since when, and that dine keeps trying", () => {
	const clock = (t: number) => `t${t / 60_000}`;
	assert.equal(offlineText("machine-b", 10 * 60_000, 35 * 60_000, clock), "machine-b has not answered since t10 (25m ago). dine keeps trying.");
	assert.equal(offlineText("machine-b", null, 35 * 60_000, clock), "machine-b has not answered since this page opened. dine keeps trying.");
});

test("the agent page says whether the sandbox's agents may start agents, off when the machine does not say", () => {
	const at = (delegate?: number) => delegateNote({ ...row([], null), workspace: { ...row([], null).workspace, delegate } });
	assert.equal(at(undefined), "Cannot start agents");
	assert.equal(at(0), "Cannot start agents");
	assert.equal(at(1), "Can start agents");
	assert.equal(at(2), "Can start agents that start agents");
});

test("a stalled agent reads as stalled, not working; one dine gave up on needs you; a vanished one reads as lost", () => {
	const r = row([], null, { state: "working" });
	// Its own badge: not working, and not the same as an agent waiting for an answer.
	assert.deepEqual(status({ ...r, agent: { ...r.agent, stalled_since: 1 } }), { text: "Stalled", tone: "stalled" });
	// dine cannot see its program (the sandbox did not answer): no crash, it keeps looking.
	assert.deepEqual(status({ ...r, agent: { ...r.agent, unseen_since: 1 } }), { text: "Checking", tone: "starting" });
	const crashed = row([], null, { state: "exited", code: 137 });
	assert.deepEqual(status({ ...crashed, agent: { ...crashed.agent, note: "It crashed 3 times" } }), { text: "Needs you", tone: "needs" });
	assert.deepEqual(status(row([], null, { state: "exited", code: -1 })), { text: "Lost", tone: "failed" });
});

test("a Chrome profile sign-in is named for its profile, not for the program that idles in it", () => {
	const r = row([], null, { state: "idle" });
	const signin: Row = { ...r, agent: { ...r.agent, harness: { kind: "command", line: "exec sleep infinity" } }, workspace: { ...r.workspace, signin: "Work" } };
	assert.equal(subtitle(signin), "Sign-in: Work");
	assert.equal(fullAsk(signin), "Sign-in: Work");
});

const oneMachine = (...workspaces: WorkspaceInfo[]) => ({ states: new Map([["m", { machine: { id: "m", name: "m", relay: "r" }, workspaces }]]) }) as never;
const sb = (id: string, agents: Row["agent"][], over: Partial<WorkspaceInfo> = {}): WorkspaceInfo => ({ ...row([], null).workspace, id, name: id, projects: [id], agents, ...over });

test("a running sandbox with no agent left still lists, and counts, as one row", () => {
	const d = oneMachine(sb("api", [row([], null).agent]), sb("empty", []));
	const list = rows(d);
	assert.deepEqual(
		list.map((r) => [r.workspace.id, status(r).text]),
		[
			["api", "Idle"],
			["empty", "Running, no agent"],
		],
	);
	assert.equal(countAgents(list), 2);
});

test("a paused sandbox reads paused, with why and since when, instead of stopped; it reads resuming while it boots", () => {
	const at = (w: Partial<WorkspaceInfo>, pending?: Row["pending"]): Row => {
		const r = row([], null);
		return { ...r, workspace: { ...r.workspace, ...w }, pending };
	};
	assert.deepEqual(status(at({ state: "stopped", paused: { at_ms: NOW - 2 * H, why: "idle" } }), NOW), { text: "Paused, idle for 2h", tone: "idle" });
	assert.deepEqual(status(at({ state: "stopped", paused: { at_ms: NOW, why: "memory" } }), NOW), { text: "Paused to free memory", tone: "idle" });
	assert.deepEqual(status(at({ state: "stopped", paused: { at_ms: NOW, why: "asked" } }), NOW), { text: "Paused", tone: "idle" });
	assert.deepEqual(status(at({ state: "restarting", paused: { at_ms: NOW, why: "idle" } }), NOW), { text: "Resuming", tone: "starting" });
	assert.deepEqual(status(at({ state: "stopped", paused: { at_ms: NOW, why: "idle" } }, "start"), NOW), { text: "Resuming", tone: "starting" });
	assert.deepEqual(status(at({ state: "stopped" })), { text: "Stopped", tone: "idle" });
});

test("opening a sandbox's own row opens its shell, starts one, or starts the sandbox", () => {
	const shell = { ...row([], null).agent, id: "s:1", harness: { kind: "command" as const, line: "bash -l" } };
	const own = (w: WorkspaceInfo) => rows(oneMachine(w)).find((r) => r.sandbox)!;
	assert.deepEqual(openOf(own(sb("a", [shell]))), { kind: "agent", agent: "s:1" });
	assert.deepEqual(openOf(own(sb("a", []))), { kind: "shell" });
	assert.deepEqual(openOf(own(sb("a", [], { state: "stopped" }))), { kind: "start" });
	assert.deepEqual(openOf(own(sb("a", [], { state: "creating" }))), { kind: "none" });
	assert.deepEqual(openOf(row([], null)), { kind: "agent", agent: "a1" }, "an agent's row opens the agent");
	assert.equal(subtitle(own(sb("a", []))), "No agent in this sandbox");
	assert.equal(subtitle(own(sb("a", [shell]))), "No agent, a shell is open");});

test("a sandbox holding only shells, or only lost agents, still counts once", () => {
	const shell = { ...row([], null).agent, id: "s:1", harness: { kind: "command" as const, line: "bash -l" } };
	const lost = { ...row([], null).agent, id: "l:0", status: { state: "exited" as const, code: -1 } };
	const list = rows(oneMachine(sb("shells", [shell]), sb("lost", [lost])));
	assert.deepEqual(list.map((r) => [r.workspace.id, status(r).text]).sort(), [
		["lost", "Lost"],
		["shells", "Running, no agent"],
		["shells", "Shell"],
	]);
	assert.equal(countAgents(list), 2);
});

test("the fleet card's logos: each kind of agent once, most used first, the rest counted", () => {
	assert.deepEqual(logoStack(["claude", "codex", "claude", "kimi", "pi", "claude", "codex", "gemini", "opencode"], 4), { shown: ["claude", "codex", "gemini", "kimi"], more: 2 });
	assert.deepEqual(logoStack(["pi"], 4), { shown: ["pi"], more: 0 });
	assert.deepEqual(logoStack([], 4), { shown: [], more: 0 });
});

test("each machine's share of the agents is a whole percent, and the shares add up to 100", () => {
	assert.deepEqual(shares([7, 5, 15]), [26, 18, 56]);
	assert.deepEqual(shares([1, 1, 1]), [34, 33, 33]);
	assert.deepEqual(shares([3, 0]), [100, 0]);
	assert.deepEqual(shares([0, 0]), [0, 0]);
});

test("the table's search keeps a row when every typed word is somewhere in it, in any case and order", () => {
	const row = ["Migrate the billing tables", "api-server", "workstation", "Needs you"];
	assert.equal(matches(row, ""), true);
	assert.equal(matches(row, "  "), true);
	assert.equal(matches(row, "BILLING"), true);
	assert.equal(matches(row, "workstation migrate"), true);
	assert.equal(matches(row, "billing rack"), false);
});

const headed = (prompt: string | null, projects: string[], repos?: Record<string, string>): Row => {
	const r = row([], null);
	return { ...r, agent: { ...r.agent, prompt }, workspace: { ...r.workspace, projects, repos } };
};

test("the agent screen's heading is what the agent was asked, and its repo as owner/name with the owner for an avatar", () => {
	assert.deepEqual(agentHeading(headed("Fix the login bug", ["api"], { api: "acme/api" })), { title: "Fix the login bug", repo: { label: "acme/api", owner: "acme" } });
});

test("a repo given by its address reads as owner/name, never as the address", () => {
	const h = agentHeading(headed("Fix it", ["https://github.com/acme/widget.git"]));
	assert.deepEqual(h.repo, { label: "acme/widget", owner: "acme" });
});

test("an agent asked nothing but a repo's address is titled by its program, not the address", () => {
	assert.equal(agentHeading(headed("https://github.com/acme/widget", ["widget"])).title, "Claude Code");
	assert.equal(agentHeading(headed("  https://github.com/acme/widget  ", ["widget"])).title, "Claude Code");
});

test("a repo with no known owner reads by its name alone, and a sandbox with no project has no repo", () => {
	assert.deepEqual(agentHeading(headed("x", ["notes"])).repo, { label: "notes", owner: null });
	assert.equal(agentHeading(headed("x", [])).repo, null);
});

test("an agent given a name is listed by it; without one, by the first line of its prompt", () => {
	const named = (name: string | undefined): Row => ({ ...asked("Run the setup script and stop"), agent: { ...asked("Run the setup script and stop").agent, name } });
	assert.equal(subtitle(named("Billing fixes")), "Billing fixes");
	assert.equal(subtitle(named(undefined)), "Run the setup script and stop");
	// The whole prompt stays what it was asked.
	assert.equal(fullAsk(named("Billing fixes")), "Run the setup script and stop");
});
