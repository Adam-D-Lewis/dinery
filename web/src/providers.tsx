// Settings > Providers (docs/design/models.md): every model provider of the
// fleet, and the owner's own ones added, changed or removed here. The owner's
// are kept with the fleet's Pi models.json, so the providers set there by
// hand are listed as they are, with every field they had.

import { useEffect, useState } from "preact/hooks";
import type { Dine } from "./dine";
import { Combobox } from "./combobox";
import { ConfirmButton } from "./confirm";
import { ProviderMark } from "./logos/marks";
import { draftOf, keyChoices, modelIds, providerLine, type ProviderForm } from "./providers-view.ts";
import { Detail, SettingsCard, SettingsRow, SettingsRows } from "./settings-row";
import { Segmented } from "./segmented";
import type { CredInfo, MachineInfo, ProviderInfo, Response } from "./types";
import { Button, Icon, toast } from "./ui";
import type { ComponentChildren } from "preact";
import "./model-picker.css";

const message = (r: Response) => (r.result === "error" ? r.message : `Unexpected reply: ${r.result}`);
const BLANK: ProviderForm = { id: "", name: "", baseUrl: "", api: "open_ai", env: "", models: "" };

function formOf(p: ProviderInfo): ProviderForm {
	return { id: p.id, name: p.name === p.id ? "" : p.name, baseUrl: p.base_url, api: p.api === "anthropic" ? "anthropic" : "open_ai", env: p.env ?? "", models: p.models.map((m) => m.id).join("\n") };
}

export function Providers({ dine, machine, head }: { dine: Dine; machine: MachineInfo; head: (action: ComponentChildren) => ComponentChildren }) {
	const [providers, setProviders] = useState<ProviderInfo[] | null>(null);
	const [creds, setCreds] = useState<CredInfo[]>([]);
	const [error, setError] = useState<string | null>(null);
	const [editing, setEditing] = useState<{ form: ProviderForm; n: number; isNew: boolean } | null>(null);
	const load = async () => {
		const [m, c] = await Promise.all([dine.request(machine, { op: "models" }), dine.request(machine, { op: "cred_list" })]);
		if (m.result === "models") setProviders(m.providers);
		else setError(message(m));
		if (c.result === "credentials") setCreds(c.credentials);
	};
	useEffect(() => {
		void load();
	}, [machine.id]);
	const builtin = (providers ?? []).filter((p) => p.source === "builtin").map((p) => p.id);
	const remove = async (id: string) => {
		const r = await dine.request(machine, { op: "provider_delete", id });
		if (r.result !== "machine_settings") return setError(message(r));
		toast(`Removed ${id}`);
		await load();
	};
	const own = (providers ?? []).filter((p) => p.source !== "builtin");
	const theirs = (providers ?? []).filter((p) => p.source === "builtin");
	const handMade = own.filter((p) => p.source === "pi_models").length;
	return (
		<section class="section providers-page">
			{head(
				<Button class="btn-primary" icon={Icon.plus} onClick={() => setEditing({ form: BLANK, n: Date.now(), isNew: true })}>
					Add provider
				</Button>,
			)}
			{error && (
				<p class="error-text section-error" role="alert">
					{error}
				</p>
			)}
			{editing && (
				<ProviderEditor
					key={editing.n}
					dine={dine}
					machine={machine}
					initial={editing.form}
					isNew={editing.isNew}
					creds={creds}
					builtin={builtin}
					onSaved={async () => {
						setEditing(null);
						await load();
					}}
					onCancel={() => setEditing(null)}
				/>
			)}
			{providers === null && <span class="skeleton" style="height: 160px" />}
			{providers && (
				<>
					<SettingsCard mark={<Icon.server size={18} />} title="Yours" summary={`${own.length} provider${own.length === 1 ? "" : "s"}`} defaultOpen>
						{handMade > 0 && (
							<p class="hint providers-note">
								{handMade === 1 ? "One provider comes" : `${handMade} providers come`} from the Pi models.json set with <code>dine machine set --pi-models</code>. They are kept as they are; changing one here keeps every field it had.
							</p>
						)}
						{own.length === 0 ? (
							<p class="hint providers-note">None yet. Add a server on your network or any OpenAI-compatible service.</p>
						) : (
							<SettingsRows label="Your providers">
								{own.map((p) => (
									<ProviderRow
										key={p.id}
										p={p}
										actions={
											<>
												<Button type="button" class="btn-quiet" aria-label={`Change ${p.name}`} icon={Icon.pencil} onClick={() => setEditing({ form: formOf(p), n: Date.now(), isNew: false })}>
													Change
												</Button>
												<ConfirmButton class="btn-quiet" label={`Remove ${p.name}`} confirm="Remove?" onConfirm={() => void remove(p.id)} icon={Icon.trash}>
													Remove
												</ConfirmButton>
											</>
										}
									/>
								))}
							</SettingsRows>
						)}
					</SettingsCard>
					<SettingsCard mark={<Icon.cpu size={18} />} title="Built in" summary={`${theirs.length} providers dine has a credential kind for`} remember={{ page: "providers", group: "builtin" }}>
						<SettingsRows label="Built-in providers">
							{theirs.map((p) => (
								<ProviderRow key={p.id} p={p} />
							))}
						</SettingsRows>
					</SettingsCard>
				</>
			)}
		</section>
	);
}

function ProviderRow({ p, actions }: { p: ProviderInfo; actions?: ComponentChildren }) {
	return (
		<SettingsRow
			mark={
				<span class="provider-mark">
					<ProviderMark provider={p.id} size={18} />
				</span>
			}
			title={p.name}
			badges={p.unavailable ? <span class="badge cred-bad">Unavailable here</span> : undefined}
			actions={actions}
			details={
				<dl class="srow-dl">
					{p.unavailable && <Detail name="Problem">{p.unavailable}</Detail>}
					<Detail name="Models">
						<code class="mono">{p.id}/…</code>, {p.models.length}
					</Detail>
					<Detail name="Base URL">{p.base_url}</Detail>
					<Detail name="Key">{p.env ? <code class="mono">${p.env}</code> : "None"}</Detail>
					<Detail name="Runs in">{p.harnesses.join(", ")}</Detail>
				</dl>
			}
		>
			<span class="row-sub">{providerLine(p)}</span>
		</SettingsRow>
	);
}

function ProviderEditor({ dine, machine, initial, isNew, creds, builtin, onSaved, onCancel }: { dine: Dine; machine: MachineInfo; initial: ProviderForm; isNew: boolean; creds: CredInfo[]; builtin: string[]; onSaved: () => unknown; onCancel: () => void }) {
	const [f, setF] = useState(initial);
	const [busy, setBusy] = useState<"save" | "fetch" | null>(null);
	const [error, setError] = useState<string | null>(null);
	const set = (p: Partial<ProviderForm>) => setF((x) => ({ ...x, ...p }));
	const keys = keyChoices(creds, f.baseUrl);
	const plain = { autoCapitalize: "off", autoCorrect: "off", spellcheck: false } as const;
	const fetchModels = async () => {
		setBusy("fetch");
		setError(null);
		try {
			const r = await dine.request(machine, { op: "provider_models", base_url: f.baseUrl.trim(), ...(f.env ? { env: f.env } : {}) });
			if (r.result !== "provider_models") return setError(message(r));
			const ids = [...new Set([...modelIds(f.models), ...r.models.map((m) => m.id)])];
			set({ models: ids.join("\n") });
		} finally {
			setBusy(null);
		}
	};
	const save = async () => {
		const d = draftOf(f, builtin);
		if ("error" in d) return setError(d.error);
		setBusy("save");
		setError(null);
		try {
			const r = await dine.request(machine, { op: "provider_save", provider: d });
			if (r.result !== "machine_settings") return setError(message(r));
			toast(`Saved ${d.id}`);
			await onSaved();
		} finally {
			setBusy(null);
		}
	};
	return (
		<div class="panel">
			<h3 class="panel-title">
				{isNew ? <Icon.plus size={16} /> : <Icon.pencil size={16} />}
				{isNew ? "Add a provider" : `Change ${initial.id}`}
			</h3>
			{error && (
				<p class="error-text section-error" role="alert">
					{error}
				</p>
			)}
			<div class="field-pair">
				<div class="field">
					<label for="prov-id">
						<Icon.tag size={14} />
						Id
					</label>
					<input id="prov-id" class="input mono" value={f.id} disabled={!isNew} onInput={(e) => set({ id: e.currentTarget.value })} placeholder="homelab" {...plain} />
				</div>
				<div class="field">
					<label for="prov-name">
						<Icon.tag size={14} />
						Name
					</label>
					<input id="prov-name" class="input" value={f.name} onInput={(e) => set({ name: e.currentTarget.value })} placeholder="The id" />
				</div>
			</div>
			<div class="field">
				<label for="prov-url">
					<Icon.globe size={14} />
					Base URL
				</label>
				<input id="prov-url" class="input mono" value={f.baseUrl} onInput={(e) => set({ baseUrl: e.currentTarget.value })} placeholder="https://llm.example.com/v1" inputMode="url" {...plain} />
			</div>
			<div class="field-pair">
				<div class="field">
					<span class="label">
						<Icon.plug size={14} />
						Speaks
					</span>
					<Segmented
						label="API"
						value={f.api}
						onChange={(api) => set({ api })}
						options={[
							{ value: "open_ai", label: "OpenAI API" },
							{ value: "anthropic", label: "Anthropic API" },
						]}
					/>
				</div>
				<div class="field">
					<label for="prov-key">
						<Icon.key size={14} />
						Key
					</label>
					<Combobox id="prov-key" label="Key" value={keys.some((k) => k.value === f.env) ? f.env : ""} options={keys} onChange={(env) => set({ env })} />
				</div>
			</div>
			<div class="field">
				<label for="prov-models">
					<Icon.cpu size={14} />
					Models
				</label>
				<textarea id="prov-models" class="textarea mono" rows={4} value={f.models} onInput={(e) => set({ models: e.currentTarget.value })} placeholder="One model id per line" {...plain} />
				<div>
					<Button type="button" class="btn-quiet" icon={Icon.refresh} busy={busy === "fetch"} disabled={!!busy || !f.baseUrl.trim()} onClick={() => void fetchModels()}>
						Fetch from its /models
					</Button>
				</div>
			</div>
			<div class="cred-form-actions">
				<Button class="btn-primary btn-solid" type="button" disabled={!!busy} busy={busy === "save"} onClick={() => void save()} icon={Icon.save}>
					Save
				</Button>
				<Button class="btn-quiet" type="button" onClick={onCancel} icon={Icon.close}>
					Cancel
				</Button>
			</div>
			<p class="hint">
				Its models run in Pi. A key is offered only from the credentials whose hosts include the base URL's, so no other service's key is ever sent to it. A server on your network works from the machines that reach it; the others list it as unavailable, with why.
			</p>
		</div>
	);
}
