// The orchestrator chat's logic (docs/design/orchestrator.md), apart from the
// page: merging what a poll returns, the fixed words a proposal card shows,
// the request an approved proposal sends and where, and which links in the
// orchestrator's Markdown are the app's own pages.

import { presetName, signInKind, signIns } from "./presets.ts";
import { parseRoute } from "./route.ts";
import type { ChatItem, CredInfo, Harness, Orchestrator, MachineInfo, PolicyChange, PresetInfo, ProjectSource, Proposal, Request, Response, WorkspaceInfo } from "./types";

/** `shown` with `got` merged in by id: an item that came back changed replaces the one shown, never with an older copy. */
export function mergeItems(shown: ChatItem[], got: ChatItem[]): ChatItem[] {
	const byId = new Map(shown.map((i) => [i.id, i]));
	for (const i of got) {
		const had = byId.get(i.id);
		if (!had || had.rev <= i.rev) byId.set(i.id, i);
	}
	return [...byId.values()].sort((a, b) => a.id - b.id);
}

/** A message the owner sent that no poll has brought back yet: shown at once, in their words. */
export interface Sent {
	key: number;
	text: string;
}

/** `sent` less one message for each owner message in `got` that `shown` did not have yet. */
export function settleSent<T extends Sent>(sent: T[], shown: ChatItem[], got: ChatItem[]): T[] {
	const had = new Set(shown.map((i) => i.id));
	const left = [...sent];
	for (const i of got) {
		if (i.from !== "owner" || had.has(i.id)) continue;
		const at = left.findIndex((s) => s.text === i.text);
		if (at >= 0) left.splice(at, 1);
	}
	return left;
}

/** The text to send for what the owner typed, cleaned as the machine keeps it (no control characters but newline and tab); null when blank. */
export function outgoing(typed: string): string | null {
	const text = [...typed].filter((c) => c === "\n" || c === "\t" || !/\p{Cc}/u.test(c)).join("").trim();
	return text ? text : null;
}

/** A sandbox the app lists, and the machine it runs on. */
export interface Place {
	machine: MachineInfo;
	workspace: WorkspaceInfo;
}

/** What the app itself knows of the fleet: never anything the orchestrator wrote. */
export interface Fleet {
	places: Place[];
	machines: MachineInfo[];
	/** Where a new agent starts when a proposal names no machine. */
	controlPlane: MachineInfo | undefined;
}

/** A piece of a card's sentence: fixed words, a value from the proposal's fields (shown apart), or a name from the
 * app's own list (a sandbox's, a machine's), kept whole on one line. */
export type Part = string | { value: string } | { name: string };

/** What a proposal card shows: its sentence, where a new agent runs, and the prompt or the exact answer it would type. */
export interface Card {
	title: Part[];
	/** For an answer: the agent's screen when the orchestrator asked, as dine read it. */
	screen?: string;
	where?: string;
	block?: { kind: "prompt" | "code"; text: string };
}

/** A card's sentence as plain text. */
export function plain(parts: Part[]): string {
	return parts.map((p) => (typeof p === "string" ? p : "value" in p ? p.value : p.name)).join("");
}

const UNKNOWN = "not in your list of sandboxes";

/** The sandbox `id` is in, with the agent's own sandbox found by the agent first. */
function placeOf(fleet: Fleet, workspace: string, agent?: string): Place | undefined {
	return (agent !== undefined ? fleet.places.find((p) => p.workspace.agents.some((a) => a.id === agent)) : undefined) ?? fleet.places.find((p) => p.workspace.id === workspace);
}

/** The workspace an agent id names: `<workspace>` or `<workspace>.<n>`. */
export const workspaceOfAgent = (agent: string) => agent.split(".")[0];

function machineNamed(fleet: Fleet, idOrName: string): MachineInfo | undefined {
	return fleet.machines.find((m) => m.id === idOrName) ?? fleet.machines.find((m) => m.name === idOrName);
}

function harnessWords(h: Harness): Part[] {
	if (h.kind === "command") return ["the command ", { value: h.line }];
	return [{ value: presetName(h.kind === "preset" ? h.id : h.kind) }];
}

/** A repository in its short form when it is on GitHub. */
function projectWords(p: ProjectSource): Part[] {
	if (p.kind === "empty") return ["an empty folder ", { value: p.name }];
	const short = /^https:\/\/github\.com\/([^/]+\/[^/]+?)(\.git)?\/?$/.exec(p.url)?.[1] ?? p.url;
	return p.branch ? [{ value: short }, " (branch ", { value: p.branch }, ")"] : [{ value: short }];
}

/** `a`, `a and b`, `a, b and c`. */
function list(items: Part[][]): Part[] {
	return items.flatMap((x, i) => (i === 0 ? x : [i === items.length - 1 ? " and " : ", ", ...x]));
}

/** The card for proposal `p`, from its fields alone, in fixed words; sandboxes and machines named from the app's own list. */
export function cardOf(p: Proposal, fleet: Fleet): Card {
	const sandbox = (id: string, agent?: string): Part[] => {
		const at = placeOf(fleet, id, agent);
		return at ? [{ value: agent ?? id }, " (", { name: at.workspace.name }, ", on ", { name: at.machine.name }, ")"] : [{ value: agent ?? id }, ` (${UNKNOWN})`];
	};
	switch (p.kind) {
		case "remove":
			return { title: ["Delete sandbox ", ...sandbox(p.workspace), " and everything in it"] };
		case "grant":
			return { title: ["Give sandbox ", ...sandbox(p.workspace), " the credential ", { value: p.credential }] };
		case "answer":
			return { title: ["Type this into agent ", ...sandbox(workspaceOfAgent(p.agent), p.agent), ", which waits for input:"], block: { kind: "code", text: p.text }, ...(p.screen ? { screen: p.screen } : {}) };
		case "send": {
			const held: Part[] = p.credentials.length ? [", which holds ", ...list(p.credentials.map((c): Part[] => [{ value: c }])), ":"] : [":"];
			return { title: ["Type this into agent ", ...sandbox(workspaceOfAgent(p.agent), p.agent), ...held], block: { kind: "code", text: p.text } };
		}
		case "new": {
			const on: Part[] = p.projects.length ? [" on ", ...list(p.projects.map(projectWords))] : [" in an empty sandbox"];
			const creds: Part[] = p.credentials.length ? [" with credentials ", ...p.credentials.flatMap((c, i): Part[] => (i ? [", ", { value: c }] : [{ value: c }]))] : [" with no credentials"];
			const named = p.machine === undefined ? undefined : machineNamed(fleet, p.machine);
			const where = p.machine === undefined ? (fleet.controlPlane ? `On ${fleet.controlPlane.name}, the control plane` : "On the control plane") : named ? `On ${named.name}` : `On ${p.machine} (not one of your machines)`;
			const model: Part[] = p.model ? [" on model ", { value: p.model }] : [];
			return { title: ["Start ", ...harnessWords(p.harness), ...model, ...on, ...creds], where, ...(p.prompt ? { block: { kind: "prompt" as const, text: p.prompt } } : {}) };
		}
	}
}

/** The request approving `p` sends with the owner's own rights, and the machine it goes to; or why it cannot be sent. */
export function approvalOf(p: Proposal, fleet: Fleet): { machine: MachineInfo; req: Request } | { error: string } {
	if (p.kind === "new") {
		const machine = p.machine === undefined ? fleet.controlPlane : machineNamed(fleet, p.machine);
		if (!machine) return { error: p.machine === undefined ? "The control plane is not known yet; nothing was started." : `${p.machine} is not one of your machines; nothing was started.` };
		// The credentials are exactly these: an empty list grants none, never the defaults.
		return { machine, req: { op: "new", projects: p.projects, agent: { harness: p.harness, prompt: p.prompt || null }, credentials: p.credentials, files: [], delegate: 0, browser_profiles: [], ...(p.model ? { model: p.model } : {}) } };
	}
	const agent = p.kind === "answer" || p.kind === "send" ? p.agent : undefined;
	const workspace = p.kind === "answer" || p.kind === "send" ? workspaceOfAgent(p.agent) : p.workspace;
	const at = placeOf(fleet, workspace, agent);
	if (!at) return { error: `Sandbox ${workspace} is not in your list of sandboxes; nothing was sent.` };
	const machine = at.machine;
	// An answer typed into an agent that moved on would land in whatever it shows now.
	if (p.kind === "answer" && at.workspace.agents.find((a) => a.id === p.agent)?.status?.state !== "needs_input") return { error: `Agent ${p.agent} no longer waits for input; nothing was sent.` };
	switch (p.kind) {
		case "remove":
			return { machine, req: { op: "remove", workspace: p.workspace } };
		case "grant":
			return { machine, req: { op: "update_policy", workspace: p.workspace, change: { change: "grant", credential: p.credential } } };
		case "answer":
			return { machine, req: { op: "send_message", agent: p.agent, text: p.text, now: true } };
		// Queued: typed in once the agent is idle, never into a question it asks meanwhile.
		case "send":
			return { machine, req: { op: "send_message", agent: p.agent, text: p.text } };
	}
}

/** The same value, whatever order its keys came in. */
function canonical(v: unknown): string {
	return JSON.stringify(v, (_k, x) => (x && typeof x === "object" && !Array.isArray(x) ? Object.fromEntries(Object.entries(x).sort(([a], [b]) => (a < b ? -1 : 1))) : x));
}

/** What the chat is told an approved request did. */
function doneText(p: Proposal, r: Response): string {
	switch (p.kind) {
		case "remove":
			return `Deleted sandbox ${p.workspace}.`;
		case "grant":
			return `Gave sandbox ${p.workspace} the credential ${p.credential}.`;
		case "answer":
			return `Sent the answer to agent ${p.agent}.`;
		case "send":
			return `Queued the message for agent ${p.agent}.`;
		case "new":
			return r.result === "created" ? [`Started agent ${r.agent}.`, ...(r.notes ?? [])].join(" ") : "Started the agent.";
	}
}

/** How approving reaches the machines: the chat's own requests (to the control plane), and a request to any machine. */
export interface ApproveIo {
	chatRequest(req: Request): Promise<Response>;
	send(machine: MachineInfo, req: Request): Promise<Response>;
}

/**
 * Approves proposal `id`, shown as `shown`: claims it (once, on the control plane), sends its request with the owner's own rights
 * and reports the outcome to the chat. Nothing is sent unless the proposal claimed is exactly the one on screen.
 * Returns an error to show, or null.
 */
export async function approve(id: number, shown: Proposal, fleet: Fleet, io: ApproveIo): Promise<string | null> {
	const d = await io.chatRequest({ op: "chat_decide", id, approve: true });
	if (d.result === "error") return d.message;
	if (d.result !== "chat_proposal" || !d.proposal) return "The machine did not hand back the proposal; nothing was sent.";
	const outcome = async (ok: boolean, text: string) => {
		const r = await io.chatRequest({ op: "chat_outcome", id, ok, text });
		return r.result === "error" ? r.message : null;
	};
	if (canonical(d.proposal) !== canonical(shown)) return outcome(false, "The proposal changed after it was shown; nothing was sent.");
	const to = approvalOf(d.proposal, fleet);
	if ("error" in to) return outcome(false, to.error);
	let r: Response;
	try {
		r = await io.send(to.machine, to.req);
	} catch (e) {
		return outcome(false, e instanceof Error ? e.message : String(e));
	}
	return outcome(r.result !== "error", r.result === "error" ? r.message : doneText(d.proposal, r));
}

/**
 * The app's own address `href` names when it is an agent's page (`/a/<machine>/<agent>`), which opens inside the app;
 * null for any other link, which keeps the Markdown renderer's safe handling (a new tab, script addresses dropped).
 */
export function appLink(href: string | null): string | null {
	const m = href ? /^\/a\/([^/?#\\]+)\/([^/?#\\]+)$/.exec(href) : null;
	if (!m) return null;
	return parseRoute(href!, "").view.name === "agent" ? href : null;
}

/**
 * Whether `href`, in the orchestrator's Markdown, points into this app (served at `origin`) anywhere but an agent's page:
 * such a link is shown as plain text, so the orchestrator cannot send the owner to a screen it filled in (a device code
 * to approve, a New agent form).
 */
export function strayLink(href: string, origin: string): boolean {
	if (appLink(href) !== null) return false;
	let url: URL;
	try {
		url = new URL(href, `${origin}/chat`);
	} catch {
		return true;
	}
	return url.origin === origin;
}

const TYPING_MAX = 100;

/** The typing indicator's line: the orchestrator's live activity while it works, on one short line; null when it is not working. */
export function typingOf(o: Orchestrator | undefined): string | null {
	if (o?.status.state === "starting") return "Starting";
	if (o?.status.state === "needs_input") return "Waits for input in its sandbox";
	if (o?.status.state !== "working") return null;
	const line = (o.activity ?? "").replace(/\s+/g, " ").trim();
	if (!line) return "Working";
	return line.length <= TYPING_MAX ? line : `${line.slice(0, TYPING_MAX - 1).trimEnd()}…`;
}

/** The stored accounts that sign agent preset `p` in to its model: what the orchestrator may run on. */
export function signInAccounts(p: PresetInfo | undefined, creds: CredInfo[]): CredInfo[] {
	const envs = p ? signIns(p).flatMap((k) => signInKind(k)?.env ?? []) : [];
	return creds.filter((c) => envs.includes(c.env));
}

/** The policy changes that move a sandbox holding `held` onto account `to`: the other sign-in accounts it holds taken
 * back first (two accounts for one variable cannot share a sandbox), then `to` given. */
export function switchAccount(held: string[], accounts: CredInfo[], to: string): PolicyChange[] {
	const names = new Set(accounts.map((c) => c.id ?? c.name));
	const out: PolicyChange[] = held.filter((c) => names.has(c) && c !== to).map((credential) => ({ change: "revoke", credential }));
	if (!held.includes(to)) out.push({ change: "grant", credential: to });
	return out;
}

/** How long a control plane may take to come back (a restart, a self-update) before the chat mentions it. */
const QUIET_MS = 20_000;

/** The chat's one line about its connection, failing since `since`: nothing at first, then a calm line, never the raw error. */
export function connectionNote(since: number | null, now: number, machine: string): string | null {
	if (since === null || now - since < QUIET_MS) return null;
	return `Waiting for ${machine} to answer.`;
}

/** What became of a message sent: it went, the machine refused it (why), or it never reached the machine and goes
 * again once the machine answers. */
export function sendOutcome(r: Response | { thrown: unknown }): { kind: "sent" } | { kind: "refused"; message: string } | { kind: "again" } {
	if ("thrown" in r) return { kind: "again" };
	if (r.result === "error") return { kind: "refused", message: r.message };
	return { kind: "sent" };
}
