import type { ComponentChildren } from "preact";
// New agent's fields, shared with the schedule editor so the two are one
// form: the machine, the prompt, which agent to start, and the one account
// of each kind it may use.

import { isGithubPart } from "./github-access";
import { useEffect, useRef, useState } from "preact/hooks";
import type { Dine, MachineState } from "./dine";
import { brandOf } from "./brand";
import type { CloudSpec, ConnectionInfo, CredIdentity, DbInfo, KubeInfo, PresetInfo, RepoInfo, SshKeyInfo } from "./types";
import { AddCredential } from "./my-credentials";
import { ButtonGroup, MenuButton, SettingsRow, SettingsRows } from "./settings-row";
import { Link } from "./link";
import { Combobox } from "./combobox";
import { kubeLimits } from "./kube-view";
import { cloudLimits } from "./cloud-view";
import { accountKind, firstOfKind, groupCreds, groupLabel, lastAccount, newAccountName, pickedCreds, startAccess, type AccessRow } from "./cred-groups";
import { CRED_PRESETS } from "./cred-presets";
import { credHosts, credLabel, credWhat } from "./cred-identity";
import { TagBadges } from "./tag-badges";
import { accountChoice } from "./connectors-view";
import { safeImage } from "./avatar";
import { agentFor, checkAlert, credentialsOff, knownPresets, loadPresets, requiredSignIn, signIns } from "./presets";
import { cacheRepos, cachedRepos, watchRepos, type RepoList } from "./repos";
import { ButtonLink, CredFace, CredIcon, Icon, KindTile, OsMark } from "./ui";
import { Segmented } from "./segmented";
import { AttachButton, AttachedFiles } from "./attach";
import { Dictate } from "./dictate-field";
import { lastMachine, machineChoice, rememberMachine, settled } from "./machine-choice";
import type { Outgoing } from "./files";
import { accessSummary, machineSummary, type Summary } from "./form-summary";
import { Disclosure } from "./disclosure";
import type { MachineReach } from "./reach";
import { accessOff, type Profile } from "./bare";

export interface Cred {
	name: string;
	id?: string;
	env: string;
	hosts: string[];
	grant_by_default?: boolean;
	identity?: CredIdentity;
	/** Set for an account connected in Settings > Connectors. */
	connection?: ConnectionInfo;
	/** Its person's tags. */
	tags?: string[];
	/** Set for a Kubernetes cluster. */
	kube?: KubeInfo;
	/** Set for a database, reached only from a machine on its network. */
	db?: DbInfo;
	/** Set for an SSH key. */
	ssh?: SshKeyInfo;
	/** Set for an AWS, Google Cloud or Azure account. */
	cloud?: CloudSpec;
}

/**
 * The machine a form starts on: `initial`, a pick by hand (remembered on this
 * browser), else the default from machine-choice. The default holds once every
 * machine has answered, so it does not hop as free memory changes. Null when no
 * machine is online. Third, the Machine row's summary.
 */
export function useMachineChoice(dine: Dine, initial: string | null = null): [string | null, (id: string) => void, Summary] {
	const ms = [...dine.states.values()];
	const [picked, setPicked] = useState(initial);
	const [held, setHeld] = useState<string | null>(null);
	const choice = machineChoice(ms, { picked, held, last: lastMachine() });
	const ready = settled(ms);
	useEffect(() => {
		if (ready && !picked && choice !== held) setHeld(choice);
	}, [ready, picked, choice, held]);
	const pick = (id: string) => {
		setPicked(id);
		if (dine.states.has(id)) rememberMachine(id);
	};
	return [choice, pick, machineSummary(ms, { picked, held, last: lastMachine() })];
}

/** Every machine's LAN hosts and networks, asked of each once it is online; null for one that has not answered (`reach`). */
export function useMachineReach(dine: Dine): MachineReach[] {
	const ms = [...dine.states.values()];
	const [said, setSaid] = useState<Record<string, { lan: string[]; networks: string[] }>>({});
	const online = ms.filter((s) => s.link === "online").map((s) => s.machine.id);
	useEffect(() => {
		for (const s of ms.filter((x) => x.link === "online" && !(x.machine.id in said)))
			void dine
				.request(s.machine, { op: "machine_settings_get" })
				.then(
					(r) =>
						r.result === "machine_settings" &&
						setSaid((l) => ({ ...l, [s.machine.id]: { lan: r.settings.lan_hosts ?? [], networks: (r.settings.networks ?? []).map((n) => n.name) } })),
				)
				.catch(() => {});
	}, [online.join(" ")]);
	return ms.map((s) => ({ id: s.machine.id, name: s.machine.name, lan: said[s.machine.id]?.lan ?? null, networks: said[s.machine.id]?.networks ?? null }));
}

/** Why the credentials would not work on machine `machine`, with a button for each machine where they would. Nothing when they would. */
export function ReachNote({ dine, problem, onPick }: { dine: Dine; problem: { text: string; machines: string[] } | null; onPick: (id: string) => void }) {
	if (!problem) return null;
	return (
		<p class="hint reach-note" role="status">
			<Icon.alert size={14} /> {problem.text}{" "}
			{problem.machines.map((id) => (
				<button type="button" key={id} class="link" onClick={() => onPick(id)}>
					Use {dine.states.get(id)?.machine.name ?? id}
				</button>
			))}
		</p>
	);
}

/** Machine `m`'s GitHub repositories, asked with its stored token. */
export function useRepoList(dine: Dine, m: MachineState | undefined): RepoList {
	const [list, setList] = useState<RepoList>({ state: "loading" });
	useEffect(() => {
		if (!m) return;
		const id = m.machine.id;
		let stale = false;
		let timer: ReturnType<typeof setTimeout> | undefined;
		void watchRepos({
			request: (req) => dine.request(m.machine, req),
			cached: cachedRepos(id),
			show: (l) => {
				if (stale) return;
				setList(l);
				if (l.state === "ready" && !l.loading) cacheRepos(id, l.repos);
			},
			wait: () => new Promise((done) => (stale ? done(false) : (timer = setTimeout(() => done(!stale), 1500)))),
		});
		return () => {
			stale = true;
			clearTimeout(timer);
		};
	}, [m?.machine.id]);
	return list;
}

/** Asks machine `m` for one GitHub repository by owner/name (one its list lacks); null when GitHub does not know it. */
export function repoLookup(dine: Dine, m: MachineState | undefined): (name: string) => Promise<RepoInfo | null> {
	return (name) =>
		m
			? dine.request(m.machine, { op: "github_repos", name }).then(
					// A machine that does not look up answers its whole list.
					(r) => (r.result === "repos" ? (r.repos.find((x) => x.name.toLowerCase() === name.toLowerCase()) ?? null) : null),
					() => null,
				)
			: Promise.resolve(null);
}

/** The agents machine `m` can start, and the one picked (the wanted one when it is ready, else the first ready). */
export function usePresets(dine: Dine, m: MachineState | undefined, wanted: string): { presets: PresetInfo[] | null; preset: PresetInfo | undefined } {
	const machine = m?.machine.id ?? "";
	const [presets, setPresets] = useState<PresetInfo[] | null>(knownPresets(machine));
	useEffect(() => {
		if (!m) return;
		setPresets(knownPresets(m.machine.id));
		void loadPresets(m.machine.id, (req) => dine.request(m.machine, req)).then(setPresets);
	}, [machine]);
	// Another machine may not offer the agent chosen on the last one.
	const preset = presets?.find((x) => x.id === wanted && x.ready) ?? presets?.find((x) => x.ready);
	return { presets, preset };
}

/**
 * Machine `m`'s credentials, and per variable the account the agent gets and
 * whether it gets one. Switches start from each credential's "new agents get
 * it" setting; the agent's own sign-in is on and cannot be turned off, and
 * other agents' sign-ins start off. `initial`, when given, is the list chosen
 * before (an edited schedule's). A GitHub connection dine made for some
 * agent's repositories is not among them, unless it was chosen before.
 */
export function useAccess(dine: Dine, m: MachineState | undefined, preset: PresetInfo | undefined, presets: PresetInfo[] | null, initial?: string[] | null, profile: Profile = "full") {
	const [creds, setCreds] = useState<Cred[] | null>(null);
	const [rows, setRows] = useState<Record<string, AccessRow>>({});
	// What the person switched or picked here: kept when the list is worked out again (another machine, presets arriving).
	const edits = useRef<Record<string, Partial<AccessRow>>>({});
	const load = () =>
		m
			? dine
					.request(m.machine, { op: "cred_list" })
					.then((r) => setCreds(r.result === "credentials" ? r.credentials.filter((c) => !isGithubPart(c) || !!initial?.includes(c.id || c.name)) : []))
					.catch(() => setCreds([]))
			: Promise.resolve();
	useEffect(() => {
		if (!m) return;
		setCreds(null);
		void load();
	}, [m?.machine.id]);
	useEffect(() => {
		if (!(preset && creds && presets)) return;
		const required = requiredSignIn(preset, creds);
		// A bare start gets only the agent's own sign-in and what is switched on here.
		setRows(startAccess(groupCreds(creds), { required, off: accessOff(profile, creds, credentialsOff(preset, creds, presets)), last: lastAccount, keep: initial ? new Set(initial) : null, edits: edits.current }));
	}, [preset?.id, preset?.credential, creds, presets, profile]);
	const picked = pickedCreds(creds ?? [], rows);
	const set = (env: string, change: Partial<AccessRow>) => {
		edits.current = { ...edits.current, [env]: { ...edits.current[env], ...change } };
		setRows((r) => (r[env] ? { ...r, [env]: { ...r[env], ...change } } : r));
	};
	return {
		creds,
		rows,
		set,
		picked,
		/** Whether the person switched or picked anything here. */
		touched: () => Object.keys(edits.current).length > 0,
		reload: load,
	};
}

/** The Machine field: one chip per machine, offline ones refused; with `any`, a first chip for "any machine with room". With `summary`, folded to that line. */
export function MachineField({ dine, value, onChange, any, summary, open }: { dine: Dine; value: string; onChange: (id: string) => void; any?: { hint: string }; summary?: Summary; open?: boolean }) {
	const machines = [...dine.states.values()];
	const field = (
		<div class="field">
			<span class="label" id="machine-label"><Icon.server size={14} />
				Machine
			</span>
			<Segmented
				label="Machine"
				value={value}
				onChange={onChange}
				options={[
					...(any ? [{ value: "any", icon: <Icon.server size={15} />, label: "Any machine with room" }] : []),
					// An offline machine stays in the list, so a screen reader hears that it is offline.
					...machines.map((s) => ({ value: s.machine.id, icon: <OsMark os={s.os} size={15} />, label: s.link === "offline" ? `${s.machine.name}, offline` : s.machine.name, disabled: s.link === "offline" })),
				]}
			/>
			{any && value === "any" && <small class="hint">{any.hint}</small>}
		</div>
	);
	return summary ? (
		<Disclosure section="machine" title="Machine" icon={<Icon.server size={14} />} summary={summary} open={open}>
			{field}
		</Disclosure>
	) : (
		field
	);
}

/** Files that go with the prompt: those listed, a button to add more, and what happens to them. */
export interface Attach {
	files: { name: string; size: number }[];
	onRemove: (i: number) => void;
	onFiles: (f: Outgoing[]) => void;
	disabled: boolean;
	hint: string;
}

/** The Prompt field, with its files. An agent that takes no prompt gets neither, and the field says so. */
export function PromptField({ dine, id, preset, prompt, onPrompt, attach, lead, placeholder }: { dine: Dine; id: string; preset: PresetInfo | undefined; prompt: string; onPrompt: (p: string) => void; attach: Attach; lead?: ComponentChildren; placeholder?: string }) {
	const takesPrompt = preset?.prompt ?? true;
	return (
		<div class="field">
			<label for={id}><Icon.file size={14} /> Prompt</label>
			<Dictate
				dine={dine}
				onValue={onPrompt}
				disabled={!takesPrompt}
				foot={
					takesPrompt && (
						<div class="attach-row">
							{lead}
							<AttachButton label="Attach files" disabled={attach.disabled} onFiles={attach.onFiles}>
								Attach files
							</AttachButton>
							<p class="hint">{attach.hint}</p>
						</div>
					)
				}
			>
				<textarea id={id} class="textarea" rows={takesPrompt ? 4 : 2} value={takesPrompt ? prompt : ""} disabled={!takesPrompt} aria-describedby={takesPrompt ? undefined : `${id}-hint`} onInput={(e) => onPrompt(e.currentTarget.value)} placeholder={takesPrompt ? (placeholder ?? "What should the agent do?") : "Typed in its terminal"} />
				{takesPrompt && <AttachedFiles files={attach.files} onRemove={attach.onRemove} />}
			</Dictate>
			{!takesPrompt && (
				<p class="hint" id={`${id}-hint`}>
					{preset?.name} starts without a prompt. Type it in its terminal once it runs.
				</p>
			)}
		</div>
	);
}

/** The Agent field with its label, and the note for an agent installed on first start. */
export function AgentField({ presets, preset, machineName, onPick, command, onCommand }: Parameters<typeof AgentChoices>[0]) {
	return (
		<div class="field">
			<span class="label" id="agent-label"><Icon.bot size={14} />
				Agent
			</span>
			<AgentChoices presets={presets} preset={preset} machineName={machineName} onPick={onPick} command={command} onCommand={onCommand} />
			{preset?.install === "on_demand" && <InstallNote preset={preset} machine={machineName} />}
		</div>
	);
}

/** Before Start: an agent that is not in the base image is installed in its sandbox, and what its checks found. */
function InstallNote({ preset, machine }: { preset: PresetInfo; machine: string }) {
	const alert = checkAlert(preset);
	return (
		<div class={`install-note${alert ? " warn" : ""}`} role="note">
			<span class="install-note-icon">{alert ? <Icon.alert size={18} /> : <Icon.download size={18} />}</span>
			<div>
				<strong>Installed in the sandbox on first start</strong>
				<p>
					{preset.name} is not in the base image. dine installs it inside this agent's sandbox, never on {machine}, so the first start takes longer.
				</p>
				{alert && (
					<p class="install-note-warning">
						<strong>What the checks found.</strong> {alert}
					</p>
				)}
			</div>
		</div>
	);
}

/** The Access field, folded to what it gives; it opens when the agent's own sign-in is missing or a given credential was refused. */
export function AccessField({ hint, preset, open, ...p }: Omit<Parameters<typeof AccessPicker>[0], "agentName"> & { preset: PresetInfo | undefined; hint?: string; open?: boolean }) {
	const summary = accessSummary({ creds: p.access.creds, rows: p.access.rows, needs: preset ? { agent: preset.name, credentials: signIns(preset) } : undefined });
	return (
		<Disclosure section="access" title="Access" icon={<Icon.key size={14} />} summary={summary} open={open}>
			<div class="field">
				<span class="label"><Icon.key size={14} /> Access</span>
				<AccessPicker {...p} agentName={preset?.name} />
				{hint && <small class="hint">{hint}</small>}
			</div>
		</Disclosure>
	);
}

/** The Agent field: one choice per agent the machine can start, and the command line for "Command". */
export function AgentChoices({ presets, preset, machineName, onPick, command, onCommand }: { presets: PresetInfo[] | null; preset: PresetInfo | undefined; machineName: string; onPick: (id: string) => void; command: string; onCommand: (c: string) => void }) {
	return (
		<>
			{presets === null ? (
				<div class="choices" aria-labelledby="agent-label" aria-busy="true">
					<p class="hint choices-wait">Asking {machineName} which agents it can start…</p>
					{[0, 1, 2, 3, 4, 5].map((i) => (
						<span key={i} class="choice skeleton" aria-hidden="true" />
					))}
				</div>
			) : (
				<div class="choices" role="group" aria-labelledby="agent-label">
					{presets.map((x) => (
						<button type="button" key={x.id} class={`choice choice-${x.id}`} aria-pressed={preset?.id === x.id} aria-disabled={!x.ready || undefined} onClick={() => x.ready && onPick(x.id)}>
							<KindTile brand={brandOf(agentFor(x, "", "").harness)} />
							<span class="choice-text">
								<strong>{x.name}</strong>
								<span>{!x.ready ? (x.not_ready ?? "This machine cannot start it yet.") : x.id === "command" ? "Your own CLI" : x.vendor}</span>
							</span>
							<span class="choice-check" aria-hidden="true">
								<Icon.check size={14} />
							</span>
						</button>
					))}
				</div>
			)}
			{preset?.id === "command" && <input aria-label="Command" class="input mono" autoCapitalize="off" autoCorrect="off" spellcheck={false} value={command} onInput={(e) => onCommand(e.currentTarget.value)} placeholder="aider --message" />}
		</>
	);
}

/** One account in the Access picker: whose it is first ("@octocat"), the dine name under it; a refused one says so. */
function accountOption(c: Cred) {
	const l = credLabel(c);
	const badges = c.tags;
	if (c.connection) return { value: c.name, ...accountChoice(c.name, c.connection), avatar: safeImage(l.avatar) ?? undefined, badges };
	if (c.ssh) return { value: c.name, label: l.title, detail: credHosts(c).join(", ") || "No hosts yet", badges };
	// Called as on the Credentials page, without its service, which the row already names.
	const bad = l.state === "invalid" ? " · invalid or expired" : "";
	const second = l.who === c.name ? (l.account ?? c.hosts.join(", ")) : c.name;
	return { value: c.name, label: l.who, detail: `${second}${bad}`, avatar: safeImage(l.avatar) ?? undefined, badges };
}

/** The Access field: per kind of credential, a switch for whether the agent gets one, and which stored account. */
export function AccessPicker({ dine, m, access, agentName }: { dine: Dine; m: MachineState | undefined; access: ReturnType<typeof useAccess>; agentName?: string }) {
	const { creds, rows, set, reload, picked } = access;
	const first = firstOfKind(picked);
	const [adding, setAdding] = useState<{ kind: string; name: string } | null>(null);
	useEffect(() => setAdding(null), [m?.machine.id]);
	const groups = groupCreds(creds ?? []);
	// A kind you already have an account of can take another.
	const addable = groups.flatMap((g) => (g.kind ? [g.kind] : []));
	if (creds === null) return <p class="hint">Loading credentials…</p>;
	if (creds.length === 0)
		return (
			<div class="panel empty-panel">
				<Icon.key size={20} />
				<p class="hint">
					No credentials stored on {m?.machine.name}.{" "}
					<Link to={{ name: "config", section: "credentials", ...(m ? { machine: m.machine.id } : {}) }} class="link">
						Add them in Settings
					</Link>
					, or run <code class="mono">dine cred add</code> on the machine.
				</p>
			</div>
		);
	return (
		<>
			<SettingsRows toggle="Give" head={false} label="Credentials">
				{groups.map((g) => {
					const row = rows[g.env] ?? { account: null, on: false, required: false };
					const kind = groupLabel(g, row.account);
					const given = g.accounts.find((c) => c.name === row.account) ?? g.accounts[0];
					const hosts = [...new Set(g.accounts.flatMap(credHosts))];
					// One of several an agent may hold: the row is that credential, so it says which account it is instead of offering a choice.
					const what = g.accounts.length === 1 ? credWhat(given) : null;
					const isFirst = row.on && first.has(given.name);
					return (
						<SettingsRow
							key={g.env}
							mark={<CredFace c={given} />}
							title={kind}
							badges={
								<>
									{row.required && <span class="badge access-required">Required</span>}
									{isFirst && <span class="badge access-first" title="The sandbox's plain setup (default profile, current context, the variable itself) is this one">First: used when none is named</span>}
									{what !== null && <TagBadges tags={given.tags} />}
								</>
							}
							toggle={
								<input
									type="checkbox"
									class="switch"
									aria-label={`Give the agent ${kind}`}
									checked={row.on}
									disabled={row.required}
									title={row.required ? `${agentName ?? "This agent"} signs in with it` : undefined}
									onChange={(e) => set(g.env, { on: e.currentTarget.checked })}
								/>
							}
							actions={
								what === null && (
									<Combobox
										class={`account-pick${row.on ? "" : " is-off"}`}
										label={`${kind} account for the agent`}
										value={row.account ?? ""}
										disabled={!row.on}
										options={g.accounts.map((c) => accountOption(c))}
										onChange={(v) => set(g.env, { account: v })}
									/>
								)
							}
						>
							{what !== null && <span class="row-sub">{what}</span>}
							<span class="row-sub" title={hosts.join(", ")}>
								{row.required ? `${agentName ?? "This agent"} signs in with it` : !row.on ? "Not given" : g.accounts[0].kube ? `Through ${m?.machine.name ?? "the machine"}: ${kubeLimits(g.accounts[0].kube)}` : given.cloud ? `Through ${m?.machine.name ?? "the machine"}: ${cloudLimits(given.cloud)}` : g.accounts[0].ssh ? `Through ${m?.machine.name ?? "the machine"}: the private key never enters the sandbox` : `Real value only to ${hosts.length === 1 ? hosts[0] : `${hosts.length} hosts`}`}
							</span>
						</SettingsRow>
					);
				})}
			</SettingsRows>
			<ButtonGroup>
				{addable.length > 0 && (
					<MenuButton
						label="Add account"
						icon={Icon.plus}
						items={addable.map((k) => ({
							key: k,
							label: `Another ${accountKind(k)} account`,
							mark: <CredIcon c={{ name: k, env: CRED_PRESETS[k]?.env ?? "", hosts: CRED_PRESETS[k]?.hosts ?? [] }} size={16} />,
							onSelect: () => setAdding({ kind: k, name: newAccountName(k, creds.map((c) => c.name)) }),
						}))}
					/>
				)}
				<ButtonLink to={{ name: "config", section: "credentials", ...(m ? { machine: m.machine.id } : {}) }} class="btn-quiet" icon={Icon.key}>
					Manage credentials
				</ButtonLink>
			</ButtonGroup>
			{adding && m && (
				<AddCredential
					key={adding.name}
					dine={dine}
					machine={m.machine}
					kind={adding.kind}
					name={adding.name}
					onStored={async (name, env) => {
						await reload();
						set(env, { account: name, on: true });
						setAdding(null);
					}}
				/>
			)}
		</>
	);
}
