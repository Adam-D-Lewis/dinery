// One run of a schedule on its own page: how it went, and the agent's
// answer as the formatted Markdown it wrote (or its terminal, for an agent
// that keeps no transcript dine reads). It can be copied as Markdown or
// saved as one HTML file.

import { useMemo } from "preact/hooks";
import type { Dine } from "./dine";
import { copyText, domFallback } from "./copy";
import { renderMarkdown } from "./markdown";
import { useDiagrams } from "./diagram-draw";
import { runDocument } from "./run-document";
import { saveFile } from "./save-file";
import { ArtifactsPanel } from "./artifact-page";
import { useArtifacts } from "./artifacts-store";
import { ofRun } from "./artifacts-view";
import { machineOfAgent, useSchedules } from "./schedules";
import { agentName, lastResult, noteText, ownerZone, runDuration, showTime, type Run, type Schedule } from "./schedules-view";
import { Button, Icon, toast } from "./ui";
import { useAgentDefs } from "./agent-defs-store";
import { defRunKey } from "./agent-defs";
import { agentLine } from "./agent-defs";
import "./run-page.css";

/** The run's facts, in the order the page and the saved file list them. */
function facts(dine: Dine, s: Schedule, r: Run, zone: string, now: number): [string, string][] {
	const at = Math.floor((r.started_ms ?? r.created_ms) / 1000) || r.due;
	const machine = r.machine ?? s.target.machine;
	const out: [string, string][] = [
		["When", showTime(at, zone, now)],
		["Status", lastResult([r]).text],
		["Agent", agentName(s.target)],
		["Repositories", s.target.repos.length ? s.target.repos.join(", ") : "An empty project"],
	];
	const took = runDuration(r);
	if (took) out.splice(1, 0, ["Duration", took]);
	if (machine) out.push(["Machine", dine.states.get(machine)?.machine.name ?? machine]);
	return out;
}

export function RunPage({ dine, schedule, run, onOpenAgent }: { dine: Dine; schedule: string; run: string; onOpenAgent: (machine: string, agent: string) => void }) {
	const { data } = useSchedules(dine);
	const s = data.schedules.find((x) => x.id === schedule);
	const r = data.runs.find((x) => x.id === run && x.schedule === schedule);
	if (!s || !r) return <Missing loaded={data.loaded} text={data.error ?? "This run is not kept any more: a schedule keeps its last 30 runs."} />;
	return <RunView dine={dine} name={s.name} r={r} facts={facts(dine, s, r, ownerZone(), Math.floor(Date.now() / 1000))} onOpenAgent={onOpenAgent} />;
}

/** A run of a workflow on its own page, like a scheduled run's. */
export function DefRunPage({ dine, def, run, onOpenAgent }: { dine: Dine; def: string; run: string; onOpenAgent: (machine: string, agent: string) => void }) {
	const { data } = useAgentDefs(dine);
	const d = data.defs.find((x) => x.id === def);
	const r = data.runs.find((x) => x.id === run && x.schedule === defRunKey(def));
	if (!r) return <Missing loaded={data.loaded} text={data.error ?? "This run is not kept any more: a workflow keeps its last 30 runs."} />;
	const zone = ownerZone();
	const at = Math.floor((r.started_ms ?? r.created_ms) / 1000) || r.due;
	const list: [string, string][] = [["When", showTime(at, zone, Math.floor(Date.now() / 1000))], ["Status", lastResult([r]).text]];
	const took = runDuration(r);
	if (took) list.splice(1, 0, ["Duration", took]);
	if (d) list.push(["Agent", agentLine(d)]);
	if (r.machine) list.push(["Machine", dine.states.get(r.machine)?.machine.name ?? r.machine]);
	return <RunView dine={dine} name={d?.name ?? def} r={r} facts={list} onOpenAgent={onOpenAgent} />;
}

function Missing({ loaded, text }: { loaded: boolean; text: string }) {
	return (
		<main class="content settings-page">
			{loaded ? (
				<div class="panel empty-panel">
					<Icon.page size={20} />
					<p class="hint">{text}</p>
				</div>
			) : (
				<span class="skeleton" style="height: 320px" />
			)}
		</main>
	);
}

/** One run: its facts, then the agent's answer formatted, or its terminal. */
function RunView({ dine, name, r, facts: list, onOpenAgent }: { dine: Dine; name: string; r: Run; facts: [string, string][]; onOpenAgent: (machine: string, agent: string) => void }) {
	const { data: artifacts } = useArtifacts(dine);
	const answer = r.answer?.trim() ? r.answer : null;
	const html = useDiagrams(useMemo(() => (answer ? renderMarkdown(answer) : ""), [answer]));
	const { tone } = lastResult([r]);
	const failed = (r.status === "failed" || r.status === "timed_out") && r.message;
	const output = !answer && r.output?.trim() ? r.output : null;
	const machine = r.agent ? machineOfAgent(dine, r.agent) : undefined;
	const title = `${name}, ${list[0][1]}`;
	const copy = async () => {
		const ok = await copyText(answer ?? "", { clipboard: navigator.clipboard, fallback: domFallback });
		toast(ok ? "Copied as Markdown" : "Could not copy", ok ? "ok" : "bad");
	};
	const download = () => saveFile(`${name.replace(/[^\w.-]+/g, "-").replace(/^-+|-+$/g, "") || "run"}-${r.id}.html`, runDocument({ title, facts: list, body: html }), "text/html");
	return (
		<main class="content run-page">
			<header class="run-head">
				<h1>{name}</h1>
				<dl class="run-facts">
					{list.map(([k, v]) => (
						<div key={k}>
							<dt>{k}</dt>
							<dd class={k === "Status" ? `tone-${tone}` : undefined}>{v}</dd>
						</div>
					))}
					{r.agent && machine && (
						<div>
							<dt>Sandbox</dt>
							<dd>
								<a href={`/a/${encodeURIComponent(machine.id)}/${encodeURIComponent(r.agent)}`} onClick={(e) => (e.preventDefault(), onOpenAgent(machine.id, r.agent!))}>
									Open the agent
								</a>
							</dd>
						</div>
					)}
				</dl>
				{answer && (
					<div class="run-actions" role="toolbar" aria-label="This run's answer">
						<Button class="btn-quiet run-action" icon={Icon.copy} aria-label="Copy as Markdown" title="Copy as Markdown" onClick={() => void copy()}>
							<span class="run-action-label">Copy as Markdown</span>
						</Button>
						<Button class="btn-quiet run-action" icon={Icon.download} aria-label="Download .html" title="Download as one HTML file" onClick={download}>
							<span class="run-action-label">Download .html</span>
						</Button>
					</div>
				)}
			</header>
			{failed && <p class="run-error tone-bad">{r.message}</p>}
			{r.note && <p class="hint">{noteText(r.note)}</p>}
			<ArtifactsPanel list={ofRun(artifacts.list, r.schedule, r.id)} />
			{answer ? (
				<article class="run-answer" dangerouslySetInnerHTML={{ __html: html }} />
			) : output ? (
				<section class="run-terminal">
					<p class="hint">No answer could be read from this agent's own transcript (some agents keep none dine reads), so this is the end of its terminal when the run finished.</p>
					<pre>{output}</pre>
				</section>
			) : (
				<p class="hint">{r.status === "queued" || r.status === "running" ? "The result shows here when the run finishes." : "No result was saved for this run."}</p>
			)}
		</main>
	);
}
