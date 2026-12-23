// The one header every page has: Back, and the breadcrumb of where the page
// sits, both read off the address (trail.ts).
// A page adds its own controls with <HeaderActions> and a line under the
// breadcrumb with <HeaderSub>; it never draws a header of its own.

import { isEdit } from "./unsaved";
import { createContext, type ComponentChildren, type JSX } from "preact";
import { createPortal } from "preact/compat";
import { useContext, useEffect, useMemo, useRef, useState } from "preact/hooks";
import { SECTION_ICON } from "./section-icons";
import { depthOf, formatRoute, type Route } from "./route";
import { collapse, parentOf, trail, type Crumb, type CrumbIcon, type Names } from "./trail";
import { Button, Glyph, Icon, KindTile, useMedia, type Tone } from "./ui";
import type { Brand } from "./brand";
import { Dialog } from "./dialog";
import { useOnRouteChange } from "./route-change";
import { GitHubMark } from "./logos/marks";
import { ThemeButton } from "./theme-view";
import "./page-header.css";

const ICON: Record<CrumbIcon, (p: { size?: number }) => JSX.Element> = {
	...SECTION_ICON,
	list: Icon.list,
	needs: Icon.alert,
	profile: Icon.person,
	host: Icon.server,
	hosts: Icon.server,
	repo: Icon.folder,
	repos: Icon.folder,
	agent: Icon.bot,
	new: Icon.plus,
	device: Icon.terminal,
	schedules: Icon.clock,
	schedule: Icon.clock,
	run: Icon.page,
	edit: Icon.pencil,
	settings: Icon.sliders,
	changes: Icon.branch,
	file: Icon.file,
	browser: Icon.globe,
	sandbox: Icon.sliders,
	github: GitHubMark,
	pull: Icon.pull,
	workflows: Icon.layers,
	workflow: Icon.layers,
	artifacts: Icon.file,
	artifact: Icon.file,
	transcripts: Icon.transcript,
	transcript: Icon.transcript,
	calls: Icon.phone,
	call: Icon.phone,
	approvals: Icon.mail,
	approval: Icon.mail,
	chat: Icon.comment,
	network: Icon.network,
};

/**
 * Pages where Escape goes back: forms and pages that stand in for a dialog. Not the lists, nor the terminal
 * or the browser, whose Escape is the program's, nor the chat, whose Escape is its text box's.
 */
function escapes(r: Route): boolean {
	const n = r.view.name;
	return n !== "agent" && n !== "browser" && n !== "list" && n !== "schedules" && n !== "profile" && n !== "chat";
}



const Slots = createContext<{ actions: HTMLElement | null; sub: HTMLElement | null; lead: HTMLElement | null; back: () => void }>({ actions: null, sub: null, lead: null, back: () => {} });

/** Goes where the header's Back goes, asking first about unsaved changes: for a form's Cancel. */
export function useBack(): () => void {
	return useContext(Slots).back;
}

/** Controls a page puts at the header's end. */
export function HeaderActions({ children }: { children: ComponentChildren }) {
	const el = useContext(Slots).actions;
	return el ? createPortal(<>{children}</>, el) : null;
}

/** A mark a page puts before the breadcrumb, such as the agent's. */
export function HeaderLead({ children }: { children: ComponentChildren }) {
	const el = useContext(Slots).lead;
	return el ? createPortal(<>{children}</>, el) : null;
}

/** A line a page puts under the breadcrumb. */
export function HeaderSub({ children }: { children: ComponentChildren }) {
	const el = useContext(Slots).sub;
	return el ? createPortal(<>{children}</>, el) : null;
}

/**
 * An agent as the header names it, on its own page and on the chat: its logo tile leading, its title with its state's
 * mark (the word for screen readers, and on hover), and a line under the title of what the page adds (its repo, the
 * model and account pickers). It takes the breadcrumb's place, so the header stays one row. `row`: what the page adds
 * goes on the title's line, with the state's word, where the bar is wide enough (the chat's head, as a chat app's).
 */
export function AgentHeading({ brand, title, tone, state, changed, row, children }: { brand: Brand; title: ComponentChildren; tone: Tone; state: string; changed?: number; row?: boolean; children?: ComponentChildren }) {
	return (
		<>
			<HeaderLead>
				<KindTile brand={brand} small />
			</HeaderLead>
			<HeaderSub>
				<span class={`term-head${row ? " is-row" : ""}`}>
					<span class="term-title">
						<span class="term-title-text">{title}</span>
						<span title={state}>
							<Glyph tone={tone} changed={changed} />
						</span>
						<span class={row ? "term-state" : "visually-hidden"}>{state}</span>
					</span>
					{children && <span class="term-sub">{children}</span>}
				</span>
			</HeaderSub>
		</>
	);
}

/** The pages the sidebar lists: on a phone their bar opens the menu rather than going back. */
const TOP = new Set(["chat", "list", "workflows", "schedules", "artifacts", "network", "hosts", "github", "calls", "approvals", "config", "profile"]);

/**
 * The page with its header. Leaving by Back, a segment or Escape asks first
 * when a field on the page was changed and its form not submitted.
 */
export function Page({ route, names, go, tone, tools, end, children }: { route: Route; names: Names; go: (r: Route) => void; tone?: "term"; tools?: ComponentChildren; end?: ComponentChildren; children: ComponentChildren }) {
	const crumbs = trail(route, names);
	const parent = parentOf(route, names);
	const top = TOP.has(route.view.name);
	const [actions, setActions] = useState<HTMLElement | null>(null);
	const [sub, setSub] = useState<HTMLElement | null>(null);
	const [lead, setLead] = useState<HTMLElement | null>(null);
	const backRef = useRef(() => {});
	const [asking, setAsking] = useState<Route | null>(null);
	const box = useRef<HTMLDivElement>(null);
	const dirty = useRef(false);
	const here = formatRoute(route);
	useEffect(() => {
		dirty.current = false;
		setAsking(null);
	}, [here]);
	useEffect(() => {
		const el = box.current;
		if (!el) return;
		const changed = (e: Event) => {
			if (isEdit(e)) dirty.current = true;
		};
		const saved = () => (dirty.current = false);
		el.addEventListener("input", changed);
		el.addEventListener("change", changed);
		el.addEventListener("submit", saved);
		return () => {
			el.removeEventListener("input", changed);
			el.removeEventListener("change", changed);
			el.removeEventListener("submit", saved);
		};
	}, []);
	const leave = (to: Route) => (dirty.current ? setAsking(to) : go(to));
	backRef.current = () => parent && leave(parent);
	const slots = useMemo(() => ({ actions, sub, lead, back: () => backRef.current() }), [actions, sub, lead]);
	useEffect(() => {
		if (!parent || !escapes(route)) return;
		const on = (e: KeyboardEvent) => {
			if (e.key !== "Escape" || e.defaultPrevented || asking) return;
			const t = e.target as HTMLElement | null;
			// A dropdown, a menu or a dialog on the page takes its own Escape.
			if (t?.closest?.('.term-host, [role="combobox"], [role="listbox"]') || document.querySelector('[aria-modal="true"], [role="dialog"], [role="menu"]')) return;
			e.preventDefault();
			leave(parent);
		};
		window.addEventListener("keydown", on);
		return () => window.removeEventListener("keydown", on);
	}, [here, parent && formatRoute(parent), asking]);

	return (
		<div class={`page-frame${tone ? ` ${tone}` : ""}`} ref={box}>
			<header class="page-bar">
				{/* A phone has no sidebar: a page the sidebar lists opens it from here (the shell listens), where a page
				    under another has Back. */}
				{(!parent || top) && (
					<button class="icon-btn page-menu" aria-label="Open menu" onClick={() => dispatchEvent(new CustomEvent("dine:menu"))}>
						<Icon.list size={20} />
					</button>
				)}
				{parent ? (
					<a class={`icon-btn page-back${top ? " page-back-root" : ""}`} href={formatRoute(parent)} aria-label={`Back to ${trail(parent, names).at(-1)!.label}`} title={escapes(route) ? "Back (Esc)" : "Back"} onClick={(e) => follow(e, () => leave(parent))}>
						<Icon.back size={18} />
					</a>
				) : depthOf(history.state) > 0 ? (
					// All agents has no parent: Back is the previous page the app showed.
					<button class="icon-btn page-back page-back-root" aria-label="Back to the previous page" title="Back" onClick={() => history.back()}>
						<Icon.back size={18} />
					</button>
				) : (
					<button class="icon-btn page-back page-back-root" aria-disabled="true" aria-label="Back: this is the first page" title="This is the first page; there is nothing to go back to" onClick={(e) => e.preventDefault()}>
						<Icon.back size={18} />
					</button>
				)}
				<div class="page-bar-lead" ref={setLead} />
				<div class="page-bar-main">
					<Breadcrumbs crumbs={crumbs} onGo={leave} tight={!!tone} />
					<div class="page-bar-sub" ref={setSub} />
				</div>
				<div class="page-bar-actions" ref={setActions} />
				{tools}
				<ThemeButton />
				{end}
			</header>
			<Slots.Provider value={slots}>{children}</Slots.Provider>
			{asking && <Discard onKeep={() => setAsking(null)} onDiscard={() => go(asking)} />}
		</div>
	);
}

/** A plain click moves in the app; a modified one (a new tab) is the browser's. */
function follow(e: MouseEvent, move: () => void) {
	if (e.metaKey || e.ctrlKey || e.shiftKey || e.altKey || e.button !== 0) return;
	e.preventDefault();
	move();
}

/** `tight`: the page fills its header with controls, so a phone keeps only the page's own segment in view. */
function Breadcrumbs({ crumbs, onGo, tight }: { crumbs: Crumb[]; onGo: (r: Route) => void; tight: boolean }) {
	const narrow = useMedia("(max-width: 760px)");
	const { head, folded, tail } = collapse(crumbs, narrow ? (tight ? 1 : 2) : 5);
	const last = crumbs[crumbs.length - 1];
	const seg = (c: Crumb) => {
		const I = ICON[c.icon];
		return c === last ? (
			<span class="crumb current" aria-current="page" title={c.label}>
				<I size={15} />
				<span class="crumb-text">{c.label}</span>
			</span>
		) : (
			<a class="crumb" href={formatRoute(c.to)} title={c.label} onClick={(e) => follow(e, () => onGo(c.to))}>
				<I size={15} />
				<span class="crumb-text">{c.label}</span>
			</a>
		);
	};
	const sep = "/";
	return (
		<nav class="page-crumbs" aria-label="Breadcrumb">
			<ol>
				{head.map((c, i) => (
					<li key={i}>
						{i > 0 && <span class="crumb-sep" aria-hidden="true">{sep}</span>}
						{seg(c)}
					</li>
				))}
				{folded.length > 0 && (
					<li>
						{head.length > 0 && <span class="crumb-sep" aria-hidden="true">{sep}</span>}
						<Folded crumbs={folded} onGo={onGo} />
					</li>
				)}
				{tail.map((c, i) => (
					<li key={`t${i}`}>
						<span class="crumb-sep" aria-hidden="true">{sep}</span>
						{seg(c)}
					</li>
				))}
			</ol>
		</nav>
	);
}

/** The middle of a breadcrumb too long for a phone: one button, and the segments in a list under it. */
function Folded({ crumbs, onGo }: { crumbs: Crumb[]; onGo: (r: Route) => void }) {
	const [open, setOpen] = useState(false);
	useOnRouteChange(() => setOpen(false));
	const wrap = useRef<HTMLSpanElement>(null);
	useEffect(() => {
		if (!open) return;
		const out = (e: PointerEvent) => !wrap.current?.contains(e.target as Node) && setOpen(false);
		const esc = (e: KeyboardEvent) => {
			if (e.key !== "Escape") return;
			e.preventDefault();
			setOpen(false);
		};
		document.addEventListener("pointerdown", out);
		window.addEventListener("keydown", esc, true);
		return () => {
			document.removeEventListener("pointerdown", out);
			window.removeEventListener("keydown", esc, true);
		};
	}, [open]);
	return (
		<span class="crumb-fold" ref={wrap}>
			<button class="crumb crumb-more" aria-expanded={open} aria-label={`${crumbs.length} more: ${crumbs.map((c) => c.label).join(", ")}`} onClick={() => setOpen(!open)}>
				<Icon.more size={16} />
			</button>
			{open && (
				<ul class="crumb-pop">
					{crumbs.map((c, i) => {
						const I = ICON[c.icon];
						return (
							<li key={i}>
								<a href={formatRoute(c.to)} onClick={(e) => follow(e, () => (setOpen(false), onGo(c.to)))}>
									<I size={15} />
									<span>{c.label}</span>
								</a>
							</li>
						);
					})}
				</ul>
			)}
		</span>
	);
}

function Discard({ onKeep, onDiscard }: { onKeep: () => void; onDiscard: () => void }) {
	return (
		<Dialog role="alertdialog" titleId="discard-title" leadId="discard-lead" onClose={onKeep}>
			<h2 id="discard-title">Leave without saving?</h2>
			<p id="discard-lead" class="lead">
				You changed this page and did not save it. Leaving drops those changes.
			</p>
			<div class="bulk-dialog-foot">
				<Button class="dialog-initial" onClick={onKeep} icon={Icon.pencil}>
					Keep editing
				</Button>
				<Button class="btn-danger" onClick={onDiscard} icon={Icon.trash}>
					Discard changes
				</Button>
			</div>
		</Dialog>
	);
}
