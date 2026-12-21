// The app's one dropdown: a button showing the choice, and a list to pick
// from with a search at the top (shadcn's Combobox, in Preact). Beside the
// button on a wide screen, a bottom sheet on a phone. The logic it runs on
// (search, groups, keys, placement) lives in combobox-view.ts.

import type { ComponentChildren } from "preact";
import { createPortal } from "preact/compat";
import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import { filterOptions, groupOptions, moveTo, placement, typeahead, type MoveKey, type Option } from "./combobox-view.ts";
import { Face } from "./avatar-view";
import { TagBadges } from "./tag-badges";
import { Glyph, Icon, useMedia, usePresence } from "./ui";

export type { Option } from "./combobox-view.ts";

let ids = 0;
const MOVES = new Set(["ArrowDown", "ArrowUp", "Home", "End"]);
/** Lists longer than this get a search field; shorter ones jump as you type. */
const SEARCH_FROM = 7;
const WANTED = 360;

export function Chevron() {
	return (
		<svg class="cbx-chevron" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
			<path d="m7 15 5 5 5-5M7 9l5-5 5 5" />
		</svg>
	);
}

/** One option's words: status, label and short id, then the muted second line. */
function OptionText({ o }: { o: Option }) {
	return (
		<span class="cbx-text">
			<span class="cbx-label">
				{o.tone && <Glyph tone={o.tone} />}
				{o.lead && <span class="cbx-lead">{o.lead}</span>}
				{o.avatar && <Face image={o.avatar} email={o.label} size={20} class="cbx-avatar" />}
				<span class="cbx-name">{o.label}</span>
				<TagBadges tags={o.badges} />
				{o.tag && <code class="cbx-tag">{o.tag}</code>}
			</span>
			{o.detail && <span class="cbx-detail">{o.detail}</span>}
		</span>
	);
}

/** A row in a list of options, as the dropdown and the repository field draw it. */
export function OptionRow({ id, o, active, chosen, onPick, onHover, lead, children }: { id: string; o: Option; active: boolean; chosen?: boolean; onPick: () => void; onHover: () => void; lead?: ComponentChildren; children?: ComponentChildren }) {
	return (
		// mousedown, not click: the search field keeps focus.
		<div id={id} role="option" class="cbx-opt" aria-selected={active} aria-disabled={o.disabled || undefined} data-chosen={chosen || undefined} onMouseDown={(e) => e.preventDefault()} onClick={() => !o.disabled && onPick()} onMouseMove={() => !active && !o.disabled && onHover()}>
			{lead}
			<OptionText o={o} />
			{children}
			{o.meta && <small class="cbx-meta">{o.meta}</small>}
			{chosen !== undefined && <span class="cbx-check">{chosen && <Icon.check size={16} />}</span>}
		</div>
	);
}

export function Combobox<V extends string>({
	id,
	value,
	options,
	onChange,
	label,
	placeholder = "Choose",
	searchPlaceholder = "Search",
	empty = "No results",
	search,
	disabled,
	class: cls,
	children,
}: {
	id?: string;
	value: V;
	options: Option<V>[];
	onChange: (v: V) => void;
	/** The accessible name, when no <label for={id}> names the button. */
	label?: string;
	placeholder?: string;
	searchPlaceholder?: string;
	empty?: string;
	/** A search field at the top; by default only for long lists. */
	search?: boolean;
	disabled?: boolean;
	class?: string;
	/** What the button shows in place of the chosen option. */
	children?: ComponentChildren;
}) {
	const [uid] = useState(() => `cbx${++ids}`);
	const listId = `${uid}-list`;
	const phone = useMedia("(max-width: 719px)");
	const [open, setOpen] = useState(false);
	const [query, setQuery] = useState("");
	const [active, setActive] = useState(-1);
	const [pos, setPos] = useState<{ left: number; width: number; top?: number; bottom?: number; maxHeight: number } | null>(null);
	const typed = useRef({ text: "", at: 0 });
	const trigger = useRef<HTMLButtonElement>(null);
	const pop = useRef<HTMLDivElement>(null);
	const list = useRef<HTMLDivElement>(null);
	const field = useRef<HTMLInputElement>(null);
	const presence = usePresence(open && phone, 180);
	const withSearch = search ?? options.length >= SEARCH_FROM;
	const current = options.find((o) => o.value === value);

	const groups = groupOptions(filterOptions(options, withSearch ? query : ""));
	const shown = groups.flatMap((g) => g.options);
	const optId = (i: number) => `${uid}-o${i}`;

	const show = (initial = "") => {
		if (disabled) return;
		const q = withSearch ? initial : "";
		const visible = groupOptions(filterOptions(options, q)).flatMap((g) => g.options);
		const at = q ? moveTo(visible, -1, "Home") : visible.findIndex((o) => o.value === value);
		setQuery(q);
		setActive(at >= 0 ? at : moveTo(visible, -1, "Home"));
		setOpen(true);
		if (!withSearch && initial) setActive((a) => typeahead(visible, a, initial));
	};
	const close = (refocus = true) => {
		setOpen(false);
		setPos(null);
		if (refocus) trigger.current?.focus();
	};
	const pick = (o: Option<V>) => {
		if (o.disabled) return;
		close();
		if (o.value !== value) onChange(o.value);
	};

	// Beside the button: below it, or above when only above has room; kept there as the page scrolls.
	useLayoutEffect(() => {
		if (!open || phone) return;
		const place = () => {
			const r = trigger.current?.getBoundingClientRect();
			if (!r) return;
			const vw = document.documentElement.clientWidth;
			const width = Math.min(Math.max(r.width, 340), vw - 16);
			const left = Math.max(8, Math.min(r.left, vw - width - 8));
			const p = placement(r, innerHeight, WANTED);
			setPos(p.above ? { left, width, bottom: innerHeight - r.top + 4, maxHeight: p.maxHeight } : { left, width, top: r.bottom + 4, maxHeight: p.maxHeight });
		};
		place();
		addEventListener("resize", place);
		addEventListener("scroll", place, true);
		return () => {
			removeEventListener("resize", place);
			removeEventListener("scroll", place, true);
		};
	}, [open, phone]);

	// The search takes focus on a wide screen; on a phone the keyboard would hide the list, so the list does.
	// Waits for the list to be placed: until then it is not in the page.
	const placed = open && (phone || pos !== null);
	useLayoutEffect(() => {
		if (!placed) return;
		if (withSearch && !phone) field.current?.focus();
		else list.current?.focus({ preventScroll: true });
	}, [placed]);

	useEffect(() => {
		if (!open) return;
		const away = (e: PointerEvent) => {
			const t = e.target as Node;
			if (!pop.current?.contains(t) && !trigger.current?.contains(t)) close(false);
		};
		document.addEventListener("pointerdown", away, true);
		return () => document.removeEventListener("pointerdown", away, true);
	}, [open]);

	useEffect(() => {
		if (open) document.getElementById(optId(active))?.scrollIntoView({ block: "nearest" });
	}, [open, active, query]);

	const onKey = (e: KeyboardEvent) => {
		if (MOVES.has(e.key) && !(withSearch && (e.key === "Home" || e.key === "End") && e.target === field.current && query)) {
			e.preventDefault();
			setActive(moveTo(shown, active, e.key as MoveKey));
		} else if (e.key === "Enter") {
			e.preventDefault();
			if (shown[active]) pick(shown[active]);
		} else if (e.key === "Escape") {
			// Handled here, so the screen behind does not also go back.
			e.preventDefault();
			e.stopPropagation();
			close();
		} else if (e.key === "Tab") {
			e.preventDefault();
			close();
		} else if (!withSearch && e.key.length === 1 && !e.ctrlKey && !e.metaKey && !e.altKey) {
			const now = Date.now();
			const t = now - typed.current.at < 600 ? typed.current.text + e.key : e.key;
			typed.current = { text: t, at: now };
			setActive(typeahead(shown, active, t));
		}
	};

	const rows = groups.length === 0 || shown.length === 0 ? (
		<p class="cbx-empty" role="status">
			{empty}
		</p>
	) : (
		groups.map((g, gi) => {
			const body = g.options.map((o) => {
				const i = shown.indexOf(o);
				return <OptionRow key={o.value} id={optId(i)} o={o} active={i === active} chosen={o.value === value} onPick={() => pick(o)} onHover={() => setActive(i)} />;
			});
			return g.group ? (
				<div key={g.group} role="group" aria-labelledby={`${uid}-g${gi}`} class="cbx-group">
					<div class="cbx-head" id={`${uid}-g${gi}`} role="presentation">
						{g.group}
					</div>
					{body}
				</div>
			) : (
				<div key="" role="presentation">{body}</div>
			);
		})
	);

	const activeId = shown[active] ? optId(active) : undefined;
	const panel = (
		<>
			{withSearch && (
				<div class="cbx-search">
					<Icon.search size={16} />
					<input
						ref={field}
						type="text"
						role="combobox"
						aria-expanded="true"
						aria-controls={listId}
						aria-autocomplete="list"
						aria-activedescendant={activeId}
						aria-label={searchPlaceholder}
						placeholder={searchPlaceholder}
						autoComplete="off"
						autoCapitalize="off"
						autoCorrect="off"
						spellcheck={false}
						value={query}
						onInput={(e) => {
							const q = e.currentTarget.value;
							setQuery(q);
							setActive(moveTo(groupOptions(filterOptions(options, q)).flatMap((g) => g.options), -1, "Home"));
						}}
					/>
				</div>
			)}
			<div ref={list} id={listId} role="listbox" class="cbx-list" tabIndex={-1} aria-label={label ?? placeholder} aria-activedescendant={withSearch ? undefined : activeId}>
				{rows}
			</div>
		</>
	);

	return (
		<>
			<button
				ref={trigger}
				id={id}
				type="button"
				role="combobox"
				class={`cbx-trigger${cls ? ` ${cls}` : ""}`}
				aria-haspopup="listbox"
				aria-expanded={open}
				aria-controls={open ? listId : undefined}
				aria-label={label}
				disabled={disabled}
				onClick={() => (open ? close() : show())}
				onKeyDown={(e) => {
					if (open) return;
					if (e.key === "ArrowDown" || e.key === "ArrowUp") {
						e.preventDefault();
						show();
					} else if (e.key.length === 1 && e.key !== " " && !e.ctrlKey && !e.metaKey && !e.altKey) {
						e.preventDefault();
						show(e.key);
					}
				}}
			>
				{children ?? (current ? <OptionText o={current} /> : <span class="cbx-placeholder">{placeholder}</span>)}
				{!children && <Chevron />}
			</button>
			{open &&
				!phone &&
				pos &&
				createPortal(
					<div ref={pop} class={`cbx-pop${pos.bottom !== undefined ? " above" : ""}`} style={{ left: pos.left, width: pos.width, top: pos.top, bottom: pos.bottom, maxHeight: pos.maxHeight }} onKeyDown={onKey}>
						{panel}
					</div>,
					document.body,
				)}
			{presence.mounted &&
				phone &&
				createPortal(
					<div class={`menu-wrap${presence.closing ? " closing" : ""}`}>
						<div class="menu-scrim" onClick={() => close()} />
						<div ref={pop} class="cbx-sheet" role="dialog" aria-label={label ?? placeholder} onKeyDown={onKey}>
							<span class="sheet-grab" aria-hidden="true" />
							<div class="cbx-sheet-head">
								<strong>{label ?? placeholder}</strong>
								<button type="button" class="icon-btn" aria-label="Close" onClick={() => close()}>
									<Icon.close size={18} />
								</button>
							</div>
							{panel}
						</div>
					</div>,
					document.body,
				)}
		</>
	);
}
