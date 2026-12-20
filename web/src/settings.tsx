// Change a running sandbox from outside: network, credentials, mounts and
// resources. Network, credential and mount changes restart the sandbox on
// its own disk and resume its agents; resources apply live when they can.

import { DelegateField } from "./delegate-field";
import { Disclosure } from "./disclosure";
import { useEffect, useState } from "preact/hooks";
import type { Dine } from "./dine";
import type { Row } from "./model";
import { ResizePanel } from "./resize";
import type { PolicyChange, Response } from "./types";
import { ConfirmButton } from "./confirm";
import { Link } from "./link";
import { inPlainWords } from "./machine-error";
import { Button, ButtonLink, Command, Icon, toast } from "./ui";
import { Segmented } from "./segmented";
import { NetworkField, useNetworkDraft } from "./network-field";
import { netLabel } from "./network";
import { CredToggle } from "./cred-name";
import { grantChanges, lendable } from "./cred-grants";
import { credLabel } from "./cred-identity";
import { Dictate } from "./dictate-field";

/** The sections a change can fail in; its error shows there, where the user is. */
type At = "projects" | "agent" | "delegate" | "network" | "credentials" | "mounts" | "resources";

/** Where a policy change's error belongs. */
function sectionOf(c: PolicyChange): At {
	if (c.change === "grant" || c.change === "revoke") return "credentials";
	if (c.change === "mount" || c.change === "unmount") return "mounts";
	if (c.change === "resources") return "resources";
	return "network";
}

interface Cred {
	name: string;
	id?: string;
	env: string;
	hosts: string[];
}


export function Settings({ dine, row, onAgent }: { dine: Dine; row: Row; onAgent: (agent: string) => void }) {
	const w = row.workspace;
	const p = w.policy;
	const [creds, setCreds] = useState<Cred[]>([]);
	const [error, setError] = useState<{ at: At; text: string } | null>(null);
	const [busy, setBusy] = useState(false);
	// The network being edited, applied in one restart.
	const net = useNetworkDraft(p.network);
	const [repo, setRepo] = useState("");
	const [agentKind, setAgentKind] = useState("claude");
	const [agentPrompt, setAgentPrompt] = useState("");

	const machine = row.machine.name;
	const fail = (at: At, e: unknown) => {
		const text = inPlainWords(e instanceof Error ? e.message : String(e), machine);
		setError({ at, text });
		// Resources has no error line of its own: say it where the user is.
		if (at === "resources") toast(text, "bad");
	};
	const loadCreds = async () => {
		const r = await dine.request(row.machine, { op: "cred_list" });
		if (r.result === "credentials") setCreds(r.credentials);
		else if (r.result === "error") fail("credentials", `the stored credentials could not be listed: ${r.message}`);
	};
	useEffect(() => void loadCreds().catch((e) => fail("credentials", e)), [row.machine.id]);


	/** Sends a change; says so in a toast when it lands, or in its section when it does not. */
	const send = async (at: At, req: Promise<Response>, done?: string) => {
		setBusy(true);
		setError(null);
		try {
			const r = await req;
			if (r.result === "error") fail(at, r.message);
			else if (done) toast(done);
			return r.result !== "error";
		} catch (e) {
			fail(at, e);
			return false;
		} finally {
			setBusy(false);
		}
	};
	const change = (c: PolicyChange) => send(sectionOf(c), dine.request(row.machine, { op: "update_policy", workspace: w.id, change: c }), `${said(c)}; the sandbox restarts`);
	// Credential switches wait for Apply: a sandbox takes its credentials when it boots, so one restart covers them all.
	const [credDraft, setCredDraft] = useState<Set<string> | null>(null);
	const wanted = credDraft ?? new Set(p.credentials);
	const credEdits = grantChanges(p.credentials, wanted);
	const applyCreds = async () => {
		for (const c of credEdits) if (!(await send("credentials", dine.request(row.machine, { op: "update_policy", workspace: w.id, change: c })))) return;
		setCredDraft(null);
		toast("Credentials changed; the sandbox restarts");
	};

	const addProject = async (e: Event) => {
		e.preventDefault();
		const v = repo.trim();
		if (!v || busy) return;
		const source = v.startsWith("https://") ? { kind: "git" as const, url: v } : { kind: "empty" as const, name: v };
		if (await send("projects", dine.request(row.machine, { op: "add_project", workspace: w.id, source }), `Added ${source.kind === "git" ? v.replace(/\.git$/, "").split("/").pop() : v}`)) setRepo("");
	};
	const addAgent = async () => {
		const harness = agentKind === "codex" ? { kind: "codex" as const } : { kind: "claude" as const };
		setBusy(true);
		setError(null);
		try {
			const r = await dine.request(row.machine, { op: "add_agent", workspace: w.id, agent: { harness, prompt: agentPrompt.trim() || null } });
			if (r.result === "created") onAgent(r.agent);
			else fail("agent", r.result === "error" ? r.message : `${machine} answered in a way this version of the app does not know. Reload the app and try again.`);
		} catch (e) {
			fail("agent", e);
		} finally {
			setBusy(false);
		}
	};
	/** The error of one section, read out when it appears. */
	const err = (at: At) => (error?.at === at ? <p class="error-text section-error" role="alert">{error.text}</p> : null);

	const restarting = w.state === "restarting";
	const failed = w.state === "failed";
	const n = p.network;
	const credHosts = [...new Set(creds.filter((c) => p.credentials.includes(c.id || c.name)).flatMap((c) => c.hosts))];

	return (
		<div class="screen">
			<main class="content settings-page set-section">
				<div class="page-head">
					<h1>Sandbox settings</h1>
					<p class="sub">Network, credentials and mounts restart it on the same disk; its agents pick up where they were.</p>
				</div>
				{restarting && (
					<p class="banner settings-status" role="status">
						Restarting: {w.detail ?? "applying the change"}
					</p>
				)}
				{w.new_rules && !restarting && (
					<p class="banner settings-status" role="status">
						New credential rules wait for its next start. dine never restarts a running sandbox for them; stop and start it to apply them now.
					</p>
				)}
				{failed && (
					<p class="settings-failed" role="alert">
						<Icon.alert size={18} />
						<span>The sandbox did not restart: {w.detail ?? "it stopped with an error"}. Undo the last change below, or open the terminal to see what it says.</span>
					</p>
				)}

				<div class="disclosures na-settings set-rows">
				<Disclosure section="ws-projects" title="Projects" icon={null} summary={{ text: w.projects.join(", "), attention: null }}>
					<div class="panel">
						<ul class="list">
							{w.projects.map((name) => (
								<li key={name}>
									<span class="row-lead">
										<span class="row-icon">
											<Icon.repo size={18} />
										</span>
										<span class="mono">/workspace/{name}</span>
									</span>
									{w.projects.length > 1 && (
										<ConfirmButton class="btn-quiet" disabled={busy} label={`Remove ${name}`} confirm="Remove?" onConfirm={() => send("projects", dine.request(row.machine, { op: "remove_project", workspace: w.id, name }), `Removed ${name}`)} icon={Icon.trash}>
											Remove
										</ConfirmButton>
									)}
								</li>
							))}
						</ul>
						<form class="inline-form" onSubmit={addProject}>
							<input class="input" aria-label="Repository or name" placeholder="https://github.com/owner/repo" value={repo} onInput={(e) => setRepo(e.currentTarget.value)} autoCapitalize="off" autoCorrect="off" spellcheck={false} enterKeyHint="go" />
							<Button class="btn-primary" type="submit" disabled={busy || !repo.trim()} icon={Icon.plus}>
								Add
							</Button>
						</form>
						{err("projects")}
						<p class="hint">A name instead of an address makes an empty project.{w.projects.length === 1 ? " A sandbox keeps at least one project." : ""}</p>
					</div>
				</Disclosure>

				<Disclosure section="ws-agent" title="Another agent" icon={null} summary={{ text: w.state === "running" ? "Start one beside it" : "Once the sandbox runs", attention: null }}>
					<div class="panel">
						<Segmented
							label="Agent"
							value={agentKind}
							onChange={setAgentKind}
							options={[
								{ value: "claude", label: "Claude Code" },
								{ value: "codex", label: "Codex" },
							]}
						/>
						<Dictate dine={dine} onValue={setAgentPrompt} onSend={() => void addAgent()}>
							<textarea class="textarea" aria-label="Prompt for the new agent" rows={2} placeholder="What should it do?" value={agentPrompt} onInput={(e) => setAgentPrompt(e.currentTarget.value)} />
						</Dictate>
						<Button class="btn-primary" disabled={busy || w.state !== "running"} onClick={addAgent} icon={Icon.play}>
							Start agent
						</Button>
						{err("agent")}
						<p class="hint">{w.state === "running" ? "It works next to the running agents, in the same sandbox." : "Agents can start once the sandbox is running again."}</p>
					</div>
				</Disclosure>

				<Disclosure section="ws-delegate" title="Delegation" icon={null} summary={{ text: (w.delegate ?? 0) === 0 ? "Its agents cannot start agents" : w.delegate === 1 ? "Its agents can start agents" : "Its agents, and theirs, can start agents", attention: null }}>
					<div class="panel">
						<DelegateField level={w.delegate ?? 0} most={2 - (w.parent?.depth ?? 0)} disabled={busy} onChange={(delegate) => void send("delegate", dine.request(row.machine, { op: "set_delegate", workspace: w.id, delegate }), delegate > 0 ? "Its agents can start agents" : "Its agents can no longer start agents")} />
					</div>
					{err("delegate")}
				</Disclosure>

				<Disclosure section="ws-network" title="Network" icon={null} summary={{ text: netLabel(n), attention: null }}>
					<div class="panel">
						<NetworkField idPrefix="ws-net" form={net.form} onChange={net.set} credHosts={credHosts} disabled={busy} />
						{err("network")}
						{net.changed && (
							<div class="panel-actions">
								<p class="hint">The sandbox restarts on the same disk, and its agents pick up where they were.</p>
								<Button disabled={busy} onClick={() => net.set(null)} icon={Icon.close}>
									Undo
								</Button>
								<Button class="btn-primary" disabled={busy} busy={busy} onClick={() => void change({ change: "net_set", network: net.network })} icon={Icon.refresh}>
									Apply and restart
								</Button>
							</div>
						)}
					</div>
				</Disclosure>

				<Disclosure section="ws-credentials" title="Credentials" icon={null} summary={{ text: p.credentials.length === 0 ? "None" : p.credentials.length === 1 ? "1 credential" : `${p.credentials.length} credentials`, attention: null }}>
					{creds.length > 0 && (
						<ul class="toggles">
							{creds.map((c) => {
								const id = c.id || c.name;
								const on = wanted.has(id);
								return (
									<li key={c.name}>
										<CredToggle
											c={c}
											aria-label={`Give the sandbox ${credLabel(c).title}`}
											checked={on}
											disabled={busy || (!on && !lendable(c, w.owner))}
											onChange={() => {
												const next = new Set(wanted);
												if (on) next.delete(id);
												else next.add(id);
												setCredDraft(next);
											}}
										/>
									</li>
								);
							})}
						</ul>
					)}
					{!w.owner && creds.some((c) => !lendable(c, w.owner)) && <p class="hint">Your own credentials go only to sandboxes you start signed in. This one was started by a device, the CLI or the machine, so it takes the fleet's credentials.</p>}
					{err("credentials")}
					{credEdits.length > 0 && (
						<div class="panel">
							<div class="panel-actions">
								<p class="hint">A sandbox takes its credentials when it starts: the machine sets which hosts get each real value as the sandbox boots, and its agents read their credential variables when they start. So it restarts on the same disk, and its agents pick up where they were.</p>
								<Button disabled={busy} onClick={() => setCredDraft(null)} icon={Icon.close}>
									Undo
								</Button>
								<Button class="btn-primary" disabled={busy} busy={busy} onClick={() => void applyCreds()} icon={Icon.refresh}>
									Apply and restart
								</Button>
							</div>
						</div>
					)}
					<div class="panel">
						<p class="hint">Stored on {dine.controlPlane ? "the control plane" : machine}. The sandbox sees a placeholder; the machine swaps in the real value for the listed hosts.</p>
						<ButtonLink to={{ name: "config", section: "credentials", machine: row.machine.id }} class="btn-quiet add-another" icon={Icon.key}>
							Add or replace credentials in Settings
						</ButtonLink>
					</div>
				</Disclosure>

				<Disclosure section="ws-mounts" title="Mounts" icon={null} summary={{ text: p.mounts.length === 0 ? "None" : p.mounts.map((m) => m.guest).join(", "), attention: null }}>
					<div class="panel">
						{p.mounts.length > 0 ? (
							<ul class="list">
								{p.mounts.map((m) => (
									<li key={m.guest}>
										<span class="row-lead">
											<span class="row-icon">
												<Icon.mount size={18} />
											</span>
											<span class="mono">
											{m.host} on {m.guest}
												{m.read_only ? ", read-only" : ""}
											</span>
										</span>
										<ConfirmButton class="btn-quiet" disabled={busy} label={`Stop sharing ${m.host}`} confirm="Stop sharing?" onConfirm={() => void change({ change: "unmount", guest: m.guest })} icon={Icon.trash}>
											Remove
										</ConfirmButton>
									</li>
								))}
							</ul>
						) : (
							<p class="hint">No folders from {machine} are shared with this sandbox.</p>
						)}
						{err("mounts")}
						<p class="hint">Sharing a folder needs the owner at the machine, so a lost phone cannot expose one. On {machine}, run:</p>
						<Command text={`dine mount ${w.id} <folder> /mnt/data --ro`} />
					</div>
				</Disclosure>

				<Disclosure section="ws-resources" title="Resources" icon={null} summary={{ text: `${p.cpus === 1 ? "1 CPU" : `${p.cpus} CPUs`} · ${p.memory_mib >= 1024 ? `${Math.round((p.memory_mib / 1024) * 10) / 10} GB` : `${p.memory_mib} MB`} of memory`, attention: null }}>
					<div class="panel">
						<ResizePanel dine={dine} row={row} />
					</div>
				</Disclosure>
				</div>
			</main>
		</div>
	);
}

/** A policy change in the words of its toast. */
function said(c: PolicyChange): string {
	switch (c.change) {
		case "net_allow":
			return `${c.host} is allowed`;
		case "net_deny":
			return `${c.host} is blocked`;
		case "net_only":
			return `Only ${c.hosts.join(", ")} can be reached`;
		case "net_reset":
			return "The network is back to the default";
		case "net_set":
			return netLabel(c.network);
		case "grant":
			return `Gave the sandbox ${c.credential}`;
		case "revoke":
			return `Took ${c.credential} from the sandbox`;
		case "mount":
			return `Shared ${c.host}`;
		case "unmount":
			return `Removed ${c.guest}`;
		case "resources":
			return c.cpus !== null ? `${c.cpus === 1 ? "1 CPU" : `${c.cpus} CPUs`}` : `${c.memory_mib !== null && c.memory_mib >= 1024 ? `${c.memory_mib / 1024} GB` : `${c.memory_mib} MB`} of memory`;
	}
}
