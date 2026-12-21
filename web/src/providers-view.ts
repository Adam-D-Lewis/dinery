// Settings > Providers (docs/design/models.md): the owner's own model
// providers as the form edits them and the list shows them. Pure, tested.

import type { Option } from "./combobox-view.ts";
import type { CredInfo, ProviderInfo } from "./types";

export interface ProviderForm {
	id: string;
	name: string;
	baseUrl: string;
	api: "open_ai" | "anthropic";
	/** The variable of the stored credential its requests carry; "" for none. */
	env: string;
	/** The models, typed or fetched: one per word or comma. */
	models: string;
}

/** What `provider_save` takes. */
export interface ProviderDraft {
	id: string;
	name: string;
	api: "open_ai" | "anthropic";
	base_url: string;
	env?: string;
	models: { id: string; name: string }[];
}

/** Typed model ids, one per word or comma, each once. */
export function modelIds(text: string): string[] {
	return [...new Set(text.split(/[\s,]+/).filter(Boolean))];
}

/** The host of a base URL, or null. */
export function hostOf(url: string): string | null {
	try {
		const u = new URL(url);
		if (u.protocol !== "https:" && u.protocol !== "http:") return null;
		return u.hostname.replace(/^\[|\]$/g, "").toLowerCase() || null;
	} catch {
		return null;
	}
}

/** The form as the provider dined keeps, or what is wrong, in a sentence. `builtin` are ids dine already has. */
export function draftOf(f: ProviderForm, builtin: string[] = []): ProviderDraft | { error: string } {
	const id = f.id.trim();
	if (!/^[a-z0-9-]{1,40}$/.test(id)) return { error: "The id takes a-z, 0-9 and -." };
	if (builtin.includes(id)) return { error: `${id} is built in; choose another id.` };
	const base = f.baseUrl.trim();
	if (!hostOf(base)) return { error: "The base URL starts with https:// or http://." };
	const models = modelIds(f.models);
	if (!models.length) return { error: "Fetch its models or type at least one." };
	return { id, name: f.name.trim(), api: f.api, base_url: base, ...(f.env ? { env: f.env } : {}), models: models.map((m) => ({ id: m, name: m })) };
}

function covers(pattern: string, host: string): boolean {
	return pattern.startsWith("*.") ? host.endsWith(pattern.slice(1)) : pattern.toLowerCase() === host;
}

/** The keys a provider at `baseUrl` may carry: no key, and each stored credential whose hosts include its host (one per variable). */
export function keyChoices(creds: CredInfo[], baseUrl: string): Option[] {
	const host = hostOf(baseUrl.trim());
	const fit = host ? creds.filter((c) => c.hosts.some((h) => covers(h, host))) : [];
	const byEnv = new Map(fit.map((c) => [c.env, c]));
	return [{ value: "", label: "No key", detail: "A server that takes requests without one" }, ...[...byEnv.values()].map((c) => ({ value: c.env, label: c.name, detail: `$${c.env} · ${c.hosts.join(", ")}` }))];
}

/** A provider's line in the list: its host, how many models, what key it needs, and where it comes from. */
export function providerLine(p: ProviderInfo): string {
	const n = p.models.length;
	const key = !p.env ? "no key" : p.credentials.length ? `credential ${p.credentials.join(" or ")}` : `no ${p.env} credential`;
	const from = p.source === "pi_models" ? "from Pi models.json" : null;
	return [hostOf(p.base_url) ?? p.base_url, `${n} model${n === 1 ? "" : "s"}`, key, from].filter(Boolean).join(" · ");
}
