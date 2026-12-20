// A credential's own name, tags and value as its row edits them: what the
// row shows, which tags to suggest, and what to send. The rules are the
// machine's (dine_proto::cred_label, dine_proto::cred_tags,
// Request::CredSetValue).

import type { CredInfo, Request } from "./types.ts";

const MAX_TAGS = 16;
const MAX_TAG = 32;

/** The row's title: its own name when it has one, with what it would be called otherwise as the secondary line. */
export function shownName(c: CredInfo, fallback: string): { title: string; sub: string | null } {
	const own = c.label?.trim();
	return own ? { title: own, sub: fallback } : { title: fallback, sub: null };
}

/** The fleet's tags `have` lacks, matching `typed`: those starting with it first. At most 8. */
export function suggestions(typed: string, have: string[], all: string[]): string[] {
	const t = typed.trim().toLowerCase();
	const free = all.filter((x) => !have.includes(x));
	const starts = free.filter((x) => x.startsWith(t));
	const within = t ? free.filter((x) => !x.startsWith(t) && x.includes(t)) : [];
	return [...starts, ...within].slice(0, 8);
}

/** `have` with `typed` added, or why it cannot be. */
export function addTag(have: string[], typed: string): { tags?: string[]; error?: string } {
	const t = typed.trim().toLowerCase();
	if (!t || have.includes(t)) return { tags: have };
	if (t.length > MAX_TAG || !/^[a-z0-9_-]+$/.test(t)) return { error: `"${t}" is not a tag: one word of letters, digits, - and _, at most ${MAX_TAG} characters` };
	if (have.length >= MAX_TAGS) return { error: `A credential takes at most ${MAX_TAGS} tags` };
	return { tags: [...have, t] };
}

/** What to send: the name (null clears it) and the tags, each only when changed. */
export function changes(c: CredInfo, name: string, tags: string[]): { label?: string | null; tags?: string[] } {
	const out: { label?: string | null; tags?: string[] } = {};
	const was = c.label?.trim() || null;
	const now = name.trim() || null;
	if (was !== now) out.label = now;
	if ((c.tags ?? []).join(",") !== tags.join(",")) out.tags = tags;
	return out;
}

/**
 * What the field for a new value is called, in the words of its kind, or
 * null when the credential takes no pasted value: connected accounts and
 * OAuth sign in again, and SSH keys, clusters, databases, cloud accounts and
 * plug-ins are added anew.
 */
export function replaceLabel(c: CredInfo): string | null {
	if (c.oauth || c.connection || c.ssh || c.kube || c.db || c.cloud || c.plugin) return null;
	if (c.env.endsWith("_PASSWORD")) return "Replace password";
	if (c.env.endsWith("_SECRET")) return "Replace secret";
	if (c.env.endsWith("_KEY")) return "Replace key";
	return "Replace token";
}

/** What Save sends, in order: the new value (when one was pasted), then the name and tags that changed. */
export function editRequests(c: CredInfo, name: string, tags: string[], value: string): Request[] {
	const id = c.id || c.name;
	const out: Request[] = [];
	const v = value.trim();
	if (v) out.push({ op: "cred_set_value", name: id, value: v });
	const ch = changes(c, name, tags);
	if (ch.label !== undefined) out.push({ op: "cred_rename", name: id, ...(ch.label ? { label: ch.label } : {}) });
	if (ch.tags) out.push({ op: "cred_tags", name: id, tags: ch.tags });
	return out;
}
