// /chat: the owner's conversation with their orchestrator agent
// (docs/design/orchestrator.md), a page of the app's shell like Agents: the
// messages and a text box: the owner's words on the right, the orchestrator's on the left as
// Markdown, dine's own notes small in the middle, and proposal cards that only
// the owner's tap acts on. One long poll keeps it live while the page is open.

import { Fragment } from "preact";
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "preact/hooks";
import type { Dine } from "./dine";
import { Button, Icon, toast } from "./ui";
import { goTo, goToPath } from "./link";
import { HeaderSub } from "./page-header";
import { ModelSwitch } from "./model-picker";
import { renderMarkdown } from "./markdown";
import { agentFor, presetName } from "./presets";
import { AgentField, usePresets } from "./agent-fields";
import { appLink, approve, strayLink, cardOf, mergeItems, settleSent, typingOf, workspaceOfAgent, type Fleet, type Part, type Sent } from "./chat-model";
import { fileLabel, splitFiles, suggestionOf, timeBreaks, unseenCount, welcomeOf } from "./chat-compose";
import { ChatComposer, type ComposerAction } from "./chat-composer";
import type { Option } from "./combobox";
import { agentHeading, rows, status } from "./model";
import { useMe } from "./use-me";
import { useAvatar } from "./avatar-view";
import { copy } from "./copy";
import { ownerZone, showTime } from "./schedules-view";
import type { ChatItem, Decision, Harness, MachineInfo, Orchestrator, Response } from "./types";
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
					fails = 0;
					first = false;
					continue;
				}
				setError(r.result === "error" ? r.message : `Unexpected reply: ${r.result}`);
				fails++;
				await new Promise((ok) => setTimeout(ok, Math.min(1000 * 2 ** (fails - 1), RETRY_MAX_MS)));
			}
		})();
		return () => {
			stop = true;
		};
	}, [cp?.id, kick]);
	return { items, orch, loaded, error, sent, setSent, refresh: () => setKick((k) => k + 1) };
}

/** A message sent from this page that no poll has brought back yet; `error` once the machine refused it. */
interface Sending extends Sent {
	error?: string;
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
	// Before the first word the box sits in the middle of the empty page, under a welcome; after it, at the foot.
	const empty = !chat.items.some(isTalk) && chat.sent.length === 0;

	// Follow new messages while the owner is at the foot; when they scrolled up to read, count what arrived instead.
	const [atFoot, setAtFoot] = useState(true);
	const seen = useRef(0);
	const lastId = chat.items.at(-1)?.id ?? 0;
	useEffect(() => {
		const on = () => {
			const el = document.scrollingElement;
			if (el) setAtFoot(el.scrollHeight - el.scrollTop - el.clientHeight < 80);
		};
		window.addEventListener("scroll", on, { passive: true });
		return () => window.removeEventListener("scroll", on);
	}, []);
	const toFoot = (smooth: boolean) => {
		const el = document.scrollingElement;
		if (el) el.scrollTo({ top: el.scrollHeight, behavior: smooth && !reducedMotion() ? "smooth" : "instant" });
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

	// The orchestrator's own row, for its model: switched in place like any agent's.
	const orchRow = chat.orch ? rows(dine).find((r) => r.agent.id === chat.orch!.agent) : undefined;
	// The orchestrator and what it is doing, under the page's name in the app's header.
	const who = chat.orch && (
		<HeaderSub>
			<span class="chat-who">
				<span class={`chat-dot is-${chat.orch.state === "running" ? chat.orch.status.state : chat.orch.state}`} aria-hidden="true" />
				{harnessLabel(chat.orch.harness)}
			</span>
			{orchRow && <ModelSwitch dine={dine} row={orchRow} />}
		</HeaderSub>
	);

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
		let r: Response;
		try {
			r = await dine.request(cp, { op: "chat_send", text });
		} catch (e) {
			r = { result: "error", message: errorOf(e) };
		}
		// Refused: the bubble stays, marked, with Retry.
		if (r.result === "error") chat.setSent((s) => s.map((x) => (x.key === key ? { ...x, error: (r as { message: string }).message } : x)));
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
	const stop = async () => {
		const r = await dine.request(cp, { op: "interrupt", agent: orch.agent }).catch((e) => ({ result: "error" as const, message: errorOf(e) }));
		if (r.result === "error") toast(`Could not stop it: ${r.message}`, "bad");
	};

	// The owner's agents, the orchestrator's own left out: what "@" names and what the empty box suggests about.
	const theirs = rows(dine).filter((r) => !r.workspace.orchestrator && !r.sandbox);
	const tones = theirs.map((r) => status(r).tone);
	const suggestion = suggestionOf({ needs: tones.filter((t) => t === "needs" || t === "stalled").length, working: tones.filter((t) => t === "working").length });
	const agents: Option[] = theirs.map((r) => ({ value: r.agent.id, label: agentHeading(r).title, detail: `${r.workspace.name} on ${r.machine.name}`, tag: r.agent.id }));
	const working = orch.state === "running" && orch.status.state === "working";
	const actions: ComposerAction[] = [
		{ id: "attach", label: "Attach files", detail: "They go into its sandbox with your next message", icon: Icon.attach, run: () => attach.current?.() },
		{ id: "status", label: "Ask for status", detail: "What every agent is doing", icon: Icon.list, run: () => send("status?") },
		{ id: "stop", label: "Stop its turn", detail: working ? "Like Esc in its terminal" : "It is not working now", icon: Icon.stop, run: () => void stop(), disabled: !working },
		{ id: "agents", label: "Open Agents", detail: "All your agents", icon: Icon.bot, run: () => goTo({ name: "list" }) },
		{ id: "new", label: "New agent", detail: "Start one yourself", icon: Icon.plus, run: () => goTo({ name: "new" }) },
	];
	const breaks = timeBreaks(chat.items.filter(isTalk));
	const unseen = atFoot ? 0 : unseenCount(chat.items, seen.current);
	const now = Math.floor(Date.now() / 1000);

	return (
		<main class={`chat${empty ? " is-empty" : ""}`} ref={page}>
			{who}
			{empty ? (
				<div class="chat-welcome">
					<h1>{welcomeOf(avatar?.login ?? me?.email?.split("@")[0] ?? null, new Date().getHours())}</h1>
				</div>
			) : (
				<div class="chat-scroll">
					<div class="chat-col" role="log" aria-label="Chat with your orchestrator">
						{chat.items.filter(isTalk).map((i) => (
							<Fragment key={i.id}>
								{breaks.has(i.id) && (
									<p class="chat-time">
										<time dateTime={new Date(i.at_ms).toISOString()}>{showTime(Math.floor(i.at_ms / 1000), ownerZone(), now)}</time>
									</p>
								)}
								<ChatRow dine={dine} cp={cp} item={i} fleet={fleet} />
							</Fragment>
						))}
						{chat.sent.map((m: Sending) => (
							<OwnerMessage key={`s${m.key}`} text={m.text} state={m.error ? { error: m.error, retry: () => retry(m), drop: () => chat.setSent((s) => s.filter((x) => x.key !== m.key)) } : "sending"} />
						))}
					</div>
					{typing && (
						<div class="chat-col">
							<div class="chat-row from-orchestrator">
								<div class="chat-typing" role="status" aria-label={`Your orchestrator: ${typing}`}>
									<span class="chat-dots" aria-hidden="true">
										<i />
										<i />
										<i />
									</span>
									<span class="chat-activity" aria-hidden="true">
										{typing}
									</span>
								</div>
							</div>
						</div>
					)}
				</div>
			)}
			<div class="chat-dock" ref={dock}>
				{!atFoot && !empty && (
					<button type="button" class="chat-jump" onClick={() => toFoot(true)} aria-label={unseen ? `${unseen} new: go to the latest message` : "Go to the latest message"}>
						<Icon.chevronDown size={16} />
						{unseen > 0 && <span>{unseen} new</span>}
					</button>
				)}
				{chat.error && <p class="chat-note-bar">Reconnecting: {chat.error}</p>}
				<ChatComposer dine={dine} cp={cp} workspace={workspaceOfAgent(orch.agent)} agents={agents} actions={actions} working={working} suggestion={suggestion} dropOn={page} onSend={send} onStop={() => void stop()} attachRef={attach} />
			</div>
		</main>
	);
}

const reducedMotion = () => matchMedia("(prefers-reduced-motion: reduce)").matches;

/** The owner's words in a bubble, with the files they attached as chips under them. */
function OwnerMessage({ text, state }: { text: string; state?: "sending" | { error: string; retry: () => void; drop: () => void } }) {
	const m = splitFiles(text);
	const failed = typeof state === "object" ? state : null;
	return (
		<div class={`chat-row from-owner${state === "sending" ? " is-sending" : ""}${failed ? " is-failed" : ""}`}>
			<div class="chat-own">
				{m.text && <div class="chat-bubble">{m.text}</div>}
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
				{failed && (
					<p class="chat-failed" role="alert">
						<Icon.alert size={14} />
						<span>Not sent: {failed.error}</span>
						<button type="button" class="link" onClick={failed.retry}>
							Retry
						</button>
						<button type="button" class="link" onClick={failed.drop}>
							Remove
						</button>
					</p>
				)}
			</div>
		</div>
	);
}

/** One item: a message, a note from dine, or a proposal card. */
function ChatRow({ dine, cp, item, fleet }: { dine: Dine; cp: MachineInfo; item: ChatItem; fleet: Fleet }) {
	if (item.proposal) return <ProposalCard dine={dine} cp={cp} item={item} fleet={fleet} />;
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
				<Answer text={item.text} />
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

/** The orchestrator's words as Markdown (the app's sanitising renderer); its links to agents open their pages here. */
function Answer({ text }: { text: string }) {
	const html = useMemo(() => inertHtml(renderMarkdown(text)), [text]);
	const onClick = (e: MouseEvent) => {
		const a = (e.target as Element | null)?.closest?.("a");
		const path = appLink(a?.getAttribute("href") ?? null);
		if (!path || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey || e.button !== 0) return;
		e.preventDefault();
		goToPath(path);
	};
	return <div class="chat-answer" onClick={onClick} dangerouslySetInnerHTML={{ __html: html }} />;
}

/** A card's sentence: fixed words as text, the proposal's own values set apart. */
function Sentence({ parts }: { parts: Part[] }) {
	return (
		<>
			{parts.map((p, i) => (typeof p === "string" ? p : <code key={i} class="chat-val">{p.value}</code>))}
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
function ProposalCard({ dine, cp, item, fleet }: { dine: Dine; cp: MachineInfo; item: ChatItem; fleet: Fleet }) {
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
				<p class="chat-card-kicker">{pending ? "Needs your approval" : "Proposal"}</p>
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
						<Button class="btn-primary" busy={busy === "approve"} disabled={busy !== null} onClick={() => void decide(true)}>
							Approve
						</Button>
						<Button busy={busy === "decline"} disabled={busy !== null} onClick={() => void decide(false)}>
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

/** No orchestrator yet: the New agent form's own fields, the agent it runs, and Start in the action bar. */
function Start({ dine, cp, onStarted }: { dine: Dine; cp: MachineInfo; onStarted: () => void }) {
	const [pick, setPick] = useState("claude");
	const { presets, preset } = usePresets(dine, dine.states.get(cp.id), pick);
	// It runs an agent preset, never a command line.
	const choices = presets && presets.filter((p) => p.id !== "command");
	const chosen = preset?.id === "command" ? choices?.find((p) => p.ready) : preset;
	const [busy, setBusy] = useState(false);
	const [error, setError] = useState<string | null>(null);
	const start = async (e: Event) => {
		e.preventDefault();
		if (!chosen) return;
		setBusy(true);
		setError(null);
		const { harness } = agentFor(chosen, "", "");
		try {
			const r = await dine.request(cp, { op: "chat_start", harness });
			if (r.result === "created") onStarted();
			else setError(r.result === "error" ? r.message : `Unexpected reply: ${r.result}`);
		} catch (e) {
			setError(errorOf(e));
		}
		setBusy(false);
	};
	return (
		<div class="screen">
			<form class="content form chat-setup" id="chat-setup" onSubmit={(e) => void start(e)}>
				<h1>Set up your orchestrator</h1>
				<p class="lead">One agent that runs your other agents for you. It starts them with a good prompt, watches them, tells you what they did and answers "status?". Anything that deletes work, gives out a credential or answers another agent waits for your approval here.</p>
				<AgentField presets={choices} preset={chosen} machineName={cp.name} onPick={setPick} command="" onCommand={() => {}} />
			</form>
			<div class="actionbar always start-bar">
				{error ? (
					<p class="start-error" role="alert">
						<Icon.alert size={18} />
						<span>
							<strong>Could not start the orchestrator.</strong> {error}
						</span>
					</p>
				) : (
					<p class="start-summary">
						<strong>{chosen?.name ?? "No agent"}</strong> on {cp.name}, the control plane
					</p>
				)}
				<Button class="btn-primary btn-large" type="submit" form="chat-setup" disabled={busy || !chosen} busy={busy}>
					{busy ? "Starting…" : "Start orchestrator"}
				</Button>
			</div>
		</div>
	);
}
