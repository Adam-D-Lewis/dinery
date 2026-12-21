// The model catalogue (`op: "models"`, docs/design/models.md) as the model
// pickers show it: in New agent, and in the agent and chat headers to move a
// running agent. Pure, so the CLI's rules are tested here once.

import type { Option } from "./combobox-view.ts";
import type { ModelEntry, ProviderInfo } from "./types.ts";

/** What a model needs before an agent can run on it. */
export type Fit =
	/** Ready: the credential it uses (none for a provider that needs no key). */
	| { kind: "ready"; credential: string | null }
	/** The sandbox does not hold its credential yet: choosing it grants this one. */
	| { kind: "grant"; credential: string }
	/** The person holds no credential for it. */
	| { kind: "missing"; env: string; add: string }
	/** Several credentials fit: the start names one. */
	| { kind: "several"; names: string[] }
	/** This machine cannot reach the provider. */
	| { kind: "unavailable"; why: string };

/** `provider/model`, split at the first `/`. */
export function splitModel(model: string): [string, string] | null {
	const i = model.indexOf("/");
	return i > 0 && i < model.length - 1 ? [model.slice(0, i), model.slice(i + 1)] : null;
}

/** What `p`'s models need, for an agent whose sandbox holds `held` (a running one), or a new one (`held` absent). */
export function fitOf(p: ProviderInfo, held?: string[]): Fit {
	if (p.unavailable) return { kind: "unavailable", why: p.unavailable };
	if (!p.env) return { kind: "ready", credential: null };
	const inside = held?.find((c) => p.credentials.includes(c));
	if (inside) return { kind: "ready", credential: inside };
	if (p.credentials.length === 0) {
		const add = p.preset ? `Add a ${p.name} credential in Settings > Credentials` : `Add a credential holding ${p.env} in Settings > Credentials`;
		return { kind: "missing", env: p.env, add };
	}
	if (p.credentials.length > 1) return { kind: "several", names: p.credentials };
	return held ? { kind: "grant", credential: p.credentials[0] } : { kind: "ready", credential: p.credentials[0] };
}

/** The fit in a few words, for an option's second line. */
export function fitText(f: Fit): string {
	switch (f.kind) {
		case "ready":
			return f.credential ? `Uses credential ${f.credential}` : "Needs no key";
		case "grant":
			return `Grants ${f.credential}`;
		case "missing":
			return `No ${f.env} credential`;
		case "several":
			return `Uses credential ${f.names.join(" or ")}`;
		case "unavailable":
			return `Unavailable here: ${f.why}`;
	}
}

function context(m: ModelEntry): string | null {
	if (!m.context) return null;
	return m.context >= 1_000_000 ? `${+(m.context / 1_000_000).toFixed(1)}M` : `${Math.round(m.context / 1000)}K`;
}

/** The harness that runs `model` first; null when the catalogue does not list its provider. */
export function harnessFor(providers: ProviderInfo[], model: string): string | null {
	const s = splitModel(model);
	return (s && providers.find((p) => p.id === s[0])?.harnesses[0]) || null;
}

/** Why `harness` cannot run `model`, naming one that can; null when it can or the provider is not listed. */
export function harnessProblem(providers: ProviderInfo[], model: string, harness: string, names: Map<string, string>): string | null {
	const s = splitModel(model);
	const p = s && providers.find((x) => x.id === s[0]);
	if (!p || p.harnesses.includes(harness)) return null;
	const can = p.harnesses.map((h) => names.get(h) ?? h).join(" or ");
	return `${names.get(harness) ?? harness} cannot run ${p.name} models; ${can} can`;
}

/**
 * Every model as a dropdown option, grouped by provider, the chosen one first in its group's order kept. A model the
 * person cannot use yet is listed, never hidden, and disabled with the reason; with `harness`, models it cannot run
 * are marked with the agent that can.
 */
export function modelOptions(providers: ProviderInfo[], opts: { held?: string[]; harness?: string; names?: Map<string, string> } = {}): Option[] {
	const out: Option[] = [];
	for (const p of providers) {
		const f = fitOf(p, opts.held);
		const runs = !opts.harness || p.harnesses.includes(opts.harness);
		const other = opts.names?.get(p.harnesses[0]) ?? p.harnesses[0];
		for (const m of p.models) {
			const bits = [runs ? fitText(f) : `Runs in ${other}`, context(m) ? `${context(m)} context` : null].filter(Boolean);
			out.push({
				value: `${p.id}/${m.id}`,
				label: m.name,
				detail: bits.join(" · "),
				group: p.name,
				disabled: f.kind === "missing" || f.kind === "unavailable" || !runs,
			});
		}
	}
	return out;
}
