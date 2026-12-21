// The agent screen's stop, start and delete items, below the rest of its
// More menu. Stopping the agent and deleting the sandbox ask twice; the
// armed Delete says how much unpushed work it would lose.

import type { ComponentChildren, JSX } from "preact";
import { useState } from "preact/hooks";
import type { Dine } from "./dine";
import { ConfirmButton, useArmed } from "./confirm";
import { choices, deleteAgent, deleteWarning, pauseOffer, outOfMemory, paletteActions, unpushed, type Choice, type Op } from "./lifecycle";
import { plural } from "./changes-view";
import { inPlainWords } from "./machine-error";
import { rows, subtitle, title, type Row } from "./model";
import type { ProjectChanges } from "./types";
import { isShell, shellRequest, shellUnavailable } from "./shells";
import { Button, Icon, toast } from "./ui";

const ICON: Record<Op, typeof Icon.stop> = { stop_agent: Icon.stop, stop: Icon.power, pause: Icon.pause, start: Icon.play, remove: Icon.trash, remove_agent: Icon.trash };
const DONE: Record<Op, string> = { stop_agent: "Stopped the agent", stop: "Stopped the sandbox", pause: "Paused the sandbox", start: "Starting", remove: "Deleted", remove_agent: "Deleted the agent" };
const FAILED: Record<Op, string> = { stop_agent: "The agent did not stop", stop: "The sandbox did not stop", pause: "The sandbox did not pause", start: "The sandbox did not start", remove: "The sandbox was not deleted", remove_agent: "The agent was not deleted" };

/** Sandboxes not deleted because their transcript could not be stored: their More menu then offers to delete them
 * without it (docs/design/transcripts.md). */
const unkept = new Set<string>();
const unkeptKey = (row: Row) => `${row.machine.id}:${row.workspace.id}`;

/** Whether a machine refused a delete only because the sandbox's transcript could not be stored. */
export const transcriptRefused = (error: string) => /transcript could not be stored/.test(error);

/** Runs an action and says how it went; a deleted sandbox sends the user back to the list. */
export async function act(dine: Dine, row: Row, op: Op, onDeleted: () => void) {
	const r = await dine.act(row, op);
	const shell = isShell(row.agent.harness);
	const closing = op === "stop_agent" && shell;
	if (!r.ok && op === "remove" && transcriptRefused(r.error)) {
		unkept.add(unkeptKey(row));
		return toast("The sandbox was not deleted: its transcript could not be stored. Its menu now offers Delete without transcript.", "bad");
	}
	if (!r.ok) return toast(`${closing ? "The shell did not close" : FAILED[op]}. ${inPlainWords(r.error, row.machine.name)}`, "bad");
	if (op === "remove" || op === "remove_agent") onDeleted();
	toast(op === "remove" ? `Deleted ${title(row)}` : closing ? "Closed the shell" : op === "remove_agent" && shell ? "Deleted the shell" : DONE[op]);
}

/** Starts a login bash in the row's running sandbox and opens its terminal. */
export async function openShell(dine: Dine, row: Row, onOpen: (agent: string) => void) {
	try {
		const r = await dine.request(row.machine, shellRequest(row.workspace.id));
		if (r.result === "created") return onOpen(r.agent);
		toast(`The shell did not open. ${r.result === "error" ? inPlainWords(r.message, row.machine.name) : `${row.machine.name} answered in a way this version of the app does not know. Reload the app and try again.`}`, "bad");
	} catch (e) {
		toast(`The shell did not open. ${inPlainWords(e instanceof Error ? e.message : String(e), row.machine.name)}`, "bad");
	}
}

/** Why a shell cannot open in the row's sandbox now, or null. */
export const shellBlocker = (dine: Dine, row: Row) => shellUnavailable(row.workspace.state, dine.states.get(row.machine.id)?.link ?? "offline", row.machine.name);

const choicesOf = (dine: Dine, row: Row) => choices(row, dine.states.get(row.machine.id)?.link ?? "offline");

/** Open shell, for the More menu's Work group. */
export function ShellItem({ dine, row, onOpen }: { dine: Dine; row: Row; onOpen: (agent: string) => void }) {
	const blocked = shellBlocker(dine, row);
	return (
		<button role="menuitem" class="lc-item" disabled={blocked !== null} title={blocked ?? "A login bash in this sandbox, in a new terminal"} onClick={() => void openShell(dine, row, onOpen)}>
			<Icon.terminal size={16} />
			<span>Open shell</span>
		</button>
	);
}

/** Stop, pause, start and delete, for the More menu's last group. */
export function LifecycleItems({ dine, row, onDeleted }: { dine: Dine; row: Row; onDeleted: () => void }) {
	return (
		<>
			{choicesOf(dine, row).map((c) => (
				<Item key={c.op} c={c} dine={dine} row={row} onDeleted={onDeleted} />
			))}
			{unkept.has(unkeptKey(row)) && <ForceDelete dine={dine} row={row} onDeleted={onDeleted} />}
		</>
	);
}

/** Deletes the sandbox although its last transcript capture failed: what earlier captures kept stays. */
function ForceDelete({ dine, row, onDeleted }: { dine: Dine; row: Row; onDeleted: () => void }) {
	const [armed, setArmed] = useArmed(9000);
	const go = async () => {
		const r = await dine.request(row.machine, { op: "remove", workspace: row.workspace.id, force: true }).catch((e: unknown) => ({ result: "error" as const, message: e instanceof Error ? e.message : String(e) }));
		if (r.result === "error") return toast(`${FAILED.remove}. ${inPlainWords(r.message, row.machine.name)}`, "bad");
		unkept.delete(unkeptKey(row));
		onDeleted();
		toast(`Deleted ${title(row)} without a last transcript`);
	};
	return (
		<button
			role="menuitem"
			class={`lc-item lc-danger${armed ? " armed lossy" : ""}`}
			onBlur={() => setArmed(false)}
			onClick={(e) => {
				if (!armed) {
					e.stopPropagation();
					return setArmed(true);
				}
				setArmed(false);
				void go();
			}}
		>
			<Icon.trash size={16} />
			<span>
				{armed ? "Delete without transcript?" : "Delete without transcript"}
				{armed && <small>What earlier captures kept stays; what the agent did since is lost.</small>}
			</span>
		</button>
	);
}

/** Start on a stopped or failed sandbox's plate, disabled with the menu's reason when it cannot run.
 * A machine short of memory says so, with the offer to pause its idle sandboxes. */
export function StartButton({ dine, row, primary, children }: { dine: Dine; row: Row; primary?: boolean; children: ComponentChildren }) {
	const [refused, setRefused] = useState<string | null>(null);
	const c = choicesOf(dine, row).find((x) => x.op === "start");
	if (!c) return null;
	const start = async () => {
		setRefused(null);
		const r = await dine.act(row, "start");
		if (r.ok) return toast(DONE.start);
		if (outOfMemory(r.error)) return setRefused(r.error);
		toast(`${FAILED.start}. ${inPlainWords(r.error, row.machine.name)}`, "bad");
	};
	return (
		<>
			<Button class={primary ? "btn-primary" : undefined} disabled={c.disabled !== null} aria-busy={c.busy || undefined} onClick={() => void start()} busy={c.busy} icon={Icon.play}>
				{children}
			</Button>
			{c.disabled && !c.busy && <p class="hint boot-hint">{c.disabled}</p>}
			{refused && <FreeMemory dine={dine} machine={row.machine.id} error={refused} what="The sandbox did not start" />}
		</>
	);
}

/** A machine's refusal for want of memory, in its own words (it names what holds the memory), and when
 * idle sandboxes there could pause, the button that pauses them all; then the owner tries again. */
export function FreeMemory({ dine, machine, error, what }: { dine: Dine; machine: string; error: string; what: string }) {
	const [done, setDone] = useState<string | null>(null);
	const [busy, setBusy] = useState(false);
	const m = dine.states.get(machine);
	const offer = m ? pauseOffer(error, m.workspaces) : null;
	const pauseAll = async () => {
		if (!m || !offer) return;
		setBusy(true);
		const all = rows(dine).filter((r) => r.machine.id === machine);
		const targets = offer.workspaces.map((id) => all.find((r) => r.workspace.id === id)).filter((r): r is Row => !!r);
		const results = await Promise.all(targets.map((r) => dine.act(r, "pause")));
		setBusy(false);
		const failed = results.filter((r) => !r.ok).length;
		setDone(failed ? `Paused ${targets.length - failed} of ${targets.length}. Try again, or pause or stop another sandbox.` : `Paused ${plural(targets.length, "sandbox", "sandboxes")}. Try again now.`);
	};
	return (
		<div class="start-error free-memory" role="alert">
			<Icon.alert size={18} />
			<span>
				<span>
					<strong>{what}: {m?.machine.name ?? "the machine"} has no memory left for it.</strong> {inPlainWords(error, m?.machine.name ?? "")}
				</span>
				{done ? (
					<span class="free-memory-done">{done}</span>
				) : (
					offer && (
						<Button class="free-memory-btn" onClick={() => void pauseAll()} busy={busy} disabled={busy} icon={Icon.pause}>
							{offer.label}
						</Button>
					)
				)}
			</span>
		</div>
	);
}

/** A stop or delete for the jump palette: the first pick arms it (and a delete
 * checks for unpushed work), the second runs it. */
export interface PaletteAction {
	key: string;
	label: string;
	sub: string;
	icon: JSX.Element;
	armed: boolean;
	/** True when the pick only armed it. */
	arm: () => boolean;
	run: () => void;
}

/** `disarm` puts every action back to its first press, as when the palette opens or the query changes. */
export function usePaletteActions(dine: Dine, list: Row[]): { actions: PaletteAction[]; disarm: () => void } {
	const [armed, setArmed] = useState<string | null>(null);
	const [check, setCheck] = useState<Check>("checking");
	const actions = paletteActions(list, (m) => dine.states.get(m)?.link ?? "offline").map((c) => {
		const key = `${c.op}:${c.row.machine.id}/${c.op === "stop_agent" ? c.row.agent.id : c.row.workspace.id}`;
		const on = armed === key;
		const I = ICON[c.op];
		const label = c.op === "stop_agent" ? (isShell(c.row.agent.harness) ? `Close shell in ${title(c.row)}` : `Stop ${subtitle(c.row)}`) : `Delete ${title(c.row)}`;
		return {
			key,
			label: on ? (c.ask ?? label) : label,
			sub: on && c.op === "remove" ? deleteWarning(check) : on ? label : c.detail,
			icon: <I size={16} />,
			armed: on,
			arm: () => {
				if (on) return false;
				setArmed(key);
				if (c.op === "remove") {
					setCheck("checking");
					void checkLoss(dine, c.row).then(setCheck);
				}
				return true;
			},
			run: () => {
				setArmed(null);
				void act(dine, c.row, c.op, () => {});
			},
		};
	});
	return { actions, disarm: () => setArmed(null) };
}

export type Check = "checking" | { projects: ProjectChanges[] } | { error: string };

/** Whether a delete would lose work, or could not tell: colours its warning. */
export const losesWork = (c: Check) => c !== "checking" && ("error" in c || unpushed(c.projects).commits + unpushed(c.projects).files > 0);

/** Asks the row's sandbox what a delete would lose; never rejects. */
export function checkLoss(dine: Dine, row: Row): Promise<Exclude<Check, "checking">> {
	return dine
		.request(row.machine, { op: "changes", workspace: row.workspace.id })
		.then((r) => (r.result === "changes" ? { projects: r.projects } : { error: r.result === "error" ? r.message : `unexpected reply ${r.result}` }))
		.catch((e) => ({ error: e instanceof Error ? e.message : String(e) }));
}

function Item({ c, dine, row, onDeleted }: { c: Choice; dine: Dine; row: Row; onDeleted: () => void }) {
	// A delete stays armed longer: its warning needs reading.
	const [armed, setArmed] = useArmed(c.op === "remove" ? 9000 : 4000);
	const [check, setCheck] = useState<Check>("checking");
	const I = ICON[c.op];
	const arm = () => {
		setArmed(true);
		if (c.op !== "remove") return;
		setCheck("checking");
		void checkLoss(dine, row).then(setCheck);
	};
	// Work that would be lost, or could not be checked, colours the warning.
	const lossy = c.op === "remove" && losesWork(check);
	return (
		<button
			role="menuitem"
			class={`lc-item${c.confirm ? " lc-danger" : ""}${armed ? " armed" : ""}${armed && lossy ? " lossy" : ""}`}
			disabled={c.disabled !== null}
			title={c.disabled ?? c.detail}
			aria-busy={c.busy || undefined}
			onBlur={() => setArmed(false)}
			onClick={(e) => {
				if (c.confirm && !armed) {
					// The menu stays open for the second press.
					e.stopPropagation();
					return arm();
				}
				setArmed(false);
				void act(dine, row, c.op, onDeleted);
			}}
		>
			{c.busy ? <span class="lc-spin"><span class="spinner" aria-hidden="true" /></span> : <I size={16} />}
			<span>
				{armed ? c.ask : c.label}
				{/* One line at rest (the detail is its tooltip); armed or waiting, it says what happens. */}
				{(armed || c.busy) && <small>{armed ? (c.op === "remove" ? deleteWarning(check) : c.detail) : `Waiting for ${row.machine.name} to answer.`}</small>}
			</span>
		</button>
	);
}

/** Called as a row's delete starts, with the op it sends; returns what to do once it went through. */
export type Leaving = (row: Row, op: "remove" | "remove_agent") => () => void;

/** The trash on an agent row: deletes the agent, or its sandbox too when no other agent is left; asks once more. */
export function DeleteAgentButton({ dine, row, class: cls, leaving }: { dine: Dine; row: Row; class?: string; leaving: Leaving }) {
	const d = deleteAgent(row, dine.states.get(row.machine.id)?.link ?? "offline");
	return <ConfirmButton class={`btn-quiet ${cls ?? ""}`} disabled={d.disabled !== null} title={d.disabled ?? d.label} label={`Delete ${subtitle(row)}${d.op === "remove" ? " and its sandbox" : ""}`} confirm={d.ask} onConfirm={() => void act(dine, row, d.op, leaving(row, d.op))} icon={Icon.trash} />;
}

