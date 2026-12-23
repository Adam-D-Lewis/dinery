// What a new agent may do on GitHub, without the screen: New agent's GitHub
// field, what it asks the machine for, and the words for what the agent will
// reach. The machine decides (crates/dine/src/github_limit.rs): a GitHub App
// connection reaches the agent's own repositories unless more is asked for,
// and never more than the connection itself.

import type { ConnectionInfo, GithubAsk, GithubLevel, GithubReach } from "./types.ts";

/** The permissions of dine's GitHub App, as crates/dine-proto/src/github_access.rs has them. */
export const GITHUB_PERMISSIONS: { id: string; name: string; levels: GithubLevel[] }[] = [
	{ id: "contents", name: "Code", levels: ["read", "write"] },
	{ id: "pull_requests", name: "Pull requests", levels: ["read", "write"] },
	{ id: "issues", name: "Issues", levels: ["read", "write"] },
	{ id: "actions", name: "Actions runs", levels: ["read"] },
	{ id: "checks", name: "Checks", levels: ["read"] },
	{ id: "workflows", name: "Workflow files", levels: ["write"] },
];

export interface GithubForm {
	level: "full" | "read" | "custom";
	/** Custom's picks, by permission; one left out is not given. */
	custom: Record<string, GithubLevel>;
	allRepos: boolean;
	/** "owner/name" besides the ones it starts on, as a schedule made in a terminal may have. */
	repos: string[];
}

/** Where the form starts; Custom starts from reading, so opening it gives nothing new. */
export const GITHUB_FORM: GithubForm = { level: "full", custom: { contents: "read", pull_requests: "read", issues: "read" }, allRepos: false, repos: [] };

/** The form for what was saved (a schedule's); none: where it starts. */
export const githubForm = (a?: GithubAsk | null): GithubForm => (a ? { level: a.access.level, custom: a.access.level === "custom" ? a.access.permissions : GITHUB_FORM.custom, allRepos: !!a.all_repos, repos: a.repos ?? [] } : GITHUB_FORM);

/** A connection the agent is to get, by what sends it. */
export interface GithubConn {
	id: string;
	account: string;
	reach: GithubReach;
}

interface Cred {
	id?: string;
	name: string;
	connection?: ConnectionInfo | null;
}

/** Whether dine made `c` for some agent's repositories: it makes the one a new agent needs itself, so no list to choose from has it. */
export const isGithubPart = (c: Cred): boolean => !!c.connection?.github?.part_of;

/** Of `creds`, the GitHub App connections a new agent gets only a part of. None on a machine from before that: it says nothing of what they reach. */
export function githubConns(creds: Cred[]): GithubConn[] {
	return creds.flatMap((c) => {
		const reach = c.connection?.github;
		return reach && !reach.exact ? [{ id: c.id || c.name, account: c.connection!.account, reach }] : [];
	});
}

const rank = (l: GithubLevel | undefined) => (l === "write" ? 2 : l === "read" ? 1 : 0);

/** The permissions Custom offers: what every one of `conns` may do. */
export function githubOffers(conns: GithubConn[]): { id: string; name: string; levels: GithubLevel[] }[] {
	return GITHUB_PERMISSIONS.map((p) => ({ ...p, levels: p.levels.filter((l) => conns.every((c) => rank(c.reach.permissions[p.id]) >= rank(l))) })).filter((p) => p.levels.length > 0);
}

/** Custom's picks, without what `conns` do not offer. */
function customOf(f: GithubForm, conns: GithubConn[]): Record<string, GithubLevel> {
	const offers = new Map(githubOffers(conns).map((p) => [p.id, p.levels]));
	return Object.fromEntries(Object.entries(f.custom).filter(([id, l]) => offers.get(id)?.includes(l)));
}

/** Sets permission `id` to `level`, or takes it out. */
export function setPermission(f: GithubForm, id: string, level: GithubLevel | "none"): GithubForm {
	const { [id]: _, ...rest } = f.custom;
	return { ...f, custom: level === "none" ? rest : { ...rest, [id]: level } };
}

/** "owner/name" of the GitHub addresses in `urls`, read as the machine reads them. */
export function githubRepos(urls: string[]): string[] {
	return urls.flatMap((address) => {
		let u: URL;
		try {
			u = new URL(address.trim());
		} catch {
			return [];
		}
		if (u.protocol !== "https:" || !["github.com", "www.github.com"].includes(u.hostname) || u.port || u.username || u.password || u.search || u.hash) return [];
		const [owner, name, ...rest] = u.pathname.split("/").filter(Boolean);
		return name && rest.length === 0 ? [`${owner}/${name.replace(/\.git$/, "")}`] : [];
	});
}

/** The repositories of `urls` that `c` reaches; null: every one it does. */
function reposFor(f: GithubForm, c: GithubConn, urls: string[]): string[] | null {
	if (f.allRepos || urls.length + f.repos.length === 0) return null;
	const low = (s: string) => s.toLowerCase();
	return [...new Set([...githubRepos(urls), ...f.repos])].filter((r) => low(r.split("/")[0]) === low(c.account) && (!c.reach.repos?.length || c.reach.repos.some((x) => low(x) === low(r))));
}

/** Of `conns`, those that reach none of the agent's repositories: it starts without them. */
export const githubLeft = (f: GithubForm, conns: GithubConn[], urls: string[]): GithubConn[] => conns.filter((c) => reposFor(f, c, urls)?.length === 0);

/** Of `conns`, those whose limits count for what it may do: the ones it gets, or all while they reach none of its repositories. */
export function githubGiven(f: GithubForm, conns: GithubConn[], urls: string[]): GithubConn[] {
	const left = githubLeft(f, conns, urls);
	return conns.length > left.length ? conns.filter((c) => !left.includes(c)) : conns;
}

/** What to send with the start for the connections it gets; nothing for the machine's own rule. */
export function githubAsk(f: GithubForm, conns: GithubConn[]): GithubAsk | undefined {
	if (conns.length === 0 || (f.level === "full" && !f.allRepos && f.repos.length === 0)) return undefined;
	return {
		access: f.level === "custom" ? { level: "custom", permissions: customOf(f, conns) } : { level: f.level },
		...(f.allRepos ? { all_repos: true } : f.repos.length ? { repos: f.repos } : {}),
	};
}

/** Why it cannot start so, if it cannot. */
export const githubProblem = (f: GithubForm, conns: GithubConn[]): string | null => (conns.length > 0 && f.level === "custom" && Object.keys(customOf(f, conns)).length === 0 ? "Choose at least one GitHub permission, or switch GitHub off." : null);

/** How much `c`'s tokens may do, in words. */
function fullWord(c: GithubConn): string {
	const p = c.reach.permissions;
	const usual = GITHUB_PERMISSIONS.filter((x) => x.id !== "workflows");
	if (usual.every((x) => p[x.id] === x.levels[x.levels.length - 1])) return p.workflows ? "Full access, workflow files too," : "Full access";
	return Object.values(p).every((l) => l === "read") ? "Read-only" : "All its connection allows";
}

/** What the agent reaches, for the field's folded line; `wide` when that is more than its own repositories. */
export function githubReach(f: GithubForm, conns: GithubConn[], urls: string[]): { text: string; wide: boolean } {
	const left = githubLeft(f, conns, urls);
	const given = conns.filter((c) => !left.includes(c));
	if (given.length === 0) return { text: `None: this agent's repositories are not among ${left.map((c) => c.account).join("'s or ")}'s`, wide: false };
	let wide = false;
	const parts = given.map((c) => {
		const own = reposFor(f, c, urls);
		if (own) return own.join(", ");
		wide = true;
		return c.reach.repos?.length ? c.reach.repos.join(", ") : `every repository of ${c.account} the app is installed on`;
	});
	const word = f.level === "read" ? "Read-only" : f.level === "custom" ? "Custom access" : fullWord(given[0]);
	return { text: `${word} to ${parts.join(", and ")}`, wide };
}

/** What a connection dine made for agents is named by: the repositories it reaches. */
export function partTitle(account: string, r: GithubReach): string {
	const [first, ...more] = r.repos ?? [];
	return first ? (more.length ? `${first} and ${more.length} more` : first) : `${account}, every repository`;
}
