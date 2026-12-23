// What the Search palette (Ctrl K) finds: every place the app can open, from
// one list of sources, ranked so the best place to go comes first. Stop and
// delete come last and are never the default, so Enter never ends work.

import type { MachineState } from "./dine";
import { status, subtitle, title, type Row } from "./model.ts";
import type { Nav } from "./route.ts";
import { SECTIONS } from "./settings-sections.ts";
import type { SideSectionId } from "./side-sections.ts";
import type { Schedule } from "./schedules-view.ts";
import { whenLabel } from "./schedules-view.ts";
import type { AgentDef, GhItem } from "./types";
import type { Kept } from "./artifacts-view.ts";
import type { Tone } from "./ui";
import { GH_LISTS, type View } from "./view.ts";
import { isBare } from "./bare.ts";

/** Where a result goes: a screen, a list in the sidebar, or an agent. */
export type Target = { view: View } | { nav: Nav } | { row: Row };

export interface Hit {
	key: string;
	/** The heading it is listed under. */
	group: string;
	label: string;
	sub: string;
	/** More words it is found by: an agent's whole prompt and id, a workflow's description. */
	terms?: string[];
	icon?: string;
	keys?: string[];
	tone?: Tone;
	side?: string;
	machine?: string;
	to?: Target;
	/** Stops or deletes something: listed last, never chosen until the person moves to it. */
	danger?: boolean;
	/** A bare agent, workflow or schedule: it wears the Bare badge. */
	bare?: boolean;
}

/** Everything the palette searches, as the app holds it. */
export interface Sources {
	rows: Row[];
	machines: MachineState[];
	workflows: AgentDef[];
	schedules: Schedule[];
	github: GhItem[];
	artifacts: Kept[];
}

const repoOf = (r: Row) => title(r);

/**
 * One source per sidebar section, and the pages and settings beside them.
 * Keyed by the sidebar's own section ids, so a new section does not compile
 * until it says how it is searched.
 */
export const SOURCES: Record<SideSectionId | "pages" | "settings", (s: Sources) => Hit[]> = {
	pages: () => [
		{ key: "new", group: "Go to", label: "New agent", sub: "Start an agent in a fresh sandbox", icon: "plus", keys: ["N"], to: { view: { name: "new" } } },
		{ key: "new-bare", group: "Go to", label: "Start a bare agent…", sub: "None of your profile, nothing granted unless chosen", terms: ["bare", "untrusted", "clean"], icon: "bare", to: { view: { name: "new", profile: "bare" } } },
		{ key: "all", group: "Go to", label: "All agents", sub: "Every agent on every host", icon: "list", to: { nav: { kind: "all" } } },
		{ key: "needs", group: "Go to", label: "Needs you", sub: "Agents waiting for an answer", icon: "list", to: { nav: { kind: "needs" } } },
		{ key: "profile", group: "Go to", label: "Profile", sub: "You, your devices, theme and sign out", icon: "person", keys: ["P"], to: { view: { name: "profile" } } },
		{ key: "workflows", group: "Go to", label: "Workflows", sub: "Saved agents you start again", icon: "layers", to: { view: { name: "workflows" } } },
		{ key: "workflow-new", group: "Go to", label: "New workflow", sub: "Save an agent to start again", icon: "plus", to: { view: { name: "workflow-new" } } },
		{ key: "artifacts", group: "Go to", label: "Artifacts", sub: "Reports and pages your agents published", icon: "file", to: { view: { name: "artifacts" } } },
		{ key: "transcripts", group: "Go to", label: "Transcripts", sub: "Agents' conversations, kept after their sandboxes are deleted", icon: "transcript", to: { view: { name: "transcripts" } } },
		{ key: "calls", group: "Go to", label: "Calls", sub: "Phone calls your agents asked for, to approve and follow", icon: "phone", to: { view: { name: "calls" } } },
		{ key: "approvals", group: "Go to", label: "Approvals", sub: "Emails your agents asked to send, to approve or decline", terms: ["email", "mail", "send", "approve"], icon: "mail", to: { view: { name: "approvals" } } },
		{ key: "network", group: "Go to", label: "Network", sub: "Which sandbox called which host, on every machine", terms: ["egress", "audit", "blocked", "hosts"], icon: "network", to: { view: { name: "network" } } },
		{ key: "schedules", group: "Go to", label: "Schedules", sub: "Work that starts at a time or on a repeat", icon: "clock", to: { view: { name: "schedules" } } },
		{ key: "schedule-new", group: "Go to", label: "New schedule", sub: "Start an agent at a time or on a repeat", icon: "plus", to: { view: { name: "schedule-new" } } },
	],
	chat: () => [{ key: "chat", group: "Go to", label: "Chat", sub: "Talk to the agent that runs your agents", terms: ["orchestrator", "assistant"], icon: "comment", to: { view: { name: "chat" } } }],
	agents: ({ rows }) => [
		...rows.map((r) => {
			const s = status(r);
			return { key: `agent:${r.machine.id}/${r.agent.id}`, group: "Agents", label: subtitle(r), sub: title(r), terms: [r.agent.prompt ?? "", r.agent.id, r.workspace.id, r.workspace.name], machine: r.machine.name, tone: s.tone, side: s.text, to: { row: r }, ...(isBare(r.workspace) ? { bare: true } : {}) };
		}),
		...[...new Set(rows.map(repoOf))].sort().map((repo) => ({ key: `repo:${repo}`, group: "Repositories", label: repo, sub: "Agents on this repository", icon: "folder", to: { nav: { kind: "repo" as const, name: repo } } })),
	],
	workflows: ({ workflows }) => workflows.map((d) => ({ key: `workflow:${d.id}`, group: "Workflows", label: d.name, sub: d.description || "Workflow", terms: [d.id, d.prompt], icon: "layers", to: { view: { name: "workflow", id: d.id } }, ...(isBare(d) ? { bare: true } : {}) })),
	// The Network page itself is among the pages; it has nothing of its own to list.
	network: () => [],
	transcripts: () => [],
	hosts: ({ machines }) => machines.map((m) => ({ key: `host:${m.machine.id}`, group: "Hosts", label: m.machine.name, sub: `Host, ${m.link}`, terms: [m.machine.id], icon: "server", to: { nav: { kind: "host" as const, id: m.machine.id } } })),
	github: ({ github }) => [
		...GH_LISTS.map((l) => ({ key: `gh:${l.list}`, group: "GitHub", label: l.label, sub: "GitHub", terms: ["github", "pull requests"], icon: "github", to: { view: { name: "github" as const, list: l.list } } })),
		...github.map((i) => ({ key: `pr:${i.repo}#${i.number}`, group: "GitHub", label: i.title, sub: `${i.repo} #${i.number}`, terms: [i.author, String(i.number)], icon: "github", to: { view: { name: "github-pr" as const, repo: i.repo, number: i.number } } })),
	],
	artifacts: ({ artifacts }) => artifacts.map(({ artifact: a }) => ({ key: `artifact:${a.id}`, group: "Artifacts", label: a.title, sub: a.agent_title, terms: [a.id, a.format === "html" ? "html page" : a.format === "image" ? "image" : "markdown document"], icon: "file", to: { view: { name: "artifact" as const, id: a.id } } })),
	schedules: ({ schedules }) => schedules.map((s) => ({ key: `schedule:${s.id}`, group: "Schedules", label: s.name, sub: `${s.paused ? "Paused" : whenLabel(s)}`, terms: [s.id], icon: "clock", to: { view: { name: "schedule", id: s.id } }, ...(isBare(s.target) ? { bare: true } : {}) })),
	settings: () => SECTIONS.map((x) => ({ key: `settings:${x.id}`, group: "Settings", label: x.label, sub: `Settings: ${x.sub}`, terms: ["settings"], icon: `section:${x.id}`, to: { view: { name: "config", section: x.id } } })),
};

/** Every result, in the order the sources are listed. */
export function allHits(s: Sources): Hit[] {
	const seen = new Set<string>();
	return Object.values(SOURCES)
		.flatMap((f) => f(s))
		.filter((h) => !seen.has(h.key) && !!seen.add(h.key));
}

/** How well a hit matches the words: 0 is its whole name, higher is worse; null is no match. */
function score(h: Hit, q: string, words: string[]): number | null {
	const label = h.label.toLowerCase();
	const all = [label, h.sub, h.machine ?? "", h.side ?? "", ...(h.terms ?? [])].join(" ").toLowerCase();
	if (!words.every((w) => all.includes(w))) return null;
	if (label === q) return 0;
	if (label.startsWith(q)) return 1;
	const starts = label.split(/[^a-z0-9]+/);
	if (words.every((w) => starts.some((s) => s.startsWith(w)))) return 2;
	if (words.every((w) => label.includes(w))) return 3;
	return 4;
}

/**
 * The results for `query`, in the order they show and the arrows walk:
 * groups by their best match, the best first inside each, and stops and
 * deletes last. With nothing typed, everything but stops and deletes, in
 * source order.
 */
export function search(hits: Hit[], query: string): Hit[] {
	const q = query.trim().toLowerCase().replace(/\s+/g, " ");
	const words = q.split(" ").filter(Boolean);
	if (!words.length) return hits.filter((h) => !h.danger);
	const scored = hits.flatMap((h, i) => {
		const s = score(h, q, words);
		return s === null ? [] : [{ h, s, i }];
	});
	const best = new Map<string, number>();
	for (const { h, s, i } of scored) {
		const g = (h.danger ? 1e6 : 0) + s * 1e4 + i;
		if (!best.has(h.group) || g < best.get(h.group)!) best.set(h.group, g);
	}
	return scored.sort((a, b) => best.get(a.h.group)! - best.get(b.h.group)! || a.s - b.s || a.i - b.i).map((x) => x.h);
}

/** The result Enter opens before the person moves: the first that ends no work, or none (-1). */
export function firstChoice(shown: Hit[]): number {
	return shown.findIndex((h) => !h.danger);
}
