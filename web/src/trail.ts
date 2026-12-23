// Where a page sits: the breadcrumb every page shows, read off its address. Each segment leads to its own page, the one before
// the last is where Back goes, and the tab's title says the same.

import { formatRoute, type Nav, type Route } from "./route.ts";
import { FIRST_SECTION, sectionOf, type SectionId } from "./settings-sections.ts";
import { ghList, type View } from "./view.ts";

/** What a segment's icon shows: a kind of page, or a Settings section. */
export type CrumbIcon = "list" | "needs" | "profile" | "host" | "repo" | "hosts" | "repos" | "agent" | "new" | "schedules" | "schedule" | "run" | "edit" | "settings" | "changes" | "file" | "browser" | "sandbox" | "github" | "pull" | "workflows" | "workflow" | "artifacts" | "artifact" | "transcripts" | "transcript" | "calls" | "call" | "approvals" | "approval" | "chat" | "network" | "device" | SectionId;

export interface Crumb {
	label: string;
	icon: CrumbIcon;
	/** The page this segment opens. */
	to: Route;
}

/** The names the address only has ids for; undefined while they are not known. */
export interface Names {
	machine(id: string): string | undefined;
	/** `repo` names the repo's list of agents; `label`, when known, is how it reads (owner/name). */
	agent(machine: string, agent: string): { title: string; repo: string; label?: string } | undefined;
	schedule(id: string): string | undefined;
	/** When a schedule's run was due, in the person's words: "Today 09:00". */
	run(id: string): string | undefined;
	workflow(id: string): string | undefined;
	/** A published document's title. */
	artifact(id: string): string | undefined;
	/** Whom a phone call is to. */
	call(id: string): string | undefined;
	/** What an action asked for with approval is: an email's subject. */
	approval(id: string): string | undefined;
}

const at = (view: View, nav: Nav = { kind: "all" }): Route => ({ view, nav, filter: "all" });
const HOME = at({ name: "list" });
const base = (path: string) => path.split("/").pop() || path;

/** The breadcrumb of a page, outermost first. Every page has one, ending in the page itself. */
export function trail(r: Route, n: Names): [Crumb, ...Crumb[]] {
	const v = r.view;
	const c = (label: string, icon: CrumbIcon, to: Route): Crumb => ({ label, icon, to });
	switch (v.name) {
		case "list":
			if (r.nav.kind === "host") return [c("Hosts", "hosts", at({ name: "hosts" })), c(n.machine(r.nav.id) ?? r.nav.id, "host", at(v, r.nav))];
			if (r.nav.kind === "repo") return [c("Repositories", "repos", HOME), c(r.nav.name, "repo", at(v, r.nav))];
			const all = c("All agents", "list", HOME);
			return r.nav.kind === "needs" ? [all, c("Needs you", "needs", at(v, r.nav))] : [all];
		case "new":
			return [c("New agent", "new", at(v))];
		case "github":
		case "github-pr": {
			const top = c("GitHub", "github", at({ name: "github", list: "needs" }));
			if (v.name === "github-pr") return [top, c(`${v.repo}#${v.number}`, "pull", at(v))];
			return [top, c(ghList(v.list).label, "github", at(v))];
		}
		case "schedules":
			return [c("Schedules", "schedules", at(v))];
		case "profile":
			return [c("Profile", "profile", at(v))];
		case "schedule":
		case "schedule-edit":
		case "schedule-run":
		case "schedule-new": {
			const list = c("Schedules", "schedules", at({ name: "schedules" }));
			if (v.name === "schedule-new") return [list, c("New schedule", "new", at(v))];
			const one = c(n.schedule(v.id) ?? "Schedule", "schedule", at({ name: "schedule", id: v.id }));
			if (v.name === "schedule-run") {
				const when = n.run(v.run);
				return [list, one, c(when ? `Run, ${when}` : "Run", "run", at(v))];
			}
			return v.name === "schedule" ? [list, one] : [list, one, c("Edit", "edit", at(v))];
		}
		case "workflows":
		case "workflow-new":
		case "workflow":
		case "workflow-edit":
		case "workflow-runs":
		case "workflow-run": {
			const list = c("Workflows", "workflows", at({ name: "workflows" }));
			if (v.name === "workflows") return [list];
			if (v.name === "workflow-new") return [list, c("New workflow", "new", at(v))];
			const one = c(n.workflow(v.id) ?? v.id, "workflow", at({ name: "workflow", id: v.id }));
			if (v.name === "workflow") return [list, one];
			if (v.name === "workflow-edit") return [list, one, c("Edit", "edit", at(v))];
			if (v.name === "workflow-runs") return [list, one, c("Runs and details", "run", at(v))];
			const when = n.run(v.run);
			return [list, one, c(when ? `Run, ${when}` : "Run", "run", at(v))];
		}
		case "artifacts":
		case "artifact": {
			const list = c("Artifacts", "artifacts", at({ name: "artifacts" }));
			return v.name === "artifacts" ? [list] : [list, c(n.artifact(v.id) ?? "Document", "artifact", at(v))];
		}
		case "transcripts":
		case "transcript": {
			const list = c("Transcripts", "transcripts", at({ name: "transcripts" }));
			return v.name === "transcripts" ? [list] : [list, c(v.workspace, "transcript", at(v))];
		}
		case "calls":
		case "call": {
			const list = c("Calls", "calls", at({ name: "calls" }));
			const to = v.name === "call" ? n.call(v.id) : undefined;
			return v.name === "calls" ? [list] : [list, c(to ? `Call to ${to}` : "Call", "call", at(v))];
		}
		case "approvals":
		case "approval": {
			const list = c("Approvals", "approvals", at({ name: "approvals" }));
			const what = v.name === "approval" ? n.approval(v.id) : undefined;
			return v.name === "approvals" ? [list] : [list, c(what ?? "Email", "approval", at(v))];
		}
		case "chat":
			return [c("Chat", "chat", at(v))];
		case "network":
			return [c("Network", "network", at(v))];
		case "hosts":
			return [c("Hosts", "hosts", at(v))];
		case "device":
			return [c("New agent", "new", at({ name: "new" })), c("Approve a terminal", "device", at(v))];
		case "preview-auth":
			return [c("Opening a preview", "browser", at(v))];
		case "connect-callback":
			return [c("Settings", "settings", at({ name: "config", section: FIRST_SECTION })), c("Connectors", "connectors", at({ name: "config", section: "connectors" }))];
		case "config": {
			const s = sectionOf(v.section) ?? sectionOf(FIRST_SECTION)!;
			const top = c("Settings", "settings", at({ name: "config", section: FIRST_SECTION }));
			const section = c(s.label, s.id, at({ name: "config", section: s.id, ...(v.machine ? { machine: v.machine } : {}) }));
			return v.section === "agent-defaults" && v.file ? [top, section, c(base(v.file), "file", at(v))] : [top, section];
		}
		case "agent":
		case "settings":
		case "browser":
		case "changes": {
			const known = n.agent(v.machine, v.agent);
			const host = c(n.machine(v.machine) ?? v.machine, "host", at({ name: "list" }, { kind: "host", id: v.machine }));
			const agent: Crumb[] = [
				...(known ? [c(known.label ?? known.repo, "repo", at({ name: "list" }, { kind: "repo", name: known.repo }))] : []),
				c(known?.title ?? v.agent, "agent", at({ name: "agent", machine: v.machine, agent: v.agent })),
			];
			const of = { machine: v.machine, agent: v.agent };
			if (v.name === "agent") return [host, ...agent];
			if (v.name === "settings") return [host, ...agent, c("Sandbox settings", "sandbox", at(v))];
			if (v.name === "browser") return [host, ...agent, c("Browser", "browser", at(v))];
			const changes = c("Changes", "changes", at({ name: "changes", ...of }));
			return v.name === "changes" && v.project && v.file ? [host, ...agent, changes, c(base(v.file), "file", at(v))] : [host, ...agent, changes];
		}
	}
}

/**
 * Where Back goes: the nearest segment before the page that is another page (Settings is its first
 * section, so Back from that section skips it), else all agents; null on all agents itself.
 */
export function parentOf(r: Route, n: Names): Route | null {
	const here = formatRoute(r);
	const up = trail(r, n).slice(0, -1).reverse().find((c) => formatRoute(c.to) !== here);
	if (up) return up.to;
	return here === formatRoute(HOME) ? null : HOME;
}

/** The tab's title: on an agent's pages the page, its short title and machine; elsewhere the breadcrumb, or the top-level list's own name. */
export function pageTitle(r: Route, n: Names): string {
	const t = trail(r, n);
	const v = r.view;
	if (v.name === "agent" || v.name === "settings" || v.name === "browser" || v.name === "changes") {
		const page = v.name === "agent" ? [] : [t[t.length - 1].label];
		const agent = n.agent(v.machine, v.agent)?.title ?? v.agent;
		return [...page, agent, n.machine(v.machine) ?? v.machine, "dine"].join(" · ");
	}
	return `${t.map((c) => c.label).join(" / ")} · dine`;
}

/**
 * A breadcrumb too long for its room: the last segment stays, and the first too when there is room for
 * two; the ones between fold into a menu.
 */
export function collapse<T>(crumbs: T[], room: number): { head: T[]; folded: T[]; tail: T[] } {
	if (crumbs.length <= room) return { head: crumbs, folded: [], tail: [] };
	const keep = room >= 2 ? 1 : 0;
	return { head: crumbs.slice(0, keep), folded: crumbs.slice(keep, -1), tail: crumbs.slice(-1) };
}
