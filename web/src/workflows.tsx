// Workflows: each a saved set of settings a run uses exactly (agent, model,
// credentials, network, machine, size). Only the prompt and files differ per
// run; changing the rest is an edit. The sidebar lists them, each has a page
// saying what it can do, and the editor changes them.

import { BrowserField } from "./browser-profiles";
import { handOff, takeHandOff, whenText, type HandOff } from "./proposal-forms";
import { gets, ProposalFacts } from "./proposal-facts";
import { ArtifactsPanel } from "./artifact-page";
import { useArtifacts } from "./artifacts-store";
import { ofRun } from "./artifacts-view";
import type { ComponentChildren } from "preact";
import { useEffect, useState } from "preact/hooks";
import type { Dine, MachineState } from "./dine";
import type { AgentDef, CredInfo, Warning } from "./types";
import { agentLine, blankDef, capabilities, withCredential, credFacts, defRunKey, netWords, scopeTag, slugId, warnings, type Capability } from "./agent-defs";
import { ModelNeeds, ModelPicker, modelLabel, useModels } from "./model-picker";
import { fitOf, harnessFor } from "./models-view.ts";
import { startMachine, useAgentDefs } from "./agent-defs-store";
import { NewAgent } from "./new-agent";
import { workflowFill } from "./workflow-fill";
import { AgentChoices, MachineField, ReachNote, useMachineReach, usePresets } from "./agent-fields";
import { reachFor } from "./reach";
import { Combobox } from "./combobox";
import { ConfirmButton } from "./confirm";
import { copy } from "./copy";
import { useBack } from "./page-header";
import { Disclosure } from "./disclosure";
import { IconPicker, WorkflowIcon } from "./workflow-icons";
import { defParts, defSummary, editorSummaries } from "./form-summary";
import { TagBadges } from "./tag-badges";
import { credLabel, credScope, credTitle } from "./cred-identity";
import { CredToggle, credOf, GetsCreds } from "./cred-name";
import { reachLabel } from "./intent";
import { goTo, Link } from "./link";
import { NetworkField } from "./network-field";
import { formOf, networkOf } from "./network";
import { agentFor } from "./presets";
import { lastResult, ownerZone, runsOf, showTime } from "./schedules-view";
import { passedLine } from "./run-strip";
import { RunHistory, RunStrip } from "./run-strip-view";
import { sandboxOf } from "./schedules";
import { Button, ButtonLink, Icon, toast } from "./ui";
import "./schedules.css";
import "./workflows.css";
import { ToggleRow } from "./settings-row";
import { ShareButton, usePeople } from "./share";
import { shareLine } from "./share-view.ts";
import { browserSummary } from "./chrome-profiles-view";
import { isBare } from "./bare";
import { BareBadge, BARE_NO_DELEGATE, ProfileField } from "./bare-view";
import { Dictate } from "./dictate-field";

/** The settings a start uses, in one short line each, for a locked workflow's facts. Credentials read by their account, with their tags. */
export function defFacts(dine: Dine, d: AgentDef, creds: CredInfo[]): [string, ComponentChildren][] {
	const machine = d.machine ? (dine.states.get(d.machine)?.machine.name ?? d.machine) : "Any machine that holds its credentials";
	const cred = (ref: string) => {
		const c = credOf(ref, creds);
		if (typeof c === "string") return c;
		const title = c.connection || c.oauth ? `${credLabel(c).title} (${credScope(c)})` : credLabel(c).title;
		return (
			<>
				{title}
				<TagBadges tags={c.tags} />
			</>
		);
	};
	const out: [string, ComponentChildren][] = [
		["Agent", agentLine(d)],
		["Machine", machine],
		[
			"Credentials",
			d.credentials.length ? (
				<ul class="def-creds">
					{d.credentials.map((ref) => (
						<li key={ref}>{cred(ref)}</li>
					))}
				</ul>
			) : (
				"None"
			),
		],
		["Network", netWords(d.network)],
		["Repositories", d.repos.length ? d.repos.join(", ") : "An empty project"],
		["Profile", isBare(d) ? (d.bare?.notify ? "Bare, can notify you" : "Bare") : "Full"],
		["Starts other agents", d.delegate && !isBare(d) ? "Yes" : "No"],
		["Browser", browserSummary(d.browser_profiles ?? [])],
	];
	if (d.size?.cpus || d.size?.memory_mib) out.push(["Size", [d.size.cpus ? `${d.size.cpus} CPUs` : "", d.size.memory_mib ? `${d.size.memory_mib / 1024} GB` : ""].filter(Boolean).join(", ")]);
	return out;
}

/** A workflow's settings, read only, folded to its agent, credentials (with their tags) and network. `note`: how a start or run uses them. */
export function LockedDef({ dine, def, warnings, creds, note }: { dine: Dine; def: AgentDef; warnings: Warning[]; creds: CredInfo[]; note: string }) {
	const parts = defParts(def, creds);
	return (
		<Disclosure
			section="def-settings"
			title="Settings"
			icon={<WorkflowIcon name={def.icon} size={14} />}
			summary={defSummary(def, warnings, creds)}
			value={
				<span class="def-summary">
					{parts.agent} ·{" "}
					{parts.creds.length
						? parts.creds.map((c, i) => (
								<span key={c.ref}>
									{i > 0 && " + "}
									{c.title}
									<TagBadges tags={c.tags} />
								</span>
							))
						: "No credentials"}{" "}
					· {parts.network}
				</span>
			}
		>
			<section class="def-locked" aria-label={`Settings of ${def.name}`}>
				<p>
					<Icon.info size={14} />
					<span>
						{note}{" "}
						<Link to={{ name: "workflow-edit", id: def.id }} class="link">
							Edit the workflow
						</Link>{" "}
						to change them.
					</span>
				</p>
				<dl>
					{defFacts(dine, def, creds).map(([k, v]) => (
						<div key={k} style="display: contents">
							<dt>{k}</dt>
							<dd>{v}</dd>
						</div>
					))}
				</dl>
				{def.setup && (
					<p class="def-setup">
						<Icon.info size={16} />
						<span>{def.setup}</span>
					</p>
				)}
				<WarningList list={warnings} />
			</section>
		</Disclosure>
	);
}

/** Warnings as a short list; a note reads quieter than a warning. */
export function WarningList({ list }: { list: Warning[] }) {
	if (!list.length) return null;
	return (
		<ul class="def-warnings">
			{list.map((w) => (
				<li key={w.code} class={`def-warning is-${w.level}`}>
					{w.level === "warn" ? <Icon.alert size={16} /> : <Icon.info size={16} />}
					<span>{w.text}</span>
				</li>
			))}
		</ul>
	);
}

/** /workflows: every workflow as a card, each leading to its own page. */
export function WorkflowsPage({ dine }: { dine: Dine }) {
	const { data } = useAgentDefs(dine);
	const zone = ownerZone();
	const now = Math.floor(Date.now() / 1000);
	const runs = data.defs.flatMap((d) => runsOf(defRunKey(d.id), data.runs));
	const day = runs.filter((r) => r.created_ms > Date.now() - 86_400_000).length;
	const last = runs.reduce<number | null>((t, r) => (r.finished_ms && (!t || r.finished_ms > t) ? r.finished_ms : t), null);
	return (
		<main class="content settings-page wf-list-page">
			<div class="sched-head">
				<div>
					<h1>Workflows</h1>
					<p class="sub">An agent with its own settings, ready to start: agent, model, credentials, network and machine. Only the prompt changes per run.</p>
				</div>
				<ButtonLink class="btn-primary" to={{ name: "workflow-new" }} icon={Icon.plus}>
					New workflow
				</ButtonLink>
			</div>
			<Failed error={data.error} />
			{!data.loaded && <span class="skeleton" style="height: 160px" />}
			{data.loaded && data.defs.length === 0 && !data.error && (
				<div class="panel empty-panel">
					<Icon.layers size={20} />
					<p class="hint">No workflows yet.</p>
				</div>
			)}
			{data.defs.length > 0 && (
				<dl class="sched-sum">
					<div>
						<dt>Workflows</dt>
						<dd>{data.defs.length}</dd>
					</div>
					<div>
						<dt>Runs, last 24 hours</dt>
						<dd>{day}</dd>
					</div>
					<div>
						<dt>Last run</dt>
						<dd>{last ? showTime(Math.floor(last / 1000), zone, now) : "Not run yet"}</dd>
					</div>
				</dl>
			)}
			<ul class="sched-cards">
				{data.defs.map((d) => {
					const mine = runsOf(defRunKey(d.id), data.runs);
					const res = lastResult(mine);
					return (
						<li key={d.id} class="sched-card wf-card">
							<div class="sched-top">
								<div class="wf-id">
									<DefIcon d={d} />
									<div class="sched-id">
										<h2 class="sched-name">
											<Link to={{ name: "workflow", id: d.id }}>{d.name}</Link>
											<Badges d={d} />
										</h2>
										{d.description && <p class="sched-what">{d.description}</p>}
									</div>
								</div>
								<div class="sched-acts">
									<ButtonLink class="btn-quiet sched-run" to={{ name: "workflow", id: d.id }} icon={Icon.play} aria-label={`Start ${d.name}`}>
										<span class="sched-run-label">Start</span>
									</ButtonLink>
									<Link to={{ name: "workflow-edit", id: d.id }} class="icon-btn" label={`Edit ${d.name}`}>
										<Icon.pencil size={16} />
									</Link>
									<Link to={{ name: "workflow-runs", id: d.id }} class="icon-btn" label={`Runs and details of ${d.name}`}>
										<Icon.list size={16} />
									</Link>
								</div>
							</div>
							<dl class="sched-facts">
								<div>
									<dt>Agent</dt>
									<dd>{agentLine(d)}</dd>
								</div>
								<div>
									<dt>Last run</dt>
									<dd class="sched-last">
										{mine[0] && (res.tone === "good" ? <Icon.check size={15} /> : res.tone === "bad" ? <Icon.close size={15} /> : null)}
										<span class={`tone-${res.tone}`}>{res.text}</span>
										{mine[0]?.finished_ms ? <span class="sched-when">{showTime(Math.floor(mine[0].finished_ms / 1000), zone, now)}</span> : null}
									</dd>
								</div>
								<div>
									<dt>
										Recent runs{mine.length > 0 && <span> · {passedLine(mine, 12)}</span>}
									</dt>
									<dd class="sched-strip">
										<RunStrip runs={mine} to={(r) => ({ name: "workflow-run", id: d.id, run: r.id })} />
									</dd>
								</div>
							</dl>
						</li>
					);
				})}
			</ul>
			{data.defs.length > 0 && (
				<ul class="sched-legend" aria-label="What the run colours mean">
					<li>
						<i class="is-good" aria-hidden="true" />
						Done
					</li>
					<li>
						<i class="is-bad" aria-hidden="true" />
						Failed
					</li>
					<li>
						<i class="is-quiet" aria-hidden="true" />
						Skipped
					</li>
				</ul>
			)}
		</main>
	);
}

function Failed({ error }: { error: string | null }) {
	return error ? (
		<p class="settings-failed" role="alert">
			<Icon.alert size={18} />
			<span>{error}</span>
		</p>
	) : null;
}

function DefIcon({ d }: { d: AgentDef }) {
	return (
		<span class="def-icon" aria-hidden="true">
			<WorkflowIcon name={d.icon} size={20} />
		</span>
	);
}

function Badges({ d }: { d: AgentDef }) {
	return (
		<>
			<BareBadge of={d} />
			{d.builtin && <span class="badge">Example</span>}
			{d.setup && <span class="badge def-setup-badge">Needs setup</span>}
		</>
	);
}

/** The credentials of the machine a workflow runs on (its pinned one, else the first online), null while they load. */
function useCreds(dine: Dine, d: AgentDef | undefined): { creds: CredInfo[] | null; m: MachineState | undefined } {
	const states = [...dine.states.values()];
	const m = d?.machine ? dine.states.get(d.machine) : (states.find((s) => s.link === "online") ?? states[0]);
	const [creds, setCreds] = useState<CredInfo[] | null>(null);
	const online = m?.link === "online";
	useEffect(() => {
		if (!m || !online) return;
		let live = true;
		setCreds(null);
		void dine.request(m.machine, { op: "cred_list" }).then(
			(r) => live && setCreds(r.result === "credentials" ? r.credentials : []),
			() => live && setCreds([]),
		);
		return () => {
			live = false;
		};
	}, [m?.machine.id, online]);
	return { creds, m };
}

const TOPIC_ICON: Record<Capability["topic"], typeof Icon.bot> = { agent: Icon.bot, machine: Icon.server, repos: Icon.repo, credential: Icon.key, network: Icon.network, agents: Icon.layers };

/** /workflows/<id>: what the workflow can do, what it still needs, its actions and its runs. */
/**
 * A workflow opened from the sidebar, the command bar or a list: New agent,
 * filled with every value the workflow saves, all editable. Start makes a
 * plain agent; the workflow stays as it is (Edit workflow changes it).
 */
export function WorkflowStart({ dine, id, onStarted }: { dine: Dine; id: string; onStarted: (machine: string, agent: string) => void }) {
	const { data } = useAgentDefs(dine);
	const def = data.defs.find((d) => d.id === id);
	if (!def)
		return data.loaded ? (
			<main class="page">
				<p class="error-text">No workflow {id}.</p>
			</main>
		) : (
			<span class="skeleton" style="height: 160px" />
		);
	return <NewAgent key={def.id} dine={dine} onStarted={onStarted} fill={workflowFill(def)} />;
}

export function WorkflowPage({ dine, id, onOpenAgent }: { dine: Dine; id: string; onOpenAgent: (machine: string, agent: string) => void }) {
	const { data, store } = useAgentDefs(dine);
	const d = data.defs.find((x) => x.id === id);
	const { creds, m } = useCreds(dine, d);
	const { data: artifacts } = useArtifacts(dine);
	const [busy, setBusy] = useState(false);
	if (!d)
		return (
			<main class="content settings-page">
				<Failed error={data.error} />
				{data.loaded ? (
					<div class="panel empty-panel">
						<Icon.layers size={20} />
						<p class="hint">No workflow {id}. It may have been deleted.</p>
					</div>
				) : (
					<span class="skeleton" style="height: 320px" />
				)}
			</main>
		);
	const machines = Object.fromEntries([...dine.states.values()].map((s) => [s.machine.id, s.machine.name]));
	const caps = capabilities(d, creds, machines);
	const target = startMachine(dine, d, m?.machine.id ?? null);
	const why = d.setup ? "Finish setting it up first: it needs a Google credential." : !target ? "No machine to run it on." : target.link !== "online" ? `${target.machine.name} is ${target.link}; ${d.name} runs only there.` : null;
	const runs = runsOf(defRunKey(d.id), data.runs);
	const run = async () => {
		if (!target || why) return;
		// A run needs a prompt: without a default one, New agent asks for it.
		if (!d.prompt.trim()) return goTo({ name: "new", from: d.id });
		setBusy(true);
		try {
			const r = await dine.request(target.machine, { op: "agent_def_start", id: d.id });
			if (r.result !== "created") throw new Error(r.result === "error" ? r.message : `Unexpected reply: ${r.result}`);
			toast(`Started ${d.name}`);
			void store.reload();
			onOpenAgent(target.machine.id, r.agent);
		} catch (e) {
			toast(e instanceof Error ? e.message : String(e), "bad");
		} finally {
			setBusy(false);
		}
	};
	const duplicate = async () => {
		const name = `${d.name} copy`;
		const copy: AgentDef = { ...d, id: slugId(name, [...data.defs.map((x) => x.id), "new"]), name, builtin: false, deleted: false, owner: null, created_ms: 0, updated_ms: 0, shared: [], lend_credentials: false };
		try {
			await store.send({ op: "agent_def_save", def: copy }, m);
			toast(`Made ${name}`);
			goTo({ name: "workflow-edit", id: copy.id });
		} catch (e) {
			toast(e instanceof Error ? e.message : String(e), "bad");
		}
	};
	return (
		<main class="content settings-page wf-page">
			<div class="page-head wf-head">
				<DefIcon d={d} />
				<div>
					<h1>
						{d.name}
						<Badges d={d} />
					</h1>
					{d.description && <p class="sub">{d.description}</p>}
				</div>
			</div>
			<div class="wf-actions">
				<Button class="btn-primary" icon={Icon.play} busy={busy} why={why} onClick={() => void run()}>
					Run now
				</Button>
				<ButtonLink class="btn-quiet" to={{ name: "schedule-new", def: d.id }} icon={Icon.clock}>
					Schedule
				</ButtonLink>
				<ButtonLink class="btn-quiet" to={{ name: "workflow-edit", id: d.id }} icon={Icon.pencil}>
					Edit
				</ButtonLink>
				<Button class="btn-quiet" icon={Icon.copy} onClick={() => void duplicate()}>
					Duplicate
				</Button>
				{!d.builtin && (
					<ConfirmButton class="btn-quiet" label={`Delete ${d.name}`} confirm="Delete?" onConfirm={() => void store.send({ op: "agent_def_remove", id: d.id }).then(() => (toast(`Deleted ${d.name}`), goTo({ name: "workflows" })), (e) => toast(String(e instanceof Error ? e.message : e), "bad"))} icon={Icon.trash}>
						Delete
					</ConfirmButton>
				)}
			</div>
			{d.setup && <SetupSteps d={d} machine={d.machine ? { id: d.machine, name: machines[d.machine] ?? d.machine } : null} />}
			<section class="panel wf-caps" aria-labelledby="wf-caps-h">
				<h2 class="panel-title" id="wf-caps-h">
					<Icon.lock size={16} />
					What it can do
				</h2>
				<ul>
					{caps.map((c, i) => {
						const I = TOPIC_ICON[c.topic];
						return (
							<li key={i} class={c.risk ? "is-risk" : undefined}>
								<I size={16} />
								<span>{c.text}</span>
							</li>
						);
					})}
				</ul>
				{d.untrusted_input && <p class="hint">It reads untrusted content (email, web pages, issues), which may try to steer it.</p>}
				<WarningList list={data.warnings[d.id] ?? []} />
			</section>
			<section class="panel wf-runs" aria-labelledby="wf-runs-h">
				<h2 class="panel-title" id="wf-runs-h">
					<Icon.clock size={16} />
					Runs
				</h2>
				<RunStrip runs={runs} to={(r) => ({ name: "workflow-run", id: d.id, run: r.id })} />
				{runs.length > 0 && <RunHistory runs={runs} to={(r) => ({ name: "workflow-run", id: d.id, run: r.id })} sandbox={sandboxOf(dine)} />}
			</section>
			<ArtifactsPanel list={ofRun(artifacts.list, defRunKey(d.id))} />
		</main>
	);
}

/** A command to run elsewhere, with a button that copies it. */
function CommandLine({ cmd }: { cmd: string }) {
	return (
		<div class="wf-cmd">
			<code>{cmd}</code>
			<Button class="btn-quiet" icon={Icon.copy} aria-label={`Copy ${cmd}`} title="Copy" onClick={() => void copy(cmd).then((ok) => toast(ok ? "Copied" : "Could not copy", ok ? "ok" : "bad"))} />
		</div>
	);
}

/** What a workflow that waits for a Google credential needs, step by step: connect Google on the machine that will run it, then choose the connection. */
function SetupSteps({ d, machine }: { d: AgentDef; machine: { id: string; name: string } | null }) {
	const on = machine?.name ?? "the machine that will run it";
	return (
		<section class="panel wf-setup" aria-labelledby="wf-setup-h">
			<h2 class="panel-title" id="wf-setup-h">
				<Icon.info size={16} />
				Set it up: it needs a Google connection
			</h2>
			<p class="hint">{d.name} reads Google data with the gws CLI and cannot run until it holds a Google connection. You sign in on Google's page; {on} keeps the account, and neither the browser nor the agent ever sees a token.</p>
			<ol>
				<li>
					<span>Connect Google on {on} with only the access it needs. To read mail, that is Gmail read-only, chosen when the list opens.</span>
					<ButtonLink class="btn-primary" to={{ name: "config", section: "connectors", ...(machine ? { machine: machine.id } : {}) }} icon={Icon.plug}>
						Connect Google
					</ButtonLink>
				</li>
				<li>
					<span>Edit {d.name} and turn on the connection, named "Google · your account · Gmail read-only". Its network then lists the hosts Gmail needs.</span>
					<ButtonLink class="btn-quiet" to={{ name: "workflow-edit", id: d.id }} icon={Icon.pencil}>
						Choose the connection
					</ButtonLink>
				</li>
			</ol>
			<p class="hint">Without a browser, a gws sign-in can be imported on the machine instead:</p>
			<CommandLine cmd={GWS_IMPORT} />
		</section>
	);
}

const GWS_IMPORT = "dine cred import-gws ~/.config/gws";

/** /workflows/new and /workflows/<id>/edit: the full form, saving the settings every run uses. */
export function WorkflowEditPage({ dine, id }: { dine: Dine; id: string | null }) {
	const { data, store } = useAgentDefs(dine);
	const back = useBack();
	const d = id ? data.defs.find((x) => x.id === id) : null;
	// What the command bar filled in, for a new one.
	const [proposed] = useState(() => (id ? null : takeHandOff("workflow")));
	if (id && !d)
		return (
			<main class="content settings-page">
				<Failed error={data.error} />
				{data.loaded ? <p class="hint">No workflow {id}.</p> : <span class="skeleton" style="height: 320px" />}
			</main>
		);
	return (
		<main class="content settings-page">
			<DefEditor
				key={id ?? "new"}
				dine={dine}
				initial={d ?? null}
				start={proposed}
				taken={[...data.defs.map((x) => x.id), "new"]}
				onDone={back}
				onSave={async (def, on) => {
					await store.send({ op: "agent_def_save", def }, on);
					// The sentence said when it runs: its schedule comes next, filled in.
					if (proposed?.when) {
						handOff({ form: "schedule", draft: { repos: [], def: def.id, name: def.name, when: proposed.when }, asked: proposed.asked });
						toast(`Saved ${def.name}. Now its schedule.`);
						goTo({ name: "schedule-new", def: def.id }, { replace: true });
						return;
					}
					toast(d ? "Saved" : `Saved ${def.name}`);
					goTo({ name: "workflow-runs", id: def.id }, { replace: true });
				}}
			/>
		</main>
	);
}

const MEMORY: [number | null, string][] = [
	[null, "As New agent gives"],
	[1024, "1 GB"],
	[2048, "2 GB"],
	[4096, "4 GB"],
	[8192, "8 GB"],
];

/** The editor: every setting a start of this agent uses. */
function DefEditor({ dine, initial, start, taken, onSave, onDone }: { dine: Dine; initial: AgentDef | null; start?: Extract<HandOff, { form: "workflow" }> | null; taken: string[]; onSave: (d: AgentDef, on: MachineState | undefined) => Promise<void>; onDone: () => void }) {
	const [d, setD] = useState<AgentDef>(initial ?? start?.draft ?? blankDef());
	const set = (p: Partial<AgentDef>) => setD((x) => ({ ...x, ...p }));
	const machine = d.machine ?? "any";
	// Credentials, agents and models are listed from the pinned machine, else the first online one.
	const { creds, m } = useCreds(dine, d);
	const wanted = d.harness.kind === "preset" ? d.harness.id : d.harness.kind;
	const { presets, preset } = usePresets(dine, m, wanted);
	const [command, setCommand] = useState(d.harness.kind === "command" ? d.harness.line : "");
	const catalog = useModels(dine, m?.machine);
	const [err, setErr] = useState<string | null>(null);
	const [saving, setSaving] = useState(false);
	const isPi = preset?.id === "pi";
	const credHosts = [...new Set((creds ?? []).filter((c) => d.credentials.includes(c.id || c.name)).flatMap((c) => c.hosts))];
	const fleet = useMachineReach(dine);
	const reach = reachFor((creds ?? []).filter((c) => d.credentials.includes(c.id || c.name)), machine, fleet);
	const live = warnings(d, credFacts(creds ?? []));
	const hasOauth = (creds ?? []).some((c) => d.credentials.includes(c.id || c.name) && c.oauth);
	const { people, owns } = usePeople(dine, m?.machine);
	// A new one, or a built-in saved now, is the saver's.
	const mine = !initial || !!initial.builtin || owns(initial.owner);
	const sum = editorSummaries(d, creds, live, Object.fromEntries([...dine.states.values()].map((x) => [x.machine.id, x.machine.name])));

	// A model the agent cannot run picks the agent that can; its credential joins the workflow's, where it shows.
	const pickModel = (v: string) => {
		const provider = modelLabel(catalog.providers, v).provider;
		const h = v ? harnessFor(catalog.providers ?? [], v) : null;
		if (h && provider && !provider.harnesses.includes(wanted)) pickAgent(h);
		const f = provider ? fitOf(provider) : null;
		const add = f?.kind === "ready" ? f.credential : null;
		setD((x) => ({ ...x, model: v || null, credentials: add && !x.credentials.includes(add) ? [...x.credentials, add] : x.credentials }));
	};
	const pickAgent = (id: string) => {
		const p = presets?.find((x) => x.id === id);
		if (!p) return;
		// A model belongs to its agent: another agent starts on its own default.
		set({ harness: agentFor(p, command, "").harness, model: id === wanted ? d.model : null });
	};
	const save = async (e: Event) => {
		e.preventDefault();
		if (!d.name.trim()) return setErr("Give the workflow a name.");
		if (!preset) return setErr("Pick an agent.");
		if (preset.id === "command" && !command.trim()) return setErr("Write the command to run.");
		setSaving(true);
		setErr(null);
		try {
			const harness = agentFor(preset, command, "").harness;
			const now = Date.now();
			await onSave({ ...d, ...(isBare(d) ? { delegate: false } : {}), id: d.id || slugId(d.name, taken), name: d.name.trim(), harness, builtin: false, model: d.model?.trim() || null, done_title: d.done_title?.trim() || null, created_ms: d.created_ms || now, updated_ms: now }, m);
		} catch (x) {
			setErr(x instanceof Error ? x.message : String(x));
			setSaving(false);
		}
	};

	return (
		<form class="panel def-form" onSubmit={(e) => void save(e)} noValidate>
			<h3 class="panel-title">
				{initial ? <Icon.pencil size={16} /> : <Icon.plus size={16} />}
				{initial ? `Edit ${initial.name}` : "New workflow"}
			</h3>
			{start && (
				<ProposalFacts
					asked={start.asked}
					then={start.when ? "save it and set its schedule" : "save it"}
					facts={[
						{ icon: Icon.network, text: `Can reach: ${reachLabel(d.network)}` },
						{ icon: Icon.key, text: `Gets: ${gets(creds === null ? null : d.credentials.map((n) => credTitle(n, creds)))}`, node: <GetsCreds creds={creds === null ? null : d.credentials.map((n) => credOf(n, creds))} /> },
						...(start.when ? [{ icon: Icon.clock, text: `Runs: ${whenText(start.when)}, set on the next page once it is saved` }] : []),
					]}
				/>
			)}
			{d.setup && (
				<p class="def-setup">
					<Icon.info size={16} />
					<span>{d.setup}</span>
				</p>
			)}
			<div class="field">
				<label for="def-name"><Icon.tag size={14} /> Name</label>
				<input id="def-name" class="input" value={d.name} maxLength={60} onInput={(e) => set({ name: e.currentTarget.value })} placeholder="Inbox triage" />
			</div>
			<Disclosure section="wf-icon" title="Icon" icon={<WorkflowIcon name={d.icon} size={14} />} summary={{ text: d.icon || "workflow", attention: null }}>
				<IconPicker value={d.icon || "workflow"} onChange={(icon) => set({ icon })} />
			</Disclosure>
			<div class="field">
				<label for="def-desc"><Icon.info size={14} /> Description</label>
				<input id="def-desc" class="input" value={d.description} maxLength={300} onInput={(e) => set({ description: e.currentTarget.value })} placeholder="What it is for" />
			</div>
			<div class="field">
				<span class="label" id="agent-label"><Icon.bot size={14} /> Agent</span>
				<AgentChoices presets={presets} preset={preset} machineName={m?.machine.name ?? "the machine"} onPick={pickAgent} command={command} onCommand={setCommand} />
			</div>
			{preset && (isPi || preset.id === "claude" || preset.id === "codex") && (
				<div class="field">
					<label for="def-model"><Icon.cpu size={14} /> Model</label>
					<ModelPicker id="def-model" providers={catalog.providers} value={d.model ?? ""} onChange={pickModel} defaultDetail={`What ${preset.name} starts on by itself`} />
					<ModelNeeds providers={catalog.providers} value={d.model ?? ""} />
				</div>
			)}
			<div class="field">
				<label for="def-instructions"><Icon.file size={14} /> Instructions</label>
				<Dictate dine={dine} onValue={(v) => set({ instructions: v })}>
					<textarea id="def-instructions" class="textarea" rows={4} value={d.instructions} onInput={(e) => set({ instructions: e.currentTarget.value })} placeholder="Added to the agent's system prompt. What it is, and what it must never do." />
				</Dictate>
			</div>
			<div class="field">
				<label for="def-prompt"><Icon.file size={14} /> Default prompt</label>
				<Dictate dine={dine} onValue={(v) => set({ prompt: v })}>
					<textarea id="def-prompt" class="textarea" rows={3} value={d.prompt} onInput={(e) => set({ prompt: e.currentTarget.value })} placeholder="What a start does when it brings no prompt" />
				</Dictate>
			</div>
			<Disclosure section="wf-repos" title="Repositories" icon={<Icon.repo size={14} />} summary={sum.repos}>
				<div class="field">
					<label for="def-repos"><Icon.repo size={14} /> Repositories</label>
					<input id="def-repos" class="input mono" value={d.repos.join(" ")} onInput={(e) => set({ repos: e.currentTarget.value.split(/\s+/).filter(Boolean) })} placeholder="None: an empty project" autoCapitalize="off" spellcheck={false} />
				</div>
			</Disclosure>
			<ProfileField
				profile={isBare(d) ? "bare" : "full"}
				notify={!!d.bare?.notify}
				onProfile={(p) => setD(({ bare: _, ...x }) => (p === "bare" ? { ...x, bare: {}, delegate: false } : x))}
				onNotify={(on) => set({ bare: on ? { notify: true } : {} })}
				disabled={saving}
			/>
			<Disclosure section="wf-machine" title="Machine" icon={<Icon.server size={14} />} summary={sum.machine}>
				<MachineField dine={dine} value={machine} onChange={(v) => set({ machine: v === "any" ? null : v })} any={{ hint: "Starts on whichever machine you start it from, if that machine reaches its credentials." }} />
				<ReachNote dine={dine} problem={reach} onPick={(v) => set({ machine: v })} />
			</Disclosure>
			<Disclosure section="wf-credentials" title="Credentials" icon={<Icon.key size={14} />} summary={sum.credentials}>
				<div class="field">
					<span class="label" id="def-creds"><Icon.key size={14} /> Credentials</span>
					<small class="hint">Exactly these, nothing else. Listed from {m?.machine.name ?? "the machine"}.</small>
					{creds === null ? (
						<p class="hint">Loading credentials…</p>
					) : creds.length === 0 ? (
						<p class="hint">No credentials stored on {m?.machine.name}.</p>
					) : (
						<ul class="toggles def-creds" aria-labelledby="def-creds">
							{creds.map((c) => {
								const id = c.id || c.name;
								const on = d.credentials.includes(id);
								const tag = c.oauth ? scopeTag(c.oauth.scopes) : null;
								return (
									<li key={id}>
										<CredToggle c={c} badge={tag && <span class={`badge ${tag === "read-only" ? "def-ro" : "def-rw"}`}>{tag === "read-only" ? "Read-only" : "Can change"}</span>} aria-label={`Give it ${credLabel(c).title}`} checked={on} onChange={() => setD((x) => withCredential(x, c, !on, creds))} />
									</li>
								);
							})}
						</ul>
					)}
					{d.untrusted_input && <small class="hint">It reads untrusted content: give it read-only credentials, such as a Google connection with Gmail read-only, so even a hijacked agent cannot send mail.</small>}
				</div>
			</Disclosure>
			<Disclosure section="wf-network" title="Network" icon={<Icon.network size={14} />} summary={sum.network}>
				<NetworkField idPrefix="def-net" form={formOf(d.network)} onChange={(f) => set({ network: networkOf(f) })} credHosts={credHosts} credWhere="its credentials" disabled={saving} />
			</Disclosure>
			<BrowserField dine={dine} idPrefix="wf" value={d.browser_profiles ?? []} onChange={(v) => set({ browser_profiles: v })} network={d.network} untrusted={d.untrusted_input} />
			<Disclosure section="wf-size" title="Sandbox size" icon={<Icon.cpu size={14} />} summary={sum.size}>
				<div class="field-pair">
					<div class="field">
						<label for="def-cpus"><Icon.cpu size={14} /> CPUs</label>
						<input id="def-cpus" class="input" type="number" min={1} max={64} value={d.size?.cpus ?? ""} placeholder="As New agent gives" onInput={(e) => { const n = Number(e.currentTarget.value) || null; set({ size: n || d.size?.memory_mib ? { cpus: n, memory_mib: d.size?.memory_mib ?? null } : null }); }} />
					</div>
					<div class="field">
						<label for="def-mem"><Icon.memory size={14} /> Memory</label>
						<Combobox id="def-mem" label="Memory" value={String(d.size?.memory_mib ?? "")} options={MEMORY.map(([v, label]) => ({ value: String(v ?? ""), label }))} onChange={(v) => { const mib = v ? Number(v) : null; set({ size: mib || d.size?.cpus ? { cpus: d.size?.cpus ?? null, memory_mib: mib } : null }); }} />
					</div>
				</div>
			</Disclosure>
			<Disclosure section="wf-sharing" title="Sharing" icon={<Icon.share size={14} />} summary={{ text: shareLine(d.shared ?? []), attention: null }}>
				<div class="share-row">
					<ShareButton what="this workflow" useWord="run" value={d.shared ?? []} people={people} disabled={!mine} onSave={async (v) => (set({ shared: v }), true)} />
					<span class="hint">{mine ? "Saved with the workflow. People you share it with run it as themselves." : "Only its owner shares it."}</span>
				</div>
				<ToggleRow title="Runs use this workflow's credentials" detail="Off, someone you share it with runs it with their own credentials of the same names. On, it gets the ones it names; they never see the values." aria-label="Runs use this workflow's credentials" checked={!!d.lend_credentials} disabled={!mine} onChange={() => set({ lend_credentials: !d.lend_credentials })} />
			</Disclosure>
			<Disclosure section="wf-behaviour" title="Behaviour" icon={<Icon.lock size={14} />} summary={sum.behaviour}>
				<ToggleRow title="Reads untrusted content" detail="Email, web pages, issues: text strangers wrote, which may try to steer the agent." aria-label="Reads untrusted content" checked={d.untrusted_input} onChange={() => set({ untrusted_input: !d.untrusted_input })} />
				<ToggleRow title="May start other agents" detail={isBare(d) ? BARE_NO_DELEGATE : "Off, it cannot start agents or add them to its sandbox."} aria-label="May start other agents" checked={d.delegate && !isBare(d)} disabled={isBare(d)} onChange={() => set({ delegate: !d.delegate })} />
				<ToggleRow title="Notify me when done" detail="Its answer is sent to whoever started it, by email and push as their settings allow. Off, a finished run shows only in the bell." aria-label="Notify me when done" checked={!!d.notify} onChange={() => set({ notify: !d.notify })} />
				<ToggleRow title="dine may nudge its agents" detail="On, dine types into its agents by itself: it tells one to continue when an error or a restart cut its turn short, and to push finished work it left. Off, the default, dine only shows these above the agent's terminal for you to send." aria-label="dine may nudge its agents" checked={!!d.auto_nudge} onChange={() => set({ auto_nudge: !d.auto_nudge })} />
				<div class="field">
					<label for="def-title"><Icon.bell size={14} /> Notification when it finishes</label>
					<input id="def-title" class="input" value={d.done_title ?? ""} maxLength={80} onInput={(e) => set({ done_title: e.currentTarget.value })} placeholder={`${d.name.trim() || "It"} finished`} />
				</div>
			</Disclosure>
			{(live.length > 0 || d.untrusted_input) && (
				<div class="def-check" aria-live="polite">
					<strong>Least privilege</strong>
					{live.length === 0 ? <p class="hint">Nothing it holds can send or write, and it reaches only the hosts listed.</p> : <WarningList list={live} />}
					{d.untrusted_input && !hasOauth && d.credentials.length === 0 && <p class="hint">Reading email needs a Google credential: sign gws in with only gmail.readonly, then run <code>{GWS_IMPORT}</code> on the machine.</p>}
				</div>
			)}
			{err && (
				<p class="field-error" role="alert">
					{err}
				</p>
			)}
			<div class="panel-actions">
				<Button type="button" class="btn-quiet" onClick={onDone} icon={Icon.close}>
					Cancel
				</Button>
				<Button class="btn-primary" type="submit" disabled={saving} busy={saving}>
					Save
				</Button>
			</div>
		</form>
	);
}

