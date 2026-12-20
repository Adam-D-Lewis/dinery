// /chat: the owner's conversation with their orchestrator agent
// (docs/design/orchestrator.md), a page of the app's shell like Agents: the
// messages and a text box: the owner's words on the right, the orchestrator's on the left as
// Markdown, dine's own notes small in the middle, and proposal cards that only
// the owner's tap acts on. One long poll keeps it live while the page is open.

import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "preact/hooks";
import type { Dine } from "./dine";
import { Button, Icon } from "./ui";
import { goToPath } from "./link";
import { HeaderSub } from "./page-header";
import { renderMarkdown } from "./markdown";
import { useGrow } from "./grow";
import { agentFor, presetName } from "./presets";
import { AgentField, usePresets } from "./agent-fields";
import { appLink, approve, strayLink, cardOf, mergeItems, outgoing, settleSent, typingOf, type Fleet, type Part, type Sent } from "./chat-model";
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
	const [sent, setSent] = useState<Sent[]>([]);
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

/** /chat. */
export function ChatPage({ dine }: { dine: Dine }) {
	const cp = dine.fleetMachine()?.machine;
	const chat = useChat(dine, cp);
	const fleet = fleetOf(dine);
	const typing = typingOf(chat.orch);
	// Follow new messages unless the person scrolled up to read. The page scrolls in the window, as every page of the app.
	const stick = useRef(true);
	useEffect(() => {
		const on = () => {
			const el = document.scrollingElement;
			if (el) stick.current = el.scrollHeight - el.scrollTop - el.clientHeight < 80;
		};
		window.addEventListener("scroll", on, { passive: true });
		return () => window.removeEventListener("scroll", on);
	}, []);
	useLayoutEffect(() => {
		const el = document.scrollingElement;
		if (el && stick.current) el.scrollTop = el.scrollHeight;
	}, [chat.items, chat.sent, typing, chat.loaded]);

	// The orchestrator and what it is doing, under the page's name in the app's header.
	const who = chat.orch && (
		<HeaderSub>
			<span class="chat-who">
				<span class={`chat-dot is-${chat.orch.state === "running" ? chat.orch.status.state : chat.orch.state}`} aria-hidden="true" />
				{harnessLabel(chat.orch.harness)}
			</span>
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

	const send = async (text: string) => {
		const key = ++sends;
		stick.current = true;
		chat.setSent((s) => [...s, { key, text }]);
		let r: Response;
		try {
			r = await dine.request(cp, { op: "chat_send", text });
		} catch (e) {
			r = { result: "error", message: errorOf(e) };
		}
		if (r.result === "error") {
			chat.setSent((s) => s.filter((x) => x.key !== key));
			return r.message;
		}
		return null;
	};

	return (
		<main class="chat">
			{who}
			<div class="chat-scroll">
				<div class="chat-col" role="log" aria-live="polite" aria-label="Chat with your orchestrator">
					{chat.items.length === 0 && chat.sent.length === 0 && <p class="chat-quiet">Ask for anything across your agents: "status?", "start an agent on example/app to fix the login bug", "what is waiting for me?"</p>}
					{chat.items.map((i) => (
						<ChatRow key={i.id} dine={dine} cp={cp} item={i} fleet={fleet} />
					))}
					{chat.sent.map((s) => (
						<div key={s.key} class="chat-row from-owner is-sending">
							<div class="chat-bubble">{s.text}</div>
						</div>
					))}
					{typing && (
						<div class="chat-row from-orchestrator">
							<div class="chat-typing" aria-label={`Working: ${typing}`}>
								<span class="chat-dots" aria-hidden="true">
									<i />
									<i />
									<i />
								</span>
								<span class="chat-activity">{typing}</span>
							</div>
						</div>
					)}
				</div>
			</div>
			<div class="chat-dock">
				{chat.error && <p class="chat-note-bar">Reconnecting: {chat.error}</p>}
				<Composer onSend={send} />
			</div>
		</main>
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
	if (item.from === "owner")
		return (
			<div class="chat-row from-owner">
				<div class="chat-bubble">{item.text}</div>
			</div>
		);
	return (
		<div class="chat-row from-orchestrator">
			<Answer text={item.text} />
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

/** The text box: Enter sends, Shift+Enter starts a new line; it grows to a few lines. */
function Composer({ onSend }: { onSend: (text: string) => Promise<string | null> }) {
	const [draft, setDraft] = useState("");
	const [error, setError] = useState<string | null>(null);
	const box = useRef<HTMLTextAreaElement>(null);
	useGrow(box, draft);
	const submit = async () => {
		const text = outgoing(draft);
		if (!text) return;
		setDraft("");
		setError(null);
		const failed = await onSend(text);
		if (failed) {
			// Not sent: the words come back to the box to try again.
			setDraft((d) => (d ? d : text));
			setError(failed);
		}
	};
	return (
		<form
			class="chat-compose"
			onSubmit={(e) => {
				e.preventDefault();
				void submit();
			}}
		>
			{error && (
				<p class="chat-compose-error" role="alert">
					Not sent: {error}
				</p>
			)}
			<div class="chat-compose-box">
				<textarea
					ref={box}
					rows={1}
					value={draft}
					placeholder="Message your orchestrator"
					aria-label="Message your orchestrator"
					onInput={(e) => setDraft(e.currentTarget.value)}
					onKeyDown={(e) => {
						if (e.key === "Enter" && !e.shiftKey && !e.isComposing) {
							e.preventDefault();
							void submit();
						}
					}}
				/>
				<button type="submit" class="chat-send" aria-label="Send" disabled={!outgoing(draft)}>
					<Icon.sortUp size={18} />
				</button>
			</div>
		</form>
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
