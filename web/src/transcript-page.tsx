// Transcripts (docs/design/transcripts.md): every agent's conversation, kept on the control plane after its sandbox
// is deleted. /transcripts lists them as the All agents table lists agents; /transcripts/<workspace> reads one as a
// chat (the person's words in bubbles, the agent's rendered as Markdown, tool calls and thinking folded), with
// downloads as Markdown and as the harness's raw log.

import { useEffect, useMemo, useState } from "preact/hooks";
import type { Dine } from "./dine";
import { renderMarkdown } from "./markdown";
import { saveFile } from "./save-file";
import { Button, Elapsed, Glyph, Icon, KindTile, OsMark, toast } from "./ui";
import { ConfirmButton } from "./confirm";
import { goTo, Link } from "./link";
import { brandOf } from "./brand";
import { Segmented } from "./segmented";
import { rows } from "./model";
import { useTranscripts } from "./transcripts-store";
import { chatItems, harnessOf, parseChat, rawLogs, repoText, shownTranscripts, stepsSummary, titleOf, transcriptFile, transcriptMarkdown, type ChatItem, type Step, type TranscriptFilter } from "./transcripts-view";
import { sizeText } from "./artifacts-view";
import type { ChatEntry, Transcript, TranscriptAgent } from "./types";
import type { View } from "./view";
import "./run-page.css";
import "./chat.css";
import "./transcripts-page.css";

const day = (ms: number) => new Date(ms).toLocaleString([], { day: "numeric", month: "short", hour: "2-digit", minute: "2-digit" });

/** The agent's page, while its sandbox is still there. */
function liveAgent(dine: Dine, t: Transcript): View | null {
	const r = rows(dine).find((x) => x.machine.id === t.meta.machine && x.workspace.id === t.meta.workspace);
	return r ? { name: "agent", machine: r.machine.id, agent: r.agent.id } : null;
}

const FILTERS: { value: TranscriptFilter; label: string }[] = [
	{ value: "all", label: "All" },
	{ value: "live", label: "Live" },
	{ value: "deleted", label: "Deleted" },
];

/** /transcripts: every transcript the person may see, as a table like All agents, filtered and searched. */
export function TranscriptsPage({ dine }: { dine: Dine }) {
	const { data } = useTranscripts(dine);
	const [filter, setFilter] = useState<TranscriptFilter>("all");
	const [query, setQuery] = useState("");
	const count = (f: TranscriptFilter) => shownTranscripts(data.list, f, "").length;
	const shown = shownTranscripts(data.list, filter, query);
	return (
		<main class="main tr-list">
			<div class="page-head">
				<div class="head-text">
					<h1 class="head-with-icon">
						<Icon.transcript size={24} />
						Transcripts
					</h1>
					<p class="sub">Every agent's conversation, kept after its sandbox is deleted.</p>
				</div>
			</div>
			{data.error && <p class="tone-bad">{data.error}</p>}
			{!data.loaded ? (
				<p class="ag-note" aria-busy="true">
					<span class="spinner" aria-hidden="true" />
					Asking the control plane.
				</p>
			) : !data.list.length ? (
				<p class="hint">No transcripts yet. Each agent's conversation is kept here from its first turn on.</p>
			) : (
				<>
					<div class="ag-toolbar">
						<Segmented
							label="Filter"
							class="pills"
							value={filter}
							onChange={setFilter}
							options={FILTERS.map((f) => ({
								value: f.value,
								label: (
									<span>
										{f.label} <b class="m-num">{count(f.value)}</b>
									</span>
								),
							}))}
						/>
						<div class="ag-tools">
							<label class="tbl-search">
								<Icon.search size={15} />
								<input type="search" placeholder="Search transcripts" value={query} onInput={(e) => setQuery(e.currentTarget.value)} aria-label="Search by title, repository, machine, prompt, message or final report" />
							</label>
						</div>
					</div>
					<section class="ag-table tr-table" aria-label="Transcripts">
						<div class="tbl-head" aria-hidden="true">
							<span>Agent</span>
							<span data-col="repo">Repository</span>
							<span data-col="host">Machine</span>
							<span data-col="memory">Started</span>
							<span>Status</span>
							<span>Updated</span>
						</div>
						<ul class="ag-rows">
							{shown.map((t) => (
								<TranscriptRow key={t.meta.workspace} dine={dine} t={t} />
							))}
						</ul>
						{shown.length === 0 && <p class="tbl-none">No transcript matches “{query.trim()}”.</p>}
					</section>
				</>
			)}
		</main>
	);
}

function TranscriptRow({ dine, t }: { dine: Dine; t: Transcript }) {
	const a = t.meta.agents[0];
	const gone = t.deleted_ms !== undefined && t.deleted_ms !== null;
	const more = t.meta.agents.length > 1 ? ` + ${t.meta.agents.length - 1} more` : "";
	return (
		<li class="ag-row">
			<Link to={{ name: "transcript", workspace: t.meta.workspace }} class="ag-row-btn" label={`${titleOf(t)}${gone ? ", deleted" : ""}`}>
				<span class="c-agent">
					{a ? <KindTile brand={brandOf(harnessOf(a))} /> : <span class="kind-tile" />}
					<span class="ag-row-main">
						<span class="ag-row-head">
							<span class="ag-row-title tr-title">{titleOf(t)}</span>
						</span>
						<span class="ag-act">
							{t.meta.workspace}
							{more}
						</span>
					</span>
				</span>
				<span class="c-repo">
					<span class="c-repo-name">{repoText(t)}</span>
				</span>
				<span class="c-host">
					<OsMark os={dine.states.get(t.meta.machine)?.os} size={14} />
					<span class="c-host-name">{dine.states.get(t.meta.machine)?.machine.name ?? t.meta.machine_name}</span>
				</span>
				<span class="c-vitals tr-started">{day(t.created_ms)}</span>
				<span class="c-status">
					<span class={`ag-state ${gone ? "stopped" : "idle"}`}>
						<Glyph tone={gone ? "done" : "idle"} />
						<span>{gone ? "Deleted" : "Live"}</span>
					</span>
				</span>
				<Elapsed since={gone ? t.deleted_ms : t.updated_ms} label={gone ? "Deleted" : "Updated"} />
			</Link>
		</li>
	);
}

/** /transcripts/<workspace>: its facts, then each agent's conversation as a chat. */
export function TranscriptPage({ dine, workspace }: { dine: Dine; workspace: string }) {
	const { data, store } = useTranscripts(dine);
	const t = data.list.find((x) => x.meta.workspace === workspace);
	const [chats, setChats] = useState<{ key: string; chats: Map<number, ChatEntry[]> } | { key: string; error: string } | null>(null);
	// Read again when a capture adds to it.
	const key = t ? `${workspace}:${t.updated_ms}` : "";
	useEffect(() => {
		if (!t || chats?.key === key) return;
		let gone = false;
		void (async () => {
			const out = new Map<number, ChatEntry[]>();
			for (const a of t.meta.agents) {
				const name = `${a.index}/chat.jsonl`;
				if (t.logs.some((l) => l.name === name)) out.set(a.index, parseChat(await store.read(workspace, name)));
			}
			return out;
		})().then(
			(c) => !gone && setChats({ key, chats: c }),
			(e) => !gone && setChats({ key, error: e instanceof Error ? e.message : String(e) }),
		);
		return () => {
			gone = true;
		};
	}, [key]);
	if (!t)
		return (
			<main class="content settings-page">
				{data.loaded ? (
					<div class="panel empty-panel">
						<Icon.transcript size={20} />
						<p class="hint">{data.error ?? "No such transcript: it was deleted, or the control plane is not online."}</p>
					</div>
				) : (
					<span class="skeleton" style="height: 320px" />
				)}
			</main>
		);
	const m = t.meta;
	const gone = t.deleted_ms !== undefined && t.deleted_ms !== null;
	const agent = liveAgent(dine, t);
	const loaded = chats && chats.key === key && "chats" in chats ? chats.chats : null;
	const facts: [string, string][] = [
		["Started", day(t.created_ms)],
		[gone ? "Deleted" : "Updated", day(gone ? t.deleted_ms! : t.updated_ms)],
		["Machine", m.machine_name],
		...m.projects.map((p): [string, string] => [p.name, [repoText({ ...t, meta: { ...m, projects: [p] } }), p.branch].filter(Boolean).join(" · ")]),
		...(m.credentials.length ? [["Credentials", m.credentials.join(", ")] as [string, string]] : []),
		["Size", sizeText(t.logs.reduce((n, l) => n + l.size, 0))],
	];
	const downloadMd = () => (loaded ? saveFile(transcriptFile(t, "md"), transcriptMarkdown(t, loaded), "text/markdown") : toast("Still reading the transcript", "bad"));
	const downloadRaw = async () => {
		try {
			const parts: Uint8Array[] = [];
			for (const l of rawLogs(t)) parts.push(await store.read(workspace, l.name));
			const all = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
			let at = 0;
			for (const p of parts) all.set(p, (at += p.length) - p.length);
			saveFile(transcriptFile(t, "jsonl"), all, "application/x-ndjson");
		} catch (e) {
			toast(e instanceof Error ? e.message : String(e), "bad");
		}
	};
	const remove = () => store.remove(workspace).then(() => (toast("Deleted the transcript"), goTo({ name: "transcripts" })), (e) => toast(e instanceof Error ? e.message : String(e), "bad"));
	return (
		<main class="content run-page tr-page">
			<header class="run-head">
				<h1>{titleOf(t)}</h1>
				<dl class="run-facts">
					{facts.map(([k, v]) => (
						<div key={k}>
							<dt>{k}</dt>
							<dd>{v}</dd>
						</div>
					))}
					{agent && (
						<div>
							<dt>Agent</dt>
							<dd>
								<Link to={agent}>Open the agent</Link>
							</dd>
						</div>
					)}
				</dl>
				<div class="run-actions" role="toolbar" aria-label="This transcript">
					<Button class="btn-quiet run-action" icon={Icon.download} aria-label="Download .md" title="Download as Markdown" disabled={!loaded} onClick={downloadMd}>
						<span class="run-action-label">Download .md</span>
					</Button>
					{rawLogs(t).length > 0 && (
						<Button class="btn-quiet run-action" icon={Icon.download} aria-label="Download the raw log" title="Download the harness's own log" onClick={() => void downloadRaw()}>
							<span class="run-action-label">Download log</span>
						</Button>
					)}
					<ConfirmButton class="btn-quiet run-action" label="Delete this transcript" title="Delete" confirm="Delete?" icon={Icon.trash} onConfirm={() => void remove()} />
				</div>
			</header>
			{chats && "error" in chats && <p class="run-error tone-bad">{chats.error}</p>}
			{m.agents.map((a) => (
				<AgentChat key={a.index} a={a} many={m.agents.length > 1} entries={loaded?.get(a.index)} loading={!loaded && !(chats && "error" in chats)} />
			))}
			{m.artifacts.length > 0 && (
				<section class="panel tr-artifacts" aria-labelledby="tr-arts">
					<h2 class="panel-title" id="tr-arts">
						<Icon.file size={16} />
						Artifacts
					</h2>
					<ul>
						{m.artifacts.map((x) => (
							<li key={x.id}>
								<Link to={{ name: "artifact", id: x.id }}>{x.title}</Link>
							</li>
						))}
					</ul>
				</section>
			)}
		</main>
	);
}

function AgentChat({ a, many, entries, loading }: { a: TranscriptAgent; many: boolean; entries: ChatEntry[] | undefined; loading: boolean }) {
	const items = useMemo(() => chatItems(entries ?? []), [entries]);
	return (
		<section class="tr-agent" aria-label={a.title}>
			{many && (
				<h2 class="tr-agent-head">
					<KindTile brand={brandOf(harnessOf(a))} small />
					{a.title}
				</h2>
			)}
			<div class="chat-col tr-chat">
				{a.prompt && !items.some((i) => i.kind === "user") && <Said who="user" text={a.prompt} />}
				{loading ? (
					<span class="skeleton" style="height: 160px" />
				) : !entries ? (
					<p class="chat-system tr-none">{a.no_log ? "This agent's harness keeps no log dine reads yet. Its prompt and messages are kept." : "No conversation was captured."}</p>
				) : (
					items.map((item, i) => <Item key={i} item={item} />)
				)}
				{a.messages.length > 0 && (
					<div class="tr-messages">
						<h3>Messages sent through dine</h3>
						<ul>
							{a.messages.map((msg) => (
								<li key={msg.id}>
									<span class="tr-msg-state">{msg.read_ms ? "Read" : msg.delivered_ms ? "Delivered" : "Not delivered"}</span>
									{msg.text}
								</li>
							))}
						</ul>
					</div>
				)}
			</div>
		</section>
	);
}

function Said({ who, text }: { who: "user" | "assistant"; text: string }) {
	const html = useMemo(() => (who === "assistant" ? renderMarkdown(text, { untrusted: true, offline: true }) : ""), [who, text]);
	if (who === "user")
		return (
			<div class="chat-row from-owner">
				<div class="chat-own">
					<div class="chat-bubble">{text}</div>
				</div>
			</div>
		);
	return (
		<div class="chat-row from-orchestrator">
			<div class="chat-said">
				<div class="chat-answer" dangerouslySetInnerHTML={{ __html: html }} />
			</div>
		</div>
	);
}

function Item({ item }: { item: ChatItem }) {
	if (item.kind === "user" || item.kind === "assistant") return <Said who={item.kind} text={item.text} />;
	if (item.kind === "system")
		return (
			<div class="chat-row from-dine">
				<p class="chat-system">{item.text.length > 400 ? `${item.text.slice(0, 400)}...` : item.text}</p>
			</div>
		);
	return (
		<details class="tr-steps">
			<summary>
				<Icon.terminal size={14} />
				{stepsSummary(item.steps)}
			</summary>
			<ol>
				{item.steps.map((s, i) => (
					<StepView key={i} s={s} />
				))}
			</ol>
		</details>
	);
}

function StepView({ s }: { s: Step }) {
	if (s.kind === "thinking")
		return (
			<li class="tr-step">
				<details>
					<summary>Thinking</summary>
					<p class="tr-thinking">{s.text}</p>
				</details>
			</li>
		);
	const first = s.input.split("\n")[0] ?? "";
	return (
		<li class="tr-step">
			<details>
				<summary>
					<b>{s.tool}</b> <code>{first.length > 120 ? `${first.slice(0, 120)}...` : first}</code>
				</summary>
				{s.input && <pre>{s.input}</pre>}
				{s.output !== undefined && <pre class="tr-output">{s.output}</pre>}
			</details>
		</li>
	);
}
