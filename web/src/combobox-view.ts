// The logic behind the app's one dropdown (combobox.tsx): which options a
// search keeps, how they group, and where the keyboard moves.

import type { ComponentChildren } from "preact";
import type { Tone } from "./ui";

/** One choice: a label, an optional muted second line, meta at the right and a group heading. */
export interface Option<V extends string = string> {
	value: V;
	label: string;
	detail?: string;
	/** A short code beside the label (a workspace's id), searched like the label. */
	tag?: string;
	meta?: string;
	group?: string;
	/** A status pictogram before the label. */
	tone?: Tone;
	/** A picture before the label (a data: URL): an account's avatar. */
	avatar?: string;
	/** Its person's tags, shown as coloured pills after the label. */
	badges?: string[];
	/** A mark before the label, such as a model provider's. */
	lead?: ComponentChildren;
	disabled?: boolean;
}

/** Whether `word`'s letters appear in `text` in order. */
function loose(text: string, word: string): boolean {
	let i = 0;
	for (const c of text) if (c === word[i] && ++i === word.length) return true;
	return false;
}

/** How well one search word matches: 4 at the label's start, 3 in the label,
 * 2 in the second line or group heading, 1 as letters in order, 0 not at all. */
function wordScore(label: string, detail: string, word: string): number {
	if (label.startsWith(word)) return 4;
	if (label.includes(word)) return 3;
	if (detail.includes(word)) return 2;
	return loose(label, word) || loose(detail, word) ? 1 : 0;
}

/** The options a search keeps, closest first; every word must match. Ties keep their order. */
export function filterOptions<O extends Option>(options: O[], query: string): O[] {
	const words = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
	if (!words.length) return options;
	const scored: { o: O; score: number; i: number }[] = [];
	options.forEach((o, i) => {
		const label = `${o.label} ${o.tag ?? ""}`.toLowerCase();
		const detail = `${o.detail ?? ""}\n${o.group ?? ""}`.toLowerCase();
		let score = 0;
		for (const w of words) {
			const s = wordScore(label, detail, w);
			if (!s) return;
			score += s;
		}
		scored.push({ o, score, i });
	});
	return scored.sort((a, b) => b.score - a.score || a.i - b.i).map((x) => x.o);
}

/** Options under their group heading ("" for none), groups in the order they first appear. */
export function groupOptions<O extends Option>(options: O[]): { group: string; options: O[] }[] {
	const by = new Map<string, O[]>();
	for (const o of options) {
		const g = o.group ?? "";
		by.set(g, [...(by.get(g) ?? []), o]);
	}
	return [...by].map(([group, options]) => ({ group, options }));
}

export type MoveKey = "ArrowDown" | "ArrowUp" | "Home" | "End";

/** The highlighted option after a key: arrows wrap, every move skips disabled options; -1 is none. */
export function moveTo(options: { disabled?: boolean }[], active: number, key: MoveKey): number {
	const ok = options.flatMap((o, i) => (o.disabled ? [] : [i]));
	if (!ok.length) return -1;
	if (key === "Home") return ok[0];
	if (key === "End") return ok[ok.length - 1];
	if (key === "ArrowDown") return ok.find((i) => i > active) ?? ok[0];
	const from = active < 0 ? options.length : active;
	return [...ok].reverse().find((i) => i < from) ?? ok[ok.length - 1];
}

/** Where typing `typed` moves the highlight in a list without a search field:
 * the next label starting with it. A single letter moves on from the current
 * option, so pressing it again cycles; a longer prefix keeps a current match. */
export function typeahead(options: Option[], active: number, typed: string): number {
	const t = typed.toLowerCase();
	const n = options.length;
	const from = t.length === 1 ? active + 1 : Math.max(active, 0);
	for (let k = 0; k < n; k++) {
		const i = (from + k) % n;
		if (!options[i].disabled && options[i].label.toLowerCase().startsWith(t)) return i;
	}
	return active;
}

/** Where the list opens beside its button: below when it fits there, else on
 * the roomier side, at most `wanted` tall. Keeps 4px from the button and 8px
 * from the window's edge. */
export function placement(button: { top: number; bottom: number }, viewport: number, wanted: number): { above: boolean; maxHeight: number } {
	const below = viewport - button.bottom - 12;
	const above = button.top - 12;
	const up = below < wanted && above > below;
	return { above: up, maxHeight: Math.min(wanted, up ? above : below) };
}
