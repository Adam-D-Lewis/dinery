// One machine's own settings, under its row in Settings > Machines: the
// hosts on its network the sandboxes may reach, its memory ceiling and stall
// window. The models Pi offers are the fleet's, one list on every machine:
// they show under the control plane's row only.

import type { ComponentChildren } from "preact";
import { useEffect, useState } from "preact/hooks";
import type { Dine, MachineState } from "./dine";
import { formOf, networksProblem, PI_FALLBACK_MODEL, settingsOf, summary, type MachineForm } from "./machine-settings";
import { updateLines } from "./machine-update";
import type { MachineSettings, UpdateStatus } from "./types";
import { Button, Icon, toast } from "./ui";
import { Detail, SettingsRow, SettingsRows } from "./settings-row";

/** `children`: rows of its own (the name) that go first in the list. */
export function MachineSettingsPanel({ dine, m, fleet, children }: { dine: Dine; m: MachineState; fleet: boolean; children?: ComponentChildren }) {
	const [kept, setKept] = useState<MachineSettings | null>(null);
	const [form, setForm] = useState<MachineForm | null>(null);
	const [error, setError] = useState<string | null>(null);
	const [busy, setBusy] = useState(false);
	const online = m.link === "online";
	useEffect(() => {
		if (!online) return;
		dine.request(m.machine, { op: "machine_settings_get" }).then(
			(r) => (r.result === "machine_settings" ? setKept(r.settings) : setError(r.result === "error" ? r.message : "this machine's dine is older and has no machine settings")),
			(e) => setError(String(e)),
		);
	}, [m.machine.id, online]);
	if (!online) return null;
	const save = async () => {
		if (!form) return;
		const bad = networksProblem(form.networks);
		if (bad) return setError(bad);
		setBusy(true);
		try {
			const r = await dine.request(m.machine, { op: "machine_settings_set", settings: settingsOf(form) });
			if (r.result === "error") return setError(r.message);
			if (r.result !== "machine_settings") return setError("unexpected reply");
			setKept(r.settings);
			setForm(null);
			setError(null);
			toast(`Saved for new sandboxes on ${m.machine.name}`);
		} catch (e) {
			setError(e instanceof Error ? e.message : String(e));
		} finally {
			setBusy(false);
		}
	};
	const field = (k: keyof MachineForm) => (e: { currentTarget: { value: string } }) => setForm((f) => f && { ...f, [k]: e.currentTarget.value });
	const id = `machine-${m.machine.id.slice(0, 8)}`;
	return (
		<>
			<SettingsRows label={`Settings of ${m.machine.name}`}>
				{children}
				<MachineUpdate dine={dine} m={m} />
				{kept && (
					<SettingsRow
						mark={
							<span class="cred-icon">
								<Icon.sliders size={18} />
							</span>
						}
						title="Models and network"
						actions={
							!form && (
								<Button class="btn-quiet" aria-label={`Change models and network of ${m.machine.name}`} onClick={() => setForm(formOf(kept))} icon={Icon.pencil}>
									Change
								</Button>
							)
						}
					>
						<span class="row-sub">{summary(kept)}</span>
					</SettingsRow>
				)}
			</SettingsRows>
			{error && (
				<div class="scard-pad">
					<p class="error-text" role="alert">
						{error}
					</p>
				</div>
			)}
			{form && (
				<div class="scard-pad">
				<form
					class="panel"
					onSubmit={(e) => {
						e.preventDefault();
						void save();
					}}
				>
					{fleet && (
						<div class="field">
							<label for={`${id}-default`}>
								<Icon.sliders size={14} />
								Pi's default model, on every machine
							</label>
							<input id={`${id}-default`} class="input mono" autoCapitalize="off" spellcheck={false} value={form.piDefaultModel} onInput={field("piDefaultModel")} placeholder={PI_FALLBACK_MODEL} />
						</div>
					)}
					<div class="field">
						<label for={`${id}-hosts`}>
							<Icon.network size={14} />
							LAN hosts sandboxes may reach on port 443
						</label>
						<input id={`${id}-hosts`} class="input mono" autoCapitalize="off" spellcheck={false} value={form.lanHosts} onInput={field("lanHosts")} placeholder="llm.lan.example.com" />
					</div>
					<div class="field">
						<label for={`${id}-networks`}>
							<Icon.waypoints size={14} />
							Private networks this machine is on, one per line
						</label>
						<textarea id={`${id}-networks`} class="textarea mono" rows={2} spellcheck={false} autoCapitalize="off" value={form.networks} onInput={field("networks")} placeholder="wg-ops:wireguard:10.20.0.0/24" />
					</div>
					{fleet && (
						<div class="field">
							<label for={`${id}-models`}>
								<Icon.server size={14} />
								Pi models.json (extra providers), on every machine
							</label>
							<textarea id={`${id}-models`} class="textarea mono editor" rows={8} spellcheck={false} autoCapitalize="off" value={form.piModels} onInput={field("piModels")} placeholder='{"providers": {"lab": {"baseUrl": "https://llm.lan.example.com/v1", "api": "openai-completions", "apiKey": "none", "models": [{"id": "gpu"}]}}}' />
						</div>
					)}
					<div class="field">
						<label for={`${id}-cpus`}>
							<Icon.cpu size={14} />
							A new sandbox gets (CPUs)
						</label>
						<input id={`${id}-cpus`} class="input mono" type="number" min="1" step="1" inputMode="numeric" value={form.sandboxCpus} onInput={field("sandboxCpus")} placeholder="half this machine's, 4 to 16" />
					</div>
					<div class="field">
						<label for={`${id}-memory`}>
							<Icon.gauge size={14} />
							A new sandbox gets (GB of memory)
						</label>
						<input id={`${id}-memory`} class="input mono" type="number" min="0.5" step="0.125" inputMode="decimal" value={form.sandboxMemoryGb} onInput={field("sandboxMemoryGb")} placeholder="a quarter of this machine's, 4 to 16" />
					</div>
					<div class="field">
						<label for={`${id}-grow`}>
							<Icon.gauge size={14} />
							After running out of memory, grow a sandbox up to (GB)
						</label>
						<input id={`${id}-grow`} class="input mono" type="number" min="0.5" step="0.125" inputMode="decimal" value={form.growMaxGb} onInput={field("growMaxGb")} placeholder="never" />
					</div>
					<div class="field">
						<label for={`${id}-stall`}>
							<Icon.clock size={14} />
							A working agent with no progress is stalled after (minutes)
						</label>
						<input id={`${id}-stall`} class="input mono" type="number" min="1" max="1440" step="1" inputMode="numeric" value={form.stallMinutes} onInput={field("stallMinutes")} placeholder="3" />
					</div>
					<p class="hint">New sandboxes on {m.machine.name} get the hosts{fleet ? ", and new sandboxes on every machine the Pi models" : ""}; running ones keep what they have. Blank means none: Pi then starts on Claude. A private network is one this machine already joined (dine does not set it up): credentials that live in it, such as a database behind WireGuard, are used only from machines on it. The memory ceiling and the stall window apply to every sandbox here at once: dine doubles a sandbox's memory, up to the ceiling, when the kernel kills a process in it for want of memory, and shows a working agent stalled once its screen (beyond its spinner and timer) and its running tool (CPU, writes) show no progress for the window. dine never types into a stalled agent; you may interrupt it.</p>
					<div class="file-row">
						<Button class="btn-primary" type="submit" busy={busy} disabled={busy} icon={Icon.check}>
							Save
						</Button>
						<Button class="btn-quiet" type="button" disabled={busy} onClick={() => (setForm(null), setError(null))}>
							Cancel
						</Button>
					</div>
				</form>
				</div>
			)}
		</>
	);
}

/** The machine's self-update: what it runs, what it is doing, and pause, resume and check now. */
function MachineUpdate({ dine, m }: { dine: Dine; m: MachineState }) {
	const [status, setStatus] = useState<UpdateStatus | null>(null);
	const [error, setError] = useState<string | null>(null);
	const [busy, setBusy] = useState(false);
	const ask = async (req: { op: "update_status" } | { op: "update_pause"; paused: boolean } | { op: "update_now" }) => {
		try {
			const r = await dine.request(m.machine, req);
			if (r.result === "update") return (setStatus(r.status), setError(null));
			// A machine from before self-update has nothing to show.
			if (req.op !== "update_status") setError(r.result === "error" ? r.message : "unexpected reply");
		} catch (e) {
			setError(e instanceof Error ? e.message : String(e));
		}
	};
	useEffect(() => {
		void ask({ op: "update_status" });
		const t = setInterval(() => void ask({ op: "update_status" }), 15_000);
		return () => clearInterval(t);
	}, [m.machine.id]);
	if (!status) return null;
	const run = async (req: { op: "update_pause"; paused: boolean } | { op: "update_now" }) => {
		setBusy(true);
		await ask(req);
		setBusy(false);
	};
	const [head, ...rest] = updateLines(status, Math.floor(Date.now() / 1000));
	return (
		<SettingsRow
			mark={
				<span class="cred-icon">
					<Icon.download size={18} />
				</span>
			}
			title="Updates"
			badges={error && <span class="badge cred-bad">Failed</span>}
			details={
				rest.length > 0 || error ? (
					<dl>
						{rest.map((l, i) => (
							<Detail key={i} name={i === 0 ? "Now" : ""}>
								{l}
							</Detail>
						))}
						{error && <Detail name="Problem">{error}</Detail>}
					</dl>
				) : undefined
			}
			actions={
				<>
					{/* A device may resume updates, never pause them: that is the owner's at the machine. */}
					{status.settings.enabled && status.settings.paused ? (
						<Button class="btn-quiet" busy={busy} disabled={busy} aria-label={`Resume updates of ${m.machine.name}`} onClick={() => void run({ op: "update_pause", paused: false })} icon={Icon.play}>
							Resume
						</Button>
					) : (
						<span class="srow-slot" aria-hidden="true" />
					)}
					<Button class="btn-quiet" busy={busy} disabled={busy} aria-label={`Check ${m.machine.name} for an update now`} onClick={() => void run({ op: "update_now" })} icon={Icon.download}>
						Check now
					</Button>
				</>
			}
		>
			<span class="row-sub">{head}</span>
		</SettingsRow>
	);
}
