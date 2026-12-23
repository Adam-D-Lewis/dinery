import { FIRST_SECTION, MOVED, sectionOf, type SectionId } from "./settings-sections.ts";
import type { Channel, EventKind } from "./types";

const KINDS = new Set<string>(["needs_input", "finished", "agent_failed", "sandbox_failed", "run_finished", "run_failed", "machine_offline", "machine_back", "memory_pressure", "disk_low", "github_needs_you", "connection_expired", "device_added"]);
const CHANNELS = new Set<string>(["email", "in_app", "push"]);

/** The GitHub section's lists, each a page of its own at /github/<path>. */
export const GH_LISTS = [
	{ list: "needs", path: "needs-you", label: "Needs you" },
	{ list: "mine", path: "prs", label: "Your PRs" },
	{ list: "agents", path: "agents", label: "Agents' PRs" },
] as const;
export type GhList = (typeof GH_LISTS)[number]["list"];
const isGhList = (x: unknown): x is GhList => GH_LISTS.some((l) => l.list === x);
export const ghList = (list: GhList) => GH_LISTS.find((l) => l.list === list)!;

// Which screen the app shows. It is kept in the page's history entry, so a
// reload (or Reconnect, which reloads) comes back to the same screen.

export type View =
	| { name: "list" }
	| { name: "agent" | "settings" | "browser"; machine: string; agent: string; url?: string }
	| { name: "changes"; machine: string; agent: string; project?: string; file?: string }
	| { name: "new"; repo?: string; branch?: string; prompt?: string; from?: string; profile?: "bare" }
	| { name: "github"; list: GhList }
	| { name: "github-pr"; repo: string; number: number }
	| { name: "schedules" }
	| { name: "schedule" | "schedule-edit"; id: string }
	| { name: "schedule-run"; id: string; run: string }
	| { name: "schedule-new"; def?: string }
	| { name: "workflows" }
	| { name: "workflow-new" }
	| { name: "workflow"; id: string }
	| { name: "workflow-edit"; id: string }
	| { name: "workflow-runs"; id: string }
	| { name: "workflow-run"; id: string; run: string }
	| { name: "profile" }
	| { name: "artifacts" }
	| { name: "artifact"; id: string }
	/** Agents' conversations, kept after their sandboxes are deleted (docs/design/transcripts.md). */
	| { name: "transcripts" }
	| { name: "transcript"; workspace: string }
	| { name: "calls" }
	/** The chat with the person's orchestrator agent (docs/design/orchestrator.md). */
	| { name: "chat" }
	| { name: "call"; id: string }
	/** What agents asked to do with a credential granted with approval (docs/approvals.md). */
	| { name: "approvals" }
	| { name: "approval"; id: string }
	| { name: "network" }
	| { name: "hosts" }
	| { name: "device"; code?: string }
	| { name: "connect-callback" }
	/** A preview's plain address sent a browser without its cookie here to sign in (preview-auth.ts). */
	| { name: "preview-auth"; host: string; path: string }
	| { name: "config"; section: SectionId; machine?: string; file?: string; off?: EventKind; channel?: Channel };

const OF_AGENT = new Set(["agent", "settings", "browser", "changes"]);

/**
 * The view saved in `history.state` when the page was reloaded or reached
 * with back or forward (`how` is the navigation timing's type). Opening the
 * app's address afresh, or a state the app did not write, gives the list.
 */
export function savedView(state: unknown, how: string | undefined): View {
	if (how !== "reload" && how !== "back_forward") return { name: "list" };
	const v = (state as { view?: Record<string, unknown> } | null | undefined)?.view;
	if (!v || typeof v !== "object") return { name: "list" };
	if (v.name === "schedules" || v.name === "schedule-new") return { name: v.name };
	if ((v.name === "schedule" || v.name === "schedule-edit") && typeof v.id === "string") return { name: v.name, id: v.id };
	if ((v.name === "schedule-run" || v.name === "workflow-run") && typeof v.id === "string" && typeof v.run === "string") return { name: v.name, id: v.id, run: v.run };
	if (v.name === "workflows" || v.name === "workflow-new" || v.name === "artifacts" || v.name === "calls" || v.name === "approvals" || v.name === "chat" || v.name === "network" || v.name === "hosts") return { name: v.name };
	if ((v.name === "artifact" || v.name === "call" || v.name === "approval") && typeof v.id === "string") return { name: v.name, id: v.id };
	if (v.name === "transcripts") return { name: v.name };
	if (v.name === "transcript" && typeof v.workspace === "string") return { name: v.name, workspace: v.workspace };
	if ((v.name === "workflow" || v.name === "workflow-edit" || v.name === "workflow-runs") && typeof v.id === "string") return { name: v.name, id: v.id };
	if (v.name === "config") return configView(v.section, v.machine, v.file, v.off, v.channel) ?? { name: "list" };
	if (v.name === "new" || v.name === "list" || v.name === "profile") return { name: v.name };
	if (v.name === "device") return typeof v.code === "string" ? { name: v.name, code: v.code } : { name: v.name };
	if (v.name === "github") return { name: v.name, list: isGhList(v.list) ? v.list : "needs" };
	if (v.name === "github-pr" && typeof v.repo === "string" && typeof v.number === "number") return { name: v.name, repo: v.repo, number: v.number };
	if (typeof v.name === "string" && OF_AGENT.has(v.name) && typeof v.machine === "string" && typeof v.agent === "string") {
		if (v.name === "changes" && typeof v.project === "string" && typeof v.file === "string") return { name: "changes", machine: v.machine, agent: v.agent, project: v.project, file: v.file };
		return { name: v.name as "agent", machine: v.machine, agent: v.agent };
	}
	return { name: "list" };
}

/** Saves the view in the current history entry, keeping whatever else is there. */
export function saveView(view: View) {
	try {
		history.replaceState({ ...(history.state ?? {}), view }, "");
	} catch {}
}

/**
 * A Settings view from untrusted parts: undefined for a section it does not have. A machine stays only on a
 * per-machine section, and a file only on Agent defaults, where it is the file open in the editor.
 */
export function configView(section: unknown, machine: unknown, file?: unknown, off?: unknown, channel?: unknown): View | undefined {
	if (section === undefined || section === null) return { name: "config", section: FIRST_SECTION };
	const moved = typeof section === "string" && Object.hasOwn(MOVED, section) ? MOVED[section] : undefined;
	if (moved === "profile" || moved === "workflows") return { name: moved };
	const s = moved ? sectionOf(moved) : typeof section === "string" ? sectionOf(section) : undefined;
	if (!s) return undefined;
	return {
		name: "config",
		section: s.id,
		...(s.perMachine && typeof machine === "string" && machine ? { machine } : {}),
		...(s.id === "agent-defaults" && typeof file === "string" && file ? { file } : {}),
		// A turn-off link from an email: which kind, and which channel (email unless it says).
		...(s.id === "notifications" && typeof off === "string" && KINDS.has(off) ? { off: off as EventKind, ...(typeof channel === "string" && CHANNELS.has(channel) ? { channel: channel as Channel } : {}) } : {}),
	};
}
