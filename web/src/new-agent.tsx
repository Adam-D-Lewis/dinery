// Start an agent: where, what code, which agent, what to do, what it may
// use. One tap starts it, then a live checklist follows the sandbox boot.

import { useEffect, useRef, useState } from "preact/hooks";
import { useChanges } from "./motion";
import type { Dine } from "./dine";
import { brandOf } from "./brand";
import type { ProjectSource } from "./types";
import { bootProgress } from "./boot";
import { BootSteps } from "./boot-steps";
import { rememberAccount } from "./cred-groups";
import { credLabel, credTitle } from "./cred-identity";
import { agentFor, lastAgent, rememberAgent, startBlocker } from "./presets";
import { DelegateField, delegateLabel } from "./delegate-field";
import { noMachineReason } from "./machine-choice";
import { AccessField, AgentField, MachineField, PromptField, ReachNote, repoLookup, useAccess, useMachineChoice, useMachineReach, usePresets, useRepoList } from "./agent-fields";
import { Dictate } from "./dictate-field";
import { reachBlocker, reachProblem } from "./reach";
import { badRepo, draftNames, recentStarts, remember, repoFor, repoName } from "./repos";
import { RepoPicker } from "./repo-picker";
import { Button, Icon, Kbd, LineStop, MOD, type StopInfo } from "./ui";
import { useBack } from "./page-header";
import { elapsed, lineIndex } from "./model";
import { DropZone, UploadProgress, useFileDrop } from "./attach";
import { uploadFiles, type Outgoing } from "./files";
import { NetworkField, useNetworkChoice } from "./network-field";
import { formOf, netLabel } from "./network";
import { startGrants, startNetwork, type Profile } from "./bare";
import { BareBadge, BARE_NO_DELEGATE, ProfileField } from "./bare-view";
import { Link } from "./link";
import { Combobox } from "./combobox";
import { useAgentDefs } from "./agent-defs-store";
import { LockedDef } from "./workflows";
import { agentLine } from "./agent-defs";
import { Disclosure } from "./disclosure";
import { HandoffEntry } from "./handoff-entry";
import { defSubtitle } from "./form-summary";
import type { MachineInfo } from "./types";
import { reachLabel, type ProposedFill } from "./intent";
import { gets, ProposalFacts } from "./proposal-facts";
import { BrowserField } from "./browser-profiles";
import { GITHUB_FORM, githubAsk, githubConns, githubLeft, githubProblem } from "./github-access";
import { GithubAccessField } from "./github-access-field";
import { credOf, GetsCreds } from "./cred-name";
import { BootAccess } from "./boot-access";
import { ModelNeeds, ModelPicker, modelBlocker, modelLabel, useModels } from "./model-picker";
import { harnessFor } from "./models-view.ts";
import { FreeMemory } from "./lifecycle-menu";
import { outOfMemory } from "./lifecycle";
import "./new-agent.css";

/** What the form starts filled with: a pull request's repository, branch and ask. */
export interface Fill {
	repo?: string;
	branch?: string;
	prompt?: string;
	/** A workflow to start from: its settings, locked. */
	from?: string;
	/** "bare": the Profile starts on Bare (Cmd+K, Start a bare agent). */
	profile?: "bare";
	/** From the command bar: everything it could fill in, and what it was asked. */
	proposed?: Proposed;
	/** A plain agent's command line. */
	command?: string;
	/** Filled from this workflow (workflow-fill.ts): its model, instructions and memory, which the form also sends. */
	workflow?: { id: string; name: string; model: string | null; instructions: string; memory_mib: number | null };
}

/** A command bar proposal, as New agent fills it in. Unset fields keep the form's defaults. */
export interface Proposed extends Omit<ProposedFill, "prompt" | "from"> {
	/** The sentence typed. */
	text: string;
	/** The model that proposed it. */
	by: string;
	/** A model the sentence asked for, which this form cannot set. */
	asked: string | null;
	dropped: string[];
}

export function NewAgent({ dine, onStarted, fill = {}, onCancel: cancel }: { dine: Dine; onStarted: (machine: string, agent: string) => void; fill?: Fill; onCancel?: () => void }) {
	const back = useBack();
	const onCancel = cancel ?? back;
	const asked = fill.proposed;
	// Filled from a workflow: its values, all editable; Start makes a plain agent and leaves the workflow as it is.
	const wf = fill.workflow;
	// A model asked for by name (`provider/model`) starts chosen; anything else is left to the agent.
	const [model, setModel] = useState(wf?.model ?? (asked?.asked?.includes("/") ? asked.asked : ""));
	const [instructions, setInstructions] = useState(wf?.instructions ?? "");
	const [memory, setMemory] = useState(wf?.memory_mib ? String(wf.memory_mib) : "");
	const machines = [...dine.states.values()];
	const [chosenMachine, setMachine, machineLine] = useMachineChoice(dine, asked?.machine ?? null);
	const defs = useAgentDefs(dine).data;
	const [from, setFrom] = useState(fill.from ?? "");
	const def = from ? defs.defs.find((d) => d.id === from) : undefined;
	// A workflow pinned to a machine always starts there.
	const machine = def?.machine ?? chosenMachine;
	// Addresses picked or finished, and what is still in the field: a search, or names of empty projects.
	const [chosen, setChosen] = useState<string[]>(asked?.repos.length ? asked.repos : fill.repo ? [fill.repo] : []);
	const [draft, setDraft] = useState("");
	const names = draftNames(draft);
	const [picked0, setAgent] = useState(() => asked?.agent ?? lastAgent());
	const agent = def ? (def.harness.kind === "preset" ? def.harness.id : def.harness.kind) : picked0;
	const [command, setCommand] = useState(fill.command ?? "");
	const [prompt, setPrompt] = useState(fill.prompt ?? "");
	// The workflow's default prompt fills the field once its definition arrives.
	useEffect(() => {
		if (def && !fill.prompt) setPrompt(def.prompt);
	}, [def?.id]);
	// "Allow agents to start other agents": off unless turned on here, every time; never remembered.
	const [delegate, setDelegate] = useState(asked?.delegate ?? 0);
	// Signed in as the person only when chosen here, every time; never remembered.
	const [browser, setBrowser] = useState<string[]>(asked?.browser_profiles ?? []);
	// Full unless Bare is chosen here or asked for; never remembered.
	const [profile, setProfile] = useState<Profile>(fill.profile === "bare" ? "bare" : "full");
	const [notify, setNotify] = useState(false);
	// The repository field shows once asked for, or when the form starts with one.
	const [repoOpen, setRepoOpen] = useState(chosen.length > 0);
	// The first four agents show; the rest behind Show all. The chosen one always shows.
	const [allAgents, setAllAgents] = useState(false);
	// The settings fold open by themselves when something filled them in.
	const [settingsOpen, setSettingsOpen] = useState(!!wf || !!asked || fill.profile === "bare");
	const bare = profile === "bare";
	const [attached, setAttached] = useState<Outgoing[]>([]);
	const [upload, setUpload] = useState<{ done: number; total: number } | null>(null);
	const screen = useRef<HTMLDivElement>(null);
	const [busy, setBusy] = useState(false);
	const [error, setError] = useState<string | null>(null);
	const [started, setStarted] = useState<{ machine: string; agent: string; at: number; notes?: string[] } | null>(null);
	const recent = recentStarts();
	// Once started, the boot is followed on the machine it started on, whatever the default does next.
	const m = dine.states.get(started?.machine ?? machine ?? "");
	const { presets, preset: p } = usePresets(dine, m, agent);
	const models = useModels(dine, m?.machine);
	// On a chosen model, the agent signs in with that model's credential, which Access then shows on and required.
	const modelPreset = model.trim() ? modelLabel(models.providers, model.trim()).provider?.preset : null;
	const pAccess = p && modelPreset ? { ...p, credential: modelPreset, sign_ins: [modelPreset] } : p;
	const access = useAccess(dine, m, pAccess, presets, asked?.credentials, profile);
	// Choosing a model the chosen agent cannot run picks the agent that can.
	const pickModel = (v: string) => {
		setModel(v);
		const h = v ? harnessFor(models.providers ?? [], v) : null;
		const runs = modelLabel(models.providers, v).provider?.harnesses.includes(agent) ?? true;
		if (h && !runs) setAgent(h);
	};
	const repoList = useRepoList(dine, m);
	const picked = access.picked;
	// The GitHub connections it gets for its own repositories, unless chosen otherwise here; never remembered.
	const [github, setGithub] = useState(GITHUB_FORM);
	const conns = githubConns(picked);
	const net = useNetworkChoice(dine, m, asked?.network ?? null);
	// A bare start reaches nothing until a network is picked here.
	const network = startNetwork(profile, net.network, !net.isDefault);
	const netForm = bare && net.isDefault ? formOf(network) : net.form;
	const credHosts = [...new Set(picked.flatMap((c) => c.hosts))];
	// A credential on another machine's home network, or a database on a network this machine is not on, cannot work here.
	const fleet = useMachineReach(dine);
	const granting = def ? (access.creds ?? []).filter((c) => def.credentials.includes(c.id || c.name)) : picked;
	const unreachable = m && !started ? reachProblem(granting, m.machine.id, fleet) : null;

	useEffect(() => setError(null), [machine]);
	// A proposal waits on Start: one Enter starts it, and nothing does before.
	useEffect(() => {
		if (asked && !wf) screen.current?.querySelector<HTMLButtonElement>(".start-bar button[type=submit]")?.focus();
	}, []);


	// Follow the boot, then open the terminal once the agent runs.
	const workspace = started && m ? m.workspaces.find((w) => started.agent.startsWith(w.id)) : undefined;
	const [installSeen, setInstallSeen] = useState(false);
	useEffect(() => {
		if (workspace?.detail?.startsWith("Installing ")) setInstallSeen(true);
	}, [workspace?.detail]);
	useEffect(() => {
		if (started && workspace?.state === "running") onStarted(started.machine, started.agent);
	}, [started, workspace?.state]);
	// Running, the sandbox has no detail left; the terminal opens a moment later.
	const bootDetail = workspace?.state === "running" ? "starting the agent" : (workspace?.detail ?? "creating the sandbox");
	// Each step's words rise in as it begins.
	const detailChanged = useChanges(bootDetail);
	const [now, setNow] = useState(Date.now());
	useEffect(() => {
		if (!started || workspace?.state === "failed") return;
		const t = setInterval(() => setNow(Date.now()), 1000);
		return () => clearInterval(t);
	}, [started, workspace?.state]);

	const urls = chosen;
	const count = urls.length + names.length;
	const isCommand = p?.id === "command";
	// Until the machine lists its agents, the stop names none.
	const agentLabel = isCommand ? command.trim() || "Command" : (p?.name ?? (presets === null ? "Agent" : "No agent"));
	const takesPrompt = p?.prompt ?? true;
	const addFiles = (f: Outgoing[]) => setAttached((a) => [...a, ...f]);
	const dragging = useFileDrop(screen, addFiles, { enabled: !started && takesPrompt });
	const where = count === 0 ? "a new, empty project" : count > 1 ? `${count} ${names.length ? "projects" : "repositories"}` : urls.length ? repoName(urls[0]) : `a new, empty project named ${names[0]}`;
	const granted = def ? def.credentials.map((n) => credOf(n, access.creds ?? [])) : picked;
	const line = m ? lineIndex(dine, m.machine.id) : 0;
	const preview: StopInfo = {
		tone: "starting",
		state: "New",
		ask: (takesPrompt && prompt.trim()) || (isCommand ? command.trim() : "") || (takesPrompt ? "What should the agent do?" : "Prompt typed in its terminal"),
		askIsCommand: !(takesPrompt && prompt.trim()) && isCommand && !!command.trim(),
		repos: count === 0 ? [{ label: "new project", github: false }] : [...urls.map((u) => (badRepo(u) ? { label: "address to fix", github: false, refused: true } : repoFor(repoName(u).split("/").pop()!, [u]))), ...names.map((n) => ({ label: n, github: false }))],
		brand: def ? brandOf(def.harness) : p ? brandOf(agentFor(p, command, "").harness) : presets === null ? null : "terminal",
		// The stop it becomes says "Command"; the command itself is the ask when there is no prompt.
		kindLabel: isCommand ? "Command" : agentLabel,
	};
	const install = p?.install === "on_demand" ? { name: p.name, seen: installSeen } : undefined;
	if (started) {
		const detail = bootDetail;
		const took = elapsed(started.at, now);
		const failed = workspace?.state === "failed";
		return (
			<div class="screen">
				<main class="content boot-screen">
					{failed ? (
						<LineStop s={{ ...preview, tone: "failed", state: "Failed" }} line={line} machine={m?.machine.name ?? ""} os={m?.os} />
					) : (
						<LineStop s={{ ...preview, state: "Starting" }} line={line} machine={m?.machine.name ?? ""} os={m?.os} progress={bootProgress(detail, workspace?.state ?? "creating", install)} />
					)}
					<div class="boot-head">
						<h1 class="large-title">{failed ? "The agent did not start" : "Setting up the sandbox"}</h1>
						{!failed && (
							<p class="boot-live">
								<span class="boot-detail" aria-live="polite">
									<span key={detailChanged} class={detailChanged ? "m-swap" : undefined}>
										{detail.charAt(0).toUpperCase() + detail.slice(1)}
									</span>
								</span>
								<span class="boot-time">{took}</span>
							</p>
						)}
					</div>
					<BootSteps detail={detail} state={workspace?.state ?? "creating"} install={install} />
					<BootAccess granted={granted} />
					{started.notes?.map((n) => (
						<p class="hint" key={n}>
							{n}
						</p>
					))}
					{failed ? (
						<div class="boot-leave boot-retry">
							<Button class="btn-primary" onClick={() => setStarted(null)}>
								Change and try again
							</Button>
							<Button onClick={onCancel} icon={Icon.back}>
								Back to agents
							</Button>
						</div>
					) : (
						<div class="boot-leave">
							<p class="hint">You can leave this screen; the agent keeps starting.</p>
							<Button onClick={onCancel} icon={Icon.back}>
								Back to agents
							</Button>
						</div>
					)}
				</main>
			</div>
		);
	}

	// One that reaches none of its repositories is not sent: the machine would ask which ones it may use.
	const left = githubLeft(github, conns, urls);
	const given = conns.filter((c) => !left.includes(c));
	const blocked = def
		? (def.setup ?? (!m ? noMachineReason(machines) : m.link !== "online" ? `${m.machine.name} is ${m.link}; ${def.name} starts only there.` : null))
		: from && defs.loaded
			? "That workflow is not there any more."
			: startBlocker({ machine: m ? { name: m.machine.name, link: m.link } : undefined, none: noMachineReason(machines), presets, preset: p, command, repo: chosen.join(" ") });
	const blocker = blocked ?? (def ? null : modelBlocker(models.providers, model.trim())) ?? reachBlocker(unreachable) ?? (def ? null : githubProblem(github, given));
	const start = async (e: Event) => {
		e.preventDefault();
		if (def && m && !blocker) return startDef(m.machine);
		if (!m || !p || blocker) return;
		// An address still in the field becomes a chip, and is checked, when the field is left; start after that.
		if (names.length < draft.split(/\s+/).filter(Boolean).length) return;
		// The pull request's repository is checked out on its branch.
		const projects: ProjectSource[] = [...urls.map((url): ProjectSource => (fill.branch && url === fill.repo ? { kind: "git", url, branch: fill.branch } : { kind: "git", url })), ...names.map((name): ProjectSource => ({ kind: "empty", name }))];
		// The account chosen for each kind: never two for one variable.
		const credentials = picked.map((c) => c.id || c.name).filter((id) => !left.some((c) => c.id === id));
		setBusy(true);
		setError(null);
		try {
			// Files go to the machine first; it writes them into the sandbox before the agent starts.
			const files = attached.length && takesPrompt ? await uploadFiles((r) => dine.request(m.machine, r), attached, (done, total) => setUpload({ done, total })) : [];
			setUpload(null);
			const grants = startGrants({ profile, notify, credentials, network: net.network, networkPicked: !net.isDefault, delegate });
			const mib = Number(memory.trim());
			const tune = { ...(model.trim() ? { model: model.trim() } : {}), ...(wf && instructions.trim() ? { instructions: instructions.trim() } : {}), ...(wf && mib > 0 ? { size: { cpus: null, memory_mib: Math.round(mib) } } : {}) };
			const r = await dine.request(m.machine, { op: "new", projects, agent: agentFor(p, command, prompt), ...grants, ...tune, ...(githubAsk(github, given) ? { github: githubAsk(github, given) } : {}), ...(browser.length ? { browser_profiles: browser } : {}), ...(files.length ? { files } : {}) });
			if (r.result === "created") {
				remember(urls);
				rememberAgent(p.id);
				picked.forEach((c) => rememberAccount(c.env, c.name));
				setStarted({ machine: m.machine.id, agent: r.agent, at: Date.now(), notes: r.notes });
			} else setError(r.result === "error" ? r.message : `Unexpected reply: ${r.result}`);
		} catch (err) {
			setError(err instanceof Error ? err.message : String(err));
		} finally {
			setBusy(false);
			setUpload(null);
		}
	};

	/** Starts the workflow with its own settings; only the prompt and files are this form's. */
	const startDef = async (target: MachineInfo) => {
		if (!def) return;
		setBusy(true);
		setError(null);
		try {
			const files = attached.length && takesPrompt ? await uploadFiles((r) => dine.request(target, r), attached, (done, total) => setUpload({ done, total })) : [];
			setUpload(null);
			const r = await dine.request(target, { op: "agent_def_start", id: def.id, ...(prompt.trim() && prompt.trim() !== def.prompt.trim() ? { prompt: prompt.trim() } : {}), ...(files.length ? { files } : {}) });
			if (r.result === "created") setStarted({ machine: target.id, agent: r.agent, at: Date.now() });
			else setError(r.result === "error" ? r.message : `Unexpected reply: ${r.result}`);
		} catch (err) {
			setError(err instanceof Error ? err.message : String(err));
		} finally {
			setBusy(false);
			setUpload(null);
		}
	};
	const attach = { files: attached, onRemove: (i: number) => setAttached((a) => a.filter((_, j) => j !== i)), onFiles: addFiles, disabled: busy, hint: "Or drop files here. They go into the sandbox, and the prompt lists their paths." };
	const startOptions = [{ value: "", label: "Blank", detail: "Choose everything below" }, ...defs.defs.map((d) => ({ value: d.id, label: d.name, detail: d.setup ? "Needs setup" : d.description || agentLine(d) }))];

	return (
		<div class="screen drop-host" ref={screen}>
			<DropZone show={dragging} title="Drop to attach" detail="The files go into the new sandbox and the prompt names them" />
			<form
				class="content form na-page"
				onSubmit={start}
				id="new-agent"
				// Several addresses share the field, so the browser's own url check would refuse them.
				noValidate
				onKeyDown={(e) => {
					if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) {
						e.preventDefault();
						e.currentTarget.requestSubmit();
					}
				}}
			>
				<div class="na-head">
					<h1>What should the agent do?</h1>
					{defs.defs.length > 0 && !wf && (
						<Combobox id="start-from" class="na-from" label="Start from" value={from} options={startOptions} onChange={setFrom}>
							<span class="na-from-k">Start from:</span>
							<span class="na-from-v">{def ? def.name : "Blank"}</span>
							<Icon.chevronDown size={14} />
						</Combobox>
					)}
				</div>
				{def && <p class="sub na-def">{defSubtitle(def, access.creds ?? [], def.machine ? (dine.states.get(def.machine)?.machine.name ?? def.machine) : null)}</p>}
				<LineStop s={preview} line={line} machine={m?.machine.name ?? ""} os={m?.os} blank={!prompt.trim() && !command.trim()} />
				{wf && (
					<p class="hint wf-filled">
						<Icon.layers size={14} />
						<span>
							Filled from {wf.name}. Change anything; starting never changes the workflow.{" "}
							<Link to={{ name: "workflow-edit", id: wf.id }} class="link">
								Edit workflow
							</Link>
							{" · "}
							<Link to={{ name: "workflow-runs", id: wf.id }} class="link">
								Runs and details
							</Link>
						</span>
					</p>
				)}
				{asked && !wf && (
					<ProposalFacts
						asked={asked}
						then="start"
						facts={[
							{ icon: Icon.network, text: `Can reach: ${reachLabel(network)}` },
							{ icon: Icon.key, text: `Gets: ${gets(def ? def.credentials.map((n) => credTitle(n, access.creds ?? [])) : access.creds === null ? null : picked.map((c) => credLabel(c).title))}`, node: <GetsCreds creds={def ? def.credentials.map((n) => credOf(n, access.creds ?? [])) : access.creds === null ? null : picked} /> },
							...(asked.asked ? [{ icon: Icon.cpu, text: model ? `Model: ${modelLabel(models.providers, model).name}` : `Model ${asked.asked} was asked for; it names no provider, so the agent uses its own default. Choose one under Model.` }] : []),
						]}
					/>
				)}
				{def ? (
					<>
						<section class="na-compose">
							<PromptField dine={dine} id="prompt" preset={p} prompt={prompt} onPrompt={setPrompt} attach={attach} placeholder="Fix the flaky checkout test and open a PR…" />
						</section>
						<div class="disclosures">
							{!def.machine && machines.length > 1 && <MachineField dine={dine} value={machine ?? ""} onChange={setMachine} summary={machineLine} open={!wf && !!asked?.machine} />}
							<LockedDef dine={dine} def={def} warnings={defs.warnings[def.id] ?? []} creds={access.creds ?? []} note={`Settings come from ${def.name}.`} />
							{!def.machine && <ReachNote dine={dine} problem={unreachable} onPick={setMachine} />}
						</div>
					</>
				) : (
					<>
						<section class="na-compose">
							<PromptField
								dine={dine}
								id="prompt"
								preset={p}
								prompt={prompt}
								onPrompt={setPrompt}
								placeholder="Fix the flaky checkout test and open a PR…"
								attach={{ ...attach, hint: chosen.length || repoOpen ? attach.hint : "No repository means a new, empty project" }}
								lead={
									!repoOpen && (
										<Button type="button" class="btn-quiet na-add-repo" icon={Icon.repo} onClick={() => setRepoOpen(true)}>
											Add repository
										</Button>
									)
								}
							/>
							{repoOpen && (
								<div class="na-repos">
									<RepoPicker chosen={chosen} draft={draft} onChange={(c, d) => { setChosen(c); setDraft(d); }} list={repoList} recent={recent} lookup={repoLookup(dine, m)} />
									{fill.branch && fill.repo && urls.includes(fill.repo) && (
										<p class="hint new-branch">
											<Icon.branch size={14} />
											{repoName(fill.repo)} is checked out on <code>{fill.branch}</code>.
										</p>
									)}
								</div>
							)}
						</section>

						<div class={`na-agents${allAgents ? " all" : ""}`}>
							{presets && presets.length > 4 && (
								<button type="button" class="na-all" onClick={() => setAllAgents(!allAgents)}>
									{allAgents ? "Show fewer" : `Show all ${presets.length}`}
								</button>
							)}
							<AgentField presets={presets} preset={p} machineName={m?.machine.name ?? "the machine"} onPick={setAgent} command={command} onCommand={setCommand} />
						</div>

						<button type="button" class="na-settings-toggle" aria-expanded={settingsOpen} aria-controls="na-settings" onClick={() => setSettingsOpen(!settingsOpen)}>
							<Icon.chevron size={16} />
							Settings <span>· defaults are fine for most runs</span>
						</button>
						<div class="disclosures na-settings" id="na-settings" hidden={!settingsOpen}>
							<ProfileField profile={profile} notify={notify} onProfile={setProfile} onNotify={setNotify} disabled={busy} open={bare} />
							{!wf && (
								<Disclosure section="model" title="Model" icon={<Icon.cpu size={14} />} summary={{ text: model ? modelLabel(models.providers, model).name : "The agent's own default", attention: model && modelBlocker(models.providers, model) ? "needs a credential" : null }} open={!!asked?.asked}>
									<div class="field">
										<label for="na-model">Model</label>
										<ModelPicker id="na-model" providers={models.providers} value={model} onChange={pickModel} defaultDetail={`What ${agentLabel} starts on by itself`} />
										<ModelNeeds providers={models.providers} value={model} />
										{models.error && <p class="hint">The models could not be listed: {models.error}</p>}
									</div>
								</Disclosure>
							)}
							{wf && (
								<Disclosure section="wf-tune" title="Model and memory" icon={<Icon.cpu size={14} />} summary={{ text: [model.trim() || "Default model", Number(memory) > 0 ? `${memory} MB` : "default memory", instructions.trim() ? "added instructions" : null].filter(Boolean).join(" · "), attention: null }}>
									<div class="field">
										<label for="wf-model">Model</label>
										<ModelPicker id="wf-model" providers={models.providers} value={model} onChange={pickModel} defaultDetail={`What ${agentLabel} starts on by itself`} />
										<ModelNeeds providers={models.providers} value={model} />
									</div>
									<div class="field">
										<label for="wf-memory">Memory, MB</label>
										<input id="wf-memory" class="input" inputMode="numeric" value={memory} placeholder="The machine's default" onInput={(e) => setMemory(e.currentTarget.value.replace(/[^0-9]/g, ""))} />
									</div>
									<div class="field">
										<label for="wf-instructions">Added instructions</label>
										<Dictate dine={dine} onValue={setInstructions}>
											<textarea id="wf-instructions" class="textarea" rows={3} value={instructions} onInput={(e) => setInstructions(e.currentTarget.value)} />
										</Dictate>
									</div>
								</Disclosure>
							)}
							{machines.length > 1 && <MachineField dine={dine} value={machine ?? ""} onChange={setMachine} summary={machineLine} open={!wf && !!asked?.machine} />}
							<AccessField dine={dine} m={m} access={access} preset={pAccess} open={!wf && !!asked?.credentials} />
							{conns.length > 0 && <GithubAccessField form={github} onChange={setGithub} conns={conns} urls={urls} />}
							<ReachNote dine={dine} problem={unreachable} onPick={setMachine} />
							<Disclosure section="network" title="Network" icon={<Icon.network size={14} />} summary={{ text: asked ? reachLabel(network) : netLabel(network), attention: null }} open={!wf && !!asked?.network}>
								<NetworkField
									form={netForm}
									onChange={net.set}
									credHosts={credHosts}
									disabled={busy || net.loading}
									note={
										bare && net.isDefault ? (
											"A bare agent reaches nothing unless you pick a network here."
										) : net.isDefault && (
											<>
												Your default for new agents.{" "}
												<Link to={{ name: "config", section: "agent-defaults", ...(m ? { machine: m.machine.id } : {}) }} class="link">
													Change it in Agent defaults
												</Link>
												. Applied as the sandbox is made, so it never restarts for it.
											</>
										)
									}
								/>
							</Disclosure>
							<BrowserField dine={dine} value={browser} onChange={setBrowser} network={network} open={!wf && !!asked?.browser_profiles?.length} />
							<Disclosure section="delegation" title="Delegation" icon={<Icon.bot size={14} />} summary={{ text: delegateLabel(bare ? 0 : delegate), attention: null }} open={!wf && (asked?.delegate !== undefined)}>
								<DelegateField level={bare ? 0 : delegate} onChange={setDelegate} disabled={busy || bare} />
								{bare && <p class="hint">{BARE_NO_DELEGATE}</p>}
							</Disclosure>
						</div>
						{dine.gateway && <HandoffEntry origin={location.origin} />}
					</>
				)}
			</form>
			<div class="actionbar always start-bar na-start">
				{error && m && outOfMemory(error) ? (
					<FreeMemory dine={dine} machine={m.machine.id} error={error} what="Could not start the agent" />
				) : error ? (
					<p class="start-error" role="alert">
						<Icon.alert size={18} />
						<span>
							<strong>Could not start the agent.</strong> {error.charAt(0).toUpperCase() + error.slice(1)}
						</span>
					</p>
				) : upload ? (
					<UploadProgress done={upload.done} total={upload.total} label="Uploading files" />
				) : blocker && !busy ? (
					<p class="start-blocker">{blocker}</p>
				) : (
					<p class="start-summary">
						<strong>{def ? def.name : agentLabel}</strong>
						{!def && bare && <BareBadge of={{ bare: {} }} />} on {m?.machine.name ?? "no machine"}{def ? ", with its own settings" : `, in ${where}`}
					</p>
				)}
				<Button class="btn-primary btn-large" type="submit" form="new-agent" disabled={busy} why={busy ? null : blocker} busy={busy}>
					{busy ? "Starting…" : "Start agent"}
					{!busy && <Kbd keys={[MOD, "⏎"]} />}
				</Button>
			</div>
		</div>
	);
}
