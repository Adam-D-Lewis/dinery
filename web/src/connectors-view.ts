// Settings > Connectors without the screen: which scopes the picker starts
// with, what must be confirmed before a connection may change things, the
// redirect URI, the provider's answer on the callback, and the words a
// workflow shows for a connection. Provider definitions come from the
// machine (crates/dine-proto/src/connectors.json).

import { masked } from "./cloud-view.ts";
import { expiry } from "./cloudflare-view.ts";
import type { OauthInfo, ConnectionInfo, ConnectorClient, ConnectorPreset, ConnectorProvider, ConnectorScope, CredInfo, Response, TokenProvider } from "./types.ts";

export const CALLBACK_PATH = "/connectors/callback";

/** The redirect URI for this app: register exactly it with the OAuth client. */
export const callbackUri = (origin: string) => `${origin}${CALLBACK_PATH}`;

/** Whether a provider needs the owner's own OAuth client: not one dine has its own client for (Google Antigravity). */
export const needsClient = (p: ConnectorProvider) => !p.builtin_client;

/** The scopes picked when the picker opens: the provider's read-only default preset. */
export function initialPick(p: ConnectorProvider): Set<string> {
	return new Set(p.presets.find((x) => x.id === p.default_preset)?.scopes ?? []);
}

/** Whether every scope of `preset` is picked. */
export const presetOn = (pick: Set<string>, preset: ConnectorPreset) => preset.scopes.every((s) => pick.has(s));

/** Picks a preset's scopes, or drops them when they are all picked. */
export function togglePreset(_p: ConnectorProvider, pick: Set<string>, preset: ConnectorPreset): Set<string> {
	const next = new Set(pick);
	const on = presetOn(pick, preset);
	for (const s of preset.scopes) on ? next.delete(s) : next.add(s);
	return next;
}

export function toggleScope(pick: Set<string>, id: string): Set<string> {
	const next = new Set(pick);
	next.has(id) ? next.delete(id) : next.add(id);
	return next;
}

/** The picked scopes that can change things, not only read. */
export const writesIn = (p: ConnectorProvider, pick: Set<string>): ConnectorScope[] => p.scopes.filter((s) => pick.has(s.id) && !s.read_only);

/** Why Connect cannot go yet, or null. */
export function blockReason(p: ConnectorProvider, pick: Set<string>, writesConfirmed: boolean): string | null {
	if (!p.scopes.some((s) => pick.has(s.id))) return "Choose what agents may use.";
	const w = writesIn(p, pick);
	if (w.length && !writesConfirmed) return `${w.map((s) => s.service).join(", ")} access can change things: confirm it first.`;
	return null;
}

/** What the picked scopes are called: a preset's label, else what each service allows. */
export function pickedLabel(p: ConnectorProvider, pick: Set<string>): string {
	const ids = p.scopes.filter((s) => pick.has(s.id)).map((s) => s.id);
	const same = p.presets.find((x) => x.scopes.length === ids.length && x.scopes.every((s) => ids.includes(s)));
	if (same) return same.label;
	const services: { service: string; read_only: boolean }[] = [];
	for (const s of p.scopes.filter((x) => pick.has(x.id))) {
		const c = services.find((x) => x.service === s.service);
		c ? (c.read_only &&= s.read_only) : services.push({ service: s.service, read_only: s.read_only });
	}
	return services.map((c) => `${c.service} ${c.read_only ? "read-only" : "read and write"}`).join(", ");
}

/** The provider's answer on the callback; null when it is not one (no state). */
export function callbackParams(search: string): { state: string; code: string | null; error: string | null } | null {
	const q = new URLSearchParams(search);
	const state = q.get("state");
	return state ? { state, code: q.get("code"), error: q.get("error") } : null;
}

let held: ReturnType<typeof callbackParams> = null;
let heldInstall: number | null = null;

/** Keeps the provider's answer when the app opens on the callback, before its address is cleaned. */
export function holdCallback(pathname: string, search: string) {
	if (pathname !== CALLBACK_PATH) return;
	held = callbackParams(search);
	heldInstall = installedParam(search);
}

/** The answer kept by `holdCallback`, once. */
export function takeCallback() {
	const a = held;
	held = null;
	return a;
}

/** The GitHub App installation kept by `holdCallback`, once. */
export function takeInstalled() {
	const a = heldInstall;
	heldInstall = null;
	return a;
}

/** The installation GitHub names on its way back from installing the fleet's app; null when it is not that. */
export function installedParam(search: string): number | null {
	const id = new URLSearchParams(search).get("installation_id");
	return id && /^[0-9]{1,15}$/.test(id) ? Number(id) : null;
}

type Store = Pick<Storage, "getItem" | "setItem" | "removeItem">;
const INSTALL = "dine.connect.github-install";

/** Remembers which machine the GitHub App is being installed for: GitHub sends no state of dine's back. */
export const rememberInstall = (store: Store, machine: string) => store.setItem(INSTALL, machine);

/** The machine `rememberInstall` kept, forgotten once read. */
export function takeInstall(store: Store): string | null {
	const m = store.getItem(INSTALL);
	store.removeItem(INSTALL);
	return m;
}

/** "12 min", "2 h", "3 d". */
function span(secs: number): string {
	const m = Math.round(secs / 60);
	if (m < 60) return `${m} min`;
	const h = Math.round(m / 60);
	return h < 48 ? `${h} h` : `${Math.round(h / 24)} d`;
}

/** When a renewed token was last renewed and when it next is (10 minutes before it expires); null for one that stopped. */
export function renewalLine(o: OauthInfo, now: number): string | null {
	if (o.refused) return null;
	const last = o.renewed ? ` ${span(Math.max(0, now - o.renewed))} ago` : "";
	const due = o.expires - 600 - now;
	return `Renewed automatically${last} · ${due > 0 ? `next in ${span(due)}` : "next due now"}`;
}
const FLOW = "dine.connect.";

/** Remembers which machine a flow (the state in its provider address) began on. */
export function rememberFlow(store: Store, providerUrl: string, machine: string) {
	const state = flowState(providerUrl);
	if (state) store.setItem(FLOW + state, machine);
}

/** The machine flow `state` began on, forgotten once read. */
export function takeFlow(store: Store, state: string): string | null {
	const m = store.getItem(FLOW + state);
	store.removeItem(FLOW + state);
	return m;
}

/** The state in a provider address, which finishes a flow whose code is pasted back; null when it has none. */
export function flowState(providerUrl: string): string | null {
	try {
		return new URL(providerUrl).searchParams.get("state");
	} catch {
		return null;
	}
}

/** Why a code pasted from the provider's page cannot be sent yet, or null. */
export function codeBlockReason(code: string): string | null {
	const c = code.trim();
	if (!c) return "Paste the code Google shows.";
	if (/\s/.test(c)) return "The code is one line with no spaces.";
	return null;
}

/** The services a sign-in provider's default preset signs an agent in to its model with: Antigravity, Codex. Another
 * scope it can carry (ChatGPT apps) is access to more than a model, and its badge says so. */
export function modelServices(p: ConnectorProvider): Set<string> {
	const base = p.presets.find((x) => x.id === p.default_preset)?.scopes ?? [];
	return new Set(p.scopes.filter((s) => base.includes(s.id)).map((s) => s.service));
}

/** How long a device code works: OpenAI's stop after 15 minutes. */
export const DEVICE_CODE_SECS = 15 * 60;

/** A device-code sign-in under way (ChatGPT): the page to open, the code to enter there, how often to ask the machine, and when the code stops working. */
export interface DeviceFlow {
	state: string;
	url: string;
	code: string;
	/** Seconds between asks. */
	interval: number;
	/** Unix seconds. */
	until: number;
}

/** What begins ChatGPT's device-code sign-in for `scopes`: Codex, and the ChatGPT apps only when they are among them. */
export const chatgptBegin = (scopes: string[]): { op: "chatgpt_connect_begin"; apps: boolean } => ({ op: "chatgpt_connect_begin", apps: scopes.includes("apps") });

/** The scopes of preset `id` beyond the provider's default preset: what reaches further than signing in (ChatGPT apps), so it is confirmed first. */
export function beyondDefault(p: ConnectorProvider, id: string): ConnectorScope[] {
	const base = p.presets.find((x) => x.id === p.default_preset)?.scopes ?? [];
	const chosen = p.presets.find((x) => x.id === id)?.scopes ?? [];
	return p.scopes.filter((s) => chosen.includes(s.id) && !base.includes(s.id));
}

/** Why a device-code sign-in cannot begin with preset `id` yet, or null. */
export function deviceBlockReason(p: ConnectorProvider, id: string, confirmed: boolean): string | null {
	if (!p.presets.some((x) => x.id === id)) return "Choose what agents may use.";
	const more = beyondDefault(p, id);
	if (more.length && !confirmed) return `Confirm first: ${inWords(more.map((s) => s.service))} can reach everything connected to the account.`;
	return null;
}

/** The sign-in the machine began, from its answer. Throws the machine's refusal, or on an answer that is not one (a page that is not https). */
export function deviceFlow(r: Response, now: number): DeviceFlow {
	// A machine from before the web could sign ChatGPT in does not know the request.
	if (r.result === "error") throw new Error(r.message.includes("unknown variant") ? "this machine's dine signs ChatGPT in only with dine connect chatgpt; update dine there to connect it from here" : r.message);
	if (r.result !== "chatgpt_device_code" || !r.state || !r.user_code) throw new Error("unexpected reply");
	let url: URL;
	try {
		url = new URL(r.verification_url);
	} catch {
		throw new Error("the machine sent no address to sign in at");
	}
	if (url.protocol !== "https:") throw new Error("the machine sent a sign-in address that is not https");
	const interval = Number.isFinite(r.interval) && r.interval >= 1 ? Math.min(Math.round(r.interval), 60) : 5;
	return { state: r.state, url: url.href, code: r.user_code, interval, until: now + DEVICE_CODE_SECS };
}

/** What one ask's answer means: wait (not approved yet, or the machine did not answer this time), connected, or stopped and why. Past the code's 15 minutes it stops. */
export function pollOutcome(r: Response | null, flow: DeviceFlow, now: number): { next: "wait" } | { next: "done"; credential: CredInfo } | { next: "stop"; why: string; expired: boolean } {
	if (r?.result === "connected") return { next: "done", credential: r.credential };
	if (r?.result === "error") return { next: "stop", why: r.message, expired: false };
	if (r && r.result !== "chatgpt_pending") return { next: "stop", why: "unexpected reply", expired: false };
	if (now >= flow.until) return { next: "stop", why: "The code expired before it was approved.", expired: true };
	return { next: "wait" };
}

/** The code's time left, in words: "14 min left". */
export function codeLeft(flow: DeviceFlow, now: number): string {
	const left = flow.until - now;
	if (left <= 0) return "expired";
	return left < 60 ? "under a minute left" : `${Math.ceil(left / 60)} min left`;
}

/** One service's badge on a connection. A model sign-in (Google Antigravity) is a sign-in: there is no read-only way to use a model. */
export function capBadge(c: { service: string; read_only: boolean }, signIn: boolean): { text: string; tone: "ro" | "bad" | "neutral" } {
	if (signIn) return { text: `${c.service}: model sign-in`, tone: "neutral" };
	return c.read_only ? { text: `${c.service}: read-only`, tone: "ro" } : { text: `${c.service}: read and write`, tone: "bad" };
}

/** "Gmail: read-only, Docs: read and write (alice@example.com)". */
export function capabilityLine(c: ConnectionInfo): string {
	return `${c.capabilities.map((x) => `${x.service}: ${x.read_only ? "read-only" : "read and write"}`).join(", ")} (${c.account})`;
}

/** A connection in an account picker: its email and access first, the name its person gave it (or the dine name) below. */
export function accountChoice(name: string, c: ConnectionInfo, now = Date.now() / 1000): { label: string; detail: string } {
	const access = c.access || c.capabilities.map((x) => `${x.service} ${x.read_only ? "read-only" : "read and write"}`).join(", ");
	const end = expiry(c.expires, now);
	const trouble = c.needs_reconnect ? "needs reconnecting" : end && end.tone !== "neutral" ? end.text.toLowerCase() : null;
	return { label: `${c.account} · ${access}`, detail: [c.named || name, trouble].filter(Boolean).join(" · ") };
}

/** Why an API token cannot be saved yet, or null. A scope that can change things must be confirmed. */
export function tokenBlockReason(p: TokenProvider, token: string, scope: string, writesConfirmed: boolean): string | null {
	const t = token.trim();
	if (!t) return `Paste the ${p.name} token.`;
	if (/\s/.test(t)) return "A token is one line with no spaces.";
	const s = p.scopes.find((x) => x.id === scope);
	if (!s) return "Choose what the token allows.";
	if (!s.read_only && !writesConfirmed) return `${s.label} lets agents change your ${p.name} data: confirm it first.`;
	return null;
}

/** "a", "a and b", "a, b and c". */
const inWords = (xs: string[]) => (xs.length < 2 ? xs.join("") : `${xs.slice(0, -1).join(", ")} and ${xs[xs.length - 1]}`);

/** Which accounts connect through OAuth client `c`, in words. */
export function clientUse(c: ConnectorClient): string {
	return c.accounts.length ? `Used by ${inWords(c.accounts)}` : "No account connected through it yet";
}

/** Which OAuth client a new connection goes through: with one there is nothing to ask; with several, the default (first) is picked. */
export function clientChoice(clients: ConnectorClient[], account?: string): { ask: false; client: string | null } | { ask: true; client: string | null; options: { id: string; label: string; detail: string }[] } {
	if (clients.length < 2) return { ask: false, client: clients[0]?.id ?? null };
	return {
		ask: true,
		client: clientFor(clients, account),
		options: clients.map((c) => ({ id: c.id, label: c.label, detail: `client ${masked(c.client_id)}, ${c.accounts.length ? `used by ${inWords(c.accounts)}` : "no account yet"}` })),
	};
}

/** The one client an account belongs with: the client that already connects its domain, else the one whose
 * label names it ("Work (Acme)" for acme.example). None when nothing or more than one fits: the person chooses. */
function clientFor(clients: ConnectorClient[], account?: string): string | null {
	const domain = account?.trim().toLowerCase().split("@")[1];
	if (!domain) return null;
	const one = (fits: ConnectorClient[]) => (fits.length === 1 ? fits[0].id : null);
	const byAccounts = clients.filter((c) => c.accounts.some((a) => a.toLowerCase().endsWith(`@${domain}`)));
	if (byAccounts.length) return one(byAccounts);
	const org = domain.split(".")[0];
	const words = (l: string) => l.toLowerCase().split(/[^a-z0-9.-]+/);
	return one(clients.filter((c) => words(c.label).some((w) => w === domain || w === org)));
}
