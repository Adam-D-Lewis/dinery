// The agents list grouped by repository: each sandbox's set of repositories is one group, so everything running on a
// repository, or on the same few repositories together, shows in one place with its states counted.

import type { Bucket } from "./route.ts";

export interface Group<T> {
	/** What sets it apart from every other group: its repositories, or its name and whose it is. */
	key: string;
	/** The name its owner gave the group's sandboxes, shown in place of their repositories. */
	name?: string;
	/** The group's repositories ("owner/name"), sorted; empty for sandboxes with none. */
	repos: string[];
	rows: T[];
	/** Agents per state; shells are not counted. */
	counts: Record<Bucket, number>;
}

/** The group name a sandbox was given, and whose sandbox it is: a name gathers only its own person's sandboxes. */
export interface GroupName {
	name: string;
	owner?: string;
}

/** Rows grouped by their repositories, or by the group name their sandbox was given (`nameOf`, any case, per owner): groups
 * that need you first, then those with agents working, then by name; the group with no repository last. `bucketOf` gives
 * null for a row that is not an agent (a shell). */
export function groupRows<T>(rows: T[], reposOf: (r: T) => string[], bucketOf: (r: T) => Bucket | null, nameOf: (r: T) => GroupName | undefined = () => undefined): Group<T>[] {
	const by = new Map<string, Group<T>>();
	for (const r of rows) {
		const given = nameOf(r);
		const name = given?.name;
		const seen = new Map<string, string>();
		for (const n of reposOf(r)) if (!seen.has(n.toLowerCase())) seen.set(n.toLowerCase(), n);
		const sorted = (m: Map<string, string>) => [...m.entries()].sort(([a], [b]) => a.localeCompare(b)).map(([, n]) => n);
		// A name never shares a group with repositories that read the same, nor with another person's sandboxes.
		const key = name ? `\0${given?.owner ?? ""}\0${name.toLowerCase()}` : [...seen.keys()].sort().join("\n");
		const g = by.get(key) ?? { key, ...(name ? { name } : {}), repos: sorted(seen), rows: [], counts: { needs: 0, working: 0, idle: 0, stopped: 0 } };
		// A named group holds every repository of its sandboxes.
		if (name) g.repos = sorted(new Map([...g.repos.map((n): [string, string] => [n.toLowerCase(), n]), ...seen]));
		g.rows.push(r);
		const b = bucketOf(r);
		if (b) g.counts[b]++;
		by.set(key, g);
	}
	const unnamed = (g: Group<T>) => !g.name && g.repos.length === 0;
	const label = (g: Group<T>) => (g.name ?? g.repos.join(" ")).toLowerCase();
	return [...by.values()].sort((a, b) => Number(unnamed(a)) - Number(unnamed(b)) || b.counts.needs - a.counts.needs || b.counts.working - a.counts.working || label(a).localeCompare(label(b)));
}
