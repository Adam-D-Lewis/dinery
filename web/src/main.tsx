import "@fontsource/cascadia-code/400.css";
import { showsReconnecting } from "./link-state";
import "@fontsource/cascadia-code/600.css";
// The other terminal fonts (Settings > Appearance). A face is fetched only
// when text uses it, so a font nobody picks never downloads.
import "@fontsource/jetbrains-mono/400.css";
import "@fontsource/jetbrains-mono/600.css";
import "@fontsource/source-code-pro/400.css";
import "@fontsource/source-code-pro/600.css";
import "@fontsource/ibm-plex-mono/400.css";
import "@fontsource/ibm-plex-mono/600.css";
import "./styles.css";
import "./motion.css";
import { render, type ComponentChildren, type JSX } from "preact";
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "preact/hooks";
import { Dine, type MachineState } from "./dine";
import { ProfilePage } from "./profile-page";
import { SettingsPage, SettingsSideNav } from "./settings-page";
import { useTerminalTypeSync } from "./appearance";
import { Bell } from "./bell";
import { SECTION_ICON } from "./section-icons";
import { FIRST_SECTION } from "./settings-sections";
import { HostAvatar } from "./host-avatar";
import { Link, goTo, onGoTo } from "./link";
import { TerminalView } from "./terminal";
import { NewAgent } from "./new-agent";
import { Settings } from "./settings";
import { BrowserView } from "./browser/view";
import { Face, UserAvatar, useAvatar } from "./avatar-view";
import { useMe } from "./use-me";
import { DefRunPage, RunPage } from "./run-page";
import { WorkflowEditPage, WorkflowPage, WorkflowsPage, WorkflowStart } from "./workflows";
import { ArtifactPage, ArtifactsPage } from "./artifact-page";
import { TranscriptPage, TranscriptsPage } from "./transcript-page";
import { useArtifacts } from "./artifacts-store";
import { CallPage, CallsPage } from "./calls-page";
import { ApprovalPage, ApprovalsPage } from "./approvals-page";
import { ChatPage } from "./chat-page";
import { NetworkPage } from "./net-page";
import { DevicePage } from "./device-page";
import { useCalls } from "./calls-store";
import { useApprovals } from "./approvals-store";
import { heading } from "./approvals-view";
import { useAgentDefs } from "./agent-defs-store";
import { ownerZone, showTime } from "./schedules-view";
import { Schedules, useSchedules } from "./schedules";
import { GithubPage, PullPage, useGithub } from "./github";
import { BareBadge } from "./bare-view";
import { allHits, firstChoice, search, type Hit, type Sources, type Target } from "./search";
import { AskPane, useAsk } from "./command-bar";
import { withAsk } from "./intent";
import { sectionOf, SIDE_GROUPS, type SideSectionId } from "./side-sections";
import { GitHubMark } from "./logos/marks";
import { Page } from "./page-header";
import { pageTitle, type Names } from "./trail";
import { Changes } from "./changes";
import { AgentState } from "./agent-chip";
import { activityLine, agentHeading, agentLookup, bucketOf, openOf, offlineText, countAgents, logoStack, matches, shares, lineIndex, lineNote, rows, agentRows, status, subtitle, title, type Row } from "./model";
import { brandOf } from "./brand";
import { chipAvatar, knowRepos } from "./repos";
import { groupRows, type Group } from "./agent-groups";
import { RenameAgentDialog, RenameGroupDialog } from "./rename";
import { useGrow } from "./grow";
import { Button, ButtonLink, Command, Elapsed, Glyph, Icon, Kbd, KindTile, LineBadge, Logo, MachineMark, MOD, OsMark, Mark, Toasts, toast, typing, usePresence } from "./ui";
import { osLabel, osTitle } from "./logos/os";
import { Meter } from "./meter";
import type { HostOs } from "./types";
import { ClippedText } from "./full-text";
import { DEMO_REPOS, demoScenario, startDemo } from "./demo";
import { offerTours, playHere, tourAsked, tourPath } from "./demo-tour";
import { copy } from "./copy";
import { hoverFollow, useListMotion, useSlider } from "./motion";
import { SignIn } from "./sign-in";
import { PreviewAuth } from "./preview-auth-view";
import { SignedOut } from "./signed-out";
import { Segmented } from "./segmented";
import { desktop } from "./shell";
import { UpdateBar } from "./update-bar";
import { update, watchVersion } from "./app-version";
import { startTweak } from "./tweak";
import { savedView, saveView, type View } from "./view";
import { ConnectCallback } from "./connectors";
import { holdCallback } from "./connectors-view";
import { announceRoute, swipeCloses, useOnRouteChange } from "./route-change";
import { appBase, atBase, canonicalUrl, depthOf, formatRoute, frontDoor, parseRoute, underBase, type Bucket, type Nav, type Route } from "./route";
import { act, DeleteAgentButton, openShell, shellBlocker, usePaletteActions, type Leaving } from "./lifecycle-menu";
import { isShell } from "./shells";
import { ConfirmButton } from "./confirm";
import { choices, nextAfterDelete } from "./lifecycle";
import { BulkBar, PickAll, PickBox, pickable, useBulk, useBulkKeys, type Bulk } from "./bulk-view";
import { rowKey } from "./selection";
import { HostMeter, HostUsagePanel } from "./usage";
import "./tree.css";
import "./sidebar.css";
import "./hosts.css";
import "./design.css";
import "./mac-app.css";
import { glance } from "./usage-view";
import { ListVitals } from "./vitals-view";
import { Dictate } from "./dictate-field";
import { installRemoteImages } from "./markdown";

/** Each sidebar row's icon (Lucide, as everywhere else in the app). */
const SIDE_ICON: Record<SideSectionId, JSX.Element> = {
	chat: <Icon.comment />,
	agents: <Icon.bot />,
	workflows: <Icon.workflow />,
	artifacts: <Icon.file />,
	transcripts: <Icon.transcript />,
	schedules: <Icon.clock />,
	hosts: <Icon.server />,
	network: <Icon.network />,
	github: <GitHubMark size={18} />,
};

/** The page each sidebar row opens, for the rows that are plain links. */
const SECTION_VIEW: Record<Exclude<SideSectionId, "agents" | "schedules">, View> = {
	chat: { name: "chat" },
	workflows: { name: "workflows" },
	artifacts: { name: "artifacts" },
	transcripts: { name: "transcripts" },
	hosts: { name: "hosts" },
	network: { name: "network" },
	github: { name: "github", list: "needs" },
};

function useDine(d: Dine) {
	const [, tick] = useState(0);
	useEffect(() => d.subscribe(() => tick((n) => n + 1)), [d]);
	return d;
}

/**
 * The screen the browser's address names. An address the app says in other words (/settings is its first
 * section) is replaced, not pushed, by the app's own, so Back does not return to it.
 */
/** The folder the app is served from: "/" from dined, a subfolder when a site carries it (the landing page's live demo). */
const BASE = appBase(import.meta.url);
// The demo tour the address asks for (?demo=agents&tour=agent), and where to start it again: read before the app's
// own addresses drop the query.
const TOUR = tourAsked(location.search);
const TOUR_START = location.href;
// It opens straight on the tour's first screen, not on the agent list first.
if (TOUR) history.replaceState(null, "", atBase(tourPath(TOUR.name), BASE) + location.search);

// The orchestrator chat is the front door (route.ts frontDoor): a plain visit to the home address opens it, once, on
// load; the agent list stays one tap away. Not in the desktop app, which opens on the screen it last showed.
if (!desktop && !TOUR) {
	const door = frontDoor(underBase(location.pathname, BASE), location.search, location.hash);
	if (door) history.replaceState(history.state, "", atBase(door, BASE));
}

function here(): Route {
	const path = underBase(location.pathname, BASE);
	// The provider's answer is read before the address drops it.
	holdCallback(path, location.search);
	const own = canonicalUrl(path, location.search);
	if (own) {
		try {
			history.replaceState(history.state, "", atBase(own, BASE) + location.hash);
		} catch {}
	}
	return parseRoute(path, location.search);
}

function App({ dine }: { dine: Dine }) {
	useDine(dine);
	const bulk = useBulk(dine);
	const [route, setRoute] = useState<Route>(() => (desktop ? { view: savedView(history.state, (performance.getEntriesByType("navigation")[0] as PerformanceNavigationTiming | undefined)?.type), nav: { kind: "all" }, filter: "all" } : here()));
	const view = route.view;
	const nav = route.nav;
	const { data: schedules } = useSchedules(dine);
	const { data: workflows } = useAgentDefs(dine);
	const { data: artifacts } = useArtifacts(dine);
	const { data: calls } = useCalls(dine);
	const { data: approvals } = useApprovals(dine);
	const names: Names = {
		machine: (id) => dine.states.get(id)?.machine.name,
		agent: (machine, agent) => {
			const r = rows(dine).find((x) => x.machine.id === machine && x.agent.id === agent);
			if (!r) return undefined;
			const h = agentHeading(r);
			return { title: h.title, repo: repoOf(r), label: h.repo?.label };
		},
		schedule: (id) => schedules.schedules.find((s) => s.id === id)?.name,
		workflow: (id) => workflows.defs.find((d) => d.id === id)?.name,
		artifact: (id) => artifacts.list.find((k) => k.artifact.id === id)?.artifact.title,
		call: (id) => calls.list.find((k) => k.call.id === id)?.call.ask.business,
		approval: (id) => {
			const k = approvals.list.find((x) => x.approval.id === id);
			return k && heading(k.approval);
		},
		run: (id) => {
			const r = schedules.runs.find((x) => x.id === id) ?? workflows.runs.find((x) => x.id === id);
			return r && showTime(Math.floor((r.started_ms ?? r.created_ms) / 1000) || r.due, ownerZone(), Math.floor(Date.now() / 1000));
		},
	};
	const tabTitle = pageTitle(route, names);
	// Every overlay closes when the page changes, whatever changed it (route-change.ts).
	const at = formatRoute(route);
	const firstRoute = useRef(true);
	useEffect(() => {
		if (firstRoute.current) return void (firstRoute.current = false);
		announceRoute();
	}, [at]);
	useEffect(() => {
		document.title = tabTitle;
	}, [tabTitle]);
	const routeNow = useRef(route);
	routeNow.current = route;
	/** Shows a screen and, in a browser, gives it its own address so Back and Forward work. */
	const go = (r: Route, replace = false) => {
		// A newer build is waiting: the move to another screen loads it, at that screen.
		if (!desktop && !replace && update.navigate(atBase(formatRoute(r), BASE))) return;
		if (!desktop) {
			try {
				// How many of the app's own pages lie behind this one: Back on all agents goes there when there is one.
				const depth = depthOf(history.state) + (replace ? 0 : 1);
				history[replace ? "replaceState" : "pushState"]({ depth }, "", atBase(formatRoute(r), BASE));
			} catch {}
		}
		// A new page starts at its top, not at the scroll of the one it was opened from.
		if (!replace) window.scrollTo(0, 0);
		setRoute(r);
	};
	const setView = (v: View) => go({ ...route, view: v });
	useEffect(() => {
		if (desktop) saveView(route.view);
	}, [route.view]);
	useEffect(() => {
		if (desktop) return;
		const on = () => setRoute(here());
		window.addEventListener("popstate", on);
		return () => window.removeEventListener("popstate", on);
	}, []);

	// A screen deep inside asked for another one (a link into Settings).
	useEffect(() => onGoTo((v, replace, whole) => go(whole ?? { ...route, view: v }, replace)), [route]);

	useEffect(() => {
		const fromHash = () => {
			// A tapped notification opens its agent.
			const m = /^#agent=([^:]+):(.+)$/.exec(location.hash);
			if (m) {
				go({ view: { name: "agent", machine: decodeURIComponent(m[1]), agent: decodeURIComponent(m[2]) }, nav: { kind: "all" }, filter: "all" });
				history.replaceState(history.state, "", location.pathname);
			}
		};
		fromHash();
		window.addEventListener("hashchange", fromHash);
		return () => window.removeEventListener("hashchange", fromHash);
	}, []);

	if (dine.sessionGone) return <SignedOut onSignIn={() => location.reload()} />;
	if (!dine.signedIn) return <SignIn dine={dine} />;

	// The sign-in proxy named someone the owner has not listed.
	const denied = [...dine.states.values()].find((m) => m.error?.startsWith("not_listed"))?.error;
	if (denied) return <NotListed message={denied} />;
	if (view.name === "preview-auth") return <PreviewAuth dine={dine} host={view.host} path={view.path} />;
	const open = (machine: string, agent: string) => setView({ name: "agent", machine, agent });
	/** An agent's row opens the agent; a sandbox's own row its shell, a new one, or Start. */
	const openRow = (r: Row) => {
		const o = openOf(r);
		if (o.kind === "agent") open(r.machine.id, o.agent);
		else if (o.kind === "shell") void openShell(dine, r, (agent) => open(r.machine.id, agent));
		else if (o.kind === "start") void act(dine, r, "start", () => {});
	};
	const toList = (n: Nav) => go({ view: { name: "list" }, nav: n, filter: "all" });
	// A delete that took the open agent opens the next one in the sidebar's order, or the list.
	const leaving: Leaving = (r, op) => {
		const order = groupByRepo(rows(dine)).flatMap(([, list]) => list);
		const gone = new Set(order.filter((x) => x.machine.id === r.machine.id && (op === "remove" ? x.workspace.id === r.workspace.id : x.agent.id === r.agent.id)).map(rowKey));
		const key = nextAfterDelete(order.map(rowKey), rowKey(r), gone);
		const next = order.find((x) => rowKey(x) === key);
		return () => {
			const now = routeNow.current;
			const v = now.view;
			if (!(v.name === "agent" || v.name === "settings" || v.name === "browser" || v.name === "changes") || v.machine !== r.machine.id || v.agent !== r.agent.id) return;
			go({ ...now, view: next ? { name: "agent", machine: next.machine.id, agent: next.agent.id } : { name: "list" } }, true);
		};
	};
	// A shell opens in the sandbox of the agent on screen.
	const shown = view.name === "agent" || view.name === "settings" || view.name === "browser" || view.name === "changes" ? rows(dine).find((r) => r.machine.id === view.machine && r.agent.id === view.agent) : undefined;
	const onShell = () => {
		if (shown && !shellBlocker(dine, shown)) void openShell(dine, shown, (agent) => open(shown.machine.id, agent));
	};
	// The search palette opens from the sidebar's keys and from every page's header.
	const [palette, setPalette] = useState(false);
	useOnRouteChange(() => setPalette(false));
	const tools = (
		<>
			<button class="bar-search" onClick={() => setPalette(true)} aria-label="Search" title="Search">
				<Icon.search size={15} />
				<span class="lbl">Search agents</span>
				<Kbd keys={[MOD, "K"]} />
			</button>
			<ButtonLink class="btn-primary bar-new" to={{ name: "new" }} icon={Icon.plus}>
				<span class="lbl">New agent</span>
			</ButtonLink>
		</>
	);
	const inShell = (active: Active, body: ComponentChildren) => (
		<Shell dine={dine} bulk={bulk} leaving={leaving} view={view} active={active} palette={palette} setPalette={setPalette} selected={view.name === "agent" || view.name === "settings" || view.name === "browser" || view.name === "changes" ? { machine: view.machine, agent: view.agent } : null} onNav={toList} onHome={() => toList({ kind: "all" })} onConfig={() => setView({ name: "config", section: FIRST_SECTION })} onNew={() => setView({ name: "new" })} onProfile={() => setView({ name: "profile" })} onSchedules={() => setView({ name: "schedules" })} onShell={onShell} onOpen={openRow}>
			<Page route={route} names={names} go={go} tools={tools} end={<Bell dine={dine} class="bar-bell" opener />} tone={view.name === "agent" || view.name === "browser" ? "term" : undefined}>
				{body}
			</Page>
		</Shell>
	);
	if (view.name === "agent" || view.name === "settings" || view.name === "browser" || view.name === "changes") {
		const found = agentLookup(dine, view.machine, view.agent);
		// A link to an agent waits for its machine to answer instead of showing the list; through a
		// gateway not reached yet (machine id ""), it shows the gateway's state.
		if (found.kind === "waiting") return inShell({ kind: "none" }, <AgentWaiting machine={found.machine ?? dine.states.get("") ?? null} />);
		const row = found.kind === "found" ? found.row : undefined;
		if (row && view.name === "browser") return inShell({ kind: "none" }, <BrowserView dine={dine} row={row} goTo={view.url} />);
		if (row && view.name === "changes") return inShell({ kind: "none" }, <Changes dine={dine} row={row} open={view.project && view.file ? { project: view.project, path: view.file } : null} />);
		if (row && view.name === "settings") return inShell({ kind: "settings" }, <Settings dine={dine} row={row} onAgent={(agent) => open(view.machine, agent)} />);
		if (row)
			return inShell(
				{ kind: "none" },
				<TerminalView
					dine={dine}
					row={row}
					onBack={() => setView({ name: "list" })}
					onSettings={() => setView({ name: "settings", machine: view.machine, agent: view.agent })}
					onBrowser={(url) => setView({ name: "browser", machine: view.machine, agent: view.agent, url })}
					onChanges={() => setView({ name: "changes", machine: view.machine, agent: view.agent })}
					onOpen={(agent) => open(view.machine, agent)}
					onOpenOn={open}
				/>,
			);
	}
	if (view.name === "new") return inShell({ kind: "new" }, <NewAgent key={formatRoute(route)} dine={dine} onStarted={open} fill={view} />);
	if (view.name === "github") return inShell({ kind: "none" }, <GithubPage dine={dine} list={view.list} />);
	if (view.name === "github-pr") return inShell({ kind: "none" }, <PullPage dine={dine} repo={view.repo} number={view.number} />);
	if (view.name === "config") return inShell({ kind: "config" }, <SettingsPage dine={dine} section={view.section} machine={view.machine} file={view.file} off={view.off} channel={view.channel} />);
	if (view.name === "profile") return inShell({ kind: "profile" }, <ProfilePage dine={dine} />);
	if (view.name === "connect-callback") return inShell({ kind: "config" }, <ConnectCallback dine={dine} />);
	if (view.name === "schedule-run") return inShell({ kind: "schedules" }, <RunPage dine={dine} schedule={view.id} run={view.run} onOpenAgent={open} />);
	if (view.name === "workflow-run") return inShell({ kind: "none" }, <DefRunPage dine={dine} def={view.id} run={view.run} onOpenAgent={open} />);
	if (view.name === "chat") return inShell({ kind: "none" }, <ChatPage dine={dine} />);
	if (view.name === "workflows") return inShell({ kind: "none" }, <WorkflowsPage dine={dine} />);
	if (view.name === "artifacts") return inShell({ kind: "none" }, <ArtifactsPage dine={dine} />);
	if (view.name === "artifact") return inShell({ kind: "none" }, <ArtifactPage key={view.id} dine={dine} id={view.id} />);
	if (view.name === "transcripts") return inShell({ kind: "none" }, <TranscriptsPage dine={dine} />);
	if (view.name === "transcript") return inShell({ kind: "none" }, <TranscriptPage key={view.workspace} dine={dine} workspace={view.workspace} />);
	if (view.name === "calls") return inShell({ kind: "none" }, <CallsPage dine={dine} />);
	if (view.name === "call") return inShell({ kind: "none" }, <CallPage key={view.id} dine={dine} id={view.id} />);
	if (view.name === "approvals") return inShell({ kind: "none" }, <ApprovalsPage dine={dine} />);
	if (view.name === "approval") return inShell({ kind: "none" }, <ApprovalPage key={view.id} dine={dine} id={view.id} />);
	if (view.name === "network") return inShell({ kind: "none" }, <NetworkPage dine={dine} />);
	if (view.name === "hosts") return inShell({ kind: "none" }, <HostsPage dine={dine} onHost={(id) => toList({ kind: "host", id })} />);
	if (view.name === "device") return inShell({ kind: "new" }, <DevicePage key={view.code ?? ""} dine={dine} code={view.code} />);
	if (view.name === "workflow") return inShell({ kind: "new" }, <WorkflowStart key={view.id} dine={dine} id={view.id} onStarted={open} />);
	if (view.name === "workflow-runs") return inShell({ kind: "none" }, <WorkflowPage dine={dine} id={view.id} onOpenAgent={open} />);
	if (view.name === "workflow-new" || view.name === "workflow-edit") return inShell({ kind: "none" }, <WorkflowEditPage dine={dine} id={view.name === "workflow-edit" ? view.id : null} />);
	if (view.name === "schedules" || view.name === "schedule" || view.name === "schedule-new" || view.name === "schedule-edit") return inShell({ kind: "schedules" }, <Schedules dine={dine} view={view} />);
	return inShell(nav, <AgentList dine={dine} bulk={bulk} leaving={leaving} nav={nav} filter={route.filter} onFilter={(filter) => go({ ...route, filter })} onOpen={openRow} onNew={() => setView({ name: "new" })} />);
}

/** Moves keyboard focus to the next or previous agent, in the order the screen shows them. */
function moveFocus(by: number) {
	// Rows in a folded section are not shown, so they are skipped.
	const list = [...document.querySelectorAll<HTMLButtonElement>("[data-agent]")].filter((el) => el.getClientRects().length > 0);
	if (list.length === 0) return;
	const i = list.indexOf(document.activeElement as HTMLButtonElement);
	const next = i < 0 ? list[by > 0 ? 0 : list.length - 1] : list[Math.min(list.length - 1, Math.max(0, i + by))];
	next.focus();
	next.scrollIntoView({ block: "nearest", behavior: "smooth" });
}

const BUCKETS: [Bucket, string][] = [
	["needs", "Needs you"],
	["working", "Working"],
	["idle", "Idle"],
	["stopped", "Stopped"],
];

/** Which filter pill an agent counts under. */
/** The repository an agent works in: its projects, or its sandbox name. */
function repoOf(r: Row): string {
	return r.workspace.projects.join(", ") || r.workspace.name;
}

/** A row's repositories as "owner/name" where the sandbox knows its GitHub origin, else the project's name. */
function reposOfRow(r: Row): string[] {
	return r.workspace.projects.map((p) => r.workspace.repos?.[p] ?? p);
}

/** A group's heading: the name its owner gave it, else its repositories. */
function groupTitle(g: Group<Row>): string {
	return g.name ?? (g.repos.length ? g.repos.join(" + ") : "No repository");
}

/** Rows grouped by repository, repositories in name order: the sidebar's order. */
function groupByRepo(list: Row[]): [string, Row[]][] {
	const by = new Map<string, Row[]>();
	for (const r of list) by.set(repoOf(r), [...(by.get(repoOf(r)) ?? []), r]);
	return [...by].sort(([a], [b]) => a.localeCompare(b));
}

const BY_REPO = "dine.agents.byRepo";

function readByRepo(): boolean {
	try {
		return localStorage.getItem(BY_REPO) !== "0";
	} catch {
		return true;
	}
}

/** A group's agents by state, most urgent first; states with none are left out. */
function GroupCounts({ c }: { c: Record<Bucket, number> }) {
	return (
		<span class="repo-counts">
			{c.needs > 0 && (
				<span class="rc-needs">
					<PillIcon kind="needs" />
					{c.needs}
					<span class="rc-word">need{c.needs === 1 ? "s" : ""} you</span>
				</span>
			)}
			{c.working > 0 && (
				<span>
					<PillIcon kind="working" />
					{c.working}
					<span class="rc-word">working</span>
				</span>
			)}
			{c.idle > 0 && (
				<span>
					<PillIcon kind="idle" />
					{c.idle}
					<span class="rc-word">idle</span>
				</span>
			)}
			{c.stopped > 0 && (
				<span>
					<PillIcon kind="stopped" />
					{c.stopped}
					<span class="rc-word">stopped</span>
				</span>
			)}
		</span>
	);
}

/** The small icon of a filter pill: a list for all, else the state's own mark (stopped draws as done). */
function PillIcon({ kind }: { kind: Bucket | "all" }) {
	if (kind === "all") return <Icon.list size={14} />;
	return <Glyph tone={kind === "stopped" ? "done" : kind} />;
}

/** A tiny state mark: a spinner while working or starting, an amber dot when it needs you, red when it failed, grey otherwise. */
function StateMark({ r }: { r: Row }) {
	const t = status(r).tone;
	return t === "working" || t === "starting" ? <span class="spinner state-mark" role="img" aria-label={status(r).text} /> : <i class={`state-dot ${t}`} role="img" aria-label={status(r).text} />;
}

/** What the sidebar shows as current: a list view, or one of the other screens. */
type Active = Nav | { kind: "schedules" } | { kind: "profile" } | { kind: "new" } | { kind: "settings" } | { kind: "config" } | { kind: "none" };

/** The app shell: sidebar and top bar around whichever screen is showing. */
function Shell({ dine, bulk, leaving, view, active, palette, setPalette, selected, onNav, onHome, onNew, onProfile, onSchedules, onConfig, onShell, onOpen, children }: { dine: Dine; bulk: Bulk; leaving: Leaving; view: View; active: Active; palette: boolean; setPalette: (open: boolean | ((open: boolean) => boolean)) => void; selected: { machine: string; agent: string } | null; onNav: (n: Nav) => void; onHome: () => void; onNew: () => void; onProfile: () => void; onSchedules: () => void; onConfig: () => void; onShell: () => void; onOpen: (r: Row) => void; children: ComponentChildren }) {
	const avatar = useAvatar(dine);
	const all = agentRows(dine);
	const machines = [...dine.states.values()];
	const me = useMe(dine, machines.find((m) => m.link === "online")?.machine);
	useTerminalTypeSync(dine, machines.find((m) => m.link === "online")?.machine, me);
	const [menu, setMenu] = useState(false);
	const [collapsed, setCollapsed] = useState(() => localStorageGet("dine.sidebar") === "collapsed");
	const toggle = () => {
		localStorageSet("dine.sidebar", collapsed ? "open" : "collapsed");
		setCollapsed(!collapsed);
	};
	const pick = (n: Nav) => {
		onNav(n);
		setMenu(false);
	};
	useOnRouteChange(() => setMenu(false));
	// A swipe to the left closes the drawer, as a phone's drawers do.
	const swipe = useRef<{ x: number; y: number } | null>(null);
	const swipeHandlers = {
		onTouchStart: (e: TouchEvent) => {
			const t = e.touches[0];
			swipe.current = menu && e.touches.length === 1 ? { x: t.clientX, y: t.clientY } : null;
		},
		onTouchEnd: (e: TouchEvent) => {
			const from = swipe.current;
			swipe.current = null;
			const t = e.changedTouches[0];
			if (from && t && swipeCloses(t.clientX - from.x, t.clientY - from.y)) setMenu(false);
		},
	};
	// A page's own bar opens the menu on a phone (page-header.tsx).
	useEffect(() => {
		const open = () => setMenu(true);
		addEventListener("dine:menu", open);
		return () => removeEventListener("dine:menu", open);
	}, []);
	// The Mac app's menu bar (desktop/src/macos.rs): New Agent, Command Bar, Settings.
	useEffect(() => {
		const run = (e: Event) => {
			const what = (e as CustomEvent<string>).detail;
			if (what === "new-agent") onNew();
			else if (what === "command-bar") setPalette(true);
			else if (what === "settings") onConfig();
		};
		addEventListener("dine:command", run);
		return () => removeEventListener("dine:command", run);
	}, [onNew, onConfig]);
	// Keyboard first on desktops: Ctrl K or / jumps, N starts an agent, P opens
	// the profile, J and K (or the arrows) walk the agents and Enter opens one.
	useEffect(() => {
		const on = (e: KeyboardEvent) => {
			if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") {
				e.preventDefault();
				setPalette((p) => !p);
				return;
			}
			// Cmd or Ctrl B folds the sidebar; in a terminal Ctrl B belongs to the program (tmux), so only Cmd does.
			if ((e.metaKey || e.ctrlKey) && !e.altKey && !e.shiftKey && e.key.toLowerCase() === "b") {
				if (e.ctrlKey && !e.metaKey && (e.target as HTMLElement | null)?.closest?.(".term-screen")) return;
				e.preventDefault();
				toggle();
				return;
			}
			// Shift+arrows extend the selection instead (bulk-view).
			if (palette || e.metaKey || e.ctrlKey || e.altKey || e.shiftKey || typing(e.target)) return;
			const go: Record<string, () => void> = {
				"/": () => setPalette(true),
				n: onNew,
				p: onProfile,
				s: onShell,
				j: () => moveFocus(1),
				ArrowDown: () => moveFocus(1),
				k: () => moveFocus(-1),
				ArrowUp: () => moveFocus(-1),
			};
			const f = go[e.key];
			if (f) {
				e.preventDefault();
				f();
			}
		};
		window.addEventListener("keydown", on);
		return () => window.removeEventListener("keydown", on);
	}, [palette, onNew, onProfile, onShell, collapsed]);
	useBulkKeys(bulk, palette);
	const on = (k: Active["kind"]) => (active.kind === k ? "active" : "");

	// Settings always show their sections in full: collapsed, the menu would lose its labels and has no button to open it.
	return (
		<div class={`app${collapsed && view.name !== "config" ? " collapsed" : ""}`}>
			<aside id="side-nav" class={`side${menu ? " open" : ""}`} aria-label="Navigation" {...hoverFollow} {...swipeHandlers}>
				<span class="side-hover" aria-hidden="true" />
				{view.name === "config" ? (
					<SettingsSideNav dine={dine} current={view.section} onBack={onHome} />
				) : (
					<>
						<div class="brand">
							<a class="brand-home" href="/" aria-label="dine, all agents" onClick={(e) => (e.preventDefault(), onHome())}>
								<Logo height={24} />
							</a>
							<button class="collapse-btn" aria-label={collapsed ? "Expand sidebar" : "Collapse sidebar"} aria-expanded={!collapsed} onClick={toggle}>
								<Icon.panel size={18} />
							</button>
						</div>
						{SIDE_GROUPS.map((g, gi) => (
							<section key={g.label} class="side-group-sec" aria-labelledby={`side-${g.label}`}>
								{gi > 0 && <hr class="side-rule" />}
								<h2 class="side-label" id={`side-${g.label}`}>
									{g.label}
								</h2>
						<nav class="nav side-main" aria-labelledby={`side-${g.label}`}>
							{g.sections.map(({ id, title }) => {
								const current = sectionOf(view, active.kind === "host") === id;
								const body = (
									<>
										{SIDE_ICON[id]}
										<span class="lbl">{title}</span>
										{id === "agents" && all.length > 0 && <b key={countAgents(all)} class="m-num">{countAgents(all)}</b>}
										{id === "hosts" && machines.length > 0 && <b>{machines.length}</b>}
									</>
								);
								const cls = `side-item${current ? " active" : ""}`;
								if (id === "agents")
									return (
										<button key={id} class={cls} aria-current={current ? "page" : undefined} onClick={onHome} title={title}>
											{body}
										</button>
									);
								if (id === "schedules")
									return (
										<button key={id} class={cls} aria-current={current ? "page" : undefined} onClick={onSchedules} title={title}>
											{body}
										</button>
									);
								return (
									<Link key={id} to={SECTION_VIEW[id]} class={cls} current={current} label={title}>
										{body}
									</Link>
								);
							})}
						</nav>
							</section>
						))}
						<div class="side-foot">
							<FleetCard machines={machines} rows={all} onOpen={() => goTo({ name: "hosts" })} />
							<div class="side-me">
								<button class={`side-item side-profile ${on("profile")}`} onClick={onProfile} title={me?.email ?? "Profile"} aria-label={avatar?.login || me?.email ? `Profile, ${avatar?.login ?? me?.email}` : "Profile"}>
									{me?.email ? <UserAvatar dine={dine} email={me.email} size={28} class="nav-avatar" /> : avatar ? <Face image={avatar.image} email="" size={28} class="nav-avatar" /> : <Icon.person size={18} />}
									<span class="lbl">{avatar?.login ?? me?.email?.split("@")[0] ?? "Profile"}</span>
								</button>
								<button class={`icon-btn side-gear ${on("config")}`} onClick={onConfig} title="Settings" aria-label="Settings">
									<Icon.settings size={18} />
								</button>
							</div>
						</div>
					</>
				)}
			</aside>
			{menu && <div class="nav-backdrop" aria-hidden="true" onClick={() => setMenu(false)} {...swipeHandlers} />}
			<div class="app-col">
				<header class="top">
					<button class="icon-btn menu-btn" aria-label="Open menu" aria-controls="side-nav" aria-expanded={menu} onClick={() => setMenu(!menu)}>
						<Icon.list size={20} />
					</button>
					<Logo height={22} />
					<span class="top-tools">
						<Bell dine={dine} />
						<button class="icon-btn" aria-label="Search" onClick={() => setPalette(true)}>
							<Icon.search size={18} />
						</button>
					</span>
				</header>
				<div class="shell-body">
					<div class="page" key={`${active.kind}:${selected ? selected.machine + selected.agent : ""}`}>
						{children}
					</div>
					<BulkBar dine={dine} bulk={bulk} />
				</div>
			</div>
			<Palette dine={dine} open={palette} rows={all} lineOf={(id) => lineIndex(dine, id)} onClose={() => setPalette(false)} onOpen={onOpen} onNav={pick} />
		</div>
	);
}

function AgentList({ dine, bulk, leaving, nav, filter, onFilter, onOpen, onNew }: { dine: Dine; bulk: Bulk; leaving: Leaving; nav: Nav; filter: Bucket | "all"; onFilter: (f: Bucket | "all") => void; onOpen: (r: Row) => void; onNew: () => void }) {
	const all = agentRows(dine);
	const machines = [...dine.states.values()];
	const loading = machines.every((m) => m.link === "connecting") && all.length === 0;
	// First run: a machine answers and nothing runs anywhere. With none answering, the host rows say why.
	const empty = !loading && all.length === 0 && machines.every((m) => m.link === "online");
	const setFilter = onFilter;
	const host = nav.kind === "host" ? machines.find((m) => m.machine.id === nav.id) : undefined;
	const scoped = nav.kind === "host" ? all.filter((r) => r.machine.id === nav.id) : nav.kind === "repo" ? all.filter((r) => repoOf(r) === nav.name) : nav.kind === "needs" ? all.filter((r) => bucketOf(r) === "needs") : all;
	// Shells list under All only: they are not agents in any state.
	const count = (b: Bucket) => scoped.filter((r) => !isShell(r.agent.harness) && bucketOf(r) === b).length;
	const shown = filter === "all" ? scoped : scoped.filter((r) => !isShell(r.agent.harness) && bucketOf(r) === filter);
	// Grouped by repository unless the person chose one list; the choice is kept on this device.
	const [byRepo, setByRepoState] = useState(readByRepo);
	const setByRepo = (on: boolean) => {
		setByRepoState(on);
		try {
			localStorage.setItem(BY_REPO, on ? "1" : "0");
		} catch {
			// Storage refused (a private window): the choice lasts while the page is open.
		}
	};
	const [folded, setFolded] = useState<Set<string>>(new Set());
	const [renaming, setRenaming] = useState<Group<Row> | null>(null);
	const [renamingAgent, setRenamingAgent] = useState<Row | null>(null);
	const [query, setQuery] = useState("");
	const found = shown.filter((r) => matches([subtitle(r), repoOf(r), r.machine.name, status(r).text], query));
	const groups: Group<Row>[] = byRepo ? groupRows(found, reposOfRow, (r) => (isShell(r.agent.harness) ? null : bucketOf(r)), (r) => (r.workspace.group ? { name: r.workspace.group, owner: r.workspace.owner } : undefined)) : [{ key: "", repos: [], rows: found, counts: { needs: 0, working: 0, idle: 0, stopped: 0 } }];
	const groupKey = (g: Group<Row>) => g.key;
	const heading = nav.kind === "needs" ? "Needs you" : nav.kind === "repo" ? nav.name : host ? host.machine.name : "All agents";
	// What the list shows, in its order: what select all takes and Shift ranges run over.
	const order = groups.flatMap((g) => (folded.has(groupKey(g)) ? [] : g.rows.map(rowKey)));
	// Rows glide when agents arrive, leave or change place; a new tab, search or arrangement redraws still.
	const listMotion = useListMotion<HTMLElement>(`${nav.kind}:${nav.kind === "host" ? nav.id : nav.kind === "repo" ? nav.name : ""}|${filter}|${query}|${byRepo}`);

	return (
		<main class={`main${bulk.sel.keys.size || bulk.mode ? " picking" : ""}`} data-pick-scope>
			{/* The page's heading, as on every page; a phone's bar names the page instead (design.css). */}
			<div class="page-head">
				<div class="head-text">
					<h1 class="head-with-icon">
						{host ? <HostAvatar id={host.machine.id} /> : nav.kind === "repo" ? <Icon.folder size={24} /> : nav.kind === "needs" ? <PillIcon kind="needs" /> : <Icon.list size={24} />}
						{heading}
					</h1>
				</div>
			</div>
			{host && <HostUsagePanel m={host} />}
			{/* One toolbar, as Linear's lists have it: the status filters on the left; search, the arrangement and
			    Select all on the right. */}
			{!loading && all.length > 0 && (
				<div class="ag-toolbar">
					<Segmented
						label="Filter"
						class="pills"
						value={filter}
						onChange={setFilter}
						options={[
							{
								value: "all" as const,
								icon: <PillIcon kind="all" />,
								label: (
									<span>
										All <b key={countAgents(scoped)} class="m-num">{countAgents(scoped)}</b>
									</span>
								),
							},
							...BUCKETS.map(([b, word]) => ({
								value: b,
								icon: <PillIcon kind={b} />,
								label: (
									<span>
										{word} <b key={count(b)} class="m-num">{count(b)}</b>
									</span>
								),
							})),
						]}
					/>
					<div class="ag-tools">
						<label class="tbl-search">
							<Icon.search size={15} />
							<input type="search" placeholder="Filter this list" value={query} onInput={(e) => setQuery(e.currentTarget.value)} aria-label="Search by agent, repository or machine" />
						</label>
						<div class="ag-arrange" role="group" aria-label="Arrange">
							<button type="button" class="icon-btn" aria-pressed={!byRepo} aria-label="One list" title="One list" onClick={() => setByRepo(false)}>
								<Icon.list size={16} />
							</button>
							<button type="button" class="icon-btn" aria-pressed={byRepo} aria-label="By repository" title="By repository" onClick={() => setByRepo(true)}>
								<Icon.folder size={16} />
							</button>
						</div>
						{!empty && <PickAll bulk={bulk} order={order} />}
					</div>
				</div>
			)}
			{loading ? (
				<p class="ag-note" aria-busy="true">
					<span class="spinner" aria-hidden="true" />
					Connecting to {machines.length === 1 ? machines[0].machine.name : "your machines"}.
				</p>
			) : empty ? (
				<Empty onNew={onNew} machines={machines} />
			) : (
				<>
					<section ref={listMotion} class={`ag-table${byRepo ? " grouped" : ""}`} aria-label="Agents">
						<div class="tbl-head" aria-hidden="true">
							<span>Agent</span>
							<span data-col="repo">Repository</span>
							<span data-col="host">Machine</span>
							<span data-col="memory">Memory</span>
							<span>Status</span>
							<span>Time</span>
						</div>
						{groups.map((g) => {
							const key = groupKey(g);
							const shut = folded.has(key);
							return (
								<div key={key} class="tbl-group">
									{byRepo && (
										<h2 class="repo-title" data-motion-key={`group:${key}`}>
											<button type="button" class="repo-fold" aria-expanded={!shut} onClick={() => setFolded((f) => { const n = new Set(f); if (n.has(key)) n.delete(key); else n.add(key); return n; })}>
												<span class="repo-chev" aria-hidden="true">
													<Icon.chevronDown size={14} />
												</span>
												<span class="repo-faces" aria-hidden="true">
													{g.repos.length === 0 ? <Icon.folder size={16} /> : g.repos.slice(0, 3).map((n) => <Face key={n} image={n.includes("/") ? chipAvatar(`https://github.com/${n}`, [], 32) : null} email={n.split("/")[0]} size={18} lazy />)}
												</span>
												<span class="repo-names" title={g.name && g.repos.length ? g.repos.join(" + ") : undefined}>
													{groupTitle(g)}
												</span>
											</button>
											<button type="button" class="icon-btn repo-rename" aria-label={`Rename the group ${groupTitle(g)}`} title="Rename group" onClick={() => setRenaming(g)}>
												<Icon.pencil size={16} />
											</button>
											<GroupCounts c={g.counts} />
										</h2>
									)}
									{!shut && (
										<ul class="ag-rows">
											{g.rows.map((r) => (
												<AgentRow key={r.machine.id + r.agent.id} dine={dine} bulk={bulk} leaving={leaving} order={order} r={r} onOpen={onOpen} onRename={setRenamingAgent} />
											))}
										</ul>
									)}
								</div>
							);
						})}
						{shown.length > 0 && found.length === 0 && <p class="tbl-none">No agent matches “{query.trim()}”.</p>}
					</section>
					{shown.length === 0 && <HostNote m={host ?? machines.find((x) => x.link !== "online")} empty={all.length === 0} gateway={dine.gateway} filtered={scoped.length > 0} />}
				</>
			)}
			{renaming && <RenameGroupDialog dine={dine} rows={renaming.rows} current={groupTitle(renaming)} onClose={() => setRenaming(null)} />}
			{renamingAgent && <RenameAgentDialog dine={dine} row={renamingAgent} onClose={() => setRenamingAgent(null)} />}
		</main>
	);
}

/** The sidebar's foot: which kinds of agent run, how many machines answer, and how busy the fleet is. */
function FleetCard({ machines, rows: list, onOpen }: { machines: MachineState[]; rows: Row[]; onOpen: () => void }) {
	if (machines.length === 0) return null;
	const agents = list.filter((r) => !isShell(r.agent.harness));
	const online = machines.filter((m) => m.link === "online").length;
	const working = agents.filter((r) => bucketOf(r) === "working").length;
	const away = machines.find((m) => m.link === "offline");
	return (
		<button class="fleet-card" onClick={onOpen} title="Hosts">
			<span class="fleet-top">
				<span class="fleet-title">{`${online} of ${machines.length} ${machines.length === 1 ? "machine" : "machines"} online`}</span>
				<i class={`fleet-dot${online === 0 ? " off" : ""}`} aria-hidden="true" />
			</span>
			<span class="fleet-bar" role="img" aria-label={`${working} of ${agents.length} agents working`}>
				<Meter value={agents.length ? working / agents.length : 0} steady />
			</span>
			<span class="fleet-sub">{`${working} of ${agents.length} ${agents.length === 1 ? "agent" : "agents"} working`}</span>
			{away && (
				<span class="fleet-away">
					<i aria-hidden="true" />
					{`${away.machine.name} is not answering`}
				</span>
			)}
		</button>
	);
}

/** /hosts: every machine, its load, how many agents it runs and whether it answers; each opens its own list. */
function HostsPage({ dine, onHost }: { dine: Dine; onHost: (id: string) => void }) {
	const machines = [...dine.states.values()];
	const all = agentRows(dine);
	const now = Date.now();
	const online = machines.filter((m) => m.link === "online").length;
	const agents = countAgents(all);
	const away = machines.filter((m) => m.link === "offline");
	return (
		<main class="main hosts-page">
			<div class="hosts-head">
				<div>
					<h1>Hosts</h1>
					<p class="sub">{`${machines.length} ${machines.length === 1 ? "machine" : "machines"} · ${online} online · ${agents} ${agents === 1 ? "agent" : "agents"}`}</p>
				</div>
				<Button class="btn-primary" icon={Icon.plus} onClick={() => goTo({ name: "config", section: "machines" })}>
					Add machine
				</Button>
			</div>
			{away.map((m) => (
				<div key={m.machine.id} class="hosts-away" role="status">
					<Icon.alert size={18} />
					<span class="hosts-away-text">
						<b>{`${m.machine.name} is offline`}</b>
						<span>{offlineText(m.machine.name, m.offlineSince, now)}</span>
					</span>
					<Button class="btn-quiet" onClick={() => onHost(m.machine.id)}>
						How to fix
					</Button>
				</div>
			))}
			<ul class="hosts-grid">
				{machines.map((m) => {
					const label = showsReconnecting(m, now) ? "Reconnecting" : m.link === "offline" ? (m.offlineSince ? `Offline since ${new Date(m.offlineSince).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })}` : "Offline") : m.link === "online" ? "Online" : "Connecting";
					const n = countAgents(all.filter((r) => r.machine.id === m.machine.id));
					const g = m.link === "online" && m.usage ? glance(m.usage) : null;
					const hue = hostHue(m.machine.id);
					return (
						<li key={m.machine.id} class={`host-card${m.link === "offline" ? " off" : ""}`}>
							<button type="button" class="host-card-btn" onClick={() => onHost(m.machine.id)} aria-label={`${m.machine.name}, ${label}, ${n} ${n === 1 ? "agent" : "agents"}`}>
								<span class="host-card-top">
									{m.os ? (
										<span class="host-tile os">
											<OsMark os={m.os} size={40} />
										</span>
									) : (
										<span class="host-tile" aria-hidden="true" style={{ background: `hsl(${hue} 35% 13%)`, color: `hsl(${hue} 70% 72%)` }}>
											{m.machine.name.charAt(0).toUpperCase()}
										</span>
									)}
									<span class="host-card-id">
										<span class="host-card-name">{m.machine.name}</span>
										{m.os && <span class="host-card-os" title={osTitle(m.os)}>{osLabel(m.os)}</span>}
										<span class="host-card-state">
											<i class={m.link === "online" ? "on" : m.link === "offline" ? "off" : ""} aria-hidden="true" />
											{label}
										</span>
									</span>
									<span class="host-card-n">
										<b>{n}</b>
										<small>{n === 1 ? "agent" : "agents"}</small>
									</span>
								</span>
								<span class="host-card-use">
									<HostGauge name="CPU" value={g?.cpu ?? null} />
									<HostGauge name="Memory" value={g?.memory ?? null} />
								</span>
							</button>
						</li>
					);
				})}
			</ul>
			<Link to={{ name: "network" }} class="hosts-net" label="Network: which sandbox called which host, on every machine">
				<Icon.network size={16} />
				<span>See which sandbox called which host, on every machine</span>
				<span class="hosts-net-go">Network →</span>
			</Link>
		</main>
	);
}

/** A machine's colour, the same one its avatar uses, from its id. */
function hostHue(id: string): number {
	let h = 2166136261;
	for (let i = 0; i < id.length; i++) h = Math.imul(h ^ id.charCodeAt(i), 16777619) >>> 0;
	return h % 360;
}

/** One of a host card's two meters: its name and percent over a thin bar; "n/a" while the machine does not report. */
function HostGauge({ name, value }: { name: string; value: number | null }) {
	const pct = value === null ? null : Math.round(value * 100);
	return (
		<span class="host-gauge">
			<span class="host-gauge-head">
				<span>{name}</span>
				<span class="host-gauge-n">{pct === null ? "n/a" : `${pct}%`}</span>
			</span>
			<Meter value={value} />
		</span>
	);
}

/** The strip of three figures over the list: what waits on the person, what runs, what rests. */
/** Agents by machine in one line: how many machines answer, a bar split by machine, and each machine's count. */
function MachineStrip({ rows: list, machines }: { rows: Row[]; machines: MachineState[] }) {
	const agents = list.filter((r) => !isShell(r.agent.harness));
	const per = machines.map((m) => ({ m, n: agents.filter((r) => r.machine.id === m.machine.id).length })).sort((a, b) => b.n - a.n);
	const pct = shares(per.map((p) => p.n));
	const online = machines.filter((m) => m.link === "online").length;
	return (
		<section class="mc" aria-label="Agents by machine">
			<span class="mc-title">{`${online} of ${machines.length} machines`}</span>
			<div class="mc-bar" role="img" aria-label={per.map((p, i) => `${p.m.machine.name} ${pct[i]}%`).join(", ")}>
				{per.map((p, i) => pct[i] > 0 && <i key={p.m.machine.id} class={`c${Math.min(i, 3)}`} style={{ flexGrow: pct[i] }} />)}
			</div>
			<ul class="mc-legend">
				{per.map((p, i) => (
					<li key={p.m.machine.id} class={p.m.link === "online" ? "" : "off"} title={p.m.link === "online" ? undefined : `${p.m.machine.name} is not answering`}>
						<i class={`c${Math.min(i, 3)}`} />
						{p.m.machine.name} <b key={p.n} class="m-num">{p.m.link === "online" ? p.n : "off"}</b>
					</li>
				))}
			</ul>
		</section>
	);
}

/** Why a list is empty: nothing matches the pill, or the machine is away or has no agents. */
function HostNote({ m, empty, gateway, filtered }: { m: MachineState | undefined; empty: boolean; gateway: string | null; filtered: boolean }) {
	if (filtered)
		return (
			<p class="ag-note">
				<Icon.search size={18} />
				No agents match.
			</p>
		);
	if (!m)
		return (
			<p class="ag-note">
				{empty ? <Icon.bot size={18} /> : <Icon.check size={18} />}
				{empty ? "No agents yet." : "Nothing needs you."}
			</p>
		);
	const n = lineNote(m.link, m.machine.name, gateway, false);
	return (
		<p class="ag-note">
			{m.link === "online" ? <Icon.bot size={18} /> : <Icon.unplugged size={18} />}
			<span>
				<strong>{n.title}</strong> {n.text}
			</span>
		</p>
	);
}

/** An agent's address opened before its machine has listed its sandboxes: the agent shows once it does. */
function AgentWaiting({ machine }: { machine: MachineState | null }) {
	const name = machine?.machine.name || "its machine";
	const offline = machine?.link === "offline";
	return (
		<div class="agent-waiting" role="status">
			{offline ? <Icon.unplugged size={22} /> : <span class="spinner" aria-hidden="true" />}
			<p>
				<strong>{offline ? `${name} is offline` : `Connecting to ${name}`}</strong>
				{offline ? `${offlineText(name, machine!.offlineSince, Date.now())} This agent opens when it answers.` : "This agent opens as soon as it answers."}
			</p>
		</div>
	);
}

/** One agent: its mark, what it was asked, its state and last words, where it runs and for how long. */
function AgentRow({ dine, bulk, leaving, order, r, onOpen, onRename }: { dine: Dine; bulk: Bulk; leaving: Leaving; order: readonly string[]; r: Row; onOpen: (r: Row) => void; onRename: (r: Row) => void }) {
	const act = activityLine(r.agent.activity, 90);
	return (
		<li class={`ag-row pick-row${bulk.sel.keys.has(rowKey(r)) ? " picked" : ""}`} data-motion-key={rowKey(r)}>
			<PickBox bulk={bulk} order={order} k={rowKey(r)} label={subtitle(r)} />
			<button class="ag-row-btn" {...pickable(bulk, order, rowKey(r), () => onOpen(r))} data-agent={r.agent.id} data-stop={r.agent.id}>
				<span class="c-agent">
					<KindTile brand={brandOf(r.agent.harness)} />
					<span class="ag-row-main">
						<span class="ag-row-head">
							<ClippedText class="ag-row-title" text={subtitle(r)} />
							<BareBadge of={r.workspace} />
						</span>
						{act && <span class="ag-act">{act}</span>}
					</span>
				</span>
				<span class="c-repo">
					{reposOfRow(r)[0]?.includes("/") && <Face image={chipAvatar(`https://github.com/${reposOfRow(r)[0]}`, [], 32)} email={reposOfRow(r)[0].split("/")[0]} size={16} lazy />}
					<span class="c-repo-name">{repoOf(r)}</span>
				</span>
				<span class="c-host">
					<OsMark os={dine.states.get(r.machine.id)?.os} size={14} />
					<span class="c-host-name">{r.machine.name}</span>
				</span>
				<ListVitals usage={dine.states.get(r.machine.id)?.usage} workspace={r.workspace} />
				<span class="c-status">
					<AgentState r={r} />
				</span>
				<Elapsed since={r.agent.since} label={status(r).text} />
			</button>
			<CardActions dine={dine} r={r} leaving={leaving} onOpen={(agent) => onOpen({ ...r, sandbox: undefined, agent: { ...r.agent, id: agent } })} onRename={onRename} />
		</li>
	);
}

/** Open a shell, stop the agent and delete it (with its sandbox when it is the last); stop and delete ask once more. */
function CardActions({ dine, r, leaving, onOpen, onRename }: { dine: Dine; r: Row; leaving: Leaving; onOpen: (agent: string) => void; onRename: (r: Row) => void }) {
	const stop = choices(r, dine.states.get(r.machine.id)?.link ?? "offline").find((c) => c.op === "stop_agent");
	const blocked = shellBlocker(dine, r);
	return (
		<span class="card-actions">
			{!r.sandbox && !isShell(r.agent.harness) && <Button class="btn-quiet card-act" title="Rename" aria-label={`Rename ${subtitle(r)}`} onClick={() => onRename(r)} icon={Icon.pencil} />}
			<Button class="btn-quiet card-act" disabled={blocked !== null} title={blocked ?? "Open shell"} aria-label={`Open shell in ${title(r)}`} onClick={() => void openShell(dine, r, (agent) => onOpen(agent))} icon={Icon.terminal} />
			{stop && (
				<ConfirmButton class="btn-quiet card-act" disabled={stop.disabled !== null} label={isShell(r.agent.harness) ? "Close shell" : `Stop ${subtitle(r)}`} confirm={isShell(r.agent.harness) ? "Close?" : "Stop?"} onConfirm={() => void act(dine, r, "stop_agent", () => {})} icon={Icon.stop} />
			)}
			<DeleteAgentButton dine={dine} row={r} class="card-act" leaving={leaving} />
		</span>
	);
}

type Item = Hit & { run?: () => void; arm?: () => boolean; armed?: boolean; line?: number; os?: HostOs };

/** A result's icon, by the name its source gave. */
function hitIcon(name: string | undefined): JSX.Element | undefined {
	if (!name) return undefined;
	if (name.startsWith("section:")) {
		const I = SECTION_ICON[name.slice("section:".length) as keyof typeof SECTION_ICON];
		return I ? <I size={16} /> : undefined;
	}
	if (name === "github") return <GitHubMark size={16} />;
	const I = (Icon as Record<string, ((p: { size?: number }) => JSX.Element) | undefined>)[name];
	return I ? <I size={16} /> : undefined;
}

/** Jump to any place in the app by typing a few letters; stop or delete only by choosing one. Desktop: Ctrl K or /. */
function Palette({ dine, open, rows: list, lineOf, onClose, onOpen, onNav }: { dine: Dine; open: boolean; rows: Row[]; lineOf: (machine: string) => number; onClose: () => void; onOpen: (r: Row) => void; onNav: (n: Nav) => void }) {
	const { mounted, closing } = usePresence(open, 180);
	const [q, setQ] = useState("");
	// null: the default, the first result that ends no work.
	const [sel, setSel] = useState<number | null>(null);
	const field = useRef<HTMLTextAreaElement>(null);
	useGrow(field, q);
	const { actions: lifecycle, disarm } = usePaletteActions(dine, list);
	const { data: defs } = useAgentDefs(dine);
	const { data: docs } = useArtifacts(dine);
	const { data: scheds } = useSchedules(dine);
	const gh = useGithub(dine);
	const asker = useAsk(dine);
	const { ask } = asker;
	useLayoutEffect(() => {
		if (open) {
			setQ("");
			setSel(null);
			disarm();
			asker.reset();
			field.current?.focus();
		}
	}, [open]);
	if (!mounted) return null;
	const sources: Sources = {
		rows: list,
		machines: [...dine.states.values()],
		workflows: defs.defs,
		schedules: scheds.schedules.filter((x) => !x.deleted),
		github: gh.feeds.flatMap((f) => [...f.account.needs, ...f.account.mine]),
		artifacts: docs.list,
	};
	const items: Item[] = [
		...allHits(sources).map((h) => (h.to && "row" in h.to ? { ...h, line: lineOf(h.to.row.machine.id), os: dine.states.get(h.to.row.machine.id)?.os } : h)),
		...lifecycle.map((a) => ({ key: a.key, group: "Stop or delete", label: a.label, sub: a.sub, run: a.run, arm: a.arm, armed: a.armed, danger: true })),
	];
	const found = search(items, q) as Item[];
	// A sentence that asks for something: first, a result that has dine set it up.
	const askItem: Item = { key: "ask", group: "Set it up", label: q.trim(), sub: "dine fills in the form from this. Nothing starts until you confirm.", icon: "sparkles" };
	const shown = withAsk(found, q, askItem);
	const at = sel === null ? firstChoice(shown) : Math.min(sel, shown.length - 1);
	/** Stops the ask and goes back to the sentence, to edit or ask again. */
	const backToSentence = () => {
		asker.reset();
		field.current?.focus();
	};
	// Esc while asking, or on its error, cancels it; otherwise it closes the bar.
	const cancelOrClose = () => (ask.state === "asking" || ask.state === "error" ? backToSentence() : onClose());
	const go = (t: Target) => ("row" in t ? onOpen(t.row) : "nav" in t ? onNav(t.nav) : goTo(t.view));
	/** The sentence as typed or dictated: a new search, and any ask is dropped. */
	const typed = (v: string) => {
		setQ(v);
		setSel(null);
		disarm();
		if (ask.state !== "idle") asker.reset();
	};
	const pick = (it: Item | undefined) => {
		if (it?.key === "ask") return void asker.run(q.trim());
		if (!it || it.arm?.()) return;
		onClose();
		if (it.to) go(it.to);
		else it.run?.();
	};
	const option = (it: Item, i: number) => (
		<li key={it.key} id={`pal-${i}`} role="option" aria-selected={i === at} data-key={it.key} class={`${i === at ? "on " : ""}${it.tone ? `tone-${it.tone}` : "action"}${it.danger ? " danger" : ""}${it.armed ? " armed" : ""}`} onMouseMove={() => setSel(i)} onClick={() => pick(it)}>
			{it.tone ? (
				<span class="pal-chip">
					<Glyph tone={it.tone} />
				</span>
			) : (
				<span class="pal-icon">{it.danger ? (lifecycle.find((a) => a.key === it.key)?.icon ?? null) : hitIcon(it.icon)}</span>
			)}
			<span class="pal-main">
				{it.bare ? (
					<span class="pal-label-line">
						<span class="pal-label">{it.label}</span>
						<BareBadge of={{ bare: {} }} />
					</span>
				) : (
					<span class="pal-label">{it.label}</span>
				)}
				<span class="pal-sub">
					{it.machine !== undefined && <LineBadge name={it.machine} line={it.line ?? 0} os={it.os} />}
					<span class="pal-sub-text">{it.sub}</span>
				</span>
			</span>
			{it.side && <span class={`pal-state ${it.tone}`}>{it.side}</span>}
			{it.keys && <Kbd keys={it.keys} />}
		</li>
	);
	const listed = shown.flatMap((it, i) => [
		...(i === 0 || shown[i - 1].group !== it.group
			? [
					<li key={`g:${it.group}`} class="pal-group" role="presentation">
						{it.group}
					</li>,
				]
			: []),
		option(it, i),
	]);
	return (
		<div class={`palette-wrap${closing ? " closing" : ""}`}>
			<div class="palette-scrim" onClick={onClose} />
			<div
				class={`palette${ask.state === "ready" && (ask.proposal.kind === "start_agent" || ask.proposal.kind === "start_workflow") ? " proposing" : ""}`}
				role="dialog"
				aria-modal="true"
				aria-label="Search"
				onKeyDown={(e) => {
					if (e.key !== "Escape" || e.defaultPrevented || ask.state === "idle") return;
					e.preventDefault();
					cancelOrClose();
				}}
			>
				<div class="pal-input">
					<Icon.search size={18} />
					<Dictate dine={dine} onValue={typed} onSend={() => pick(shown[at])}>
					<textarea
						ref={field}
						role="combobox"
						aria-expanded="true"
						aria-controls="pal-list"
						aria-activedescendant={at >= 0 ? `pal-${at}` : undefined}
						aria-label="Search agents, workflows, hosts and pages, or say what to do"
						placeholder="Search, or say what to do"
						rows={1}
						value={q}
						autoCapitalize="off"
						autoCorrect="off"
						spellcheck={false}
						onInput={(e) => typed(e.currentTarget.value)}
						onKeyDown={(e) => {
							if (e.key === "Escape") cancelOrClose();
							else if (e.key === "ArrowDown") setSel(Math.min(shown.length - 1, at + 1));
							else if (e.key === "ArrowUp") setSel(Math.max(0, at - 1));
							// Shift Enter starts a new line in a long request; Enter acts.
							else if (e.key === "Enter" && !e.shiftKey && !e.isComposing) pick(shown[at]);
							else return;
							e.preventDefault();
						}}
					/>
					</Dictate>
					<Kbd keys={["esc"]} />
				</div>
				{ask.state !== "idle" ? (
					<AskPane dine={dine} ask={ask} onClose={onClose} onBack={backToSentence} onRetry={() => void asker.run(ask.text)} onFocus={asker.focusOn} />
				) : (
				<>
				<ul id="pal-list" role="listbox" aria-label="Results">
					{listed}
					{shown.length === 0 && (
						<li class="pal-none" role="presentation">
							Nothing matches {q.trim()}.
						</li>
					)}
				</ul>
				<p class="pal-foot" aria-hidden="true">
					<span>
						<Kbd keys={["↑", "↓"]} />
						Move
					</span>
					<span>
						<Kbd keys={["⏎"]} />
						Open
					</span>
					<span>
						<Kbd keys={["esc"]} />
						Close
					</span>
				</p>
				</>
				)}
			</div>
		</div>
	);
}

/** First run: the machine's line is drawn, and its first stop is waiting. */
function Empty({ onNew, machines }: { onNew: () => void; machines: MachineState[] }) {
	const one = machines.length === 1 ? machines[0].machine.name : null;
	return (
		<section class="empty-line">
			<div class="empty-map" aria-hidden="true">
				<span class="empty-plate line-0">
					<MachineMark os={machines[0]?.os} />
					{machines[0]?.machine.name}
				</span>
				<span class="empty-rail line-0" />
				<span class="empty-stop" />
				<span class="empty-track" />
			</div>
			<div class="empty-copy">
				<h2>No agents on {one ?? "your machines"} yet</h2>
				<p class="lead">Start one and it works in its own sandbox on {one ?? "the machine you pick"}. Close this {desktop ? "window" : "tab"} whenever you like; it keeps going.</p>
				<Button class="btn-primary btn-large" onClick={onNew} icon={Icon.plus}>
					Start an agent
				</Button>
				<div class="hero-or">
					<span>Or from a terminal on {one ?? "any machine"}</span>
					<Command text={`dine new https://github.com/owner/repo --agent claude "fix the failing test"`} />
				</div>
			</div>
		</section>
	);
}

/** Shown to someone the proxy signed in but the owner has not added. */
function NotListed({ message }: { message: string }) {
	const email = /^not_listed:([^:\s]+@[^:\s]+):/.exec(message)?.[1];
	return (
		<main class="center" role="alert">
			<Logo height={28} />
			<h1>You are not on the list</h1>
			<p class="hint">{email ? `${email} is signed in, but the owner has not added it to this dine.` : "The sign-in did not say who you are."} Ask the owner to add you, then reload this page.</p>
		</main>
	);
}

function Starting() {
	return (
		<main class="screen" aria-busy="true">
			<div class="center starting">
				<span class="boot-art">
					<Mark size={56} />
				</span>
				<span class="boot-rail" aria-hidden="true">
					<span class="pulse" />
				</span>
				<p class="lead">Starting dine…</p>
			</div>
		</main>
	);
}

function Broken({ message }: { message: string }) {
	const [copied, setCopied] = useState(false);
	return (
		<main class="screen broken-screen">
			<div class="broken-col">
				<Logo height={24} />
				<h1>dine couldn't start</h1>
				<p class="lead">Reload the page. If it keeps happening, this browser may be blocking WebAssembly or storage for this site.</p>
				<div class="broken-term">
					<div class="broken-term-bar" aria-hidden="true">
						<i />
						<i />
						<i />
						<span>error</span>
					</div>
					<pre class="broken-term-text">{message}</pre>
				</div>
				<div class="broken-btns">
					<Button class="btn-primary" onClick={() => location.reload()} icon={Icon.refresh}>
						Reload
					</Button>
					<Button class="btn-quiet" onClick={() => void copy(message).then((ok) => setCopied(ok))} icon={copied ? Icon.check : Icon.copy}>
						<span key={String(copied)} class="m-swap">
							{copied ? "Copied" : "Copy error"}
						</span>
					</Button>
				</div>
			</div>
		</main>
	);
}

function localStorageGet(k: string): string | null {
	try {
		return localStorage.getItem(k);
	} catch {
		return null;
	}
}

function localStorageSet(k: string, v: string) {
	try {
		localStorage.setItem(k, v);
	} catch {}
}

/**
 * In the desktop app the page is the whole window: the web page menu
 * (Back, Reload) never shows, except where it is useful: on fields, the
 * terminal and selected text, where it copies and pastes.
 */
function nativeWindow() {
	document.documentElement.classList.add("desktop-app");
	document.addEventListener("contextmenu", (e) => {
		const t = e.target instanceof Element ? e.target : null;
		const editable = t?.closest("input, textarea, [contenteditable], .xterm");
		if (!editable && !window.getSelection()?.toString()) e.preventDefault();
	});
}

function Root() {
	const [dine, setDine] = useState<Dine | null>(null);
	const [err, setErr] = useState<string | null>(null);
	const demo = demoScenario();
	useEffect(() => {
		if (demo === "broken") return setErr("TypeError: Load failed");
		if (demo) {
			knowRepos(DEMO_REPOS);
			offerTours();
			if (TOUR) playHere(TOUR, { fresh: () => location.replace(TOUR_START) });
			return setDine(startDemo(demo));
		}
		Dine.start().then(setDine, (e) => setErr(String(e)));
	}, []);
	useMemo(() => {
		// An image in an agent's or a stranger's text loads only when clicked (markdown.ts).
		installRemoteImages();
		if (desktop) return nativeWindow();
		watchVersion();
		if (!demo && "serviceWorker" in navigator) navigator.serviceWorker.register("/sw.js").catch(() => {});
	}, []);
	if (err) return <Broken message={err} />;
	if (!dine) return <Starting />;
	return (
		<>
			<App dine={dine} />
			<UpdateBar />
			<Toasts />
		</>
	);
}

startTweak();
render(<Root />, document.getElementById("app")!);
