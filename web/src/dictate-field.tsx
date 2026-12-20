// The microphone inside a plain-language text field (a prompt, instructions, the command bar's ask), as ChatGPT's and
// Claude's composer have it: one box, the text on top (growing with it, no resize grip) and a footer row under it with
// the field's own tools on the left and the mic on the right; while it records, Cancel, the live waves with the time,
// Stop and Send fill that row. The words show at the cursor as they are recognised (dictate-text.ts); Stop leaves them,
// Send also sends the form, Cancel takes them out; nothing typed is replaced. It hears as the agent screen's mic does:
// through the fleet's speech server when one is set up, else with the browser's own recognition.

import type { ComponentChildren } from "preact";
import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import type { Dine } from "./dine";
import { useDictation } from "./dictation-view";
import { insertSaid, tailAt } from "./dictate-text";
import { keepFocus, MicRecording, recording as isRecording, useLiveMic, useMicError } from "./mic";
import { Icon } from "./ui";
import "./dictate-field.css";

type Field = HTMLTextAreaElement | HTMLInputElement;

/** What the field's copy behind it takes of the field's own look, so its text lies exactly under the field's. */
// Each font property on its own: the computed `font` shorthand is empty when it cannot say them all.
const LOOK = ["fontFamily", "fontSize", "fontWeight", "fontStyle", "fontStretch", "fontVariant", "fontKerning", "fontFeatureSettings", "fontVariationSettings", "letterSpacing", "wordSpacing", "lineHeight", "textIndent", "textTransform", "tabSize", "paddingTop", "paddingRight", "paddingBottom", "paddingLeft", "borderTopWidth", "borderRightWidth", "borderBottomWidth", "borderLeftWidth"] as const;

/** Marks the dictated words that may still change (`tail`, ending at `end` in the field's text) from behind the
 * field: a copy of its text, laid out as the field lays it out, with those words highlighted. */
function TailMark({ field, end, tail }: { field: Field; end: number; tail: string }) {
	const el = useRef<HTMLDivElement>(null);
	useLayoutEffect(() => {
		const d = el.current;
		if (!d) return;
		const v = field.value;
		const at = tailAt(v, end, tail);
		if (!at) return void d.replaceChildren();
		const look = getComputedStyle(field);
		for (const k of LOOK) d.style[k] = look[k];
		const sides = field.offsetWidth - field.clientWidth;
		const bar = sides - parseFloat(look.borderLeftWidth) - parseFloat(look.borderRightWidth);
		Object.assign(d.style, {
			top: `${field.offsetTop}px`,
			left: `${field.offsetLeft}px`,
			width: `${field.offsetWidth - bar}px`,
			height: `${field.offsetHeight}px`,
			whiteSpace: field instanceof HTMLTextAreaElement ? "pre-wrap" : "pre",
		});
		const mark = document.createElement("mark");
		mark.textContent = v.slice(at[0], at[1]);
		d.replaceChildren(v.slice(0, at[0]), mark, v.slice(at[1]));
		const follow = () => {
			d.scrollTop = field.scrollTop;
			d.scrollLeft = field.scrollLeft;
		};
		follow();
		field.addEventListener("scroll", follow);
		return () => field.removeEventListener("scroll", follow);
	});
	return <div ref={el} class="dictate-tail" aria-hidden="true" />;
}

/** Boxes one text field (the textarea in `children`, with anything that goes under it, such as its attached files).
 * `foot` is the field's own tools, left of the mic in the footer row. `onValue` takes the field's text with the words
 * in; `onSend` sends what the field is for (by default its form is submitted; with neither there is no Send).
 * `disabled` hides the mic. */
export function Dictate({ dine, onValue, onSend, disabled, foot, action, class: cls, onRecording, children }: {
	dine: Dine;
	onValue: (v: string) => void;
	onSend?: () => void;
	disabled?: boolean;
	foot?: ComponentChildren;
	/** Shown in the mic's place while not recording: the box's one button turned into Send or Stop (the chat's composer). */
	action?: ComponentChildren;
	class?: string;
	/** Hears when a recording starts and ends. */
	onRecording?: (on: boolean) => void;
	children: ComponentChildren;
}) {
	const wrap = useRef<HTMLDivElement>(null);
	// The field as it was when the words started, and where they go: the words show in it as they are recognised.
	const base = useRef({ value: "", start: 0, end: 0 });
	const cursor = useRef(0);
	const mic = useLiveMic(useDictation(dine, dine.fleetMachine()?.machine ?? null), (next, prev) => {
		const f = field();
		if (!f) return;
		if (!prev) {
			const end = f.value.length;
			base.current = { value: f.value, start: f.selectionStart ?? end, end: f.selectionEnd ?? end };
		}
		const r = insertSaid(base.current.value, base.current.start, base.current.end, next);
		cursor.current = r.cursor;
		if (r.value !== f.value) onValue(r.value);
	});
	useMicError(mic);
	const on = isRecording(mic);
	const told = useRef(onRecording);
	told.current = onRecording;
	useEffect(() => told.current?.(on), [on]);
	const [byKey, setByKey] = useState(false);
	// Send runs once the words are in and the page has drawn them: the newest `onSend` then sees them.
	const send = useRef(onSend);
	send.current = onSend;
	const field = () => wrap.current?.querySelector<Field>("textarea, input") ?? null;
	// The box grows with the text, up to its CSS max-height, so it needs no resize grip.
	useLayoutEffect(() => {
		const f = wrap.current?.querySelector("textarea");
		if (!f) return;
		f.style.height = "auto";
		f.style.height = `${f.scrollHeight + f.offsetHeight - f.clientHeight}px`;
	});
	const [form, setForm] = useState(false);
	useEffect(() => setForm(!!field()?.form), []);
	const finish = (andSend: boolean) => {
		void mic.finish().then((said) => {
			const f = field();
			if (!f) return;
			// Nothing heard: the cursor stays where it was.
			const at = said ? cursor.current : (f.selectionEnd ?? f.value.length);
			requestAnimationFrame(() => {
				if (andSend) {
					if (send.current) send.current();
					else f.form?.requestSubmit();
					return;
				}
				f.focus();
				f.setSelectionRange(at, at);
			});
		});
	};
	return (
		<div
			ref={wrap}
			class={`dictate${on ? " recording" : ""}${disabled ? " off" : ""}${cls ? ` ${cls}` : ""}`}
			onKeyDown={(e) => {
				// Escape stops a recording first; the next one closes what the field is in.
				if (e.key !== "Escape" || !on) return;
				e.preventDefault();
				e.stopPropagation();
				mic.cancel();
				field()?.focus();
			}}
		>
			{on && mic.state.tail && field() && <TailMark field={field()!} end={cursor.current} tail={mic.state.tail} />}
			{children}
			{(!disabled || foot) && (
				<div class="dictate-foot">
					{foot && <div class="dictate-tools">{foot}</div>}
					{!disabled && (
						<div class="dictate-mic">
							{on ? (
								<MicRecording mic={mic} focusStop={byKey} onStop={() => finish(false)} onSend={onSend || form ? () => finish(true) : undefined} />
							) : action ? (
								action
							) : (
								<button
									type="button"
									class="pill-btn"
									aria-label="Dictate"
									title="Dictate"
									onPointerDown={keepFocus}
									onClick={(e) => {
										// A click from the keyboard has no pointer: the keyboard then goes to Stop.
										setByKey(e.detail === 0);
										mic.start();
									}}
								>
									<Icon.mic size={18} />
								</button>
							)}
						</div>
					)}
				</div>
			)}
		</div>
	);
}
