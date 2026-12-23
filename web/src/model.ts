import type { Dine, Link, MachineState } from "./dine";
import { brandOf } from "./brand.ts";
import { presetName } from "./presets.ts";
import { repoFor } from "./repos.ts";
import type { StopInfo, Tone } from "./ui";
import type { AgentInfo, AgentStatus, MachineInfo, Paused, WorkspaceInfo } from "./types";
import type { Bucket } from "./route.ts";
import { pendingKey, type Op } from "./lifecycle.ts";
import { isShell } from "./shells.ts";

export interface Row {
	machine: MachineInfo;
	workspace: WorkspaceInfo;
	agent: AgentInfo;
	/** An action on this agent or its sandbox the machine has not answered yet. */
	pending?: Op;
	/** The sandbox itself, listed because no agent of it is (it has none, or only shells): `agent` is a stand-in named by the sandbox's id. */
	sandbox?: true;
}

/** The stand-in agent of a sandbox's own row: no program, no prompt. */
function noAgent(w: WorkspaceInfo): AgentInfo {
	return { id: w.id, harness: { kind: "command", line: "" }, prompt: null, status: { state: "exited", code: 0 } };
}

/** One sandbox's rows: one per agent and shell, and the sandbox itself when no agent is listed, so a sandbox never drops out of the list. */
function workspaceRows(d: Dine, machine: MachineInfo, w: WorkspaceInfo): Row[] {
	const out = w.agents.map((a) => rowOf(d, machine, w, a));
	if (!w.agents.some((a) => !isShell(a.harness))) out.push({ ...rowOf(d, machine, w, noAgent(w)), sandbox: true });
	return out;
}

/** A row, with the action in flight on its agent or sandbox. */
function rowOf(d: Dine, machine: MachineInfo, workspace: WorkspaceInfo, agent: AgentInfo): Row {
	const r: Row = { machine, workspace, agent };
	const p = d.pending?.get(pendingKey(machine.id, r, "stop_agent")) ?? d.pending?.get(pendingKey(machine.id, r, "stop"));
	return p ? { ...r, pending: p } : r;
}

const ORDER: Record<Tone, number> = { needs: 0, stalled: 1, failed: 2, working: 3, starting: 4, idle: 5, done: 6 };

/** The agents the list and sidebar show: every row but Chrome profile sign-ins, which are not agents. */
export function agentRows(d: Dine): Row[] {
	return rows(d).filter((r) => !r.workspace.signin);
}

export function rows(d: Dine): Row[] {
	const out: Row[] = [];
	for (const s of d.states.values()) for (const w of s.workspaces) out.push(...workspaceRows(d, s.machine, w));
	return out.sort((a, b) => ORDER[status(a).tone] - ORDER[status(b).tone] || a.agent.id.localeCompare(b.agent.id));
}

/** What opening a row does: an agent's row opens the agent; a sandbox's own row opens its first
 * shell, else a new shell while it runs, else starts it (a paused one resumes); while it boots, nothing. */
export type Open = { kind: "agent"; agent: string } | { kind: "shell" } | { kind: "start" } | { kind: "none" };

export function openOf(r: Row): Open {
	if (!r.sandbox) return { kind: "agent", agent: r.agent.id };
	const shell = r.workspace.agents.find((a) => isShell(a.harness));
	if (shell) return { kind: "agent", agent: shell.id };
	const s = r.workspace.state;
	return s === "running" ? { kind: "shell" } : s === "stopped" || s === "failed" ? { kind: "start" } : { kind: "none" };
}

/** What an agent's address shows: the agent, a wait for its machine (`machine` once it is known), or nothing, once its machine has listed its sandboxes without it or the fleet has no such machine. */
export type Lookup = { kind: "found"; row: Row } | { kind: "waiting"; machine: MachineState | null } | { kind: "missing" };

export function agentLookup(d: Dine, machine: string, agent: string): Lookup {
	const row = rows(d).find((r) => r.machine.id === machine && r.agent.id === agent);
	if (row) return { kind: "found", row };
	const s = d.states.get(machine);
	if (s) return s.synced ? { kind: "missing" } : { kind: "waiting", machine: s };
	return d.fleetKnown ? { kind: "missing" } : { kind: "waiting", machine: null };
}

/** Why and since when dine paused a sandbox: "Paused, idle for 2h", "Paused to free memory". */
export function pausedText(p: Paused, now: number): string {
	if (p.why === "idle") return `Paused, idle for ${elapsed(p.at_ms, now)}`;
	return p.why === "memory" ? "Paused to free memory" : "Paused";
}

/** What a row says about its agent, in the words the list uses. `now` dates a pause. */
export function status(r: Row, now = Date.now()): { text: string; tone: Tone } {
	const w = r.workspace;
	if (r.pending === "remove" || r.pending === "remove_agent") return { text: "Deleting", tone: "starting" };
	if (r.pending === "stop_agent" || r.pending === "stop") return { text: "Stopping", tone: "starting" };
	if (r.pending === "pause") return { text: "Pausing", tone: "starting" };
	// A paused sandbox comes back on its own when it is opened, or with Start.
	if (w.paused && (w.state === "restarting" || r.pending === "start")) return { text: "Resuming", tone: "starting" };
	if (w.state === "creating") return { text: "Starting", tone: "starting" };
	if (w.state === "restarting") return { text: "Restarting", tone: "starting" };
	if (w.state === "failed") return { text: "Failed", tone: "failed" };
	if (w.state === "stopped") return w.paused ? { text: pausedText(w.paused, now), tone: "idle" } : { text: "Stopped", tone: "idle" };
	if (r.sandbox) return { text: "Running, no agent", tone: "idle" };
	const s: AgentStatus = r.agent.status;
	// A shell has no work to report: it is open or closed.
	if (isShell(r.agent.harness)) return s.state === "exited" ? { text: "Closed", tone: "done" } : { text: "Shell", tone: "idle" };
	// dine's watchdog saw no progress: it is not working, whatever it last said.
	// dine cannot see its program now: it keeps looking, and it is no crash.
	if (r.agent.unseen_since && s.state !== "exited") return { text: "Checking", tone: "starting" };
	if (r.agent.stalled_since && s.state !== "exited") return { text: "Stalled", tone: "stalled" };
	switch (s.state) {
		case "starting":
			return { text: "Starting", tone: "starting" };
		case "working":
			return { text: "Working", tone: "working" };
		case "idle":
			return { text: "Idle", tone: "idle" };
		case "needs_input":
			return { text: "Needs you", tone: "needs" };
		case "exited":
			if (r.agent.stopped) return { text: "Stopped", tone: "idle" };
			// dine stopped restarting it: its note says why.
			if (r.agent.note) return { text: "Needs you", tone: "needs" };
			if (s.code < 0) return { text: "Lost", tone: "failed" };
			return { text: `Exited (code ${s.code})`, tone: s.code === 0 ? "done" : "failed" };
	}
}

/** The agent program in a few words; a command shows as "Command". */
export function agentKind(a: AgentInfo): string {
	if (isShell(a.harness)) return "Shell";
	return a.harness.kind === "command" ? "Command" : harnessName(a);
}

export function harnessName(a: AgentInfo): string {
	const h = a.harness;
	if (isShell(h)) return "Shell";
	if (h.kind === "command") return h.line;
	return presetName(h.kind === "preset" ? h.id : h.kind);
}

/** Whether the owner allowed this sandbox's agents to start agents with `dine`; older machines do not say, which is off. */
export function delegateNote(r: Row): string {
	const level = r.workspace.delegate ?? 0;
	return level <= 0 ? "Cannot start agents" : level === 1 ? "Can start agents" : "Can start agents that start agents";
}

/** The row of the agent that started this row's sandbox with `dine new`, when it is shown. */
export function parentRow(all: Row[], r: Row): Row | null {
	const p = r.workspace.parent;
	if (!p) return null;
	return all.find((x) => x.machine.id === p.machine && x.agent.id === p.agent) ?? null;
}

/** The first agent of each sandbox this row's sandbox started, on any machine. */
export function childRows(all: Row[], r: Row): Row[] {
	const seen = new Set<string>();
	return [...all]
		.sort((a, b) => a.agent.id.localeCompare(b.agent.id))
		.filter((x) => {
			const p = x.workspace.parent;
			if (!p || p.machine !== r.machine.id || p.agent.split(".")[0] !== r.workspace.id) return false;
			const key = `${x.machine.id}/${x.workspace.id}`;
			if (seen.has(key)) return false;
			seen.add(key);
			return true;
		})
		.sort((a, b) => a.workspace.id.localeCompare(b.workspace.id));
}

export function title(r: Row): string {
	return r.workspace.projects.join(", ") || r.workspace.name;
}

/** The agent's name wherever it is listed: the name its owner gave it, else the first line of what it was asked,
 * cut near 60 characters at a word, or what runs. `fullAsk` has the whole prompt. */
export function subtitle(r: Row): string {
	if (!r.sandbox && r.agent.name) return r.agent.name;
	return askLine(r);
}

/** What lists the agent when it has no name: the first line of what it was asked, cut near 60 characters at a word, or
 * what runs. */
export function askLine(r: Row): string {
	const ask = fullAsk(r);
	return activityLine(ask.split("\n").find((l) => l.trim()), 60) ?? ask;
}

/** Everything the agent was asked, or what runs. */
export function fullAsk(r: Row): string {
	if (r.workspace.signin) return `Sign-in: ${r.workspace.signin}`;
	if (r.sandbox) return r.workspace.agents.length ? `No agent, ${r.workspace.agents.length === 1 ? "a shell is" : `${r.workspace.agents.length} shells are`} open` : "No agent in this sandbox";
	if (isShell(r.agent.harness)) return "Shell";
	return r.agent.prompt?.trim() || harnessName(r.agent);
}

/** How many of `list` are agents: shells do not count. */
export function countAgents(list: Row[]): number {
	return list.filter((r) => !isShell(r.agent.harness)).length;
}

/** Whether every word of `q` appears in one of `fields`, ignoring case; an empty query keeps everything. */
export function matches(fields: string[], q: string): boolean {
	const text = fields.join(" ").toLowerCase();
	return q.toLowerCase().split(/\s+/).filter(Boolean).every((w) => text.includes(w));
}

/** Logos for a stack: each kind once, the most used first (ties by name), at most `max`, and how many kinds are left out. */
export function logoStack(kinds: string[], max: number): { shown: string[]; more: number } {
	const n = new Map<string, number>();
	for (const k of kinds) n.set(k, (n.get(k) ?? 0) + 1);
	const order = [...n.keys()].sort((a, b) => n.get(b)! - n.get(a)! || a.localeCompare(b));
	return { shown: order.slice(0, max), more: Math.max(0, order.length - max) };
}

/** Whole percents of `counts` that add up to 100: the largest remainders take the leftover points, earlier ones first on a tie. */
export function shares(counts: number[]): number[] {
	const total = counts.reduce((a, b) => a + b, 0);
	if (total === 0) return counts.map(() => 0);
	const exact = counts.map((c) => (c * 100) / total);
	const out = exact.map(Math.floor);
	const left = 100 - out.reduce((a, b) => a + b, 0);
	exact.map((x, i) => [x - Math.floor(x), i] as const).sort((a, b) => b[0] - a[0] || a[1] - b[1]).slice(0, left).forEach(([, i]) => out[i]++);
	return out;
}

/** Ports the agent serves, without the sandbox browser's own debugging port. */
export function servedPorts(r: Row): number[] {
	return r.workspace.ports.filter((p) => p !== r.workspace.browser_port);
}

/** How long since `since` (unix ms), in its largest whole unit: "12s", "4m", "2h", "3d".
 * Null without a start time; a start ahead of this device's clock counts as now. */
export function elapsed(since: number | null | undefined, now: number): string | null {
	if (since == null) return null;
	const s = Math.max(0, Math.floor((now - since) / 1000));
	if (s < 60) return `${s}s`;
	if (s < 3600) return `${Math.floor(s / 60)}m`;
	if (s < 86400) return `${Math.floor(s / 3600)}h`;
	return `${Math.floor(s / 86400)}d`;
}

/** Milliseconds until `elapsed(since, now)` reads differently, so a clock can
 * sleep until then instead of ticking every second. Null without a start time. */
export function nextChange(since: number | null | undefined, now: number): number | null {
	if (since == null) return null;
	const ms = now - since;
	if (ms < 0) return -ms + 1000;
	const unit = ms < 60_000 ? 1000 : ms < 3_600_000 ? 60_000 : ms < 86_400_000 ? 3_600_000 : 86_400_000;
	return unit - (ms % unit);
}

/** What the agent's terminal last said, on one tidy line of at most `max`
 * characters, cut at a word where one is near. Null when there is nothing. */
export function activityLine(text: string | null | undefined, max = 80): string | null {
	const chars = [...(text ?? "").trim().replace(/\s+/g, " ")];
	if (chars.length === 0) return null;
	if (chars.length <= max) return chars.join("");
	const space = chars.lastIndexOf(" ", max - 1);
	return `${chars.slice(0, space > max / 2 ? space : max - 1).join("")}…`;
}

/** An agent's stop, as the lines show it. `urls` are the repository addresses this device knows. */
export function stopInfo(r: Row, urls: string[]): StopInfo {
	const s = status(r);
	return {
		tone: s.tone,
		state: s.text,
		ask: subtitle(r),
		askIsCommand: !r.agent.prompt?.trim() && r.agent.harness.kind === "command",
		activity: activityLine(r.agent.activity),
		since: r.agent.since,
		repos: r.workspace.projects.map((p) => repoFor(p, urls)),
		brand: brandOf(r.agent.harness),
		kindLabel: agentKind(r.agent),
		ports: servedPorts(r),
	};
}

/** Which line colour a machine draws in: its place in the fleet. */
export function lineIndex(d: Dine, machine: string): number {
	return Math.max(0, [...d.states.keys()].indexOf(machine)) % 4;
}

/** What a line with no stops says. `gateway` is the address the app reaches
 * every machine through (a LAN-open WebSocket), or null over iroh; the
 * machine named by that address is the gateway itself. `stale` when an
 * unreachable line still shows the agents it had when last seen. */
export function lineNote(link: Link, name: string, gateway: string | null, stale = false): { title: string; text: string } {
	if (link === "connecting") return { title: `Connecting to ${name}`, text: "This takes a second or two." };
	if (link === "online") return { title: "Nothing running here", text: `No agents on ${name} right now.` };
	const title = `Cannot reach ${name}`;
	if (gateway !== null && gateway === name) return { title, text: "This app reaches every machine through this address. Check that this device can reach it; dine reconnects by itself." };
	const text = `dine keeps trying${gateway === null ? "" : ` through ${gateway}`}; agents there keep running.`;
	return { title, text: stale ? `These are the last states dine saw. ${text}` : text };
}

/** One machine's agents in the order the machine lists them, so a stop keeps its place when its state changes. */
export function machineRows(d: Dine, machine: string): Row[] {
	const s = d.states.get(machine);
	return s ? s.workspaces.flatMap((w) => w.agents.map((agent) => rowOf(d, s.machine, w, agent))) : [];
}

type Branched = Pick<WorkspaceInfo, "projects" | "branches">;

/** The branch of the agent's project: the first project's that is known. */
export function branchOf(w: Branched): string | null {
	for (const p of w.projects) if (w.branches?.[p]) return w.branches[p];
	return null;
}

/** The branch every project is on, or null when they differ or none is known. */
export function sharedBranch(w: Branched): string | null {
	const known = w.projects.map((p) => w.branches?.[p]).filter((b): b is string => !!b);
	return known.length > 0 && known.every((b) => b === known[0]) ? known[0] : null;
}

/** "on main", or "api on feature, web on main" when projects differ; empty when unknown. */
export function branchNote(w: Branched): string {
	const shared = sharedBranch(w);
	if (shared) return `on ${shared}`;
	return w.projects
		.filter((p) => w.branches?.[p])
		.map((p) => `${p} on ${w.branches![p]}`)
		.join(", ");
}

/** The Changes panel's title: how many uncommitted changes, and on which branch. */
export function changesTitle(count: number, branch: string | null): string {
	const what = count === 0 ? "No uncommitted changes" : `${count} uncommitted ${count === 1 ? "change" : "changes"}`;
	return branch ? `${what} on ${branch}` : what;
}

const hhmm = (t: number) => new Date(t).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });

/** Why an offline machine shows nothing new: since when it has been unreachable (`since`, null when never reached on this page). */
export function offlineText(name: string, since: number | null, now: number, clock: (t: number) => string = hhmm): string {
	const when = since === null ? "this page opened" : `${clock(since)} (${elapsed(since, now)} ago)`;
	return `${name} has not answered since ${when}. dine keeps trying.`;
}

/** A bare web address, with nothing else said. */
const ADDRESS = /^[a-z][a-z0-9+.-]*:\/\/\S+$|^git@\S+$/i;

/** owner/name from a repository's address ("https://github.com/acme/api.git", "git@github.com:acme/api"). */
function ownerName(address: string): string {
	return address.replace(/\.git$/, "").replace(/\/$/, "").split(/[/:]/).slice(-2).join("/");
}

/** The agent screen's heading: its title, and its first repository as owner/name (the owner for an avatar), never an
 * address. An agent asked nothing but an address is titled by its program. */
export function agentHeading(r: Row): { title: string; repo: { label: string; owner: string | null } | null } {
	const ask = subtitle(r);
	const title = ADDRESS.test(ask.trim()) ? harnessName(r.agent) : ask;
	const p = r.workspace.projects[0];
	if (p === undefined) return { title, repo: null };
	const known = r.workspace.repos?.[p] ?? (ADDRESS.test(p) ? ownerName(p) : p);
	const owner = known.includes("/") ? known.split("/")[0] : null;
	return { title, repo: { label: known, owner } };
}

/** Which filter pill an agent counts under. */
export function bucketOf(r: Row): Bucket {
	const t = status(r).tone;
	if (t === "needs" || t === "stalled") return "needs";
	if (t === "working" || t === "starting") return "working";
	if (t === "failed" || status(r).text === "Stopped") return "stopped";
	return "idle";
}

/** The state mark an agent's row shows: its bucket's, stalled and failed apart, a stopped agent as done. */
export function stateTone(r: Row): Tone {
	const st = status(r);
	const b = bucketOf(r);
	return st.tone === "stalled" ? "stalled" : b === "stopped" ? (st.tone === "failed" ? "failed" : "done") : b;
}
