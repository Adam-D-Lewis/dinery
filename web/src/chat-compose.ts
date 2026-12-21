// The chat's text box and message list, apart from the page (chat-page.tsx): what Enter does, which one button the box
// shows, when a paste becomes a file, how attached files ride in a message, the welcome and the suggestion in an empty
// box, the @ and / menus' tokens, and where times and the "new messages" count go. Each follows a practice of
// "the life of a composer" (composer.pablostanley.com); docs/design/orchestrator.md lists which.

import type { ChatItem } from "./types";

/** What a key press in the box does: send, or nothing special (the box types it, Shift+Enter a new line). */
export function enterAction(e: { key: string; shiftKey: boolean; isComposing: boolean; keyCode: number }, touch: boolean): "send" | null {
	if (e.key !== "Enter" || e.shiftKey) return null;
	// Enter that confirms a word in an input method (Japanese, Chinese) is the method's, not a send.
	if (e.isComposing || e.keyCode === 229) return null;
	// A phone's keyboard has no Shift+Enter: its Enter makes a new line and the button sends.
	return touch ? null : "send";
}

/** The box's one button: the microphone while it is empty, send once there is something, stop while the orchestrator
 * works and nothing is typed, and wait while files are still going up. */
export function primaryButton(s: { typed: boolean; files: number; uploading: boolean; working: boolean }): "mic" | "send" | "stop" | "wait" {
	const some = s.typed || s.files > 0;
	if (some && s.uploading) return "wait";
	if (some) return "send";
	return s.working ? "stop" : "mic";
}

const WALL_CHARS = 2000;
const WALL_LINES = 40;

/** Whether pasted text is a wall that goes in as a file rather than filling the box. */
export function isWall(text: string): boolean {
	return text.length >= WALL_CHARS || text.split("\n").length >= WALL_LINES;
}

const FILES_HEAD = "Attached files:";

/** The message sent for `text` with files at `paths` in the orchestrator's sandbox: the paths listed after the words. */
export function withFiles(text: string, paths: string[]): string {
	if (paths.length === 0) return text;
	const list = [FILES_HEAD, ...paths.map((p) => `- ${p}`)].join("\n");
	return text ? `${text}\n\n${list}` : list;
}

/** A message's words and its attached files, as `withFiles` wrote them: the list only when it ends the message. */
export function splitFiles(message: string): { text: string; files: string[] } {
	const at = message.lastIndexOf(FILES_HEAD);
	if (at < 0 || (at > 0 && !message.slice(0, at).endsWith("\n\n"))) return { text: message, files: [] };
	const lines = message.slice(at + FILES_HEAD.length).split("\n").slice(1);
	if (lines.length === 0 || !lines.every((l) => /^- \/\S/.test(l))) return { text: message, files: [] };
	return { text: message.slice(0, at).replace(/\n\n$/, ""), files: lines.map((l) => l.slice(2)) };
}

/** A sent file's name: its path's last part, less the time dine puts before an upload's name. */
export function fileLabel(path: string): string {
	return (path.split("/").pop() ?? path).replace(/^\d{13}-/, "");
}

/** The greeting over an empty chat: the time of day and the person's name, never more about them. */
export function welcomeOf(name: string | null, hour: number): string {
	const part = hour >= 5 && hour < 12 ? "morning" : hour >= 12 && hour < 17 ? "afternoon" : "evening";
	return name ? `Good ${part}, ${name}.` : `Good ${part}.`;
}

/** The question the empty box suggests (Tab takes it): what waits for the owner first, then the running work. */
export function suggestionOf(c: { needs: number; working: number }): string {
	if (c.needs === 1) return "What does the agent waiting for me need?";
	if (c.needs > 1) return `What do the ${c.needs} agents waiting for me need?`;
	if (c.working === 1) return "How is the running agent doing?";
	if (c.working > 1) return `How are the ${c.working} running agents doing?`;
	return "status?";
}

/** Whether the box holds only an action's word being typed ("/sta"): nothing to send yet. */
export function commandOnly(draft: string): boolean {
	return /^\/\S*$/.test(draft);
}

/** A menu's word being typed: "/" for an action at the start of the box, "@" for an agent after a space. */
export interface Token {
	kind: "/" | "@";
	query: string;
	start: number;
}

/** The token the caret is in, or null. */
export function tokenAt(text: string, caret: number): Token | null {
	const before = text.slice(0, caret);
	const m = /(^|\s)([@/])(\S*)$/.exec(before);
	if (!m) return null;
	const start = before.length - m[2].length - m[3].length;
	const kind = m[2] as "/" | "@";
	// Actions are the box's first word; a slash inside the text is the text's.
	if (kind === "/" && start !== 0) return null;
	return { kind, query: m[3], start };
}

/** `text` with the token (and the rest of its word) replaced by `insert` and a space, and the caret after them. */
export function applyPick(text: string, t: Token, insert: string): { text: string; caret: number } {
	const rest = text.slice(t.start);
	const end = t.start + (/^\S*/.exec(rest)?.[0].length ?? 0);
	const after = text.slice(end);
	if (!insert) return { text: text.slice(0, t.start) + after.replace(/^ /, ""), caret: t.start };
	const space = after.startsWith(" ") ? "" : " ";
	return { text: text.slice(0, t.start) + insert + space + after, caret: t.start + insert.length + 1 };
}

const PAUSE_MS = 10 * 60_000;

/** The items a time shows over: the first, and each that comes after a pause. */
export function timeBreaks(items: ChatItem[]): Set<number> {
	const out = new Set<number>();
	items.forEach((it, i) => {
		if (i === 0 || it.at_ms - items[i - 1].at_ms >= PAUSE_MS) out.add(it.id);
	});
	return out;
}

/** How many items after `seen` came from the orchestrator or dine: what arrived while the owner read further up. */
export function unseenCount(items: ChatItem[], seen: number): number {
	return items.filter((i) => i.id > seen && i.from !== "owner").length;
}
