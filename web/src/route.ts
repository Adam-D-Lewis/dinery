// The app's address for each screen: /r/<repo>, /a/<machine>/<agent>,
// /settings/<section>, /github/<list>, /workflows/<id>, /artifacts/<id>, /transcripts/<workspace>, /chat, /network, /hosts, /device, /profile (the signed-in person), /schedules/<id>/edit and ?filter=needs. One place turns an address into the
// screen and back, so Back, Forward, reload and a pasted link all agree.

import { configView, GH_LISTS, ghList, type View } from "./view.ts";
import { sectionOf } from "./settings-sections.ts";

export type Bucket = "needs" | "working" | "idle" | "stopped";
export type Nav = { kind: "all" } | { kind: "needs" } | { kind: "host"; id: string } | { kind: "repo"; name: string };

export interface Route {
	view: View;
	nav: Nav;
	filter: Bucket | "all";
}

const BUCKETS = new Set<string>(["needs", "working", "idle", "stopped"]);
const SUBVIEWS = new Set(["settings", "changes", "browser"]);

const dec = (s: string) => {
	try {
		return decodeURIComponent(s);
	} catch {
		return null;
	}
};

export function parseRoute(pathname: string, search: string): Route {
	const q = new URLSearchParams(search);
	const f = q.get("filter") ?? "";
	const home: Route = { view: { name: "list" }, nav: { kind: "all" }, filter: BUCKETS.has(f) ? (f as Bucket) : "all" };
	const parts = pathname.split("/").filter(Boolean).map(dec);
	if (parts.some((p) => p === null)) return { ...home, filter: "all" };
	const [a, b, c, d] = parts as string[];
	if (parts.length === 0) return home;
	if (a === "needs" && parts.length === 1) return { ...home, nav: { kind: "needs" } };
	if (a === "r" && b && parts.length === 2) return { ...home, nav: { kind: "repo", name: b } };
	if (a === "h" && b && parts.length === 2) return { ...home, nav: { kind: "host", id: b } };
	if (parts.length === 1 && a === "new") {
		// A New agent form filled in from elsewhere: a pull request's repository, branch and ask.
		const fill = Object.fromEntries((["repo", "branch", "prompt", "from"] as const).flatMap((k) => (q.get(k) ? [[k, q.get(k)!]] : [])));
		// Only Bare is a choice to carry: Full is the default.
		return { ...home, view: { name: "new", ...fill, ...(q.get("profile") === "bare" ? { profile: "bare" as const } : {}) } };
	}
	if (parts.length === 1 && a === "profile") return { ...home, view: { name: a } };
	// Where a provider sends the browser back after connecting an account.
	if (a === "connectors" && b === "callback" && parts.length === 2) return { ...home, view: { name: "connect-callback" } };
	// A preview's plain address, opened without its cookie: sign in, then back to it.
	if (a === "preview-auth" && parts.length === 1) return { ...home, view: { name: "preview-auth", host: q.get("host") ?? "", path: q.get("path") ?? "/" } };
	// GitHub has no page of its own: its address opens its first list.
	if (a === "github" && parts.length === 1) return { ...home, view: { name: "github", list: "needs" } };
	const gh = a === "github" && parts.length === 2 ? GH_LISTS.find((l) => l.path === b) : undefined;
	if (gh) return { ...home, view: { name: "github", list: gh.list } };
	if (a === "github" && b === "pr" && parts.length === 5 && /^[1-9]\d{0,9}$/.test(parts[4]!)) return { ...home, view: { name: "github-pr", repo: `${c}/${d}`, number: Number(parts[4]) } };
	if (a === "schedules") {
		// A new schedule for an agent once lived at /schedules?agent=; schedules no longer name agents.
		if (parts.length === 1) return { ...home, view: q.has("agent") ? { name: "schedule-new" } : { name: "schedules" } };
		if (parts.length === 2) return { ...home, view: b === "new" ? (q.get("agent_def") ? { name: "schedule-new", def: q.get("agent_def")! } : { name: "schedule-new" }) : { name: "schedule", id: b } };
		if (parts.length === 3 && c === "edit" && b !== "new") return { ...home, view: { name: "schedule-edit", id: b } };
		if (parts.length === 4 && c === "runs" && b !== "new") return { ...home, view: { name: "schedule-run", id: b, run: d } };
	}
	if (a === "workflows") {
		if (parts.length === 1) return { ...home, view: { name: "workflows" } };
		if (parts.length === 2) return { ...home, view: b === "new" ? { name: "workflow-new" } : { name: "workflow", id: b } };
		if (parts.length === 3 && c === "edit" && b !== "new") return { ...home, view: { name: "workflow-edit", id: b } };
		if (parts.length === 3 && c === "runs" && b !== "new") return { ...home, view: { name: "workflow-runs", id: b } };
		if (parts.length === 4 && c === "runs" && b !== "new") return { ...home, view: { name: "workflow-run", id: b, run: d } };
	}
	if (a === "artifacts" && parts.length === 1) return { ...home, view: { name: "artifacts" } };
	if (a === "artifacts" && parts.length === 2) return { ...home, view: { name: "artifact", id: b } };
	if (a === "transcripts" && parts.length === 1) return { ...home, view: { name: "transcripts" } };
	if (a === "transcripts" && parts.length === 2) return { ...home, view: { name: "transcript", workspace: b } };
	if (a === "chat" && parts.length === 1) return { ...home, view: { name: "chat" } };
	if (a === "calls" && parts.length === 1) return { ...home, view: { name: "calls" } };
	if (a === "calls" && parts.length === 2) return { ...home, view: { name: "call", id: b } };
	if (a === "approvals" && parts.length === 1) return { ...home, view: { name: "approvals" } };
	if (a === "approvals" && parts.length === 2) return { ...home, view: { name: "approval", id: b } };
	if (a === "network" && parts.length === 1) return { ...home, view: { name: "network" } };
	if (a === "hosts" && parts.length === 1) return { ...home, view: { name: "hosts" } };
	// A terminal asks to send its work here: the code it shows, when the link carries it.
	if (a === "device" && parts.length === 1) return { ...home, view: q.get("code") ? { name: "device", code: q.get("code")! } : { name: "device" } };
	// A run of a workflow from when workflows were custom agents.
	if (a === "agents" && b && c === "runs" && d && parts.length === 4) return { ...home, view: { name: "workflow-run", id: b, run: d } };
	if (a === "settings" && parts.length <= 2) {
		const view = configView(b, q.get("machine"), q.get("file"), q.get("off"), q.get("channel"));
		if (view) return { ...home, view };
	}
	if (a === "a" && b && c && parts.length === 3) return { ...home, view: { name: "agent", machine: b, agent: c } };
	if (a === "a" && b && c && d && SUBVIEWS.has(d) && parts.length === 4) {
		const url = d === "browser" ? q.get("url") : null;
		const project = q.get("project");
		const file = q.get("file");
		if (d === "changes" && project && file) return { ...home, view: { name: "changes", machine: b, agent: c, project, file } };
		return { ...home, view: { name: d as "settings", machine: b, agent: c, ...(url ? { url } : {}) } };
	}
	return { ...home, filter: "all" };
}

export function formatRoute(r: Route): string {
	const e = encodeURIComponent;
	const v = r.view;
	if (v.name === "new") {
		const q = new URLSearchParams();
		for (const k of ["repo", "branch", "prompt", "from", "profile"] as const) if (v[k]) q.set(k, v[k]);
		return q.size ? `/new?${q.toString().replace(/\+/g, "%20")}` : "/new";
	}
	if (v.name === "profile") return `/${v.name}`;
	if (v.name === "connect-callback") return "/connectors/callback";
	if (v.name === "preview-auth") return `/preview-auth?${new URLSearchParams({ host: v.host, path: v.path }).toString().replace(/\+/g, "%20")}`;
	if (v.name === "github") return `/github/${ghList(v.list).path}`;
	if (v.name === "github-pr") return `/github/pr/${v.repo.split("/").map(e).join("/")}/${v.number}`;
	if (v.name === "config") {
		const q = new URLSearchParams();
		if (v.machine && sectionOf(v.section)?.perMachine) q.set("machine", v.machine);
		if (v.section === "agent-defaults" && v.file) q.set("file", v.file);
		if (v.section === "notifications" && v.off) {
			q.set("off", v.off);
			if (v.channel) q.set("channel", v.channel);
		}
		return `/settings/${v.section}${q.size ? `?${q.toString().replace(/\+/g, "%20")}` : ""}`;
	}
	if (v.name === "schedules") return "/schedules";
	if (v.name === "schedule-new") return v.def ? `/schedules/new?agent_def=${e(v.def)}` : "/schedules/new";
	if (v.name === "workflows") return "/workflows";
	if (v.name === "artifacts") return "/artifacts";
	if (v.name === "artifact") return `/artifacts/${e(v.id)}`;
	if (v.name === "transcripts") return "/transcripts";
	if (v.name === "transcript") return `/transcripts/${e(v.workspace)}`;
	if (v.name === "chat") return "/chat";
	if (v.name === "calls") return "/calls";
	if (v.name === "call") return `/calls/${e(v.id)}`;
	if (v.name === "approvals") return "/approvals";
	if (v.name === "approval") return `/approvals/${e(v.id)}`;
	if (v.name === "network") return "/network";
	if (v.name === "hosts") return "/hosts";
	if (v.name === "device") return v.code ? `/device?code=${e(v.code)}` : "/device";
	if (v.name === "workflow-new") return "/workflows/new";
	if (v.name === "workflow") return `/workflows/${e(v.id)}`;
	if (v.name === "workflow-edit") return `/workflows/${e(v.id)}/edit`;
	if (v.name === "workflow-runs") return `/workflows/${e(v.id)}/runs`;
	if (v.name === "workflow-run") return `/workflows/${e(v.id)}/runs/${e(v.run)}`;
	if (v.name === "schedule") return `/schedules/${e(v.id)}`;
	if (v.name === "schedule-edit") return `/schedules/${e(v.id)}/edit`;
	if (v.name === "schedule-run") return `/schedules/${e(v.id)}/runs/${e(v.run)}`;
	if (v.name === "agent") return `/a/${e(v.machine)}/${e(v.agent)}`;
	if (v.name === "changes") return `/a/${e(v.machine)}/${e(v.agent)}/changes${v.project && v.file ? `?project=${e(v.project)}&file=${e(v.file)}` : ""}`;
	if (v.name === "settings" || v.name === "browser") return `/a/${e(v.machine)}/${e(v.agent)}/${v.name}${v.name === "browser" && v.url ? `?url=${e(v.url)}` : ""}`;
	const path = r.nav.kind === "needs" ? "/needs" : r.nav.kind === "repo" ? `/r/${e(r.nav.name)}` : r.nav.kind === "host" ? `/h/${e(r.nav.id)}` : "/";
	return r.filter === "all" ? path : `${path}?filter=${r.filter}`;
}

/**
 * Where the app opens for an address: the orchestrator chat is the front door, so a plain visit to the home address
 * (no filter, no demo, no notification in the hash) opens it; every other address opens what it names, and the agent
 * list stays one tap away. Null: stay.
 */
export function frontDoor(pathname: string, search: string, hash: string): string | null {
	return pathname === "/" && search === "" && hash === "" ? "/chat" : null;
}

/**
 * The address to show in place of `pathname` and `search` when the app says the same screen in other words
 * (/settings is its first section's address, an old address its new one); null when it is already the app's own.
 */
export function canonicalUrl(pathname: string, search: string): string | null {
	const own = formatRoute(parseRoute(pathname, search));
	return own === pathname + search ? null : own;
}

/** How many of the app's own pages lie behind a history entry: the app writes it in each entry's state. */
export function depthOf(state: unknown): number {
	const d = (state as { depth?: unknown } | null)?.depth;
	return typeof d === "number" && d > 0 ? d : 0;
}

/** The folder the app is served from, found from where its script is (it lives in that folder's assets/): "/" at a site's root. */
export function appBase(scriptUrl: string): string {
	return new URL(scriptUrl).pathname.replace(/assets\/[^/]*$/, "");
}

/** The app's own address for a path the browser shows inside `base`; anything outside it is home. */
export function underBase(pathname: string, base: string): string {
	if (base === "/") return pathname;
	if (pathname === base.slice(0, -1)) return "/";
	return pathname.startsWith(base) ? `/${pathname.slice(base.length)}` : "/";
}

/** The browser's address for one of the app's own, inside `base`. */
export function atBase(path: string, base: string): string {
	return base === "/" ? path : base + path.slice(1);
}
