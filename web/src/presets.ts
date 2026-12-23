// The agents a machine can start, from its `presets` reply. A machine from
// before presets answers with an error or closes the stream; it can start
// Claude Code, Codex and any command.

import { BUILT_IN } from "./brand.ts";
import { CRED_PRESETS } from "./cred-presets.ts";
import { badRepo } from "./repos.ts";
import type { Harness, PresetInfo, Request, Response } from "./types";

const base = { install: "baked", warning: null, credential: null, status: "activity", browser: false, resume: false, prompt: true, ready: true, not_ready: null } as const;

const OLDER: PresetInfo[] = [
	{ ...base, id: "claude", name: "Claude Code", vendor: "Anthropic", status: "hooks", resume: true },
	{ ...base, id: "codex", name: "Codex", vendor: "OpenAI", status: "hooks", resume: true },
	{ ...base, id: "command", name: "Any command", vendor: "" },
];

/** Display names before a machine's list arrives, and for an agent whose machine is offline. */
const NAMES = new Map(BUILT_IN.map(([id, name]) => [id, name]));

/** A preset's display name: the last one a machine sent, else the built-in one, else its id. */
export function presetName(id: string): string {
	return NAMES.get(id) ?? id;
}

const byMachine = new Map<string, PresetInfo[]>();

/** The list `machine` sent last, or null before it has answered. */
export function knownPresets(machine: string): PresetInfo[] | null {
	return byMachine.get(machine) ?? null;
}

/** Asks `machine` what it can start; `request` asks that machine. */
export async function loadPresets(machine: string, request: (req: Request) => Promise<Response>): Promise<PresetInfo[]> {
	let list = OLDER;
	try {
		const r = await request({ op: "presets" });
		if (r.result === "presets") list = r.presets;
	} catch {
		// An older machine closes the stream on a request it cannot read.
	}
	for (const p of list) if (p.id !== "command") NAMES.set(p.id, p.name);
	byMachine.set(machine, list);
	return list;
}

/** The agent a `new` request starts for preset `p`. `command` is the line for any command. */
export function agentFor(p: Pick<PresetInfo, "id" | "prompt">, command: string, prompt: string): { harness: Harness; prompt: string | null } {
	const harness: Harness = p.id === "claude" || p.id === "codex" ? { kind: p.id } : p.id === "command" ? { kind: "command", line: command.trim() } : { kind: "preset", id: p.id };
	return { harness, prompt: (p.prompt && prompt.trim()) || null };
}

/**
 * The stored credentials switched off by default for an agent of preset `p`:
 * the sign-ins of other agents in `presets`, when its own is stored. Without
 * a sign-in of its own stored, it gets every credential, as before presets.
 */
/** The sign-ins that are connections, not stored values, by kind. */
const CONNECTION_SIGN_INS: Record<string, { env: string; label: string }> = {
	antigravity: { env: "ANTIGRAVITY_OAUTH_TOKEN", label: "Google Antigravity connection" },
	chatgpt: { env: "CODEX_CHATGPT_OAUTH_TOKEN", label: "ChatGPT connection" },
};

/** The credential kinds `p` signs in with, preferred first. */
export function signIns(p: PresetInfo): string[] {
	return p.sign_ins ?? (p.credential ? [p.credential] : []);
}

/** A sign-in kind's variable and words. */
export function signInKind(kind: string): { env: string; label: string } | undefined {
	return CONNECTION_SIGN_INS[kind] ?? CRED_PRESETS[kind];
}

const envOf = (c: { name: string; env?: string }) => c.env ?? signInKind(c.name)?.env;

/** The stored credentials `p` does not get by default: every other agent's sign-in. Nothing for an agent with no sign-in (any command). */
export function credentialsOff(p: PresetInfo, creds: { name: string; env?: string }[], presets: PresetInfo[]): Set<string> {
	const own = signIns(p).map((k) => signInKind(k)?.env);
	if (own.length === 0) return new Set();
	const others = new Set(presets.flatMap(signIns).map((k) => signInKind(k)?.env).filter((e) => e && !own.includes(e)));
	return new Set(creds.filter((c) => others.has(envOf(c))).map((c) => c.name));
}

/** The variable of the sign-in Access marks required: the first of `p`'s sign-ins that is stored, else its first. */
export function requiredSignIn(p: PresetInfo, creds: { name: string; env?: string }[]): string | null {
	const envs = signIns(p).flatMap((k) => signInKind(k)?.env ?? []);
	return envs.find((e) => creds.some((c) => envOf(c) === e)) ?? envs[0] ?? null;
}

/** Why preset `p` cannot start as chosen, or null when it can. */
/** What the agent form warns about before Start: the failed checks of an agent installed at first start. An agent in
 * the base image passed its checks when the base was built; its standing caveat stays in its preset info, not here. */
export function checkAlert(p: PresetInfo): string | null {
	return p.install === "on_demand" ? p.warning : null;
}

export function cannotStart(p: PresetInfo, command: string): string | null {
	if (!p.ready) return p.not_ready ?? "This machine cannot start it yet.";
	if (p.id === "command" && !command.trim()) return "Type the command to run.";
	return null;
}

const LAST = "dine.lastAgent";

/** The preset this device last started an agent with, Claude Code before any. */
export function lastAgent(): string {
	try {
		return localStorage.getItem(LAST) ?? "claude";
	} catch {
		return "claude";
	}
}

/** Keeps the preset an agent just started with, to choose it next time. */
export function rememberAgent(id: string) {
	try {
		localStorage.setItem(LAST, id);
	} catch {}
}

/**
 * Why the New agent form cannot start yet, or null when it can: no machine (`none` says why),
 * an offline one, a bad address, its list not in yet, then the preset's own reason.
 */
export function startBlocker(o: { machine: { name: string; link: string } | undefined; none: string; presets: PresetInfo[] | null; preset: PresetInfo | undefined; command: string; repo: string }): string | null {
	if (!o.machine) return o.none;
	if (o.machine.link === "offline") return `${o.machine.name} is offline. Pick another machine.`;
	if (badRepo(o.repo)) return "Fix the repository address first: it needs https://.";
	if (o.presets === null) return `Waiting for ${o.machine.name} to list the agents it can start.`;
	if (!o.preset) return `${o.machine.name} cannot start any agent yet.`;
	return cannotStart(o.preset, o.command);
}
