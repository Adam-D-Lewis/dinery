import { test } from "node:test";
import assert from "node:assert/strict";
import { choices, pauseOffer, resumeOnOpen, deleteAgent, deleteWarning, nextAfterDelete, paletteActions, perform, requestFor, unpushed, type Op } from "./lifecycle.ts";
import { status, type Row } from "./model.ts";
import type { ProjectChanges, WorkspaceInfo } from "./types.ts";

const policy = { network: { allowlist: false, allow: [], deny: [] }, credentials: [], mounts: [], cpus: 1, memory_mib: 512 };

function row(state: WorkspaceInfo["state"] = "running", agent: Partial<Row["agent"]> = {}, pending?: Op): Row {
	const a = { id: "w1:0", harness: { kind: "claude" as const }, prompt: null, status: { state: "working" as const }, ...agent };
	return {
		machine: { id: "m", name: "studio", relay: "r" },
		workspace: { id: "w1", name: "api", state, detail: null, projects: ["api"], agents: [a], ports: [], browser_port: null, policy },
		agent: a,
		pending,
	};
}

const ops = (r: Row, link: "online" | "offline" | "connecting" = "online") => choices(r, link).map((c) => c.op);

test("a running agent can be stopped; its sandbox stopped or deleted", () => {
	assert.deepEqual(ops(row()), ["stop_agent", "stop", "remove"]);
});

test("an agent that already exited offers no stop; a stopped or failed sandbox offers start", () => {
	assert.deepEqual(ops(row("running", { status: { state: "exited", code: 0 } })), ["stop", "remove"]);
	assert.deepEqual(ops(row("stopped")), ["start", "remove"]);
	assert.deepEqual(ops(row("failed")), ["start", "remove"]);
});

test("an agent someone stopped in a running sandbox can be started again", () => {
	const r = row("running", { status: { state: "exited", code: 143 }, stopped: true });
	assert.deepEqual(ops(r), ["start", "stop", "remove"]);
	const start = choices(r, "online").find((c) => c.op === "start")!;
	assert.equal(start.label, "Start agent");
	assert.equal(start.confirm, false);
});

test("a sandbox that is being created or restarting can only be deleted", () => {
	assert.deepEqual(ops(row("creating")), ["remove"]);
	assert.deepEqual(ops(row("restarting")), ["remove"]);
});

test("on a machine out of reach every action shows, disabled, saying why", () => {
	for (const c of choices(row(), "offline")) assert.equal(c.disabled, "Cannot reach studio. Try again when it is back.");
	for (const c of choices(row(), "connecting")) assert.equal(c.disabled, "Connecting to studio.");
	for (const c of choices(row(), "online")) assert.equal(c.disabled, null);
});

test("while one action runs, it shows as busy and the others wait", () => {
	const cs = choices(row("running", {}, "stop_agent"), "online");
	assert.deepEqual(
		cs.map((c) => [c.op, c.busy, c.disabled !== null]),
		[
			["stop_agent", true, true],
			["stop", false, true],
			["remove", false, true],
		],
	);
	assert.equal(cs[0].label, "Stopping the agent");
});

test("only stopping an agent and deleting a sandbox ask for a second press", () => {
	assert.deepEqual(
		choices(row(), "online").map((c) => [c.op, c.confirm]),
		[
			["stop_agent", true],
			["stop", false],
			["remove", true],
		],
	);
});

test("deleting a sandbox with several agents says it ends all of them", () => {
	const r = row();
	r.workspace.agents = [r.agent, { ...r.agent, id: "w1.1" }];
	assert.match(choices(r, "online").find((c) => c.op === "remove")!.detail, /both agents/);
	r.workspace.agents.push({ ...r.agent, id: "w1.2" });
	assert.match(choices(r, "online").find((c) => c.op === "remove")!.detail, /all 3 agents/);
});

test("an agent someone stopped reads as stopped, not as a failure", () => {
	assert.deepEqual(status(row("running", { status: { state: "exited", code: 143 }, stopped: true })), { text: "Stopped", tone: "idle" });
	assert.deepEqual(status(row("running", { status: { state: "exited", code: 143 } })), { text: "Exited (code 143)", tone: "failed" });
});

test("an action in flight shows in the agent's status", () => {
	assert.deepEqual(status(row("running", {}, "stop_agent")), { text: "Stopping", tone: "starting" });
	assert.deepEqual(status(row("running", {}, "stop")), { text: "Stopping", tone: "starting" });
	assert.deepEqual(status(row("running", {}, "remove")), { text: "Deleting", tone: "starting" });
	assert.deepEqual(status(row("running", {}, "pause")), { text: "Pausing", tone: "starting" });
});

test("a sandbox the machine says could pause now offers Pause, sent for the sandbox", () => {
	const r = row("running", { status: { state: "idle" } });
	const idle = { ...r, workspace: { ...r.workspace, pausable: true } };
	assert.deepEqual(ops(idle), ["stop_agent", "pause", "stop", "remove"]);
	assert.deepEqual(ops(r), ["stop_agent", "stop", "remove"], "not without the machine's word");
	assert.deepEqual(requestFor(idle, "pause"), { op: "pause", workspace: "w1" });
});

const project = (p: Partial<ProjectChanges>): ProjectChanges => ({ name: "api", branch: "main", upstream: "origin/main", ahead: 0, behind: 0, files: [], more_files: false, commits: [], ...p });
const file = (path: string) => ({ path, status: "modified" as const, from: null, added: 1, removed: 0 });
const commit = (pushed: boolean) => ({ hash: "abc", subject: "s", author: "alice", time: 0, pushed });

test("unpushed work counts commits ahead of the remote and changed files, per project", () => {
	const u = unpushed([project({ ahead: 2, files: [file("a"), file("b")] }), project({ name: "web" })]);
	assert.deepEqual(u, { commits: 2, files: 2, projects: ["api"], more: false });
});

test("a branch with no remote counts every commit not pushed anywhere", () => {
	assert.equal(unpushed([project({ upstream: null, commits: [commit(false), commit(false), commit(true)] })]).commits, 2);
});

test("a cut-off file or commit list is counted as at least that many", () => {
	assert.equal(unpushed([project({ files: [file("a")], more_files: true })]).more, true);
	assert.equal(unpushed([project({ upstream: null, commits: Array.from({ length: 20 }, () => commit(false)) })]).more, true);
	assert.equal(deleteWarning({ projects: [project({ files: [file("a")], more_files: true })] }), "Deletes more than 1 changed file in api, which is not pushed.");
});

test("the delete warning says what would be lost, in one sentence", () => {
	assert.equal(deleteWarning({ projects: [project({ ahead: 3, files: [file("a"), file("b")] })] }), "Deletes 3 unpushed commits and 2 changed files in api.");
	assert.equal(deleteWarning({ projects: [project({ ahead: 1 }), project({ name: "web", files: [file("a")] })] }), "Deletes 1 unpushed commit and 1 changed file in api and web.");
	assert.equal(deleteWarning({ projects: [project({ name: "web", files: [file("a")] })] }), "Deletes 1 changed file in web, which is not pushed.");
	assert.equal(deleteWarning({ projects: [project({})] }), "Every commit is pushed and nothing is changed.");
	assert.equal(deleteWarning({ projects: [] }), "Every commit is pushed and nothing is changed.");
});

test("while the check runs, or when it fails, the warning says so", () => {
	assert.equal(deleteWarning("checking"), "Checking for unpushed work.");
	assert.equal(deleteWarning({ error: "the sandbox is stopped; start it to read its changes" }), "Unpushed work could not be checked: the sandbox is stopped; start it to read its changes.");
});

test("perform marks the action pending until the machine answers, then says how it went", async () => {
	const pending = new Map<string, Op>();
	const seen: (Op | undefined)[] = [];
	let answer!: (r: { result: "ok" } | { result: "error"; message: string }) => void;
	const done = perform(pending, () => seen.push(pending.get("m/w1")), "m/w1", "stop", () => new Promise((r) => (answer = r)));
	assert.equal(pending.get("m/w1"), "stop");
	answer({ result: "ok" });
	assert.deepEqual(await done, { ok: true });
	assert.equal(pending.has("m/w1"), false);
	assert.deepEqual(seen, ["stop", undefined]);

	const failed = perform(pending, () => {}, "m/w1", "stop_agent", async () => ({ result: "error", message: "w1.0 did not stop: the program did not exit" }));
	assert.deepEqual(await failed, { ok: false, error: "w1.0 did not stop: the program did not exit" });
	const thrown = perform(pending, () => {}, "m/w1", "remove", async () => {
		throw new Error("the link to studio dropped");
	});
	assert.deepEqual(await thrown, { ok: false, error: "the link to studio dropped" });
	assert.equal(pending.size, 0);
});

test("the jump palette offers stopping each live agent and deleting each sandbox once, only where it can run", () => {
	const r = row();
	const second: Row = { ...r, agent: { ...r.agent, id: "w1.1" } };
	r.workspace.agents = [r.agent, second.agent];
	const done = row("running", { id: "w2", status: { state: "exited", code: 0 } });
	done.workspace = { ...done.workspace, id: "w2", projects: ["web"] };
	const away = { ...row(), machine: { id: "m2", name: "laptop", relay: "r" } };
	const links = (m: string) => (m === "m2" ? "offline" : "online") as "offline" | "online";
	assert.deepEqual(
		paletteActions([r, second, done, away], links).map((a) => [a.op, a.row.agent.id, a.row.workspace.id]),
		[
			["stop_agent", "w1:0", "w1"],
			["stop_agent", "w1.1", "w1"],
			["remove", "w1:0", "w1"],
			["remove", "w2", "w2"],
		],
	);
});

test("a shell's stop reads as closing it, and deleting counts only real agents", () => {
	const shell = row("running", { harness: { kind: "command", line: "bash -l" } });
	const stop = choices(shell, "online").find((c) => c.op === "stop_agent")!;
	assert.equal(stop.label, "Close shell");
	assert.equal(stop.ask, "Press again to close the shell");
	assert.equal(choices(row(), "online").find((c) => c.op === "stop_agent")!.ask, "Press again to stop the agent");
	const both = row();
	both.workspace.agents = [both.agent, { ...shell.agent, id: "w1:1" }];
	assert.equal(choices(both, "online").find((c) => c.op === "remove")!.detail, "Deletes its disk, projects and its agent");
});

/** `r` with more agents in its sandbox. */
function withAgents(r: Row, ...more: Partial<Row["agent"]>[]): Row {
	r.workspace.agents = [r.agent, ...more.map((m, i) => ({ ...r.agent, id: `w1:${i + 1}`, ...m }))];
	return r;
}
const bash = { harness: { kind: "command" as const, line: "bash -l" } };

test("deleting the sandbox's last agent deletes the sandbox, and says so", () => {
	const d = deleteAgent(row(), "online");
	assert.equal(d.op, "remove");
	assert.match(d.ask, /sandbox/);
	assert.match(d.label, /sandbox/);
	assert.deepEqual(requestFor(row(), d.op), { op: "remove", workspace: "w1" });
});

test("deleting one of several agents removes only that agent", () => {
	const r = withAgents(row(), {});
	const d = deleteAgent(r, "online");
	assert.equal(d.op, "remove_agent");
	assert.equal(d.ask, "Delete?");
	assert.match(d.label, /other agents stay/);
	assert.deepEqual(requestFor(r, d.op), { op: "remove_agent", agent: "w1:0" });
});

test("shells are not agents: an agent next to only shells is the last one, a shell next to an agent goes alone", () => {
	assert.equal(deleteAgent(withAgents(row(), bash), "online").op, "remove");
	const s = withAgents(row("running", bash), { harness: { kind: "claude" } });
	assert.equal(deleteAgent(s, "online").op, "remove_agent");
});

test("a delete waits while the machine is out of reach or another action runs", () => {
	assert.equal(deleteAgent(row(), "offline").disabled, "Cannot reach studio. Try again when it is back.");
	assert.equal(deleteAgent(row("running", {}, "stop"), "online").disabled, "Stopping the sandbox.");
	assert.equal(deleteAgent(row(), "online").disabled, null);
});

test("an agent being deleted reads as deleting", () => {
	assert.equal(status(row("running", {}, "remove_agent")).text, "Deleting");
});

test("after a delete the open agent's place goes to the next agent, else the one before, else nowhere", () => {
	const order = ["a", "b", "c", "d"];
	assert.equal(nextAfterDelete(order, "b", new Set(["b"])), "c");
	// Its sandbox went with it, taking its neighbours too.
	assert.equal(nextAfterDelete(order, "b", new Set(["b", "c"])), "d");
	assert.equal(nextAfterDelete(order, "d", new Set(["d"])), "c");
	assert.equal(nextAfterDelete(["a"], "a", new Set(["a"])), null);
});

test("a machine that cannot back another sandbox offers to pause its idle ones, and nothing else does", () => {
	const r = row();
	const ws = (id: string, pausable: boolean): WorkspaceInfo => ({ ...r.workspace, id, pausable });
	const list = [ws("a", true), ws("b", false), ws("c", true)];
	const refusal = "this machine cannot back another 4 GB sandbox: 54 GB of 58 GB is held by web (8 GB), api (8 GB)";
	assert.deepEqual(pauseOffer(refusal, list), { label: "Pause 2 idle sandboxes", workspaces: ["a", "c"] });
	assert.deepEqual(pauseOffer(refusal, [ws("a", true)])?.label, "Pause 1 idle sandbox");
	assert.equal(pauseOffer(refusal, [ws("b", false)]), null, "none could pause");
	assert.equal(pauseOffer("the base image could not be pulled", list), null, "not a memory refusal");
});

test("opening a paused sandbox's agent resumes it, once, while its machine answers; a stopped one waits for Start", () => {
	const paused = (pending?: Op): Row => {
		const r = row("stopped", {}, pending);
		return { ...r, workspace: { ...r.workspace, paused: { at_ms: 0, why: "idle" } } };
	};
	assert.equal(resumeOnOpen(paused(), "online"), true);
	assert.equal(resumeOnOpen(paused("start"), "online"), false, "already resuming");
	assert.equal(resumeOnOpen(paused(), "offline"), false);
	assert.equal(resumeOnOpen(row("stopped"), "online"), false, "stopped by someone: Start brings it back");
});
