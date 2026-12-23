import type { ShareWith } from "./types";
// What the Schedules screen shows: plain words and times in the schedule's
// zone. The machine decides when a schedule runs; this only displays it.

import { describe } from "./recurrence.ts";
import type { Attachment } from "./files.ts";
import type { GithubAsk, Network } from "./types";
import { NO_NETWORK, type Bare } from "./bare.ts";
import { agentFor, presetName } from "./presets.ts";
import { previewText } from "./markdown.ts";
import { repoName } from "./repos.ts";

export type When = { kind: "at"; at: number } | { kind: "cron"; expr: string };
type Harness = { kind: string; [k: string]: unknown };
/** What happens to a finished run's sandbox: deleted, the newest `n` kept, or all kept. */
export type Keep = { kind: "delete" } | { kind: "last"; n: number } | { kind: "all" };
/** What each run does: boots a new sandbox, like New agent, and starts the agent in it. */
export type Target = {
	kind: "new_sandbox";
	/** Git addresses; none is an empty project. */
	repos: string[];
	harness: Harness;
	prompt: string;
	/** Null grants the machine's defaults. */
	credentials: string[] | null;
	/** Null: the fleet machine with the most free memory when the run starts. */
	machine: string | null;
	size: { cpus: number | null; memory_mib: number | null } | null;
	keep: Keep;
	/** Which hosts each run's sandbox can reach; null or absent: the owner's default when the run starts. */
	network?: Network | null;
	/** A custom agent each run starts with exactly its settings; then only the prompt (empty: the agent's) is the schedule's. */
	agent_def?: string | null;
	/** The Chrome profiles (names) each run gets, each in a Chrome of its own. Absent: none. */
	browser_profiles?: string[];
	/** Levels of agents the run's agents may start with `dine`; absent is none. */
	delegate?: number;
	/** Each run is bare: none of the owner's agent profile (bare.ts). Absent: the full profile. */
	bare?: Bare | null;
	/** What each run may do on GitHub, besides everything in the repositories above. */
	github?: GithubAsk | null;
};
export type RunStatus = "queued" | "running" | "succeeded" | "failed" | "timed_out" | "skipped";

export interface Schedule {
	id: string;
	name: string;
	machine: string;
	target: Target;
	when: When;
	tz: string;
	paused: boolean;
	idle_wait_secs: number;
	created_ms: number;
	updated_ms: number;
	deleted: boolean;
	owner: string | null;
	/** A run may start while the last is still going; off, such a time is skipped. Absent from older machines. */
	overlap?: boolean;
	/** Files written into the run's sandbox before the prompt, which then lists their paths. */
	files?: Attachment[];
	/** Who else sees and runs it, or edits it. Absent: only its owner. */
	shared?: ShareWith[];
	/** Runs others start use its own credentials, not theirs. */
	lend_credentials?: boolean;
}

export interface Run {
	id: string;
	schedule: string;
	due: number;
	manual: boolean;
	created_ms: number;
	started_ms: number | null;
	finished_ms: number | null;
	status: RunStatus;
	agent: string | null;
	message: string | null;
	/** The agent's final answer, the Markdown it wrote, from its own transcript. Absent for an agent that keeps none dine reads, and on older runs. */
	answer?: string | null;
	/** The end of the agent's terminal: kept when there is no answer. Absent on runs recorded before it was kept. */
	output?: string | null;
	/** The machine that runs it, when not the schedule's: where its new sandbox boots. */
	machine?: string | null;
	/** Why it ran other than its schedule said, on runs of schedules from before every one booted a new sandbox. */
	note?: string | null;
	updated_ms: number;
}

/** The time zone this browser is in: the owner's. */
export function ownerZone(): string {
	try {
		return Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC";
	} catch {
		return "UTC";
	}
}

function parts(unix: number, tz: string, opts: Intl.DateTimeFormatOptions): Record<string, string> {
	const f = new Intl.DateTimeFormat("en-GB", { timeZone: tz, hourCycle: "h23", ...opts });
	return Object.fromEntries(f.formatToParts(new Date(unix * 1000)).map((p) => [p.type, p.value]));
}

function offsetAt(unix: number, tz: string): number {
	const p = parts(unix, tz, { year: "numeric", month: "numeric", day: "numeric", hour: "numeric", minute: "numeric", second: "numeric" });
	return Date.UTC(+p.year, +p.month - 1, +p.day, +p.hour, +p.minute, +p.second) / 1000 - unix;
}

/** The moment a `YYYY-MM-DDTHH:MM` wall clock reads in `tz`. */
export function zonedToUnix(local: string, tz: string): number {
	const m = /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2})/.exec(local);
	if (!m) return NaN;
	const wall = Date.UTC(+m[1], +m[2] - 1, +m[3], +m[4], +m[5]) / 1000;
	const first = wall - offsetAt(wall, tz);
	return wall - offsetAt(first, tz);
}

/** `YYYY-MM-DDTHH:MM` of a moment on the wall clock of `tz`, for a date input. */
export function unixToZoned(unix: number, tz: string): string {
	const p = parts(unix, tz, { year: "numeric", month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit" });
	return `${p.year}-${p.month}-${p.day}T${p.hour}:${p.minute}`;
}

/** "Today 15:30", "Tomorrow 09:00", else "Fri 27 Nov 09:00", on `tz`'s clock. */
export function showTime(unix: number, tz: string, now: number): string {
	const day = (u: number) => {
		const p = parts(u, tz, { year: "numeric", month: "numeric", day: "numeric" });
		return Date.UTC(+p.year, +p.month - 1, +p.day) / 86400000;
	};
	const p = parts(unix, tz, { weekday: "short", day: "numeric", month: "short", hour: "2-digit", minute: "2-digit" });
	const clock = `${p.hour}:${p.minute}`;
	const away = day(unix) - day(now);
	if (away === 0) return `Today ${clock}`;
	if (away === 1) return `Tomorrow ${clock}`;
	return `${p.weekday} ${p.day} ${p.month} ${clock}`;
}

export function whenLabel(s: Schedule): string {
	if (s.when.kind === "cron") return describe(s.when.expr);
	const p = parts(s.when.at, s.tz, { weekday: "short", day: "numeric", month: "short", year: "numeric", hour: "2-digit", minute: "2-digit" });
	return `Once, ${p.weekday} ${p.day} ${p.month} ${p.year} ${p.hour}:${p.minute}`;
}

/** A schedule's runs, newest first. */
export function runsOf(id: string, runs: Run[]): Run[] {
	return runs.filter((r) => r.schedule === id).sort((a, b) => b.created_ms - a.created_ms);
}

export type Tone = "good" | "bad" | "live" | "quiet";

/** How the newest of `runs` (newest first) went. */
export function lastResult(runs: Run[]): { text: string; tone: Tone } {
	const r = runs[0];
	if (!r) return { text: "Not run yet", tone: "quiet" };
	switch (r.status) {
		case "queued": return { text: "Waiting to start", tone: "live" };
		case "running": return { text: "Running", tone: "live" };
		case "succeeded": return { text: "Done", tone: "good" };
		case "timed_out": return { text: "Timed out", tone: "bad" };
		case "failed": return { text: r.message ? `Failed: ${r.message}` : "Failed", tone: "bad" };
		case "skipped": return { text: r.message ? r.message.charAt(0).toUpperCase() + r.message.slice(1) : "Skipped", tone: "quiet" };
	}
}

/** A run's note as a sentence, however the machine wrote it. */
export const noteText = (note: string): string => `${note.charAt(0).toUpperCase()}${note.slice(1).replace(/\.$/, "")}.`;

/** What to show of one run: how it went, why it failed, what it produced, and where it ran when not as scheduled. */
export function runDetail(r: Run): { text: string; tone: Tone; error: string | null; output: string | null; note: string | null } {
	const { text, tone } = lastResult([r]);
	const failed = r.status === "failed" || r.status === "timed_out";
	const output = r.output?.trim() ? r.output : null;
	return { text: r.status === "succeeded" && !output && !r.answer?.trim() ? "Done, no output saved" : text, tone, error: failed && r.message ? r.message : null, output, note: r.note || null };
}

/** The run's result in a line of plain text: the start of the agent's answer, else the first lines of its terminal. */
export function runPreview(r: Run): string | null {
	if (r.answer?.trim()) return previewText(r.answer) || null;
	const lines = (r.output ?? "").split("\n").map((l) => l.trim()).filter(Boolean);
	return lines.length ? lines.slice(0, 2).join(" ") : null;
}

/** How long the run took, once it started and finished: "4 min 12 s". */
export function runDuration(r: Run): string | null {
	if (r.started_ms == null || r.finished_ms == null) return null;
	const s = Math.round((r.finished_ms - r.started_ms) / 1000);
	if (s < 1) return "under a second";
	const [h, m, sec] = [Math.floor(s / 3600), Math.floor((s % 3600) / 60), s % 60];
	if (h) return m ? `${h} h ${m} min` : `${h} h`;
	if (m) return sec ? `${m} min ${sec} s` : `${m} min`;
	return `${sec} s`;
}

/** The agent a target starts, by name. */
export function agentName(t: Target): string {
	return t.harness.kind === "command" ? String(t.harness.line ?? "") : presetName(t.harness.kind === "preset" ? String(t.harness.id) : t.harness.kind);
}

/** "Claude Code on owner/repo · new sandbox, deleted after": which agent starts on what, where, and what is kept. `machine` names the target's machine. */
export function targetLine(t: Target, machine?: string, def?: string): string {
	const keepWords = t.keep.kind === "delete" ? "deleted after" : t.keep.kind === "all" ? "all kept" : `last ${t.keep.n} kept`;
	// A custom agent brings its own repositories and machine.
	if (t.agent_def) return `${def ?? t.agent_def} · new sandbox, ${keepWords}`;
	const agent = agentName(t);
	const code = t.repos.length === 0 ? "an empty project" : t.repos.length <= 2 ? t.repos.map(repoName).join(", ") : `${t.repos.length} repositories`;
	const on = t.machine ? ` on ${machine ?? t.machine}` : "";
	const keep = t.keep.kind === "delete" ? "deleted after" : t.keep.kind === "all" ? "all kept" : `last ${t.keep.n} kept`;
	return `${agent} on ${code} · new sandbox${on}, ${keep}`;
}

/** The form's fields, as New agent holds them, plus where, how big and what is kept. */
export interface SandboxFields {
	preset: { id: string; prompt: boolean } | undefined;
	command: string;
	/** Addresses picked, and the text still being typed. */
	chosen: string[];
	draft: string;
	/** The credentials switched on; null before the machine listed them (its defaults). */
	credentials: string[] | null;
	machine: string;
	memory: number | null;
	/** "delete", "all", or how many runs' sandboxes are kept. */
	keep: string;
	/** Null: each run gets the owner's default network at the time. */
	network: Network | null;
	/** Levels of agents each run's agents may start; absent or 0: none. */
	delegate?: number;
	/** The person's Chrome profiles each run gets; absent or empty: none. */
	browser?: string[];
	/** Each run is bare; then it starts no other agents. */
	bare?: Bare;
	/** What each run may do on GitHub; absent: everything, in its own repositories. */
	github?: GithubAsk;
}

/**
 * The credentials to save and what runs may do on GitHub. A schedule that
 * named none (each run gets the defaults of its time) still names none when
 * its access was left alone, its GitHub access too: asking for more of that
 * without naming a connection would open others that are off by default.
 * Nothing it says is lost while the machine has not listed its credentials. `github` is what the GitHub field asks
 * for; `conns` whether it showed, for a connection that is switched on.
 */
export function savedAccess(o: { was?: Target | null; listed: boolean; touched: boolean; bare: boolean; picked: string[]; conns: boolean; github?: GithubAsk }): Pick<SandboxFields, "credentials" | "github"> {
	const same = !o.conns || JSON.stringify(o.github ?? null) === JSON.stringify(o.was?.github ?? null);
	const keep = !o.listed || (!!o.was && o.was.credentials === null && !o.touched && !o.bare && same);
	const github = o.conns ? o.github : keep ? (o.was?.github ?? undefined) : undefined;
	return { credentials: keep ? (o.was?.credentials ?? null) : o.picked, ...(github ? { github } : {}) };
}

/** The target the schedule form saves, or what it still needs. */
export function sandboxTarget(f: SandboxFields, prompt: string): Target | string {
	if (!f.preset) return "Pick an agent.";
	if (f.preset.id === "command" && !f.command.trim()) return "Write the command to run.";
	if (!prompt.trim()) return "Write what the agent should do.";
	return {
		kind: "new_sandbox",
		repos: [...f.chosen, ...f.draft.split(/\s+/)].filter(Boolean),
		harness: agentFor(f.preset, f.command, prompt).harness,
		prompt: prompt.trim(),
		credentials: f.credentials,
		machine: f.machine === "any" ? null : f.machine,
		size: f.memory === null ? null : { cpus: null, memory_mib: f.memory },
		keep: f.keep === "delete" || f.keep === "all" ? { kind: f.keep } : { kind: "last", n: Number(f.keep) },
		// A bare run reaches nothing unless a network was chosen.
		...(f.network ? { network: f.network } : f.bare ? { network: NO_NETWORK } : {}),
		...(f.bare ? { bare: f.bare } : f.delegate ? { delegate: f.delegate } : {}),
		...(f.browser?.length ? { browser_profiles: f.browser } : {}),
		...(f.github ? { github: f.github } : {}),
	};
}

/** For the schedules page's strip: how many are active of all, and the soonest next run among the active ones. */
export function scheduleSummary(list: Schedule[], next: Record<string, number | null | undefined>): { active: number; total: number; next: number | null } {
	const active = list.filter((s) => !s.paused);
	const times = active.map((s) => next[s.id]).filter((t): t is number => typeof t === "number");
	return { active: active.length, total: list.length, next: times.length ? Math.min(...times) : null };
}
