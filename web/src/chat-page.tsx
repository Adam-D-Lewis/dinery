// /chat: the owner's conversation with their orchestrator agent (docs/design/orchestrator.md), a page of the app's
// shell like Agents. The page's bar names the orchestrator as an agent's page does (logo tile, title and state, its
// model and the account it signs in with); under it the messages (the owner's on the right, the orchestrator's on the
// left as Markdown with a card for each agent it names, dine's notes small, proposal cards that only the owner's tap
// acts on) and the text box
// (chat-composer.tsx). One long poll keeps it live; a send that never reached the control plane waits and goes again.
// The first-run setup picks the agent and the account it signs in with.

import { Fragment, render } from "preact";
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "preact/hooks";
import type { Dine } from "./dine";
import { Button, CredIcon, Glyph, Icon, KindTile, toast } from "./ui";
import { goTo, Link } from "./link";
import { AgentHeading } from "./page-header";
import { ModelSwitch } from "./model-picker";
import { renderMarkdown } from "./markdown";
import { agentFor, presetName } from "./presets";
import { AgentField, usePresets } from "./agent-fields";
import { appLink, approve, connectionNote, sendOutcome, strayLink, cardOf, mergeItems, settleSent, signInAccounts, switchAccount, typingOf, workspaceOfAgent, type Fleet, type Part, type Sent } from "./chat-model";
import { fileLabel, splitFiles, suggestionOf, timeBreaks, unseenCount, welcomeOf } from "./chat-compose";
import { ChatComposer, type ComposerAction } from "./chat-composer";
import { Chevron, Combobox, type Option } from "./combobox";
import { useCreds } from "./cred-name";
import { credLabel } from "./cred-identity";
import { TagBadges } from "./tag-badges";
import { agentHeading, rows, stateTone, status, type Row } from "./model";
import { AgentCard, AgentState } from "./agent-chip";
import { useChanges } from "./motion";
import { brandOf } from "./brand";
import { useMe } from "./use-me";
import { useAvatar } from "./avatar-view";
import { copy } from "./copy";
import { ownerZone, showTime } from "./schedules-view";
import type { ChatItem, CredInfo, Decision, Harness, MachineInfo, Orchestrator, PresetInfo, Response } from "./types";
import "./chat.css";

const WAIT_MS = 25_000;
/** Each message sent from this page, numbered, so its bubble can go when it fails. */
let sends = 0;
const RETRY_MAX_MS = 15_000;

/** The fleet as the app itself lists it: proposal cards name sandboxes and machines from this, never from the orchestrator. */
function fleetOf(dine: Dine): Fleet {
	const states = [...dine.states.values()];
	return {
		places: states.flatMap((s) => s.workspaces.map((workspace) => ({ machine: s.machine, workspace }))),
		machines: states.map((s) => s.machine),
		controlPlane: dine.fleetMachine()?.machine,
	};
}

const errorOf = (e: unknown) => (e instanceof Error ? e.message : String(e));
const harnessLabel = (h: Harness) => (h.kind === "command" ? "Command" : presetName(h.kind === "preset" ? h.id : h.kind));

/** The chat's items and its orchestrator, kept live by one long poll to the control plane. */
function useChat(dine: Dine, cp: MachineInfo | undefined) {
	const [items, setItems] = useState<ChatItem[]>([]);
	const [orch, setOrch] = useState<Orchestrator | undefined>(undefined);
	const [loaded, setLoaded] = useState(false);
	const [error, setError] = useState<string | null>(null);
	// When the control plane stopped answering (a restart, a self-update), and how many times it came back.
	const [failingSince, setFailingSince] = useState<number | null>(null);
	const [back, setBack] = useState(0);
	const [sent, setSent] = useState<Sending[]>([]);
	const [kick, setKick] = useState(0);
	const shown = useRef<ChatItem[]>([]);
	const after = useRef(0);
	useEffect(() => {
		if (!cp) return;
		let stop = false;
		void (async () => {
			let fails = 0;
			let first = true;
			while (!stop) {
				let r: Response;
				try {
					// The first look answers at once; after it, each waits for something new.
					r = await dine.request(cp, { op: "chat_get", after: after.current, wait_ms: first ? null : WAIT_MS });
				} catch (e) {
					r = { result: "error", message: errorOf(e) };
				}
				if (stop) return;
				if (r.result === "chat") {
					const before = shown.current;
					shown.current = mergeItems(before, r.items);
					after.current = r.rev;
					setItems(shown.current);
					setSent((s) => settleSent(s, before, r.items));
					setOrch(r.orchestrator);
					setLoaded(true);
					setError(null);
					if (fails > 0) setBack((b) => b + 1);
					setFailingSince(null);
					fails = 0;
					first = false;
					continue;
				}
				setError(r.result === "error" ? r.message : `Unexpected reply: ${r.result}`);
				if (fails === 0) setFailingSince(Date.now());
				fails++;
				await new Promise((ok) => setTimeout(ok, Math.min(1000 * 2 ** (fails - 1), RETRY_MAX_MS)));
			}
		})();
		return () => {
			stop = true;
		};
	}, [cp?.id, kick]);
	return { items, orch, loaded, error, failingSince, back, sent, setSent, refresh: () => setKick((k) => k + 1) };
}

/** A message sent from this page that no poll has brought back yet; `error` once the machine refused it, `again`
 * while it waits for the machine to answer to go again. */
interface Sending extends Sent {
	error?: string;
	again?: boolean;
}

const isTalk = (i: ChatItem) => i.from !== "dine" || !!i.proposal;

/** /chat. */
export function ChatPage({ dine }: { dine: Dine }) {
	const st = dine.fleetMachine();
	const cp = st?.machine;
	const chat = useChat(dine, cp);
	const fleet = fleetOf(dine);
	const typing = typingOf(chat.orch);
	const me = useMe(dine, cp);
	const avatar = useAvatar(dine);
	const page = useRef<HTMLElement>(null);
	const dock = useRef<HTMLDivElement>(null);
	const attach = useRef<(() => void) | null>(null);
	const fill = useRef<((text: string) => void) | null>(null);
	// Items already there when the page opened appear at once; each that arrives after rises in, once.
	const firstSeen = useRef<number>(Number.POSITIVE_INFINITY);
	if (chat.loaded && firstSeen.current === Number.POSITIVE_INFINITY) firstSeen.current = chat.items.at(-1)?.id ?? 0;
	// Before the first word the box sits in the middle of the empty page, under a welcome; after it, at the foot.
	const empty = !chat.items.some(isTalk) && chat.sent.length === 0;

	// The messages scroll in their own pane under the page's head, which stays, as a chat app's does. They follow new
	// ones while the owner is at the foot; when they scrolled up to read, the button back down counts what arrived.
	const pane = useRef<HTMLDivElement>(null);
	const [atFoot, setAtFoot] = useState(true);
	const following = useRef(true);
	following.current = atFoot;
	const seen = useRef(0);
	const lastId = chat.items.at(-1)?.id ?? 0;
	const toFoot = (smooth: boolean) => {
		const el = pane.current;
		if (el) el.scrollTo({ top: el.scrollHeight, behavior: smooth && !reducedMotion() ? "smooth" : "instant" });
	};
	const onScroll = () => {
		const el = pane.current;
		if (el) setAtFoot(el.scrollHeight - el.scrollTop - el.clientHeight < 80);
	};
	useLayoutEffect(() => {
		if (atFoot) {
			toFoot(false);
			seen.current = lastId;
		}
	}, [chat.items, chat.sent, typing, chat.loaded, empty]);
	useEffect(() => {
		if (atFoot) seen.current = lastId;
	}, [atFoot]);
	// What grows after it is drawn (an agent's card, a picture) keeps the foot in view too.
	useEffect(() => {
		const el = pane.current;
		if (!el || typeof ResizeObserver === "undefined") return;
		const watch = new ResizeObserver(() => following.current && toFoot(false));
		// The pane itself too: the head above it can grow (the account, once known) and take its room.
		watch.observe(el);
		for (const c of el.children) watch.observe(c);
		return () => watch.disconnect();
	}, [empty, chat.loaded]);

	// The machine is back: what never reached it goes now, once its first answer took back what did arrive.
	useEffect(() => {
		if (!cp || chat.back === 0) return;
		for (const m of chat.sent.filter((x) => x.again)) {
			chat.setSent((s) => s.map((x) => (x.key === m.key ? { key: x.key, text: x.text } : x)));
			void dine.request(cp, { op: "chat_send", text: m.text }).then(
				(r) => r.result === "error" && chat.setSent((s) => s.map((x) => (x.key === m.key ? { ...x, error: r.message } : x))),
				() => chat.setSent((s) => s.map((x) => (x.key === m.key ? { ...x, again: true } : x))),
			);
		}
	}, [chat.back]);
	// The line about the connection appears on its own after a while, without a new message to redraw the page.
	const [, tick] = useState(0);
	useEffect(() => {
		if (chat.failingSince === null) return;
		const t = setTimeout(() => tick((n) => n + 1), 21_000);
		return () => clearTimeout(t);
	}, [chat.failingSince]);

	// The box slides from the middle to the foot when the first message goes.
	const dockTop = useRef<number | null>(null);
	const wasEmpty = useRef(empty);
	useLayoutEffect(() => {
		const el = dock.current;
		if (!el) return;
		const top = el.getBoundingClientRect().top;
		if (wasEmpty.current && !empty && dockTop.current !== null && !reducedMotion()) el.animate([{ transform: `translateY(${dockTop.current - top}px)` }, { transform: "none" }], { duration: 280, easing: "cubic-bezier(0.2, 0.8, 0.2, 1)" });
		wasEmpty.current = empty;
		dockTop.current = top;
	});

	if (!cp)
		return (
			<main class="chat">
				<p class="chat-quiet">Waiting for your machines to answer.</p>
			</main>
		);
	if (!chat.loaded)
		return (
			<main class="chat">
				<p class={`chat-quiet${chat.error ? "" : " is-loading"}`}>{chat.error ? `The chat could not be read: ${chat.error}` : "Loading the chat."}</p>
			</main>
		);
	if (!chat.orch) return <Start dine={dine} cp={cp} onStarted={chat.refresh} />;
	const orch = chat.orch;

	const deliver = async (key: number, text: string) => {
		let r: Response | { thrown: unknown };
		try {
			r = await dine.request(cp, { op: "chat_send", text });
		} catch (e) {
			r = { thrown: e };
		}
		const out = sendOutcome(r);
		// Refused: the bubble stays, marked, with Retry. Not reached: it waits, quietly, and goes when the machine is back.
		if (out.kind !== "sent") chat.setSent((s) => s.map((x) => (x.key === key ? (out.kind === "refused" ? { ...x, error: out.message } : { ...x, again: true }) : x)));
	};
	const send = (text: string) => {
		const key = ++sends;
		setAtFoot(true);
		chat.setSent((s) => [...s, { key, text }]);
		void deliver(key, text);
	};
	const retry = (m: Sending) => {
		chat.setSent((s) => s.map((x) => (x.key === m.key ? { key: x.key, text: x.text } : x)));
		void deliver(m.key, m.text);
	};
	// The control plane not answering for a while (a restart): said in the head, quietly, and by each message that waits.
	const away = connectionNote(chat.failingSince, Date.now(), cp.name);
	const stop = async () => {
		const r = await dine.request(cp, { op: "interrupt", agent: orch.agent }).catch((e) => ({ result: "error" as const, message: errorOf(e) }));
		if (r.result === "error") toast(`Could not stop it: ${r.message}`, "bad");
	};

	// The owner's agents, the orchestrator's own left out: what "@" names and what the empty box suggests about.
	const all = rows(dine);
	const mine = all.find((r) => r.workspace.orchestrator && r.machine.id === cp.id && r.agent.id === orch.agent);
	const theirs = all.filter((r) => !r.workspace.orchestrator && !r.sandbox);
	const find = (machine: string, agent: string) => all.find((r) => r.machine.id === machine && r.agent.id === agent);
	const tones = theirs.map((r) => status(r).tone);
	const suggestion = suggestionOf({ needs: tones.filter((t) => t === "needs" || t === "stalled").length, working: tones.filter((t) => t === "working").length });
	// As the agents table names each: its state's mark, its title, its id; its logo tile before them.
	const agents: Option[] = theirs.map((r) => ({ value: r.agent.id, label: agentHeading(r).title, detail: `${r.workspace.name} on ${r.machine.name}`, tag: r.agent.id }));
	const leadOf = (id: string) => {
		const r = theirs.find((x) => x.agent.id === id);
		return r ? <KindTile brand={brandOf(r.agent.harness)} small /> : null;
	};
	const trailOf = (id: string) => {
		const r = theirs.find((x) => x.agent.id === id);
		return r ? <AgentState r={r} /> : null;
	};
	const working = orch.state === "running" && orch.status.state === "working";
	const actions: ComposerAction[] = [
		{ id: "attach", label: "Attach files", detail: "With your next message", icon: Icon.attach, run: () => attach.current?.() },
		{ id: "status", label: "Ask for status", detail: "What every agent is doing", icon: Icon.list, run: () => send("status?") },
		// Offered only while it works: there is nothing to stop otherwise.
		...(working ? [{ id: "stop", label: "Stop its turn", detail: "Esc in the empty box", icon: Icon.stop, run: () => void stop() }] : []),
		{ id: "agents", label: "Open all agents", detail: "The agents list", icon: Icon.bot, run: () => goTo({ name: "list" }) },
		{ id: "new", label: "New agent", detail: "Start one yourself", icon: Icon.plus, run: () => goTo({ name: "new" }) },
	];
	const breaks = timeBreaks(chat.items.filter(isTalk));
	const unseen = atFoot ? 0 : unseenCount(chat.items, seen.current);
	const now = Math.floor(Date.now() / 1000);

	return (
		<main class={`chat${empty ? " is-empty" : ""}`} ref={page}>
			<OrchestratorHead dine={dine} cp={cp} orch={orch} row={mine} away={away} />
			{empty ? (
				<div class="chat-welcome">
					<h2>{welcomeOf(avatar?.login ?? me?.email?.split("@")[0] ?? null, new Date().getHours())}</h2>
					<p class="sub">Ask about your agents or have it start new ones.</p>
				</div>
			) : (
				<div class="chat-scroll" ref={pane} onScroll={onScroll}>
					<div class="chat-col" role="log" aria-label="Chat with your orchestrator">
						{chat.items.filter(isTalk).map((i) => (
							<Fragment key={i.id}>
								{breaks.has(i.id) && (
									<p class="chat-time">
										<time dateTime={new Date(i.at_ms).toISOString()}>{showTime(Math.floor(i.at_ms / 1000), ownerZone(), now)}</time>
									</p>
								)}
								<div class={i.id > firstSeen.current ? "chat-new" : undefined}>
									<ChatRow dine={dine} cp={cp} item={i} fleet={fleet} find={find} away={away} />
								</div>
							</Fragment>
						))}
						{chat.sent.map((m: Sending) => (
							<OwnerMessage
								key={`s${m.key}`}
								text={m.text}
								state={
									m.error || m.again
										? { error: m.error ?? `reconnecting to ${cp.name}.`, waiting: !m.error, retry: () => retry(m), drop: () => chat.setSent((s) => s.filter((x) => x.key !== m.key)) }
										: "sending"
								}
							/>
						))}
						{/* The working line is the log's last row: the same air above it as between messages. */}
						{typing && (
							<div class="chat-row from-orchestrator">
								<div class="chat-typing" role="status" aria-label={`Your orchestrator: ${typing}`}>
									<span class={`ag-state ${orch.status.state === "needs_input" ? "needs" : "working"}`} aria-hidden="true">
										<Glyph tone={orch.status.state === "needs_input" ? "needs" : "working"} />
										<span>{orch.status.state === "needs_input" ? "Waits for input" : "Working"}</span>
									</span>
									{orch.activity?.trim() && (
										<span class="ag-act" aria-hidden="true">
											{typing}
										</span>
									)}
								</div>
							</div>
						)}
					</div>
				</div>
			)}
			<div class="chat-dock" ref={dock}>
				{/* In the dock's own row, over nothing: what arrived while the owner read further up, and the way down. */}
				{!atFoot && !empty && (
					<div class="chat-jump-row">
						<Button class="chat-jump" icon={Icon.sortDown} title="Go to the latest message" onClick={() => toFoot(true)}>
							{unseen > 0 ? `${unseen} new` : "Latest"}
						</Button>
					</div>
				)}
				<ChatComposer dine={dine} cp={cp} workspace={workspaceOfAgent(orch.agent)} agents={agents} leadOf={leadOf} trailOf={trailOf} examples={empty ? EXAMPLES : undefined} away={away !== null} actions={actions} working={working} suggestion={suggestion} dropOn={page} onSend={send} onStop={() => void stop()} attachRef={attach} fillRef={fill} />
			</div>
		</main>
	);
}

const reducedMotion = () => matchMedia("(prefers-reduced-motion: reduce)").matches;

/** What an empty chat offers to start from: each puts its words in the box, to send as they are or change first. */
const EXAMPLES = [
	{ label: "What needs me?", text: "What is waiting for me across my agents, most urgent first?", icon: () => <Glyph tone="needs" /> },
	{ label: "Status of everything", text: "status?", icon: Icon.list },
	{ label: "Start an agent", text: "Start an agent on https://github.com/example/app to fix the failing tests, push to a branch, not main.", icon: Icon.bot },
];

/** The owner's words in a bubble, with the files they attached as chips above them. */
/** A message of the owner's that did not go: refused by the machine (`error`, why), or not reached (`waiting`: it
 * goes again by itself once the machine answers). Either way it stays, said so, with Retry and Remove. */
type NotSent = { error: string; waiting?: boolean; retry: () => void; drop: () => void };

function OwnerMessage({ text, state }: { text: string; state?: "sending" | NotSent }) {
	const m = splitFiles(text);
	const failed = typeof state === "object" ? state : null;
	return (
		<div class={`chat-row from-owner${state === "sending" ? " is-sending" : ""}${failed ? " is-failed" : ""}`}>
			<div class="chat-own">
				{/* Files above the words, as they sat in the box. */}
				{m.files.length > 0 && (
					<ul class="chat-sent-files" aria-label="Attached files">
						{m.files.map((f) => (
							<li key={f}>
								<Icon.attach size={14} />
								<span>{fileLabel(f)}</span>
							</li>
						))}
					</ul>
				)}
				{m.text && <div class="chat-bubble">{m.text}</div>}
				{failed && (
					<div class={`chat-failed${failed.waiting ? " is-waiting" : ""}`} role="alert">
						<p>
							<Icon.alert size={14} />
							<span>{failed.waiting ? `Not sent yet: ${failed.error}` : `Not sent: ${failed.error}`}</span>
						</p>
						<div class="chat-failed-actions">
							<Button icon={Icon.refresh} title="Send it again now" onClick={failed.retry} aria-label="Retry sending">
								Retry
							</Button>
							<Button icon={Icon.trash} title="Remove" onClick={failed.drop} aria-label="Remove this message">
								Remove
							</Button>
						</div>
					</div>
				)}
			</div>
		</div>
	);
}

/** One item: a message, a note from dine, or a proposal card. */
function ChatRow({ dine, cp, item, fleet, find, away }: { dine: Dine; cp: MachineInfo; item: ChatItem; fleet: Fleet; find: FindRow; away: string | null }) {
	if (item.proposal) return <ProposalCard dine={dine} cp={cp} item={item} fleet={fleet} away={away} />;
	if (item.from === "dine")
		return (
			<div class="chat-row from-dine">
				<p class="chat-system">{item.text}</p>
			</div>
		);
	if (item.from === "owner") return <OwnerMessage text={item.text} />;
	return (
		<div class="chat-row from-orchestrator">
			<div class="chat-said">
				<Answer text={item.text} find={find} />
				<CopyButton text={item.text} />
			</div>
		</div>
	);
}

/** Copies an answer's Markdown, as the big chat apps offer under each answer. */
function CopyButton({ text }: { text: string }) {
	const [done, setDone] = useState(false);
	useEffect(() => {
		if (!done) return;
		const t = setTimeout(() => setDone(false), 1500);
		return () => clearTimeout(t);
	}, [done]);
	return (
		<div class="chat-tools">
			<button type="button" class="icon-btn chat-copy" aria-label={done ? "Copied" : "Copy this answer"} title={done ? "Copied" : "Copy"} onClick={() => void copy(text).then(setDone)}>
				{done ? <Icon.check size={15} /> : <Icon.copy size={15} />}
			</button>
		</div>
	);
}

/**
 * `html` with links into the app other than an agent's page shown as their text (chat-model's strayLink), and every
 * image not inline shown as its alt text: an image from an address would tell that address the owner read this. Done
 * in an inert template, so nothing loads before it is cleaned.
 */
function inertHtml(html: string): string {
	const t = document.createElement("template");
	t.innerHTML = html;
	for (const a of [...t.content.querySelectorAll("a[href]")]) {
		if (strayLink(a.getAttribute("href") ?? "", location.origin)) a.replaceWith(document.createTextNode(a.textContent ?? ""));
	}
	for (const img of [...t.content.querySelectorAll("img")]) {
		if (!/^data:image\//i.test(img.getAttribute("src") ?? "")) img.replaceWith(document.createTextNode(img.getAttribute("alt") ?? ""));
	}
	return t.innerHTML;
}

type FindRow = (machine: string, agent: string) => Row | undefined;

/**
 * The orchestrator's words as Markdown (the app's sanitising renderer and its Markdown style). An agent it links to
 * keeps its words, and gets the agent's card (its logo tile, title and state, as the agents table has them, kept live)
 * under the paragraph or list item that names it: a block of its own, never inside the sentence. One the app does not
 * list keeps its words as a link that opens the page.
 */
function Answer({ text, find }: { text: string; find: FindRow }) {
	const html = useMemo(() => inertHtml(renderMarkdown(text)), [text]);
	const box = useRef<HTMLDivElement>(null);
	const spots = useRef<{ words: HTMLElement; card: HTMLElement | null; machine: string; agent: string; text: string }[]>([]);
	useLayoutEffect(() => {
		const root = box.current;
		if (!root) return;
		const made: typeof spots.current = [];
		// Per block: the agents carded under it, and its last card, so the next goes after it.
		const under = new Map<Element, { keys: Set<string>; last: Element }>();
		for (const a of [...root.querySelectorAll("a[href]")]) {
			const path = appLink(a.getAttribute("href"));
			const m = path ? /^\/a\/([^/]+)\/([^/]+)$/.exec(path) : null;
			if (!m) continue;
			const machine = decodeURIComponent(m[1]);
			const agent = decodeURIComponent(m[2]);
			const words = document.createElement("span");
			a.replaceWith(words);
			const block = words.closest("li, td, th, blockquote, p, h1, h2, h3, h4, h5, h6") ?? words;
			const at = under.get(block) ?? { keys: new Set<string>(), last: block };
			under.set(block, at);
			let card: HTMLElement | null = null;
			if (!at.keys.has(`${machine}/${agent}`)) {
				at.keys.add(`${machine}/${agent}`);
				card = document.createElement("div");
				card.className = "agent-card-spot";
				// Inside a list item or a cell, at its end; after a paragraph or heading.
				if (at.last === block && block.matches("li, td, th, blockquote")) block.append(card);
				else at.last.after(card);
				at.last = card;
			}
			made.push({ words, card, machine, agent, text: a.textContent ?? "" });
		}
		spots.current = made;
		return () =>
			made.forEach((s) => {
				render(null, s.words);
				if (s.card) render(null, s.card);
			});
	}, [html]);
	useLayoutEffect(() => {
		for (const s of spots.current) {
			const r = find(s.machine, s.agent);
			render(
				r ? (
					<>{s.text}</>
				) : (
					<Link to={{ name: "agent", machine: s.machine, agent: s.agent }} class="link">
						{s.text}
					</Link>
				),
				s.words,
			);
			if (s.card) render(r ? <AgentCard r={r} /> : null, s.card);
		}
	});
	return <div class="run-answer chat-answer" ref={box} dangerouslySetInnerHTML={{ __html: html }} />;
}

/** A card's sentence: fixed words as text, the proposal's own values set apart. */
function Sentence({ parts }: { parts: Part[] }) {
	return (
		<>
			{parts.map((p, i) =>
				typeof p === "string" ? (
					p
				) : "value" in p ? (
					<code key={i} class={`chat-val${p.value.length <= 24 && !/\s/.test(p.value) ? " is-short" : ""}`}>
						{p.value}
					</code>
				) : (
					<span key={i} class="chat-name">
						{/* A name breaks before or after it, never at its own hyphens. */}
						{p.name.replace(/-/g, "\u2011")}
					</span>
				),
			)}
		</>
	);
}

function decisionWords(d: Decision | undefined): { text: string; tone: string } | null {
	switch (d?.state) {
		case undefined:
		case "pending":
			return null;
		case "approved":
			return { text: "Approved. Sending it now.", tone: "run" };
		case "declined":
			return { text: "Declined.", tone: "quiet" };
		case "expired":
			return { text: "Expired: nobody answered it within a day.", tone: "quiet" };
		case "done":
			return d.ok ? { text: `Done. ${d.text}`, tone: "ok" } : { text: `Failed: ${d.text}`, tone: "bad" };
	}
}

/** A proposal, shown from its fields alone; Approve sends its request with the owner's own rights. */
/** `away`: the control plane is not answering, so a decision could not be claimed: the buttons wait, saying why. */
function ProposalCard({ dine, cp, item, fleet, away }: { dine: Dine; cp: MachineInfo; item: ChatItem; fleet: Fleet; away: string | null }) {
	const p = item.proposal!;
	const card = cardOf(p, fleet);
	const [busy, setBusy] = useState<"approve" | "decline" | null>(null);
	const [error, setError] = useState<string | null>(null);
	const pending = (item.decision?.state ?? "pending") === "pending";
	const state = decisionWords(item.decision);
	const decide = async (yes: boolean) => {
		setBusy(yes ? "approve" : "decline");
		setError(null);
		let failed: string | null;
		try {
			if (yes) failed = await approve(item.id, p, fleetOf(dine), { chatRequest: (req) => dine.request(cp, req), send: (m, req) => dine.request(m, req) });
			else {
				const r = await dine.request(cp, { op: "chat_decide", id: item.id, approve: false });
				failed = r.result === "error" ? r.message : null;
			}
		} catch (e) {
			failed = errorOf(e);
		}
		// Done, the buttons stay off until the poll brings the decision. Refused, they come back: the machine claims a proposal only once.
		setError(failed);
		if (failed) setBusy(null);
	};
	return (
		<div class="chat-row from-orchestrator">
			<article class={`chat-card${pending ? " is-pending" : ""}${p.kind === "remove" ? " is-danger" : ""}`} aria-label="Proposal">
				<p class="chat-card-kicker">
					{pending && <Glyph tone="needs" />}
					{pending ? "Needs your approval" : "Proposal"}
				</p>
				<p class="chat-card-title">
					<Sentence parts={card.title} />
				</p>
				{card.where && <p class="chat-card-where">{card.where}</p>}
				{card.block?.kind === "code" && <pre class="chat-card-code">{card.block.text}</pre>}
				{card.screen && (
					<details class="chat-card-prompt" open>
						<summary>What its screen showed when this was asked, as dine read it</summary>
						<pre>{card.screen}</pre>
					</details>
				)}
				{card.block?.kind === "prompt" && (
					<details class="chat-card-prompt" open>
						<summary>The prompt it starts with</summary>
						<pre>{card.block.text}</pre>
					</details>
				)}
				{item.text && (
					<p class="chat-card-why">
						<span>Its reason, in its own words:</span> {item.text}
					</p>
				)}
				{pending ? (
					<div class="chat-card-actions">
						<Button class="btn-primary" busy={busy === "approve"} disabled={busy !== null || away !== null} why={away} onClick={() => void decide(true)}>
							Approve
						</Button>
						<Button busy={busy === "decline"} disabled={busy !== null || away !== null} why={away} onClick={() => void decide(false)}>
							Decline
						</Button>
					</div>
				) : (
					state && <p class={`chat-card-state tone-${state.tone}`}>{state.text}</p>
				)}
				{error && (
					<p class="chat-card-error" role="alert">
						{error}
					</p>
				)}
			</article>
		</div>
	);
}

/** The agent preset a harness runs. */
const presetOf = (h: Harness) => (h.kind === "preset" ? h.id : h.kind);

const ACCOUNT = "dine.chat.account";

/** The account last picked for the orchestrator on this device, per agent preset. */
function rememberedAccount(preset: string): string | null {
	try {
		return localStorage.getItem(`${ACCOUNT}.${preset}`);
	} catch {
		return null;
	}
}

function rememberAccount(preset: string, id: string | null) {
	try {
		if (id) localStorage.setItem(`${ACCOUNT}.${preset}`, id);
		else localStorage.removeItem(`${ACCOUNT}.${preset}`);
	} catch {}
}

const accountId = (c: CredInfo) => c.id ?? c.name;

/** The stored accounts that sign the control plane's preset `preset` in, once the machine has listed them. */
function useAccounts(dine: Dine, cp: MachineInfo, preset: PresetInfo | undefined): CredInfo[] {
	const creds = useCreds(dine, cp, dine.states.get(cp.id)?.link === "online");
	return signInAccounts(preset, creds);
}

/** The orchestrator in the page's bar, as an agent's page names its agent (AgentHeading): its logo tile, its title (a
 * link to its terminal) and state, and under them its harness, its model and the account it signs in with, each
 * switched in place. */
function OrchestratorHead({ dine, cp, orch, row, away }: { dine: Dine; cp: MachineInfo; orch: Orchestrator; row: Row | undefined; away: string | null }) {
	const { preset } = usePresets(dine, dine.states.get(cp.id), presetOf(orch.harness));
	const accounts = useAccounts(dine, cp, preset);
	const held = row?.workspace.policy.credentials ?? orch.credentials ?? [];
	const current = accounts.find((c) => held.includes(accountId(c)));
	const [busy, setBusy] = useState(false);
	const name = harnessLabel(orch.harness);
	const change = async (to: string) => {
		const workspace = row?.workspace.id ?? workspaceOfAgent(orch.agent);
		setBusy(true);
		try {
			for (const c of switchAccount(held, accounts, to)) {
				const r = await dine.request(cp, { op: "update_policy", workspace, change: c });
				if (r.result === "error") throw new Error(r.message);
			}
			rememberAccount(presetOf(orch.harness), to);
			const picked = accounts.find((c) => accountId(c) === to);
			toast(`It now signs in as ${picked ? credLabel(picked).title : to}. It restarts and picks up where it was.`);
		} catch (e) {
			toast(`Could not change its account: ${errorOf(e)}`, "bad");
		}
		setBusy(false);
	};
	// Its row with the state as the chat last heard it; none while the control plane does not answer.
	const live = !away && row ? { ...row, agent: { ...row.agent, status: orch.status } } : null;
	// Reconnecting, the app's word, while the control plane does not answer.
	const tone = live ? stateTone(live) : "starting";
	const changed = useChanges(tone);
	return (
		<AgentHeading
			brand={brandOf(orch.harness)}
			tone={tone}
			changed={changed}
			state={away ? "Reconnecting" : live ? status(live).text : "Connecting"}
			title={
				<Link to={{ name: "agent", machine: cp.id, agent: orch.agent }} class="chat-orch-link" label={`Your orchestrator, ${name}: open its terminal`}>
					Orchestrator
				</Link>
			}
		>
			<span class="term-sub-item chat-orch-harness">{name}</span>
			{row && (
				<span class="term-sub-item term-model">
					<ModelSwitch dine={dine} row={row} />
				</span>
			)}
			<span class="term-sub-item chat-account-item">
				{accounts.length > 0 ? (
					<Combobox
						class="mp-switch chat-account"
						label="The account it signs in with"
						value={current ? accountId(current) : ""}
						disabled={busy}
						options={accounts.map((c) => ({ value: accountId(c), label: credLabel(c).title, detail: accountId(c), badges: c.tags }))}
						onChange={(v) => void change(v)}
					>
						{/* As the model switch beside it draws its choice (model-picker.tsx Chosen): a 12px mark, the name, the
						    dropdown's chevron. A phone has room for the account's short name: its tag, else its id. */}
						<span class="mp-chosen">
							<Icon.key size={12} />
							<span class="chat-account-name">{current ? credLabel(current).title : "No account"}</span>
							<span class="chat-account-short">{current ? (current.tags?.[0] ?? accountId(current)) : "None"}</span>
							<Chevron />
						</span>
					</Combobox>
				) : (
					<span class="chat-account is-none" title="It signs in inside its terminal">
						<Icon.key size={12} />
						No stored account
					</span>
				)}
			</span>
		</AgentHeading>
	);
}

/** No orchestrator yet: the New agent form's own fields, the agent it runs and the account it signs in with (never
 * picked for the owner), and Start in the action bar. */
function Start({ dine, cp, onStarted }: { dine: Dine; cp: MachineInfo; onStarted: () => void }) {
	const [want, setWant] = useState("claude");
	const { presets, preset } = usePresets(dine, dine.states.get(cp.id), want);
	// It runs an agent preset, never a command line.
	const choices = presets && presets.filter((p) => p.id !== "command");
	const chosen = preset?.id === "command" ? choices?.find((p) => p.ready) : preset;
	const accounts = useAccounts(dine, cp, chosen);
	// undefined: not picked yet; null: no stored account, it signs in inside its terminal.
	const [pick, setPick] = useState<string | null | undefined>(undefined);
	const remembered = chosen ? rememberedAccount(chosen.id) : null;
	const account = pick === undefined ? (accounts.some((c) => accountId(c) === remembered) ? remembered : undefined) : pick !== null && !accounts.some((c) => accountId(c) === pick) ? undefined : pick;
	const [busy, setBusy] = useState(false);
	const [error, setError] = useState<string | null>(null);
	const blocker = !chosen ? "This machine cannot start any agent yet." : account === undefined ? "Pick the account it signs in with." : null;
	const start = async (e: Event) => {
		e.preventDefault();
		if (!chosen || account === undefined) return;
		setBusy(true);
		setError(null);
		const { harness } = agentFor(chosen, "", "");
		try {
			const r = await dine.request(cp, { op: "chat_start", harness, ...(account ? { credential: account } : {}) });
			if (r.result === "created") {
				rememberAccount(chosen.id, account);
				onStarted();
			} else setError(r.result === "error" ? r.message : `Unexpected reply: ${r.result}`);
		} catch (e) {
			setError(errorOf(e));
		}
		setBusy(false);
	};
	const named = accounts.find((c) => accountId(c) === account);
	return (
		<div class="screen">
			<form class="content form chat-setup" id="chat-setup" onSubmit={(e) => void start(e)}>
				{/* Headed as New agent is: the form's own question, on a phone too. */}
				<div class="na-head">
					<h1>Set up your orchestrator</h1>
				</div>
				<p class="lead">One agent that runs your other agents for you. It starts them with a good prompt, watches them, tells you what they did and answers "status?". Anything that deletes work, gives out a credential or answers another agent waits for your approval here.</p>
				<AgentField
					presets={choices}
					preset={chosen}
					machineName={cp.name}
					onPick={(id) => {
						setWant(id);
						setPick(undefined);
					}}
					command=""
					onCommand={() => {}}
				/>
				<div class="field">
					<span class="label" id="account-label">
						<Icon.key size={14} />
						Account
					</span>
					<div class="choices chat-accounts" role="group" aria-labelledby="account-label" style={{ "--accounts": Math.min(3, accounts.length + 1) }}>
						{accounts.map((c) => (
							<button type="button" key={accountId(c)} class="choice" aria-pressed={account === accountId(c)} onClick={() => setPick(accountId(c))}>
								<span class="kind-tile">
									<CredIcon c={c} size={20} />
								</span>
								<span class="choice-text">
									<strong class="chat-acct-name">{credLabel(c).title}</strong>
									<span class="chat-acct-sub">
										{/* Its id only when its name does not already say it. */}
										{!credLabel(c).title.toLowerCase().includes(accountId(c).toLowerCase()) && <span class="mono">{accountId(c)}</span>}
										<TagBadges tags={c.tags} />
									</span>
								</span>
								<span class="choice-check" aria-hidden="true">
									<Icon.check size={14} />
								</span>
							</button>
						))}
						<button type="button" class="choice" aria-pressed={account === null} onClick={() => setPick(null)}>
							<span class="kind-tile">
								<Icon.terminal size={20} />
							</span>
							<span class="choice-text">
								<strong class="chat-acct-name">No stored account</strong>
								<span class="chat-acct-sub">
									<span>Sign in at its terminal</span>
								</span>
							</span>
							<span class="choice-check" aria-hidden="true">
								<Icon.check size={14} />
							</span>
						</button>
					</div>
					<small class="hint">{accounts.length ? `The ${chosen?.name ?? "agent"} account it signs in to its model with, and the only credential it holds. You can change it later from the chat.` : `No ${chosen?.name ?? "agent"} account is stored on ${cp.name}. Add one in Settings, Credentials, or sign in inside its terminal once it starts.`}</small>
				</div>
			</form>
			<div class="actionbar always start-bar">
				{error ? (
					<p class="start-error" role="alert">
						<Icon.alert size={18} />
						<span>
							<strong>Could not start the orchestrator.</strong> {error}
						</span>
					</p>
				) : blocker && !busy ? (
					<p class="start-blocker">{blocker}</p>
				) : (
					<p class="start-summary">
						<strong>{chosen?.name}</strong> on {cp.name}, {named ? `signed in as ${credLabel(named).title}` : "signing in inside its terminal"}
					</p>
				)}
				<Button class="btn-primary btn-large" type="submit" form="chat-setup" disabled={busy || !!blocker} why={busy ? null : blocker} busy={busy}>
					{busy ? "Starting…" : "Start orchestrator"}
				</Button>
			</div>
		</div>
	);
}
