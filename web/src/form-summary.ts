// The one-line summary of each folded New agent / schedule section, and when
// a section must open by itself because something in it needs attention.

import { accountKind, groupCreds, groupEnv, groupLabel, type AccessRow } from "./cred-groups.ts";
import { credLabel, credService } from "./cred-identity.ts";
import { signInKind } from "./presets.ts";
import { machineChoice, noMachineReason, type Candidate } from "./machine-choice.ts";
import { agentLine, netWords, scopeTag } from "./agent-defs.ts";
import type { AgentDef, CredInfo, Warning } from "./types";

/** A folded section's line, and why it opens by itself (null: it may stay folded). */
export interface Summary {
	text: string;
	attention: string | null;
}

/**
 * What Access gives the agent: each kind switched on, with its account when
 * known, and how many kinds of how many. `needs`: the chosen agent and the
 * credential kind it signs in with; Access opens when none is stored.
 */
export function accessSummary(o: { creds: CredInfo[] | null; rows: Record<string, AccessRow>; needs?: { agent: string; credentials: string[] } }): Summary {
	const groups = groupCreds(o.creds ?? []);
	const given = groups.flatMap((g) => {
		const row = o.rows[g.env];
		const c = row?.on ? g.accounts.find((a) => a.name === row.account) : undefined;
		if (!c) return [];
		const l = credLabel(c);
		const kind = g.kind ? accountKind(g.kind) : c.ssh ? groupLabel(g) : c.name;
		return [{ words: l.account ? `${kind} ${l.account}` : kind, invalid: l.state === "invalid" }];
	});
	const refused = given.find((x) => x.invalid);
	const text = o.creds === null ? "Loading credentials…" : groups.length === 0 ? "None stored on this machine" : given.length === 0 ? `No credentials · 0 of ${groups.length}` : `${given.map((x) => x.words).join(", ")} · ${given.length} of ${groups.length} credentials`;
	const wants = (o.needs?.credentials ?? []).flatMap((k) => signInKind(k) ?? []);
	const missing = o.creds !== null && wants.length > 0 && !groups.some((g) => wants.some((w) => w.env === groupEnv(g)));
	const words = wants.map((w) => `${article(w.label)} ${w.label}`).join(" or ");
	const attention = missing ? `${o.needs!.agent} signs in with ${words}, and ${wants.length > 1 ? "neither" : "none"} is stored on this machine.` : refused ? `${refused.words} is invalid or expired.` : null;
	return { text, attention };
}

const article = (w: string) => (/^[AEIOU]/.test(w) ? "an" : "a");

/** The machine a form starts on and, when nobody picked it, why: the one last used here, else the most free memory. `picked` "any": a schedule's any machine. */
export function machineSummary(ms: Candidate[], o: { picked: string | null; held: string | null; last: string | null }): Summary {
	if (o.picked === "any") return { text: "Any machine with room", attention: null };
	const id = machineChoice(ms, o);
	const m = ms.find((x) => x.machine.id === id);
	if (!m) return { text: "No machine online", attention: noMachineReason(ms) };
	if (m.link !== "online") return { text: `${m.machine.name}, ${m.link}`, attention: `${m.machine.name} is ${m.link}. Pick another machine.` };
	const why = o.picked ? "" : id === o.last ? " (last used)" : " (most free memory)";
	return { text: `${m.machine.name}${why}`, attention: null };
}

/** A workflow's credential as a line lists it: its service, and the tags its person gave it. */
export interface DefCred {
	ref: string;
	title: string;
	tags: string[];
}

/** What a workflow fixes, in words: its agent, its credentials (an id this machine does not hold stays as it is) and its network. */
export function defParts(def: AgentDef, creds: CredInfo[]): { agent: string; creds: DefCred[]; network: string } {
	return {
		agent: agentLine(def),
		creds: def.credentials.map((ref) => {
			const c = creds.find((x) => x.id === ref) ?? creds.find((x) => x.name === ref);
			return { ref, title: c ? credService(c) : ref, tags: c?.tags ?? [] };
		}),
		network: netWords(def.network),
	};
}

const credList = (cs: DefCred[], none = "No credentials") => (cs.length ? cs.map((c) => c.title).join(" + ") : none);
const lower = (w: string) => w.charAt(0).toLowerCase() + w.slice(1);

/** A custom agent's locked settings: its agent, credentials and network. Opens when it needs setup or a warning fires (a note does not). */
export function defSummary(def: AgentDef, warnings: Warning[], creds: CredInfo[] = []): Summary {
	const p = defParts(def, creds);
	return { text: `${p.agent} · ${credList(p.creds)} · ${p.network}`, attention: def.setup ?? warnings.find((w) => w.level === "warn")?.text ?? null };
}

/** New agent's subtitle once a workflow is picked. `machine`: the name of the one it is pinned to, null when it starts where the form says. */
export function defSubtitle(def: AgentDef, creds: CredInfo[], machine: string | null): string {
	const p = defParts(def, creds);
	return `Uses ${def.name}'s settings: ${p.agent}${machine ? ` on ${machine}` : ""}, ${credList(p.creds, "no credentials")}, ${lower(p.network)}.`;
}

/**
 * The workflow editor's folded sections, each in one line. A section opens
 * by itself when a least-privilege warning points into it: credentials that
 * can change things or are missing, the open internet, starting agents.
 */
export function editorSummaries(d: AgentDef, creds: CredInfo[] | null, warnings: Warning[], machines: Record<string, string>): Record<"machine" | "repos" | "credentials" | "network" | "size" | "behaviour", Summary> {
	const about = (...prefixes: string[]) => warnings.find((w) => w.level === "warn" && prefixes.some((p) => w.code === p || w.code.startsWith(`${p}:`)))?.text ?? null;
	const cred = (id: string) => {
		const c = creds?.find((x) => (x.id || x.name) === id);
		return c?.oauth ? `${c.name}, ${scopeTag(c.oauth.scopes) === "read-only" ? "read-only" : "can change things"}` : id;
	};
	const { cpus, memory_mib } = d.size ?? { cpus: null, memory_mib: null };
	const size = [cpus ? `${cpus} CPUs` : "", memory_mib ? `${memory_mib / 1024} GB` : ""].filter(Boolean).join(", ");
	return {
		machine: { text: d.machine ? (machines[d.machine] ?? d.machine) : "Any machine that holds its credentials", attention: null },
		repos: { text: d.repos.length ? d.repos.join(", ") : "An empty project", attention: null },
		credentials: { text: d.credentials.length ? d.credentials.map(cred).join(" · ") : "None", attention: about("can-send", "may-write", "unknown-credential") },
		network: { text: netWords(d.network), attention: about("open-network") },
		size: { text: size || "As New agent gives", attention: null },
		behaviour: { text: `${d.untrusted_input ? "Reads untrusted content" : "Trusted content only"} · ${d.delegate ? "may start agents" : "cannot start agents"}${d.notify ? " · notifies you when done" : ""}`, attention: about("delegates") },
	};
}
