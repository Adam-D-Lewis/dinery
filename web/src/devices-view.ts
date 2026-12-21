// The Devices list on the Profile page: what kind each device is, and when, where and how it was last used.

import { ago } from "./changes-view.ts";
import type { DeviceInfo, LastUsed, Via } from "./types.ts";

export type DeviceKind = "phone" | "browser" | "terminal" | "gateway" | "desktop";

/**
 * A device's kind, from the fleet's gateway mark and the name the app or CLI gives itself (`device-name.ts`,
 * `dine device key`'s "CLI on <machine>"). A name typed by hand that says none of these is a desktop.
 */
export function deviceKind(d: Pick<DeviceInfo, "name" | "gateway">): DeviceKind {
	if (d.gateway || / LAN gateway$/.test(d.name)) return "gateway";
	if (/^CLI\b/.test(d.name)) return "terminal";
	if (/\bbrowser$/i.test(d.name)) return "browser";
	if (/\b(iPhone|iPad|Android)\b/.test(d.name) && !/desktop app$/.test(d.name)) return "phone";
	return "desktop";
}

const HOW: Record<Exclude<Via, "local">, string> = { relay: ", through the relay", lan: ", through the local network", direct: ", directly" };

/**
 * A last use in parts: "Last used 3 min ago", then `before` the machine's name (null when not known) and `after` it:
 * " on " studio ", through the relay"; the CLI at the machine, signed in as a device, ", from " studio "'s CLI".
 */
export function lastUsedParts(u: LastUsed, machineName: (id: string) => string | null, now = Date.now()): { when: string; before: string; on: string | null; after: string } {
	const when = `Last used ${ago(u.at_ms / 1000, now / 1000)}`;
	const on = machineName(u.machine);
	if (u.via === "local") return on ? { when, before: ", from ", on, after: "'s CLI" } : { when, before: "", on, after: ", from the machine's CLI" };
	return { when, before: on ? " on " : "", on, after: HOW[u.via] ?? "" };
}

/** "Last used 3 min ago on studio, through the relay", or "Never used". `machineName` names a machine by its id. */
export function lastUsedLine(u: LastUsed | undefined, machineName: (id: string) => string | null, now = Date.now()): string {
	if (!u) return "Never used";
	const p = lastUsedParts(u, machineName, now);
	return `${p.when}${p.before}${p.on ?? ""}${p.after}`;
}

/** The most recently used first; those never used after, by name. */
export function byLastUse(a: DeviceInfo, b: DeviceInfo): number {
	return (b.last_used?.at_ms ?? -1) - (a.last_used?.at_ms ?? -1) || a.name.localeCompare(b.name);
}
