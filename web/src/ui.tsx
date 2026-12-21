import { ArrowDown, ArrowUp, ALargeSmall, Maximize, Minimize, AudioLines, ChevronDown, Mic, MicOff, Building2, ChevronsUpDown, CircleDot, Eye, SearchX, CircleCheck, CircleDashed, CircleX, GitMerge, GitPullRequest, GitPullRequestDraft, MessageSquare, AtSign, Bot, Box, Brain, ChartLine, Cpu, FileText, HardDrive, Hash, KeyRound, KeySquare, Layers, Lock, Mail, Paperclip, Link as LinkIcon, Monitor, Network, Palette, Puzzle, Save, ScrollText, Share2, Shapes, Sparkles, Tag, UserPlus, Users, AppWindow, CalendarClock, Info, ArrowUpRight, Bell, BookMarked, Check, ChevronLeft, Clipboard, ChevronRight, Contrast, Copy, Delete, Download, Ellipsis, EthernetPort, Folder, Gauge, GitBranch, Globe, List, LogOut, Minus, Moon, PanelRight, Pencil, Pause, Phone, PhoneOff, Play, Plug, Plus, Power, RefreshCw, Search, Server, Settings, SlidersHorizontal, Smartphone, Square, SquareDashed, SquareTerminal, Sun, Trash2, TriangleAlert, Unplug, User, Workflow, Waypoints, Database, X, type LucideIcon } from "lucide-preact";
// Shared building blocks: icons, the status pictograms, line badges, stops and the command block.

import type { ComponentChildren, JSX } from "preact";
import { forwardRef } from "preact/compat";
import { useEffect, useState } from "preact/hooks";
import type { Brand } from "./brand";
import { AgentMark, GitHubMark } from "./logos/marks";
import { ServiceLogo } from "./logos/logo";
import { WORD, WORD_BODY, WORD_BOX } from "./brand-glyphs";
import { EMBER, FADE, GROUND, MARK, MARK_BOX, markColours } from "./brand-mark";
import { safeImage } from "./avatar";
import { Face as AvatarFace } from "./avatar-view";
import { credMark, type Account } from "./cred-groups";
import { elapsed, nextChange } from "./model";
import { toastEdge, withToast } from "./toast-edge";
import { useChanges, useListMotion } from "./motion";
import { Link } from "./link";
import { copy } from "./copy";
import type { View } from "./view";
import { APPLE_PATH, osLabel, osLogo, osTitle } from "./logos/os";
import { OS_ASSETS } from "./logos/os-assets";
import type { HostOs } from "./types";

type IconProps = { size?: number };

// Lucide icons (as javo uses), one stroke width across the app.
const lucide = (C: LucideIcon) => ({ size = 20 }: IconProps) => <C size={size} strokeWidth={1.75} aria-hidden="true" />;

export const Icon = {
	share: lucide(Share2),
	transcript: lucide(ScrollText),
	phone: lucide(Phone),
	phoneOff: lucide(PhoneOff),
	smartphone: lucide(Smartphone),
	plus: lucide(Plus),
	minus: lucide(Minus),
	textSize: lucide(ALargeSmall),
	fullscreen: lucide(Maximize),
	fullscreenExit: lucide(Minimize),
	gauge: lucide(Gauge),
	back: lucide(ChevronLeft),
	more: lucide(Ellipsis),
	globe: lucide(Globe),
	sun: lucide(Sun),
	moon: lucide(Moon),
	contrast: lucide(Contrast),
	sliders: lucide(SlidersHorizontal),
	bell: lucide(Bell),
	copy: lucide(Copy),
	clipboard: lucide(Clipboard),
	check: lucide(Check),
	person: lucide(User),
	branch: lucide(GitBranch),
	refresh: lucide(RefreshCw),
	chevron: lucide(ChevronRight),
	port: lucide(EthernetPort),
	server: lucide(Server),
	download: lucide(Download),
	open: lucide(ArrowUpRight),
	alert: lucide(TriangleAlert),
	search: lucide(Search),
	close: lucide(X),
	terminal: lucide(SquareTerminal),
	repo: lucide(BookMarked),
	unplugged: lucide(Unplug),
	logout: lucide(LogOut),
	erase: lucide(Delete),
	panel: lucide(PanelRight),
	list: lucide(List),
	plug: lucide(Plug),
	page: lucide(AppWindow),
	stop: lucide(Square),
	pause: lucide(Pause),
	play: lucide(Play),
	power: lucide(Power),
	pencil: lucide(Pencil),
	folder: lucide(Folder),
	trash: lucide(Trash2),
	clock: lucide(CalendarClock),
	info: lucide(Info),
	key: lucide(KeyRound),
	sshKey: lucide(KeySquare),
	users: lucide(Users),
	user: lucide(User),
	userPlus: lucide(UserPlus),
	monitor: lucide(Monitor),
	file: lucide(FileText),
	skill: lucide(Sparkles),
	sparkles: lucide(Sparkles),
	memory: lucide(Brain),
	plugin: lucide(Puzzle),
	network: lucide(Network),
	waypoints: lucide(Waypoints),
	database: lucide(Database),
	mount: lucide(HardDrive),
	cpu: lucide(Cpu),
	bot: lucide(Bot),
	tag: lucide(Tag),
	save: lucide(Save),
	at: lucide(AtSign),
	mail: lucide(Mail),
	palette: lucide(Palette),
	box: lucide(Box),
	lock: lucide(Lock),
	kind: lucide(Shapes),
	chart: lucide(ChartLine),
	hash: lucide(Hash),
	layers: lucide(Layers),
	workflow: lucide(Workflow),
	settings: lucide(Settings),
	attach: lucide(Paperclip),
	link: lucide(LinkIcon),
	pull: lucide(GitPullRequest),
	draft: lucide(GitPullRequestDraft),
	merge: lucide(GitMerge),
	pass: lucide(CircleCheck),
	fail: lucide(CircleX),
	pending: lucide(CircleDashed),
	comment: lucide(MessageSquare),
	org: lucide(Building2),
	issue: lucide(CircleDot),
	review: lucide(Eye),
	upDown: lucide(ChevronsUpDown),
	sortUp: lucide(ArrowUp),
	sortDown: lucide(ArrowDown),
	noMatch: lucide(SearchX),
	bare: lucide(SquareDashed),
	voice: lucide(AudioLines),
	mic: lucide(Mic),
	chevronDown: lucide(ChevronDown),
	micOff: lucide(MicOff),
};

/** A stored credential's mark: the service's own where there is one, a chart for Grafana, a key otherwise. */
/** One of the `Icon` set, handed to a button to draw. */
export type IconKind = (props: IconProps) => JSX.Element;

type Face = { icon?: IconKind; busy?: boolean; class?: string; children?: ComponentChildren };

/** What every .btn draws: one icon (a spinner while busy), then its label. Large buttons get the larger icon. */
function face({ icon: I, busy, class: cls, children }: Face) {
	const size = cls?.split(" ").includes("btn-large") ? 18 : 16;
	return (
		<>
			{busy ? <span class="spinner" aria-hidden="true" /> : I && <I size={size} />}
			{children}
		</>
	);
}

const btnClass = (cls?: string) => (cls ? `btn ${cls}` : "btn");

type ButtonProps = Face & { why?: string | null } & Omit<JSX.ButtonHTMLAttributes<HTMLButtonElement>, "icon" | "children" | "class" | "className" | "ref">;

/**
 * The app's button. The button owns its icon: pass it as `icon`, never as a child, so it can never draw two.
 * `why`, set, is why it cannot run now: it stays focusable so the reason can be read (its tooltip and
 * label), ignores clicks, and draws faded.
 */
export const Button = forwardRef<HTMLButtonElement, ButtonProps>(({ icon, busy, children, class: cls, why, onClick, ...rest }, ref) => {
	// Once it has been busy, its icon grows back in where the spinner was (motion.css).
	const turned = useChanges(!!busy);
	return (
		<button ref={ref} class={`${btnClass(cls)}${turned ? " turned" : ""}`} {...rest} {...(why ? { "aria-disabled": "true", title: why, type: "button", onClick: (e: MouseEvent) => e.preventDefault() } : { onClick })}>
			{face({ icon, busy, class: cls, children })}
		</button>
	);
});

/** A link to a screen (or, with `href`, to a page elsewhere, in a new tab) that looks like a Button, with the same one icon. */
export function ButtonLink({ to, href, icon, class: cls, children }: Omit<Face, "busy"> & ({ to: View; href?: undefined } | { href: string; to?: undefined })) {
	if (href !== undefined)
		return (
			<a class={btnClass(cls)} href={href} target="_blank" rel="noopener noreferrer">
				{face({ icon, class: cls, children })}
			</a>
		);
	return (
		<Link to={to} class={btnClass(cls)}>
			{face({ icon, class: cls, children })}
		</Link>
	);
}

/** A credential's account picture when the machine found one (a GitHub avatar), else its service's mark. */
export function CredFace({ c, size = 32 }: { c: Account & { identity?: { avatar?: string; login?: string }; connection?: { avatar?: string | null; account: string } }; size?: number }) {
	const image = safeImage(c.connection?.avatar ?? c.identity?.avatar);
	return image ? <AvatarFace image={image} email={c.connection?.account ?? c.identity?.login ?? c.name} size={size} class="cred-face" /> : <CredIcon c={c} />;
}

export function CredIcon({ c, size = 18 }: { c: Account & { connection?: object | null }; size?: number }) {
	return <ServiceLogo kind={credMark(c)} size={size} />;
}

/** Whether a media query matches, kept current as the window changes. */
export function useMedia(query: string): boolean {
	const [on, setOn] = useState(() => typeof matchMedia !== "undefined" && matchMedia(query).matches);
	useEffect(() => {
		const m = matchMedia(query);
		const f = () => setOn(m.matches);
		f();
		m.addEventListener("change", f);
		return () => m.removeEventListener("change", f);
	}, [query]);
	return on;
}

/** The four paths of the fleet mark; the chevron takes the text colour, the faded cursors let the ground through. */
function MarkPaths({ colours }: { colours?: Record<keyof typeof MARK, string> }) {
	return (
		<>
			<path fill={colours?.chevron ?? "currentColor"} d={MARK.chevron} />
			<path fill={colours?.back ?? EMBER} fill-opacity={colours ? undefined : FADE[2]} d={MARK.back} />
			<path fill={colours?.mid ?? EMBER} fill-opacity={colours ? undefined : FADE[1]} d={MARK.mid} />
			<path fill={colours?.front ?? EMBER} d={MARK.front} />
		</>
	);
}

/** dinery's app icon: the fleet mark on its near-black tile, `size` px square. */
export function Mark({ size = 24 }: IconProps) {
	return (
		<svg class="brand-mark" width={size} height={size} viewBox="0 0 100 100" aria-hidden="true">
			<rect width="100" height="100" rx="22.5" fill={GROUND} />
			<g transform="translate(50 50) scale(.68) translate(-50 -50)">
				<MarkPaths colours={markColours(GROUND, "#FFFFFF")} />
			</g>
		</svg>
	);
}

const [, , boxW, boxH] = WORD_BOX.split(" ").map(Number);
const [, , markW, markH] = MARK_BOX.split(" ").map(Number);
/** How the mark sits beside the wordmark, the same everywhere: its stack spans the d (the stack's top, y 18,
 * at the d's top; the front cursor's foot, y 80, on the baseline), and one cursor width (22) separates them. */
const D_TOP = 760; // the d's top above the baseline, in the wordmark's units
const WORD_TOP = 776; // the top of the wordmark's box (the i's dot)
const MARK_SPAN = 62; // the mark's units from the stack's top to the front cursor's foot
const MARK_GAP = 22;

/** The logo: the fleet mark left of "dinery" (Be Vietnam Pro Bold), one lockup; `height` is the letters' height.
 * The chevron and letters take the text colour (.brand-logo sets it per theme). */
export function Logo({ height = 24 }: { height?: number }) {
	const u = height / WORD_BODY; // px per wordmark unit
	const m = (D_TOP * u) / MARK_SPAN; // px per mark unit
	return (
		<span class="brand-logo" role="img" aria-label="dinery">
			<svg
				class="brand-mark-art"
				width={markW * m}
				height={markH * m}
				viewBox={MARK_BOX}
				style={{ marginTop: (WORD_TOP - D_TOP) * u, marginRight: MARK_GAP * m, marginBottom: height - (WORD_TOP - D_TOP) * u - markH * m }}
				aria-hidden="true"
			>
				<MarkPaths />
			</svg>
			{/* The letters are `height` tall; the y's tail hangs below without pushing the row apart. */}
			<svg class="brand-word" height={(height * boxH) / WORD_BODY} width={(height * boxW) / WORD_BODY} style={{ marginBottom: (-height * (boxH - WORD_BODY)) / WORD_BODY }} viewBox={WORD_BOX} aria-hidden="true">
				<path fill="currentColor" d={WORD} />
			</svg>
		</span>
	);
}

/** An agent's product mark on a small tile; a program without one shows a terminal glyph. */
export function KindTile({ brand, small }: { brand: Brand; small?: boolean }) {
	return (
		<span class={`kind-tile brand-${brand}${small ? " small" : ""}`} aria-hidden="true">
			{brand === "terminal" ? Icon.terminal({ size: small ? 13 : 20 }) : <AgentMark brand={brand} size={small ? 13 : 20} />}
		</span>
	);
}

export type Tone = "working" | "needs" | "stalled" | "idle" | "starting" | "failed" | "done";

/** Status as a pictogram, so it reads without colour too: one static circle family (docs/notes/state-marks.html, set
 * B). Needs you is an amber disc with an ink "!", the largest; stalled a disc with a pause sign; working a half-filled ring; idle a ring; starting a
 * dashed ring; done (stopped) a disc with a stop square; failed a disc with a cross. Nothing loops: a mark that keeps
 * moving reads as "taking forever". With `changed` it plays its arrival once. */
export function Glyph({ tone, changed }: { tone: Tone; changed?: number }) {
	const shape = {
		working: (
			<>
				<circle cx="8" cy="8" r="6" class="ring" fill="none" stroke="currentColor" stroke-width="1.6" />
				<path d="M8 4.5a3.5 3.5 0 0 1 0 7z" fill="currentColor" />
			</>
		),
		needs: (
			<>
				<circle cx="8" cy="8" r="7.25" class="disc" stroke-width="1" />
				<path d="M8 4.4v4.3" class="bang" stroke-width="1.9" stroke-linecap="round" />
				<circle cx="8" cy="11.3" r="1.05" class="dot" />
			</>
		),
		// Stalled: a disc with a pause sign, the colour of a failure: it says it works, but nothing moves.
		stalled: <path fill="currentColor" fill-rule="evenodd" d="M8 1.2a6.8 6.8 0 1 1 0 13.6a6.8 6.8 0 1 1 0-13.6zM5.6 5h1.7v6H5.6zM8.7 5h1.7v6H8.7z" />,
		idle: <circle cx="8" cy="8" r="6" class="ring" fill="none" stroke="currentColor" stroke-width="1.6" />,
		starting: <circle cx="8" cy="8" r="6" class="ring" fill="none" stroke="currentColor" stroke-width="1.6" stroke-dasharray="2.6 2.1" />,
		done: <path fill="currentColor" fill-rule="evenodd" d="M8 1.2a6.8 6.8 0 1 1 0 13.6a6.8 6.8 0 1 1 0-13.6zM6.6 5.6h2.8a1 1 0 0 1 1 1v2.8a1 1 0 0 1-1 1H6.6a1 1 0 0 1-1-1V6.6a1 1 0 0 1 1-1z" />,
		failed: <path fill="currentColor" fill-rule="evenodd" d="M8 1.2a6.8 6.8 0 1 1 0 13.6a6.8 6.8 0 1 1 0-13.6zM9.66 5.14 10.86 6.34 9.2 8 10.86 9.66 9.66 10.86 8 9.2 6.34 10.86 5.14 9.66 6.8 8 5.14 6.34 6.34 5.14 8 6.8z" />,
	}[tone];
	return (
		<svg key={`${tone}${changed ?? ""}`} class={`glyph ${tone}${changed ? " changed" : ""}`} viewBox="0 0 16 16" aria-hidden="true">
			{shape}
		</svg>
	);
}

/** A machine's operating system: its vendor's own logo on a chip (Ubuntu's on its orange, the rest on white, as
 * credential marks sit), Apple's mark in the text colour, a server glyph from a machine too old to say. Its name and
 * version on hover. */
export function OsMark({ os, size = 16 }: { os: HostOs | undefined; size?: number }) {
	if (!os) return Icon.server({ size });
	const logo = osLogo(os);
	if (logo === "apple")
		return (
			<svg class="os-mark os-apple" width={size} height={size} viewBox="0 0 24 24" fill="currentColor" role="img" aria-label={osLabel(os)}>
				<title>{osTitle(os)}</title>
				<path d={APPLE_PATH} />
			</svg>
		);
	return (
		<span class={`os-mark os-chip os-${logo}`} style={{ width: `${size}px`, height: `${size}px` }} role="img" aria-label={osLabel(os)} title={osTitle(os)}>
			<img src={OS_ASSETS[logo].uri} alt="" draggable={false} />
		</span>
	);
}

/** How every sign marks a machine: its OS logo (or a server glyph) where the line's colour plate used to sit. */
export function MachineMark({ os }: { os?: HostOs }) {
	return <span class="line-swatch">{OsMark({ os })}</span>;
}

/** A machine on a sign: its mark and its name, as a line badge. */
export function LineBadge({ name, line, os }: { name: string; line: number; os?: HostOs }) {
	return (
		<span class={`line-badge line-${line % 4}`}>
			<MachineMark os={os} />
			<span class="line-name">{name}</span>
		</span>
	);
}

/** Time in the current status, redrawn only when its label changes. */
export function Elapsed({ since, label }: { since: number | null | undefined; label?: string }) {
	const [now, setNow] = useState(Date.now);
	useEffect(() => {
		const wait = nextChange(since, now);
		if (wait === null) return;
		const t = setTimeout(() => setNow(Date.now()), Math.min(wait + 20, 2 ** 31 - 1));
		return () => clearTimeout(t);
	}, [since, now]);
	const text = elapsed(since, now);
	if (!text) return null;
	return (
		<time class="elapsed" dateTime={new Date(since!).toISOString()} title={label ? `${label} for ${text}` : undefined}>
			{text}
		</time>
	);
}

/** A project: GitHub's mark when this device knows it as a GitHub repository, a plain repository glyph otherwise. */
export function Repo({ label, github, refused }: { label: string; github: boolean; refused?: boolean }) {
	return (
		<span class={`repo${refused ? " refused" : ""}`}>
			{refused ? Icon.alert({ size: 14 }) : github ? <GitHubMark size={13} /> : Icon.repo({ size: 14 })}
			<span class="repo-name">{label}</span>
		</span>
	);
}

/** One stop on its machine's line, outside the list: the agent being set up, or the sandbox being changed.
 * `blank` greys the words until there are some; with `progress` (0 to 1) the line fills down to the stop. */
export function LineStop({ s, line, machine, os, blank, progress }: { s: StopInfo; line: number; machine: string; os?: HostOs; blank?: boolean; progress?: number }) {
	const booting = progress !== undefined;
	return (
		<div class={`line-stop line-${line}${blank ? " blank" : ""}${booting ? " booting" : ""}`} aria-hidden="true">
			<LineBadge name={machine} line={line} os={os} />
			<div class={`stop tone-${s.tone}`}>
				<span class="rail">{booting && <span class="rail-fill" style={{ transform: `scaleY(${progress})` }} />}</span>
				<div class="stop-btn">
					<span class="marker">
						<Glyph tone={s.tone} />
					</span>
					<span class="stop-body">
						<StopFace s={s} />
					</span>
				</div>
			</div>
		</div>
	);
}

/** A shell command, highlighted, with a copy button. */
export function Command({ text }: { text: string }) {
	const [copied, setCopied] = useState(false);
	// A quoted string stays one token, spaces and all.
	const parts = text.split(/("[^"]*"|'[^']*'|\s+)/).filter(Boolean).map((p, i) => {
		if (i === 0) return <span class="tok-cmd">{p}</span>;
		if (/^--?\w/.test(p)) return <span class="tok-flag">{p}</span>;
		if (/^["'<]/.test(p)) return <span class="tok-str">{p}</span>;
		return p;
	});
	return (
		<div class="code">
			<code>{parts}</code>
			<button
				class="icon-btn copy"
				aria-label={copied ? "Copied" : "Copy command"}
				onClick={() => {
					// A plain http page (the LAN app on a phone) has no navigator.clipboard: copy falls back.
					void copy(text).then((ok) => {
						if (!ok) return toast("This browser would not copy. Select the command and copy it.", "bad");
						setCopied(true);
						toast("Copied the command");
						setTimeout(() => setCopied(false), 1500);
					});
				}}
			>
				<span key={copied ? "y" : "n"} class="swap">
					{copied ? <Icon.check size={18} /> : <Icon.copy size={18} />}
				</span>
			</button>
		</div>
	);
}

/** What a stop says about its agent. */
export interface StopInfo {
	tone: Tone;
	state: string;
	/** The prompt, or the command line when there is none. */
	ask: string;
	askIsCommand?: boolean;
	/** The last line its terminal showed. */
	activity?: string | null;
	since?: number | null;
	/** `refused`: an address the form will not accept yet. */
	repos: { label: string; github: boolean; refused?: boolean }[];
	/** Null while the machine has not said which agents it can start. */
	brand: Brand | null;
	kindLabel: string;
	ports?: number[];
}

/** An agent's stop beside its line: what it was asked, what it is doing now, where, and for how long. */
export function StopFace({ s, changed }: { s: StopInfo; changed?: number }) {
	const ports = s.ports ?? [];
	return (
		<>
			<span class="stop-head">
				{s.brand ? <KindTile brand={s.brand} small /> : <span class="kind-tile small pending" aria-hidden="true" />}
				<span class={`stop-ask${s.askIsCommand ? " mono" : ""}`}>{s.ask}</span>
				<Elapsed since={s.since} label={s.state} />
			</span>
			<span class="stop-state">
				<span key={`${s.tone}${changed ?? ""}`} class={`state-word ${s.tone}`}>
					{s.state}
				</span>
				{s.activity && <span class="activity">{s.activity}</span>}
			</span>
			<span class="stop-meta">
				{s.repos.map((r) => (
					<Repo key={r.label} {...r} />
				))}
				<span class="kind">{s.kindLabel}</span>
				{ports.length > 0 && (
					<span class="port-chip" title={ports.map((p) => `:${p}`).join(" ")}>
						{ports.slice(0, 3).map((p) => `:${p}`).join(" ")}
						{ports.length > 3 && ` +${ports.length - 3}`}
					</span>
				)}
			</span>
		</>
	);
}

/** The key that goes with K for the jump palette. */
export const MOD = typeof navigator !== "undefined" && /Mac|iPhone|iPad/.test(navigator.platform) ? "⌘" : "Ctrl";

/** A keyboard shortcut hint. Hidden from screen readers, and on touch screens. */
export function Kbd({ keys }: { keys: string[] }) {
	// One small key hint: symbols run together (⌘K), words keep a space (Ctrl K).
	return (
		<kbd class="kbd" aria-hidden="true">
			{keys.join(keys.every((k) => k.length === 1) ? "" : " ")}
		</kbd>
	);
}

/** True when a key press belongs to a text field, a dropdown or the terminal, not to a shortcut. */
export function typing(t: EventTarget | null): boolean {
	return t instanceof HTMLElement && (t.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(t.tagName) || !!t.closest('.term-host, [role="combobox"], [role="listbox"]'));
}

/** Escape goes back, unless a field or the terminal has the keyboard. */
export function useEscape(onBack: () => void) {
	useEffect(() => {
		const on = (e: KeyboardEvent) => {
			if (e.key === "Escape" && !e.defaultPrevented && !typing(e.target)) onBack();
		};
		window.addEventListener("keydown", on);
		return () => window.removeEventListener("keydown", on);
	}, [onBack]);
}

const reduced = () => typeof matchMedia !== "undefined" && matchMedia("(prefers-reduced-motion: reduce)").matches;

/** Keeps something mounted while it animates out: `closing` is true for `ms` after `open` turns false. */
export function usePresence(open: boolean, ms = 200): { mounted: boolean; closing: boolean } {
	const [mounted, setMounted] = useState(open);
	useEffect(() => {
		if (open) return setMounted(true);
		if (!mounted) return;
		if (reduced()) return setMounted(false);
		const t = setTimeout(() => setMounted(false), ms);
		return () => clearTimeout(t);
	}, [open]);
	return { mounted: open || mounted, closing: !open && mounted };
}

type Toast = { id: number; text: string; tone: "ok" | "bad"; leaving?: boolean };
let toasts: Toast[] = [];
let toastId = 0;
let toastAt: "top" | "bottom" = "bottom";
/** The control the user last pressed or focused: toasts keep clear of it. */
let touched: Element | null = null;
const toastListeners = new Set<() => void>();
const emitToasts = () => toastListeners.forEach((l) => l());

/** The middle of the last touched control in the viewport, or null when it is gone. */
function touchedY(): number | null {
	if (!touched?.isConnected) return null;
	const r = touched.getBoundingClientRect();
	return r.top + r.height / 2;
}

/** A short confirmation, such as "Copied the command", at the screen edge away from the control that caused it. */
export function toast(text: string, tone: "ok" | "bad" = "ok") {
	const id = ++toastId;
	// Toasts already showing keep their edge; a new one joins them there.
	if (!toasts.length) toastAt = toastEdge(touchedY(), typeof innerHeight === "number" ? innerHeight : 0);
	toasts = withToast(toasts, { id, text, tone });
	emitToasts();
	setTimeout(() => {
		toasts = toasts.map((t) => (t.id === id ? { ...t, leaving: true } : t));
		emitToasts();
	}, 2400);
	// Gone once its leaving (250 ms, motion.css) has played.
	setTimeout(() => {
		toasts = toasts.filter((t) => t.id !== id);
		emitToasts();
	}, 2650);
}

/** Where toasts appear. Rendered once, at the root. */
export function Toasts() {
	const [, tick] = useState(0);
	useEffect(() => {
		const l = () => tick((n) => n + 1);
		const touch = (e: Event) => void (touched = e.target instanceof Element ? e.target : null);
		toastListeners.add(l);
		addEventListener("pointerdown", touch, true);
		addEventListener("focusin", touch, true);
		return () => {
			toastListeners.delete(l);
			removeEventListener("pointerdown", touch, true);
			removeEventListener("focusin", touch, true);
		};
	}, []);
	// When one arrives or goes, the others glide to their new places instead of jumping.
	const stack = useListMotion<HTMLDivElement>(toastAt, { glideOnly: true });
	return (
		<div ref={stack} class={`toasts at-${toastAt}`} role="status" aria-live="polite">
			{toasts.map((t) => (
				<p key={t.id} class={`toast ${t.tone}${t.leaving ? " leaving" : ""}`} data-motion-key={t.id}>
					{t.tone === "ok" ? <Icon.check size={16} /> : <Icon.alert size={16} />}
					{t.text}
				</p>
			))}
		</div>
	);
}
