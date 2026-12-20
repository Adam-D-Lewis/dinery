// Edit on any credential or connected account row: a pencil beside its
// title (on hover, always on touch) opens its own name and tags inline, with
// a field to paste a replacement token (never filled, never shown back) or,
// for an account that signs in, Sign in again. The page gives the save and
// the fleet's tags through CredEditProvider, so every kind of row gets the
// same control.

import type { ComponentChildren } from "preact";
import { createContext } from "preact";
import { useContext, useRef, useState } from "preact/hooks";
import { addTag, editRequests, replaceLabel, shownName, suggestions } from "./cred-edit-logic";
import { allTags } from "./cred-tags";
import type { Dine } from "./dine";
import { TagBadges } from "./tag-badges";
import type { CredInfo, MachineInfo } from "./types";
import { Button, Icon, toast } from "./ui";

interface Edit {
	tags: string[];
	save: (c: CredInfo, label: string, tags: string[], value: string) => Promise<boolean>;
}

/** An account's own sign-in, run again from its row; `why` says why it cannot run from here. */
export interface SignIn {
	run: () => void;
	why?: string;
}

const EditContext = createContext<Edit | null>(null);

/** Gives the rows under it Edit, saving on `machine` and calling `reload` after. */
export function CredEditProvider({ dine, machine, creds, reload, children }: { dine: Dine; machine: MachineInfo; creds: CredInfo[]; reload: () => Promise<unknown>; children: ComponentChildren }) {
	const save = async (c: CredInfo, label: string, tags: string[], value: string) => {
		const reqs = editRequests(c, label, tags, value);
		let replaced = false;
		try {
			for (const req of reqs) {
				const r = await dine.request(machine, req);
				if (r.result === "error") throw new Error(r.message);
				replaced ||= req.op === "cred_set_value";
			}
			// The machine asked whose the new value is before answering: the reload shows it.
			if (reqs.length) toast(replaced ? `Replaced the value of ${shownName(c, c.name).title}` : "Saved");
			await reload();
			return true;
		} catch (e) {
			const m = e instanceof Error ? e.message : String(e);
			toast(m.includes("unknown variant") ? `${machine.name} runs an older dine that cannot do this; update dine there.` : m, "bad");
			if (replaced) await reload();
			return false;
		}
	};
	return <EditContext.Provider value={{ tags: allTags(creds), save }}>{children}</EditContext.Provider>;
}

/**
 * A row's title and secondary line with its own name, its tags, the pencil
 * for its actions, and the editor while open (the row's `editor`). `fallback`
 * is what the row calls it otherwise.
 */
export function useCredEdit(c: CredInfo, fallback: string, signIn?: SignIn): { title: string; sub: string | null; tags: ComponentChildren; pencil: ComponentChildren; editor: ComponentChildren } {
	const edit = useContext(EditContext);
	const [open, setOpen] = useState(false);
	const named = shownName(c, fallback);
	const pencil =
		edit && !open ? (
			<button type="button" class="icon-btn cred-edit-btn" aria-label={`Edit ${named.title}`} title={replaceLabel(c) ? "Edit name, tags and value" : "Edit name and tags"} onClick={() => setOpen(true)}>
				<Icon.pencil size={15} />
			</button>
		) : null;
	const editor = edit && open ? <CredEditor c={c} fallback={fallback} edit={edit} signIn={signIn} onClose={() => setOpen(false)} /> : null;
	return { title: named.title, sub: named.sub, tags: <TagBadges tags={c.tags} />, pencil, editor };
}

/** The open editor of one row. Exported for its tests. */
export function CredEditor({ c, fallback, edit, signIn, onClose }: { c: CredInfo; fallback: string; edit: Edit; signIn?: SignIn; onClose: () => void }) {
	const [name, setName] = useState(c.label ?? "");
	// Only ever what is typed here: the stored value never reaches the app.
	const [value, setValue] = useState("");
	const replace = replaceLabel(c);
	const [tags, setTags] = useState<string[]>(c.tags ?? []);
	const [typed, setTyped] = useState("");
	const [error, setError] = useState<string | null>(null);
	const [busy, setBusy] = useState(false);
	const tagInput = useRef<HTMLInputElement>(null);
	const offer = suggestions(typed, tags, edit.tags);
	const add = (t: string) => {
		const r = addTag(tags, t);
		if (r.error) return setError(r.error);
		setTags(r.tags!);
		setTyped("");
		setError(null);
		tagInput.current?.focus();
	};
	const save = async () => {
		// A tag typed but not added yet counts.
		let all = tags;
		if (typed.trim()) {
			const r = addTag(tags, typed);
			if (r.error) return setError(r.error);
			all = r.tags!;
		}
		setBusy(true);
		const ok = await edit.save(c, name, all, value);
		setBusy(false);
		if (ok) {
			setValue("");
			onClose();
		}
	};
	const id = c.id || c.name;
	return (
		<div class="cred-edit" role="group" aria-label={`Edit ${fallback}`} onKeyDown={(e) => e.key === "Escape" && onClose()}>
			<label class="cred-edit-field">
				<span class="cred-edit-label">Name</span>
				<input class="input" value={name} placeholder={fallback} maxLength={80} autoFocus onInput={(e) => setName(e.currentTarget.value)} onKeyDown={(e) => e.key === "Enter" && void save()} />
			</label>
			<div class="cred-edit-field">
				<label class="cred-edit-label" for={`tags-${id}`}>
					Tags
				</label>
				<div class="cred-edit-tags input">
					{tags.map((t) => (
						<span class="cred-edit-chip" key={t}>
							<TagBadges tags={[t]} />
							<button type="button" class="cred-edit-chip-x" aria-label={`Remove tag ${t}`} onClick={() => setTags(tags.filter((x) => x !== t))}>
								<Icon.close size={12} />
							</button>
						</span>
					))}
					<input
						id={`tags-${id}`}
						ref={tagInput}
						class="cred-edit-tag-input"
						value={typed}
						placeholder={tags.length ? "" : "work, personal"}
						autoCapitalize="off"
						spellcheck={false}
						onInput={(e) => {
							const v = e.currentTarget.value;
							if (/[,\s]$/.test(v)) add(v.slice(0, -1));
							else setTyped(v);
						}}
						onKeyDown={(e) => {
							if (e.key === "Enter") {
								e.preventDefault();
								if (typed.trim()) add(typed);
								else void save();
							} else if (e.key === "Backspace" && !typed && tags.length) setTags(tags.slice(0, -1));
						}}
					/>
				</div>
				{offer.length > 0 && (
					<div class="cred-edit-offer" aria-label="Existing tags">
						{offer.map((t) => (
							<button type="button" class="cred-edit-offer-btn" key={t} onClick={() => add(t)}>
								<TagBadges tags={[t]} />
							</button>
						))}
					</div>
				)}
			</div>
			{replace && (
				<label class="cred-edit-field">
					<span class="cred-edit-label">{replace}</span>
					<input
						class="input mono"
						type="password"
						name={`replace-${id}`}
						autoComplete="new-password"
						autoCapitalize="off"
						autoCorrect="off"
						spellcheck={false}
						value={value}
						placeholder="Paste the new value"
						aria-describedby={`replace-${id}-hint`}
						onInput={(e) => setValue(e.currentTarget.value)}
						onKeyDown={(e) => e.key === "Enter" && void save()}
					/>
					<span class="cred-edit-hint" id={`replace-${id}-hint`}>
						Leave empty to keep the current one. Sandboxes holding it keep it and switch to the new value without a restart.
					</span>
				</label>
			)}
			{signIn && (
				<div class="cred-edit-field">
					<span class="cred-edit-label">Sign-in</span>
					<div class="cred-edit-signin">
						<Button type="button" class="btn-quiet" icon={Icon.refresh} why={signIn.why} disabled={busy} onClick={signIn.run}>
							Sign in again
						</Button>
						{signIn.why && <span class="cred-edit-hint">{signIn.why}</span>}
					</div>
				</div>
			)}
			{error && (
				<p class="error-text" role="alert">
					{error}
				</p>
			)}
			<div class="cred-edit-actions">
				<Button type="button" class="btn-quiet" disabled={busy} onClick={onClose}>
					Cancel
				</Button>
				<Button type="button" class="btn-primary" busy={busy} disabled={busy} onClick={() => void save()}>
					Save
				</Button>
			</div>
		</div>
	);
}
