// Workflows (once custom agents): saved definitions whose settings every start uses exactly.
// The least-privilege rules here are dine_proto::agents::warnings, word for
// word; both are tested against agent-warning-cases.json.

import type { AgentDef, CredFacts, CredInfo, Network, Warning } from "./types";
import { CRED_PRESETS } from "./cred-presets.ts";
import { capabilityLine } from "./connectors-view.ts";
import { presetName } from "./presets.ts";
import { DEV_HOSTS } from "./network.ts";

/** What the editor holds: a definition before the machine stamps it. */
export type DefDraft = AgentDef;

export function blankDef(): AgentDef {
	return {
		id: "",
		name: "",
		icon: "",
		description: "",
		harness: { kind: "claude" },
		model: null,
		instructions: "",
		prompt: "",
		repos: [],
		credentials: [],
		network: { allowlist: true, allow: [], deny: [] },
		machine: null,
		size: null,
		delegate: false,
		untrusted_input: false,
		done_title: null,
		notify: false,
		setup: null,
		builtin: false,
		created_ms: 0,
		updated_ms: 0,
		deleted: false,
		owner: null,
	};
}

/** The run list a definition's own starts are kept under (agents::run_key). */
export const defRunKey = (id: string) => `agent:${id}`;
export const defOfRunKey = (key: string): string | null => (key.startsWith("agent:") ? key.slice(6) : null);

/** A scope as people write it: without Google's URL prefix. */
export function shortScope(scope: string): string {
	return scope.startsWith("https://www.googleapis.com/auth/") ? scope.slice(32) : scope;
}

/** Whether an OAuth scope only reads (agents::read_only_scope). */
export function readOnly(scope: string): boolean {
	const last = scope.split("/").pop() ?? scope;
	return last.endsWith(".readonly") || last.endsWith(".metadata") || ["openid", "email", "profile", "userinfo.email", "userinfo.profile"].includes(last);
}

/** The tag a credential's scopes earn: read-only only when every scope only reads. */
export function scopeTag(scopes: string[]): "read-only" | "can change" {
	return scopes.every(readOnly) ? "read-only" : "can change";
}

const SIGN_INS = new Set(Object.values(CRED_PRESETS).filter((p) => p.fixed && p.env !== "GH_TOKEN").map((p) => p.env));

/** What the rules need to know about each stored credential. */
export function credFacts(creds: CredInfo[]): CredFacts[] {
	return creds.map((c) => ({ id: c.id || c.name, name: c.name, hosts: c.hosts, scopes: c.oauth ? c.oauth.scopes : null, sign_in: SIGN_INS.has(c.env) }));
}

const googleHost = (h: string) => {
	const x = h.replace(/^\*\./, "");
	return x === "googleapis.com" || x.endsWith(".googleapis.com") || x === "google.com" || x.endsWith(".google.com");
};

/** The least-privilege warnings: only for an agent that reads untrusted content. */
export function warnings(def: Pick<AgentDef, "untrusted_input" | "network" | "credentials" | "delegate" | "browser_profiles">, creds: CredFacts[]): Warning[] {
	const out: Warning[] = [];
	if (!def.untrusted_input) return out;
	const warn = (code: string, level: Warning["level"], text: string) => out.push({ code, level, text });
	if (!def.network.allowlist)
		warn("open-network", "warn", "It reads untrusted content and can reach the whole internet, so an instruction hidden in what it reads could make it send your data anywhere. Choose Only listed hosts.");
	const profiles = def.browser_profiles ?? [];
	if (profiles.length)
		warn("browser-profile", "warn", `It reads untrusted content and its Chrome is signed in as you (${profiles.length === 1 ? "Chrome profile" : "Chrome profiles"} ${profiles.join(", ")}), so an instruction hidden in what it reads could make it act on those sites as you. Give it no Chrome profile, or a read-only one signed in only where it must be.`);
	const reachable = [...def.network.allow];
	for (const id of def.credentials) {
		const c = creds.find((x) => x.id === id);
		if (!c) {
			warn(`unknown-credential:${id}`, "warn", `No credential ${id} on this machine; the agent cannot start until it exists.`);
			continue;
		}
		reachable.push(...c.hosts);
		if (c.scopes) {
			const writes = c.scopes.filter((s) => !readOnly(s)).map(shortScope);
			if (writes.length)
				warn(`can-send:${id}`, "warn", `${c.name} can change things, not only read (${writes.join(", ")}). Content the agent reads could make it send mail or write files with it. Connect it with read-only scopes instead, such as Gmail read-only (gmail.readonly).`);
		} else if (!c.sign_in) {
			warn(`may-write:${id}`, "warn", `${c.name} may allow writing or sending, and content the agent reads could make the agent use it. Grant it only if this agent needs it, with the least access it allows.`);
		}
	}
	if (def.delegate)
		warn("delegates", "warn", "It may start other agents, which get the machine's default credentials and network, so content it reads could reach further. Turn this off unless it needs it.");
	if (def.network.allowlist && reachable.some(googleHost))
		warn("google-apis", "note", "Only listed hosts keeps it off the rest of the internet, but it can still move data through Google's APIs (send mail, write a Doc) if a credential allows that. With read-only scopes it cannot.");
	return out;
}

/** An id for a new definition from its name: lowercase words joined by dashes, never one in `taken`. */
export function slugId(name: string, taken: string[]): string {
	const base = name.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "").slice(0, 36).replace(/-+$/, "") || "agent";
	let id = base;
	for (let n = 2; taken.includes(id); n++) id = `${base}-${n}`;
	return id;
}

/** The network in a few words, for a definition's summary. */
export function netWords(n: Network): string {
	if (!n.allowlist) return n.deny.length ? `Internet, ${n.deny.length} blocked` : "Open internet";
	if (n.allow.length === 0) return "No network";
	if (DEV_HOSTS.every((h) => n.allow.includes(h))) {
		const more = n.allow.filter((h) => !DEV_HOSTS.includes(h)).length;
		return `Common dev hosts${more ? ` plus ${more} host${more === 1 ? "" : "s"}` : ""}`;
	}
	return n.allow.length <= 2 ? `Only ${n.allow.join(", ")}` : `Only ${n.allow.length} listed hosts`;
}

/** An OAuth credential's row: its scopes, then how its access token stands. */
export function oauthLine(o: { scopes: string[]; expires: number; error?: string | null }, now = Date.now() / 1000): string {
	const scopes = o.scopes.length ? o.scopes.map(shortScope).join(", ") : "no scopes reported";
	if (o.error) return `${scopes} · Renewing failed: ${o.error}`;
	const left = Math.floor((o.expires - now) / 60);
	return left > 0 ? `${scopes} · access token renewed by the machine, valid for ${left} min` : `${scopes} · access token expired; the machine renews it when an agent needs it`;
}

/**
 * Each definition's warnings, from the machine it is pinned to (its
 * credentials are kept there); an unpinned one's from `first`, the machine
 * whose list is shown. A pinned machine that did not answer gives none,
 * rather than another machine's view of credentials it does not hold.
 */
export function warningsByMachine(
	defs: Pick<AgentDef, "id" | "machine">[],
	answers: Map<string, Record<string, Warning[]>>,
	first: string,
): Record<string, Warning[]> {
	const out: Record<string, Warning[]> = {};
	for (const d of defs) out[d.id] = answers.get(d.machine ?? first)?.[d.id] ?? [];
	return out;
}

/** "Pi · local/qwen3-coder": the agent a definition runs, and its model. */
export function agentLine(d: AgentDef): string {
	const h = d.harness;
	const name = h.kind === "command" ? h.line : presetName(h.kind === "preset" ? h.id : h.kind);
	return d.model ? `${name} · ${d.model}` : name;
}

/** One thing a workflow can do, in plain words; `risk` when it lets the agent change things or reach further. */
export interface Capability {
	topic: "agent" | "machine" | "repos" | "credential" | "network" | "agents";
	text: string;
	risk?: true;
}

const list = (xs: string[]) => (xs.length < 2 ? xs.join("") : `${xs.slice(0, -1).join(", ")} and ${xs[xs.length - 1]}`);

/**
 * What a workflow can do, for its page: the agent and model, where it runs,
 * each credential with its scopes, the hosts it reaches (everything else is
 * blocked) and whether it may start agents. `creds` are the credentials of
 * the machine it runs on, null while they load; `machines` names machines by id.
 */
export function capabilities(d: AgentDef, creds: CredInfo[] | null, machines: Record<string, string>): Capability[] {
	const h = d.harness;
	const out: Capability[] = [];
	const add = (topic: Capability["topic"], text: string, risk = false) => out.push(risk ? { topic, text, risk: true } : { topic, text });
	if (h.kind === "command") add("agent", `Runs the command ${h.line}.`);
	else add("agent", `Runs ${presetName(h.kind === "preset" ? h.id : h.kind)} with ${d.model ? `the model ${d.model}` : "its default model"}.`);
	const where = d.machine ? (machines[d.machine] ?? d.machine) : null;
	add("machine", where ? `Runs on ${where}.` : "Runs on whichever machine starts it, if that machine holds its credentials.");
	add("repos", d.repos.length ? `Works in ${list(d.repos)}.` : "Starts in an empty project, with no repository.");
	const hosts: string[] = [];
	for (const id of d.credentials) {
		const c = creds?.find((x) => (x.id || x.name) === id);
		if (!creds) add("credential", `Uses ${id}.`);
		else if (!c) add("credential", `Needs ${id}, which ${where ?? "the machine"} does not hold yet.`, true);
		else {
			hosts.push(...c.hosts);
			if (c.connection) add("credential", `Uses ${c.connection.label}. ${capabilityLine(c.connection)}.`, c.connection.capabilities.some((x) => !x.read_only));
			else if (!c.oauth) add("credential", `Uses ${c.name} on ${c.hosts.join(", ")}.`);
			else {
				const writes = c.oauth.scopes.filter((x) => !readOnly(x)).map(shortScope);
				if (writes.length) add("credential", `Uses ${c.name}, which can change things: ${writes.join(", ")}.`, true);
				else add("credential", `Uses ${c.name}, read-only: ${c.oauth.scopes.map(shortScope).join(", ")}.`);
			}
		}
	}
	if (!d.credentials.length) add("credential", "Holds no credentials.");
	const n = d.network;
	if (!n.allowlist) add("network", `Can reach the whole internet${n.deny.length ? `, except ${n.deny.length} blocked host${n.deny.length === 1 ? "" : "s"}` : ""}.`, true);
	else {
		const reach = [...new Set([...n.allow, ...hosts])];
		add("network", reach.length ? `Can reach only ${list([...reach, "its model server"])}. Everything else is blocked.` : "Can reach nothing but its model server. Everything else is blocked.");
	}
	if (d.delegate) add("agents", "Can start other agents, which get the machine's default credentials and network.", true);
	else add("agents", "Cannot start other agents.");
	return out;
}

/**
 * `d` with credential `c` given (`on`) or taken away. A connection lists the
 * hosts its scopes need in an allow-list, and takes away on removal only
 * those no other connection it holds needs; the open internet stays open.
 */
export function withCredential(d: AgentDef, c: CredInfo, on: boolean, creds: CredInfo[]): AgentDef {
	const id = c.id || c.name;
	const credentials = on ? [...new Set([...d.credentials, id])] : d.credentials.filter((x) => x !== id);
	if (!c.connection || !d.network.allowlist) return { ...d, credentials };
	const kept = new Set(creds.filter((x) => x.connection && credentials.includes(x.id || x.name)).flatMap((x) => x.hosts));
	const allow = on ? [...new Set([...d.network.allow, ...c.hosts])] : d.network.allow.filter((h) => !c.hosts.includes(h) || kept.has(h));
	return { ...d, credentials, network: { ...d.network, allow } };
}

