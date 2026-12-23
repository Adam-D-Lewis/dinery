// Connectors in the demo: Google's real definition, two OAuth clients
// (Personal and Work), three connected accounts (one needing a reconnect), and a
// Connect that comes straight back to /connectors/callback, as the provider
// would. &connectors=none: no client and no connections yet.

import catalogue from "../../crates/dine-proto/src/connectors.json" with { type: "json" };
import { callbackUri } from "./connectors-view.ts";
import { speechProblem, speechDraft } from "./voice-settings-view.ts";
import type { ConnectionInfo, ConnectorClient, ConnectorProvider, CredInfo, GithubLevel, Reached, Request, Response, TokenProvider, VoicePrefs, VoiceSettings } from "./types";

const providers = (catalogue as { providers: ConnectorProvider[] }).providers;
const google = providers.find((p) => p.id === "google")!;
const antigravity = providers.find((p) => p.id === "antigravity")!;
const chatgpt = providers.find((p) => p.id === "chatgpt")!;
// lan is left out of the file where it is false, as dined reads it.
const tokenProviders = (catalogue.token_providers as Omit<TokenProvider, "lan">[]).map((p): TokenProvider => ({ lan: false, ...p }));
// Read when the app loads, before it cleans the address.
const NONE = typeof location !== "undefined" && new URLSearchParams(location.search).get("connectors") === "none";
const none = () => NONE;

const connection = (id: string, scopes: string[], needs_reconnect = false, account = "alice@example.com", named?: string): CredInfo => {
	const defs = google.scopes.filter((s) => scopes.includes(s.id));
	const caps: ConnectionInfo["capabilities"] = [];
	for (const s of defs) {
		const c = caps.find((x) => x.service === s.service);
		c ? (c.read_only &&= s.read_only) : caps.push({ service: s.service, read_only: s.read_only });
	}
	const preset = google.presets.find((p) => p.scopes.length === scopes.length && p.scopes.every((s) => scopes.includes(s)));
	const words = preset?.label ?? caps.map((c) => `${c.service} ${c.read_only ? "read-only" : "read and write"}`).join(", ");
	return {
		name: id,
		id,
		env: google.env,
		hosts: [...new Set(defs.flatMap((s) => s.hosts))].sort(),
		headers: [google.header],
		added: Math.floor(Date.now() / 1000) - 86400,
		oauth: { scopes: defs.map((s) => s.scope), expires: Math.floor(Date.now() / 1000) + (needs_reconnect ? -86400 : 2400), refused: needs_reconnect, ...(needs_reconnect ? { error: "Google refused the refresh token (invalid_grant: Token has been expired or revoked.); reconnect it in Settings > Connectors" } : {}) },
		connection: { provider: "google", account, label: `Google · ${account} · ${named ?? words}`, named, access: words, scopes, capabilities: caps, needs_reconnect },
	};
};

/** A Google account Google Antigravity signs in with: all of its preset, renewed by the machine. */
const antigravityConnection = (account: string): CredInfo => {
	const id = `antigravity-${account.replace(/[^a-z0-9]+/g, "-")}`;
	const preset = antigravity.presets.find((p) => p.id === antigravity.default_preset)!;
	const now = Math.floor(Date.now() / 1000);
	return {
		name: id,
		id,
		env: antigravity.env,
		hosts: [...new Set(antigravity.scopes.flatMap((s) => s.hosts))].sort(),
		headers: [antigravity.header],
		added: now - 2 * 86400,
		oauth: { scopes: antigravity.scopes.map((s) => s.scope), expires: now + 3000, renewed: now - 9 * 60 },
		connection: { provider: antigravity.id, account, label: `${antigravity.name} · ${account} · ${preset.label}`, access: preset.label, scopes: preset.scopes, capabilities: [{ service: "Antigravity", read_only: false }], needs_reconnect: false },
	};
};

/** A ChatGPT account Codex runs on, through OpenAI's token sharing; renewed by the machine. */
const chatgptConnection = (account: string): CredInfo => {
	const preset = chatgpt.presets.find((p) => p.id === chatgpt.default_preset)!;
	const defs = chatgpt.scopes.filter((s) => preset.scopes.includes(s.id));
	const id = `chatgpt-${account.replace(/[^a-z0-9]+/g, "-")}-${preset.id}`;
	const now = Math.floor(Date.now() / 1000);
	return {
		name: id,
		id,
		env: chatgpt.env,
		hosts: [...new Set(defs.flatMap((s) => s.hosts))].sort(),
		headers: [chatgpt.header],
		added: now,
		oauth: { scopes: defs.map((s) => s.scope), expires: now + 3600 },
		connection: { provider: chatgpt.id, account, label: `${chatgpt.name} · ${account} · ${preset.label}`, access: preset.label, scopes: preset.scopes, capabilities: [...new Set(defs.map((s) => s.service))].map((service) => ({ service, read_only: false })), needs_reconnect: false },
	};
};

/** The ChatGPT sign-in waiting for its pasted address. */
let chatgptState: string | null = null;

/** A Cloudflare account signed in through the owner's OAuth client: its read-only preset, renewed by the machine. */
const cloudflareSignIn = (account: string): CredInfo => {
	const cf = providers.find((p) => p.id === "cloudflare")!;
	const preset = cf.presets.find((p) => p.id === cf.default_preset)!;
	const id = `cloudflare-${account.replace(/[^a-z0-9]+/g, "-")}-read`;
	const now = Math.floor(Date.now() / 1000);
	return {
		name: id,
		id,
		env: cf.env,
		hosts: ["api.cloudflare.com"],
		headers: [cf.header],
		added: now - 3 * 86400,
		oauth: { scopes: preset.scopes, expires: now + 3000, renewed: now - 20 * 60 },
		connection: { provider: "cloudflare", account, label: `Cloudflare · ${account} · ${preset.label}`, access: preset.label, scopes: preset.scopes, capabilities: [{ service: "Cloudflare", read_only: true }], needs_reconnect: false },
	};
};

/** A token connection: a token pasted for a service, kept read-only. */
const tokenConnection = (p: TokenProvider, id: string, named: string): CredInfo => {
	const scope = p.scopes.find((s) => s.id === p.default_scope)!;
	return {
		name: id,
		id,
		env: p.env,
		hosts: p.hosts,
		headers: [p.header],
		added: Math.floor(Date.now() / 1000) - 3 * 86400,
		connection: { provider: p.id, account: "API token", label: `${p.name} · ${named} · ${scope.label}`, named, access: scope.label, scopes: [scope.id], capabilities: [{ service: p.name, read_only: scope.read_only }], needs_reconnect: false },
	};
};

/** A Cloudflare token as dined keeps it: named after its label, with the accounts and zones it reaches and its end date. */
const cloudflareConnection = (id: string, named: string, accounts: Reached[], zones: Reached[], expires?: number, tags?: string[]): CredInfo => {
	const p = tokenProviders.find((x) => x.id === "cloudflare")!;
	const scope = p.scopes.find((s) => s.id === p.default_scope)!;
	return {
		name: id,
		id,
		env: p.env,
		hosts: p.hosts,
		headers: [p.header],
		added: Math.floor(Date.now() / 1000) - 2 * 86400,
		tags,
		connection: { provider: p.id, account: named, label: `${p.name} · ${named}`, named, access: scope.label, scopes: [scope.id], capabilities: [{ service: p.name, read_only: scope.read_only }], needs_reconnect: false, accounts, zones, expires },
	};
};

const DEMO_GITHUB: Record<string, GithubLevel> = { contents: "write", pull_requests: "write", issues: "write", actions: "read", checks: "read" };

/** A GitHub App installation as dined keeps it: its token minted every hour from the app's key. */
const githubInstallation = (account: string): CredInfo => {
	const now = Math.floor(Date.now() / 1000);
	return {
		name: `github-${account}-app`,
		id: `github-${account}-app`,
		env: "GH_TOKEN",
		hosts: ["api.github.com", "github.com"],
		added: now - 9 * 86400,
		oauth: { scopes: [], expires: now + 38 * 60, renewed: now - 12 * 60 },
		connection: { provider: "github", account, label: `GitHub · ${account}`, access: "The repositories the app is installed on: code, pull requests, issues. Cannot change workflow files.", scopes: [], capabilities: [], needs_reconnect: false, github: { permissions: DEMO_GITHUB } },
	};
};

/** The part of `account`'s installation dined made for the agents on `repo`. */
const githubPart = (account: string, repo: string): CredInfo => {
	const whole = githubInstallation(account);
	const id = `github-${account}-${repo}-full`;
	return { ...whole, name: id, id, connection: { ...whole.connection!, label: `GitHub · ${account}/${repo} · Full access`, access: `Only ${repo}: code, pull requests, issues. Cannot change workflow files.`, github: { permissions: DEMO_GITHUB, repos: [`${account}/${repo}`], part_of: whole.id, exact: true } } };
};
const demoGithubApp = { slug: "dine-example", name: "dine example", owner: "alice", html_url: "https://github.com/apps/dine-example", install_url: "https://github.com/apps/dine-example/installations/new" };

const demoAccount: Reached = { id: "a1b2c3d4e5f60718293a4b5c6d7e8f90", name: "Example Co" };
const demoZones: Reached[] = ["example.com", "example.org", "example.net", "docs.example.com", "shop.example.com"].map((name, i) => ({ id: `z${i}0f1e2d3c4b5a69788796a5b4c3d2e1f`, name, account: demoAccount.id }));

let clients: ConnectorClient[] = [];
let connections: CredInfo[] | null = null;

function seed() {
	if (connections) return;
	const uri = callbackUri(location.origin);
	clients = none()
		? []
		: [
				{ id: "personal", label: "Personal", client_id: "1234-demo.apps.googleusercontent.com", redirect_uri: uri, accounts: ["alice@example.com"] },
				{ id: "work", label: "Work", client_id: "5678-work-demo.apps.googleusercontent.com", redirect_uri: uri, accounts: ["bob@example.org"] },
			];
	connections = none()
		? []
		: [
				githubInstallation("example-org"),
				{
					name: "aws-123456789012",
					id: "aws-123456789012",
					env: "AWS_ACCESS_KEY_ID",
					hosts: [],
					added: Math.floor(Date.now() / 1000) - 4 * 86400,
					cloud: { provider: "aws", access_key_id: "", role_arn: "arn:aws:iam::123456789012:role/dine-agents", services: [], regions: [], roles_anywhere: { region: "eu-west-1", trust_anchor_arn: "arn:aws:rolesanywhere:eu-west-1:123456789012:trust-anchor/ta", profile_arn: "arn:aws:rolesanywhere:eu-west-1:123456789012:profile/p", expires: Math.floor(Date.now() / 1000) + 10 * 365 * 86400 } },
				},
				githubInstallation("alice"),
				githubPart("example-org", "web"),
				connection("google-alice-example-com-gmail-read", ["gmail.readonly"]),
				connection("google-alice-example-com-drive-read-doc", ["documents", "drive.readonly"], true),
				connection("google-bob-example-org-gmail-read", ["gmail.readonly"], false, "bob@example.org", "Work mail"),
				antigravityConnection("alice@example.com"),
				cloudflareSignIn("alice@example.com"),
				...tokenProviders.filter((p) => p.id !== "cloudflare").map((p) => tokenConnection(p, `${p.id}-laptop-agent`, "laptop agent")),
				cloudflareConnection("cloudflare-deploys", "Deploys", [demoAccount], demoZones, Math.floor(Date.now() / 1000) + 5 * 86400, ["work"]),
				cloudflareConnection("cloudflare-docs-dns", "Docs DNS", [demoAccount], [demoZones[0]], Math.floor(Date.now() / 1000) + 120 * 86400),
			];
}

/** The demo's connections, as credentials. */
export function demoConnections(): CredInfo[] {
	seed();
	return connections!;
}

// Speech starts as dined's defaults (Pocket TTS on the home network, the
// browser hears); Save keeps what an owner sets, refused as dined would.
let voice: VoiceSettings | null = { machine: "", listen: null, speak: { api: "pocket_tts", url: "http://127.0.0.1:8095", model: "", voice: "alba" }, end_of_turn_ms: null };
let prefs: VoicePrefs = { default_voice: null, agents: {} };
const POCKET = ["alba", "marius", "javert", "jean", "anna", "vera", "george", "mary", "jane", "eve"];

/** Half a second of a soft tone, as base64 16-bit 24 kHz samples: a preview. */
function tone(): string {
	const n = 12_000;
	const b = new Uint8Array(n * 2);
	const v = new DataView(b.buffer);
	for (let i = 0; i < n; i++) v.setInt16(i * 2, Math.round(Math.sin(i / 12) * 3000 * Math.min(1, (n - i) / 2000)), true);
	return btoa(String.fromCharCode(...b));
}

export function demoConnectors(req: Request): Response | null {
	seed();
	switch (req.op) {
		case "voice_get":
			return { result: "voice", voice: { settings: voice, editable: true, prefs } };
		case "voice_prefs_set":
			prefs = req.prefs;
			return { result: "ok" };
		case "voice_voices":
			return { result: "voice_voices", voices: POCKET.map((id) => ({ id, name: id[0].toUpperCase() + id.slice(1), note: "English" })) };
		case "voice_preview":
			return { result: "voice_preview", audio: tone() };
		case "voice_set": {
			const why = req.settings && speechProblem(speechDraft({ settings: req.settings, editable: true, prefs: { default_voice: null, agents: {} } }, ""));
			if (why) return { result: "error", message: why };
			voice = req.settings;
			return { result: "ok" };
		}
		case "voice_check":
			if (!voice) return { result: "error", message: "speech is not set up" };
			return { result: "voice_check", check: { speak_first_ms: 180, speak_total_ms: 640, audio_ms: 2300, listen_ms: 290, heard: "Hello from dine." } };
		case "connector_list":
			return { result: "connectors", providers: providers.map((p) => ({ provider: p, clients: p.id === "google" || p.id === "cloudflare" ? clients : [] })), token_providers: tokenProviders, github_app: none() ? null : demoGithubApp };
		case "connector_client_set": {
			const have = clients.find((c) => (req.client ? c.id === req.client : c.client_id === req.client_id));
			if (have) {
				clients = clients.map((c) => (c === have ? { ...c, client_id: req.client_id, redirect_uri: req.redirect_uri } : c));
				return { result: "ok" };
			}
			if (!req.client_secret) return { result: "error", message: "paste the client secret" };
			const label = req.label ?? (clients.length ? null : "Default");
			if (!label) return { result: "error", message: "Google has a client already: give this one a label, e.g. Work" };
			if (clients.some((c) => c.label.toLowerCase() === label.toLowerCase())) return { result: "error", message: `there is a client labelled ${label} already` };
			clients = [...clients, { id: label.toLowerCase().replace(/[^a-z0-9]+/g, "-"), label, client_id: req.client_id, redirect_uri: req.redirect_uri, accounts: [] }];
			return { result: "ok" };
		}
		case "connector_client_rename":
			clients = clients.map((c) => (c.id === req.client ? { ...c, label: req.label } : c));
			return { result: "ok" };
		case "connector_client_remove": {
			const c = clients.find((x) => x.id === req.client) ?? clients[0];
			if (c?.accounts.length) return { result: "error", message: `the Google client ${c.label} still connects ${c.accounts.join(", ")}: disconnect them, or connect them again through another client, first` };
			clients = clients.filter((x) => x !== c);
			return { result: "ok" };
		}
		case "connect_begin": {
			// Antigravity's own client: Google's page shows a code to paste back, so nothing comes to the callback.
			if (req.provider === antigravity.id) return { result: "connect_start", url: `https://accounts.google.com/o/oauth2/auth?client_id=demo.apps.googleusercontent.com&redirect_uri=${encodeURIComponent("https://antigravity.google/oauth-callback")}&response_type=code&state=demo-agy~${req.reconnect ?? ""}` };
			if (!clients.length) return { result: "error", message: "no Google OAuth client is set on this machine; the owner sets it in Settings > Connectors" };
			const old = req.reconnect ? connections!.find((c) => c.id === req.reconnect) : undefined;
			// The page reloads on the way back, so the demo keeps the scopes in its state.
			const state = `demo~${(old ? old.connection!.scopes : req.scopes).join(",")}`;
			return { result: "connect_start", url: `${location.origin}/connectors/callback?state=${state}&code=demo-code&demo=agents` };
		}
		case "connect_finish": {
			if (req.state.startsWith("demo-agy~")) {
				if (/^bad/i.test(req.code ?? "")) return { result: "error", message: "Google refused the code (invalid_grant: Malformed auth code.). Sign in again and paste the new code." };
				const old = connections!.find((x) => x.id === req.state.split("~")[1]);
				const c = antigravityConnection(old?.connection!.account ?? "carol@example.net");
				connections = [...connections!.filter((x) => x.id !== c.id), c];
				return { result: "connected", credential: c };
			}
			// As dined words it (daemon/connectors.rs `refusal`), through the demo's default client.
			if (req.error === "access_denied" && clients.length)
				return { result: "error", message: `Google answered access_denied through the ${clients[0].label} OAuth client (${clients[0].client_id}). Either the sign-in was cancelled on Google's page, or Google blocked the account. The usual causes: the client's Google Cloud project is in Testing and this account is not one of its test users (add it under Audience, or publish the app), or the account's Workspace allows only its own Internal apps (connect it through an OAuth client made in that Workspace).` };
			if (req.error) return { result: "error", message: `Google refused the connection (${req.error}).` };
			// The demo's provider always answers with this account: the same access updates its connection.
			const scopes = req.state.split("~")[1]?.split(",") ?? [];
			const same = connections!.find((x) => x.connection!.account === "carol@example.net" && [...x.connection!.scopes].sort().join() === [...scopes].sort().join());
			const c = connection(same?.name ?? `google-carol-example-net-${scopes.join("-").replace(/\./g, "-")}`.slice(0, 40), scopes, false, "carol@example.net", same?.connection!.named ?? undefined);
			connections = same ? connections!.map((x) => (x === same ? c : x)) : [...connections!, c];
			return { result: "connected", credential: c };
		}
		case "chatgpt_connect_begin":
			chatgptState = `demo-chatgpt-${Date.now()}`;
			return { result: "connect_start", url: `https://auth.openai.com/api/accounts/authorize?client_id=dynamic_agent_client&state=${chatgptState}` };
		case "chatgpt_connect_finish": {
			// As dined reads the pasted address (codex.rs): its state must be the waiting sign-in's.
			const state = new URL(req.callback).searchParams.get("state");
			if (!chatgptState || state !== chatgptState) return { result: "error", message: "this sign-in is not one this machine started, or it is finished; start again" };
			chatgptState = null;
			const c = chatgptConnection("carol@example.net");
			connections = [...connections!.filter((x) => x.id !== c.id), c];
			return { result: "connected", credential: c };
		}
		case "token_connect": {
			// As dined words a refusal (cloudflare.rs): a token pasted as "bad..." is refused.
			if (/^bad/i.test(req.token)) return { result: "error", message: "Cloudflare refused the token: it may be revoked, expired or mistyped" };
			const p = tokenProviders.find((x) => x.id === req.provider);
			if (!p) return { result: "error", message: `no connector named ${req.provider}` };
			const label = req.label ?? (p.id === "cloudflare" ? demoAccount.name : "laptop agent");
			const id = `${p.id}-${label.toLowerCase().replace(/[^a-z0-9]+/g, "-")}`;
			const c = p.id === "cloudflare" ? cloudflareConnection(id, label, [demoAccount], demoZones.slice(0, 2), Math.floor(Date.now() / 1000) + 90 * 86400, req.tags) : { ...tokenConnection(p, id, label), tags: req.tags };
			connections = [...connections!.filter((x) => x.id !== id), c];
			return { result: "connected", credential: c };
		}
		case "aws_connect_begin":
			return { result: "aws_connect_start", id: "demo-aws", url: `https://${req.region}.console.aws.amazon.com/cloudformation/home?region=${req.region}#/stacks/quickcreate?stackName=dine-demo` };
		case "aws_connect_status":
			return { result: "aws_connect_state", state: "waiting" };
		case "connection_rename": {
			const c = connections!.find((x) => x.id === req.credential);
			if (!c) return { result: "error", message: `no connection named ${req.credential}` };
			const signIn = [antigravity, chatgpt].find((p) => p.id === c.connection!.provider);
			if (signIn) {
				const named = req.label ?? null;
				connections = connections!.map((x) => (x === c ? { ...c, connection: { ...c.connection!, named, label: `${signIn.name} · ${c.connection!.account} · ${named ?? c.connection!.access}` } } : x));
				return { result: "ok" };
			}
			const p = tokenProviders.find((x) => x.id === c.connection!.provider);
			if (p) {
				const named = req.label ?? null;
				connections = connections!.map((x) => (x === c ? { ...c, connection: { ...c.connection!, named, label: named ? `${p.name} · ${c.connection!.account} · ${named}` : `${p.name} · ${c.connection!.account}` } } : x));
				return { result: "ok" };
			}
			connections = connections!.map((x) => (x === c ? connection(c.name, c.connection!.scopes, c.connection!.needs_reconnect, c.connection!.account, req.label) : x));
			return { result: "ok" };
		}
		case "cred_remove":
			if (!connections!.some((c) => c.id === req.name)) return null;
			connections = connections!.filter((c) => c.id !== req.name);
			return { result: "ok" };
	}
	return null;
}
