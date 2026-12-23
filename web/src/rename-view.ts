// What renaming sends: an agent's name, or a group's for each sandbox in it.

import type { Row } from "./model.ts";

/** The longest name a machine keeps, in characters (dine_proto::MAX_NAME). */
export const MAX_NAME = 80;

/** What to send for what was typed: the name, or null to clear it. */
export const nameOrClear = (typed: string): string | null => typed.trim() || null;

/** The sandboxes a group's rows are in, each once: a group's name is kept by each of its sandboxes. */
export function groupSandboxes(rows: Row[]): Row[] {
	const seen = new Map<string, Row>();
	for (const r of rows) {
		const key = `${r.machine.id}:${r.workspace.id}`;
		if (!seen.has(key)) seen.set(key, r);
	}
	return [...seen.values()];
}
