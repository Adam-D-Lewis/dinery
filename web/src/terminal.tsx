import "@xterm/xterm/css/xterm.css";
import { Terminal } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import type { JSX } from "preact";
import { useCallback, useEffect, useMemo, useRef, useState } from "preact/hooks";
import { UserAvatar } from "./avatar-view";
import type { Dine } from "./dine";
import { BareBadge } from "./bare-view";
import { agentHeading, branchOf, childRows, delegateNote, harnessName, lineIndex, offlineText, parentRow, rows, status, subtitle, title, type Row } from "./model";
import { connected, endedCode, exitTitle, GRACE_MS, lastOutput, QUIET_MS, retryDelay, termEnded, termGaveUp, termLink, termNotice, tryLimit, within, type TermNotice } from "./link-state";
import { Button, Icon, Kbd, LineBadge, MOD, toast, useMedia, usePresence } from "./ui";
import { useChanges } from "./motion";
import { Face } from "./avatar-view";
import { chipAvatar } from "./repos";
import { brandOf } from "./brand";
import { openBell, useBellUnread } from "./bell";
import { BootSteps } from "./boot-steps";
import { Dock, openPortPage, PortChip, PortSheet, usePorts } from "./ports-view";
import { ResizeSheet } from "./resize";
import { oomHint } from "./resize-view";
import { Place } from "./term-place";
import type { Term } from "./transport";
import { deviceStore, themes } from "./theme";
import { fitSize, fontFaces, fontStack, loadFaces, measureAdvance, resetSize, SIZE, sizeKey, stepSize, terminalTypes, typeApplier } from "./terminal-type";
import { agentCopy, copy, CopyGesture, isCopyKey, parseOsc52, savedAgentClipboard, screenText } from "./copy";
import { isJumpKey, mayTakeFocus } from "./terminal-focus";
import { attachTouchScroll } from "./touch-scroll";
import { attachTermTouch, type SelBox, type TermTouch } from "./term-touch-view";
import { linkTarget } from "./term-links";
import { goTo } from "./link";
import { desktop } from "./shell";
import { claiming, SharedSize, type Grid } from "./shared-size";
import { act, LifecycleItems, openShell, ShellItem, shellBlocker, StartButton } from "./lifecycle-menu";
import { RenameAgentDialog } from "./rename";
import { resumeOnOpen } from "./lifecycle";
import { crashed } from "./recovery";
import { CheckpointsButton, DownloadFilesButton, FailureLogButton, RecoverButton } from "./recovery-view";
import { canResume, ResumeSheet } from "./resume-view";
import { isShell } from "./shells";
import { AgentHeading, HeaderActions } from "./page-header";
import { ModelSwitch } from "./model-picker";
import { AgentArtifacts } from "./artifact-page";
import { NoticeBar } from "./notice-bar";
import { MemoryValue, PHONE, VitalsReadout, VitalsSheet } from "./vitals-view";
import { AgentPull, AgentPullItem } from "./github";
import { useVoice, VoiceBar, VoiceButton } from "./voice-button";
import { useDictation } from "./dictation-view";
import { VOICE_CONVERSATION } from "./features";
import "./terminal-view.css";
import { browserFull, fullKey, fullScreen, leavesFull } from "./term-full";
import { useOnRouteChange } from "./route-change";
import { DropZone, pickFiles, UploadProgress, useFileDrop } from "./attach";
import { ActionPill } from "./composer";
import { typedPaths, uploadFiles, type Outgoing } from "./files";
import { agentNotices, loadDismissed, shown } from "./notices";
import { KEYS, keyboardUp, PHONE_KEYS, withCtrl } from "./term-keys";

const enc = new TextEncoder();

const ANSI = ["black", "red", "green", "yellow", "blue", "magenta", "cyan", "white"] as const;
const bright = (c: string) => `bright${c[0].toUpperCase()}${c.slice(1)}`;

/** The terminal palette, read from the agent screen's tokens (the --ansi-* family and the term grounds),
 * since xterm paints with concrete colours. `el` sits inside the agent screen. */
function xtermTheme(el: Element) {
	const css = getComputedStyle(el);
	const v = (name: string) => css.getPropertyValue(name).trim();
	return {
		...Object.fromEntries(ANSI.flatMap((c) => [[c, v(`--ansi-${c}`)], [bright(c), v(`--ansi-${bright(c)}`)]])),
		background: v("--term"),
		foreground: v("--term-ink"),
		cursor: v("--amber"),
		cursorAccent: v("--term"),
		// Signal blue at 40%: a hex colour takes a two-digit alpha.
		selectionBackground: `${v("--blue")}66`,
		scrollbarSliderBackground: v("--term-seam"),
		scrollbarSliderHoverBackground: v("--line-strong"),
		scrollbarSliderActiveBackground: v("--ink-4"),
	};
}

/** xterm draws dim text in a half-transparent colour, glyph by glyph, so the
 * slightly overlapping edges of box drawing glyphs show as dashes. Here dim
 * text keeps its opaque colour and the whole run of cells is faded at once.
 * Runs with a background (opacity would fade it too) or an inline true colour
 * are left as xterm draws them. */
const DIM = '.term-host .xterm-rows .xterm-dim:not([class*="xterm-bg-"]):not([style*="color:"])';
const DIM_CSS = [
	`${DIM}{color:var(--term-ink)!important;opacity:.5!important}`,
	...ANSI.flatMap((c, i) => [`${DIM}.xterm-fg-${i}{color:var(--ansi-${c})!important}`, `${DIM}.xterm-fg-${i + 8}{color:var(--ansi-${bright(c)})!important}`]),
].join("");

const DOCK = "dine.dock";

/** The fewest columns a phone's terminal fits, so an agent's lines and status line do not wrap (terminal-type.ts fitSize). */
const PHONE_COLS = 50;
/** The width xterm's fit keeps for its scrollbar, beside the grid. */
const XTERM_SCROLLBAR = 14;
/** How many bytes xterm may have yet to draw before it is given no more. */
const UNDRAWN = 4 << 20;
const COPY_ON_SELECT = "dine.copy-on-select";

/** Whether selecting text copies it at once: a per-device choice, off unless turned on here. */
function savedCopyOnSelect(): boolean {
	try {
		return localStorage.getItem(COPY_ON_SELECT) === "on";
	} catch {
		return false;
	}
}

/** How long an agent's unprompted copy stays on offer. */
const OFFER_MS = 5000;

/** Copies and says so. */
async function copyAndSay(text: string, what = "Copied") {
	if (await copy(text)) toast(what);
	else toast("Could not copy. Use Select text, then copy by hand.", "bad");
}

/** Copy and Select all, over a selection made by touch (or under it, when there is no room above). */
function TouchSelBar({ box, onCopy, onAll }: { box: SelBox; onCopy: () => void; onAll: () => void }) {
	const above = box.top - 52 > 64;
	const top = above ? box.top - 52 : Math.min(box.bottom + 10, innerHeight - 160);
	return (
		<div class="tsel-bar" role="toolbar" aria-label="Selected text" style={{ top: `${top}px`, left: `${(box.left + box.right) / 2}px` }} onTouchStart={(e) => e.stopPropagation()}>
			<button onClick={onCopy}>Copy</button>
			<button onClick={onAll}>Select all</button>
		</div>
	);
}

/** Whether the desk's dock is open: a per-device choice, open unless closed here before. */
function savedDock(): boolean {
	try {
		return localStorage.getItem(DOCK) !== "closed";
	} catch {
		return true;
	}
}

/** 1 larger, -1 smaller, 0 back to the account's size: on this device, in every terminal. */
function changeSize(step: 1 | -1 | 0) {
	const t = terminalTypes();
	if (step === 0) resetSize(t);
	else stepSize(t, step);
}

/** This device's terminal text size and the account's, kept current. */
function useTextSize(): { size: number; base: number } {
	const types = terminalTypes();
	const [, tick] = useState(0);
	useEffect(() => types.subscribe(() => tick((n) => n + 1)), [types]);
	return { size: Math.round(types.get().size), base: Math.round(types.auto().size) };
}

/** Smaller and larger text buttons; `role` makes them menu items in a menu. */
function SizeSteps({ size, cls, role }: { size: number; cls?: string; role?: "menuitem" }) {
	return (
		<>
			<button class={cls} role={role} aria-label="Smaller text" title={`Smaller text (${MOD} -)`} disabled={size <= SIZE.min} onClick={() => changeSize(-1)}>
				<Icon.minus size={16} />
			</button>
			<button class={cls} role={role} aria-label="Larger text" title={`Larger text (${MOD} +)`} disabled={size >= SIZE.max} onClick={() => changeSize(1)}>
				<Icon.plus size={16} />
			</button>
		</>
	);
}

/** The terminal text size on this device, with its steps. Pressing these keeps the menu open. */
function TextSize() {
	const { size, base } = useTextSize();
	return (
		<div class="menu-size" role="group" aria-label="Text size" onClick={(e) => e.stopPropagation()}>
			<Icon.textSize size={16} />
			<span title={size === base ? undefined : `Reset goes back to ${base} px`}>Text size</span>
			<span class="menu-size-steps">
				{size !== base && (
					<button role="menuitem" class="menu-size-reset" aria-label={`Reset text size to ${base} px`} title={`Reset (${MOD} 0)`} onClick={() => changeSize(0)}>
						Reset
					</button>
				)}
				<span class="menu-size-value" aria-live="polite">
					{size} px
				</span>
				<SizeSteps size={size} role="menuitem" />
			</span>
		</div>
	);
}

const MAC = MOD === "⌘";
const FULL_KEY = MAC ? "⌃⌘F" : "F11";

/** The terminal over the whole window: on, and its toggle. Ctrl+Cmd+F (F11 elsewhere) toggles it,
 * Esc outside the terminal leaves, and leaving the agent screen restores the page. */
function useFull(): [boolean, () => void] {
	const [on, setOn] = useState(false);
	const f = useMemo(() => fullScreen(browserFull(), setOn), []);
	useEffect(() => {
		const changed = () => f.changed();
		// Capture phase, so it works while the terminal has the keyboard.
		const keys = (e: KeyboardEvent) => {
			const t = e.target instanceof Element ? e.target : null;
			const go = fullKey(e, MAC) ? f.toggle : f.on() && leavesFull(e, !!t?.closest(".term-host")) && !document.querySelector('[role="dialog"], [role="menu"]') ? f.leave : null;
			if (!go) return;
			e.preventDefault();
			e.stopPropagation();
			go();
		};
		document.addEventListener("fullscreenchange", changed);
		window.addEventListener("keydown", keys, true);
		return () => {
			document.removeEventListener("fullscreenchange", changed);
			window.removeEventListener("keydown", keys, true);
			f.leave();
		};
	}, [f]);
	return [on, f.toggle];
}

/** While `on`, the agent's screen is pinned to what shows above a phone's keyboard: the keyboard shrinks the visual
 * viewport, not the layout one, so a page sized to the window runs on under the keyboard and Safari scrolls it,
 * leaving a gap. --full-h and --full-top carry the visual viewport's height and top (terminal-view.css, composer.css). */
function useFollowKeyboard(on: boolean) {
	useEffect(() => {
		const vv = window.visualViewport;
		if (!on || !vv) return;
		const style = document.documentElement.style;
		const put = () => {
			style.setProperty("--full-h", `${vv.height}px`);
			style.setProperty("--full-top", `${vv.offsetTop}px`);
			// A keyboard is up: the home bar's inset is under it, so nothing keeps clear of it.
			document.documentElement.classList.toggle("kb-up", keyboardUp(vv.height, innerHeight));
		};
		put();
		vv.addEventListener("resize", put);
		vv.addEventListener("scroll", put);
		return () => {
			vv.removeEventListener("resize", put);
			vv.removeEventListener("scroll", put);
			style.removeProperty("--full-h");
			style.removeProperty("--full-top");
		};
	}, [on]);
}

/** Over the terminal's corner in full screen: text size steps and the way out. */
function FullBar({ onLeave }: { onLeave: () => void }) {
	const { size } = useTextSize();
	return (
		<div class="full-bar" role="toolbar" aria-label="Full screen">
			<SizeSteps size={size} cls="icon-btn" />
			<button class="icon-btn" aria-label="Leave full screen" title={`Leave full screen (${FULL_KEY} or Esc)`} onClick={onLeave}>
				<Icon.fullscreenExit size={16} />
			</button>
		</div>
	);
}

/** `onBrowser` opens the sandbox's browser, at `url` when given. */
export function TerminalView({ dine, row, onBack, onSettings, onBrowser, onChanges, onOpen, onOpenOn }: { dine: Dine; row: Row; onBack: () => void; onSettings: () => void; onBrowser: (url?: string) => void; onChanges: () => void; onOpen: (agent: string) => void; onOpenOn: (machine: string, agent: string) => void }) {
	const wide = useMedia("(min-width: 1040px)");
	// The page has no footer at a phone's width: the live CPU and memory readout moves to the top bar.
	const phone = useMedia(PHONE);
	// A touch screen, or a window as narrow as a phone: the message bar takes Return as a new line and gives the box
	// the room while it has the keyboard. With a mouse the terminal still takes keys straight from a click too.
	const touch = useMedia("(hover: none) and (pointer: coarse), (max-width: 760px)");
	/** Ctrl pressed in the key row: the next key typed goes as its control character. */
	const [ctrl, setCtrl] = useState(false);
	const ctrlRef = useRef(false);
	ctrlRef.current = ctrl;
	// Typing a message, or any time on a phone (the terminal takes the keyboard there), pins the screen above the
	// keyboard, as full screen does.
	const pinned = phone;
	useEffect(() => {
		document.documentElement.classList.toggle("term-pinned", pinned);
		return () => document.documentElement.classList.remove("term-pinned");
	}, [pinned]);
	const { ports, news } = usePorts(row);
	const live = ports.filter((p) => p.state !== "closed").length;
	const [dockOpen, setDockOpen] = useState(savedDock);
	const setDock = (open: boolean) => {
		setDockOpen(open);
		try {
			localStorage.setItem(DOCK, open ? "open" : "closed");
		} catch {}
	};
	useEffect(() => {
		if (!wide) return;
		// Capture phase, so it works while the terminal has the keyboard.
		const on = (e: KeyboardEvent) => {
			if (e.key !== "." || !(e.ctrlKey || e.metaKey) || e.altKey || e.shiftKey) return;
			e.preventDefault();
			e.stopPropagation();
			setDock(!dockOpen);
		};
		window.addEventListener("keydown", on, true);
		return () => window.removeEventListener("keydown", on, true);
	}, [wide, dockOpen]);
	const [all, setAll] = useState(false);
	const [full, toggleFull] = useFull();
	useFollowKeyboard(full || pinned);
	/** Toggles full screen and gives the keyboard back to the terminal. */
	const flipFull = () => {
		toggleFull();
		xtermRef.current?.focus();
	};
	// A sandbox that stops leaves nothing to fill the window with: the page comes back.
	useEffect(() => {
		if (full && row.workspace.state !== "running") toggleFull();
	}, [row.workspace.state]);
	const [copyOnSelect, setCopyOnSelect] = useState(savedCopyOnSelect);
	const copyOnSelectRef = useRef(copyOnSelect);
	copyOnSelectRef.current = copyOnSelect;
	const xtermRef = useRef<Terminal | null>(null);
	/** The screen as plain text, shown for selecting by hand (phones, or any time). */
	const [pick, setPick] = useState<string | null>(null);
	/** What an agent sent to the clipboard with no action from the owner: a Copy chip in the header offers it for a few seconds. */
	const [offer, setOffer] = useState<string | null>(null);
	useEffect(() => {
		if (offer === null) return;
		const t = setTimeout(() => setOffer(null), OFFER_MS);
		return () => clearTimeout(t);
	}, [offer]);
	/** Where the right-click Copy button sits, over a selection. */
	const [ctx, setCtx] = useState<{ x: number; y: number; text: string } | null>(null);
	/** Where a touch selection sits, for its Copy toolbar. */
	const [selBox, setSelBox] = useState<SelBox | null>(null);
	const touchSel = useRef<TermTouch | null>(null);
	/** Opens a link from the terminal: a published document's page in the app, the sandbox's own server (localhost) as
	 * its preview, any other web address in the browser (Safari, from the iPhone app). */
	const openLink = useRef((_url: string) => {});
	openLink.current = (url: string) => {
		const to = linkTarget(url, location.origin);
		if (!to) return;
		if (to.kind === "artifact") return goTo({ name: "artifact", id: to.id });
		if (to.kind === "preview") return openPortPage(dine, row, to.port, (why) => toast(why, "bad"));
		if (desktop) return void desktop.openExternal(to.url).catch(() => toast(`Could not open ${to.url}`, "bad"));
		if (!window.open(to.url, "_blank", "noopener,noreferrer")) toast("The browser blocked the new tab. Allow pop-ups for this app.", "bad");
	};
	const copyVisible = () => {
		const x = xtermRef.current;
		if (!x) return;
		const b = x.buffer.active;
		void copyAndSay(screenText(b, b.viewportY, b.viewportY + x.rows), "Copied the visible text");
	};
	const pickSheet = usePresence(pick !== null, 200);
	const pickText = useRef("");
	if (pick !== null) pickText.current = pick;
	const toggleCopyOnSelect = () => {
		const on = !copyOnSelect;
		setCopyOnSelect(on);
		try {
			localStorage.setItem(COPY_ON_SELECT, on ? "on" : "off");
		} catch {}
	};
	const openPick = () => {
		const b = xtermRef.current?.buffer.active;
		if (b) setPick(screenText(b));
	};
	const closeAll = useCallback(() => setAll(false), []);
	const allSheet = usePresence(all, 200);
	const host = useRef<HTMLDivElement>(null);
	const term = useRef<Term | null>(null);
	const reconnect = useRef<() => void>(() => {});
	const [conn, setConn] = useState<"connecting" | "open" | "closed">("connecting");
	/** The exit code the session sent on this screen. */
	const [exitFrame, setExit] = useState<number | null>(null);
	const [error, setError] = useState<string | null>(null);
	/** When the stream went down; null while open or on the first try. */
	const [downSince, setDownSince] = useState<number | null>(null);
	/** The stream has been open on this screen, so a drop is a reconnect, not a first connect. */
	const [opened, setOpened] = useState(false);
	/** It stopped retrying after `MAX_TERM_TRIES` tries that gave nothing. */
	const [gaveUp, setGaveUp] = useState(false);
	const machine = dine.states.get(row.machine.id) ?? { machine: row.machine, ...connected() };
	// With no stream open, dined's status says whether the agent has ended:
	// a lost session (code -1) sends no exit frame, and is no link to retry.
	const exit = conn === "open" ? exitFrame : endedCode(exitFrame, row.agent.status);
	const agentStatus = useRef(row.agent.status);
	agentStatus.current = row.agent.status;
	const notice = termNotice({ open: conn === "open", opened, machine, downSince, now: Date.now(), gaveUp });
	// A sandbox dine paused comes back when its agent is opened.
	useEffect(() => {
		if (resumeOnOpen(row, machine.link)) void act(dine, row, "start", () => {});
	}, [row.machine.id, row.workspace.id, machine.link]);
	const s = status(row);
	const toneChanged = useChanges(s.tone);
	const branch = branchOf(row.workspace);
	const [menu, setMenu] = useState(false);
	// A phone's header keeps Back, the agent and More: the bell, the memory readout and voice are in More.
	const unread = useBellUnread();
	// dine's warnings about the agent (Not pushed, Out of memory, ...): on a phone they are in More.
	const notices = shown(agentNotices(row.agent, row.workspace, Date.now()), loadDismissed(row.agent.id));
	const [noticesOpen, setNoticesOpen] = useState(false);
	const heading = agentHeading(row);
	const [vitals, setVitals] = useState(false);
	const [resize, setResize] = useState(false);
	const [renaming, setRenaming] = useState(false);
	/** The OOM kill whose banner was dismissed, by its time. */
	const resizeSheet = usePresence(resize, 200);
	const [resume, setResume] = useState(false);
	const resumeSheet = usePresence(resume, 200);
	const running = row.workspace.state === "running";
	const line = lineIndex(dine, row.machine.id);
	const screen = useRef<HTMLElement>(null);
	const [upload, setUpload] = useState<{ done: number; total: number } | null>(null);
	const [uploadError, setUploadError] = useState<string | null>(null);
	/** Sends files into the sandbox, then types their paths at the agent's prompt without pressing Enter. */
	const attach = async (files: Outgoing[]) => {
		if (upload) return toast("Wait for the files being added to finish.", "bad");
		setUploadError(null);
		setUpload({ done: 0, total: files.reduce((n, f) => n + f.size, 0) });
		try {
			const sent = await uploadFiles((r) => dine.request(row.machine, r), files, (done, total) => setUpload({ done, total }));
			const r = await dine.request(row.machine, { op: "file_place", workspace: row.workspace.id, files: sent });
			if (r.result === "error") throw new Error(r.message);
			if (r.result !== "placed") throw new Error(`unexpected reply ${r.result}`);
			const t = term.current;
			if (!t) throw new Error("the terminal is not connected; the files are in the sandbox at " + r.paths.join(", "));
			await t.write(enc.encode(typedPaths(r.paths)));
			xtermRef.current?.focus();
			toast(r.paths.length === 1 ? "File added. Its path is typed at the prompt." : `${r.paths.length} files added. Their paths are typed at the prompt.`);
		} catch (e) {
			setUploadError(e instanceof Error ? e.message : String(e));
		} finally {
			setUpload(null);
		}
	};
	const canAttach = running && conn === "open" && exit === null;
	const dragging = useFileDrop(screen, (f) => void attach(f), { paste: true, enabled: canAttach });

	useEffect(() => {
		if (!running) return;
		const types = terminalTypes();
		const xterm = new Terminal({
			// The font, its size and the line height come from the typography
			// choice (terminal-type.ts) before the terminal opens.
			fontWeightBold: "600",
			cursorBlink: false,
			cursorStyle: "bar",
			scrollback: 5000,
			allowProposedApi: false,
			// Agents turn on mouse tracking, so a plain drag goes to them. Shift-drag
			// selects instead, and on a Mac Option-drag does.
			macOptionClickForcesSelection: true,
			theme: xtermTheme(host.current!),
		});
		const fit = new FitAddon();
		xterm.loadAddon(fit);
		xtermRef.current = xterm;
		let current: Term | null = null;
		/** The grid this terminal's box fits, once it is laid out. */
		const own = (): Grid | undefined => {
			const d = fit.proposeDimensions();
			return d && d.cols > 0 && d.rows > 0 ? { cols: d.cols, rows: d.rows } : undefined;
		};
		const size = new SharedSize({
			own,
			grid: (g) => (g.cols !== xterm.cols || g.rows !== xterm.rows) && xterm.resize(g.cols, g.rows),
			send: (g) => void current?.resize(g.cols, g.rows).catch(() => {}),
		});
		// Cmd/Ctrl+C copies a selection; with none, Ctrl+C still reaches the agent as an interrupt.
		xterm.attachCustomKeyEventHandler((e) => {
			// Cmd/Ctrl with + - 0 sizes the terminal's text, not the page.
			const size = sizeKey(e);
			if (size !== null) {
				e.preventDefault();
				changeSize(size);
				return false;
			}
			if (!isCopyKey(e, xterm.getSelection() !== "")) return true;
			void copyAndSay(xterm.getSelection());
			return false;
		});
		// An agent copying to the clipboard (OSC 52): copied at once only when it follows the owner's own
		// selection drag here (Claude Code copies its selection so), else offered on a chip. A key press never counts.
		const hostEl = host.current!;
		const gesture = new CopyGesture();
		const onPress = (e: PointerEvent) => gesture.pointerDown(e.clientX, e.clientY, e.pointerType);
		const onRelease = (e: PointerEvent) => gesture.pointerUp(e.clientX, e.clientY, performance.now(), e.pointerType);
		const onKey = () => gesture.keyDown();
		hostEl.addEventListener("pointerdown", onPress, true);
		hostEl.addEventListener("pointerup", onRelease, true);
		hostEl.addEventListener("keydown", onKey, true);
		const osc = xterm.parser.registerOscHandler(52, (data) => {
			const text = parseOsc52(data);
			if (!text) return true;
			const how = agentCopy(savedAgentClipboard(deviceStore), gesture.since(performance.now()), navigator.userActivation?.isActive);
			// A browser that refuses the write after all gets the chip instead.
			if (how === "copy") void copy(text).then((ok) => (ok ? toast("Copied") : setOffer(text)));
			else if (how === "offer") setOffer(text);
			return true;
		});
		const onUp = () => {
			if (copyOnSelectRef.current && xterm.getSelection() !== "") void copyAndSay(xterm.getSelection());
		};
		// A right press under mouse tracking clears the selection before the menu event, so note it first.
		let held = "";
		const onDown = (e: MouseEvent) => {
			if (e.button === 2) held = xterm.getSelection();
		};
		const onMenu = (e: MouseEvent) => {
			if (!held) return;
			e.preventDefault();
			setCtx({ x: e.clientX, y: e.clientY, text: held });
			held = "";
		};
		hostEl.addEventListener("mousedown", onDown, true);
		hostEl.addEventListener("mouseup", onUp);
		hostEl.addEventListener("contextmenu", onMenu);
		// A pinch sets this device's text size, kept for its next visit (terminal-type.ts).
		const untouch = attachTouchScroll(hostEl, xterm, { size: () => types.get().size, setSize: (n) => stepSize(types, n - types.get().size) });
		touchSel.current = attachTermTouch(hostEl, xterm, { open: (url) => openLink.current(url), onBox: setSelBox });
		/** Puts the keyboard in the terminal, unless the person is in a field, a dialog or the command bar. */
		const takeFocus = () => {
			// A phone's terminal takes the keyboard only from a tap: a focus of its own raises no keyboard on iOS (and
			// would show the key pill with none), and on Android would cover the screen on opening.
			if (matchMedia(PHONE).matches) return;
			if (mayTakeFocus(document.activeElement as HTMLElement | null)) xterm.focus();
		};
		let alive = true;
		// Each try is a session; only the latest one changes the screen.
		let session = 0;
		// Only output proves a stream healthy: one that opens and ends at once
		// (its session is gone) counts as a failed try.
		let link = termLink();
		let exited = false;
		/** A stream opened on this screen before. */
		let everOpen = false;
		const place = new Place();
		/** The bytes xterm has yet to draw. */
		let undrawn = 0;
		const draw = (data: Uint8Array) => {
			undrawn += data.length;
			xterm.write(data, () => void (undrawn -= data.length));
		};
		let retry: ReturnType<typeof setTimeout> | undefined;

		/** Attaches, and when the stream ends without the agent exiting, tries again with backoff. */
		const connect = async () => {
			const me = ++session;
			clearTimeout(retry);
			setConn("connecting");
			setError(null);
			try {
				const at = own() ?? { cols: xterm.cols, rows: xterm.rows };
				const opening = dine.attach(row.machine, row.agent.id, at.cols, at.rows, place.at);
				// The first open of this screen may take as long as it needs; re-opens are bounded.
				const t = await (everOpen ? within(opening, tryLimit(link.failures)) : opening);
				if (!alive || me !== session) return void t.close().catch(() => {});
				// Until now what was typed went to the stream before it. The last of it may still be on its way.
				const before = current;
				setTimeout(() => void before?.close().catch(() => {}), 1000);
				current = claiming(t, size);
				term.current = current;
				// Attaching takes the terminal; a size this box took while the attach was on its way follows it.
				size.opened();
				size.claim();
				everOpen = true;
				exited = false;
				place.opened();
				setConn("open");
				setExit(null);
				setOpened(true);
				takeFocus();
				for (;;) {
					const ev = await t.next();
					if (!ev) break;
					// Another stream takes over. What is typed goes to this one until then, and gets through only while it is read.
					if (!alive || me !== session) continue;
					if (link.failures > 0 || link.downSince !== null) {
						link = termLink();
						setDownSince(null);
					}
					// What came before a new size, or a clear, is drawn before it. And xterm throws output away when it is
					// 50 MB behind, as in a tab out of view, which hardly draws: it gets no more until it has caught up.
					if (ev.kind === "at" || ev.kind === "resize" || undrawn > UNDRAWN) {
						await new Promise<void>((r) => xterm.write(new Uint8Array(0), r));
						if (!alive || me !== session) continue;
					}
					// The old screen stays up until the first of its scrollback is here, so a re-attach never flashes blank.
					if (place.heard(ev)) xterm.reset();
					if (ev.kind === "data" || ev.kind === "at") draw(ev.data);
					else if (ev.kind === "resize" && ev.cols && ev.rows) size.heard({ cols: ev.cols, rows: ev.rows });
					else if (ev.kind === "exit") {
						exited = true;
						setExit(ev.code);
					}
				}
			} catch (e) {
				if (me === session) setError(e instanceof Error ? e.message : String(e));
			}
			if (!alive || me !== session) return;
			setConn("closed");
			if (exited || agentStatus.current.state === "exited") return;
			link = termEnded(link, Date.now());
			setDownSince(link.downSince);
			if (termGaveUp(link)) return setGaveUp(true);
			retry = setTimeout(() => void connect(), retryDelay(link.failures - 1));
		};
		/** Attaches again now, with a fresh count of tries. */
		const again = () => {
			link = termLink();
			setGaveUp(false);
			void connect();
		};
		reconnect.current = again;
		const input = xterm.onData((d) => {
			if (ctrlRef.current) {
				d = withCtrl(d);
				setCtrl(false);
			}
			void current?.write(enc.encode(d)).catch(() => {});
		});
		const binary = xterm.onBinary((d) => void current?.write(Uint8Array.from(d, (c) => c.charCodeAt(0))).catch(() => {}));
		const resize = () => size.claim();
		const apply = typeApplier(xterm, {
			load: loadFaces,
			advance: measureAdvance,
			ligatures: (on) => hostEl.classList.toggle("lig-off", !on),
			// Before it opens there is no grid to fit yet.
			refit: () => xterm.element && resize(),
		});
		/** On a phone, the size that fits PHONE_COLS columns across this terminal caps the text size; elsewhere nothing does. */
		const fitPhone = () => {
			if (!matchMedia(PHONE).matches) return types.setFit(null);
			const width = parseFloat(getComputedStyle(hostEl).width) - XTERM_SCROLLBAR;
			types.setFit(fitSize(width, measureAdvance(fontStack(types.get().font)), PHONE_COLS));
		};
		// It opens only once the chosen font has loaded, so the glyph xterm
		// measures to size its grid is the font's own, and the phone's fit is measured with it.
		void loadFaces(fontFaces(types.get().font))
			.catch(() => {})
			.then(() => {
				if (alive) fitPhone();
				return apply(types.get());
			})
			.then(() => {
				if (!alive) return;
				xterm.open(host.current!);
				// On a touch screen wider than a phone a tap on the terminal does not bring up the keyboard for raw keys: the
				// message box takes the typing. A hardware keyboard still types straight in. On a phone the terminal takes
				// the typing itself, as Claude Code's own remote view, Termius and Blink do: its prompt is the input.
				if (matchMedia("(hover: none) and (pointer: coarse)").matches && !matchMedia(PHONE).matches) xterm.textarea?.setAttribute("inputmode", "none");
				// Focusing this terminal takes the PTY from another viewer of the agent.
				xterm.textarea?.addEventListener("focus", resize);
				size.claim();
				takeFocus();
				void connect();
			});
		// Every open terminal takes a new choice at once.
		const unType = types.subscribe(() => void apply(types.get()));
		const ro = new ResizeObserver(() => {
			fitPhone();
			resize();
		});
		ro.observe(host.current!);
		const onVisible = () => {
			if (document.visibilityState !== "visible") return;
			takeFocus();
			again();
		};
		document.addEventListener("visibilitychange", onVisible);
		addEventListener("focus", takeFocus);
		// Coming back to this window, or touching the terminal, takes the PTY too.
		addEventListener("focus", resize);
		hostEl.addEventListener("pointerdown", resize, true);
		// I, from anywhere on the page but a field, jumps back into the terminal.
		const onJump = (e: KeyboardEvent) => {
			if (!isJumpKey(e, e.target instanceof HTMLElement ? e.target : null)) return;
			e.preventDefault();
			xterm.focus();
		};
		addEventListener("keydown", onJump);
		// xterm keeps the colours it was given: read the tokens again when the theme changes.
		const unTheme = themes().subscribe(() => void (xterm.options.theme = xtermTheme(host.current!)));
		return () => {
			alive = false;
			types.setFit(null);
			clearTimeout(retry);
			unTheme();
			unType();
			osc.dispose();
			hostEl.removeEventListener("pointerdown", onPress, true);
			hostEl.removeEventListener("pointerup", onRelease, true);
			hostEl.removeEventListener("keydown", onKey, true);
			hostEl.removeEventListener("mousedown", onDown, true);
			hostEl.removeEventListener("mouseup", onUp);
			hostEl.removeEventListener("contextmenu", onMenu);
			untouch();
			touchSel.current?.dispose();
			touchSel.current = null;
			setSelBox(null);
			xtermRef.current = null;
			ro.disconnect();
			input.dispose();
			binary.dispose();
			document.removeEventListener("visibilitychange", onVisible);
			removeEventListener("focus", takeFocus);
			removeEventListener("focus", resize);
			hostEl.removeEventListener("pointerdown", resize, true);
			removeEventListener("keydown", onJump);
			void current?.close().catch(() => {});
			xterm.dispose();
		};
	}, [row.machine.id, row.agent.id, running]);

	// Redraw when a drop outlasts the quiet time (it reads as reconnecting) and the grace (a disconnect).
	const [, tick] = useState(0);
	useEffect(() => {
		if (downSince === null) return;
		const ts = [QUIET_MS, GRACE_MS].map((after) => setTimeout(() => tick((n) => n + 1), Math.max(0, downSince + after - Date.now())));
		return () => ts.forEach(clearTimeout);
	}, [downSince]);
	// Its machine answers again: attach now rather than at the next backoff step.
	const back = machine.link === "online" && !machine.reconnecting;
	useEffect(() => {
		if (back && conn === "closed" && exit === null) reconnect.current();
	}, [back]);
	// An ended agent runs again (Restart agent, or dine's watchdog): attach to it.
	const endedNow = row.agent.status.state === "exited";
	useEffect(() => {
		if (!endedNow && conn === "closed") reconnect.current();
	}, [endedNow]);
	// dine started the agent again (its status changed): try again on its own.
	useEffect(() => {
		if (gaveUp) reconnect.current();
	}, [row.agent.since]);

	// Every menu and sheet here closes when the app moves to another page (route-change.ts).
	useOnRouteChange(() => {
		setMenu(false);
		setAll(false);
		setNoticesOpen(false);
		setVitals(false);
		setResize(false);
		setResume(false);
		setPick(null);
	});
	const sheet = usePresence(menu, 200);
	useEffect(() => {
		if (!menu) return;
		const on = (e: KeyboardEvent) => {
			if (e.key === "Escape") {
				e.preventDefault();
				setMenu(false);
			}
		};
		window.addEventListener("keydown", on);
		return () => window.removeEventListener("keydown", on);
	}, [menu]);
	const send = (k: string) => {
		setCtrl(false);
		void term.current?.write(enc.encode(k)).catch(() => {});
	};
	// One microphone, in the pill under the terminal: what is said is typed at the agent's prompt. The spoken
	// conversation is off (features.ts).
	const mic = useDictation(dine, row.machine);
	/** Types dictated words at the agent's prompt as they are heard; `done`: the keyboard goes back to the terminal. */
	const typeAtPrompt = (keys: string, done: boolean) => {
		if (keys) void term.current?.write(enc.encode(keys)).catch(() => {});
		if (done) xtermRef.current?.focus();
	};
	const voice = useVoice(dine, row, () => {
		const b = xtermRef.current?.buffer.active;
		return b ? screenText(b) : "";
	}, send);

	return (
		<main class={`term-screen tone-${s.tone}`} ref={screen}>
			<AgentHeading brand={brandOf(row.agent.harness)} title={heading.title} tone={s.tone} state={s.text} changed={toneChanged}>
				{heading.repo && (
					<span class="term-sub-item">
						{heading.repo.owner && <Face image={chipAvatar(`https://github.com/${heading.repo.label}`, [], 32)} email={heading.repo.owner} size={14} lazy />}
						<span class="term-sub-text">{heading.repo.label}</span>
					</span>
				)}
				{branch && (
					<span class="term-sub-item">
						<Icon.branch size={12} />
						<span class="term-sub-text">{branch}</span>
					</span>
				)}
				<span class="term-sub-item term-machine">
					<Icon.server size={12} />
					{row.machine.name}
				</span>
				{row.agent.harness.kind !== "command" && !row.sandbox && (
					<span class="term-sub-item term-model">
						<ModelSwitch dine={dine} row={row} />
					</span>
				)}
			</AgentHeading>
			<HeaderActions>
				{/* What needs a look shows here when there is something: warnings, and ports where no side panel lists them. */}
				{!phone && running && exit === null && <NoticeBar dine={dine} row={row} onMoreMemory={() => setResize(true)} compact />}
				{!phone && !wide && running && <PortChip ports={ports} onAll={() => setAll(true)} />}
				{/* Voice shows while it is on, with its stop and its voice; it starts from More. */}
				{VOICE_CONVERSATION && running && !phone && voice.state !== null && <VoiceButton v={voice} dine={dine} row={row} />}
				<button class="icon-btn" aria-label="More" aria-expanded={menu} onClick={() => setMenu(!menu)}>
					<Icon.more />
				</button>
				{offer !== null && (
					<button
						type="button"
						class="bar-offer"
						aria-label="Copy what the agent sent"
						title={offer.length > 80 ? `${offer.slice(0, 80)}...` : offer}
						onClick={() => {
							void copyAndSay(offer);
							setOffer(null);
						}}
					>
						<Icon.clipboard size={14} />
						Copy
					</button>
				)}
			</HeaderActions>
			<span class={`term-line line-${line}`} aria-hidden="true">
				{s.tone === "working" && <span class="pulse" />}
			</span>
			{sheet.mounted && (
				<div class={`menu-wrap${sheet.closing ? " closing" : ""}`}>
					<div class="menu-scrim" onClick={() => setMenu(false)} />
					<div class="menu" role="menu" onClick={() => setMenu(false)}>
						<span class="sheet-grab" aria-hidden="true" />
						{phone && (
							<>
								{notices.length > 0 && (
									<button role="menuitem" onClick={() => setNoticesOpen(true)}>
										<Icon.alert size={16} />
										<span>
											{notices[0].title}
											{notices.length > 1 && <small>and {notices.length - 1} more</small>}
										</span>
									</button>
								)}
								<AgentPullItem dine={dine} row={row} />
								{running && live > 0 && (
									<button role="menuitem" onClick={() => setAll(true)}>
										<Icon.globe size={16} />
										<span>Ports</span>
										<span class="menu-count">{live} open</span>
									</button>
								)}
								<button role="menuitem" onClick={openBell}>
									<Icon.bell size={16} />
									<span>Notifications</span>
									{unread > 0 && <span class="menu-count">{unread > 99 ? "99+" : unread}</span>}
								</button>
								{running && (
									<button role="menuitem" onClick={() => setVitals(true)}>
										<Icon.gauge size={16} />
										<span>CPU and memory</span>
										<MemoryValue dine={dine} row={row} />
									</button>
								)}
							</>
						)}
						{VOICE_CONVERSATION && running && !isShell(row.agent.harness) && (
							<button role="menuitem" onClick={voice.toggle}>
								<Icon.mic size={16} />
								<span>{voice.state !== null ? "Stop talking to the agent" : "Talk to the agent"}</span>
							</button>
						)}
						<p class="menu-group" role="presentation">Work</p>
						{!row.sandbox && !isShell(row.agent.harness) && (
							<button role="menuitem" onClick={() => setRenaming(true)} title="A name of your own, in place of its first message">
								<Icon.pencil size={16} />
								<span>Rename</span>
							</button>
						)}
						<button role="menuitem" onClick={onChanges} title="Diffs, commits and what is pushed">
							<Icon.branch size={16} />
							<span>Changes</span>
						</button>
						<button role="menuitem" onClick={() => onBrowser()} title="Watch and click the sandbox's Chrome">
							<Icon.globe size={16} />
							<span>Browser</span>
						</button>
						<ShellItem dine={dine} row={row} onOpen={onOpen} />
						{running && (
							<button role="menuitem" onClick={openPick} title="Pick text from the terminal to copy">
								<Icon.copy size={16} />
								<span>Select and copy text</span>
							</button>
						)}
						{running && (
							<button role="menuitem" onClick={copyVisible} title="Copy what the terminal shows now">
								<Icon.copy size={16} />
								<span>Copy visible text</span>
							</button>
						)}
						{canResume(row) && (
							<button role="menuitem" onClick={() => setResume(true)} title="Download its code and Claude Code session to continue there">
								<Icon.monitor size={16} />
								<span>Resume on my computer</span>
							</button>
						)}
						<p class="menu-group" role="presentation">Sandbox</p>
						<button role="menuitem" onClick={() => setResize(true)} title="CPUs, memory and disk, live when it can">
							<Icon.gauge size={16} />
							<span>Resize</span>
						</button>
						<button role="menuitem" onClick={onSettings} title="Network, access, folders and resources">
							<Icon.sliders size={16} />
							<span>Sandbox settings</span>
						</button>
						<p class="menu-group" role="presentation">View</p>
						{running && wide && (
							<button role="menuitemcheckbox" aria-checked={dockOpen} class="menu-toggle" onClick={() => setDock(!dockOpen)} title={`Changes, browser and ports beside the terminal (${MOD}+.)`}>
								<Icon.panel size={16} />
								<span>Side panel</span>
								{!dockOpen && live > 0 && <span class="menu-count">{live}</span>}
								<i class="switch" aria-hidden="true" />
							</button>
						)}
						{running && (
							<button role="menuitem" onClick={flipFull} title={phone ? undefined : FULL_KEY}>
								<Icon.fullscreen size={16} />
								<span>Full screen</span>
							</button>
						)}
						<TextSize />
						<button role="menuitemcheckbox" aria-checked={copyOnSelect} class="menu-toggle" onClick={(e) => (e.stopPropagation(), toggleCopyOnSelect())} title="Copy text the moment you select it. Shift-drag selects while an agent uses the mouse; on a Mac, Option-drag.">
							<Icon.copy size={16} />
							<span>Copy on select</span>
							<i class="switch" aria-hidden="true" />
						</button>
						<p class="menu-group" role="presentation">Stop</p>
						<LifecycleItems dine={dine} row={row} onDeleted={onBack} />
					</div>
				</div>
			)}
			{!running && (
				<div class="boot-wrap">
					<BootSteps detail={row.workspace.detail} state={row.workspace.state} paused={row.workspace.paused ? status(row).text : undefined} />
					{row.workspace.state === "stopped" && (
						<div class="boot-actions">
							<StartButton dine={dine} row={row} primary>
								Start sandbox
							</StartButton>
							<DownloadFilesButton dine={dine} row={row} />
						</div>
					)}
					{row.workspace.state === "failed" && (
						<div class="boot-actions">
							<RecoverButton dine={dine} row={row} primary />
							<DownloadFilesButton dine={dine} row={row} />
							<CheckpointsButton dine={dine} row={row} />
							<FailureLogButton dine={dine} row={row} />
							<Button onClick={onSettings} icon={Icon.sliders}>
								Sandbox settings
							</Button>
							<Button class="btn-quiet" onClick={onBack} icon={Icon.back}>
								All agents
							</Button>
						</div>
					)}
				</div>
			)}
			<style>{DIM_CSS}</style>
			<div class="term-body">
				<div class="term-main">
					<div class="term-stage">
						<div class="term-host" ref={host} data-testid="terminal" />
						{VOICE_CONVERSATION && <VoiceBar v={voice} />}
						{full && running && <FullBar onLeave={flipFull} />}
						<DropZone show={dragging} title="Drop to add to the sandbox" detail="Their paths are typed at the agent's prompt" />
						{upload && (
							<div class="term-banner term-upload" role="status">
								<UploadProgress done={upload.done} total={upload.total} label="Adding files to the sandbox" />
							</div>
						)}
						{uploadError !== null && !upload && (
							<div class="term-banner bad" role="alert">
								<span class="term-banner-icon">
									<Icon.alert size={18} />
								</span>
								<span>
									<strong>Could not add the files</strong>
									{uploadError}
								</span>
								<span class="term-banner-actions">
									<Button class="btn-quiet" onClick={() => setUploadError(null)}>
										Dismiss
									</Button>
								</span>
							</div>
						)}
						{pickSheet.mounted && <SelectText text={pickText.current} closing={pickSheet.closing} onClose={() => setPick(null)} />}
						{running && conn !== "open" && <TermState log={<FailureLogButton dine={dine} row={row} />} recovery={crashed(row.agent) ? <><RecoverButton dine={dine} row={row} primary label="Restart agent" /><CheckpointsButton dine={dine} row={row} /></> : null} shellButton={isShell(row.agent.harness) ? null : <OpenShellButton dine={dine} row={row} onOpen={onOpen} />} last={lastOutput(xtermRef.current ? screenText(xtermRef.current.buffer.active) : "", row.agent.activity)} note={row.agent.note ?? null} notice={notice} offline={machine.link === "offline" ? offlineText(row.machine.name, machine.offlineSince, Date.now()) : null} exit={exit} stopped={!!row.agent.stopped} shell={isShell(row.agent.harness)} error={error} onBack={onBack} memoryMib={row.workspace.policy.memory_mib} onResize={() => setResize(true)} onChanges={onChanges} onReconnect={() => reconnect.current()} />}
					</div>
					{running && exit === null && (
						<div class="term-dock-row">
					{phone ? (
						// Pressing a key keeps the keyboard up: the focus stays in the terminal.
						<nav class="keys keys-phone" aria-label="Terminal keys" onPointerDown={(e) => (e.target as Element).closest("button") && e.preventDefault()}>
							{full && <FullBar onLeave={flipFull} />}
							{PHONE_KEYS.map(([label, name, seq]) =>
								seq === null ? (
									<button key={name} aria-label={name} aria-pressed={ctrl} class="key-mod" onClick={() => setCtrl(!ctrl)}>
										{label}
									</button>
								) : (
									<button key={name} aria-label={name} class={name === "Enter" ? "key-enter" : undefined} onClick={() => send(seq)}>
										{label}
									</button>
								),
							)}
						</nav>
					) : (
						<nav class="keys" aria-label="Terminal keys">
							{full && <FullBar onLeave={flipFull} />}
							{KEYS.map(([label, name, seq]) => (
								<button key={name} aria-label={name} class={name === "Control C" ? "key-ctrl" : name === "Enter" ? "key-enter" : undefined} onClick={() => send(seq)}>
									{label}
								</button>
							))}
						</nav>
					)}
							<ActionPill
								mic={isShell(row.agent.harness) ? null : mic}
								actions={[
									...(canAttach ? [{ label: "Add files", icon: Icon.attach, disabled: !!upload, run: () => pickFiles((f) => void attach(f)) }] : []),
									{ label: "Select and copy text", icon: Icon.copy, run: openPick },
								]}
								type={typeAtPrompt}
							/>
						</div>
					)}
				</div>
				{running && wide && dockOpen && <Dock dine={dine} row={row} ports={ports} onBrowser={onBrowser} onClose={() => setDock(false)} />}
			</div>
			<footer class="term-foot">
				<span class="foot-item">
					<Icon.terminal size={14} />
					{harnessName(row.agent)}
				</span>
				<BareBadge of={row.workspace} />
				<AgentArtifacts dine={dine} machine={row.machine.id} workspace={row.workspace.id} />
				{row.agent.started_by && (
					<span class="foot-item">
						<UserAvatar dine={dine} email={row.agent.started_by} size={16} />
						Started by {row.agent.started_by}
					</span>
				)}
				<Lineage row={row} all={rows(dine)} onOpenOn={onOpenOn} />
				<AgentPull dine={dine} row={row} />
				{running && !phone && <VitalsReadout dine={dine} row={row} place="foot" />}
				{running && (
					<span class="foot-item foot-jump" aria-hidden="true">
						<Kbd keys={["I"]} />
						to type in the terminal
					</span>
				)}
			</footer>
			{selBox && <TouchSelBar box={selBox} onCopy={() => {
				const text = xtermRef.current?.getSelection() ?? "";
				touchSel.current?.clear();
				void copyAndSay(text);
			}} onAll={() => touchSel.current?.selectAll()} />}
			{ctx && (
				<div class="sel-scrim" onClick={() => setCtx(null)} onContextMenu={(e) => (e.preventDefault(), setCtx(null))}>
					<button
						class="sel-pop"
						style={{ left: `${Math.min(ctx.x, innerWidth - 120)}px`, top: `${Math.min(ctx.y, innerHeight - 56)}px` }}
						onClick={() => {
							void copyAndSay(ctx.text);
							setCtx(null);
						}}
					>
						<Icon.copy size={16} />
						Copy
					</button>
				</div>
			)}
			{noticesOpen && notices.length > 0 && (
				<div class="notice-sheet">
					<div class="notice-scrim" onClick={() => setNoticesOpen(false)} />
					<NoticeBar dine={dine} row={row} onMoreMemory={() => (setNoticesOpen(false), setResize(true))} expanded />
				</div>
			)}
			{vitals && <VitalsSheet dine={dine} row={row} onClose={() => setVitals(false)} />}
			{resizeSheet.mounted && <ResizeSheet dine={dine} row={row} onClose={() => setResize(false)} closing={resizeSheet.closing} />}
			{renaming && <RenameAgentDialog dine={dine} row={row} onClose={() => setRenaming(false)} />}
			{resumeSheet.mounted && <ResumeSheet dine={dine} row={row} onClose={() => setResume(false)} closing={resumeSheet.closing} />}
			{allSheet.mounted && !wide && <PortSheet dine={dine} row={row} ports={ports} onBrowser={onBrowser} onClose={closeAll} closing={allSheet.closing} />}
			<p class="visually-hidden" aria-live="polite">
				{news}
			</p>
		</main>
	);
}

/** Which agent started this sandbox with `dine new`, and the sandboxes this one started; each opens its agent. */
function Lineage({ row, all, onOpenOn }: { row: Row; all: Row[]; onOpenOn: (machine: string, agent: string) => void }) {
	const p = row.workspace.parent;
	const parent = parentRow(all, row);
	const children = childRows(all, row);
	const link = (r: Row) => (
		<button key={`${r.machine.id}/${r.agent.id}`} class="foot-link" title={`${subtitle(r)}, ${status(r).text}, ${r.machine.name}`} onClick={() => onOpenOn(r.machine.id, r.agent.id)}>
			{title(r)}
		</button>
	);
	return (
		<>
			<span class="foot-item">{delegateNote(row)}</span>
			{p && <span class="foot-item">Started by agent {parent ? link(parent) : p.agent}</span>}
			{children.length > 0 && (
				<span class="foot-item foot-children">
					Started {children.length === 1 ? "1 agent" : `${children.length} agents`}: {children.map(link)}
				</span>
			)}
		</>
	);
}

/** The screen and scrollback as plain text the browser can select with its own handles, with a Copy button.
 * Copy takes what is selected, or everything when nothing is. */
function SelectText({ text, closing, onClose }: { text: string; closing: boolean; onClose: () => void }) {
	const body = useRef<HTMLPreElement>(null);
	const last = useRef("");
	useEffect(() => {
		const el = body.current!;
		el.scrollTop = el.scrollHeight;
		// A press on a button can drop the selection before its click lands: keep the last one made here.
		const on = () => {
			const sel = getSelection();
			if (sel && !sel.isCollapsed && el.contains(sel.anchorNode)) last.current = sel.toString();
		};
		const esc = (e: KeyboardEvent) => e.key === "Escape" && onClose();
		document.addEventListener("selectionchange", on);
		window.addEventListener("keydown", esc);
		return () => {
			document.removeEventListener("selectionchange", on);
			window.removeEventListener("keydown", esc);
		};
	}, []);
	return (
		<div class={`term-pick${closing ? " closing" : ""}`} role="dialog" aria-label="Select text">
			<header>
				<p>Select text, then Copy. With no selection, Copy takes it all.</p>
				<Button onClick={() => void copyAndSay(last.current || text, last.current ? "Copied the selection" : "Copied the whole screen")} icon={Icon.copy}>
					Copy
				</Button>
				<Button class="btn-quiet" onClick={onClose} icon={Icon.check}>
					Done
				</Button>
			</header>
			<pre ref={body} tabIndex={0}>
				{text}
			</pre>
		</div>
	);
}

/** What the terminal says while it connects, after the agent exits, or when the link drops.
 * It floats over the terminal, so the terminal never changes size under it. */
function TermState({ notice, offline, exit, stopped, shell, error, memoryMib, onResize, onBack, onChanges, onReconnect, recovery, shellButton, last, note, log }: { recovery: JSX.Element | null; shellButton: JSX.Element | null; last: string | null; note: string | null; memoryMib: number; onResize: () => void; notice: TermNotice; offline: string | null; exit: number | null; stopped: boolean; shell: boolean; error: string | null; onBack: () => void; onChanges: () => void; onReconnect: () => void; log: JSX.Element }) {
	if (exit === null && notice === "none") return null;
	if (exit === null && notice === "failed")
		return (
			<div class="term-banner bad" key="failed" role="alert">
				<span class="term-banner-icon">
					<Icon.alert size={18} />
				</span>
				<span>
					<strong>The terminal cannot connect</strong>
					{error ?? "Its stream kept ending before anything arrived."} dine stopped retrying; Retry tries again now.
				</span>
				<span class="term-banner-actions">
					<Button onClick={onReconnect} icon={Icon.refresh}>
						Retry
					</Button>
					{log}
				</span>
			</div>
		);
	if (exit === null && notice === "reconnecting")
		return (
			<p class="term-reconnecting" key="reconnecting" role="status">
				<span class="spinner" aria-hidden="true" />
				Reconnecting
			</p>
		);
	if (exit === null && notice === "connecting")
		return (
			<p class="term-banner" key="connecting">
				<span class="spinner" aria-hidden="true" />
				<span>
					<strong>Connecting</strong>
					Through the encrypted relay
				</span>
			</p>
		);
	if (exit !== null) {
		const ok = exit === 0 || stopped;
		const oom = !ok && !shell ? oomHint(exit, memoryMib) : null;
		return (
			<div class={`term-banner ${ok ? "ok" : "bad"}`} key="exit" role="status">
				<span class="term-banner-icon">{stopped ? <Icon.stop size={18} /> : ok ? <Icon.check size={18} /> : <Icon.alert size={18} />}</span>
				<span>
					<strong>{oom ? oom.title : exitTitle({ code: exit, stopped, shell })}</strong>
					{note ?? (oom ? oom.detail : ok ? "Its work stays in the sandbox." : last ? "What it printed last:" : "Scroll up to see what it printed last.")}
					{!ok && last && <code class="term-last">{last}</code>}
				</span>
				<span class="term-banner-actions">
					{recovery}
					{!ok && shellButton}
					{oom && (
						<Button onClick={onResize} icon={Icon.gauge}>
							Resize
						</Button>
					)}
					<Button onClick={onChanges} icon={Icon.branch}>
						Changes
					</Button>
					<Button class="btn-quiet" onClick={onBack} icon={Icon.back}>
						All agents
					</Button>
				</span>
			</div>
		);
	}
	return (
		<div class="term-banner bad" key="closed" role="status">
			<span class="term-banner-icon">
				<Icon.unplugged size={18} />
			</span>
			<span>
				<strong>Disconnected</strong>
				{offline ?? `${error ?? "The link to the machine dropped."} dine keeps trying.`}
			</span>
			<span class="term-banner-actions">
				<Button onClick={onReconnect} icon={Icon.refresh}>
					Reconnect
				</Button>
			</span>
		</div>
	);
}

/** Opens a login shell in the sandbox, to look around after the agent ended. */
function OpenShellButton({ dine, row, onOpen }: { dine: Dine; row: Row; onOpen: (agent: string) => void }) {
	const blocked = shellBlocker(dine, row);
	return (
		<Button disabled={blocked !== null} title={blocked ?? undefined} icon={Icon.terminal} onClick={() => void openShell(dine, row, onOpen)}>
			Open shell
		</Button>
	);
}
