// Stopping an agent, and stopping, starting or deleting its sandbox: which
// of these a row offers, what each says, and what a delete would lose.

import type { Link } from "./dine";
import type { Row } from "./model";
import type { ProjectChanges, Request, Response, WorkspaceInfo } from "./types";
import { plural } from "./changes-view.ts";
import { isShell } from "./shells.ts";

export type Op = "stop_agent" | "stop" | "start" | "pause" | "remove" | "remove_agent";

export interface Choice {
	op: Op;
	label: string;
	detail: string;
	/** Asks for a second press: it ends a process or deletes files. */
	confirm: boolean;
	/** What the armed button says; null when it needs no second press. */
	ask: string | null;
	/** Why it cannot run now, or null. */
	disabled: string | null;
	/** This one is running. */
	busy: boolean;
}

const BUSY: Record<Op, string> = { stop_agent: "Stopping the agent", stop: "Stopping the sandbox", pause: "Pausing the sandbox", start: "Starting", remove: "Deleting the sandbox", remove_agent: "Deleting the agent" };

const perAgent = (op: Op): op is "stop_agent" | "remove_agent" => op === "stop_agent" || op === "remove_agent";

/** Where an action in flight is remembered: per agent for stopping or deleting one, per sandbox for the rest. */
export function pendingKey(machine: string, row: { workspace: { id: string }; agent: { id: string } }, op: Op): string {
	return perAgent(op) ? `agent:${machine}/${row.agent.id}` : `sandbox:${machine}/${row.workspace.id}`;
}

/** The request that runs `op` on the row's agent or sandbox. */
export function requestFor(row: Row, op: Op): Request {
	return perAgent(op) ? { op, agent: row.agent.id } : { op, workspace: row.workspace.id };
}

/** Why nothing can run on the row now (its machine is away, or another action runs), or null. */
function blocked(r: Row, link: Link): string | null {
	const away = link === "offline" ? `Cannot reach ${r.machine.name}. Try again when it is back.` : link === "connecting" ? `Connecting to ${r.machine.name}.` : null;
	return away ?? (r.pending ? `${BUSY[r.pending]}.` : null);
}

/** Deleting the row's agent: alone, or with its sandbox when no other agent is left in it (shells are not agents). */
export function deleteAgent(r: Row, link: Link): { op: "remove" | "remove_agent"; label: string; ask: string; disabled: string | null } {
	const last = !r.workspace.agents.some((a) => a.id !== r.agent.id && !isShell(a.harness));
	const what = isShell(r.agent.harness) ? "shell" : "agent";
	return last
		? { op: "remove", label: `Delete this ${what} and its sandbox: the sandbox's disk, projects and shells go too`, ask: "Delete sandbox too?", disabled: blocked(r, link) }
		: { op: "remove_agent", label: `Delete this ${what}; the sandbox and its other agents stay`, ask: "Delete?", disabled: blocked(r, link) };
}

/** Which of `order` to show once `key` is deleted and `gone` (it, and its sandbox's rows when that went too) left: the next one, else the one before, else none. */
export function nextAfterDelete(order: readonly string[], key: string, gone: ReadonlySet<string>): string | null {
	const at = order.indexOf(key);
	const left = (xs: readonly string[]) => xs.find((k) => !gone.has(k)) ?? null;
	return left(order.slice(at + 1)) ?? left(order.slice(0, Math.max(at, 0)).reverse());
}

/** The actions a row offers, in menu order. `link` is its machine's. */
export function choices(r: Row, link: Link): Choice[] {
	const w = r.workspace;
	const live = r.agent.status.state !== "exited";
	const shell = isShell(r.agent.harness);
	const others = w.agents.length - 1;
	// Shells are not agents: the count in "both agents" leaves them out.
	const agents = w.agents.filter((a) => !isShell(a.harness)).length;
	const everyone = agents === 0 ? "its shells" : agents === 1 ? "its agent" : agents === 2 ? "both agents" : `all ${agents} agents`;
	const list: Omit<Choice, "disabled" | "busy">[] = [];
	if (w.state === "running" && live && shell) list.push({ op: "stop_agent", label: "Close shell", detail: "Ends this shell; the sandbox and its agents keep running", confirm: true, ask: "Press again to close the shell" });
	else if (w.state === "running" && live) list.push({ op: "stop_agent", label: "Stop agent", detail: others ? "Ends this agent; the sandbox and the other agents keep running" : "Ends the agent; the sandbox and its files stay", confirm: true, ask: "Press again to stop the agent" });
	if (w.state === "running" && !live && r.agent.stopped) list.push({ op: "start", label: "Start agent", detail: "Starts it again in its own conversation", confirm: false, ask: null });
	if (w.state === "running" && w.pausable) list.push({ op: "pause", label: "Pause sandbox", detail: "Gives its memory back; it comes back on its own when it is opened or messaged", confirm: false, ask: null });
	if (w.state === "running") list.push({ op: "stop", label: "Stop sandbox", detail: "Shuts it down; Start brings the agents back where they were", confirm: false, ask: null });
	if (w.state === "stopped" || w.state === "failed") list.push({ op: "start", label: "Start sandbox", detail: "Boots it and resumes its agents", confirm: false, ask: null });
	list.push({ op: "remove", label: "Delete sandbox", detail: `Deletes its disk, projects and ${everyone}`, confirm: true, ask: "Press again to delete" });
	return list.map((c) => {
		const busy = r.pending === c.op;
		return { ...c, label: busy ? BUSY[c.op] : c.label, busy, disabled: blocked(r, link) };
	});
}

/** What the jump palette offers besides opening: stop each live agent, then delete each
 * sandbox once. Only actions that can run now; `linkOf` gives a machine's link. */
export function paletteActions(rows: Row[], linkOf: (machine: string) => Link): (Choice & { row: Row })[] {
	const all = rows.flatMap((row) => choices(row, linkOf(row.machine.id)).map((c) => ({ ...c, row })));
	const ready = all.filter((c) => c.disabled === null);
	const seen = new Set<string>();
	const removes = ready.filter((c) => c.op === "remove" && !seen.has(pendingKey(c.row.machine.id, c.row, "remove")) && !!seen.add(pendingKey(c.row.machine.id, c.row, "remove")));
	return [...ready.filter((c) => c.op === "stop_agent"), ...removes];
}

/** Whether opening the row's agent should resume its sandbox: dine paused it, its machine answers, and nothing runs on it yet. */
export function resumeOnOpen(r: Row, link: Link): boolean {
	return r.workspace.state === "stopped" && !!r.workspace.paused && link === "online" && !r.pending;
}

/** The machine refused a sandbox for want of memory: its message says it "cannot back" one, and names what holds the memory. */
export const outOfMemory = (error: string) => error.includes("cannot back");

/** When the machine refused a sandbox for want of memory (its message says it "cannot back" one), the
 * idle sandboxes on it that could pause to make room, and what the button says; null otherwise. */
export function pauseOffer(error: string, workspaces: WorkspaceInfo[]): { label: string; workspaces: string[] } | null {
	if (!outOfMemory(error)) return null;
	const ids = workspaces.filter((w) => w.pausable).map((w) => w.id);
	if (ids.length === 0) return null;
	return { label: `Pause ${ids.length} idle ${ids.length === 1 ? "sandbox" : "sandboxes"}`, workspaces: ids };
}

/** What a sandbox holds that no remote has: commits not pushed and changed files. */
export function unpushed(projects: ProjectChanges[]): { commits: number; files: number; projects: string[]; more: boolean } {
	let commits = 0;
	let files = 0;
	let more = false;
	const names: string[] = [];
	for (const p of projects) {
		const listed = p.commits.filter((c) => !c.pushed).length;
		const c = p.upstream ? p.ahead : listed;
		// Without a remote only the newest commits are listed; all of them unpushed means maybe more.
		more ||= p.more_files || (!p.upstream && listed > 0 && listed === p.commits.length && listed >= 20);
		commits += c;
		files += p.files.length;
		if (c + p.files.length > 0) names.push(p.name);
	}
	return { commits, files, projects: names, more };
}

/** The warning under an armed Delete: what it would lose, while it checks, or that it could not. */
export function deleteWarning(check: "checking" | { projects: ProjectChanges[] } | { error: string }): string {
	if (check === "checking") return "Checking for unpushed work.";
	if ("error" in check) return `Unpushed work could not be checked: ${check.error.trim().replace(/[.!?]$/, "")}.`;
	const u = unpushed(check.projects);
	if (u.commits + u.files === 0) return "Every commit is pushed and nothing is changed.";
	const at = u.more ? "more than " : "";
	const where = u.projects.length > 1 ? `${u.projects.slice(0, -1).join(", ")} and ${u.projects.at(-1)}` : u.projects[0];
	const parts = [u.commits && `${at}${plural(u.commits, "unpushed commit", "unpushed commits")}`, u.files && `${u.commits ? "" : at}${plural(u.files, "changed file", "changed files")}`].filter(Boolean);
	return `Deletes ${parts.join(" and ")} in ${where}${u.commits ? "" : ", which is not pushed"}.`;
}

/** Runs an action with `key` marked pending until the machine answers. */
export async function perform(pending: Map<string, Op>, emit: () => void, key: string, op: Op, send: () => Promise<Response>): Promise<{ ok: true } | { ok: false; error: string }> {
	pending.set(key, op);
	emit();
	try {
		const r = await send();
		return r.result === "error" ? { ok: false, error: r.message } : { ok: true };
	} catch (e) {
		return { ok: false, error: e instanceof Error ? e.message : String(e) };
	} finally {
		pending.delete(key);
		emit();
	}
}
