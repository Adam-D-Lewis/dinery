/** Stored credentials grouped by what they provide: a sandbox can use one account per group. */
import { CRED_PRESETS } from "./cred-presets.ts";
import { CLOUD_NAME, cloudTitle } from "./cloud-view.ts";
import type { CloudSpec } from "./types.ts";
import { isLogoKind, type LogoKind } from "./logos/kinds.ts";

export interface Account {
	name: string;
	id?: string;
	env: string;
	hosts: string[];
	/** Whether agents get it when none are chosen. Absent from machines that predate the setting, which gave every credential. */
	grant_by_default?: boolean;
	/** Set for a Kubernetes cluster. */
	kube?: { context: string };
	/** Set for a database. */
	db?: { network: string };
	/** Set for an SSH key. */
	ssh?: { label: string };
	/** Set for an AWS, Google Cloud or Azure account. */
	cloud?: { provider: CloudSpec["provider"] };
}

/** Variables of credentials the machine uses for the sandbox itself: an agent may hold several, so each is a group of its own. */
const SEVERAL = new Set(["KUBECONFIG", "SSH_AUTH_SOCK", "DATABASE_URL"]);

/** Whether an agent may hold several credentials like `c`: clusters, databases, SSH keys, cloud accounts and connections each get their own setup in the sandbox. */
const several = (c: Account & { connection?: unknown; oauth?: unknown }) => SEVERAL.has(c.env) || !!c.cloud || !!c.connection || !!c.oauth;

/** The key of the group `c` is in: its variable, or for one an agent may hold several of, the credential itself. */
const groupKey = (c: Account) => (several(c) ? `${c.env}/${c.name}` : c.env);

/** The credentials whose group's switch is on with them as its account: what the agent gets. */
export function pickedCreds<A extends Account>(creds: A[], rows: Record<string, AccessRow>): A[] {
	return creds.filter((c) => {
		const row = rows[groupKey(c)];
		return row?.on === true && row.account === c.name;
	});
}

/**
 * Of the credentials given, those first by name among two or more of one
 * kind (one variable): the sandbox's plain setup (default profile, current
 * context, the variable itself) is theirs, used when none is named. A kind
 * given once is left out, as there is nothing to tell apart.
 */
export function firstOfKind(given: Account[]): Set<string> {
	const by = new Map<string, string[]>();
	for (const c of given) by.set(c.env, [...(by.get(c.env) ?? []), c.name]);
	return new Set([...by.values()].filter((l) => l.length > 1).map((l) => [...l].sort()[0]));
}

export interface CredGroup<A extends Account = Account> {
	env: string;
	/** The preset key that sets this variable (`claude`), or null for a custom one. */
	kind: string | null;
	accounts: A[];
}

/** One group per variable (each cluster or SSH key its own): the known kinds first, in the app's order, then any others. Accounts by name. */
export function groupCreds<A extends Account>(creds: A[]): CredGroup<A>[] {
	const kinds = Object.entries(CRED_PRESETS);
	const rank = (env: string) => {
		const i = kinds.findIndex(([, p]) => p.env === env);
		return i < 0 ? kinds.length : i;
	};
	const by = new Map<string, A[]>();
	for (const c of creds) by.set(groupKey(c), [...(by.get(groupKey(c)) ?? []), c]);
	return [...by.entries()]
		.sort(([a], [b]) => rank(a) - rank(b) || a.localeCompare(b))
		.map(([env, accounts]) => ({
			env,
			kind: kinds.find(([, p]) => p.env === env)?.[0] ?? null,
			accounts: [...accounts].sort((x, y) => x.name.localeCompare(y.name)),
		}));
}

/**
 * The account a group starts on: the last one used, else the one named like
 * the kind, else the first by name. Accounts in `off` are skipped; none
 * left means the agent gets no account of this kind.
 */
export function chooseAccount(g: CredGroup, o: { last?: string; off?: Set<string> }): string | null {
	const open = g.accounts.filter((a) => !o.off?.has(a.name));
	const pick = open.find((a) => a.name === o.last) ?? open.find((a) => a.name === g.kind) ?? open[0];
	return pick?.name ?? null;
}

/** How one group starts in New agent's Access list: the account its picker shows, whether its switch is on, and whether the agent needs it to run. */
export interface AccessRow {
	account: string | null;
	on: boolean;
	required: boolean;
}

/**
 * Where each group's switch and picker start, keyed by variable. A switch
 * starts on when an account of the group is on by default (and not in
 * `off`), with that account picked; `keep`, an edited schedule's list,
 * replaces the defaults. `edits`, what the person switched or picked by
 * hand, wins over both while its account is still there. The group of
 * variable `required`, the agent's own sign-in, is always on; when it is
 * one connection of several, one of them starts on and none is held.
 */
export function startAccess(groups: CredGroup[], o: { required?: string | null; off?: Set<string>; last?: (env: string) => string | undefined; keep?: Set<string> | null; edits?: Record<string, Partial<AccessRow>> }): Record<string, AccessRow> {
	// A sign-in that is a connection (ChatGPT, Google Antigravity) is a group per account: with one, that group is the
	// agent's sign-in; with several, the person picks which, so none is held on.
	const own = o.required ? groups.filter((g) => groupEnv(g) === o.required) : [];
	const rows: Record<string, AccessRow> = Object.fromEntries(
		groups.map((g) => {
			const last = o.last?.(g.env);
			const required = own.length === 1 && own[0] === g;
			const given = o.keep ? g.accounts.filter((a) => o.keep!.has(a.id || a.name)) : g.accounts.filter((a) => a.grant_by_default !== false && !o.off?.has(a.name));
			const chosen = chooseAccount({ ...g, accounts: given }, { last });
			const edit = o.edits?.[g.env];
			const hand = edit?.account && g.accounts.some((a) => a.name === edit.account) ? edit.account : null;
			const account = hand ?? chosen ?? chooseAccount(g, { last, off: o.off }) ?? chooseAccount(g, { last });
			const on = required || (edit?.on ?? chosen !== null);
			return [g.env, { account, on, required }];
		}),
	);
	// Several accounts of the sign-in and none on, nor switched off here: the last one used starts on, else the first by name.
	if (own.length > 1 && !o.keep && !own.some((g) => rows[g.env].on || o.edits?.[g.env]?.on === false)) {
		const last = o.last?.(o.required!);
		const g = own.find((x) => x.accounts.some((a) => a.name === last)) ?? own.find((x) => !x.accounts.every((a) => o.off?.has(a.name))) ?? own[0];
		rows[g.env] = { ...rows[g.env], on: true };
	}
	return rows;
}

/** The variable a group's credentials set: its key, or for a group of one an agent may hold several of (a connection), the credential's own variable. */
export const groupEnv = (g: CredGroup) => g.accounts[0]?.env ?? g.env;

/** A name for another account of `kind`: `claude-work`, then `claude-2`, `claude-3`. */
export function newAccountName(kind: string, taken: string[]): string {
	const free = (n: string) => !taken.includes(n);
	if (free(`${kind}-work`)) return `${kind}-work`;
	for (let i = 2; ; i++) if (free(`${kind}-${i}`)) return `${kind}-${i}`;
}

const key = (env: string) => `dine.lastAccount.${env}`;

/** The account this device last gave an agent for `env`. */
export function lastAccount(env: string): string | undefined {
	try {
		return localStorage.getItem(key(env)) ?? undefined;
	} catch {
		return undefined;
	}
}

export function rememberAccount(env: string, name: string) {
	try {
		localStorage.setItem(key(env), name);
	} catch {}
}

/** What to call a kind in "another ___ account": `Claude`, `GitHub`. */
/**
 * What a group of accounts is called: its kind, else a connection's own
 * name (its person's rename), else the provider its
 * connections are at, else its variable. A cloud group is named by the
 * account given (`account`, else its first): "AWS 123456789012".
 */
export function groupLabel(g: CredGroup<Account & { connection?: { label: string; named?: string | null }; cloud?: CloudSpec }>, account?: string | null): string {
	if (g.kind) return accountKind(g.kind);
	const named = g.accounts.length === 1 ? g.accounts[0].connection?.named : null;
	if (named) return named;
	const kube = g.accounts[0]?.kube;
	if (kube) return `Kubernetes ${kube.context}`;
	if (g.accounts[0]?.db) return `Postgres ${g.accounts[0].name}`;
	const ssh = g.accounts[0]?.ssh;
	if (ssh) return `SSH key ${ssh.label || g.accounts[0].name}`;
	const cloud = (g.accounts.find((a) => a.name === account) ?? g.accounts[0])?.cloud;
	if (cloud) return cloudTitle(cloud, (g.accounts.find((a) => a.name === account) ?? g.accounts[0]).name);
	// An imported token beside them (gws) is the same variable, so the same service.
	const providers = new Set(g.accounts.flatMap((a) => (a.connection ? [a.connection.label.split(" · ")[0]] : [])));
	const [only] = providers;
	if (providers.size === 1 && only) return only;
	return g.accounts.every((a) => credMark(a) === "google") ? "Google" : g.env;
}

export function accountKind(kind: string): string {
	return (CRED_PRESETS[kind]?.label ?? kind).replace(/ (token|API key).*$/i, "");
}

export type CredMark = Exclude<LogoKind, "plug">;

/** The mark a credential shows: its connector's or kind's service, else one its name or hosts name, else a plain key. */
export function credMark(c: Account & { connection?: object | null }): CredMark {
	const provider = c.connection && "provider" in c.connection ? c.connection.provider : null;
	if (typeof provider === "string" && isLogoKind(provider) && provider !== "plug") return provider;
	if (c.env === "KUBECONFIG") return "kubernetes";
	if (c.db) return "postgres";
	if (c.env === "SSH_AUTH_SOCK") return "ssh";
	if (c.cloud) return c.cloud.provider;
	const kind = Object.entries(CRED_PRESETS).find(([, p]) => p.env === c.env)?.[0];
	if (kind === "github") return "github";
	if (kind === "claude" || kind === "anthropic" || kind === "openai") return kind;
	const words = `${c.name} ${c.env} ${c.hosts.join(" ")}`.toLowerCase();
	for (const [mark, re] of [["github", /github/], ["claude", /claude/], ["anthropic", /anthropic/], ["openai", /openai/], ["gemini", /gemini|generativelanguage/], ["grafana", /grafana/], ["cloudflare", /cloudflare/], ["google", /google_workspace|googleapis/]] as const) if (re.test(words)) return mark;
	return "key";
}

/** Cloud providers after Kubernetes, databases and SSH keys, before Custom. */
const CLOUD_RANK: Record<string, number> = { aws: 2.8e3, gcp: 2.85e3, azure: 2.9e3 };

/** A provider on the Credentials page: its credentials, under one name and mark. */
export interface ProviderGroup<A extends Account = Account> {
	key: string;
	label: string;
	/** Claude's for Claude's group (its token and API key), else its first credential's. */
	mark: CredMark;
	creds: A[];
}

type Sourced = Account & { connection?: { provider: string; label: string } | null; oauth?: unknown };

/**
 * Credentials by provider: agent sign-ins and keys by service (Claude's
 * token and API key together), Claude first, then in the app's order; then connections by
 * their provider, Google first, with Google sign-ins imported from gws;
 * then everything else as Custom. Each group's credentials by name.
 */
export function providerGroups<A extends Sourced>(creds: A[]): ProviderGroup<A>[] {
	const kinds = Object.keys(CRED_PRESETS);
	const kindKey = (k: string) => (k === "anthropic" ? "claude" : k);
	const keyOf = (c: A): string => {
		// A connected account sits with the same provider's own tokens, one group per provider.
		if (c.connection) {
			const p = c.connection.provider;
			return p in CLOUD_NAME ? p : kinds.includes(p) ? kindKey(p) : `p:${p}`;
		}
		if (c.cloud) return c.cloud.provider;
		const kind = kinds.find((k) => CRED_PRESETS[k].env === c.env);
		if (kind) return kindKey(kind);
		if (c.db) return "database";
		const m = credMark(c);
		if (c.oauth || m === "google") return "p:google";
		return m === "key" ? "custom" : m;
	};
	const label = (key: string, sample: A) =>
		key === "custom" ? "Custom" : key === "p:google" ? "Google" : key === "kubernetes" ? "Kubernetes" : key === "database" ? "Databases" : key === "ssh" ? "SSH keys" : key in CLOUD_NAME ? CLOUD_NAME[key as CloudSpec["provider"]] : key.startsWith("p:") ? (sample.connection?.label.split(" · ")[0] ?? key.slice(2)) : accountKind(key);
	// Claude first: most agents sign in with it.
	const rank = (key: string) => (key === "custom" ? 3e3 : key === "kubernetes" ? 2.5e3 : key === "database" ? 2.6e3 : key === "ssh" ? 2.7e3 : key in CLOUD_RANK ? CLOUD_RANK[key] : key === "p:google" ? 1e3 : key.startsWith("p:") ? 2e3 : key === "claude" ? -1 : kinds.indexOf(key));
	const by = new Map<string, A[]>();
	for (const c of creds) by.set(keyOf(c), [...(by.get(keyOf(c)) ?? []), c]);
	return [...by.entries()]
		.sort(([a], [b]) => rank(a) - rank(b) || a.localeCompare(b))
		.map(([key, list]) => {
			const sorted = [...list].sort((x, y) => x.name.localeCompare(y.name));
			return { key, label: label(key, list.find((c) => c.connection) ?? list[0]), mark: key === "claude" ? ("claude" as const) : credMark(sorted[0]), creds: sorted };
		});
}
