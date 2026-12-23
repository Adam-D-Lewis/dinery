// Names of the owner's own: an agent's, listed in place of the first line of
// its first message, and a group's on the Agents page, in place of its
// sandboxes' repositories or folder. A blank name clears it, and the default
// shows again. Renaming starts nothing: a stopped or paused sandbox stays so.

import type { ComponentChildren } from "preact";
import { useState } from "preact/hooks";
import type { Dine } from "./dine";
import { Dialog } from "./dialog";
import { inPlainWords } from "./machine-error";
import { askLine, type Row } from "./model";
import { groupSandboxes, MAX_NAME, nameOrClear } from "./rename-view";
import { Button, Icon, toast } from "./ui";

const said = (e: unknown) => (e instanceof Error ? e.message : String(e));

/** Rename in an agent's menus: a name of its owner's, or blank for its first message again. */
export function RenameAgentDialog({ dine, row, onClose }: { dine: Dine; row: Row; onClose: () => void }) {
	const save = async (name: string | null) => {
		try {
			const r = await dine.request(row.machine, { op: "rename_agent", agent: row.agent.id, name });
			return r.result === "error" ? `The agent was not renamed. ${inPlainWords(r.message, row.machine.name)}` : null;
		} catch (e) {
			return `The agent was not renamed. ${inPlainWords(said(e), row.machine.name)}`;
		}
	};
	return (
		<NameDialog id="rename-agent" title="Rename agent" initial={row.agent.name} onSave={save} onClose={onClose}>
			A name of your own for this agent, shown in the list, in notifications and in transcripts in place of “{askLine(row)}”. Leave it blank to show that again.
		</NameDialog>
	);
}

/** Rename on a group's heading: a name for every sandbox in it, or blank for their repositories or folder again. */
export function RenameGroupDialog({ dine, rows, current, onClose }: { dine: Dine; rows: Row[]; current: string; onClose: () => void }) {
	const named = rows.find((r) => r.workspace.group)?.workspace.group;
	const save = async (name: string | null) => {
		const failed: string[] = [];
		for (const r of groupSandboxes(rows)) {
			try {
				const a = await dine.request(r.machine, { op: "rename_group", workspace: r.workspace.id, name });
				if (a.result === "error") failed.push(inPlainWords(a.message, r.machine.name));
			} catch (e) {
				failed.push(inPlainWords(said(e), r.machine.name));
			}
		}
		return failed.length ? `Not every sandbox in the group was renamed. ${failed[0]}` : null;
	};
	return (
		<NameDialog id="rename-group" title="Rename group" initial={named} onSave={save} onClose={onClose}>
			{named ? "A name of your own for this group, shown in place of its repositories or folders. Leave it blank to show them again." : `A name of your own for this group, shown in place of ${current}. Leave it blank to show it again.`}
		</NameDialog>
	);
}

/** One Name field, Cancel and Save. `onSave` gets the name (null: clear it) and answers why it failed, or null. */
function NameDialog({ id, title, initial, onSave, onClose, children }: { id: string; title: string; initial?: string; onSave: (name: string | null) => Promise<string | null>; onClose: () => void; children: ComponentChildren }) {
	const [value, setValue] = useState(initial ?? "");
	const [busy, setBusy] = useState(false);
	const [error, setError] = useState<string | null>(null);
	const save = async () => {
		const name = nameOrClear(value);
		setBusy(true);
		setError(null);
		const failed = await onSave(name);
		setBusy(false);
		if (failed) return setError(failed);
		toast(name ? `Renamed to ${name}` : "Name cleared");
		onClose();
	};
	return (
		<Dialog titleId={`${id}-title`} leadId={`${id}-lead`} onClose={onClose}>
			<h2 id={`${id}-title`}>{title}</h2>
			<p id={`${id}-lead`} class="lead">
				{children}
			</p>
			<form
				class="name-dialog-form"
				onSubmit={(e) => {
					e.preventDefault();
					if (!busy) void save();
				}}
			>
				<div class="field">
					<label for={`${id}-name`}>Name</label>
					<input id={`${id}-name`} class="input dialog-initial" autoComplete="off" maxLength={MAX_NAME} value={value} onInput={(e) => setValue(e.currentTarget.value)} />
				</div>
				{error && (
					<p class="error-text" role="alert">
						{error}
					</p>
				)}
				<div class="bulk-dialog-foot">
					{/* Not a submit button: Enter in the field saves. */}
					<Button type="button" class="btn-quiet" onClick={onClose} icon={Icon.close}>
						Cancel
					</Button>
					<Button type="submit" class="btn-primary" icon={Icon.save} busy={busy}>
						Save
					</Button>
				</div>
			</form>
		</Dialog>
	);
}
