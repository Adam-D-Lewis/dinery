// The one copy of the actions agents asked their owner to approve (`dine
// mail send`) the app keeps: each online machine lists its sandboxes' own,
// read every 3 s while one waits for an answer or is being done.

import { useEffect, useState } from "preact/hooks";
import type { Dine } from "./dine";
import { inPlainWords } from "./machine-error.ts";
import { hasPending, mergedApprovals, type KeptApproval } from "./approvals-view.ts";
import type { Approval, MachineInfo } from "./types";
import type { Run } from "./schedules-view.ts";
import { pollRuns } from "./poll.ts";

export interface ApprovalData {
	list: KeptApproval[];
	error: string | null;
	loaded: boolean;
}

const EMPTY: ApprovalData = { list: [], error: null, loaded: false };
/** pollRuns reads fast while one of these is going. */
const GOING = [{ status: "running" } as Run];

export class ApprovalStore {
	data = EMPTY;
	private listeners = new Set<() => void>();
	private stop: (() => void) | undefined;
	private online = "";
	private dine: Dine;
	constructor(dine: Dine) {
		this.dine = dine;
	}

	subscribe(f: () => void): () => void {
		this.listeners.add(f);
		if (this.listeners.size === 1) {
			const poll = pollRuns(
				() => this.reload(),
				() => (hasPending(this.data.list) ? GOING : []),
			);
			const unwatch = this.dine.subscribe(() => {
				if (this.onlineIds() !== this.online) void this.reload();
			});
			this.stop = () => (poll(), unwatch());
		}
		return () => {
			this.listeners.delete(f);
			if (this.listeners.size === 0) this.stop?.();
		};
	}

	private onlineIds(): string {
		return [...this.dine.states.values()]
			.filter((s) => s.link === "online")
			.map((s) => s.machine.id)
			.sort()
			.join(" ");
	}

	async reload() {
		this.online = this.onlineIds();
		const machines = [...this.dine.states.values()].filter((s) => s.link === "online");
		if (!machines.length) return;
		const errors: string[] = [];
		const answers = await Promise.all(
			machines.map(async (s): Promise<[string, Approval[]]> => {
				try {
					const r = await this.dine.request(s.machine, { op: "approval_list" });
					if (r.result === "approvals") return [s.machine.id, r.approvals];
					// An older dined has no approvals: nothing to list there.
					if (r.result === "error" && !/unknown variant/.test(r.message)) errors.push(inPlainWords(r.message, s.machine.name));
				} catch (e) {
					errors.push(inPlainWords(e instanceof Error ? e.message : String(e), s.machine.name));
				}
				return [s.machine.id, []];
			}),
		);
		this.data = { list: mergedApprovals(answers), error: errors[0] ?? null, loaded: true };
		this.listeners.forEach((f) => f());
	}

	private machine(id: string): MachineInfo {
		const m = this.dine.states.get(id);
		if (!m || m.link !== "online") throw new Error("The machine that keeps this request is not online.");
		return m.machine;
	}

	/** The owner's answer; throws in plain words. */
	async decide(k: KeptApproval, approve: boolean) {
		const m = this.machine(k.machine);
		const r = await this.dine.request(m, { op: "approval_decide", id: k.approval.id, approve });
		if (r.result === "error") throw new Error(inPlainWords(r.message, m.name));
		await this.reload();
		return r;
	}
}

const stores = new WeakMap<Dine, ApprovalStore>();
export function approvalStoreOf(dine: Dine): ApprovalStore {
	let s = stores.get(dine);
	if (!s) stores.set(dine, (s = new ApprovalStore(dine)));
	return s;
}

export function useApprovals(dine: Dine): { data: ApprovalData; store: ApprovalStore } {
	const store = approvalStoreOf(dine);
	const [, tick] = useState(0);
	useEffect(() => store.subscribe(() => tick((n) => n + 1)), [store]);
	return { data: store.data, store };
}
