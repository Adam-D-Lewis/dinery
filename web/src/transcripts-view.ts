// Transcripts (docs/design/transcripts.md): agents' conversations, kept on the control plane after their sandboxes
// are deleted. The control plane hands out each agent's chat (`<agent>/chat.jsonl`, one entry per line) and the
// harness's raw log; this turns a chat into what the reader shows, and both into Markdown like `dine transcript show`.

import type { ChatEntry, Harness, Transcript, TranscriptAgent } from "./types";

/** What the reader shows, in order: a person's words, the agent's, a note, or a run of tool calls folded together. */
export type ChatItem =
	| { kind: "user"; text: string; at?: number }
	| { kind: "assistant"; text: string; at?: number }
	| { kind: "system"; text: string; at?: number }
	| { kind: "steps"; steps: Step[]; at?: number };

/** One tool call and what it gave back, or some thinking. */
export type Step = { kind: "tool"; tool: string; input: string; output?: string } | { kind: "thinking"; text: string };

/** The entries of a chat log's bytes; a line that is not an entry is skipped. */
export function parseChat(bytes: Uint8Array): ChatEntry[] {
	const out: ChatEntry[] = [];
	for (const line of new TextDecoder().decode(bytes).split("\n")) {
		if (!line.trim()) continue;
		try {
			const e = JSON.parse(line) as ChatEntry;
			if (typeof e.text === "string" && typeof e.kind === "string" && typeof e.role === "string") out.push(e);
		} catch {
			// A cut line: the log's limit fell inside it.
		}
	}
	return out;
}

/** A chat as the reader shows it: tool calls, their output and thinking between two things said fold into one item. */
export function chatItems(entries: ChatEntry[]): ChatItem[] {
	const out: ChatItem[] = [];
	const steps = (): Step[] => {
		const last = out.at(-1);
		if (last?.kind === "steps") return last.steps;
		const s: Step[] = [];
		out.push({ kind: "steps", steps: s });
		return s;
	};
	for (const e of entries) {
		if (e.kind === "text") {
			out.push({ kind: e.role, text: e.text, ...(e.at ? { at: e.at } : {}) });
		} else if (e.kind === "thinking") {
			steps().push({ kind: "thinking", text: e.text });
		} else if (e.kind === "tool") {
			steps().push({ kind: "tool", tool: e.tool ?? "tool", input: e.text });
		} else {
			const s = steps();
			const open = [...s].reverse().find((x) => x.kind === "tool" && x.output === undefined);
			if (open && open.kind === "tool") open.output = e.text;
			else s.push({ kind: "tool", tool: e.tool ?? "output", input: "", output: e.text });
		}
	}
	return out;
}

/** What a run of steps says, folded: "3 tool calls: Bash, Read". */
export function stepsSummary(steps: Step[]): string {
	const tools = steps.filter((s) => s.kind === "tool") as Extract<Step, { kind: "tool" }>[];
	const thought = steps.length - tools.length;
	const names = [...new Set(tools.map((t) => t.tool))];
	const parts: string[] = [];
	if (tools.length) parts.push(`${tools.length} tool ${tools.length === 1 ? "call" : "calls"}: ${names.slice(0, 4).join(", ")}${names.length > 4 ? ", ..." : ""}`);
	if (thought) parts.push(thought === 1 ? "thinking" : `thinking (${thought})`);
	return parts.join(" · ");
}

function fence(text: string): string {
	let ticks = "```";
	while (text.includes(ticks)) ticks += "`";
	return `${ticks}\n${text.trimEnd()}\n${ticks}\n\n`;
}

/** One entry as Markdown, as `dine transcript show` writes it (transcript-md-cases.json holds both to it). */
export function entryMarkdown(e: ChatEntry): string {
	const t = e.text.trimEnd();
	if (e.role === "system") return `_${t}_\n\n`;
	if (e.kind === "text") return e.role === "user" ? `**User**\n\n${t}\n\n` : `**Assistant**\n\n${t}\n\n`;
	if (e.kind === "thinking") return `<details><summary>Thinking</summary>\n\n${t}\n\n</details>\n\n`;
	if (e.kind === "tool") return `**Tool: ${e.tool ?? "tool"}**\n\n${fence(e.text)}`;
	return `**Result**\n\n${fence(e.text)}`;
}

/** A transcript as Markdown: its facts, then each agent's prompt, chat and messages. */
export function transcriptMarkdown(t: Transcript, chats: Map<number, ChatEntry[]>): string {
	const m = t.meta;
	let out = `# ${m.name}\n\n- Workspace: \`${m.workspace}\`\n- Machine: ${m.machine_name}\n`;
	for (const p of m.projects) out += `- Project: ${p.name}${p.repo ? ` (${p.repo})` : ""}${p.branch ? `, branch \`${p.branch}\`` : ""}\n`;
	if (m.credentials.length) out += `- Credentials: ${m.credentials.join(", ")}\n`;
	for (const a of m.agents) {
		out += `\n## Agent ${a.index}: ${a.title} (${a.harness})\n\n`;
		const chat = chats.get(a.index);
		// The chat says the prompt itself when it holds the person's words.
		if (a.prompt && !chat?.some((e) => e.role === "user" && e.kind === "text")) out += `**Prompt**\n\n${a.prompt}\n\n`;
		if (chat) out += chat.map(entryMarkdown).join("");
		else out += a.no_log ? "_Its harness keeps no log dine reads yet._\n\n" : "_No conversation was captured._\n\n";
		if (a.messages.length) {
			out += "### Messages sent through dine\n\n";
			for (const msg of a.messages) out += `- (${msg.read_ms ? "read" : msg.delivered_ms ? "delivered" : "not delivered"}) ${msg.text}\n`;
			out += "\n";
		}
	}
	return out;
}

/** The harness of an agent as the app's brand marks know it. */
export function harnessOf(a: TranscriptAgent): Harness {
	if (a.harness === "claude") return { kind: "claude" };
	if (a.harness === "codex") return { kind: "codex" };
	if (a.harness === "command") return { kind: "command", line: "" };
	return { kind: "preset", id: a.harness };
}

/** The repository a transcript is about, for its row: the first project's, without its scheme and host when on GitHub. */
export function repoText(t: Transcript): string {
	const p = t.meta.projects.find((x) => x.repo) ?? t.meta.projects[0];
	if (!p) return "";
	const gh = p.repo?.match(/^https:\/\/github\.com\/([^/]+\/[^/]+?)(?:\.git)?$/);
	return gh ? gh[1]! : (p.repo ?? p.name);
}

/** Its title for a list: its first agent's. */
export function titleOf(t: Transcript): string {
	return t.meta.agents[0]?.title || t.meta.name;
}

export type TranscriptFilter = "all" | "live" | "deleted";

/** The transcripts a filter and a search keep, newest first. A search holds each of its words in the title,
 * repositories, machine, harness, prompts, messages or final reports (as the control plane's `matches`). */
export function shownTranscripts(list: Transcript[], filter: TranscriptFilter, query: string): Transcript[] {
	const words = query.toLowerCase().split(/\s+/).filter(Boolean);
	return list
		.filter((t) => filter === "all" || (filter === "deleted") === (t.deleted_ms !== undefined && t.deleted_ms !== null))
		.filter((t) => {
			if (!words.length) return true;
			const m = t.meta;
			const hay = [m.workspace, m.name, m.machine_name, ...m.projects.flatMap((p) => [p.name, p.repo ?? "", p.branch ?? ""]), ...m.agents.flatMap((a) => [a.title, a.harness, a.prompt ?? "", a.final_report ?? "", ...a.messages.map((x) => x.text)])].join("\n").toLowerCase();
			return words.every((w) => hay.includes(w));
		})
		.sort((a, b) => b.updated_ms - a.updated_ms);
}

/** The raw harness logs of a transcript: every log but the chats. */
export function rawLogs(t: Transcript): { name: string; size: number }[] {
	return t.logs.filter((l) => !l.name.endsWith("/chat.jsonl"));
}

/** The file a download is saved as. */
export function transcriptFile(t: Transcript, ext: "md" | "jsonl"): string {
	const base = titleOf(t).replace(/[^\w.-]+/g, "-").replace(/^-+|-+$/g, "").slice(0, 60) || "transcript";
	return `${base}-${t.meta.workspace}.${ext}`;
}

type ReadReq = { op: "transcript_read"; workspace: string; name: string; offset: number };
type ReadReply = { result: "transcript_bytes"; data: string; size: number } | { result: "error"; message: string } | { result: string };

/** Log `name` whole, read a piece per request. */
export async function readLog(ask: (req: ReadReq) => Promise<ReadReply>, workspace: string, name: string): Promise<Uint8Array> {
	const pieces: Uint8Array[] = [];
	let have = 0;
	let size = -1;
	while (size < 0 || have < size) {
		const r = await ask({ op: "transcript_read", workspace, name, offset: have });
		if (r.result !== "transcript_bytes") throw new Error("message" in r && typeof r.message === "string" ? r.message : `Unexpected reply ${r.result}`);
		const b = r as Extract<ReadReply, { result: "transcript_bytes" }>;
		const piece = Uint8Array.from(atob(b.data), (c) => c.charCodeAt(0));
		size = b.size;
		if (!piece.length && have < size) throw new Error("The log ended early; open it again");
		pieces.push(piece);
		have += piece.length;
	}
	const out = new Uint8Array(have);
	let at = 0;
	for (const p of pieces) out.set(p, (at += p.length) - p.length);
	return out;
}
