// Choosing a model (docs/design/models.md): the catalogue a machine serves,
// in the app's one dropdown grouped by provider, with each provider's mark and
// what each model needs. New agent starts on the choice; the agent and chat
// headers move a running agent to it (ModelSwitch).

import { createPortal } from "preact/compat";
import { useEffect, useId, useState } from "preact/hooks";
import type { Dine } from "./dine";
import { usePresets } from "./agent-fields";
import { Chevron, Combobox, type Option } from "./combobox";
import { Dialog } from "./dialog";
import { ProviderMark } from "./logos/marks";
import { fitOf, fitText, harnessProblem, modelOptions, splitModel } from "./models-view.ts";
import type { Row } from "./model";
import type { MachineInfo, PresetInfo, ProviderInfo, Response } from "./types";
import { Button, Icon, toast } from "./ui";
import "./model-picker.css";

/** The catalogue as machine `m` serves it; null until it answers. */
export function useModels(dine: Dine, m: MachineInfo | undefined): { providers: ProviderInfo[] | null; error: string | null } {
	const [state, setState] = useState<{ providers: ProviderInfo[] | null; error: string | null }>({ providers: null, error: null });
	useEffect(() => {
		if (!m) return;
		let live = true;
		setState({ providers: null, error: null });
		void dine
			.request(m, { op: "models" })
			.then((r: Response) => live && setState(r.result === "models" ? { providers: r.providers, error: null } : { providers: [], error: r.result === "error" ? r.message : `Unexpected reply: ${r.result}` }))
			.catch((e: unknown) => live && setState({ providers: [], error: e instanceof Error ? e.message : String(e) }));
		return () => {
			live = false;
		};
	}, [m?.id]);
	return state;
}

/** Harness ids to names, from the presets a machine offers. */
export function harnessNames(presets: PresetInfo[] | null): Map<string, string> {
	return new Map((presets ?? []).map((p) => [p.id, p.name]));
}

/** The model's display name and its provider, or the text as it is for a model the catalogue does not list. */
export function modelLabel(providers: ProviderInfo[] | null, model: string): { name: string; provider: ProviderInfo | null } {
	const s = splitModel(model);
	const p = (s && providers?.find((x) => x.id === s[0])) || null;
	return { name: (s && p?.models.find((m) => m.id === s[1])?.name) || model, provider: p };
}

const DEFAULT = "";

function options(providers: ProviderInfo[], opts: Parameters<typeof modelOptions>[1], defaultDetail: string): Option[] {
	return [
		{ value: DEFAULT, label: "The agent's own default", detail: defaultDetail, lead: <Icon.bot size={16} /> },
		...modelOptions(providers, opts).map((o) => ({ ...o, lead: <ProviderMark provider={splitModel(o.value)?.[0] ?? ""} size={16} /> })),
	];
}

/** The chosen model on the dropdown's button: the provider's mark, the model's name and its provider. */
function Chosen({ providers, value, empty, size = 16 }: { providers: ProviderInfo[]; value: string; empty: string; size?: number }) {
	const { name, provider } = modelLabel(providers, value);
	return (
		<span class="mp-chosen">
			{value && provider ? <ProviderMark provider={provider.id} size={size} /> : <Icon.bot size={size} />}
			{!value && <span class="mp-name">{empty}</span>}
			{value && <span class="mp-name">{name}</span>}
			{value && provider && <span class="mp-provider">{provider.name}</span>}
			<Chevron />
		</span>
	);
}

/** New agent's model field: every model, grouped by provider, with what each needs; "" is the agent's own default. */
export function ModelPicker({ id, providers, value, onChange, defaultDetail }: { id: string; providers: ProviderInfo[] | null; value: string; onChange: (v: string) => void; defaultDetail: string }) {
	if (!providers) return <p class="hint mp-loading">Loading the models…</p>;
	return (
		<Combobox id={id} class="mp-combo" label="Model" value={value} options={options(providers, {}, defaultDetail)} onChange={onChange} search searchPlaceholder="Search models or providers" empty="No model matches">
			<Chosen providers={providers} value={value} empty="The agent's own default" />
		</Combobox>
	);
}

/** What a model needs, under New agent's picker: the credential it uses, or what to add first. */
export function ModelNeeds({ providers, value }: { providers: ProviderInfo[] | null; value: string }) {
	const p = modelLabel(providers, value).provider;
	if (!value || !p) return null;
	const f = fitOf(p);
	const bad = f.kind === "missing" || f.kind === "unavailable";
	const text =
		f.kind === "missing"
			? `${f.add}, then start.`
			: f.kind === "ready"
				? f.credential
					? `Uses credential ${f.credential}.`
					: "Needs no key."
				: f.kind === "several"
					? `Uses credential ${f.names.join(" or ")}: choose which under Access.`
					: `${fitText(f)}.`;
	return (
		<p class={`hint mp-needs${bad ? " is-bad" : ""}`}>
			{bad ? <Icon.alert size={14} /> : <Icon.key size={14} />}
			<span>{text}</span>
		</p>
	);
}

/** Why New agent cannot start on `value` yet, or null. */
export function modelBlocker(providers: ProviderInfo[] | null, value: string): string | null {
	const p = modelLabel(providers, value).provider;
	if (!value || !p) return null;
	const f = fitOf(p);
	if (f.kind === "missing") return `${value} needs a ${f.env} credential. ${f.add}.`;
	if (f.kind === "unavailable") return `${p.name} is unavailable on this machine: ${f.why}.`;
	return null;
}

/**
 * The model of a running agent in its page's header (and the orchestrator's in the chat's): a dropdown of every model
 * that moves it in place, on its own conversation, after saying what that does: the agent restarts, and a credential
 * the sandbox lacks is named and granted.
 */
export function ModelSwitch({ dine, row }: { dine: Dine; row: Row }) {
	const { providers } = useModels(dine, row.machine);
	const [asked, setAsked] = useState<string | null>(null);
	const harness = row.agent.harness.kind === "preset" ? row.agent.harness.id : row.agent.harness.kind;
	const { presets } = usePresets(dine, dine.states.get(row.machine.id), harness);
	if (row.agent.harness.kind === "command" || !providers) return null;
	const names = harnessNames(presets);
	const held = row.workspace.policy?.credentials ?? [];
	const current = row.agent.model ?? DEFAULT;
	return (
		<>
			<Combobox
				class="mp-switch"
				label="Model"
				value={current}
				options={options(providers, { held, harness, names }, "What it started on")}
				onChange={(v) => v !== current && v && setAsked(v)}
				search
				searchPlaceholder="Search models or providers"
				empty="No model matches"
			>
				<Chosen providers={providers} value={current} empty="Default model" size={12} />
			</Combobox>
			{/* Over the page, not inside the header line it was opened from. */}
			{asked && createPortal(<SwitchDialog dine={dine} row={row} providers={providers} model={asked} names={names} harness={harness} held={held} onClose={() => setAsked(null)} />, document.body)}
		</>
	);
}

function SwitchDialog({ dine, row, providers, model, names, harness, held, onClose }: { dine: Dine; row: Row; providers: ProviderInfo[]; model: string; names: Map<string, string>; harness: string; held: string[]; onClose: () => void }) {
	const id = useId();
	const [busy, setBusy] = useState(false);
	const [error, setError] = useState<string | null>(null);
	const { name, provider } = modelLabel(providers, model);
	const f = provider ? fitOf(provider, held) : null;
	const grant = f?.kind === "grant" ? f.credential : null;
	const cannot = harnessProblem(providers, model, harness, names);
	const agentName = names.get(harness) ?? harness;
	const move = async () => {
		setBusy(true);
		setError(null);
		try {
			const r = await dine.request(row.machine, { op: "set_model", agent: row.agent.id, model, ...(grant ? { grant } : {}) });
			if (r.result === "ok") {
				toast(`${agentName} restarts on ${name}`);
				onClose();
			} else setError(r.result === "error" ? r.message : `Unexpected reply: ${r.result}`);
		} catch (e) {
			setError(e instanceof Error ? e.message : String(e));
		} finally {
			setBusy(false);
		}
	};
	return (
		<Dialog titleId={`${id}-title`} leadId={`${id}-lead`} class="mp-dialog" onClose={onClose}>
			<h2 id={`${id}-title`}>Move to {name}?</h2>
			<p id={`${id}-lead`} class="lead">
				{cannot
					? `${cannot}. Start a new agent on it from New agent.`
					: `${agentName} restarts on its own conversation with ${name}${provider ? ` from ${provider.name}` : ""}. Anything it is doing now stops.`}
			</p>
			{grant && !cannot && (
				<p class="mp-grant">
					<Icon.key size={16} />
					<span>
						Grants the credential <strong>{grant}</strong> to this sandbox. The sandbox restarts to take it, and every agent in it resumes.
					</span>
				</p>
			)}
			{error && (
				<p class="start-error" role="alert">
					<Icon.alert size={18} />
					<span>{error}</span>
				</p>
			)}
			<div class="bulk-dialog-foot">
				<Button class="dialog-initial" onClick={onClose} icon={Icon.close}>
					Cancel
				</Button>
				{!cannot && (
					<Button class="btn-primary" busy={busy} onClick={() => void move()} icon={Icon.refresh}>
						{grant ? "Grant and move" : "Move"}
					</Button>
				)}
			</div>
		</Dialog>
	);
}
