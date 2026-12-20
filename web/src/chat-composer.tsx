// The chat's text box (docs/design/orchestrator.md, the chat), built to "the life of a composer"
// (composer.pablostanley.com): one line that grows upward to five, then scrolls; one button that is the microphone
// while the box is empty, Send once something is in it and Stop while the orchestrator works; Enter sends and
// Shift+Enter makes a new line (a phone's Enter makes a new line); + and "/" open the same actions, "@" names an agent;
// files go in as chips inside the box, a pasted wall of text becomes one, and a file dropped anywhere on the page
// joins them; the empty box suggests a question that Tab takes. The logic is in chat-compose.ts.

import type { ComponentChildren, JSX, RefObject } from "preact";
import { createPortal } from "preact/compat";
import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import { Paperclip, X } from "lucide-preact";
import type { Dine } from "./dine";
import { Dictate } from "./dictate-field";
import { DropZone, pickFiles, useFileDrop } from "./attach";
import { filesOf, sizeText, uploadFiles, type Outgoing } from "./files";
import { OptionRow, type Option } from "./combobox";
import { filterOptions, moveTo } from "./combobox-view";
import { outgoing } from "./chat-model";
import { applyPick, enterAction, isWall, primaryButton, tokenAt, withFiles } from "./chat-compose";
import { useOnRouteChange } from "./route-change";
import { Icon, Kbd, useMedia } from "./ui";
import type { MachineInfo } from "./types";

/** Something + and "/" offer. */
export interface ComposerAction {
	id: string;
	label: string;
	detail: string;
	icon: (p: { size?: number }) => JSX.Element;
	run: () => void;
	disabled?: boolean;
}

/** A file on its way into the orchestrator's sandbox, or there. */
interface Chip {
	key: number;
	name: string;
	size: number;
	done: number;
	/** Where it is in the sandbox, once placed. */
	path: string | null;
	error: string | null;
}

const DRAFT = "dine.chat.draft";
let chips = 0;

function loadDraft(): string {
	try {
		return localStorage.getItem(DRAFT) ?? "";
	} catch {
		return "";
	}
}

function keepDraft(v: string) {
	try {
		if (v) localStorage.setItem(DRAFT, v);
		else localStorage.removeItem(DRAFT);
	} catch {}
}

/** Pasted text as a file, so a wall of it does not fill the box. */
function textFile(name: string, text: string): Outgoing {
	const bytes = new TextEncoder().encode(text);
	return { name, size: bytes.length, bytes: async () => bytes };
}

const errorOf = (e: unknown) => (e instanceof Error ? e.message : String(e));

export function ChatComposer({
	dine,
	cp,
	workspace,
	agents,
	actions,
	working,
	suggestion,
	dropOn,
	onSend,
	onStop,
	attachRef,
}: {
	dine: Dine;
	cp: MachineInfo;
	/** The orchestrator's sandbox, where attached files go. */
	workspace: string;
	/** What "@" offers: the owner's agents, by id. */
	agents: Option[];
	actions: ComposerAction[];
	/** The orchestrator is mid-turn: the empty box's button stops it. */
	working: boolean;
	suggestion: string;
	/** Files dropped anywhere on it join the message. */
	dropOn: RefObject<HTMLElement>;
	onSend: (text: string) => void;
	onStop: () => void;
	/** Set to the function that adds files, for the actions to call. */
	attachRef: { current: (() => void) | null };
}) {
	const [draft, setDraftState] = useState(loadDraft);
	const setDraft = (v: string) => {
		setDraftState(v);
		keepDraft(v);
	};
	const [files, setFiles] = useState<Chip[]>([]);
	const box = useRef<HTMLTextAreaElement>(null);
	const [caret, setCaret] = useState(0);
	// A menu closed with Escape stays closed for that token.
	const [closed, setClosed] = useState<string | null>(null);
	const [active, setActive] = useState(0);
	const [plus, setPlus] = useState(false);
	const [recording, setRecording] = useState(false);
	const [tall, setTall] = useState(false);
	const touch = useMedia("(pointer: coarse)");
	const wrap = useRef<HTMLDivElement>(null);
	useOnRouteChange(() => setPlus(false));

	const token = tokenAt(draft, caret);
	const tokenKey = token ? `${token.kind}${token.start}` : null;
	const actionOptions: Option[] = actions.map((a) => ({ value: a.id, label: a.label, detail: a.detail, disabled: a.disabled }));
	const options = token && tokenKey !== closed ? filterOptions(token.kind === "/" ? actionOptions : agents, token.query) : [];
	const open = options.length > 0;
	// The picked option: the one moved to, else the first that can be picked (as the list opens or narrows).
	const current = active >= 0 && active < options.length && !options[active].disabled ? active : moveTo(options, -1, "Home");
	useEffect(() => setActive(-1), [tokenKey, token?.query]);

	const update = (key: number, change: Partial<Chip>) => setFiles((fs) => fs.map((f) => (f.key === key ? { ...f, ...change } : f)));
	/** Sends each file into the orchestrator's sandbox, one after the other; its chip shows how far it got. */
	const add = async (picked: Outgoing[]) => {
		const queued = picked.map((f) => ({ file: f, chip: { key: ++chips, name: f.name, size: f.size, done: 0, path: null, error: null } as Chip }));
		setFiles((fs) => [...fs, ...queued.map((q) => q.chip)]);
		for (const { file, chip } of queued) {
			try {
				const sent = await uploadFiles((r) => dine.request(cp, r), [file], (done) => update(chip.key, { done }));
				const r = await dine.request(cp, { op: "file_place", workspace, files: sent });
				if (r.result === "error") throw new Error(r.message);
				if (r.result !== "placed") throw new Error(`unexpected reply ${r.result}`);
				update(chip.key, { done: chip.size, path: r.paths[0] ?? null });
			} catch (e) {
				update(chip.key, { error: errorOf(e) });
			}
		}
	};
	attachRef.current = () => pickFiles((f) => void add(f));
	const dragging = useFileDrop(dropOn, (f) => void add(f));

	const uploading = files.some((f) => f.path === null && f.error === null);
	const typed = outgoing(draft) !== null;
	const button = primaryButton({ typed, files: files.filter((f) => f.error === null).length, uploading, working });

	// One line until the words need more; then the box is two storeys (words, then its buttons) until it is emptied.
	useLayoutEffect(() => {
		const el = box.current;
		if (!el) return;
		const cs = getComputedStyle(el);
		const line = parseFloat(cs.lineHeight) || 24;
		const lines = (el.scrollHeight - parseFloat(cs.paddingTop) - parseFloat(cs.paddingBottom)) / line;
		setTall((t) => (draft === "" ? false : t || draft.includes("\n") || lines > 1.5));
	}, [draft]);
	const storeys = tall || files.length > 0 || recording;

	useEffect(() => {
		if (!plus) return;
		const away = (e: PointerEvent) => !wrap.current?.contains(e.target as Node) && setPlus(false);
		document.addEventListener("pointerdown", away);
		return () => document.removeEventListener("pointerdown", away);
	}, [plus]);

	// Where the caret goes once the words just set are drawn: in the same paint, so nothing typed meanwhile is lost.
	const caretTo = useRef<number | null>(null);
	const focusAt = (at: number) => {
		caretTo.current = at;
		setCaret(at);
	};
	useLayoutEffect(() => {
		const el = box.current;
		const at = caretTo.current;
		if (!el || at === null) return;
		caretTo.current = null;
		el.focus();
		el.setSelectionRange(at, at);
	});

	const submit = () => {
		if (button !== "send") return;
		const text = withFiles(outgoing(draft) ?? "", files.flatMap((f) => (f.path ? [f.path] : [])));
		if (!text) return;
		setDraft("");
		setFiles([]);
		setTall(false);
		onSend(text);
		box.current?.focus();
	};

	const pick = (o: Option) => {
		if (!token || o.disabled) return;
		if (token.kind === "@") {
			const next = applyPick(draft, token, `@${o.value}`);
			setDraft(next.text);
			return focusAt(next.caret);
		}
		const next = applyPick(draft, token, "");
		setDraft(next.text);
		focusAt(next.caret);
		actions.find((a) => a.id === o.value)?.run();
	};

	const onKeyDown = (e: KeyboardEvent) => {
		if (open) {
			if (e.key === "ArrowDown" || e.key === "ArrowUp") {
				e.preventDefault();
				return setActive(moveTo(options, current, e.key));
			}
			if ((e.key === "Enter" || e.key === "Tab") && !e.isComposing && options[current]) {
				e.preventDefault();
				return pick(options[current]);
			}
			if (e.key === "Escape") {
				e.preventDefault();
				return setClosed(tokenKey);
			}
		}
		if (e.key === "Escape" && plus) {
			e.preventDefault();
			return setPlus(false);
		}
		// The suggestion in the empty box is taken with Tab; Shift+Tab still leaves the box.
		if (e.key === "Tab" && !e.shiftKey && draft === "" && !touch) {
			e.preventDefault();
			setDraft(suggestion);
			return focusAt(suggestion.length);
		}
		if (enterAction(e, touch) === "send") {
			e.preventDefault();
			submit();
		}
	};

	const onPaste = (e: ClipboardEvent) => {
		const d = e.clipboardData;
		if (!d) return;
		const got = filesOf(d);
		if (got.length) {
			e.preventDefault();
			return void add(got);
		}
		const text = d.getData("text/plain");
		if (isWall(text)) {
			e.preventDefault();
			void add([textFile("Pasted text.txt", text)]);
		}
	};

	const action: ComponentChildren =
		button === "mic" ? undefined : button === "stop" ? (
			<button type="button" class="chat-act chat-stop" aria-label="Stop its turn" title="Stop its turn" onClick={onStop}>
				<Icon.stop size={14} />
			</button>
		) : (
			<button type="button" class="chat-act chat-send" aria-label={button === "wait" ? "Send, once the files are up" : "Send message"} title={button === "wait" ? "Waiting for the files to go up" : "Send (Enter)"} disabled={button === "wait"} onClick={submit}>
				{button === "wait" ? <span class="spinner" aria-hidden="true" /> : <Icon.sortUp size={18} />}
			</button>
		);

	const menuId = "chat-menu";
	return (
		<div class="chat-compose" ref={wrap}>
			{dropOn.current && createPortal(<DropZone show={dragging} title="Drop to attach" detail="The files go into your orchestrator's sandbox with your next message" />, dropOn.current)}
			{open && (
				<div class="cbx-pop above chat-menu">
					<div id={menuId} role="listbox" class="cbx-list" aria-label={token?.kind === "/" ? "Actions" : "Agents"}>
						{options.map((o, i) => (
							<OptionRow key={o.value} id={`${menuId}-${i}`} o={o} active={i === current} onPick={() => pick(o)} onHover={() => setActive(i)} />
						))}
					</div>
				</div>
			)}
			{plus && (
				<div class="cbx-pop above chat-menu chat-plus" role="menu" aria-label="Add or do">
					{actions.map((a) => (
						<button
							key={a.id}
							type="button"
							role="menuitem"
							class="chat-plus-item"
							disabled={a.disabled}
							onClick={() => {
								setPlus(false);
								a.run();
							}}
						>
							<a.icon size={16} />
							<span>
								<strong>{a.label}</strong>
								<small>{a.detail}</small>
							</span>
						</button>
					))}
				</div>
			)}
			<Dictate
				dine={dine}
				class={`chat-box${storeys ? " is-tall" : ""}`}
				onValue={setDraft}
				onSend={submit}
				onRecording={setRecording}
				action={action}
				foot={
					<button type="button" class="chat-act chat-plus-btn" aria-label="Add files and more" title="Add files and more" aria-haspopup="menu" aria-expanded={plus} onClick={() => setPlus(!plus)}>
						<Icon.plus size={18} />
					</button>
				}
			>
				{files.length > 0 && (
					<ul class="chat-files" aria-label="Attached files">
						{files.map((f) => (
							<li key={f.key} class={f.error ? "is-bad" : f.path ? "" : "is-up"}>
								<Paperclip size={14} aria-hidden="true" />
								<span class="chat-file-name">{f.name}</span>
								<span class="chat-file-size">{f.error ? `Not sent: ${f.error}` : f.path ? sizeText(f.size) : `${Math.round((100 * f.done) / Math.max(1, f.size))}%`}</span>
								{/* No x until it is up: removing it half way would leave half a file. */}
								{(f.path || f.error) && (
									<button type="button" aria-label={`Remove ${f.name}`} onClick={() => setFiles((fs) => fs.filter((x) => x.key !== f.key))}>
										<X size={14} aria-hidden="true" />
									</button>
								)}
							</li>
						))}
					</ul>
				)}
				<textarea
					ref={box}
					id="chat-input"
					class="textarea"
					rows={1}
					value={draft}
					data-scratch
					placeholder={touch ? "Ask anything" : suggestion}
					aria-label="Message your orchestrator"
					role={open ? "combobox" : undefined}
					aria-autocomplete={open ? "list" : undefined}
					aria-expanded={open ? true : undefined}
					aria-controls={open ? menuId : undefined}
					aria-activedescendant={open && current >= 0 ? `${menuId}-${current}` : undefined}
					enterkeyhint={touch ? "enter" : "send"}
					onInput={(e) => {
						setDraft(e.currentTarget.value);
						setCaret(e.currentTarget.selectionStart ?? 0);
					}}
					onSelect={(e) => setCaret(e.currentTarget.selectionStart ?? 0)}
					onKeyDown={onKeyDown}
					onPaste={onPaste}
				/>
				{draft === "" && !touch && !recording && (
					<span class="chat-tab-hint" aria-hidden="true">
						<Kbd keys={["Tab"]} />
					</span>
				)}
			</Dictate>
			<p class="chat-small">Deleting work, giving out credentials and answering other agents always wait for your approval.</p>
		</div>
	);
}
