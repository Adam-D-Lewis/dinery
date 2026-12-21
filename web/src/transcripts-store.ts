// The one copy of the transcripts the app keeps: the control plane lists them (any machine passes the request on), and
// the list is kept fresh while something shows it.

import { useEffect, useState } from "preact/hooks";
import type { Dine } from "./dine";
import { inPlainWords } from "./machine-error.ts";
import { pollRuns } from "./poll.ts";
import { readLog } from "./transcripts-view.ts";
import type { Transcript } from "./types";

export interface TranscriptData {
	list: Transcript[];
	error: string | null;
	loaded: boolean;
}

const EMPTY: TranscriptData = { list: [], error: null, loaded: false };

export class TranscriptStore {
	data = EMPTY;
	private listeners = new Set<() => void>();
	private stop: (() => void) | undefined;
	private dine: Dine;
	constructor(dine: Dine) {
		this.dine = dine;
	}

	subscribe(f: () => void): () => void {
		this.listeners.add(f);
		if (this.listeners.size === 1) {
			const poll = pollRuns(() => this.reload(), () => []);
			let online = false;
			// The control plane coming online fills the list.
			const unwatch = this.dine.subscribe(() => {
				const now = this.dine.fleetMachine()?.link === "online";
				if (now && !online) void this.reload();
				online = now;
			});
			this.stop = () => (poll(), unwatch());
		}
		return () => {
			this.listeners.delete(f);
			if (this.listeners.size === 0) this.stop?.();
		};
	}

	private machine() {
		const m = this.dine.fleetMachine();
		return m?.link === "online" ? m : [...this.dine.states.values()].find((s) => s.link === "online");
	}

	async reload() {
		const m = this.machine();
		if (!m) return;
		try {
			// Page after page: each reply fits a frame.
			const list: Transcript[] = [];
			let before: [number, string] | undefined;
			for (;;) {
				const r = await this.dine.request(m.machine, before ? { op: "transcript_list", before } : { op: "transcript_list" });
				if (r.result === "error") {
					this.data = { ...this.data, error: inPlainWords(r.message, m.machine.name), loaded: true };
					break;
				}
				if (r.result !== "transcripts") break;
				list.push(...r.transcripts);
				const last = r.transcripts.at(-1);
				if (!r.more || !last) {
					this.data = { list, error: null, loaded: true };
					break;
				}
				before = [last.updated_ms, last.meta.workspace];
			}
		} catch (e) {
			this.data = { ...this.data, error: inPlainWords(e instanceof Error ? e.message : String(e), m.machine.name), loaded: true };
		}
		this.listeners.forEach((f) => f());
	}

	/** Log `name` of a transcript, whole. Throws in plain words. */
	async read(workspace: string, name: string): Promise<Uint8Array> {
		const m = this.machine();
		if (!m) throw new Error("No machine is online.");
		try {
			return await readLog((req) => this.dine.request(m.machine, req), workspace, name);
		} catch (e) {
			throw new Error(inPlainWords(e instanceof Error ? e.message : String(e), m.machine.name));
		}
	}

	/** Deletes a transcript for good. Throws in plain words. */
	async remove(workspace: string) {
		const m = this.machine();
		if (!m) throw new Error("No machine is online.");
		const r = await this.dine.request(m.machine, { op: "transcript_delete", workspace });
		if (r.result === "error") throw new Error(inPlainWords(r.message, m.machine.name));
		await this.reload();
	}
}

const stores = new WeakMap<Dine, TranscriptStore>();
export function transcriptStoreOf(dine: Dine): TranscriptStore {
	let s = stores.get(dine);
	if (!s) stores.set(dine, (s = new TranscriptStore(dine)));
	return s;
}

export function useTranscripts(dine: Dine): { data: TranscriptData; store: TranscriptStore } {
	const store = transcriptStoreOf(dine);
	const [, tick] = useState(0);
	useEffect(() => store.subscribe(() => tick((n) => n + 1)), [store]);
	return { data: store.data, store };
}
