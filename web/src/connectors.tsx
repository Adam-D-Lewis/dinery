// Settings > Connectors: each data provider a machine can connect (Google
// first), the owner's OAuth clients for it, the accounts connected there, and
// Connect, which sends the browser to the provider. The machine makes the
// state and PKCE verifier and exchanges the code itself, so no token ever
// reaches this page. /connectors/callback is where the provider sends the
// browser back.

import { awsFlow, awsPolicies, cloudAccount, masked, rolesAnywhereLine } from "./cloud-view.ts";
import { saveFile } from "./save-file";
import type { ComponentChildren } from "preact";
import { useEffect, useState } from "preact/hooks";
import { useAct } from "./use-act";
import type { Dine } from "./dine";
import { ConfirmButton } from "./confirm";
import { ButtonGroup, MenuButton, SettingsCard, SettingsRow, SettingsRows, Status, ToggleRow } from "./settings-row";
import { goTo } from "./link";
import { providerKind } from "./logos/kinds";
import { ServiceLogo } from "./logos/logo";
import { inPlainWords } from "./machine-error";
import type { ConnectorClient, ConnectorPreset, ConnectorProvider, CredInfo, GithubAppInfo, MachineInfo, ProviderStatus, TokenProvider } from "./types";
import { Button, ButtonLink, Command, CredFace, Icon, toast } from "./ui";
import { useMe } from "./use-me";
import { copyText, domFallback } from "./copy";
import { beyondDefault, capBadge, chatgptBegin, codeBlockReason, codeLeft, deviceBlockReason, deviceFlow, flowState, modelServices, needsClient, pollOutcome, tokenBlockReason, blockReason, callbackUri, clientChoice, clientUse, initialPick, pickedLabel, presetOn, rememberFlow, rememberInstall, renewalLine, takeCallback, takeFlow, takeInstall, takeInstalled, togglePreset, toggleScope, writesIn, type DeviceFlow } from "./connectors-view";
import "./connectors.css";
import { CredEditProvider, useCredEdit } from "./cred-edit";
import { allTags } from "./cred-tags";
import { TagBadges } from "./tag-badges";
import { credLabel } from "./cred-identity";
import { expiry, zoneLine } from "./cloudflare-view";
import { ExpiryBadge } from "./expiry-badge";
import { TokenDialog } from "./token-dialog";
import { CallsConnector } from "./calls-connector";
import { VoiceConnector } from "./voice-connector";
import { AzureSection, finishAzureElsewhere } from "./azure-connect";
import { GcpSection } from "./gcp-connect";
import { clientSteps, splitConnections } from "./client-steps";

/** A connector provider's mark: its own logo, else a plug. */
function ProviderMark({ p, size = 18 }: { p: { id: string; icon: string }; size?: number }) {
	return <ServiceLogo kind={providerKind(p)} size={size} />;
}

const redirect = () => callbackUri(location.origin);

/** Sends the browser to the provider; the machine `machine` keeps the flow. */
async function connect(dine: Dine, machine: MachineInfo, req: { provider: string; scopes: string[]; client?: string; reconnect?: string; account?: string }) {
	const r = await dine.request(machine, { op: "connect_begin", ...req, redirect_uri: redirect() });
	if (r.result === "error") throw new Error(r.message);
	if (r.result !== "connect_start") throw new Error("unexpected reply");
	rememberFlow(sessionStorage, r.url, machine.id);
	location.assign(r.url);
}

export function Connectors({ dine, machine }: { dine: Dine; machine: MachineInfo }) {
	const [providers, setProviders] = useState<ProviderStatus[] | null>(null);
	const [tokenProviders, setTokenProviders] = useState<TokenProvider[]>([]);
	const [githubApp, setGithubApp] = useState<GithubAppInfo | null>(null);
	const [creds, setCreds] = useState<CredInfo[]>([]);
	const [error, setError] = useState<string | null>(null);
	const me = useMe(dine, machine);
	// A device names no one and may do what an owner may.
	const owner = me ? me.role === "owner" || me.email === null : false;
	const load = async () => {
		try {
			const [p, c] = await Promise.all([dine.request(machine, { op: "connector_list" }), dine.request(machine, { op: "cred_list" })]);
			if (p.result === "error") throw new Error(p.message.includes("unknown variant") ? `${machine.name} runs an older dine without connectors; update dine there.` : p.message);
			if (p.result === "connectors") {
				setProviders(p.providers);
				setTokenProviders(p.token_providers ?? []);
				setGithubApp(p.github_app ?? null);
			}
			if (c.result === "credentials") setCreds(c.credentials);
			setError(null);
		} catch (e) {
			setError(inPlainWords(e instanceof Error ? e.message : String(e), machine.name));
		}
	};
	useEffect(() => void load(), [machine.id]);
	if (error)
		return (
			<p class="error-text section-error" role="alert">
				{error}
			</p>
		);
	if (!providers) return <span class="skeleton" style="height: 160px" />;
	return (
		<CredEditProvider dine={dine} machine={machine} creds={creds} reload={load}>
		<div class="scard-list">
			<GithubSection dine={dine} machine={machine} app={githubApp} owner={owner} connections={creds.filter((c) => c.connection?.provider === "github")} reload={load} />
			<AwsSection dine={dine} machine={machine} owner={owner} accounts={creds.filter((c) => c.cloud?.provider === "aws" && c.cloud.roles_anywhere)} reload={load} />
			<AzureSection dine={dine} machine={machine} owner={owner} accounts={creds.filter((c) => c.cloud?.provider === "azure" && c.cloud.connect)} reload={load} />
			<GcpSection dine={dine} machine={machine} owner={owner} clients={providers.find((x) => x.provider.id === "google")?.clients ?? []} accounts={creds.filter((c) => c.cloud?.provider === "gcp" && c.cloud.federation)} reload={load} />
			{providers.map((s) =>
				needsClient(s.provider) ? (
					<ProviderSection key={s.provider.id} dine={dine} machine={machine} s={s} owner={owner} connections={creds.filter((c) => c.connection?.provider === s.provider.id)} token={tokenProviders.find((t) => t.id === s.provider.id)} reload={load} />
				) : s.provider.device_code ? (
					<DeviceCodeSection key={s.provider.id} dine={dine} machine={machine} p={s.provider} connections={creds.filter((c) => c.connection?.provider === s.provider.id)} reload={load} />
				) : (
					<SignInSection key={s.provider.id} dine={dine} machine={machine} p={s.provider} connections={creds.filter((c) => c.connection?.provider === s.provider.id)} reload={load} />
				),
			)}
			{tokenProviders.filter((t) => !providers.some((s) => s.provider.id === t.id)).map((p) => (
				<TokenSection key={p.id} dine={dine} machine={machine} p={p} owner={owner} connections={creds.filter((c) => c.connection?.provider === p.id)} reload={load} />
			))}
			<CallsConnector dine={dine} machine={machine} />
			<VoiceConnector dine={dine} machine={machine} />
		</div>
		</CredEditProvider>
	);
}

function ProviderSection({ dine, machine, s, owner, connections: all, token, reload }: { dine: Dine; machine: MachineInfo; s: ProviderStatus; owner: boolean; connections: CredInfo[]; token?: TokenProvider; reload: () => Promise<void> }) {
	const p = s.provider;
	// A provider that also takes API tokens (Cloudflare): signing in first, a token the second way, in one card.
	const { accounts: signedIn, tokens } = token ? splitConnections(all) : { accounts: all, tokens: [] };
	const connections = signedIn;
	const [addingToken, setAddingToken] = useState(false);
	const [picking, setPicking] = useState(false);
	const [busy, act] = useAct(machine);
	const ready = s.clients.some((c) => c.redirect_uri === redirect());
	const mismatch = s.clients.length > 0 && !ready;
	const stale = connections.filter((c) => c.connection?.needs_reconnect).length;
	return (
		<SettingsCard
			mark={<ProviderMark p={p} />}
			title={p.name}
			badges={<TagBadges tags={allTags(connections)} />}
			summary={tokens.length ? `${accounts(connections.length)} · ${tokens.length === 1 ? "1 API token" : `${tokens.length} API tokens`}` : accounts(connections.length)}
			status={!s.clients.length ? <Status tone="needs">Needs OAuth client</Status> : mismatch ? <Status tone="needs">Client at another address</Status> : stale ? <Status tone="bad">{stale === 1 ? "1 needs reconnecting" : `${stale} need reconnecting`}</Status> : connections.length ? <Status tone="ok">Connected</Status> : <Status tone="off">Not connected</Status>}
			remember={{ page: "connectors", group: p.id }}
		>
			{connections.length + tokens.length > 0 ? (
				<SettingsRows tree label={`${p.name} accounts`}>
					{connections.map((c) => (
						<ConnectionRow key={c.id ?? c.name} c={c} busy={busy} canReconnect={ready} onReconnect={() => void act(() => connect(dine, machine, { provider: p.id, scopes: [], reconnect: c.id ?? c.name }))} onDisconnect={() => void act(async () => {
							const r = await dine.request(machine, { op: "cred_remove", name: c.id ?? c.name });
							if (r.result === "error") throw new Error(r.message);
							toast(`Disconnected ${c.connection?.label ?? c.name}`);
							await reload();
						})} />
					))}
					{token &&
						tokens.map((c) => (
							<ConnectionRow key={c.id ?? c.name} c={c} mark={<ProviderMark p={token} />} busy={busy} canReconnect={false} onReconnect={() => {}} disconnectTitle={`Deletes the token here; revoke it in ${p.name} too`} onDisconnect={() => void act(async () => {
								const r = await dine.request(machine, { op: "cred_remove", name: c.id ?? c.name });
								if (r.result === "error") throw new Error(r.message);
								toast(`Disconnected ${c.connection?.label ?? c.name}. Revoke the token in ${p.name} too.`);
								await reload();
							})} />
						))}
				</SettingsRows>
			) : (
				<div class="scard-pad">
					<p class="hint">No {p.name} account connected. A connection is a credential of the fleet: workflows and agents get it only when you grant it.</p>
				</div>
			)}
			<div class="scard-pad">
				{picking ? (
					<ScopePicker p={p} clients={s.clients.filter((c) => c.redirect_uri === redirect())} busy={busy} onCancel={() => setPicking(false)} onConnect={(scopes, client, account) => void act(() => connect(dine, machine, { provider: p.id, scopes, ...(client ? { client } : {}), ...(account ? { account } : {}) }))} />
				) : (
					<ButtonGroup>
						<Button class="btn-quiet" icon={Icon.plus} why={ready ? undefined : mismatch ? "The OAuth clients' redirect URI is another address" : `Needs the owner's ${p.name} OAuth client first`} onClick={() => setPicking(true)}>
							{connections.length ? `Add another ${p.name} account` : `Connect ${p.name}`}
						</Button>
						{token && (
							<Button class="btn-quiet" icon={Icon.key} onClick={() => setAddingToken(true)}>
								Use an API token instead
							</Button>
						)}
					</ButtonGroup>
				)}
				{token && addingToken && (token.permissions?.length ? <TokenDialog dine={dine} machine={machine} p={token} onClose={() => setAddingToken(false)} onDone={async () => { setAddingToken(false); await reload(); }} /> : <TokenForm dine={dine} machine={machine} p={token} owner={owner} onCancel={() => setAddingToken(false)} onDone={async () => { setAddingToken(false); await reload(); }} />)}
			</div>
			<SettingsCard
				nested
				mark={
					<span class="cred-icon">
						<Icon.lock size={18} />
					</span>
				}
				title="OAuth clients"
				summary={s.clients.length ? <span class="scard-clip">{s.clients.map((c) => c.label).join(", ")}</span> : `Needed before a ${p.name} account can connect`}
				status={!s.clients.length ? <Status tone="needs">Not set</Status> : mismatch ? <Status tone="needs">Another address</Status> : <Status tone="ok">{s.clients.length === 1 ? "Set" : `${s.clients.length} set`}</Status>}
				defaultOpen={!ready}
			>
				<ClientsPanel dine={dine} machine={machine} s={s} owner={owner} reload={reload} />
			</SettingsCard>
		</SettingsCard>
	);
}

/** A provider dine has its own client for (Google Antigravity): no OAuth client to set. Its sign-in ends on the
 * provider's own page, which shows a code; the person pastes it here and the machine finishes the flow. */
function SignInSection({ dine, machine, p, connections, reload }: { dine: Dine; machine: MachineInfo; p: ConnectorProvider; connections: CredInfo[]; reload: () => Promise<void> }) {
	const [busy, act] = useAct(machine);
	const [flow, setFlow] = useState<{ url: string; state: string } | null>(null);
	const [code, setCode] = useState("");
	const [error, setError] = useState<string | null>(null);
	const [finishing, setFinishing] = useState(false);
	const stale = connections.filter((c) => c.connection?.needs_reconnect).length;
	const why = codeBlockReason(code);
	const begin = (reconnect?: string) => {
		// Opened now, inside the click, so no popup blocker stops it; Google's page loads once the machine answers.
		const tab = window.open("", "_blank");
		if (tab) tab.opener = null;
		void act(async () => {
			try {
				const r = await dine.request(machine, { op: "connect_begin", provider: p.id, scopes: [], redirect_uri: redirect(), ...(reconnect ? { reconnect } : {}) });
				if (r.result === "error") throw new Error(r.message);
				if (r.result !== "connect_start") throw new Error("unexpected reply");
				const state = flowState(r.url);
				if (!state) throw new Error("the sign-in address has no state");
				if (tab) tab.location.href = r.url;
				else window.open(r.url, "_blank", "noopener");
				setCode("");
				setError(null);
				setFlow({ url: r.url, state });
			} catch (e) {
				tab?.close();
				throw e;
			}
		});
	};
	const finish = async () => {
		if (!flow || why) return;
		setFinishing(true);
		setError(null);
		try {
			const r = await dine.request(machine, { op: "connect_finish", state: flow.state, code: code.trim() });
			if (r.result === "error") throw new Error(r.message);
			setCode("");
			if (r.result === "connected") toast(`Connected ${r.credential.connection?.label ?? r.credential.name}`);
			setFlow(null);
			await reload();
		} catch (e) {
			setError(inPlainWords(e instanceof Error ? e.message : String(e), machine.name));
		} finally {
			setFinishing(false);
		}
	};
	return (
		<SettingsCard
			mark={<ProviderMark p={p} />}
			title={p.name}
			badges={<TagBadges tags={allTags(connections)} />}
			summary={accounts(connections.length)}
			status={flow ? <Status tone="needs">Waiting for the code</Status> : stale ? <Status tone="bad">{stale === 1 ? "1 needs reconnecting" : `${stale} need reconnecting`}</Status> : connections.length ? <Status tone="ok">Connected</Status> : <Status tone="off">Not connected</Status>}
			remember={{ page: "connectors", group: p.id }}
		>
			{connections.length > 0 && (
				<SettingsRows tree label={`${p.name} accounts`}>
					{connections.map((c) => (
						<ConnectionRow key={c.id ?? c.name} c={c} mark={<ProviderMark p={p} />} busy={busy} canReconnect models={modelServices(p)} onReconnect={() => begin(c.id ?? c.name)} onDisconnect={() => void act(async () => {
							const r = await dine.request(machine, { op: "cred_remove", name: c.id ?? c.name });
							if (r.result === "error") throw new Error(r.message);
							toast(`Disconnected ${c.connection?.label ?? c.name}`);
							await reload();
						})} />
					))}
				</SettingsRows>
			)}
			<div class="scard-pad">
				{flow ? (
					<form
						class="panel conn-picker"
						onSubmit={(e) => {
							e.preventDefault();
							void finish();
						}}
					>
						<h3 class="panel-title">
							<ProviderMark p={p} size={16} />
							Finish signing in
						</h3>
						<p class="hint">Sign in on Google's page in the new tab. Google then shows a code: copy it and paste it here.</p>
						<div class="field">
							<label for={`code-${p.id}`}>Paste the code Google shows</label>
							<input id={`code-${p.id}`} class="input mono" type="password" autoComplete="off" autoCapitalize="off" spellcheck={false} autoFocus value={code} onInput={(e) => setCode(e.currentTarget.value)} />
							<p class="hint">Paste it only here, never anywhere else.</p>
						</div>
						{error && (
							<p class="error-text" role="alert">
								{error}
							</p>
						)}
						<div class="panel-actions">
							<span class="conn-paste-go">
								<Button type="submit" class="btn-primary" icon={Icon.check} busy={finishing} why={why ?? undefined}>
									Connect
								</Button>
								<ButtonLink class="btn-quiet" href={flow.url} icon={Icon.open}>
									Open Google again
								</ButtonLink>
							</span>
							<Button class="btn-quiet" onClick={() => setFlow(null)}>
								Cancel
							</Button>
						</div>
					</form>
				) : (
					<>
						<p class="hint">Signs Antigravity in with your Google account. The machine keeps the sign-in and refreshes it; a sandbox gets only a placeholder.</p>
						<p class="hint conn-caution">
							<Icon.alert size={14} />
							<span>Uses Antigravity's own Google sign-in. Google may limit accounts used this way: a secondary account is safer.</span>
						</p>
						<ButtonGroup>
							<Button class={connections.length ? "btn-quiet" : "btn-primary"} icon={connections.length ? Icon.plus : Icon.plug} busy={busy} onClick={() => begin()}>
								{connections.length ? "Add another Google account" : `Connect ${p.name}`}
							</Button>
						</ButtonGroup>
					</>
				)}
			</div>
		</SettingsCard>
	);
}

/** A provider that signs in with a device code (ChatGPT, for Codex): no OAuth client, nothing to paste back. The person
 * picks what agents may use, the machine asks OpenAI for a code, the person enters it on OpenAI's page, and this card asks
 * the machine every few seconds until it is approved, refused or 15 minutes old. The code lives only in this card's state. */
function DeviceCodeSection({ dine, machine, p, connections, reload }: { dine: Dine; machine: MachineInfo; p: ConnectorProvider; connections: CredInfo[]; reload: () => Promise<void> }) {
	const [busy, act] = useAct(machine);
	const [picking, setPicking] = useState(false);
	const [preset, setPreset] = useState(p.default_preset);
	const [sure, setSure] = useState(false);
	// The sign-in under way and the access it asks for, kept to ask for the same again once a code expires.
	const [flow, setFlow] = useState<(DeviceFlow & { scopes: string[] }) | null>(null);
	const [stopped, setStopped] = useState<{ why: string; expired: boolean; scopes: string[] } | null>(null);
	const [now, setNow] = useState(() => Date.now() / 1000);
	const stale = connections.filter((c) => c.connection?.needs_reconnect).length;
	const scopesOf = (id: string) => p.presets.find((x) => x.id === id)?.scopes ?? [];
	const why = deviceBlockReason(p, preset, sure);
	const more = beyondDefault(p, preset);
	// Until the code is approved, refused or expired: asked every `interval` seconds, one ask at a time. Cancel, or leaving the page, stops it.
	useEffect(() => {
		if (!flow) return;
		let gone = false;
		let timer: ReturnType<typeof setTimeout> | undefined;
		const finish = () => {
			gone = true;
			clearTimeout(timer);
			clearTimeout(end);
			setFlow(null);
		};
		const stop = (s: { why: string; expired: boolean }) => {
			finish();
			setStopped({ ...s, scopes: flow.scopes });
		};
		const ask = async () => {
			const r = await dine.request(machine, { op: "chatgpt_connect_poll", state: flow.state }).catch(() => null);
			if (gone) return;
			const t = Date.now() / 1000;
			setNow(t);
			const o = pollOutcome(r, flow, t);
			if (o.next === "wait") {
				timer = setTimeout(() => void ask(), flow.interval * 1000);
				return;
			}
			if (o.next === "stop") return stop({ why: o.expired ? o.why : inPlainWords(o.why, machine.name), expired: o.expired });
			finish();
			toast(`Connected ${o.credential.connection?.label ?? o.credential.name}`);
			await reload();
		};
		// The code stops working after 15 minutes, also when the machine stops answering.
		const end = setTimeout(() => !gone && stop({ why: "The code expired before it was approved.", expired: true }), Math.max(0, flow.until - Date.now() / 1000) * 1000);
		timer = setTimeout(() => void ask(), flow.interval * 1000);
		return () => {
			gone = true;
			clearTimeout(timer);
			clearTimeout(end);
		};
	}, [flow?.state]);
	const begin = (scopes: string[]) =>
		void act(async () => {
			const f = deviceFlow(await dine.request(machine, chatgptBegin(scopes)), Date.now() / 1000);
			setPicking(false);
			setSure(false);
			setStopped(null);
			setNow(Date.now() / 1000);
			setFlow({ ...f, scopes });
		});
	const start = () => {
		setStopped(null);
		// One way to connect: straight to the code. Several: the person picks, starting on the default.
		if (p.presets.length > 1) {
			setPreset(p.default_preset);
			setSure(false);
			setPicking(true);
		} else begin(scopesOf(p.default_preset));
	};
	const open = () => {
		if (!flow) return;
		// Opened blank inside the click, so no popup blocker stops it and OpenAI's page cannot reach back into this one.
		const tab = window.open("", "_blank");
		if (tab) {
			tab.opener = null;
			tab.location.href = flow.url;
		}
		void copyText(flow.code, { clipboard: navigator.clipboard, fallback: domFallback }).then((ok) =>
			!tab ? toast("The browser blocked the new tab: open OpenAI's page from the link here", "bad") : ok ? toast("Copied the code: enter it on OpenAI's page") : toast("Could not copy: type the code on OpenAI's page", "bad"),
		);
	};
	return (
		<SettingsCard
			mark={<ProviderMark p={p} />}
			title={p.name}
			badges={<TagBadges tags={allTags(connections)} />}
			summary={accounts(connections.length)}
			status={flow ? <Status tone="needs">Waiting for approval</Status> : stale ? <Status tone="bad">{stale === 1 ? "1 needs reconnecting" : `${stale} need reconnecting`}</Status> : connections.length ? <Status tone="ok">Connected</Status> : <Status tone="off">Not connected</Status>}
			remember={{ page: "connectors", group: p.id }}
		>
			{connections.length > 0 && (
				<SettingsRows tree label={`${p.name} accounts`}>
					{connections.map((c) => (
						<ConnectionRow key={c.id ?? c.name} c={c} mark={<ProviderMark p={p} />} busy={busy} canReconnect models={modelServices(p)} onReconnect={() => begin(c.connection?.scopes.length ? c.connection.scopes : scopesOf(p.default_preset))} onDisconnect={() => void act(async () => {
							const r = await dine.request(machine, { op: "cred_remove", name: c.id ?? c.name });
							if (r.result === "error") throw new Error(r.message);
							toast(`Disconnected ${c.connection?.label ?? c.name}`);
							await reload();
						})} />
					))}
				</SettingsRows>
			)}
			<div class="scard-pad">
				{flow ? (
					<div class="panel conn-picker" role="status">
						<h3 class="panel-title">
							<ProviderMark p={p} size={16} />
							Enter the code at OpenAI
						</h3>
						<p class="hint">Open OpenAI's page, sign in to the ChatGPT account agents will use, and enter this code:</p>
						<p class="device-code">
							<span class="az-code mono">
								{flow.code}
							</span>
							<CopyId text={flow.code} label="Copy the code" said="Copied the code" />
						</p>
						<p class="hint">
							OpenAI's page:{" "}
							<a class="link" href={flow.url} target="_blank" rel="noopener noreferrer">
								{flow.url}
							</a>
						</p>
						<div class="panel-actions">
							<Button class="btn-primary" icon={Icon.open} onClick={open}>
								Copy the code and open OpenAI
							</Button>
							<Button class="btn-quiet" onClick={() => setFlow(null)}>
								Cancel
							</Button>
						</div>
						<p class="hint conn-caution conn-waiting">
							<span class="spinner" aria-hidden="true" />
							<span>Waiting for you to approve. The code works for 15 minutes ({codeLeft(flow, now)}); this card turns to Connected by itself.</span>
						</p>
					</div>
				) : stopped ? (
					<div class="panel conn-picker" role="alert">
						<h3 class="panel-title">
							<ProviderMark p={p} size={16} />
							{stopped.expired ? "The code expired" : `${p.name} did not connect`}
						</h3>
						<p class="row-note cred-note is-invalid">
							<Icon.alert size={14} />
							{stopped.why}
						</p>
						<div class="panel-actions">
							<Button class="btn-primary" icon={Icon.refresh} busy={busy} onClick={() => begin(stopped.scopes)}>
								Get a new code
							</Button>
							<Button class="btn-quiet" onClick={() => setStopped(null)}>
								Close
							</Button>
						</div>
					</div>
				) : picking ? (
					<div class="panel conn-picker">
						<h3 class="panel-title">
							<ProviderMark p={p} size={16} />
							What may agents use?
						</h3>
						<ul class="toggles" aria-label="What agents may use">
							{p.presets.map((x) => (
								<li key={x.id}>
									<ToggleRow
										title={
											<>
												{x.label} {x.id === p.default_preset ? <span class="badge cred-ro">Recommended</span> : beyondDefault(p, x.id).length > 0 && <span class="badge cred-bad">Reaches your apps</span>}
											</>
										}
										detail={<>{(x.id === p.default_preset || !beyondDefault(p, x.id).length ? p.scopes.filter((s) => x.scopes.includes(s.id)) : beyondDefault(p, x.id)).map((s) => s.description).join(" ")}</>}
										type="radio"
										name={`device-preset-${p.id}`}
										aria-label={x.label}
										checked={preset === x.id}
										onChange={() => {
											setPreset(x.id);
											setSure(false);
										}}
									/>
								</li>
							))}
						</ul>
						{more.length > 0 && (
							<div class="conn-warn" role="alert">
								<p>
									<Icon.alert size={16} />
									<strong>This reaches every app connected to your ChatGPT account.</strong>
								</p>
								<p class="hint">Every sandbox this connection is granted to can use them as you, not only Codex's models. An agent that reads email or web pages can be talked into using them by what it reads. Choose Codex alone unless agents need the apps.</p>
								<label class="conn-sure">
									<input type="checkbox" checked={sure} onChange={(e) => setSure(e.currentTarget.checked)} />
									<span>I understand every sandbox given this connection can use the apps connected to my ChatGPT account</span>
								</label>
							</div>
						)}
						{!why && <p class="hint">It will be called “{p.name} · the account you sign in with · {pickedLabel(p, new Set(scopesOf(preset)))}”. OpenAI shows a code to enter on its own page; this machine keeps the sign-in, the browser never sees a token.</p>}
						<div class="panel-actions">
							<Button class="btn-primary" icon={Icon.key} busy={busy} why={why ?? undefined} onClick={() => begin(scopesOf(preset))}>
								Get a code
							</Button>
							<Button class="btn-quiet" onClick={() => setPicking(false)}>
								Cancel
							</Button>
						</div>
					</div>
				) : (
					<>
						<p class="hint">Runs Codex on your ChatGPT plan instead of an OpenAI API key. You enter a code on OpenAI's page; the machine keeps the sign-in and refreshes it, and a sandbox gets only a placeholder.</p>
						<p class="hint conn-caution">
							<Icon.alert size={14} />
							<span>The machine signs in as Codex's own app, which OpenAI has not registered for dinery and could object to. OpenAI's terms say an account is for its owner, so grant it only to your own sandboxes. It needs a ChatGPT plan, with device code sign-in allowed for the account.</span>
						</p>
						<ButtonGroup>
							<Button class={connections.length ? "btn-quiet" : "btn-primary"} icon={connections.length ? Icon.plus : Icon.plug} busy={busy} onClick={start}>
								{connections.length ? "Add another ChatGPT account" : `Connect ${p.name}`}
							</Button>
						</ButtonGroup>
					</>
				)}
			</div>
		</SettingsCard>
	);
}

/** "3 accounts connected", in words. */
const accounts = (n: number) => (n === 0 ? "No account connected" : n === 1 ? "1 account connected" : `${n} accounts connected`);

function ConnectionRow({ c, mark, busy, canReconnect, onReconnect, onDisconnect, disconnectTitle = "Revokes access at the provider, then deletes it here", models }: { c: CredInfo; mark?: ComponentChildren; busy: boolean; canReconnect: boolean; onReconnect: () => void; onDisconnect: () => void; disconnectTitle?: string; /** The services that sign an agent in to its model (Antigravity, Codex): their badges say so. */ models?: Set<string> }) {
	const conn = c.connection!;
	const zones = zoneLine(conn.zones);
	// A token about to stop working, or stopped: what to do, under its name.
	const end = conn.needs_reconnect ? null : credLabel(c).note;
	// An account that signs in (OAuth) runs its sign-in again from its editor too.
	const e = useCredEdit(c, conn.account, c.oauth ? { run: onReconnect, why: canReconnect ? undefined : "Needs the OAuth client set from this address" } : undefined);
	return (
		<SettingsRow
			mark={mark ?? <CredFace c={c} />}
			title={e.title}
			pencil={e.pencil}
			editor={e.editor}
			badges={
				<>
					{conn.needs_reconnect && <span class="badge cred-bad">Needs reconnecting</span>}
					<ExpiryBadge expires={conn.expires} />
					{e.tags}
				</>
			}
			actions={
				<>
					<ConfirmButton class="btn-quiet" disabled={busy} label={`Disconnect ${conn.label}`} confirm="Disconnect?" title={disconnectTitle} onConfirm={onDisconnect} icon={Icon.unplugged}>
						Disconnect
					</ConfirmButton>
				</>
			}
		>
			{e.sub && <span class="row-sub">{e.sub}</span>}
			{(conn.accounts?.length || zones) && (
				<span class="row-sub conn-reach">
					{conn.accounts?.length ? (
						<span>
							{conn.accounts.length === 1 ? "Account" : "Accounts"}: {conn.accounts.map((a) => a.name).join(", ")}
						</span>
					) : null}
					{zones && <span title={conn.zones!.map((z) => z.name).join(", ")}>{conn.zones!.length === 1 ? "Zone" : "Zones"}: {zones}</span>}
				</span>
			)}
			<span class="conn-caps">
				{conn.capabilities.map((x) => {
					const b = capBadge(x, !!models?.has(x.service));
					return (
						<span key={x.service} class={`badge${b.tone === "ro" ? " cred-ro" : b.tone === "bad" ? " cred-bad" : ""}`}>
							{b.text}
						</span>
					);
				})}
			</span>
			<span class="row-sub">
				Reaches {c.hosts.join(", ")} · {c.name}
			</span>
			{c.oauth && renewalLine(c.oauth, Date.now() / 1000) && (
				<span class="row-sub conn-renewal">
					<Icon.refresh size={12} />
					{renewalLine(c.oauth, Date.now() / 1000)}
				</span>
			)}
			{end && (
				<span class={`row-note cred-note ${expiry(conn.expires, Date.now() / 1000)?.tone === "expired" ? "is-invalid" : "is-soon"}`}>
					<Icon.alert size={14} />
					{end}
				</span>
			)}
			{conn.needs_reconnect && (
				<span class="conn-reconnect">
					<span class="row-note cred-note is-invalid">
						<Icon.alert size={14} />
						{c.oauth?.error ? `${c.oauth.error}.` : "Its provider no longer accepts it: reconnect it."}
					</span>
					<Button class="btn-primary" icon={Icon.refresh} busy={busy} why={canReconnect ? undefined : "Needs the OAuth client set from this address"} onClick={onReconnect}>
						Reconnect
					</Button>
				</span>
			)}
		</SettingsRow>
	);
}

/** An AWS account Connect AWS made: its name of your own or its account number, its tags, and Edit. */
function AwsAccountRow({ c }: { c: CredInfo }) {
	const e = useCredEdit(c, c.cloud ? cloudAccount(c.cloud) : c.name);
	const where = c.cloud?.provider === "aws" && c.cloud.role_arn ? `Role ${c.cloud.role_arn.split(":role/")[1]} · ${c.name}` : c.name;
	return (
		<SettingsRow mark={<ServiceLogo kind="aws" size={18} />} title={e.title} badges={e.tags} pencil={e.pencil} editor={e.editor}>
			<span class="row-sub">{[e.sub, where].filter(Boolean).join(" · ")}</span>
			{c.cloud && rolesAnywhereLine(c.cloud) && (
				<span class="row-sub conn-renewal">
					<Icon.refresh size={12} />
					{rolesAnywhereLine(c.cloud)}
				</span>
			)}
		</SettingsRow>
	);
}

/** Posts the fleet's GitHub App manifest to GitHub, which makes the app and comes back to the callback with a code. */
function postManifest(action: string, manifest: string) {
	const form = document.createElement("form");
	form.method = "post";
	form.action = action;
	const field = document.createElement("input");
	field.type = "hidden";
	field.name = "manifest";
	field.value = manifest;
	form.append(field);
	document.body.append(form);
	form.submit();
}

/** Connect GitHub: the fleet's GitHub App, made once, installed on accounts; each installation's token is minted by the machine every hour, so nothing ever asks to sign in again. */
async function connectGithub(dine: Dine, machine: MachineInfo, org: string | null) {
	const r = await dine.request(machine, { op: "github_app_begin", redirect_uri: redirect(), ...(org ? { org } : {}) });
	if (r.result === "error") throw new Error(r.message);
	if (r.result === "github_app_form") {
		rememberFlow(sessionStorage, r.action, machine.id);
		return postManifest(r.action, r.manifest);
	}
	if (r.result !== "connect_start") throw new Error("unexpected reply");
	rememberInstall(sessionStorage, machine.id);
	location.assign(r.url);
}

function GithubSection({ dine, machine, app, owner, connections, reload }: { dine: Dine; machine: MachineInfo; app: GithubAppInfo | null; owner: boolean; connections: CredInfo[]; reload: () => Promise<void> }) {
	const [busy, act] = useAct(machine);
	const [where, setWhere] = useState<"personal" | "org">("personal");
	const [org, setOrg] = useState("");
	const [choosing, setChoosing] = useState(false);
	const stale = connections.filter((c) => c.connection?.needs_reconnect).length;
	const orgName = org.trim();
	const why = !owner ? "Only the owner connects GitHub for the fleet" : where === "org" && !/^[A-Za-z0-9][A-Za-z0-9-]{0,38}$/.test(orgName) ? "Type the organization's name" : undefined;
	return (
		<SettingsCard
			mark={<ServiceLogo kind="github" size={18} />}
			title="GitHub"
			badges={<TagBadges tags={allTags(connections)} />}
			summary={app ? accounts(connections.length) : "Connect once: dine renews access itself, forever"}
			status={stale ? <Status tone="bad">{stale === 1 ? "1 needs attention" : `${stale} need attention`}</Status> : connections.length ? <Status tone="ok">Connected</Status> : app ? <Status tone="needs">Not installed</Status> : <Status tone="off">Not connected</Status>}
			remember={{ page: "connectors", group: "github" }}
		>
			{connections.length > 0 ? (
				<SettingsRows tree label="GitHub installations">
					{connections.map((c) => (
						<ConnectionRow key={c.id ?? c.name} c={c} mark={<ServiceLogo kind="github" size={18} />} busy={busy} canReconnect={false} onReconnect={() => {}} disconnectTitle="Deletes the connection here; uninstall the app in GitHub to remove its access there too" onDisconnect={() => void act(async () => {
							const r = await dine.request(machine, { op: "cred_remove", name: c.id ?? c.name });
							if (r.result === "error") throw new Error(r.message);
							toast(`Disconnected ${c.connection?.account ?? c.name}`);
							await reload();
						})} />
					))}
				</SettingsRows>
			) : (
				<div class="scard-pad">
					<p class="hint">
						{app
							? `${app.name} exists; install it on the accounts and repositories agents may use.`
							: "dine makes a private GitHub App for this fleet in one step, then you install it on the repositories agents may use. The machine keeps the app's key and mints a fresh hour-long token from it whenever one is due: nothing expires, nothing asks you to sign in again, and sandboxes only ever see a placeholder."}
					</p>
				</div>
			)}
			<div class="scard-pad">
				{app ? (
					<ButtonGroup>
						<Button class={connections.length ? "btn-quiet" : "btn-primary"} icon={Icon.plus} busy={busy} why={owner ? undefined : "Only the owner installs the fleet's GitHub App"} onClick={() => void act(() => connectGithub(dine, machine, null))}>
							{connections.length ? "Choose repositories" : "Install the app"}
						</Button>
						<ButtonLink class="btn-quiet" href={app.html_url} icon={Icon.open}>
							{app.name} on GitHub
						</ButtonLink>
					</ButtonGroup>
				) : choosing ? (
					<div class="panel conn-picker">
						<h3 class="panel-title">
							<ServiceLogo kind="github" size={16} />
							Who owns the app?
						</h3>
						<ul class="toggles" aria-label="Who owns the app">
							<li>
								<ToggleRow title="My personal account" detail="Only your own repositories: a private app installs only on the account that owns it." type="radio" name="gh-owner" aria-label="My personal account" checked={where === "personal"} onChange={() => setWhere("personal")} />
							</li>
							<li>
								<ToggleRow title="An organization" detail="For the organization's repositories. Made in its settings; you must be one of its owners." type="radio" name="gh-owner" aria-label="An organization" checked={where === "org"} onChange={() => setWhere("org")} />
							</li>
						</ul>
						{where === "org" && (
							<div class="field">
								<label for="gh-org">Organization</label>
								<input id="gh-org" class="input mono" autoCapitalize="off" autoComplete="off" spellcheck={false} value={org} onInput={(e) => setOrg(e.currentTarget.value)} placeholder="example-org" />
							</div>
						)}
						<p class="hint">GitHub shows the app to create: private, no webhook, with access to code, pull requests, issues and workflow files. Create it, then pick the repositories to install it on.</p>
						<div class="panel-actions">
							<Button class="btn-primary" icon={Icon.open} busy={busy} why={why} onClick={() => void act(() => connectGithub(dine, machine, where === "org" ? orgName : null))}>
								Continue to GitHub
							</Button>
							<Button class="btn-quiet" onClick={() => setChoosing(false)}>
								Cancel
							</Button>
						</div>
					</div>
				) : (
					<ButtonGroup>
						<Button class="btn-primary" icon={Icon.plug} why={owner ? undefined : "Only the owner connects GitHub for the fleet"} onClick={() => setChoosing(true)}>
							Connect GitHub
						</Button>
					</ButtonGroup>
				)}
			</div>
		</SettingsCard>
	);
}

/** Connect AWS through IAM Roles Anywhere in one click: AWS opens on a CloudFormation page with everything filled in, the owner signs in, ticks AWS's IAM acknowledgement and creates the stack, and the stack tells dine by itself. No access key exists, and nothing expires for ten years. */
function AwsSection({ dine, machine, owner, accounts: list, reload }: { dine: Dine; machine: MachineInfo; owner: boolean; accounts: CredInfo[]; reload: () => Promise<void> }) {
	const [busy, act] = useAct(machine);
	const [picking, setPicking] = useState(false);
	const [region, setRegion] = useState("us-east-1");
	const [choice, setChoice] = useState<"read" | "power" | "custom">("read");
	const [custom, setCustom] = useState("");
	const [flow, setFlow] = useState<{ id: string; url: string; upload?: { name: string; text: string }; note?: string; failed?: string } | null>(null);
	const policies = awsPolicies(choice, custom);
	const pickWhy = !owner ? "Only the owner connects cloud accounts" : !/^[a-z]{2}(-[a-z]+)+-\d$/.test(region.trim()) ? "Type a region, such as eu-west-1" : !policies.length ? "Paste at least one policy ARN" : undefined;
	// Until the stack reports back: asked every few seconds.
	useEffect(() => {
		if (!flow || flow.failed) return;
		let gone = false;
		const tick = async () => {
			const r = await dine.request(machine, { op: "aws_connect_status", id: flow.id }).catch(() => null);
			if (gone || !r || r.result !== "aws_connect_state") return;
			if (r.state === "connected") {
				toast(`Connected AWS ${r.credential?.cloud ? cloudAccount(r.credential.cloud) : ""}`.trim());
				setFlow(null);
				await reload();
			} else if (r.state === "failed") setFlow((f) => f && { ...f, failed: r.message ?? "AWS did not accept dine's certificate." });
			else setFlow((f) => f && { ...f, note: r.message });
		};
		const t = setInterval(() => void tick(), 3000);
		return () => {
			gone = true;
			clearInterval(t);
		};
	}, [flow?.id, flow?.failed]);
	const begin = () => {
		// Opened now, inside the click, so no popup blocker stops it; AWS's page loads once dine answers.
		const tab = window.open("", "_blank");
		if (tab) tab.opener = null;
		void act(async () => {
			try {
				const r = await dine.request(machine, { op: "aws_connect_begin", region: region.trim(), policies });
				if (r.result === "error") throw new Error(r.message);
				const f = awsFlow(r);
				if (!f) throw new Error("unexpected reply");
				// The template is saved before the Create stack page wants it.
				if (f.upload) saveFile(f.upload.name, f.upload.text, "application/x-yaml");
				if (tab) tab.location.href = f.url;
				else if (!f.upload) location.assign(f.url);
				setFlow(f);
				setPicking(false);
			} catch (e) {
				tab?.close();
				throw e;
			}
		});
	};
	return (
		<SettingsCard
			mark={<ServiceLogo kind="aws" size={18} />}
			title="AWS"
			badges={<TagBadges tags={allTags(list)} />}
			summary={list.length ? accounts(list.length) : "No access key: dine's own certificate, valid ten years"}
			status={flow && !flow.failed ? <Status tone="needs">Waiting for AWS</Status> : list.length ? <Status tone="ok">Connected</Status> : <Status tone="off">Not connected</Status>}
			remember={{ page: "connectors", group: "aws" }}
		>
			{list.length > 0 && (
				<SettingsRows tree label="AWS accounts">
					{list.map((c) => (
						<AwsAccountRow key={c.id ?? c.name} c={c} />
					))}
				</SettingsRows>
			)}
			<div class="scard-pad">
				{flow ? (
					<div class="panel conn-picker" role="status">
						<h3 class="panel-title">
							<ServiceLogo kind="aws" size={16} />
							{flow.failed ? "AWS did not connect" : "Finish in AWS"}
						</h3>
						{flow.failed ? (
							<p class="row-note cred-note is-invalid">
								<Icon.alert size={14} />
								{flow.failed}
							</p>
						) : flow.upload && !flow.note ? (
							<p class="hint">
								dine saved its template, filled in for this connection, as {flow.upload.name}. In AWS: sign in, choose Upload a template file, pick {flow.upload.name}, Next; name the stack (any name), Next, Next; tick \u201cI acknowledge that AWS CloudFormation might create IAM resources\u201d and Submit. This card turns to Connected by itself when the stack is done, in a minute or two.
							</p>
						) : (
							<p class="hint">{flow.note ?? "Sign in, tick \u201cI acknowledge that AWS CloudFormation might create IAM resources\u201d and choose Create stack. This card turns to Connected by itself when the stack is done, in a minute or two."}</p>
						)}
						<div class="panel-actions">
							{flow.failed ? (
								<Button class="btn-primary" icon={Icon.refresh} onClick={() => { setFlow(null); setPicking(true); }}>
									Try again
								</Button>
							) : (
								<>
									{flow.upload && (
										<Button class="btn-quiet" icon={Icon.download} onClick={() => flow.upload && saveFile(flow.upload.name, flow.upload.text, "application/x-yaml")}>
											Save the template again
										</Button>
									)}
									<ButtonLink class="btn-quiet" href={flow.url} icon={Icon.open}>
										Open AWS again
									</ButtonLink>
								</>
							)}
							<Button class="btn-quiet" onClick={() => setFlow(null)}>
								{flow.failed ? "Close" : "Cancel"}
							</Button>
						</div>
					</div>
				) : picking ? (
					<div class="panel conn-picker">
						<h3 class="panel-title">
							<ServiceLogo kind="aws" size={16} />
							What may agents do?
						</h3>
						<ul class="toggles" aria-label="The role's access">
							<li>
								<ToggleRow title={<>Read-only <span class="badge cred-ro">Recommended</span></>} detail="ReadOnlyAccess: see resources and read data, change nothing." type="radio" name="aws-access" aria-label="Read-only" checked={choice === "read"} onChange={() => setChoice("read")} />
							</li>
							<li>
								<ToggleRow title={<>Power user <span class="badge cred-bad">Can change</span></>} detail="PowerUserAccess: everything except IAM and the account itself." type="radio" name="aws-access" aria-label="Power user" checked={choice === "power"} onChange={() => setChoice("power")} />
							</li>
							<li>
								<ToggleRow title="My own policies" detail="Managed policy ARNs you made for agents, one per line." type="radio" name="aws-access" aria-label="My own policies" checked={choice === "custom"} onChange={() => setChoice("custom")} />
							</li>
						</ul>
						{choice === "custom" && (
							<div class="field">
								<label for="aws-policies">Policy ARNs</label>
								<textarea id="aws-policies" class="input mono" rows={3} spellcheck={false} value={custom} onInput={(e) => setCustom(e.currentTarget.value)} placeholder="arn:aws:iam::123456789012:policy/agents" />
							</div>
						)}
						<details class="conn-advanced">
							<summary>Advanced</summary>
							<div class="field">
								<label for="aws-region">Where dine's sign-in lives (agents can use every region)</label>
								<input id="aws-region" class="input mono" autoCapitalize="off" autoComplete="off" spellcheck={false} value={region} onInput={(e) => setRegion(e.currentTarget.value)} />
								<p class="hint">The region of dine's trust anchor and role in AWS. It does not limit agents: they work in any region.</p>
							</div>
						</details>
						<p class="hint">AWS opens with everything filled in: sign in, tick the IAM acknowledgement, create (where this fleet hosts no template, dine first saves it for you to upload there). dine's certificate key stays on this machine; no access key is made.</p>
						<div class="panel-actions">
							<Button class="btn-primary" icon={Icon.open} busy={busy} why={pickWhy} onClick={begin}>
								Continue to AWS
							</Button>
							<Button class="btn-quiet" onClick={() => setPicking(false)}>
								Cancel
							</Button>
						</div>
					</div>
				) : (
					<>
						{!list.length && <p class="hint">One click: AWS opens with dine's stack ready, you sign in and create it, and dine connects by itself. No access key is ever made, and sandboxes only see placeholders.</p>}
						<ButtonGroup>
							<Button class={list.length ? "btn-quiet" : "btn-primary"} icon={list.length ? Icon.plus : Icon.plug} why={owner ? undefined : "Only the owner connects cloud accounts"} onClick={() => setPicking(true)}>
								{list.length ? "Connect another account" : "Connect AWS"}
							</Button>
						</ButtonGroup>
					</>
				)}
			</div>
		</SettingsCard>
	);
}

/** A service connected with an API token: its connections, and a form that keeps a pasted token on the machine. */
function TokenSection({ dine, machine, p, owner, connections, reload }: { dine: Dine; machine: MachineInfo; p: TokenProvider; owner: boolean; connections: CredInfo[]; reload: () => Promise<void> }) {
	const [adding, setAdding] = useState(false);
	const [busy, act] = useAct(machine);
	const stale = connections.filter((c) => c.connection?.needs_reconnect).length;
	const now = Date.now() / 1000;
	const ends = (tone: string) => connections.filter((c) => expiry(c.connection?.expires, now)?.tone === tone).length;
	const expired = ends("expired");
	const soon = ends("soon");
	// A service whose tokens are made with chosen permissions (Cloudflare) explains the token to make, in a dialog.
	const guided = !!p.permissions?.length;
	const done = async () => {
		setAdding(false);
		await reload();
	};
	return (
		<SettingsCard
			mark={<ProviderMark p={p} />}
			title={p.name}
			badges={<TagBadges tags={allTags(connections)} />}
			summary={guided ? (connections.length === 0 ? "No token connected" : connections.length === 1 ? "1 token connected" : `${connections.length} tokens connected`) : accounts(connections.length)}
			status={
				stale ? (
					<Status tone="bad">{stale === 1 ? "1 needs a new token" : `${stale} need a new token`}</Status>
				) : expired ? (
					<Status tone="bad">{expired === 1 ? "1 token expired" : `${expired} tokens expired`}</Status>
				) : soon ? (
					<Status tone="needs">{soon === 1 ? "1 token expires soon" : `${soon} tokens expire soon`}</Status>
				) : connections.length ? (
					<Status tone="ok">Connected</Status>
				) : (
					<Status tone="off">Not connected</Status>
				)
			}
			remember={{ page: "connectors", group: p.id }}
		>
			{connections.length > 0 ? (
				<SettingsRows tree label={`${p.name} connections`}>
					{connections.map((c) => (
						<ConnectionRow key={c.id ?? c.name} c={c} mark={<ProviderMark p={p} />} busy={busy} canReconnect={false} onReconnect={() => {}} disconnectTitle={`Deletes the token here; revoke it in ${p.name} too`} onDisconnect={() => void act(async () => {
							const r = await dine.request(machine, { op: "cred_remove", name: c.id ?? c.name });
							if (r.result === "error") throw new Error(r.message);
							toast(`Disconnected ${c.connection?.label ?? c.name}. Revoke the token in ${p.name} too.`);
							await reload();
						})} />
					))}
				</SettingsRows>
			) : (
				<div class="scard-pad">
					<p class="hint">No {p.name} token yet. A connection is a credential of the fleet: workflows and agents get it only when you grant it.</p>
				</div>
			)}
			<div class="scard-pad">
				{adding && !guided ? (
					<TokenForm dine={dine} machine={machine} p={p} owner={owner} onCancel={() => setAdding(false)} onDone={done} />
				) : (
					<ButtonGroup>
						<Button class="btn-quiet" icon={Icon.plus} onClick={() => setAdding(true)}>
							{guided ? `Add ${p.name} token` : connections.length ? `Add another ${p.name} token` : `Connect ${p.name}`}
						</Button>
					</ButtonGroup>
				)}
				{adding && guided && <TokenDialog dine={dine} machine={machine} p={p} onClose={() => setAdding(false)} onDone={done} />}
			</div>
		</SettingsCard>
	);
}

/** The token goes to the machine once and is never shown again: the field is cleared on save. */
function TokenForm({ dine, machine, p, owner, onCancel, onDone }: { dine: Dine; machine: MachineInfo; p: TokenProvider; owner: boolean; onCancel: () => void; onDone: () => Promise<void> }) {
	const [token, setToken] = useState("");
	const [scope, setScope] = useState(p.default_scope);
	const [sure, setSure] = useState(false);
	const [busy, setBusy] = useState(false);
	const [error, setError] = useState<string | null>(null);
	const why = tokenBlockReason(p, token, scope, sure);
	const picked = p.scopes.find((s) => s.id === scope);
	const save = async () => {
		setBusy(true);
		setError(null);
		try {
			const r = await dine.request(machine, { op: "token_connect", provider: p.id, scope, token: token.trim() });
			if (r.result === "error") throw new Error(r.message);
			setToken("");
			if (r.result === "connected") toast(`Connected ${r.credential.connection?.label ?? r.credential.name}`);
			await onDone();
		} catch (e) {
			setError(inPlainWords(e instanceof Error ? e.message : String(e), machine.name));
		} finally {
			setBusy(false);
		}
	};
	return (
		<form
			class="panel conn-picker"
			onSubmit={(e) => {
				e.preventDefault();
				if (!why) void save();
			}}
		>
			<h3 class="panel-title">
				<ProviderMark p={p} size={16} />
				Connect {p.name}
			</h3>
			<p class="hint">{p.token_help}</p>
			<ul class="toggles" aria-label="What the token allows">
				{p.scopes.map((s) => (
					<li key={s.id}>
						<ToggleRow title={<>{s.label} <span class={`badge ${s.read_only ? "cred-ro" : "cred-bad"}`}>{s.read_only ? "Recommended" : "Can change"}</span></>} detail={<>{s.description}</>} type="radio" name={`token-scope-${p.id}`} aria-label={s.label} checked={scope === s.id} onChange={() => setScope(s.id)} />
					</li>
				))}
			</ul>
			{picked && !picked.read_only && (
				<div class="conn-warn" role="alert">
					<p>
						<Icon.alert size={16} />
						<strong>This lets agents change your {p.name} data, not only read it.</strong>
					</p>
					<label class="conn-sure">
						<input type="checkbox" checked={sure} onChange={(e) => setSure(e.currentTarget.checked)} />
						<span>I understand agents given this connection can change my {p.name} data</span>
					</label>
				</div>
			)}
			<div class="field">
				<label for={`token-${p.id}`}>{p.name} token</label>
				<input id={`token-${p.id}`} class="input mono" type="password" autoComplete="new-password" autoCapitalize="off" spellcheck={false} value={token} onInput={(e) => setToken(e.currentTarget.value)} />
			</div>
			<p class="hint">
				Pick the same access the token has in {p.name}: dine asks {p.name} before keeping it and refuses a mismatch. dine keeps the token; this page does not keep it and sandboxes only ever see a placeholder, sent as the {p.header} header to {p.hosts.join(", ")} only.
				{p.lan && (owner ? ` ${p.name} is on your home network: ${p.hosts.join(", ")} becomes a LAN host of ${machine.name} that only sandboxes granted this connection can reach.` : ` ${p.name} is on the owner's home network: the owner connects it first.`)}
			</p>
			{error && (
				<p class="error-text" role="alert">
					{error}
				</p>
			)}
			<div class="panel-actions">
				<Button type="submit" class="btn-primary" icon={Icon.save} busy={busy} why={why ?? undefined}>
					Save
				</Button>
				<Button class="btn-quiet" onClick={onCancel}>
					Cancel
				</Button>
			</div>
		</form>
	);
}

/** What agents may use: presets first, single scopes behind a fold; anything that can change things needs a tick. */
function ScopePicker({ p, clients, busy, onCancel, onConnect }: { p: ConnectorProvider; clients: ConnectorClient[]; busy: boolean; onCancel: () => void; onConnect: (scopes: string[], client: string | null, account: string | null) => void }) {
	const [account, setAccount] = useState("");
	const choice = clientChoice(clients, account);
	// The person's own pick wins; until then, the client the account's domain points to, if exactly one.
	const [picked, setPicked] = useState<string | null>(null);
	const client = picked ?? choice.client;
	const chosen = clients.find((c) => c.id === client);
	const [pick, setPick] = useState(() => initialPick(p));
	const [sure, setSure] = useState(false);
	const writes = writesIn(p, pick);
	const why = choice.ask && !client ? "Choose an OAuth client" : blockReason(p, pick, sure);
	const presetWrites = (x: ConnectorPreset) => x.scopes.some((id) => !p.scopes.find((s) => s.id === id)?.read_only);
	return (
		<div class="panel conn-picker">
			<h3 class="panel-title">
				<ProviderMark p={p} size={16} />
				What may agents use?
			</h3>
			<div class="field">
				<label for={`conn-account-${p.id}`}>Account (optional)</label>
				<input id={`conn-account-${p.id}`} class="input" type="email" autoComplete="email" spellcheck={false} value={account} onInput={(e) => setAccount(e.currentTarget.value)} placeholder="alice@example.com" />
				<p class="hint">{p.name} opens on this account{choice.ask ? ", and the OAuth client that fits it is picked" : ""}.</p>
			</div>
			{choice.ask && (
				<>
					<p class="hint">Which OAuth client? Pick the one your account's organization allows.</p>
					<ul class="toggles" aria-label="OAuth client">
						{choice.options.map((o) => (
							<li key={o.id}>
								<ToggleRow title={o.label} detail={o.detail} type="radio" name={`client-${p.id}`} aria-label={o.label} checked={client === o.id} onChange={() => setPicked(o.id)} />
							</li>
						))}
					</ul>
				</>
			)}
			<ul class="toggles" aria-label="Presets">
				{p.presets.map((x) => (
					<li key={x.id}>
						<ToggleRow title={<>{x.label} <span class={`badge ${presetWrites(x) ? "cred-bad" : "cred-ro"}`}>{presetWrites(x) ? "Can change" : "Read-only"}</span></>} detail={<>{x.scopes.map((id) => p.scopes.find((s) => s.id === id)?.description).join(" ")}</>} aria-label={x.label} checked={presetOn(pick, x)} onChange={() => setPick((k) => togglePreset(p, k, x))} />
					</li>
				))}
			</ul>
			<details class="conn-more">
				<summary>Choose single scopes</summary>
				<ul class="toggles" aria-label="Scopes">
					{p.scopes.map((s) => (
						<li key={s.id}>
							<ToggleRow title={<>{s.service} <code class="mono">{s.id}</code> <span class={`badge ${s.read_only ? "cred-ro" : "cred-bad"}`}>{s.read_only ? "Read-only" : "Can change"}</span></>} detail={<>{s.description}</>} aria-label={`${s.service} ${s.id}`} checked={pick.has(s.id)} onChange={() => setPick((k) => toggleScope(k, s.id))} />
						</li>
					))}
				</ul>
			</details>
			{writes.length > 0 && (
				<div class="conn-warn" role="alert">
					<p>
						<Icon.alert size={16} />
						<strong>This lets agents change your data, not only read it.</strong>
					</p>
					<ul>
						{writes.map((s) => (
							<li key={s.id}>
								{s.service}: {s.description}
							</li>
						))}
					</ul>
					<p class="hint">An agent that reads email or web pages can be talked into using it by what it reads. Prefer read-only access for anything that reads untrusted content.</p>
					<label class="conn-sure">
						<input type="checkbox" checked={sure} onChange={(e) => setSure(e.currentTarget.checked)} />
						<span>I understand agents given this connection can change my {p.name} data</span>
					</label>
				</div>
			)}
			{!why && <p class="hint">It will be called “{p.name} · the account you choose · {pickedLabel(p, pick)}”. {p.name} asks which account to use, so you can connect another one; connecting the same account with the same access again updates that connection. You sign in on {p.name}'s own page; this machine keeps the account, the browser never sees a token.</p>}
			<div class="panel-actions">
				<Button class="btn-primary" icon={Icon.open} busy={busy} why={why ?? undefined} onClick={() => onConnect(p.scopes.filter((s) => pick.has(s.id)).map((s) => s.id), client, account.trim() || null)}>
					{choice.ask && chosen ? `Continue with ${chosen.label}` : `Continue to ${p.name}`}
				</Button>
				<Button class="btn-quiet" onClick={onCancel}>
					Cancel
				</Button>
			</div>
		</div>
	);
}

/** The owner's OAuth clients for a provider: one row each, and a form to add another. Their secrets are never read back. */
function ClientsPanel({ dine, machine, s, owner, reload }: { dine: Dine; machine: MachineInfo; s: ProviderStatus; owner: boolean; reload: () => Promise<void> }) {
	const p = s.provider;
	const [adding, setAdding] = useState(s.clients.length === 0);
	const [busy, act] = useAct(machine);
	const done = async () => {
		setAdding(false);
		await reload();
	};
	const form = (c?: ConnectorClient, close?: () => void) => (
		<ClientForm
			dine={dine}
			machine={machine}
			p={p}
			c={c}
			first={s.clients.length === 0}
			onDone={async () => {
				close?.();
				await done();
			}}
			onCancel={close ?? (s.clients.length ? () => setAdding(false) : undefined)}
		/>
	);
	return (
		<>
			{s.clients.length > 0 && (
				<SettingsRows label={`${p.name} OAuth clients`}>
					{s.clients.map((c, i) => (
						<ClientRow
							key={c.id}
							c={c}
							isDefault={i === 0 && s.clients.length > 1}
							owner={owner}
							busy={busy}
							change={(close) => form(c, close)}
							onRename={(label) =>
								act(async () => {
									const r = await dine.request(machine, { op: "connector_client_rename", provider: p.id, client: c.id, label });
									if (r.result === "error") throw new Error(r.message);
									toast(`Renamed to ${label}`);
									await reload();
								})
							}
							onRemove={() =>
								void act(async () => {
									const r = await dine.request(machine, { op: "connector_client_remove", provider: p.id, client: c.id });
									if (r.result === "error") throw new Error(r.message);
									toast(`Removed the ${c.label} OAuth client`);
									await reload();
								})
							}
						/>
					))}
				</SettingsRows>
			)}
			<div class="scard-pad">
				{owner && !adding ? (
					<ButtonGroup>
						<Button class="btn-quiet" icon={Icon.plus} onClick={() => setAdding(true)}>
							Add another OAuth client
						</Button>
					</ButtonGroup>
				) : (
					<div class="conn-client">
						{!s.clients.length && <p class="hint">The fleet connects with the owner's own {p.name} OAuth client. Make one once, then paste its ID and secret here. Add more for accounts that cannot share one, such as a Workspace that allows only its own internal app.</p>}
						{owner ? form() : <p class="hint">Only the owner sets OAuth clients.</p>}
					</div>
				)}
			</div>
		</>
	);
}

/** One OAuth client: its label, its client ID with a copy button, the accounts it connects, and for the owner Edit (Rename, or `change`: a new client ID or secret) and Remove. */
function ClientRow({ c, isDefault, owner, busy, change, onRename, onRemove }: { c: ConnectorClient; isDefault: boolean; owner: boolean; busy: boolean; change: (close: () => void) => ComponentChildren; onRename: (label: string) => Promise<void>; onRemove: () => void }) {
	const [renaming, setRenaming] = useState(false);
	const [changing, setChanging] = useState(false);
	const save = async (v: string) => {
		const label = v.trim();
		setRenaming(false);
		if (label && label !== c.label) await onRename(label);
	};
	const uri = redirect();
	return (
		<SettingsRow
			mark={
				<span class="cred-icon">
					<Icon.lock size={18} />
				</span>
			}
			title={c.label}
			badges={isDefault && <span class="badge conn-default">Default</span>}
			actions={
				owner && (
					<>
						<MenuButton
							label="Edit"
							icon={Icon.pencil}
							items={[
								{ key: "rename", label: "Rename", detail: "A label of your own, such as Work", onSelect: () => setRenaming(true) },
								{ key: "change", label: "Change ID or secret", detail: "After rotating the secret or moving the app", onSelect: () => setChanging(!changing) },
							]}
						/>
						<ConfirmButton class="btn-quiet" disabled={busy || c.accounts.length > 0} title={c.accounts.length ? `${clientUse(c)}: disconnect those first` : undefined} label={`Remove the ${c.label} OAuth client`} confirm="Remove?" icon={Icon.trash} onConfirm={onRemove}>
							Remove
						</ConfirmButton>
					</>
				)
			}
		>
			{renaming && (
				<input
					class="input rename-field"
					aria-label={`Label for the ${c.label} OAuth client`}
					defaultValue={c.label}
					maxLength={40}
					autoFocus
					onKeyDown={(e) => {
						if (e.key === "Enter") void save(e.currentTarget.value);
						if (e.key === "Escape") setRenaming(false);
					}}
					onBlur={(e) => void save(e.currentTarget.value)}
				/>
			)}
			<span class="row-sub conn-client-id">
				<code class="mono scard-clip">{masked(c.client_id)}</code>
				<CopyId text={c.client_id} label={`Copy the ${c.label} client ID`} />
			</span>
			<span class="row-sub">{clientUse(c)}</span>
			{c.redirect_uri !== uri && (
				<span class="row-note cred-note is-invalid">
					<Icon.alert size={14} /> Its redirect URI is <code class="mono">{c.redirect_uri}</code>. Add <code class="mono">{uri}</code> at the provider, then change the client here.
				</span>
			)}
			{changing && change(() => setChanging(false))}
		</SettingsRow>
	);
}

/** A small copy button for a value shown beside it. */
export function CopyId({ text, label, said = "Copied the client ID" }: { text: string; label: string; said?: string }) {
	const [copied, setCopied] = useState(false);
	return (
		<button
			type="button"
			class="icon-btn copy"
			aria-label={copied ? "Copied" : label}
			title={label}
			onClick={() =>
				void copyText(text, { clipboard: navigator.clipboard, fallback: domFallback }).then((ok) => {
					if (!ok) return toast("Could not copy", "bad");
					setCopied(true);
					toast(said);
					setTimeout(() => setCopied(false), 1500);
				})
			}
		>
			{copied ? <Icon.check size={14} /> : <Icon.copy size={14} />}
		</button>
	);
}

/** Adds an OAuth client (`c` none) or sets client `c` again: how to make one, the redirect URI to register, and the fields. The secret is never read back. */
function ClientForm({ dine, machine, p, c, first, onDone, onCancel }: { dine: Dine; machine: MachineInfo; p: ConnectorProvider; c?: ConnectorClient; first: boolean; onDone: () => Promise<void>; onCancel?: () => void }) {
	const steps = clientSteps(p.id, p.presets.flatMap((x) => x.scopes));
	const [label, setLabel] = useState("");
	const [id, setId] = useState(c?.client_id ?? "");
	const [secret, setSecret] = useState("");
	const [busy, setBusy] = useState(false);
	const [error, setError] = useState<string | null>(null);
	const uri = redirect();
	const key = `${p.id}-${c?.id ?? "new"}`;
	const why = !c && !first && !label.trim() ? "Give it a label, such as Work" : !id.trim() ? "Paste the client ID" : !c && !secret.trim() ? "Paste the client secret" : undefined;
	const save = async () => {
		setBusy(true);
		setError(null);
		try {
			const r = await dine.request(machine, { op: "connector_client_set", provider: p.id, ...(c ? { client: c.id } : label.trim() ? { label: label.trim() } : {}), client_id: id.trim(), ...(secret.trim() ? { client_secret: secret.trim() } : {}), redirect_uri: uri });
			if (r.result === "error") throw new Error(r.message);
			setSecret("");
			toast(c ? `Saved the ${c.label} OAuth client` : `Added the ${label.trim() || "Default"} OAuth client`);
			await onDone();
		} catch (e) {
			setError(inPlainWords(e instanceof Error ? e.message : String(e), machine.name));
		} finally {
			setBusy(false);
		}
	};
	return (
		<form
			class="conn-client-form"
			onSubmit={(e) => {
				e.preventDefault();
				void save();
			}}
		>
			<ol class="conn-steps">
				{steps.before.map((t) => (
					<li key={t}>{t}</li>
				))}
				<li>
					{steps.redirect}
					<Command text={uri} />
				</li>
				{steps.after.map((t) => (
					<li key={t}>{t}</li>
				))}
			</ol>
			<ButtonLink class="btn-quiet" href={p.docs} icon={Icon.file}>
				Step-by-step guide
			</ButtonLink>
			{!c && (
				<div class="field">
					<label for={`client-label-${key}`}>Label</label>
					<input id={`client-label-${key}`} class="input" autoComplete="off" maxLength={40} value={label} onInput={(e) => setLabel(e.currentTarget.value)} placeholder={first ? "Default" : "Work"} />
				</div>
			)}
			<div class="field">
				<label for={`client-id-${key}`}>Client ID</label>
				<input id={`client-id-${key}`} class="input mono" autoCapitalize="off" autoComplete="off" spellcheck={false} value={id} onInput={(e) => setId(e.currentTarget.value)} placeholder={steps.idPlaceholder} />
			</div>
			<div class="field">
				<label for={`client-secret-${key}`}>Client secret</label>
				<input id={`client-secret-${key}`} class="input mono" type="password" autoComplete="off" value={secret} onInput={(e) => setSecret(e.currentTarget.value)} placeholder={c ? "Leave empty to keep the stored one" : ""} />
			</div>
			{error && (
				<p class="error-text" role="alert">
					{error}
				</p>
			)}
			<div class="panel-actions">
				<Button type="submit" class="btn-primary" icon={Icon.save} busy={busy} why={why}>
					Save
				</Button>
				{onCancel && (
					<Button class="btn-quiet" onClick={onCancel}>
						Cancel
					</Button>
				)}
			</div>
		</form>
	);
}

/** /connectors/callback: hands the provider's answer to the machine the flow began on, then goes back to Connectors. */
export function ConnectCallback({ dine }: { dine: Dine }) {
	const [answer] = useState(() => takeCallback());
	const [installed] = useState(() => takeInstalled());
	const [machineId] = useState(() => (installed !== null ? takeInstall(sessionStorage) : answer ? takeFlow(sessionStorage, answer.state) : null));
	const [error, setError] = useState<string | null>(null);
	const [, tick] = useState(0);
	useEffect(() => dine.subscribe(() => tick((n) => n + 1)), []);
	const m = machineId ? dine.states.get(machineId) : undefined;
	const online = m?.link === "online";
	useEffect(() => {
		if (installed !== null) {
			if (!m) return setError("This browser did not start installing the GitHub App. Connect it from Settings > Connectors.");
			if (!online) return;
			void dine.request(m.machine, { op: "github_installed", installation_id: installed }).then((r) => {
				if (r.result === "error") return setError(inPlainWords(r.message, m.machine.name));
				if (r.result === "connected") toast(`Connected ${r.credential.connection?.label ?? r.credential.name}`);
				goTo({ name: "config", section: "connectors", machine: m.machine.id }, { replace: true });
			}, (e) => setError(String(e)));
			return;
		}
		if (!answer) return setError("This address is where a provider sends you back after connecting; it holds no answer now.");
		// `dine connect azure` began it at a machine: the machine that knows the state finishes it.
		if (!machineId && answer.state.startsWith("az_")) return void finishAzureElsewhere(dine, answer).then((why) => why && setError(why));
		if (!machineId) return setError("This browser did not start this connection, or it was finished already. Start again from Settings > Connectors.");
		if (!m) return setError("The machine that started this connection is not in this app's list.");
		if (!online) return;
		void dine
			.request(m.machine, { op: "connect_finish", state: answer.state, ...(answer.code ? { code: answer.code } : {}), ...(answer.error ? { error: answer.error } : {}) })
			.then((r) => {
				if (r.result === "error") return setError(inPlainWords(r.message, m.machine.name));
				if (r.result === "connected") toast(`Connected ${r.credential.connection?.label ?? r.credential.name}`);
				// The GitHub App was made: install it next.
				if (r.result === "connect_start") {
					rememberInstall(sessionStorage, m.machine.id);
					return location.assign(r.url);
				}
				goTo({ name: "config", section: "connectors", machine: m.machine.id }, { replace: true });
			}, (e) => setError(String(e)));
	}, [online]);
	return (
		<main class="content settings-page">
			<div class="page-head">
				<h1 class="head-with-icon">
					<Icon.plug size={24} />
					{error ? "Not connected" : "Connecting…"}
				</h1>
				<p class="sub">{error ?? (online ? `${m!.machine.name} is finishing the connection.` : `Waiting for ${m?.machine.name ?? "the machine"} to answer.`)}</p>
			</div>
			{error && (
				<ButtonLink class="btn-quiet" to={{ name: "config", section: "connectors", ...(m ? { machine: m.machine.id } : {}) }} icon={Icon.back}>
					Back to Connectors
				</ButtonLink>
			)}
		</main>
	);
}
