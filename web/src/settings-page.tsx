// Settings: configuration of agents and machines, and Appearance (the theme
// and terminal text). The signed-in person and their devices are on Profile. The app's sidebar lists the
// sections while Settings is open (SettingsSideNav; on a phone, its menu), and the page shows one section.
// A per-machine section picks its machine at the top.

import { Providers } from "./providers";
import type { ComponentChildren } from "preact";
import { useEffect, useState } from "preact/hooks";
import type { Dine, MachineState } from "./dine";
import { Users } from "./app-settings";
import { Notifications } from "./notifications";
import type { Channel, EventKind, ImportConflict } from "./types";
import { HostAvatar } from "./host-avatar";
import { goTo, Link } from "./link";
import { MyCredentials } from "./my-credentials";
import { Connectors } from "./connectors";
import { BrowserProfiles } from "./browser-profiles";
import { MachineSettingsPanel } from "./machine-settings-view";
import { AgentDefaults } from "./agent-defaults";
import { Appearance } from "./appearance";
import { VoiceSection } from "./voice-settings";
import { SECTIONS, sectionOf, type SectionId, type SectionInfo } from "./settings-sections";
import { Button, Command, Icon, OsMark, toast } from "./ui";
import { Segmented } from "./segmented";
import { Fold } from "./fold";
import { SettingsCard, SettingsRow, Status } from "./settings-row";
import { SECTION_ICON } from "./section-icons";
import { useCreds } from "./cred-name";
import { credTitle, needsAttention } from "./cred-identity";
import "./settings.css";


export function SettingsPage({ dine, section, machine, file, off, channel }: { dine: Dine; section: SectionId; machine?: string; file?: string; off?: EventKind; channel?: Channel }) {
	const shown = sectionOf(section) ?? SECTIONS[0];
	return <SectionBody dine={dine} s={shown} machine={machine} file={file} off={off} channel={channel} />;
}

/** On a settings page the app's sidebar lists the sections instead: Back to app, the title, then each group
 * with its sections. Credentials carries a dot while one of them needs the person. */
export function SettingsSideNav({ dine, current, onBack }: { dine: Dine; current: SectionId; onBack: () => void }) {
	const cp = dine.fleetMachine();
	const attention = useCreds(dine, cp?.machine, cp?.link === "online").some((c) => needsAttention(c));
	const groups = [...new Set(SECTIONS.map((s) => s.group))];
	return (
		<>
			<button type="button" class="side-item side-back" onClick={onBack} title="Back to app">
				<Icon.back size={16} />
				<span class="lbl">Back to app</span>
			</button>
			<h2 class="side-settings-title">Settings</h2>
			{groups.map((g) => (
				<section key={g} class="side-group-sec" aria-labelledby={`side-set-${g}`}>
					<h3 class="side-label" id={`side-set-${g}`}>
						{g}
					</h3>
					<nav class="nav side-main" aria-labelledby={`side-set-${g}`}>
						{SECTIONS.filter((s) => s.group === g).map((s) => {
							const I = SECTION_ICON[s.id];
							return (
								<Link key={s.id} to={{ name: "config", section: s.id }} class={`side-item${current === s.id ? " active" : ""}`} current={current === s.id} label={s.label}>
									<I size={16} />
									<span class="lbl">{s.label}</span>
									{s.id === "credentials" && attention && <i class="side-dot" role="img" aria-label="needs attention" />}
								</Link>
							);
						})}
					</nav>
				</section>
			))}
		</>
	);
}

/** The head every section shares: its title and line, the section's main action (Add credential) on the right. */
export function SectionHead({ s, action, children }: { s: SectionInfo; action?: ComponentChildren; children?: ComponentChildren }) {
	return (
		<div class="page-head set-head">
			<div class="set-head-row">
				<div class="set-head-text">
					<h1>{s.label}</h1>
					<p class="sub">{s.sub}.</p>
				</div>
				{action && <div class="set-head-action">{action}</div>}
			</div>
			{children}
		</div>
	);
}

function SectionBody({ dine, s, machine, file, off, channel }: { dine: Dine; s: SectionInfo; machine?: string; file?: string; off?: EventKind; channel?: Channel }) {
	const machines = [...dine.states.values()];
	// The machine in the address, else the first that answers, else the first.
	// A fleet section always reads the control plane.
	const m = s.fleet ? dine.fleetMachine() : s.perMachine ? (machines.find((x) => x.machine.id === machine) ?? machines.find((x) => x.link === "online") ?? machines[0]) : undefined;
	const head = (
		<SectionHead s={s}>
			{s.perMachine && machines.length > 1 && <MachinePicker dine={dine} section={s.id} current={m?.machine.id} />}
		</SectionHead>
	);
	// Agent defaults lays out its own page: its file editor takes the whole screen.
	if (s.id === "agent-defaults" && m && m.link === "online") return <AgentDefaults key={m.machine.id} dine={dine} machine={m.machine} head={head} file={file} />;
	// A section whose main actions sit beside its title (Add credential; Import and New Chrome profile) draws the head
	// itself, given this one.
	const withActions = (action: ComponentChildren) => <SectionHead s={s} action={action} />;
	if ((s.id === "credentials" || s.id === "browser-profiles" || s.id === "providers") && m?.link === "online")
		return (
			<main class="content settings-page set-section">
				{s.id === "credentials" ? <MyCredentials key={m.machine.id} dine={dine} machine={m.machine} head={withActions} /> : s.id === "providers" ? <Providers key={m.machine.id} dine={dine} machine={m.machine} head={withActions} /> : <BrowserProfiles key={m.machine.id} dine={dine} machine={m.machine} head={withActions} />}
			</main>
		);
	return (
		<main class="content settings-page set-section">
			{head}
			{(s.perMachine || s.fleet) && !m && <p class="hint">No machines yet.</p>}
			{s.fleet && m && m.link !== "online" && <ControlPlaneAway m={m} />}
			{s.id === "connectors" && m?.link === "online" && <Connectors key={m.machine.id} dine={dine} machine={m.machine} />}
			{s.id === "sandboxes" && m && <Sandboxes dine={dine} m={m} />}
			{s.id === "machines" && <Machines dine={dine} />}
			{s.id === "users" && <Users dine={dine} />}
			{s.id === "notifications" && <Notifications dine={dine} off={off} channel={channel} />}
			{s.id === "voice" && m?.link === "online" && <VoiceSection key={m.machine.id} dine={dine} machine={m.machine} />}
			{s.id === "appearance" && <Appearance dine={dine} />}
		</main>
	);
}

/** Which machine a per-machine section shows; the pick is part of the address. */
function MachinePicker({ dine, section, current }: { dine: Dine; section: SectionId; current?: string }) {
	return (
		<div class="field settings-machine">
			<span class="label head-with-icon" id="settings-machine-label">
				<Icon.server size={14} />
				Machine
			</span>
			<Segmented
				label="Machine"
				value={current ?? ""}
				onChange={(machine) => goTo({ name: "config", section, machine })}
				options={[...dine.states.values()].map((s) => ({ value: s.machine.id, icon: <OsMark os={s.os} size={15} />, label: s.link === "online" ? s.machine.name : `${s.machine.name}, ${s.link}` }))}
			/>
		</div>
	);
}

/** The control plane, which holds every fleet setting, does not answer. Nothing older stands in for it. */
function ControlPlaneAway({ m }: { m: MachineState }) {
	return (
		<p class="settings-note" role="status">
			<Icon.unplugged size={18} />
			<span>
				{m.machine.name}, the fleet's control plane, is {m.link === "connecting" ? "connecting" : "offline"}. Credentials, connectors and agent defaults are kept there and open once it answers. Agents already running keep running; starting new ones waits for it.
			</span>
		</p>
	);
}

/** Machines whose old state the control plane could not take over: each keeps all of it until the move succeeds. */
function Handover({ dine, cp }: { dine: Dine; cp: MachineState }) {
	const [errors, setErrors] = useState<string[]>([]);
	const online = cp.link === "online";
	useEffect(() => {
		if (!online) return;
		void dine.request(cp.machine, { op: "control_plane_status" }).then(
			(r) => r.result === "control_plane_status" && setErrors(r.status.import_errors ?? []),
			() => {},
		);
	}, [cp.machine.id, online]);
	if (errors.length === 0) return null;
	return (
		<div class="settings-note" role="alert">
			<Icon.alert size={18} />
			<span>
				Moving the fleet's settings to {cp.machine.name} is not finished. Nothing was deleted; it retries on its own.
				<ul>
					{errors.map((e) => (
						<li key={e}>{e}</li>
					))}
				</ul>
			</span>
		</div>
	);
}

/** What importing the machines' old state kept both ways, for the owner to look at. */
function Conflicts({ dine, cp }: { dine: Dine; cp: MachineState }) {
	const [list, setList] = useState<ImportConflict[]>([]);
	const online = cp.link === "online";
	useEffect(() => {
		if (!online) return;
		void dine.request(cp.machine, { op: "conflict_list" }).then(
			(r) => r.result === "conflicts" && setList(r.conflicts),
			() => {},
		);
	}, [cp.machine.id, online]);
	if (list.length === 0) return null;
	const dismiss = async (id: number) => {
		const r = await dine.request(cp.machine, { op: "conflict_dismiss", id });
		if (r.result === "error") return toast(r.message);
		setList((l) => l.filter((c) => c.id !== id));
	};
	return (
		<Fold title="Kept both ways" icon={<Icon.alert size={16} />} count={list.length}>
			<p class="hint">Moving every machine's settings onto the control plane found these twice, with different contents. Both were kept; check the second and remove what you do not need.</p>
			<ul class="rows">
				{list.map((c) => (
					<li class="row" key={c.id}>
						<div class="file-row">
							<span class="row-main">
								<span class="row-title">
									{c.name}, also kept as <span class="mono">{c.kept_as}</span>
								</span>
								<span class="row-sub">{c.detail}</span>
							</span>
							<Button class="btn-quiet" onClick={() => void dismiss(c.id)} aria-label={`Dismiss the note on ${c.name}`}>
								Looked at it
							</Button>
						</div>
					</li>
				))}
			</ul>
		</Fold>
	);
}

function Away({ m }: { m: MachineState }) {
	return (
		<p class="settings-note" role="status">
			<Icon.unplugged size={18} />
			<span>{m.machine.name} is {m.link === "connecting" ? "connecting" : "offline"}. Its settings open here once it answers.</span>
		</p>
	);
}

/** Each sandbox on the machine, opening its own settings: network, credentials, mounts and resources. */
function Sandboxes({ dine, m }: { dine: Dine; m: MachineState }) {
	const creds = useCreds(dine, m.machine, m.link === "online");
	const list = m.workspaces.filter((w) => w.agents.length > 0);
	return (
		<Fold title="Sandboxes" icon={<Icon.box size={16} />} count={list.length}>
			{list.length === 0 ? (
				<div class="panel empty-panel">
					<Icon.box size={20} />
					<p class="hint">No sandboxes on {m.machine.name}. Each agent you start gets one.</p>
				</div>
			) : (
				<ul class="rows">
					{list.map((w) => (
						<li class="row" key={w.id}>
							<Link to={{ name: "settings", machine: m.machine.id, agent: w.agents[0].id }} class="file-btn" label={`Settings of the sandbox ${w.projects.join(", ") || w.name}`}>
								<span class="row-lead">
									<span class="row-icon">
										<Icon.box size={18} />
									</span>
									<span class="row-main">
										<span class="row-title">{w.projects.join(", ") || w.name}</span>
										<span class="row-sub">
											{w.state}, {w.agents.length === 1 ? "1 agent" : `${w.agents.length} agents`}
											{w.policy.credentials.length ? `, ${w.policy.credentials.map((n) => credTitle(n, creds)).join(", ")}` : ", no credentials"}
										</span>
									</span>
								</span>
								<span class="file-state">
									<Icon.network size={14} />
									{w.policy.network.allowlist ? "Allowlist" : w.policy.network.deny.length ? `${w.policy.network.deny.length} blocked` : "Internet"}
								</span>
								<Icon.chevron size={16} />
							</Link>
						</li>
					))}
				</ul>
			)}
			<p class="hint">Network rules, credentials and mounts belong to each sandbox; changing them restarts it on the same disk.</p>
		</Fold>
	);
}

/** Every machine of the fleet: its picture, name and link, a rename, and how to add one. */
function Machines({ dine }: { dine: Dine }) {
	const machines = [...dine.states.values()];
	const cp = dine.fleetMachine();
	return (
		<>
			{cp && dine.controlPlane && <Handover dine={dine} cp={cp} />}
			{cp && dine.controlPlane && <Conflicts dine={dine} cp={cp} />}
			<div class="scard-list">
				{machines.map((m) => (
					<SettingsCard
						key={m.machine.id}
						mark={
							<span class="row-icon">
								<HostAvatar id={m.machine.id} />
							</span>
						}
						title={m.machine.name}
						summary={`${m.workspaces.length === 1 ? "1 sandbox" : `${m.workspaces.length} sandboxes`}${dine.controlPlane === m.machine.id ? " · control plane, holds the fleet's settings" : ""}`}
						status={<Status tone={m.link === "online" ? "ok" : m.link === "connecting" ? "needs" : "off"}>{m.link === "online" ? "Online" : m.link === "connecting" ? "Connecting" : "Offline"}</Status>}
						defaultOpen={machines.length === 1}
					>
						{m.link === "online" ? (
							<MachineSettingsPanel dine={dine} m={m} fleet={dine.controlPlane === m.machine.id || (!dine.controlPlane && m === cp)}>
								<NameRow dine={dine} m={m} />
							</MachineSettingsPanel>
						) : (
							<div class="scard-pad">
								<p class="hint">Its name, updates and settings show once it is online again.</p>
							</div>
						)}
					</SettingsCard>
				))}
			</div>
			<Fold title="Add a machine" icon={<Icon.plus size={16} />} defaultOpen={false}>
				<div class="panel">
					<p class="hint">On a machine you already have, run:</p>
					<Command text="dine invite" />
					<p class="hint">Then run the join command it prints on the new machine. This app shows it without signing in again.</p>
				</div>
			</Fold>
		</>
	);
}

/** A machine's name: Rename opens a field in its place, Enter saves, Escape cancels. */
function NameRow({ dine, m }: { dine: Dine; m: MachineState }) {
	const [editing, setEditing] = useState(false);
	const [busy, setBusy] = useState(false);
	const save = async (value: string) => {
		const name = value.trim();
		if (!name || name === m.machine.name) return setEditing(false);
		setBusy(true);
		try {
			const r = await dine.request(m.machine, { op: "rename_machine", machine: m.machine.id, name });
			if (r.result === "error") return toast(`Could not rename: ${r.message}`, "bad");
			m.machine = { ...m.machine, name };
			dine.emit();
			setEditing(false);
			toast(`Renamed to ${name}`);
		} catch (e) {
			toast(`Could not rename: ${e instanceof Error ? e.message : String(e)}`, "bad");
		} finally {
			setBusy(false);
		}
	};
	return (
		<SettingsRow
			mark={
				<span class="cred-icon">
					<Icon.tag size={18} />
				</span>
			}
			title="Name"
			actions={
				!editing && (
					<Button class="btn-quiet" aria-label={`Rename ${m.machine.name}`} onClick={() => setEditing(true)} icon={Icon.pencil}>
						Rename
					</Button>
				)
			}
		>
			{editing ? (
				<input
					class="input rename-field"
					aria-label="New machine name"
					defaultValue={m.machine.name}
					disabled={busy}
					maxLength={64}
					autoFocus
					onKeyDown={(e) => {
						if (e.key === "Enter") void save((e.target as HTMLInputElement).value);
						if (e.key === "Escape") setEditing(false);
					}}
					onBlur={(e) => void save((e.target as HTMLInputElement).value)}
				/>
			) : (
				<span class="row-sub">{m.machine.name}</span>
			)}
		</SettingsRow>
	);
}
