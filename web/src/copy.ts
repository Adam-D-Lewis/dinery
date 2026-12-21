// Getting text out of the terminal: the copy shortcut, the clipboard write,
// agents' OSC 52 copy requests, and the screen as plain text.

interface KeyLike {
	key: string;
	ctrlKey: boolean;
	metaKey: boolean;
	shiftKey: boolean;
	altKey: boolean;
	type: string;
}

/** Whether a key press should copy the selection. Ctrl+C with nothing selected
 * is not a copy: it goes to the agent as an interrupt. */
export function isCopyKey(e: KeyLike, hasSelection: boolean): boolean {
	if (e.type !== "keydown" || e.altKey || e.key.toLowerCase() !== "c" || !hasSelection) return false;
	return e.metaKey || e.ctrlKey;
}

export interface ClipboardEnv {
	clipboard?: { writeText(text: string): Promise<void> };
	/** A copy that needs no permission, for browsers or pages without the async API. */
	fallback: (text: string) => boolean;
}

/** Copies `text`; true when it reached the clipboard. */
export async function copyText(text: string, env: ClipboardEnv): Promise<boolean> {
	if (!text) return false;
	try {
		if (env.clipboard) {
			await env.clipboard.writeText(text);
			return true;
		}
	} catch {}
	return env.fallback(text);
}

/** The copy that works without clipboard permission: select a hidden field and run the copy command. */
export function domFallback(text: string): boolean {
	const field = document.createElement("textarea");
	field.value = text;
	field.setAttribute("readonly", "");
	field.style.cssText = "position:fixed;top:0;left:0;opacity:0;pointer-events:none";
	const had = document.activeElement as HTMLElement | null;
	document.body.append(field);
	field.select();
	field.setSelectionRange(0, text.length);
	let ok = false;
	try {
		ok = document.execCommand("copy");
	} catch {}
	field.remove();
	had?.focus?.({ preventScroll: true });
	return ok;
}

export const copy = (text: string) => copyText(text, { clipboard: navigator.clipboard, fallback: domFallback });

const OSC52_MAX = 100_000;

/** The text of an OSC 52 "set clipboard" request (`<targets>;<base64>`), or null
 * for a read request ("?"), bad data, or more than 100 KB. */
export function parseOsc52(data: string): string | null {
	const at = data.indexOf(";");
	const b64 = data.slice(at + 1);
	if (at < 0 || !b64 || b64 === "?" || b64.length > (OSC52_MAX * 4) / 3 + 4) return null;
	try {
		const bin = atob(b64);
		if (bin.length > OSC52_MAX) return null;
		return new TextDecoder("utf-8", { fatal: true }).decode(Uint8Array.from(bin, (c) => c.charCodeAt(0)));
	} catch {
		return null;
	}
}

/** What to do when an agent sets the clipboard (Settings > Appearance): copy it
 * when it follows the owner's own selection or key press, always offer a Copy
 * chip, or ignore it. */
export type AgentClipboard = "select" | "ask" | "never";
export const AGENT_CLIPBOARD: AgentClipboard[] = ["select", "ask", "never"];
const AGENT_CLIPBOARD_KEY = "dine.agent-clipboard";
type Store = Pick<Storage, "getItem" | "setItem">;

/** This device's choice; Copy when I select when none was made or storage is unavailable. */
export function savedAgentClipboard(store: Store): AgentClipboard {
	try {
		const v = store.getItem(AGENT_CLIPBOARD_KEY);
		return AGENT_CLIPBOARD.includes(v as AgentClipboard) ? (v as AgentClipboard) : "select";
	} catch {
		return "select";
	}
}

export function saveAgentClipboard(store: Store, v: AgentClipboard) {
	try {
		store.setItem(AGENT_CLIPBOARD_KEY, v);
	} catch {}
}

/** How long after the owner's selection drag in a terminal an agent's copy
 * still counts as theirs. */
const OWN_MS = 1000;

/** An agent's clipboard write: copied at once only when it follows the owner's
 * own selection drag in that terminal (`sinceAction` ms ago; the browser's
 * `activation`, undefined where unknown), otherwise offered behind a Copy
 * chip, or ignored. */
export function agentCopy(setting: AgentClipboard, sinceAction: number, activation: boolean | undefined): "copy" | "offer" | "ignore" {
	if (setting === "never") return "ignore";
	const own = activation !== false && sinceAction <= OWN_MS;
	return setting === "select" && own ? "copy" : "offer";
}

/** The least a pointer must move between press and release to be a drag. */
const DRAG_PX = 4;

/** What in a terminal counts as the owner asking to copy: a pointer drag, the
 * gesture that selects text (an agent such as Claude Code then copies its own
 * selection with OSC 52). A key press (typing to the agent, Enter), a plain
 * click (focusing the terminal) or a finger's swipe (scrolling, which a
 * mouse-reporting agent also sees) never does, and a key press ends what a
 * drag allowed. */
export class CopyGesture {
	private down: { x: number; y: number } | undefined;
	private at = -Infinity;

	/** A press; `pointerType` as the browser gives it ("mouse", "pen", "touch"). */
	pointerDown(x: number, y: number, pointerType = "mouse") {
		this.down = pointerType === "touch" ? undefined : { x, y };
	}

	/** A release at `now` (ms) after a press. */
	pointerUp(x: number, y: number, now: number, pointerType = "mouse") {
		const d = this.down;
		this.down = undefined;
		if (d && pointerType !== "touch" && Math.hypot(x - d.x, y - d.y) >= DRAG_PX) this.at = now;
	}

	keyDown() {
		this.at = -Infinity;
	}

	/** Ms since the last drag, at `now`. */
	since(now: number): number {
		return now - this.at;
	}
}

interface LineLike {
	isWrapped: boolean;
	translateToString(trimRight: boolean): string;
}
interface BufferLike {
	length: number;
	getLine(i: number): LineLike | undefined;
}

/** Scrollback and screen as plain text (rows `from` up to `to`, all by default): wrapped rows rejoin, trailing blanks go. */
export function screenText(b: BufferLike, from = 0, to = b.length): string {
	const rows: string[] = [];
	for (let i = from; i < to; i++) {
		const l = b.getLine(i);
		if (!l) continue;
		const text = l.translateToString(!b.getLine(i + 1)?.isWrapped);
		if (l.isWrapped && rows.length) rows[rows.length - 1] += text;
		else rows.push(text);
	}
	while (rows.length && !rows[rows.length - 1]) rows.pop();
	return rows.join("\n");
}
