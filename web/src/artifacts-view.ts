// Documents agents published (`dine artifact publish`), as the app lists
// them: each machine keeps those its sandboxes published, so the list is
// every machine's answer together, each document with its machine.

import type { Artifact } from "./types";

/** A document and the machine that keeps it. */
export interface Kept {
	machine: string;
	artifact: Artifact;
}

/** Every machine's documents in one list, newest first. */
export function merged(answers: [string, Artifact[]][]): Kept[] {
	return answers.flatMap(([machine, list]) => list.map((artifact) => ({ machine, artifact }))).sort((a, b) => b.artifact.created_ms - a.artifact.created_ms || (a.artifact.id < b.artifact.id ? 1 : -1));
}

/** What one sandbox published: a sandbox is its id on its machine. */
export function ofSandbox(all: Kept[], machine: string, workspace: string): Kept[] {
	return all.filter((k) => k.machine === machine && k.artifact.workspace === workspace);
}

/** What the sandboxes of a schedule's or workflow's runs published; with `run`, that run's only. */
export function ofRun(all: Kept[], schedule: string, run?: string): Kept[] {
	return all.filter((k) => k.artifact.run?.schedule === schedule && (run === undefined || k.artifact.run.run === run));
}

/** The file a download is saved as. */
export function downloadName(a: Artifact, ext: "md" | "html" | "pdf"): string {
	const base = a.title.replace(/[^\w.-]+/g, "-").replace(/^-+|-+$/g, "") || "document";
	return `${base}-${a.id}.${ext}`;
}

export function sizeText(bytes: number): string {
	if (bytes < 1024) return `${bytes} B`;
	if (bytes < 1 << 20) return `${(bytes / 1024).toFixed(1)} KiB`;
	return `${(bytes / (1 << 20)).toFixed(1)} MiB`;
}

type ReadReq = { op: "artifact_read"; id: string; path?: string; offset: number; version?: string };
type ReadReply = { result: "artifact_bytes"; data: string; size: number; version: string } | { result: "error"; message: string } | { result: string };

/** Times a read starts over when the document changes under it (dined made a new safe copy). */
const RESTARTS = 2;

/**
 * Document `id` whole, read a piece per request (`artifact_read`) so its size
 * is not bound to a frame. Every piece is of the version the first named; a
 * piece of another is refused by the machine, and the read starts over.
 */
export async function readWhole(ask: (req: ReadReq) => Promise<ReadReply>, id: string, path?: string): Promise<Uint8Array> {
	const at = path === undefined ? {} : { path };
	for (let attempt = 0; ; attempt++) {
		const pieces: Uint8Array[] = [];
		let have = 0;
		let version: string | undefined;
		let size = -1;
		while (size < 0 || have < size) {
			const r = await ask(version === undefined ? { op: "artifact_read", id, ...at, offset: have } : { op: "artifact_read", id, ...at, offset: have, version });
			if (r.result !== "artifact_bytes") {
				const message = "message" in r && typeof r.message === "string" ? r.message : `Unexpected reply ${r.result}`;
				if (version !== undefined && attempt < RESTARTS) break;
				throw new Error(message);
			}
			const b = r as Extract<ReadReply, { result: "artifact_bytes" }>;
			const piece = Uint8Array.from(atob(b.data), (c) => c.charCodeAt(0));
			if (!piece.length && have < b.size) throw new Error("The document ended early; open it again");
			pieces.push(piece);
			have += piece.length;
			version = b.version;
			size = b.size;
		}
		if (size >= 0 && have >= size) {
			const out = new Uint8Array(have);
			let at = 0;
			for (const p of pieces) out.set(p, (at += p.length) - p.length);
			return out;
		}
	}
}

/** What kind of document it is, in words. */
export function kindText(a: Artifact): string {
	if (a.format === "html") return "HTML page";
	if (a.format === "markdown") return "Markdown";
	if (a.format === "pdf") return "PDF";
	const kind = { "image/svg+xml": "SVG", "image/png": "PNG", "image/jpeg": "JPEG", "image/gif": "GIF", "image/webp": "WebP" }[a.media ?? ""];
	return kind ? `${kind} image` : "Image";
}

export type ArtifactKind = "all" | Artifact["format"];
export type ArtifactSort = "newest" | "oldest" | "name" | "size";

/** How many documents of each kind, for the artifacts page's tabs. */
export function kindCounts(list: Kept[]): Record<ArtifactKind, number> {
	const n = { all: list.length, markdown: 0, html: 0, image: 0, pdf: 0 };
	for (const k of list) n[k.artifact.format]++;
	return n;
}

const dayStart = (ms: number) => new Date(new Date(ms).toDateString()).getTime();

/** The day a document was published, in words: today, yesterday, else its date. */
function dayLabel(ms: number, now: number): string {
	const days = Math.round((dayStart(now) - dayStart(ms)) / 86_400_000);
	if (days === 0) return "Today";
	if (days === 1) return "Yesterday";
	const d = new Date(ms);
	return d.toLocaleDateString([], { weekday: "short", day: "numeric", month: "short", ...(d.getFullYear() === new Date(now).getFullYear() ? {} : { year: "numeric" }) });
}

/** The documents of one kind in the chosen order. By time they come in days, each with its label; by name or size, one list with no label. */
export function artifactDays(list: Kept[], { kind, sort }: { kind: ArtifactKind; sort: ArtifactSort }, now: number): { label: string; items: Kept[] }[] {
	const kept = list.filter((k) => kind === "all" || k.artifact.format === kind);
	if (!kept.length) return [];
	if (sort === "name" || sort === "size") {
		const by = sort === "name" ? (a: Kept, b: Kept) => a.artifact.title.localeCompare(b.artifact.title, undefined, { sensitivity: "base" }) : (a: Kept, b: Kept) => b.artifact.size - a.artifact.size;
		return [{ label: "", items: [...kept].sort(by) }];
	}
	const dir = sort === "newest" ? -1 : 1;
	const ordered = [...kept].sort((a, b) => dir * (a.artifact.created_ms - b.artifact.created_ms));
	const days: { label: string; items: Kept[] }[] = [];
	for (const k of ordered) {
		const label = dayLabel(k.artifact.created_ms, now);
		if (days.at(-1)?.label === label) days.at(-1)!.items.push(k);
		else days.push({ label, items: [k] });
	}
	return days;
}
