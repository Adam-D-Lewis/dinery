// Scheduled work: at a time or on a repeat, start an agent on some
// repositories in a new sandbox, with a prompt. The machines keep and run
// the schedules; this lists them, edits them and shows how each run went.

import { takeHandOff, whenText } from "./proposal-forms";
import { reachLabel } from "./intent";
import { credLabel } from "./cred-identity";
import { gets, ProposalFacts } from "./proposal-facts";
import { DelegateField, delegateLabel } from "./delegate-field";
import { BrowserField } from "./browser-profiles";
import { useEffect, useRef, useState } from "preact/hooks";
import type { Dine } from "./dine";
import type { MachineInfo } from "./types";
import { Combobox } from "./combobox";
import { ConfirmButton } from "./confirm";
import { Segmented, ToggleGroup } from "./segmented";
import { NetworkField, useNetworkChoice } from "./network-field";
import { formOf, netLabel, networkOf } from "./network";
import { bareOf, isBare, NO_NETWORK, type Profile } from "./bare";
import { BareBadge, BARE_NO_DELEGATE, ProfileField } from "./bare-view";
import { Disclosure } from "./disclosure";
import { githubAsk, githubConns, githubForm, githubGiven, githubProblem } from "./github-access";
import { GithubAccessField } from "./github-access-field";
import { Button, Icon, toast } from "./ui";
import { DateTimeField, TimeField } from "./time-picker";
import { goTo, Link } from "./link";
import { useBack } from "./page-header";
import type { View } from "./view";
import { storeOf, type Data, type Store } from "./schedules-store";
import { describe, fromCron, toCron, type Recurrence } from "./recurrence";
import { RunHistory, RunStrip, type Sandbox } from "./run-strip-view";
import { agentName, lastResult, ownerZone, runsOf, sandboxTarget, savedAccess, scheduleSummary, showTime, targetLine, unixToZoned, whenLabel, zonedToUnix, type Keep, type Run, type Schedule, type Target } from "./schedules-view";
import { passedLine } from "./run-strip";
import { repoName } from "./repos";
import { AccessField, AgentField, MachineField, PromptField, ReachNote, repoLookup, useAccess, useMachineChoice, useMachineReach, usePresets, useRepoList } from "./agent-fields";
import { reachFor } from "./reach";
import { RepoPicker } from "./repo-picker";
import { recentStarts } from "./repos";
import { lastAgent } from "./presets";
import "./schedules.css";
import "./workflows.css";
import { useAgentDefs } from "./agent-defs-store";
import { LockedDef } from "./workflows";
import type { AgentDef } from "./types";
import { UserAvatar } from "./avatar-view";
import { DropZone, UploadProgress, useFileDrop } from "./attach";
import type { Attachment, Outgoing } from "./files";
import { ToggleRow } from "./settings-row";
import { ShareButton, usePeople } from "./share";
import { shareLine } from "./share-view.ts";
import { GetsCreds } from "./cred-name";
import { Dictate } from "./dictate-field";

export function useSchedules(dine: Dine): { data: Data; store: Store } {
	const store = storeOf(dine);
	const [, tick] = useState(0);
	useEffect(() => store.subscribe(() => tick((n) => n + 1)), [store]);
	return { data: store.data, store };
}

/** Where an agent's id says it lives: the machine whose workspace holds it. */
export function machineOfAgent(dine: Dine, agent: string): MachineInfo | undefined {
	const ws = agent.split(".")[0];
	for (const s of dine.states.values()) if (s.workspaces.some((w) => w.id === ws)) return s.machine;
	return undefined;
}

/** The row's second line: when, then which agent starts on what, and what is kept. */
function scheduleLine(dine: Dine, s: Schedule, defs: AgentDef[]): string {
	const machine = s.target.machine ? dine.states.get(s.target.machine)?.machine.name : undefined;
	const def = s.target.agent_def ? (defs.find((d) => d.id === s.target.agent_def)?.name ?? s.target.agent_def) : undefined;
	return `${whenLabel(s)} · ${targetLine(s.target, machine, def)}`;
}

export type SchedulesView = Extract<View, { name: "schedules" | "schedule" | "schedule-new" | "schedule-edit" }>;

/** The list, one schedule's own page with its run history, or the form for a new schedule or an existing one. */
export function Schedules({ dine, view }: { dine: Dine; view: SchedulesView }) {
	const { data, store } = useSchedules(dine);
	const defs = useAgentDefs(dine).data.defs;
	const [busy, setBusy] = useState<string | null>(null);
	const zone = ownerZone();
	const picked = view.name === "schedule" ? view.id : null;

	const act = async (id: string, f: () => Promise<void>, done?: string) => {
		setBusy(id);
		try {
			await f();
			if (done) toast(done);
		} catch (e) {
			toast(e instanceof Error ? e.message : String(e), "bad");
		} finally {
			setBusy(null);
		}
	};

	if (view.name === "schedule-new" || view.name === "schedule-edit") {
		const editing = view.name === "schedule-edit" ? data.schedules.find((s) => s.id === view.id) : null;
		if (editing === undefined)
			return (
				<main class="content settings-page">
					{data.loaded ? (
						<div class="panel empty-panel">
							<Icon.clock size={20} />
							<p class="hint">{data.error ?? "This schedule is not there any more. It may have been deleted."}</p>
						</div>
					) : (
						<span class="skeleton" style="height: 320px" />
					)}
				</main>
			);
		return (
			<Editor
				key={editing ? editing.id : "new"}
				dine={dine}
				initial={editing}
				startDef={view.name === "schedule-new" ? view.def : undefined}
				zone={zone}
				onSave={async (s) => {
					await store.send({ op: "schedule_save", schedule: s });
					goTo({ name: "schedule", id: s.id }, { replace: true });
					toast(editing ? "Saved" : "Scheduled");
				}}
			/>
		);
	}

	if (picked) {
		const s = data.schedules.find((x) => x.id === picked);
		if (!s)
			return (
				<main class="content settings-page">
					{data.loaded ? (
						<div class="panel empty-panel">
							<Icon.clock size={20} />
							<p class="hint">{data.error ?? "This schedule is not there any more. It may have been deleted."}</p>
						</div>
					) : (
						<span class="skeleton" style="height: 320px" />
					)}
				</main>
			);
		const runs = runsOf(s.id, data.runs);
		return (
			<div class="screen">
				<main class="content settings-page sched-page">
					<ul class="sched-cards">
						<ScheduleRow dine={dine} s={s} runs={runs} next={data.next[s.id]} defs={defs} busy={busy === s.id} act={act} store={store} page />
					</ul>
					<section aria-labelledby="run-history-head">
						<h2 class="run-history-head" id="run-history-head">
							Run history
						</h2>
						<RunHistory runs={runs} to={(r) => ({ name: "schedule-run", id: s.id, run: r.id })} sandbox={sandboxOf(dine)} />
					</section>
				</main>
			</div>
		);
	}

	const sorted = [...data.schedules].sort((a, b) => Number(a.paused) - Number(b.paused) || (data.next[a.id] ?? Infinity) - (data.next[b.id] ?? Infinity));
	const sum = scheduleSummary(data.schedules, data.next);
	const now = Math.floor(Date.now() / 1000);
	return (
		<div class="screen">
			<main class="content sched-list-page">
				<div class="sched-head">
					<div>
						<h1>Schedules</h1>
						<p class="sub">Start an agent on your repositories at a set time or on repeat. Each run gets a fresh sandbox.</p>
					</div>
					<Button class="btn-primary" onClick={() => goTo({ name: "schedule-new" })} icon={Icon.plus}>
						New schedule
					</Button>
				</div>
				{data.error && (
					<p class="settings-failed" role="alert">
						<Icon.alert size={18} />
						<span>{data.error}</span>
					</p>
				)}
				{!data.loaded && <span class="skeleton" style="height: 120px" />}
				{data.loaded && sorted.length === 0 && !data.error && (
					<div class="panel empty-panel">
						<Icon.clock size={20} />
						<p class="hint">Nothing scheduled. Try "every weekday at 9:00, start Claude Code on your repository to run the tests".</p>
					</div>
				)}
				{sorted.length > 0 && (
					<dl class="sched-sum">
						<div>
							<dt>Active</dt>
							<dd>
								{sum.active} <small>of {sum.total}</small>
							</dd>
						</div>
						<div>
							<dt>Next run</dt>
							<dd>{sum.next != null ? showTime(sum.next, zone, now) : "None planned"}</dd>
						</div>
						<div>
							<dt>Time zone</dt>
							<dd>{zone}</dd>
						</div>
					</dl>
				)}
				<ul class="sched-cards">
					{sorted.map((s) => (
						<ScheduleRow key={s.id} dine={dine} s={s} runs={runsOf(s.id, data.runs)} next={data.next[s.id]} defs={defs} busy={busy === s.id} act={act} store={store} />
					))}
				</ul>
				{sorted.length > 0 && (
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
		</div>
	);
}

/** A kept run's agent, to open from its run: null once its sandbox is gone. */
export function sandboxOf(dine: Dine): Sandbox {
	return (r) => {
		const machine = r.agent ? machineOfAgent(dine, r.agent) : undefined;
		return r.agent && machine ? { name: "agent", machine: machine.id, agent: r.agent } : null;
	};
}

/** One schedule: what it runs and when, its latest runs as a strip, and its actions. On its own page the title is a heading. */
/** What a schedule starts, in parts: its agent (or custom agent) and its repositories, the first ones by name. */
function whatParts(s: Schedule, defs: AgentDef[]): { agent: string; repos: string[]; more: number } {
	const t = s.target;
	if (t.agent_def) return { agent: defs.find((d) => d.id === t.agent_def)?.name ?? t.agent_def, repos: [], more: 0 };
	return { agent: agentName(t), repos: t.repos.slice(0, 1).map(repoName), more: Math.max(0, t.repos.length - 1) };
}

const RECENT = 12;

/** One schedule as a card: its name and state, when and what, then its actions and switch; under a rule, next run, last run and its recent runs. */
function ScheduleRow({ dine, s, runs, next: n, defs, busy, act, store, page }: { dine: Dine; s: Schedule; runs: Run[]; next: number | null | undefined; defs: AgentDef[]; busy: boolean; act: (id: string, f: () => Promise<void>, done?: string) => Promise<void>; store: Store; page?: boolean }) {
	const zone = ownerZone();
	const now = Math.floor(Date.now() / 1000);
	const res = lastResult(runs);
	const box = runs[0] ? sandboxOf(dine)(runs[0]) : null;
	// A workflow's run is bare when the workflow is.
	const bareFrom = s.target.agent_def ? defs.find((d) => d.id === s.target.agent_def) : s.target;
	const what = whatParts(s, defs);
	const machine = s.target.machine ? dine.states.get(s.target.machine)?.machine.name : undefined;
	const Title = page ? "h1" : "h2";
	return (
		<li class={`sched-card${s.paused ? " paused" : ""}`} id={`sched-${s.id}`}>
			<div class="sched-top">
				<div class="sched-id">
					<Title class="sched-name">
						{page ? s.name : <Link to={{ name: "schedule", id: s.id }}>{s.name}</Link>}
						<span class={`sched-state${s.paused ? "" : " on"}`}>{s.paused ? "Paused" : "Active"}</span>
						<BareBadge of={bareFrom} />
					</Title>
					<p class="sched-what" title={`${whenLabel(s)} · ${targetLine(s.target, machine, what.agent)}`}>
						<span>{whenLabel(s)}</span>
						<span class="sched-dot" aria-hidden="true">·</span>
						<span class="sched-agent">{what.agent}</span>
						{what.repos.map((r) => (
							<span key={r} class="sched-repo-part">
								<span class="sched-dot" aria-hidden="true">·</span>
								<code class="sched-repo">{r}</code>
							</span>
						))}
						{what.more > 0 && <span class="sched-more">+{what.more} more</span>}
					</p>
					{s.owner && (
						<span class="sched-owner">
							<UserAvatar dine={dine} email={s.owner} size={16} />
							{s.owner}
						</span>
					)}
				</div>
				<div class="sched-acts">
					<Button class="btn-quiet sched-run" disabled={busy} onClick={() => void act(s.id, () => store.send({ op: "schedule_run_now", id: s.id }), "Running now")} icon={Icon.play} aria-label={`Run ${s.name} now`}>
						<span class="sched-run-label">Run now</span>
					</Button>
					<button type="button" class="icon-btn" aria-label={`Edit ${s.name}`} title="Edit" onClick={() => goTo({ name: "schedule-edit", id: s.id })}>
						<Icon.pencil size={16} />
					</button>
					<SchedMenu
						name={s.name}
						busy={busy}
						onDelete={() =>
							void act(
								s.id,
								async () => {
									await store.send({ op: "schedule_delete", id: s.id });
									if (page) goTo({ name: "schedules" }, { replace: true });
								},
								"Deleted",
							)
						}
					/>
					<label class="sched-on" title={s.paused ? "Paused: switch on to run it again" : "Active: switch off to pause"}>
						<input class="switch" type="checkbox" role="switch" aria-label={`${s.name} is ${s.paused ? "paused" : "active"}`} checked={!s.paused} disabled={busy} onChange={() => void act(s.id, () => store.send({ op: "schedule_pause", id: s.id, paused: !s.paused }))} />
					</label>
				</div>
			</div>
			<dl class="sched-facts">
				<div>
					<dt>Next run</dt>
					<dd>{s.paused ? "Paused" : n != null ? showTime(n, zone, now) : "Never"}</dd>
				</div>
				<div>
					<dt>Last run</dt>
					<dd class="sched-last">
						{runs[0] && (res.tone === "good" ? <Icon.check size={15} /> : res.tone === "bad" ? <Icon.close size={15} /> : null)}
						<span class={`tone-${res.tone}`}>{res.text}</span>
						{runs[0]?.finished_ms ? <span class="sched-when">{showTime(Math.floor(runs[0].finished_ms / 1000), zone, now)}</span> : null}
						{box && <Link to={box}>Open agent</Link>}
					</dd>
				</div>
				<div>
					<dt>
						Recent runs <span>· {passedLine(runs, RECENT)}</span>
					</dt>
					<dd class="sched-strip">
						<RunStrip runs={runs} to={(r) => ({ name: "schedule-run", id: s.id, run: r.id })} />
					</dd>
				</div>
			</dl>
		</li>
	);
}

/** A card's "more" menu: delete, after a second press. */
function SchedMenu({ name, busy, onDelete }: { name: string; busy: boolean; onDelete: () => void }) {
	const [open, setOpen] = useState(false);
	const [sure, setSure] = useState(false);
	const wrap = useRef<HTMLDivElement>(null);
	useEffect(() => {
		if (!open) return setSure(false);
		const away = (e: PointerEvent) => !wrap.current?.contains(e.target as Node) && setOpen(false);
		const esc = (e: KeyboardEvent) => e.key === "Escape" && setOpen(false);
		addEventListener("pointerdown", away);
		addEventListener("keydown", esc);
		wrap.current?.querySelector<HTMLButtonElement>("[role=menuitem]")?.focus();
		return () => {
			removeEventListener("pointerdown", away);
			removeEventListener("keydown", esc);
		};
	}, [open]);
	return (
		<div class="pop" ref={wrap}>
			<button type="button" class="icon-btn" aria-label={`More for ${name}`} title="More" aria-haspopup="menu" aria-expanded={open} disabled={busy} onClick={() => setOpen(!open)}>
				<Icon.more size={16} />
			</button>
			{open && (
				<div class="pop-menu sched-menu" role="menu" aria-label={name}>
					<button type="button" role="menuitem" class="pop-item tone-bad" onClick={() => (sure ? (setOpen(false), onDelete()) : setSure(true))}>
						<Icon.trash size={15} />
						{sure ? "Press again to delete" : "Delete"}
					</button>
				</div>
			)}
		</div>
	);
}

const DAYS = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const REPEATS: { value: Recurrence["every"]; label: string }[] = [
	{ value: "weekday", label: "Every weekday" },
	{ value: "day", label: "Every day" },
	{ value: "week", label: "On certain days of the week" },
	{ value: "month", label: "Once a month" },
	{ value: "hour", label: "Every hour" },
	{ value: "minutes", label: "Every few minutes" },
	{ value: "custom", label: "Cron expression" },
];
const STEPS = [5, 10, 15, 20, 30].map((n) => ({ value: String(n), label: `${n} minutes` }));
const newId = () => Array.from(crypto.getRandomValues(new Uint8Array(8)), (b) => "abcdefghijklmnopqrstuvwxyz0123456789"[b % 36]).join("");
const pad = (n: number) => String(n).padStart(2, "0");

/** The repeat choices as the editor holds them: one record for every kind. */
function Repeat({ value, onChange }: { value: Recurrence; onChange: (r: Recurrence) => void }) {
	const time = (r: { hour: number; minute: number }) => `${pad(r.hour)}:${pad(r.minute)}`;
	const setTime = (v: string) => {
		const [h, m] = v.split(":").map(Number);
		if (Number.isFinite(h) && Number.isFinite(m) && "hour" in value) onChange({ ...value, hour: h, minute: m });
	};
	return (
		<div class="repeat">
			<div class="field">
				<label for="sch-every"><Icon.refresh size={14} /> Repeats</label>
				<Combobox id="sch-every" label="Repeats" value={value.every} options={REPEATS} onChange={(v) => onChange(defaults(v, value))} />
			</div>
			{value.every === "week" && (
				<ToggleGroup
					label="Days"
					values={value.days.map(String)}
					options={DAYS.map((d, i) => ({ value: String(i), label: d }))}
					onToggle={(v) => {
						const i = Number(v);
						// At least one day stays on.
						onChange({ ...value, days: value.days.includes(i) ? (value.days.length > 1 ? value.days.filter((x) => x !== i) : value.days) : [...value.days, i] });
					}}
				/>
			)}
			{value.every === "month" && (
				<div class="field">
					<label for="sch-dom"><Icon.clock size={14} /> Day of the month</label>
					<input id="sch-dom" class="input" type="number" min={1} max={31} value={value.day} onInput={(e) => onChange({ ...value, day: Math.min(31, Math.max(1, Number(e.currentTarget.value) || 1)) })} />
				</div>
			)}
			{"hour" in value && (
				<div class="field">
					<label for="sch-time"><Icon.clock size={14} /> At</label>
					<TimeField id="sch-time" label="At" value={time(value)} onChange={setTime} />
				</div>
			)}
			{value.every === "hour" && (
				<div class="field">
					<label for="sch-min"><Icon.clock size={14} /> Minutes past the hour</label>
					<input id="sch-min" class="input" type="number" min={0} max={59} value={value.minute} onInput={(e) => onChange({ ...value, minute: Math.min(59, Math.max(0, Number(e.currentTarget.value) || 0)) })} />
				</div>
			)}
			{value.every === "minutes" && (
				<div class="field">
					<label for="sch-step"><Icon.refresh size={14} /> Every</label>
					<Combobox id="sch-step" label="Every" value={String(value.step)} options={STEPS} onChange={(v) => onChange({ ...value, step: Number(v) })} />
				</div>
			)}
			{value.every === "custom" && (
				<div class="field">
					<label for="sch-cron"><Icon.hash size={14} /> Cron (minute hour day month weekday)</label>
					<input id="sch-cron" class="input mono" value={value.cron} spellcheck={false} autoCapitalize="off" onInput={(e) => onChange({ every: "custom", cron: e.currentTarget.value })} placeholder="0 9 * * 1-5" />
				</div>
			)}
		</div>
	);
}

/** What a switch of the "Repeats" menu starts from, keeping the time the person had set. */
function defaults(every: Recurrence["every"], prev: Recurrence): Recurrence {
	const hour = "hour" in prev ? prev.hour : 9;
	const minute = "minute" in prev ? prev.minute : 0;
	switch (every) {
		case "weekday":
		case "day": return { every, hour, minute };
		case "week": return { every, days: [1], hour, minute };
		case "month": return { every, day: 1, hour, minute };
		case "hour": return { every, minute };
		case "minutes": return { every, step: 15 };
		case "custom": return { every, cron: toCron(prev) };
	}
}

const KEEPS: [string, string][] = [
	["delete", "Delete it when the run finishes"],
	["1", "Keep the last run's"],
	["3", "Keep the last 3"],
	["10", "Keep the last 10"],
	["all", "Keep them all"],
];
const MEMORY: [number | null, string][] = [
	[null, "As New agent gives"],
	[2048, "2 GB"],
	[4096, "4 GB"],
	[8192, "8 GB"],
	[16384, "16 GB"],
];

const keepValue = (k: Keep) => (k.kind === "last" ? String(k.n) : k.kind);

/** New agent's form, the same fields in the same order, plus a name, what is kept, memory, and when. */
function Editor({ dine, initial, startDef, zone, onSave }: { dine: Dine; initial: Schedule | null; startDef?: string; zone: string; onSave: (s: Schedule) => Promise<void> }) {
	const t: Target | undefined = initial?.target;
	// What the command bar filled in, for a new one.
	const [proposed] = useState(() => (initial ? null : takeHandOff("schedule")));
	const f = proposed?.draft;
	const defData = useAgentDefs(dine).data;
	const [defId, setDefId] = useState<string | null>(t?.agent_def ?? startDef ?? f?.def ?? null);
	const def = defId ? defData.defs.find((d) => d.id === defId) : undefined;
	const states = [...dine.states.values()];
	const [name, setName] = useState(initial?.name ?? f?.name ?? "");
	const [chosenMachine, setMachine, machineLine] = useMachineChoice(dine, initial ? (t?.machine ?? "any") : (f?.machine ?? null));
	const machine = chosenMachine ?? "any";
	// "Any machine" lists the agents and credentials of an online machine; runs match credentials by name.
	const runner = machine === "any" ? (states.find((m) => m.link === "online") ?? states[0]) : dine.states.get(machine);
	const [chosen, setChosen] = useState<string[]>(t?.repos ?? f?.repos ?? []);
	const [draft, setDraft] = useState("");
	const [agent, setAgent] = useState(t ? (t.harness.kind === "preset" ? String(t.harness.id) : t.harness.kind) : (f?.agent ?? lastAgent()));
	const [command, setCommand] = useState(t?.harness.kind === "command" ? String(t.harness.line ?? "") : "");
	const [prompt, setPrompt] = useState(t?.prompt ?? f?.prompt ?? "");
	// Files the schedule already holds, and ones added here (uploaded on save).
	const [kept, setKept] = useState<Attachment[]>(initial?.files ?? []);
	const [added, setAdded] = useState<Outgoing[]>([]);
	const [upload, setUpload] = useState<{ done: number; total: number } | null>(null);
	const screen = useRef<HTMLDivElement>(null);
	const addFiles = (f: Outgoing[]) => setAdded((a) => [...a, ...f]);
	const dragging = useFileDrop(screen, addFiles);
	const { presets, preset } = usePresets(dine, runner, agent);
	const [profile, setProfile] = useState<Profile>(isBare(t) ? "bare" : "full");
	const [notify, setNotify] = useState(!!t?.bare?.notify);
	const bare = profile === "bare";
	const access = useAccess(dine, runner, preset, presets, t ? t.credentials : f?.credentials, profile);
	// The GitHub connections it gets for its own repositories, unless chosen otherwise here.
	const [github, setGithub] = useState(() => githubForm(t?.github));
	const conns = githubConns(access.picked);
	const urls = [...chosen, ...draft.split(/\s+/)].filter(Boolean);
	const given = githubGiven(github, conns, urls);
	const net = useNetworkChoice(dine, runner, t?.network ?? f?.network ?? null);
	// A bare schedule's runs reach nothing until a network is picked here.
	const netForm = bare && net.isDefault ? formOf(NO_NETWORK) : net.form;
	const fleet = useMachineReach(dine);
	const repoList = useRepoList(dine, runner);
	const [keep, setKeep] = useState(keepValue(t?.keep ?? { kind: "delete" }));
	const [memory, setMemory] = useState<number | null>(t?.size?.memory_mib ?? null);
	const [delegate, setDelegate] = useState(t?.delegate ?? f?.delegate ?? 0);
	const [browser, setBrowser] = useState<string[]>(t?.browser_profiles ?? f?.browser_profiles ?? []);
	const [overlap, setOverlap] = useState(initial?.overlap ?? false);
	const [shared, setShared] = useState(initial?.shared ?? []);
	const [lend, setLend] = useState(initial?.lend_credentials ?? false);
	const { people, owns } = usePeople(dine, runner?.machine);
	// A new one is the saver's.
	const mine = !initial || owns(initial.owner);
	const [once, setOnce] = useState(initial ? initial.when.kind === "at" : f?.when?.kind === "at");
	const [at, setAt] = useState(initial?.when.kind === "at" ? unixToZoned(initial.when.at, zone) : f?.when?.kind === "at" ? f.when.local : unixToZoned(Math.floor(Date.now() / 1000) + 3600, zone));
	const [rec, setRec] = useState<Recurrence>(initial?.when.kind === "cron" ? fromCron(initial.when.expr) : f?.when?.kind === "cron" ? fromCron(f.when.expr) : { every: "weekday", hour: 9, minute: 0 });
	const [err, setErr] = useState<string | null>(null);
	const [saving, setSaving] = useState(false);
	const onBack = useBack();
	const cron = toCron(rec);
	const machineName = runner?.machine.name ?? "the machine";
	const sandboxLine = `${KEEPS.find(([v]) => v === keep)?.[1] ?? keep} · ${memory ? `${memory / 1024} GB memory` : "memory as New agent gives"}`;

	const submit = async (e: Event) => {
		e.preventDefault();
		const when = once ? ({ kind: "at", at: zonedToUnix(at, zone) } as const) : ({ kind: "cron", expr: cron } as const);
		if (when.kind === "at" && !(when.at > Date.now() / 1000)) return setErr("Pick a time in the future.");
		if (defId !== null) {
			if (!def) return setErr(defData.loaded ? "Pick a workflow." : "Wait for the workflows to load.");
			const owner = def.machine ?? runner?.machine.id ?? initial?.machine;
			if (!owner) return setErr("No machine is online to start it.");
			const target: Target = { kind: "new_sandbox", repos: [], harness: def.harness, prompt: prompt.trim(), credentials: null, machine: def.machine ?? null, size: null, keep: keep === "delete" || keep === "all" ? { kind: keep } : { kind: "last", n: Number(keep) }, agent_def: def.id };
			setSaving(true);
			setErr(null);
			try {
				await onSave({ id: initial?.id ?? newId(), name: name.trim() || def.name, machine: owner, target, when, tz: zone, paused: initial?.paused ?? false, idle_wait_secs: initial?.idle_wait_secs ?? 3600, created_ms: initial?.created_ms ?? Date.now(), updated_ms: Date.now(), deleted: false, owner: initial?.owner ?? null, overlap });
			} catch (e) {
				setErr(e instanceof Error ? e.message : String(e));
				setSaving(false);
			}
			return;
		}
		if (presets === null) return setErr("Wait for the machine to list its agents.");
		const problem = githubProblem(github, given);
		if (problem) return setErr(problem);
		const saved = savedAccess({ was: t, listed: access.creds !== null, touched: access.touched(), bare, picked: access.picked.map((c) => c.id || c.name), conns: conns.length > 0, github: githubAsk(github, given) });
		const target = sandboxTarget({ preset, command, chosen, draft, ...saved, machine, memory, keep, network: net.isDefault ? null : net.network, delegate, browser, bare: bareOf(profile, notify) }, prompt);
		if (typeof target === "string") return setErr(target);
		const owner = target.machine ?? runner?.machine.id ?? initial?.machine;
		if (!owner) return setErr("No machine is online to start it.");
		setSaving(true);
		setErr(null);
		try {
			const sent = added.length ? await storeOf(dine).upload(added, (done, total) => setUpload({ done, total })) : [];
			setUpload(null);
			const files = [...kept, ...sent];
			await onSave({ id: initial?.id ?? newId(), name: name.trim() || target.prompt.split("\n")[0].slice(0, 40), machine: owner, target, when, tz: zone, paused: initial?.paused ?? false, idle_wait_secs: initial?.idle_wait_secs ?? 3600, created_ms: initial?.created_ms ?? Date.now(), updated_ms: Date.now(), deleted: false, owner: initial?.owner ?? null, overlap, shared, lend_credentials: lend, ...(files.length ? { files } : {}) });
		} catch (e) {
			setErr(e instanceof Error ? e.message : String(e));
			setUpload(null);
			setSaving(false);
		}
	};

	return (
		<div class="screen drop-host" ref={screen}>
			<DropZone show={dragging} title="Drop to attach" detail="Each run gets the files in its sandbox" />
			<main class="content settings-page">
				<form class="panel sched-form" onSubmit={(e) => void submit(e)} noValidate>
					{proposed && (
						<ProposalFacts
							asked={proposed.asked}
							then="save it"
							facts={[
								{ icon: Icon.clock, text: `Runs: ${f?.when ? whenText(f.when) : "no time was said, so pick one below"}` },
								...(def
									? [{ icon: Icon.layers, text: `Starts the workflow ${def.name}, with its own access` }]
									: [
											{ icon: Icon.network, text: `Can reach: ${reachLabel(net.network)}` },
											{ icon: Icon.key, text: `Gets: ${gets(access.creds === null ? null : access.picked.map((c) => credLabel(c).title))}`, node: <GetsCreds creds={access.creds === null ? null : access.picked} /> },
										]),
							]}
						/>
					)}
					<div class="field">
						<label for="sch-name"><Icon.tag size={14} /> Name</label>
						<input id="sch-name" class="input" value={name} onInput={(e) => setName(e.currentTarget.value)} placeholder="Morning test run" maxLength={80} />
					</div>
					{defData.defs.length > 0 && (
						<Segmented
							label="What runs"
							value={defId === null ? "agent" : "def"}
							onChange={(v) => setDefId(v === "def" ? (defData.defs.find((d) => !d.setup)?.id ?? defData.defs[0].id) : null)}
							options={[
								{ value: "agent", label: "An agent" },
								{ value: "def", label: "A workflow" },
							]}
						/>
					)}
					{defId !== null ? (
						<>
							<div class="field">
								<label for="sch-def"><Icon.layers size={14} /> Workflow</label>
								<Combobox id="sch-def" label="Workflow" value={defId} options={defData.defs.map((d) => ({ value: d.id, label: d.name, detail: d.setup ? "Needs setup" : d.description }))} onChange={setDefId} />
							</div>
							<div class="field">
								<label for="sch-prompt"><Icon.file size={14} /> Prompt</label>
								<Dictate dine={dine} onValue={setPrompt}>
									<textarea id="sch-prompt" class="textarea" rows={3} value={prompt} onInput={(e) => setPrompt(e.currentTarget.value)} placeholder={def?.prompt ? `Empty: its default, "${def.prompt.slice(0, 80)}${def.prompt.length > 80 ? "…" : ""}"` : "Empty: its default prompt"} />
								</Dictate>
							</div>
							<div class="disclosures">
							{def && (
								<LockedDef dine={dine} def={def} warnings={defData.warnings[def.id] ?? []} creds={access.creds ?? []} note={`Each run uses ${def.name}'s own settings.`} />
							)}
							<Disclosure section="schedule-sandbox" title="Sandbox" icon={<Icon.box size={14} />} summary={{ text: sandboxLine, attention: null }}>
								<div class="field">
									<label for="sch-keep"><Icon.box size={14} /> Each run's sandbox</label>
									<Combobox id="sch-keep" label="Each run's sandbox" value={keep} options={KEEPS.map(([value, label]) => ({ value, label }))} onChange={setKeep} />
									<small class="hint">Each run's answer is kept with the run either way.</small>
								</div>
							</Disclosure>
							</div>
						</>
					) : (
						<>
					<RepoPicker chosen={chosen} draft={draft} onChange={(c, d) => (setChosen(c), setDraft(d))} list={repoList} recent={recentStarts()} lookup={repoLookup(dine, runner)} />
					<PromptField dine={dine} id="sch-prompt" preset={preset} prompt={prompt} onPrompt={setPrompt} attach={{ files: [...kept, ...added], onRemove: (i) => (i < kept.length ? setKept(kept.filter((_, j) => j !== i)) : setAdded(added.filter((_, j) => j !== i - kept.length))), onFiles: addFiles, disabled: saving, hint: "Or drop files here. Each run gets them in its sandbox, and the prompt lists their paths." }} />
					{upload && <UploadProgress done={upload.done} total={upload.total} label="Uploading files" />}
					<AgentField presets={presets} preset={preset} machineName={machineName} onPick={setAgent} command={command} onCommand={setCommand} />
					<div class="disclosures">
					<ProfileField profile={profile} notify={notify} onProfile={setProfile} onNotify={setNotify} disabled={saving} open={bare} />
					<MachineField dine={dine} value={machine} onChange={setMachine} summary={machineLine} any={{ hint: `Started by ${machineName}, which picks the machine with the most free memory at the time.` }} />
					<AccessField dine={dine} m={runner} access={access} preset={preset} hint={machine === "any" ? "Only a machine that reaches these credentials runs it." : undefined} />
					{conns.length === 0 && t?.github && t.credentials === null && !access.touched() && !bare && <small class="hint">Runs also get GitHub for the schedule's repositories, as was asked for when it was added. Switch a GitHub connection on under Access to choose here.</small>}
					{conns.length > 0 && <GithubAccessField form={github} onChange={setGithub} conns={conns} urls={urls} />}
					<ReachNote dine={dine} problem={reachFor(access.picked, machine, fleet)} onPick={setMachine} />
					<Disclosure section="network" title="Network" icon={<Icon.network size={14} />} summary={{ text: netLabel(networkOf(netForm)), attention: null }}>
						<NetworkField
							idPrefix="sch-net"
							form={netForm}
							onChange={net.set}
							credHosts={[...new Set(access.picked.flatMap((c) => c.hosts))]}
							disabled={saving || net.loading}
							note={
								bare && net.isDefault ? (
									"A bare schedule's runs reach nothing unless you pick a network here."
								) : net.isDefault ? (
									<>
										Each run gets your default at the time it starts, now this.{" "}
										<Link to={{ name: "config", section: "agent-defaults", ...(runner ? { machine: runner.machine.id } : {}) }} class="link">
											Change it in Agent defaults
										</Link>
										, or pick here to fix it for this schedule.
									</>
								) : (
									<>
										Fixed for this schedule.{" "}
										<button type="button" class="link" onClick={() => net.set(null)}>
											Follow my default instead
										</button>
									</>
								)
							}
						/>
					</Disclosure>
					<BrowserField dine={dine} idPrefix="sch" value={browser} onChange={setBrowser} network={networkOf(netForm)} />
					<Disclosure section="delegation" title="Delegation" icon={<Icon.bot size={14} />} summary={{ text: delegateLabel(bare ? 0 : delegate), attention: null }}>
						<DelegateField level={bare ? 0 : delegate} onChange={setDelegate} disabled={saving || bare} />
						{bare && <p class="hint">{BARE_NO_DELEGATE}</p>}
					</Disclosure>
					<Disclosure section="schedule-sandbox" title="Sandbox" icon={<Icon.box size={14} />} summary={{ text: sandboxLine, attention: null }}>
						<div class="field-pair">
							<div class="field">
								<label for="sch-keep"><Icon.box size={14} /> Each run's sandbox</label>
								<Combobox id="sch-keep" label="Each run's sandbox" value={keep} options={KEEPS.map(([value, label]) => ({ value, label }))} onChange={setKeep} />
								<small class="hint">Each run's output is kept with the run either way.</small>
							</div>
							<div class="field">
								<label for="sch-mem"><Icon.cpu size={14} /> Memory</label>
								<Combobox id="sch-mem" label="Memory" value={String(memory ?? "")} options={MEMORY.map(([v, label]) => ({ value: String(v ?? ""), label }))} onChange={(v) => setMemory(v ? Number(v) : null)} />
							</div>
						</div>
					</Disclosure>
					</div>
						</>
					)}
					<Segmented
						label="When"
						value={once ? "once" : "repeat"}
						onChange={(v) => setOnce(v === "once")}
						options={[
							{ value: "repeat", label: "On a repeat" },
							{ value: "once", label: "Once" },
						]}
					/>
					{once ? (
						<div class="field">
							<label for="sch-at"><Icon.clock size={14} /> Date and time</label>
							<DateTimeField id="sch-at" label="Date and time" value={at} onChange={setAt} />
						</div>
					) : (
						<>
							<Repeat value={rec} onChange={setRec} />
							<p class="sched-preview" aria-live="polite">
								<strong>{describe(cron)}</strong>
								<span class="mono"> {cron}</span>
							</p>
						</>
					)}
					<ToggleRow title="Let runs overlap" detail="Off, a time that comes while the last run is still going is skipped." aria-label="Let runs overlap" checked={overlap} onChange={() => setOverlap(!overlap)} />
					<Disclosure section="schedule-sharing" title="Sharing" icon={<Icon.share size={14} />} summary={{ text: shareLine(shared), attention: null }}>
						<div class="share-row">
							<ShareButton what="this schedule" useWord="run" value={shared} people={people} disabled={!mine} onSave={async (v) => (setShared(v), true)} />
							<span class="hint">{mine ? "Saved with the schedule. People you share it with run it now as themselves; its timed runs stay yours." : "Only its owner shares it."}</span>
						</div>
						<ToggleRow title="Runs use this schedule's credentials" detail="Off, someone you share it with runs it with their own credentials of the same names. On, with the ones it names; they never see the values." aria-label="Runs use this schedule's credentials" checked={lend} disabled={!mine} onChange={() => setLend(!lend)} />
					</Disclosure>
					<p class="hint">Times are in {zone}. Each run boots a new sandbox on {def ? (def.machine ? (dine.states.get(def.machine)?.machine.name ?? "its machine") : machineName) : machine === "any" ? "the machine with the most free memory" : machineName}; if {machine === "any" ? machineName : "it"} is off at the time, the run happens once when it is back.</p>
					{err && (
						<p class="field-error" role="alert">
							{err}
						</p>
					)}
					<div class="panel-actions">
						<Button type="button" class="btn-quiet" onClick={onBack} icon={Icon.close}>
							Cancel
						</Button>
						<Button class="btn-primary" type="submit" disabled={saving}>
							{initial ? "Save" : "Schedule"}
						</Button>
					</div>
				</form>
			</main>
		</div>
	);
}
