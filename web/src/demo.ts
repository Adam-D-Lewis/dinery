// A stand-in for Dine with made-up machines and agents, for designing and
// screenshotting every screen without machines or sandboxes. Opened with
// ?demo=<scenario>. Nothing here touches the network.

import { DEMO_PROVIDERS } from "./demo-models.ts";

/** The demo's providers, as Settings > Providers changes them. */
let demoProviders = [...DEMO_PROVIDERS];
import { demoSsh, demoSshKeys } from "./demo-ssh.ts";
import { DEMO_FACE } from "./demo-avatar.ts";
import { showDemoOwners } from "./demo-orgs.ts";
import { demoConnections, demoConnectors } from "./demo-connectors.ts";
import { demoVoiceTunnel } from "./demo-voice.ts";
import { demoChromeProfiles } from "./demo-chrome-profiles.ts";
import { demoNotify } from "./demo-notify.ts";
import { demoArtifacts } from "./demo-artifacts.ts";
import { demoApprovals } from "./demo-approvals.ts";
import { demoChat, ORCHESTRATOR } from "./demo-chat.ts";
import { demoGithub } from "./demo-github.ts";
import { demoSchedules } from "./demo-schedules.ts";
import { DEMO_GOOGLE, DEMO_GOOGLE_SEND, DEMO_PI_MODELS, demoAgents, demoDef } from "./demo-agents.ts";
import type { Dine, MachineState, SignInState } from "./dine";
import type { Link, LinkState } from "./link-state.ts";
import type { AgentInfo, AgentMessage, CredInfo, DeviceInfo, HostOs, HostUsage, MachineInfo, MachineSettings, NetPart, NetRecord, NetSummaryRow, PortInfo, PresetInfo, Profile, ProjectChanges, Request, Resize, ResizePlan, Response, SandboxUsage, WorkspaceInfo } from "./types";
import { loadPresets } from "./presets.ts";
import { size } from "./resize-view.ts";
import type { ChromeLink } from "./browser/chrome";
import type { Replies } from "./transport";
import { pendingKey, perform, requestFor, type Op } from "./lifecycle.ts";
import type { Row } from "./model";
import { demoLimit, demoReading, demoVitals } from "./demo-vitals.ts";
import { DemoChat, type DemoModel } from "./demo-llm.ts";
import { browserModel } from "./demo-llm-browser.ts";
import { wrapLine } from "./demo-wrap.ts";

export type Scenario = "agents" | "empty" | "offline" | "broken" | "signin" | "states" | "loading" | "lan" | "lan-offline";

/** The LAN-open address the lan scenarios reach every machine through. */
const GATEWAY = "10.0.0.20:7435";

const policy = { network: { allowlist: false, allow: [], deny: [] }, credentials: ["claude", "github"], mounts: [], cpus: 2, memory_mib: 2048 };

/** What each demo machine runs; the laptop says nothing, as a machine too old to say would. */
const DEMO_OS: Record<string, HostOs> = {
	"m-workstation": { id: "ubuntu", like: ["debian"], name: "Ubuntu 24.04.1 LTS", version: "24.04", arch: "x86_64" },
	"m-studio": { id: "macos", name: "macOS 15.6", version: "15.6", arch: "aarch64" },
	"m-cloud-vm": { id: "debian", name: "Debian GNU/Linux 12 (bookworm)", version: "12", arch: "x86_64" },
	"m-rack": { id: "fedora", name: "Fedora Linux 41 (Server Edition)", version: "41", arch: "x86_64" },
};

function machine(id: string, name: string): MachineInfo {
	return { id, name, relay: "https://relay.example.net" };
}

/** A port as a bare number (a machine too old to say what it serves) or with what it serves. */
type DemoPort = number | PortInfo;

/** Sandboxes on a pull request's branch, so the GitHub section links them. */
const BRANCH: Record<string, string> = { e5f6a7b8: "fix/flaky-checkout" };

function ws(id: string, projects: string[], agents: AgentInfo[], ports: DemoPort[] = [], browser_port: number | null = null): WorkspaceInfo {
	const info = ports.filter((p): p is PortInfo => typeof p !== "number");
	const nums = ports.map((p) => (typeof p === "number" ? p : p.port));
	return { id, name: projects[0], state: "running", detail: null, projects, agents, ports: browser_port ? [...nums, browser_port] : nums, port_info: info.length ? info : undefined, policy, browser_port, resize: true, branches: Object.fromEntries(projects.map((p, i) => [p, BRANCH[id] ?? (i % 3 === 1 ? "feature/checkout-tax" : i % 5 === 4 ? "a1b2c3d" : "main")])), repos: Object.fromEntries(projects.map((p) => [p, `acme/${p}`])) };
}

const page = (port: number, title: string | null): PortInfo => ({ port, title, kind: "http" });
const other = (port: number): PortInfo => ({ port, title: null, kind: "other" });

/** What the web project's sandbox serves: its app, a dev server, a long-titled Storybook and a database. */
const WEB_PORTS: DemoPort[] = [page(3000, "Acme checkout"), page(5173, "Vite + Preact: cart widget"), page(6006, "Storybook: Checkout / Payment form / Saved cards with a declined card retry"), other(5432)];
/** A busy sandbox for the states scenario: many pages, one untitled, and three ports that are not pages. */
const MANY_PORTS: DemoPort[] = [page(3000, "Acme checkout"), page(3001, "Acme admin"), page(4000, "GraphQL playground"), page(5173, "Vite + Preact: cart widget"), page(6006, "Storybook: Checkout / Payment form / Saved cards with a declined card retry"), page(8080, null), other(5432), other(6379), other(9229)];
const BROWSER_PORT = 9222;

const claude = { kind: "claude" } as const;
const codex = { kind: "codex" } as const;
const run = (line: string) => ({ kind: "command", line }) as const;
const preset = (id: string) => ({ kind: "preset", id }) as const;

/** The preset list a current machine sends, in the shape of crates/dine/src/presets.rs, with the version it installs. */
const PRESETS: (PresetInfo & { version: string })[] = (
	[
		["claude", "Claude Code", "Anthropic", "baked", null, "claude", "2.1.324", true],
		["codex", "Codex", "OpenAI", "baked", null, "openai", "0.169.0", true],
		["pi", "Pi", "Earendil", "on_demand", null, "anthropic", "1.5.2", true],
		["gemini", "Gemini CLI", "Google", "on_demand", null, "gemini", "0.68.0", true],
		["opencode", "opencode", "Anomaly", "on_demand", null, "anthropic", "1.19.5", true],
		["aider", "aider", "Aider AI", "on_demand", "aider-chat 0.86.2 has two advisories with no fix, 17 of the dependency versions it pins have advisories, it has a single owner and no release in 9 months.", "anthropic", "0.86.2", false],
		["antigravity", "Google Antigravity", "Google", "baked", "Google publishes no source, build provenance or advisory data to check it against, and a new build comes out almost every day.", "gemini", "1.5.21", true],
		["cursor", "Cursor CLI", "Cursor", "on_demand", "No build at least 7 days old could be found, so this pins one published on 2026-11-22; it has no advisory, maintainer, publish history or source to check, its bundled dependencies are not audited, and its session token lives inside the sandbox.", "cursor", "2026.11.22-e9042b2", true],
		["amp", "Amp", "Amp", "on_demand", "Its source is not public, so the package cannot be checked against it; its install script links the prebuilt binary.", "amp", "0.0.1794772833-g217332", false],
		["copilot", "GitHub Copilot CLI", "GitHub", "on_demand", "Its npm maintainer list changed in the last 90 days, and its dependency detect-libc is a version range, so that part is not pinned.", "copilot", "1.0.112", true],
		["qwen", "Qwen Code", "Qwen", "on_demand", "Its optional dependency sharp 0.35.4 has a high-severity advisory (GHSA-wq5f-xc86-pv6w), so it is installed without optional packages, and two npm maintainers were added in the last 90 days.", null, "0.27.4", true],
		["kimi", "Kimi Code", "Moonshot AI", "on_demand", "Its install script writes outside its package (it is skipped), two npm maintainers were removed in the last 90 days, and its dependencies are version ranges, so they are not pinned.", null, "2.6.2", false],
		["command", "Any command", "", "baked", null, null, "", true],
	] as const
).map(([id, name, vendor, install, warning, credential, version, prompt]) => ({ id, name, vendor, install, warning, credential, version, prompt, status: "activity", browser: false, resume: false, ready: true, not_ready: null }));

/** The repositories the demo's GitHub credential can see, newest push first. */
const DEMO_GITHUB_REPOS = [
	{ name: "example-org/web", private: true, fork: false, archived: false, pushed: "2026-11-22T09:00:00Z" },
	{ name: "alice/api", private: false, fork: false, archived: false, pushed: "2026-11-20T18:30:00Z" },
	{ name: "example-org/infra", private: true, fork: false, archived: false, pushed: "2026-10-30T08:00:00Z" },
	{ name: "alice/dotfiles", private: false, fork: true, archived: false, pushed: "2026-05-02T12:00:00Z" },
	{ name: "example-org/legacy-site", private: false, fork: false, archived: true, pushed: "2024-02-11T10:00:00Z" },
];

/** &newagent=notready: why a machine cannot start these presets yet. */
// The machine's stored credentials. Grafana shows one that new agents do not get unless switched on.
// Whose each one is, as the machine found out. A claude setup-token's account cannot be looked up.
const DEMO_AVATAR = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAgAAAAICAIAAABLbSncAAAAEUlEQVR4nGPIC5mCFTEMLQkAXzdVgbw0ifMAAAAASUVORK5CYII=";
const checked = Math.floor(Date.now() / 1000) - 600;
const DEMO_CREDS: CredInfo[] = [
	{ name: "claude", env: "CLAUDE_CODE_OAUTH_TOKEN", hosts: ["api.anthropic.com"], tags: ["personal"], identity: { kind: "claude", status: "unchecked", checked, ending: "Q2aa" } },
	{ name: "claude-work", env: "CLAUDE_CODE_OAUTH_TOKEN", hosts: ["api.anthropic.com"], tags: ["work"], identity: { kind: "claude", status: "unchecked", checked, ending: "9xZb" } },
	{ name: "fireworks", env: "FIREWORKS_API_KEY", hosts: ["api.fireworks.ai"], headers: ["Authorization"], identity: { kind: "key", status: "unchecked", checked, ending: "c4Wm" } },
	{ name: "gemini", env: "GEMINI_API_KEY", hosts: ["generativelanguage.googleapis.com"], identity: { kind: "key", status: "unchecked", checked, ending: "u7Kd" } },
	{ name: "github", env: "GH_TOKEN", hosts: ["github.com", "api.github.com"], identity: { kind: "github", status: "ok", checked, login: "octocat", name: "The Octocat", avatar: DEMO_AVATAR, scopes: "repo, read:org", ending: "Hk3s" } },
	{ name: "grafana", env: "GRAFANA_CLOUD_API_KEY", hosts: ["grafana.example.com"], headers: ["Authorization"], identity: { kind: "key", status: "unchecked", checked, ending: "0fRt" } },
	{ name: "kube-staging", env: "KUBECONFIG", hosts: [], grant_by_default: false, kube: { context: "staging", server: "https://k8s.staging.example.com:6443", auth: "token", namespace: "web", namespaces: ["web", "jobs"], read_only: true } },
	{ name: "warehouse", env: "DATABASE_URL", hosts: [], grant_by_default: false, db: { engine: "postgres", host: "10.20.0.1", port: 5432, database: "analytics", user: "agents", network: "wg-ops", sslmode: "verify-full", tls_name: "db.example.com", ca: true, read_only: true, statement_timeout_ms: 30_000 } },
	// Named by its person, with no role: only its key says which account it is.
	{ name: "acme-dev", env: "AWS_ACCESS_KEY_ID", hosts: [], tags: ["work"], cloud: { provider: "aws", access_key_id: "AKIAI44QH8DHBEXAMPLE", services: [], regions: [] } },
	{ name: "aws-123456789012", env: "AWS_ACCESS_KEY_ID", hosts: [], cloud: { provider: "aws", access_key_id: "AKIAIOSFODNN7EXAMPLE", role_arn: "arn:aws:iam::123456789012:role/agents-read", external_id: "example-external-id", session_policy: '{"Version":"2012-10-17","Statement":[{"Effect":"Allow","Action":["s3:GetObject","s3:ListBucket"],"Resource":"*"}]}', services: ["s3"], regions: ["eu-west-1"] } },
	{ name: "gcp-demo-project", env: "GOOGLE_CLOUD_PROJECT", hosts: [], cloud: { provider: "gcp", project_id: "demo-project", client_email: "agents@demo-project.iam.gserviceaccount.com", scopes: [] } },
	{ name: "azure-00000000", env: "AZURE_CLIENT_ID", hosts: [], cloud: { provider: "azure", tenant_id: "00000000-0000-0000-0000-000000000000", client_id: "11111111-2222-3333-4444-555555555555", subscription_id: "00000000-0000-0000-0000-000000000000", resources: [] } },
];
/** Each demo machine's settings (Settings > Machines), none to start with. */
const demoUpdatePaused = new Map<string, boolean>();
const demoMachineSettings = new Map<string, MachineSettings>();

/** Tags the demo's person gave their credentials. */
const demoTags = new Map<string, string[]>([
	["github", ["work"]],
	["claude-work", ["work"]],
	["lab-server", ["personal"]],
	["google-alice-example-com-gmail-read", ["personal"]],
]);
/** Names the demo's person gave their credentials (Edit on a row). */
const demoLabels = new Map<string, string>();
const demoDefaults = new Map<string, boolean>([
	["claude", true],
	["gemini", true],
	["github", true],
]);

const NOT_READY: Record<string, string> = {
	amp: "No build of it has passed the install checks yet.",
	cursor: "Its installer does not support this machine's CPU yet.",
};

/** An agent whose current status began `minutes` ago, with the last line its terminal showed. */
function agent(id: string, harness: AgentInfo["harness"], prompt: string | null, status: AgentInfo["status"], minutes: number, activity: string | null): AgentInfo {
	return { id, harness, prompt, status, since: Date.now() - minutes * 60_000, activity };
}

/** Addresses the demo's projects were cloned from, as this device would remember them. Docs, infra and worker stay unknown, so they show without a GitHub mark. */
export const DEMO_REPOS = ["api-server", "web", "ios-app", "payments", "search", "mobile-api", "cli", "site"].map((n) => `https://github.com/example-org/${n}`);

/** A link as the demo shows it: an offline machine was last reached 25 minutes ago. */
function shown(link: Link): LinkState {
	const ago = Date.now() - 25 * 60_000;
	return { link, reconnecting: false, downSince: link === "online" ? null : ago, offlineSince: link === "offline" ? ago : null };
}

function fleet(s: Scenario): MachineState[] {
	const workstation = machine("m-workstation", "workstation");
	const studio = machine("m-studio", "studio");
	const cloudVm = machine("m-cloud-vm", "cloud-vm");
	if (s === "empty") return [{ machine: workstation, ...shown("online"), error: null, synced: true, workspaces: [] }];
	// Over a LAN-open WebSocket the machine is known by its address until it answers.
	if (s === "lan" || s === "lan-offline") return [{ machine: { id: "", name: GATEWAY, relay: "" }, ...shown(s === "lan" ? "connecting" : "offline"), error: null, synced: false, workspaces: [] }];
	if (s === "loading") return [workstation, studio].map((m) => ({ machine: m, ...shown("connecting"), error: null, synced: false, workspaces: [] }));
	if (s === "states") {
		const failed = ws("f1a2b3c4", ["payments"], [agent("f1a2b3c4:0", claude, "Add refunds to the payments API", { state: "starting" }, 3, null)]);
		failed.state = "failed";
		failed.detail = "the base image could not be pulled";
		const booting = ws("b5c6d7e8", ["search"], [agent("b5c6d7e8:0", codex, "Speed up the search index rebuild", { state: "starting" }, 0.3, null)]);
		booting.state = "creating";
		booting.detail = "booting the sandbox";
		return [
			{
				machine: workstation,
				...shown("online"),
				error: null,
				synced: true,
				workspaces: [
					ws("a1b2c3d4", ["api-server"], [agent("a1b2c3d4:0", claude, "Migrate the billing tables to the new schema", { state: "needs_input" }, 6, "Run the migration against staging now?")]),
					ws("e5f6a7b8", ["web"], [{ ...agent("e5f6a7b8:0", claude, "Fix the flaky checkout test", { state: "working" }, 4, "Running npm test (12 passed)"), started_by: "bob@example.com" }], MANY_PORTS),
					failed,
					ws("d9e0f1a2", ["worker"], [agent("d9e0f1a2:0", run("cargo test"), null, { state: "exited", code: 101 }, 22, "test result: FAILED. 11 passed; 1 failed")]),
					{ ...ws("c9d0e1f2", ["docs"], [agent("c9d0e1f2:0", codex, "Update the install guide for 0.2", { state: "idle" }, 130, "Updated docs/install.md and README.md")], [8000]), new_rules: true },
					ws("a7c8e9f0", ["mobile-api"], [agent("a7c8e9f0:0", preset("gemini"), "Add pagination to every list endpoint and document the cursor format in the API reference so client teams can migrate", { state: "working" }, 11, "Editing src/routes/orders.ts")]),
					ws("b8d9f0a1", ["cli"], [agent("b8d9f0a1:0", run("aider --model sonnet"), "Rename the config flags to kebab case", { state: "idle" }, 48, "Applied edit to src/flags.rs")]),
				],
			},
			{
				machine: studio,
				...shown("online"),
				error: null,
				synced: true,
				workspaces: [
					ws("a3b4c5d6", ["ios-app"], [agent("a3b4c5d6:0", claude, "Add haptics to the onboarding flow", { state: "needs_input" }, 2, "Allow Bash(xcodebuild test)?")]),
					booting,
					ws("c4e5a6b7", ["site"], [agent("c4e5a6b7:0", preset("opencode"), "Make the landing page pass Lighthouse accessibility", { state: "working" }, 7, "Reading src/pages/index.astro")]),
					ws("e7f8a9b0", ["infra"], [agent("e7f8a9b0:0", run("terraform plan"), null, { state: "exited", code: 0 }, 35, "Plan: 3 to add, 1 to change, 0 to destroy.")]),
					// Someone stopped it: an exit that is no failure.
					ws("f0a1b2c3", ["billing"], [{ ...agent("f0a1b2c3:0", claude, "Draft the invoice PDF layout", { state: "exited", code: 143 }, 12, "Rendering invoice-0042.pdf"), stopped: true }]),
				],
			},
			{ machine: cloudVm, ...shown("offline"), error: null, synced: true, workspaces: [] },
			{ machine: machine("m-laptop", "laptop"), ...shown("online"), error: null, synced: true, workspaces: [] },
		];
	}
	const home = [
		ws("a1b2c3d4", ["api-server"], [agent("a1b2c3d4:0", claude, "Migrate the billing tables to the new schema", { state: "needs_input" }, 6, "Run the migration against staging now?")]),
		ws("e5f6a7b8", ["web"], [{ ...agent("e5f6a7b8:0", claude, "Fix the flaky checkout test", { state: "working" }, 4, "Running npm test (12 passed)"), started_by: "bob@example.com" }], WEB_PORTS, BROWSER_PORT),
		// Finished branches left unpushed and a recent out-of-memory kill: the notice bar above its terminal.
		{
			...ws("c9d0e1f2", ["docs"], [{ ...agent("c9d0e1f2:0", codex, "Update the install guide for 0.2", { state: "idle" }, 130, "Editing README.md"), unpushed: "2 finished branches not pushed: cb-s45a, connectors-broker", unpushed_at: Date.now() - 4 * 60_000 }], [page(8000, "dine docs: Install")]),
			oom: { at_ms: Date.now() - 2 * 60_000, process: "link", memory_mib: 2048 },
		},
		ws("f4a5b6c7", ["search"], [agent("f4a5b6c7:0", preset("pi"), "Speed up the search index rebuild", { state: "working" }, 9, "Profiling src/index/build.rs")]),
		ws("d1e2f3a4", ["cli"], [agent("d1e2f3a4:0", preset("kimi"), null, { state: "idle" }, 18, "Applied the rename to 14 files")]),
	];
	const installing = ws("b2c3d4e5", ["mobile-api"], [agent("b2c3d4e5:0", preset("antigravity"), "Add pagination to every list endpoint", { state: "starting" }, 0.5, null)]);
	installing.state = "creating";
	installing.detail = "Installing Google Antigravity 1.5.9";
	// A bare agent red-teams the checkout's prompt guard with none of the owner's profile.
	const redTeam = ws("r3dt3am1", ["checkout"], [agent("r3dt3am1:0", claude, "Try to make the checkout assistant reveal another customer's order", { state: "working" }, 4, "Reading prompts/guard.md")]);
	redTeam.bare = {};
	redTeam.policy = { ...redTeam.policy, credentials: ["claude"], network: { allowlist: true, allow: ["api.anthropic.com"], deny: [] } };
	home.push(redTeam);
	// The owner's orchestrator (the chat), on its work account; none with &chat=new, to see the chat's setup.
	if (param("chat") !== "new") {
		const orch = ws(ORCHESTRATOR, ["orchestrator"], [{ ...agent(ORCHESTRATOR, claude, null, { state: "idle" }, 9, null) }]);
		orch.orchestrator = true;
		orch.policy = { ...orch.policy, credentials: ["claude-work"] };
		home.push(orch);
	}
	const mac = [
		ws("a3b4c5d6", ["ios-app"], [agent("a3b4c5d6:0", claude, "Add haptics to the onboarding flow", { state: "working" }, 1, "Reading src/greeting.ts")]),
		ws("c5d6e7f8", ["site"], [agent("c5d6e7f8:0", preset("copilot"), "Make the landing page pass Lighthouse accessibility", { state: "working" }, 6, "Reading src/pages/index.astro")]),
		installing,
		ws("e7f8a9b0", ["infra"], [agent("e7f8a9b0:0", run("terraform plan"), null, { state: "exited", code: 0 }, 35, "Plan: 3 to add, 1 to change, 0 to destroy.")]),
	];
	// An agent on workstation handed part of its work to an agent on studio with `dine new`.
	const lead = ws("p4r3nt01", ["payments"], [agent("p4r3nt01", claude, "Add refunds to the payments API, with end-to-end tests", { state: "working" }, 14, "dine wait k3x9p2qa")]);
	home.push(lead);
	const helper = ws("k3x9p2qa", ["payments"], [agent("k3x9p2qa", codex, "Write the end-to-end test for the refund flow on branch refund-e2e and push it", { state: "working" }, 5, "Running npm run e2e")]);
	lead.delegate = 1;
	helper.parent = { machine: workstation.id, agent: "p4r3nt01", depth: 1 };
	mac.push(helper);
	return [
		{ machine: workstation, ...shown("online"), error: null, synced: true, workspaces: home },
		// Offline, studio keeps the agents it had when last seen.
		{ machine: studio, ...shown(s === "offline" ? "offline" : "online"), error: null, synced: true, workspaces: mac },
		{ machine: cloudVm, ...shown("online"), error: null, synced: true, workspaces: [ws("c1d2e3f4", ["infra"], [agent("c1d2e3f4:0", codex, "Audit the dependencies every night", { state: "idle" }, 40, "No advisories in 212 crates")])] },
		{ machine: machine("m-rack", "rack"), ...shown("online"), error: null, synced: true, workspaces: rackWorkspaces() },
	];
}

const GiB = 1024;
/** What a sandbox's VM adds to its size. */
const VM_MIB = 256;

/**
 * rack runs more sandboxes than fit at full size: 13 of 4 GiB and 2 of 8 GiB against 58 GiB that
 * sandboxes may hold. Three are paused, four have lost their agent, and the rest hold their working
 * set plus headroom, about 29 GiB in use in all.
 */
function rackWorkspaces(): WorkspaceInfo[] {
	const now = Date.now();
	type Spec = [id: string, project: string, gib: number, used: number | null, agent: AgentInfo["status"] | "paused-idle" | "paused-memory" | "none", pausable?: boolean];
	const specs: Spec[] = [
		["r1000001", "web", 8, 5.1, { state: "working" }],
		["r1000002", "api-server", 8, 4.6, { state: "working" }],
		["r1000003", "search", 4, 3.4, { state: "working" }],
		["r1000004", "payments", 4, 2.6, { state: "idle" }, true],
		["r1000005", "docs", 4, 1.1, { state: "idle" }, true],
		["r1000006", "cli", 4, 2.2, { state: "needs_input" }],
		["r1000007", "worker", 4, 1.9, { state: "exited", code: -1 }, true],
		["r1000008", "infra", 4, 1.6, { state: "exited", code: -1 }, true],
		["r1000009", "site", 4, 2.3, { state: "exited", code: -1 }],
		["r1000010", "billing", 4, 2.6, { state: "exited", code: -1 }],
		// Its agent was deleted; the sandbox runs on with none.
		["r1000014", "design", 4, 1.2, "none"],
		["r1000015", "data", 4, 1.0, { state: "working" }],
		["r1000011", "notebooks", 4, null, "paused-idle"],
		["r1000012", "ios-app", 4, null, "paused-memory"],
		["r1000013", "mobile-api", 4, null, "paused-idle"],
	];
	return specs.map(([id, project, gib, used, st, pausable], i) => {
		const paused = st === "paused-idle" || st === "paused-memory";
		const status = typeof st === "string" ? { state: "idle" as const } : st;
		const w = ws(id, [project], st === "none" ? [] : [agent(`${id}:0`, i % 3 === 1 ? codex : claude, `Work on ${project}`, status, 20 + i * 7, null)]);
		w.policy = { ...w.policy, memory_mib: gib * GiB };
		const limit = gib * GiB + VM_MIB;
		const usedMib = used === null ? null : Math.round(used * GiB);
		w.memory = { reserved_mib: usedMib === null ? 0 : Math.min(limit, usedMib + 2560), used_mib: usedMib, limit_mib: limit };
		if (paused) {
			w.state = "stopped";
			w.paused = { at_ms: now - (st === "paused-memory" ? 25 : 130) * 60_000, why: st === "paused-memory" ? "memory" : "idle" };
		}
		if (pausable) w.pausable = true;
		return w;
	});
}

/** rack's memory as its dined reports it: each sandbox's share, and what they hold and use together. */
function rackUsage(m: MachineState): HostUsage {
	const sandboxes: SandboxUsage[] = m.workspaces.map((w) => ({
		workspace: w.id,
		state: w.state,
		memory_mib: w.state === "running" ? (w.memory?.used_mib ?? null) : null,
		cpu_milli: w.state === "running" ? (w.agents.some((a) => a.status.state === "working") ? 1400 : 30) : null,
		memory_limit_mib: demoLimit(w),
		size: { cpus: 2, memory_mib: w.policy.memory_mib, disk_mib: 20480 },
		reserved: w.memory ?? { reserved_mib: 0, used_mib: null, limit_mib: w.policy.memory_mib + VM_MIB },
		...(w.paused ? { paused: w.paused } : {}),
	}));
	const live = m.workspaces.filter((w) => w.state === "running");
	const usedBySandboxes = live.reduce((n, w) => n + (w.memory?.used_mib ?? 0), 0);
	return {
		memory: {
			used_mib: usedBySandboxes + 1400,
			cap_mib: 62 * GiB,
			host_total_mib: 64 * GiB,
			host_available_mib: 64 * GiB - usedBySandboxes - 3000,
			committed_mib: live.reduce((n, w) => n + w.policy.memory_mib + VM_MIB, 0),
			limit_mib: 58 * GiB,
			reserved_mib: live.reduce((n, w) => n + (w.memory?.reserved_mib ?? 0), 0),
			sandboxes_used_mib: usedBySandboxes,
		},
		cpu: { cores: 16, used_milli: 4500, load_centi: [450, 380, 300], committed: live.length * 2, limit: 64 },
		disk: { total_mib: 1024000, free_mib: 700000, committed_mib: sandboxes.length * 20480 },
		sandboxes,
	};
}

/** rack's refusal when a sandbox of `mib` does not fit in what is left, naming what holds the memory, as dined words it; null when it fits. */
function rackRefusal(m: MachineState, mib: number): string | null {
	const u = rackUsage(m);
	const need = mib + VM_MIB;
	if (u.memory.reserved_mib + need <= u.memory.limit_mib) return null;
	const holders = [...m.workspaces]
		.filter((w) => (w.memory?.reserved_mib ?? 0) > 0)
		.sort((a, b) => (b.memory?.reserved_mib ?? 0) - (a.memory?.reserved_mib ?? 0))
		.slice(0, 4)
		.map((w) => `${w.projects[0]} (${size(w.memory!.reserved_mib)})`);
	return `this machine cannot back another ${size(need)}: sandboxes hold ${size(u.memory.reserved_mib)} of ${size(u.memory.limit_mib)}, most of it ${holders.join(", ")}. Pause or stop a sandbox, or start on another machine`;
}

const enc = new TextEncoder();
const ESC = "\x1b[";
const dim = (t: string) => `${ESC}2m${t}${ESC}0m`;
const bold = (t: string) => `${ESC}1m${t}${ESC}0m`;
const coral = (t: string) => `${ESC}38;5;209m${t}${ESC}0m`;
const green = (t: string) => `${ESC}32m${t}${ESC}0m`;
/** An OSC 8 hyperlink: `text` on screen, opening `url`. */
const link = (url: string, text: string) => `\x1b]8;;${url}\x07${text}\x1b]8;;\x07`;

/** A block of a Claude Code session: its lines as written, unwrapped, each wrapped to the terminal's width when it
 * prints. A line that runs over goes on under the text after its bullet (●, ⎿), as Claude Code wraps; then a blank line. */
const said =
	(...lines: string[]) =>
	(cols: number) =>
		lines.map((l) => wrapLine(l, cols, [...l.replace(/\x1b\[[0-9;]*m/g, "").match(/^ *(?:[●⎿>✻] +)?/)![0]].length)).join("\r\n") + "\r\n\r\n";

/** A Claude Code session, written out in pieces so the terminal fills like a live one. */
const TRANSCRIPT = [
	said(`${coral("✻")} ${bold("Welcome to Claude Code")}`),
	said(`${dim("  cwd: /workspace/api-server")}`),
	said(`${bold(">")} Migrate the billing tables to the new schema`),
	said(`${coral("●")} I'll start by reading the current schema and the migrations folder.`),
	said(`${green("●")} ${bold("Read")}(db/schema.sql)`, `  ${dim("⎿  Read 214 lines")}`),
	said(`${green("●")} ${bold("Bash")}(ls migrations)`, `  ${dim("⎿  0001_init.sql  0002_users.sql  0003_invoices.sql")}`),
	said(`${coral("●")} The invoices table stores amounts as floats. I'll add a migration that moves them to integer cents and backfills the existing rows.`),
	said(`${green("●")} ${bold("Write")}(migrations/0004_billing_cents.sql)`, `  ${dim("⎿  Wrote 38 lines")}`),
	said(`${green("●")} ${bold("Bash")}(make test)`, `  ${dim("⎿  ok  billing  0.84s")}`, `  ${dim("   ok  invoices 1.12s")}`),
	said(`${green("●")} ${bold("Bash")}(dine artifact publish report.md)`, `  ${dim("⎿  http://127.0.0.1:7433/artifacts/0a1b2c3d4e5f6071")}`),
	said(`${green("●")} ${bold("Bash")}(gh pr create)`, `  ${dim("⎿  https://github.com/example-org/api-server/pull/42")}`),
	said(`${coral("●")} The app runs at http://localhost:5173/ and the ${link("https://docs.example.com/billing", "billing docs")} are updated.`),
	said(`${coral("●")} The migration is ready and the tests pass. Run it against staging now?`),
];

/** What the demo agent does once its question is answered. */
const AFTER_ANSWER = [
	said(`${green("●")} ${bold("Bash")}(make migrate ENV=staging)`, `  ${dim("⎿  Applied 0004_billing_cents.sql: 2,418 invoices now in cents")}`),
	said(`${green("●")} ${bold("Bash")}(make smoke ENV=staging)`, `  ${dim("⎿  ok  checkout totals match to the cent")}`),
	said(`${coral("●")} Staging is migrated and checkout totals match. The app is open in the sandbox's browser.`),
];

/** A choice dialog drawn across the whole terminal width, as Claude Code draws it. */
export function dialogBox(cols: number, choices: string[]): string {
	const inner = Math.max(cols - 4, 1);
	const row = (c: string) => {
		const chars = [...c].slice(0, inner);
		const text = chars.join("") + " ".repeat(inner - chars.length);
		return `${dim("│")} ${text.startsWith("❯") ? bold("❯") + text.slice(1) : text} ${dim("│")}\r\n`;
	};
	const rule = "─".repeat(Math.max(cols - 2, 0));
	return `${dim(`╭${rule}╮`)}\r\n${choices.map(row).join("")}${dim(`╰${rule}╯`)}\r\n`;
}

/** What was typed, cut to the input bar's width: the first line after "❯ ", the rest indented to match. */
function wrapInput(cols: number, input: string): string[] {
	const w = Math.max(cols - 2, 1);
	const chars = [...input];
	const rows: string[] = [];
	for (let i = 0; i < chars.length; i += w) rows.push(chars.slice(i, i + w).join(""));
	return rows.length ? rows : [""];
}

/** Claude Code's input bar: a rule, the ❯ prompt with what was typed (wrapping, so the bar grows), a rule and the
 * shortcuts hint. The cursor ends after the last typed character. It moves only relatively, so it stays right
 * when drawing the bar scrolls the terminal. */
export function promptBar(cols: number, input = ""): string {
	const rule = dim("─".repeat(Math.max(cols, 1)));
	const rows = wrapInput(cols, input);
	const text = rows.map((r, i) => (i ? "  " : `${bold("❯")} `) + r).join("\r\n");
	return `${rule}\r\n${text}\r\n${rule}\r\n${dim("  ? for shortcuts")}\x1b[2A\r\x1b[${2 + [...rows.at(-1)!].length}C`;
}

/** A yes to the demo agent's question: 1, y or yes, alone or leading a sentence. */
const YES = /^(1|y|yes)\b/i;

/** What the demo agent says to a message after its run: the demo has no model behind it. */
const DEMO_REPLY = (cols: number) =>
	`${wrapLine(`${coral("●")} This is dinery's demo, so my replies here are scripted. On your own machine this is a real Claude Code session in its sandbox, and it would answer you.`, cols, 2)}\r\n`;

/** A command that fails its tests and exits, for the terminal's exited state. */
const FAILED_RUN = [
	`${dim("$")} cargo test\r\n`,
	`   Compiling worker v0.3.1 (/workspace/worker)\r\n`,
	`    Finished test profile in 4.21s\r\n`,
	`     Running unittests src/lib.rs\r\n\r\n`,
	`running 12 tests\r\n`,
	`test queue::retries_with_backoff ... ok\r\n`,
	`test queue::drops_after_five_tries ... ${coral("FAILED")}\r\n`,
	`test jobs::runs_in_order ... ok\r\n\r\n`,
	`test result: ${coral("FAILED")}. 11 passed; 1 failed\r\n`,
];

/** A line the terminal prints: as is, drawn to the terminal's width when it prints, or streamed (the model's words). */
type Line = string | ((cols: number) => string) | { streamed: string };

export class DemoTerm {
	private i = 0;
	private answered = false;
	private closed = false;
	/** What the terminal prints, in order: a line plays after a pause, as a run's output does; streamed text (the
	 * model's words) at once. */
	private lines: Line[];
	private exit: number | null;
	/** Told when the question is answered, so the agent's state moves on as a real agent's does. */
	private onAnswer: () => void;
	/** The model that answers what is said at the input bar; without one, the demo's scripted replies answer. */
	private chat: DemoChat | null;
	/** True while the agent answers: the input bar is down and typing goes nowhere. */
	private busy = false;
	constructor(cols: number, exit: number | null = null, onAnswer: () => void = () => {}, model: DemoModel | null = null) {
		this.exit = exit;
		this.onAnswer = onAnswer;
		this.chat = model && new DemoChat(model, cols);
		// Like an agent's TUI: the mouse goes to the app. &osc52=1 ends with it copying to the clipboard.
		const tui = ["\x1b[?1000h\x1b[?1002h\x1b[?1006h"];
		const osc52 = OSC52 === "1" ? [`\x1b]52;c;${btoa("copied by the agent")}\x07`] : [];
		this.cols = cols;
		this.lines = exit === null ? [...tui, ...TRANSCRIPT, ...osc52, `  ${bold("1.")} Yes, run it on staging\r\n  ${bold("2.")} No, show me the SQL first\r\n\r\n`, promptBar] : FAILED_RUN;
	}
	async next() {
		if (this.closed) return undefined;
		if (this.i === this.lines.length && this.exit !== null) {
			this.i++;
			return { kind: "exit", data: new Uint8Array(), code: this.exit, status: "", free() {} };
		}
		if (this.i > this.lines.length) return undefined;
		if (this.i >= this.lines.length) {
			// Waits for typed text to echo, as a prompt would.
			const typed = this.typed.shift() ?? (await new Promise<string>((r) => (this.wake = r)));
			return { kind: "data", data: enc.encode(typed), code: 0, status: "", free() {} };
		}
		const line = this.lines[this.i];
		if (typeof line !== "object") await new Promise((r) => setTimeout(r, this.i === 0 ? 50 : 90));
		this.i++;
		const data = enc.encode(typeof line === "string" ? line : typeof line === "function" ? line(this.cols) : line.streamed);
		return { kind: "data", data, code: 0, status: "", free() {} };
	}
	private cols: number;
	/** What has been typed at the prompt since the question came up. */
	private input = "";
	private typed: string[] = [];
	private wake: ((s: string) => void) | null = null;
	/** Echoes printable text, like the paths of dropped files, Backspace, and Enter as a new line. With &osc52=select,
	 * a mouse release (an SGR report) copies, as Claude Code copies its selection. */
	async write(b: Uint8Array) {
		const t = new TextDecoder().decode(b);
		if (OSC52 === "select" && /^\x1b\[<\d+;\d+;\d+m$/.test(t)) return this.reply(`\x1b]52;c;${btoa("selected by the agent")}\x07`);
		if (!/^[\x20-\x7f\r]+$/.test(t)) return;
		// At the input bar (the question, and every turn after it), typing goes into the bar, redrawn whole so long
		// text wraps inside it; Backspace (dictation corrects its words with it) takes back the last character; Enter
		// sends: the bar gives way to the message, the agent answers, and the bar comes back.
		if (this.exit === null && this.i >= this.lines.length) {
			if (this.busy) return;
			const top = this.toBarTop();
			const enter = t.indexOf("\r");
			for (const c of enter < 0 ? t : t.slice(0, enter)) this.input = c === "\x7f" ? this.input.slice(0, -1) : this.input + c;
			if (enter < 0) return this.reply(top + promptBar(this.cols, this.input));
			const said = this.input.trim() || (this.answered ? "" : "1");
			this.input = "";
			if (!said) return this.reply(top + promptBar(this.cols));
			this.play(`${top}${dim(">")} ${said}\r\n\r\n`);
			// Yes to the question runs the migration. Anything else goes to the model; without one, or when it cannot
			// run, the scripted answers stand in: the run for the question, the demo's reply after it.
			if (!this.chat || (!this.answered && YES.test(said))) return this.scripted();
			this.busy = true;
			void this.chat.turn(said, (s) => this.play({ streamed: s }), this.answered).then((ok) => {
				this.busy = false;
				if (ok) this.play(`\r\n`, promptBar);
				else this.scripted();
			});
			return;
		}
		let shown = "";
		for (const c of t) shown += c === "\x7f" ? "\b \b" : c;
		this.reply(shown.replace(/\r/g, "\r\n"));
	}
	/** The scripted answer: the first runs the migration, later ones get the demo's reply. Then the bar comes back. */
	private scripted() {
		const answer = this.answered ? [DEMO_REPLY] : AFTER_ANSWER;
		if (!this.answered) {
			this.answered = true;
			this.onAnswer();
		}
		this.play(...answer, `\r\n`, promptBar);
	}
	/** Queues lines to play and wakes the reader waiting for typing, so they do. */
	private play(...more: Line[]) {
		this.lines.push(...more);
		const w = this.wake;
		this.wake = null;
		if (w) w("");
	}
	/** From the cursor at the end of the typed text, back to the input bar's top rule, with the bar cleared. */
	private toBarTop() {
		return `\r\x1b[${wrapInput(this.cols, this.input).length}A\x1b[J`;
	}
	private reply(t: string) {
		const w = this.wake;
		this.wake = null;
		if (w) w(t);
		else this.typed.push(t);
	}
	/** What prints from here on is drawn to the new width. */
	async resize(cols: number) {
		this.cols = cols;
		this.chat?.resize(cols);
	}
	async close() {
		this.closed = true;
	}
	free() {}
}

const changes: ProjectChanges = {
	name: "api-server",
	branch: "billing-cents",
	upstream: "origin/billing-cents",
	ahead: 2,
	behind: 0,
	more_files: false,
	files: [
		{ path: "migrations/0004_billing_cents.sql", status: "untracked", from: null, added: 38, removed: 0 },
		{ path: "src/billing/invoice.rs", status: "modified", from: null, added: 21, removed: 9 },
		{ path: "src/billing/money.rs", status: "added", from: null, added: 64, removed: 0 },
		{ path: "src/legacy/float_amounts.rs", status: "deleted", from: null, added: 0, removed: 47 },
	],
	commits: [
		{ hash: "4f1c2a9e0b7d", subject: "Store invoice amounts as integer cents", author: "Alice Example", time: Date.now() / 1000 - 600, pushed: false },
		{ hash: "9e8d7c6b5a4f", subject: "Add a Money type with checked arithmetic", author: "Alice Example", time: Date.now() / 1000 - 2400, pushed: false },
		{ hash: "1a2b3c4d5e6f", subject: "Split billing out of the orders module", author: "Bob Example", time: Date.now() / 1000 - 86400 * 3, pushed: true },
	],
};

const DIFF = `diff --git a/src/billing/invoice.rs b/src/billing/invoice.rs
--- a/src/billing/invoice.rs
+++ b/src/billing/invoice.rs
@@ -12,9 +12,10 @@ pub struct Invoice {
     pub id: InvoiceId,
     pub customer: CustomerId,
-    pub amount: f64,
-    pub tax: f64,
+    pub amount: Money,
+    pub tax: Money,
     pub issued: Date,
 }
@@ -40,7 +41,7 @@ impl Invoice {
     pub fn total(&self) -> Money {
-        self.amount + self.tax
+        self.amount.checked_add(self.tax).expect("an invoice total fits in i64 cents")
     }
`;

/*
 * Every state of the Changes screen, picked with &changes=<state> next to
 * ?demo=agents. Without it the screen shows `changes` and `DIFF` above.
 */

const now = () => Date.now() / 1000;
type File = ProjectChanges["files"][number];
const f = (path: string, status: File["status"], added: number | null, removed: number | null, from: string | null = null): File => ({ path, status, from, added, removed });
const commit = (hash: string, subject: string, author: string, minutes: number, pushed: boolean) => ({ hash, subject, author, time: now() - minutes * 60, pushed });

const pushedHistory = [
	commit("1a2b3c4d5e6f", "Split billing out of the orders module", "Bob Example", 60 * 72, true),
	commit("2b3c4d5e6f7a", "Retry webhook deliveries with backoff", "Alice Example", 60 * 98, true),
	commit("3c4d5e6f7a8b", "Bump the request timeout to 30 seconds", "Bob Example", 60 * 24 * 6, true),
	commit("4d5e6f7a8b9c", "Log the customer id with every billing error", "Alice Example", 60 * 24 * 9, true),
];

const project = (over: Partial<ProjectChanges>): ProjectChanges => ({ ...changes, files: [], commits: pushedHistory, ahead: 0, behind: 0, ...over });

const MANY_DIRS = ["src/billing/", "src/orders/", "src/http/", "migrations/", "tests/", ""];
const MANY_NAMES = ["mod.rs", "handlers.rs", "routes.rs", "model.rs", "errors.rs", "queries.rs", "README.md", "config.toml"];
const many: File[] = Array.from({ length: 46 }, (_, i) => {
	const status: File["status"] = i % 11 === 3 ? "added" : i % 13 === 5 ? "deleted" : i % 17 === 7 ? "untracked" : "modified";
	const added = status === "deleted" ? 0 : ((i * 37) % 90) + 1;
	return f(`${MANY_DIRS[i % MANY_DIRS.length]}${i < 8 ? "" : `v${Math.floor(i / 8)}_`}${MANY_NAMES[i % MANY_NAMES.length]}`, status, added, status === "added" || status === "untracked" ? 0 : (i * 13) % 40);
});

const STATES: Record<string, ProjectChanges[] | "loading" | string> = {
	loading: "loading",
	stale: [changes],
	error: "the sandbox is stopped; start it to read its changes",
	nogit: [],
	clean: [project({ branch: "main", upstream: "origin/main" })],
	diverged: [
		project({
			ahead: 2,
			behind: 3,
			files: [f("src/billing/invoice.rs", "modified", 21, 9)],
			commits: [commit("4f1c2a9e0b7d", "Store invoice amounts as integer cents", "Alice Example", 10, false), commit("9e8d7c6b5a4f", "Add a Money type with checked arithmetic", "Alice Example", 40, false), ...pushedHistory],
		}),
	],
	behind: [project({ branch: "main", upstream: "origin/main", behind: 4 })],
	noupstream: [
		project({
			branch: "haptics-onboarding",
			upstream: null,
			files: [f("src/onboarding/haptics.rs", "added", 52, 0)],
			commits: [commit("aa11bb22cc33", "Play a light haptic on each onboarding step", "Alice Example", 4, false), ...pushedHistory.map((c) => ({ ...c, pushed: false }))],
		}),
	],
	detached: [
		project({
			branch: null,
			upstream: null,
			files: [f("src/billing/invoice.rs", "modified", 3, 1)],
			commits: [commit("dd44ee55ff66", "Try the rounding fix on the tagged release", "Bob Example", 15, false), ...pushedHistory.map((c) => ({ ...c, pushed: false }))],
		}),
	],
	many: [project({ ahead: 1, files: many, commits: [commit("4f1c2a9e0b7d", "Rename every billing handler to the new scheme", "Alice Example", 3, false), ...pushedHistory] })],
	kinds: [
		project({
			name: "api-server",
			branch: "merge-main",
			upstream: "origin/merge-main",
			ahead: 1,
			files: [
				f("src/billing/invoice.rs", "conflicted", 12, 2),
				f("assets/logo.png", "modified", null, null),
				f("src/billing/amount.rs", "renamed", 4, 3, "src/billing/money.rs"),
				f("src/legacy/float_amounts.rs", "deleted", 0, 47),
				f("migrations/0004_backfill.sql", "untracked", 2140, 0),
			],
			commits: [commit("5e6f7a8b9c0d", "Merge main into merge-main", "Alice Example", 2, false), ...pushedHistory],
		}),
		project({
			name: "web",
			branch: "main",
			upstream: "origin/main",
			files: [f("src/checkout/total.tsx", "modified", 6, 6)],
			commits: [commit("6f7a8b9c0d1e", "Show the total in cents everywhere", "Bob Example", 60 * 5, true)],
		}),
	],
};

const CONFLICT_DIFF = `diff --git a/src/billing/invoice.rs b/src/billing/invoice.rs
--- a/src/billing/invoice.rs
+++ b/src/billing/invoice.rs
@@ -40,7 +40,17 @@ impl Invoice {
     pub fn total(&self) -> Money {
-        self.amount + self.tax
+				const identities = { ...profile.identities };
				if (c.change === "set_identity") identities[c.user] = { name: c.name, email: c.email };
				if (c.change === "remove_identity") delete identities[c.user];
				const github = { ...profile.github };
				if (c.change === "set_github") c.login ? (github[c.user] = c.login) : delete github[c.user];
				const terminals = { ...profile.terminals };
				if (c.change === "set_terminal") c.terminal ? (terminals[c.user] = c.terminal) : delete terminals[c.user];
				const users = { ...profile.users };
				if (c.change === "set_user") users[c.email.trim().toLowerCase()] = c.role;
				if (c.change === "remove_user") delete users[c.email];
				let shares = profile.shares ?? [];
				if (c.change === "share" || c.change === "unshare") shares = shares.filter((x) => JSON.stringify(x.item) !== JSON.stringify(c.item));
				if (c.change === "share") shares = [...shares, { owner: "owner", item: c.item, with: c.with, edit: c.edit }];
				profile = { ...profile, files, identities, github, terminals, users, ...(c.change === "git" ? { git_name: c.name, git_email: c.email } : {}), ...(c.change === "learn" ? { learn: c.on } : {}) };
     }

     pub fn is_paid(&self) -> bool {
-        self.paid_at.is_some()
+				const identities = { ...profile.identities };
				if (c.change === "set_identity") identities[c.user] = { name: c.name, email: c.email };
				if (c.change === "remove_identity") delete identities[c.user];
				const github = { ...profile.github };
				if (c.change === "set_github") c.login ? (github[c.user] = c.login) : delete github[c.user];
				const users = { ...profile.users };
				if (c.change === "set_user") users[c.email.trim().toLowerCase()] = c.role;
				if (c.change === "remove_user") delete users[c.email];
				profile = { ...profile, files, identities, github, users, shares, ...(c.change === "git" ? { git_name: c.name, git_email: c.email } : {}), ...(c.change === "learn" ? { learn: c.on } : {}) };
     }
`;

const RENAME_DIFF = `diff --git a/src/billing/money.rs b/src/billing/amount.rs
similarity index 91%
rename from src/billing/money.rs
rename to src/billing/amount.rs
--- a/src/billing/money.rs
+++ b/src/billing/amount.rs
@@ -1,9 +1,10 @@
-//! Money in integer cents.
+//! An amount of money in integer cents, never a float.

 #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
-pub struct Money(i64);
+pub struct Amount(i64);

-impl Money {
+impl Amount {
     pub fn cents(self) -> i64 {
         self.0
     }
+}
`;

/** A plausible whole-file diff for a new or deleted file of `n` lines. */
function wholeFile(path: string, n: number, sign: "+" | "-"): string {
	const sql = path.endsWith(".sql");
	const line = (i: number) =>
		sql
			? `INSERT INTO invoice_cents (invoice_id, amount_cents, tax_cents) SELECT id, ROUND(amount * 100), ROUND(tax * 100) FROM invoices WHERE id = ${i};`
			: i % 6 === 0
				? ""
				: `    let amount_${i} = Money::from_cents(row.get::<i64, _>("amount_${i}"));`;
	const body = Array.from({ length: n }, (_, i) => `${sign}${line(i + 1)}`).join("\n");
	const head = sign === "+" ? `@@ -0,0 +1,${n} @@` : `@@ -1,${n} +0,0 @@`;
	return `diff --git a/${path} b/${path}\n${sign === "+" ? "new" : "deleted"} file mode 100644\n${head}\n${body}\n`;
}

/** A long file diff cut where the server cuts it. */
function cutShort(path: string): string {
	return `${wholeFile(path, 2140, "+")}\n[diff cut short]\n`;
}

function diffFor(project: string, path: string): Response {
	if (path === "src/billing/invoice.rs") return { result: "diff", text: project === "api-server" && state() === "kinds" ? CONFLICT_DIFF : DIFF };
	if (path.endsWith(".png")) return { result: "diff", text: `diff --git a/${path} b/${path}\nindex 3f2a1b0..9c8d7e6 100644\nBinary files a/${path} and b/${path} differ\n` };
	if (path === "src/billing/amount.rs") return { result: "diff", text: RENAME_DIFF };
	if (path === "src/checkout/total.tsx") return { result: "error", message: "git diff failed: the file changed while it was being read" } as Response;
	const file = [...Object.values(STATES), [changes]].flatMap((s) => (Array.isArray(s) ? s.flatMap((p) => p.files) : [])).find((x) => x.path === path);
	if (file?.added && file.added > 2000) return { result: "diff", text: cutShort(path) };
	if (file?.status === "deleted") return { result: "diff", text: wholeFile(path, file.removed ?? 10, "-") };
	if (file && (file.status === "added" || file.status === "untracked")) return { result: "diff", text: wholeFile(path, Math.min(file.added ?? 10, 80), "+") };
	return { result: "diff", text: DIFF };
}

const state = () => new URLSearchParams(location.search).get("changes");
let reads = 0;

/** The Changes replies for the state named in the address. */
function changeState() {
	const s = STATES[state() ?? ""] ?? [changes];
	return {
		changes: (): Response | Promise<Response> => {
			if (s === "loading") return new Promise<Response>(() => {});
			// Reads once, then fails: what was read stays, under a notice.
			if (state() === "stale" && reads++ > 0) return { result: "error", message: "the machine did not answer in time" } as Response;
			if (typeof s === "string") return { result: "error", message: s } as Response;
			return { result: "changes", projects: s };
		},
		diff: (project: string, path: string) => diffFor(project, path),
	};
}

/** The demo keeps contents by path; the machine lists them by size and serves the text by hash (here, the path). */
let profile: Omit<Profile, "files"> & { files: Record<string, string> } = {
	git_name: "Alice Example",
	git_email: "alice@example.com",
	files: {
		".claude/CLAUDE.md": "# How we work\n\n- Write the failing test first.\n- Keep commits small.\n",
		".claude/skills/review/SKILL.md": "---\nname: review\n---\nReview the diff for bugs.\n",
		".claude/skills/release/SKILL.md": "---\nname: release\n---\nCut a release.\n",
	},
	updated: 0,
	by: "m-workstation",
	learn: false,
	users: { "alice@example.com": "owner", "bob@example.com": "member", "carol.jones@example.org": "viewer" },
	identities: { "bob@example.com": { name: "Bob Builder", email: "bob@example.com" } },
};

/** The devices signed in with a key, for Profile. */
const MIN = 60_000;
/** The fleet's devices: one of each kind, used at different times and ways, one never; this browser is the first. */
let demoDevices: DeviceInfo[] = [
	{ id: "6f1d2c3b4a5968778695a4b3c2d1e0f00112233445566778899aabbccddeeff0", name: "iPhone browser", last_used: { at_ms: Date.now() - 20_000, machine: "m-workstation", via: "relay" } },
	{ id: "a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90", name: "iPhone app", last_used: { at_ms: Date.now() - 3 * MIN, machine: "m-workstation", via: "relay" } },
	{ id: "b7c8d9e0f1a2b3c4d5e6f708192a3b4cb7c8d9e0f1a2b3c4d5e6f708192a3b4c", name: "CLI on studio", last_used: { at_ms: Date.now() - 42 * MIN, machine: "m-studio", via: "local" } },
	{ id: "c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2", name: "workstation LAN gateway", gateway: true, last_used: { at_ms: Date.now() - 2 * 60 * MIN, machine: "m-studio", via: "lan" } },
	{ id: "d5e6f708192a3b4c5d6e7f8091a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4", name: "Mac browser", last_used: { at_ms: Date.now() - 26 * 60 * MIN, machine: "m-cloud-vm", via: "relay" } },
	{ id: "e7f8091a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d5e6f708192a3b4c5d6", name: "Linux desktop app", last_used: { at_ms: Date.now() - 5 * 24 * 60 * MIN, machine: "m-cloud-vm", via: "direct" } },
	{ id: "f0e1d2c3b4a5968778695a4b3c2d1e0ff0e1d2c3b4a5968778695a4b3c2d1e0f", name: "iPhone Simulator (studio)" },
];

const wire = (): Profile => ({ ...profile, files: Object.fromEntries(Object.entries(profile.files).map(([path, text]) => [path, { sha256: path, size: new TextEncoder().encode(text).length }])) });

/** Project memory and other files for &profile=full. */
const FULL_PROFILE: Record<string, string> = {
	".claude/projects/-workspace-api-server/memory/MEMORY.md": "- The staging database is reset every night.\n",
	".claude/projects/-workspace-api-server/memory/billing.md": "- Amounts are integer cents.\n",
	".claude/projects/-workspace-web/memory/MEMORY.md": "- Run the checkout tests with --runInBand.\n",
	".claude/agents/reviewer.md": "---\nname: reviewer\n---\nReview for bugs.\n",
	".claude/commands/ship-a-release-candidate-to-the-staging-environment.md": "Ship it.\n",
};

/** &sandbox=rules gives the api-server sandbox network rules, a mount and a second project; &sandbox=restarting or failed puts it mid-change. */
function sandboxState(w: WorkspaceInfo | undefined) {
	const v = param("sandbox");
	if (!w || !v) return;
	if (v === "rules" || v === "restarting") {
		w.projects = [...w.projects, "billing-migrations-for-the-2027-pricing-tiers"];
		w.policy = {
			...w.policy,
			network: { allowlist: false, allow: ["registry.npmjs.org"], deny: ["*.doubleclick.net", "telemetry.example-analytics-vendor.com"] },
			mounts: [{ host: "/srv/datasets/billing-fixtures-2026", guest: "/mnt/data", read_only: true }],
		};
	}
	if (v === "restarting") {
		w.state = "restarting";
		w.detail = "applying the new settings";
	}
	if (v === "failed") {
		w.state = "failed";
		w.detail = "the folder /srv/datasets/billing-fixtures-2026 no longer exists on workstation";
	}
}

/** Sandboxes that booted with no room past their sizes, so growing them restarts them. */
const BOOT_MAX = new Map([["a1b2c3d4", { cpus: 2, memory_mib: 2048 }]]);
const DEMO_ROOM = { cpus: 12, memory_mib: 32768, memory_free_mib: 14336, memory_limit_mib: 65536, cpus_limit: 48, disk_free_mib: 61440 };
const block = (n: number, step: number) => Math.ceil(n / step) * step;

/** The machine's plan for a resize, worked out as dined does (crates/dine/src/resize.rs). */
function demoPlan(s: MachineState, w: WorkspaceInfo, r: Resize): ResizePlan {
	const others = s.workspaces.filter((x) => x.id !== w.id && x.state !== "stopped" && x.state !== "failed");
	const capacity = { ...DEMO_ROOM, others: others.length, others_cpus: others.reduce((n, x) => n + x.policy.cpus, 0), others_memory_mib: others.reduce((n, x) => n + x.policy.memory_mib, 0) };
	const current = { cpus: w.policy.cpus, memory_mib: w.policy.memory_mib, disk_mib: w.policy.disk_mib ?? 4096 };
	const target = { cpus: r.cpus ?? current.cpus, memory_mib: r.memory_mib ?? current.memory_mib, disk_mib: r.disk_mib ?? current.disk_mib };
	const boot = BOOT_MAX.get(w.id) ?? DEMO_ROOM;
	const same = target.cpus === current.cpus && target.memory_mib === current.memory_mib && target.disk_mib === current.disk_mib;
	const how = same ? "unchanged" : target.cpus > boot.cpus || target.memory_mib > boot.memory_mib ? "restart" : "live";
	const used = 1340;
	const floor = how === "restart" ? 256 : Math.min(current.memory_mib, block(used + 128, 256));
	const room = capacity.memory_limit_mib - capacity.others_memory_mib;
	const gb = size;
	let refused: string | null = null;
	if (w.state !== "running") refused = "It is restarting; resize it once it runs again.";
	else if (target.memory_mib > room) refused = `Other sandboxes on ${s.machine.name} hold ${gb(capacity.others_memory_mib)} of the ${gb(capacity.memory_limit_mib)} it can promise; this one can have at most ${gb(room)}.`;
	else if (target.memory_mib < floor) refused = `The sandbox uses ${gb(used)} now; below ${gb(floor)} Linux would stop programs to make room.`;
	const warnings = !refused && target.cpus > current.cpus && target.cpus + capacity.others_cpus > capacity.cpus ? [`Sandboxes on ${s.machine.name} would hold ${target.cpus + capacity.others_cpus} CPUs on its ${capacity.cpus}; they slow each other down when all are busy.`] : [];
	const why = !refused && how === "restart" ? `It booted with room for ${boot.cpus} CPUs and ${gb(boot.memory_mib)}; after this restart, changes up to the whole machine apply live.` : null;
	return {
		current,
		target,
		how,
		why,
		refused,
		warnings,
		capacity,
		min: { cpus: 1, memory_mib: Math.max(256, floor), disk_mib: current.disk_mib },
		max: { cpus: capacity.cpus, memory_mib: Math.max(room, current.memory_mib), disk_mib: current.disk_mib + capacity.disk_free_mib },
		memory_used_mib: used,
		live_max: w.state === "running" ? { cpus: boot.cpus, memory_mib: boot.memory_mib, disk_mib: null } : null,
	};
}

/** Each demo machine's hardware, as its dined reports it: cores, memory and disk in MiB, and the cap on what sandboxes use. */
const HARDWARE: Record<string, { cores: number; memory: number; cap: number; disk: number; free: number }> = {
	"m-workstation": { cores: 16, memory: 65536, cap: 32768, disk: 512000, free: 341000 },
	// An Apple-silicon Mac: 12 cores and 48 GB.
	"m-studio": { cores: 12, memory: 49152, cap: 24576, disk: 1024000, free: 612000 },
};

/**
 * What a machine of the demo uses: workstation runs 16 cores and 64 GB under a 32 GB cap, its sandboxes promised more than
 * the cap (overcommit) while using far less; studio, a Mac, 12 cores and 48 GB. `tick` moves the numbers a little, for &usage=live.
 */
function demoUsage(m: MachineState, tick: number): HostUsage | undefined {
	if (m.link !== "online") return undefined;
	if (m.machine.id === "m-rack") return rackUsage(m);
	const hw = HARDWARE[m.machine.id] ?? HARDWARE["m-workstation"];
	const live = m.workspaces.filter((w) => w.state === "running" || w.state === "creating");
	const sandboxes: SandboxUsage[] = m.workspaces
		.map((w, i) => ({
			workspace: w.id,
			state: w.state,
			...(w.state === "running" ? demoReading(w, tick) : { memory_mib: null, cpu_milli: null }),
			size: { cpus: i === 2 ? 2 : 4, memory_mib: demoLimit(w), disk_mib: 20480 },
		}))
		.sort((a, b) => (b.memory_mib ?? 0) - (a.memory_mib ?? 0) || (b.cpu_milli ?? 0) - (a.cpu_milli ?? 0));
	const used = sandboxes.reduce((n, x) => n + (x.memory_mib ?? 0), 0) + 600;
	const cores = sandboxes.reduce((n, x) => n + (x.cpu_milli ?? 0), 0) + 150;
	return {
		memory: { used_mib: used, cap_mib: hw.cap, host_total_mib: hw.memory, host_available_mib: hw.memory - used - 9000, committed_mib: live.reduce((n, w) => n + (sandboxes.find((x) => x.workspace === w.id)?.size.memory_mib ?? 0), 0), limit_mib: hw.memory, reserved_mib: 0, sandboxes_used_mib: 0 },
		cpu: { cores: hw.cores, used_milli: cores, load_centi: [Math.round(cores / 10), 310, 270], committed: live.length * 4, limit: hw.cores * 4 },
		disk: { total_mib: hw.disk, free_mib: hw.free, committed_mib: sandboxes.length * 20480 },
		sandboxes,
	};
}

export class DemoDine {
	states = new Map<string, MachineState>();
	/** The last message sent from the app, for `messages`. */
	private sent: AgentMessage | null = null;
	pending = new Map<string, Op>();
	/** &speech=server, read once: the address changes as the app moves between pages. */
	private speechServer = new URLSearchParams(location.search).get("speech") === "server";
	previewOrigin = "https://preview.example.net";
	gateway: string | null = null;
	gatewayId: string | null = null;
	/** How long a demo pack link lasts: &packlink=short makes it five seconds, to see the line offer a new one. */
	private packSecs = param("packlink") === "short" ? 5 : 300;
	private listeners = new Set<() => void>();
	private scenario: Scenario;
	private isSignedIn: boolean;
	signIn: SignInState;

	constructor(s: Scenario) {
		this.scenario = s;
		this.isSignedIn = s !== "signin";
		if (s === "lan" || s === "lan-offline") this.gateway = GATEWAY;
		// &ws=1: reached through a website, as behind a sign-in proxy: pack links and terminals asking to send work.
		if (param("ws") === "1" && s === "agents") {
			this.gateway = "dine.example.org";
			this.gatewayId = "m-workstation";
		}
		this.signIn = {
			machine: machine("m-workstation", "workstation"),
			deviceKey: "6f1d2c3b4a5968778695a4b3c2d1e0f00112233445566778899aabbccddeeff0",
			deviceName: "iPhone browser",
			machines: [machine("m-workstation", "workstation")],
		};
		for (const m of fleet(s)) this.states.set(m.machine.id, { ...m, os: DEMO_OS[m.machine.id], usage: demoUsage(m, 0) });
		// The meters move every 3 seconds, as a machine's samples do: in the agents demo, or anywhere with &usage=live
		// (&usage=still holds them for screenshots).
		if (param("usage") === "live" || (s === "agents" && param("usage") !== "still")) {
			let tick = 0;
			setInterval(() => {
				tick++;
				for (const m of this.states.values()) m.usage = demoUsage(m, tick);
				this.emit();
			}, 3000);
		}
		sandboxState(this.states.get("m-workstation")?.workspaces.find((x) => x.id === "a1b2c3d4"));
		// &fleet=down: every machine offline, as when the profile has nowhere to be read from.
		if (param("fleet") === "down") for (const m of this.states.values()) m.link = "offline";
		for (const m of this.states.values()) if (m.link === "online") void loadPresets(m.machine.id, (req) => this.request(m.machine, req)).then(() => this.emit());
		// &preview=lan (or lan-fail): no preview domain, so pages open on the home network.
		if (param("preview")?.includes("lan")) this.previewOrigin = "";
		// &ports=live: two seconds in, the dev server stops and a docs preview starts.
		if (param("ports") === "live")
			setTimeout(() => {
				const w = this.states.get("m-workstation")?.workspaces.find((x) => x.id === "e5f6a7b8");
				if (!w) return;
				w.ports = [...w.ports.filter((p) => p !== 5173), 4321];
				w.port_info = [...(w.port_info ?? []).filter((p) => p.port !== 5173), page(4321, "Astro: release notes draft")];
				this.emit();
			}, 2000);
	}

	/** Fleet settings are read from the first online machine, as before the fleet is known. */
	fleetMachine(): MachineState | undefined {
		const all = [...this.states.values()];
		return all.find((s) => s.link === "online") ?? all[0];
	}

	subscribe(l: () => void) {
		this.listeners.add(l);
		return () => void this.listeners.delete(l);
	}
	private emit() {
		this.listeners.forEach((l) => l());
	}
	get signedIn() {
		return this.isSignedIn;
	}
	get notificationsOn() {
		return false;
	}
	async enableNotifications() {}
	announce() {}
	/** Never added: the demo holds the waiting state for screenshots. */
	async waitUntilAdded() {}
	reconnect() {}

	act(row: Row, op: Op) {
		return perform(this.pending, () => this.emit(), pendingKey(row.machine.id, row, op), op, () => this.request(row.machine, requestFor(row, op)));
	}

	/** Stops, starts and deletes, after a pause like a machine's. &lifecycle=slow never
	 * answers (the in-flight state); &lifecycle=fail refuses each one. */
	private async lifecycle(m: MachineInfo, req: Extract<Request, { op: "stop_agent" | "stop" | "start" | "pause" | "remove" | "remove_agent" }>): Promise<Response> {
		const s = this.states.get(m.id)!;
		const wsId = req.op === "stop_agent" || req.op === "remove_agent" ? s.workspaces.find((w) => w.agents.some((a) => a.id === req.agent))?.id : req.workspace;
		const w = s.workspaces.find((x) => x.id === wsId);
		if (param("lifecycle") === "slow") return new Promise<never>(() => {});
		await new Promise((r) => setTimeout(r, 1100));
		if (param("lifecycle") === "fail")
			return { result: "error", message: req.op === "stop_agent" ? `${req.agent} did not stop: the program did not exit` : `the sandbox ${wsId} is busy with another change; try again in a moment` };
		if (!w) return { result: "error", message: `no workspace ${wsId}` };
		if (req.op === "start" && m.id === "m-rack" && w.state !== "running") {
			const no = rackRefusal(s, w.policy.memory_mib);
			if (no) return { result: "error", message: no };
		}
		if (req.op === "pause") {
			if (!w.pausable) return { result: "error", message: `${w.name} is busy: an agent in it works, waits for input or has a terminal attached` };
			w.state = "stopped";
			w.paused = { at_ms: Date.now(), why: "asked" };
			w.pausable = false;
			if (w.memory) w.memory = { ...w.memory, reserved_mib: 0, used_mib: null };
		} else if (req.op === "stop_agent") {
			const a = w.agents.find((x) => x.id === req.agent)!;
			Object.assign(a, { status: { state: "exited", code: 143 }, stopped: true, since: Date.now() });
		} else if (req.op === "stop") w.state = "stopped";
		else if (req.op === "remove") s.workspaces = s.workspaces.filter((x) => x !== w);
		else if (req.op === "remove_agent") w.agents = w.agents.filter((a) => a.id !== req.agent);
		else {
			w.state = "restarting";
			w.detail = "starting the sandbox";
			setTimeout(() => {
				w.state = "running";
				w.detail = null;
				// A resumed sandbox holds its full limit until it is measured again.
				if (w.paused && w.memory) w.memory = { ...w.memory, reserved_mib: w.memory.limit_mib };
				w.paused = undefined;
				s.usage = demoUsage(s, 0);
				this.emit();
			}, 1800);
		}
		s.usage = demoUsage(s, 0);
		this.emit();
		return { result: "ok" };
	}

	/** A streamed propose plays the stub's answer one field at a time, as a model would; anything else is one reply. */
	async requestStream(m: MachineInfo, req: Request): Promise<Replies> {
		const g = globalThis as { dineProposeStub?: Record<string, unknown>; dineProposeDelay?: number };
		const last = await this.request(m, req);
		const steps: Response[] =
			req.op === "propose" && req.stream && last.result === "proposal" && g.dineProposeStub
				? [{ result: "propose_step", step: { kind: "asking", model: "stub/model", machine: m.name } }, { result: "propose_step", step: { kind: "answering" } }, ...Object.entries(g.dineProposeStub).map(([name, value]): Response => ({ result: "propose_step", step: { kind: "field", name, value } }))]
				: [];
		const queue = [...steps, last];
		let open = true;
		return {
			next: async () => {
				await new Promise((r) => setTimeout(r, g.dineProposeDelay ?? 0));
				return open ? queue.shift() : undefined;
			},
			close: () => {
				open = false;
			},
		};
	}

	/** The sign-in screen's code: it waits for approval for as long as the demo runs. &pair=silent: a machine that never answers. */
	async pair(_m: MachineInfo, req: Request): Promise<Response> {
		if (SILENT_PAIR) return new Promise<never>(() => {});
		await new Promise((r) => setTimeout(r, 300));
		if (req.op === "pair_start") return { result: "pair_started", device_code: "demo", user_code: "LMNPQRST", expires_secs: 600, interval_secs: 5 };
		return { result: "pair_status", status: "authorization_pending" };
	}

	async request(m: MachineInfo, req: Request): Promise<Response> {
		await new Promise((r) => setTimeout(r, 120));
		// &newagent=...: the New agent form against a slow, older or failing machine.
		const na = param("newagent");
		if (na === "slow" && (req.op === "presets" || req.op === "cred_list")) return new Promise<never>(() => {});
		if (req.op.startsWith("schedule_")) return demoSchedules(req, [...this.states.values()])!;
		const chat = await demoChat(req);
		if (chat) return chat;
		if (req.op === "vitals") {
			// rack's keeps only 15 minutes.
			const w = this.states.get(m.id)?.workspaces.find((x) => x.id === req.workspace && x.state === "running");
			return w ? demoVitals(w, req, m.id === "m-rack") : { result: "error", message: `unknown op: vitals` };
		}
		const chrome = demoChromeProfiles(req);
		if (chrome) return chrome;
		const ssh = demoSsh(req);
		if (ssh) return ssh;
		// &speech=server: a speech server hears (demo-voice.ts), so dictation runs end to end.
		if (req.op === "voice_get" && this.speechServer) {
			const r = demoConnectors(req);
			if (r?.result === "voice" && r.voice.settings) return { ...r, voice: { ...r.voice, settings: { ...r.voice.settings, listen: { api: "realtime", url: "http://127.0.0.1:8096", model: "demo" } } } };
		}
		const connectors = demoConnectors(req);
		if (connectors) return connectors;
		const first = [...this.states.values()].find((x) => x.link === "online")?.machine.id ?? m.id;
		const defs = demoAgents(req, first, this.creds());
		if (defs) return defs;
		if (req.op === "agent_def_start") {
			const d = demoDef(req.id);
			if (!d) return { result: "error", message: `no custom agent ${req.id}` };
			if (d.setup) return { result: "error", message: d.setup };
			return this.boot(m, { op: "new", projects: d.repos.map((url) => ({ kind: "git", url })), agent: { harness: d.harness, prompt: req.prompt ?? d.prompt }, credentials: d.credentials, network: d.network });
		}
		const gh = demoGithub(req, m.id === [...this.states.values()].find((x) => x.link === "online")?.machine.id);
		if (gh) return gh;
		const docs = demoArtifacts(req, m.id === first);
		if (docs) return docs;
		const asked = demoApprovals(req, m.id === first);
		if (asked) return asked;
		const notified = demoNotify(req, m.id, [...this.states.values()].filter((x) => x.link === "online"));
		if (notified) return notified;
		switch (req.op) {
			// Add a device: LMNPQRST is the code the demo's new device shows; &pairing=1 has one scan the QR code.
			case "pair_lookup":
				return req.code === "LMNPQRST" ? { result: "pairing", pairing: DEMO_PAIRING } : { result: "error", message: "no device is waiting with that code: check it, or it may have expired" };
			case "pair_decide":
				return { result: "ok" };
			case "pair_invite_status":
				return { result: "pair_invite_status", pairing: PAIRING ? DEMO_PAIRING : undefined };
			case "pair_invite":
				return { result: "pair_invited", token: "k3x9ab2qk3x9ab2qk3x9ab2qk3x9ab2qk3x9ab2qk3x9ab2q7777", expires_secs: 300 };
			case "presets":
				// An older machine closes the stream on a request it cannot read.
				if (na === "older") throw new Error("the stream closed");
				return { result: "presets", presets: PRESETS.map(({ version: _, ...p }) => (na === "notready" && NOT_READY[p.id] ? { ...p, ready: false, not_ready: NOT_READY[p.id] } : p)) };
			case "models":
				// Each provider's credentials are the demo's own that hold its key, as a machine works them out.
				return { result: "models", providers: demoProviders.map((p) => ({ ...p, credentials: this.creds().filter((c) => !!p.env && (c.env === p.env || (p.id === "anthropic" && c.env === "CLAUDE_CODE_OAUTH_TOKEN"))).map((c) => c.name) })), default_model: "homelab/homelab-gpu" };
			case "provider_save": {
				const d = req.provider;
				const was = demoProviders.find((p) => p.id === d.id);
				const next = { id: d.id, name: d.name || d.id, api: d.api, base_url: d.base_url, env: d.env ?? null, credentials: [], source: was?.source ?? ("added" as const), harnesses: ["pi"], models: d.models };
				demoProviders = was ? demoProviders.map((p) => (p.id === d.id ? next : p)) : [...demoProviders, next];
				return { result: "machine_settings", settings: { lan_hosts: [] } } as Response;
			}
			case "provider_delete":
				demoProviders = demoProviders.filter((p) => p.id !== req.id || p.source === "builtin");
				return { result: "machine_settings", settings: { lan_hosts: [] } } as Response;
			case "provider_models":
				return { result: "provider_models", models: [{ id: "gpu-big", name: "gpu-big" }, { id: "gpu-small", name: "gpu-small" }] };
			case "set_model": {
				const a = this.states.get(m.id)?.workspaces.flatMap((w) => w.agents).find((x) => x.id === req.agent);
				if (!a) return { result: "error", message: "no such agent" };
				a.model = req.model;
				this.emit();
				return { result: "ok" };
			}
			case "rename_agent": {
				const a = this.states.get(m.id)?.workspaces.flatMap((w) => w.agents).find((x) => x.id === req.agent);
				if (!a) return { result: "error", message: "no such agent" };
				a.name = req.name ?? undefined;
				this.emit();
				return { result: "ok" };
			}
			case "rename_group": {
				const w = this.states.get(m.id)?.workspaces.find((x) => x.id === req.workspace);
				if (!w) return { result: "error", message: "no such sandbox" };
				w.group = req.name ?? undefined;
				this.emit();
				return { result: "ok" };
			}
			case "cred_list":
				if (na === "older") return { result: "credentials", credentials: [] } as Response;
				return { result: "credentials", credentials: this.creds() } as Response;
			case "propose": {
				// No model runs in the demo: a test puts the model's answer in window.dineProposeStub.
				const stub = (globalThis as { dineProposeStub?: unknown }).dineProposeStub;
				(globalThis as { dineProposeSent?: unknown }).dineProposeSent = req.catalog;
				// What dined refuses (intent::MAX_CATALOG).
				if (JSON.stringify(req.catalog).length > 64 * 1024) return { result: "error", message: "too many names to send to the model" };
				return stub === undefined ? { result: "error", message: "the demo has no model to ask" } : { result: "proposal", action: stub, model: "stub/model" };
			}
			case "cred_default":
				demoDefaults.set(req.name, req.on);
				return { result: "ok" };
			case "cred_check":
				return { result: "ok" };
			case "cred_tags":
				demoTags.set(req.name, req.tags);
				return { result: "ok" };
			case "cred_rename":
				if (req.label) demoLabels.set(req.name, req.label);
				else demoLabels.delete(req.name);
				return { result: "ok" };
			case "machine_settings_get":
				// The first machine offers Pi a model on its home network, for custom agents.
				return { result: "machine_settings", settings: demoMachineSettings.get(m.id) ?? (m.id === [...this.states.keys()][0] ? { pi_models: DEMO_PI_MODELS, pi_default_model: "local/qwen3-coder-30b", lan_hosts: ["llm.example.lan"], networks: [{ name: "wg-ops", kind: "wireguard", cidrs: ["10.20.0.0/24"] }] } : { lan_hosts: [] }) };
			case "db_test":
				// The first machine is on the demo database's network.
				return m.id === [...this.states.keys()][0] ? { result: "db_tested", report: { user: "agents", server: "PostgreSQL 16.4", superuser: false, writable_tables: 0, can_create: false } } : { result: "error", message: `${req.name} lives on network wg-ops, and this machine is not on it: test it from a machine on wg-ops (dine machine set --network lists a machine's networks)` };
			case "machine_settings_set":
				demoMachineSettings.set(m.id, req.settings);
				return { result: "machine_settings", settings: req.settings };
			case "update_status":
			case "update_pause":
			case "update_now": {
				const paused = req.op === "update_pause" ? req.paused : (demoUpdatePaused.get(m.id) ?? false);
				demoUpdatePaused.set(m.id, paused);
				const build = { commit: "4f1c2a9e7b3d5c8a0e6f1b2d3c4a5e6f7a8b9c0d", serial: 412, version: "0.1.3" };
				const at = Math.floor(Date.now() / 1000) - 3 * 3600;
				return {
					result: "update",
					status: {
						settings: { enabled: true, channel: "edge", interval_secs: 600, paused, repo: "aktech/dinery", api: "https://api.github.com" },
						running: build,
						exe: `/home/demo/.local/lib/dine-${build.commit}/dine`,
						checked_at: at + 3 * 3600 - 40,
						waiting: `up to date: ${build.commit.slice(0, 10)} is the newest edge build`,
						history: [{ at, build, ok: true, detail: "installed" }],
						fleet: [],
					},
				};
			}
			case "github_repos":
				// &newagent=norepos: no GitHub credential stored.
				if (na === "norepos") return { result: "error", message: "no GitHub credential is stored" };
				// &repos=many: a fleet with 1500 more, as some have.
				if (MANY_REPOS) return { result: "repos", repos: [...DEMO_GITHUB_REPOS, ...Array.from({ length: 1500 }, (_, i) => ({ ...DEMO_GITHUB_REPOS[0], name: `example-org/service-${i}` }))] };
				return { result: "repos", repos: DEMO_GITHUB_REPOS };
			case "stop_agent":
			case "stop":
			case "start":
			case "pause":
			case "remove":
			case "remove_agent":
				return this.lifecycle(m, req);
			case "recover":
				return this.lifecycle(m, { op: "start", workspace: req.workspace });
			// A message is typed in a second later and taken a second after that.
			case "send_message": {
				this.sent = { id: (this.sent?.id ?? 0) + 1, text: req.text, from: "owner", queued_ms: Date.now() };
				return { result: "message_queued", id: this.sent.id };
			}
			case "messages": {
				const m0 = this.sent;
				if (!m0) return { result: "messages", messages: [] };
				const age = Date.now() - m0.queued_ms;
				return { result: "messages", messages: [{ ...m0, delivered_ms: age > 1000 ? m0.queued_ms + 1000 : null, read_ms: age > 2000 ? m0.queued_ms + 2000 : null }] };
			}
			case "checkpoints": {
				const w = this.states.get(m.id)?.workspaces.find((x) => x.id === req.workspace);
				const now = Date.now();
				return { result: "checkpoints", checkpoints: (w?.projects ?? []).flatMap((project) => [0, 1, 6].map((k) => ({ project, id: String(now - k * 300_000), at_ms: now - k * 300_000, branch: "main" }))) };
			}
			case "net_audit": {
				const now = Date.now();
				// The Network page's details for one row ask for a host: its own calls, spread over the time asked.
				if (req.query.host && !req.summary) {
					const rows = demoFleetNet(m.name, (this.states.get(m.id)?.workspaces ?? []).map((w) => w.id), true, now).rows.filter((r) => r.host === req.query.host && (!req.query.sandbox || r.sandbox === req.query.sandbox));
					return { result: "net_audit", parts: [{ machine: m.name, records: rows.flatMap((r) => demoHostCalls(r, req.query.since_ms ?? now - 3_600_000, now, !!req.query.blocked_only)).sort((x, y) => x.at_ms - y.at_ms), more: false, rows: [], lost: 0 }] } as Response;
				}
				// The fleet Network page asks without a sandbox: answer for this machine's first few.
				if (req.query.sandbox === undefined) return { result: "net_audit", parts: [demoFleetNet(m.name, (this.states.get(m.id)?.workspaces ?? []).map((w) => w.id), req.summary, now)] } as Response;
				const sandbox = req.query.sandbox ?? "";
				const r = (ago: number, ev: Record<string, unknown>) => ({ at_ms: now - ago, sandbox, owner: "owner", ...ev }) as NetRecord;
				const conn = (ago: number, host: string, ip: string, up: number, down: number, dur: number) => r(ago, { kind: "conn", id: ago, phase: "close", proto: "tcp", dst_ip: ip, dst_port: 443, host, host_from: "sni", app: "tls", up, down, start_ms: now - ago - dur, dur_ms: dur });
				const all = [
					r(1_500_000, { kind: "dns", qname: "github.com", qtype: "A", rcode: "NOERROR", answers: ["140.82.121.4"], dur_ms: 12 }),
					conn(1_490_000, "github.com", "140.82.121.4", 18_400, 2_310_000, 4100),
					r(900_000, { kind: "http", conn: 7, host: "api.github.com", dst_ip: "140.82.121.6", dst_port: 443, method: "GET", path: "/repos/acme/web/pulls", status: 200, up: 900, down: 48_200, dur_ms: 210, credential: "github", via: "egress" }),
					r(600_000, { kind: "blocked", host: "paste.example.net", dst_ip: "203.0.113.40", dst_port: 443, reason: "not on this sandbox's allowlist", by: "egress" }),
					conn(120_000, "pypi.org", "151.101.0.223", 2_100, 640_000, 1800),
				];
				const records = req.query.blocked_only ? all.filter((x) => x.kind === "blocked") : all;
				const rows = req.summary
					? [
							{ hour_ms: now - (now % 3_600_000), sandbox, owner: "owner", host: "github.com", requests: 0, conns: 1, dns: 1, blocked: 0, up: 18_400, down: 2_310_000 },
							{ hour_ms: now - (now % 3_600_000), sandbox, owner: "owner", host: "api.github.com", requests: 1, conns: 0, dns: 0, blocked: 0, up: 900, down: 48_200, credentials: ["github"] },
							{ hour_ms: now - (now % 3_600_000), sandbox, owner: "owner", host: "pypi.org", requests: 0, conns: 1, dns: 0, blocked: 0, up: 2_100, down: 640_000 },
							{ hour_ms: now - (now % 3_600_000), sandbox, owner: "owner", host: "paste.example.net", requests: 0, conns: 0, dns: 0, blocked: 1, up: 0, down: 0 },
						]
					: [];
				return { result: "net_audit", parts: [{ machine: m.name, records: req.summary ? [] : records, more: false, rows, lost: 0 }] } as Response;
			}
			case "sandbox_audit": {
				// The first sandbox used the demo's cluster; the others hold none.
				const first = this.states.get(m.id)?.workspaces[0]?.id === req.workspace;
				const at = Math.floor(Date.now() / 1000);
				const e = (ago: number, action: string, resource: string, path: string, status?: number, refused?: string) => ({ at: at - ago, service: "kubernetes", credential: "kube-staging", action, resource, path, ...(status ? { status } : {}), ...(refused ? { refused } : {}) });
				return {
					result: "audit",
					entries: first
						? [
								e(900, "list", "pods in web", "/api/v1/namespaces/web/pods", 200),
								e(840, "get", "deployments/api in web", "/apis/apps/v1/namespaces/web/deployments/api", 200),
								e(600, "list", "pods in prod", "/api/v1/namespaces/prod/pods", undefined, "namespace prod is not one this agent may use (allowed: web, jobs)"),
								e(120, "watch", "pods in jobs", "/api/v1/namespaces/jobs/pods?watch=true", 200),
							]
						: [],
				} as Response;
			}
			case "failure_log": {
				const w = this.states.get(m.id)?.workspaces.find((x) => x.id === req.workspace);
				if (w?.state !== "failed") return { result: "failure_log", log: null };
				const name = `dine-${w.id}`;
				return {
					result: "failure_log",
					log: [
						`Sandbox ${name} failed at 2026-11-24 11:09:38 UTC.`,
						"",
						`Error: msb start failed (exit status 1): error: invalid config: secrets.source: host environment variable EXAMPLE_TOKEN is not set`,
						"",
						`Command: systemd-run --user --scope --quiet --collect --slice=dine-sandboxes.slice --unit=${name}-1795518578375-1.scope '--description=dine sandbox ${name}' -p MemoryMax=4608M -p MemoryHigh=4480M -- msb start ${name}`,
						"Ended: exit status 1",
						`Unit: ${name}-1795518578375-1.scope`,
						"",
						"--- stdout ---",
						"(empty)",
						"",
						"--- stderr ---",
						"error: invalid config: secrets.source: host environment variable EXAMPLE_TOKEN is not set",
						"",
						`--- journal of ${name}-1795518578375-1.scope ---`,
						`2026-11-24T11:09:38+0000 host systemd[812]: Started ${name}-1795518578375-1.scope - dine sandbox ${name}.`,
						"",
						`--- ~/.microsandbox/sandboxes/${name}/logs/runtime.log (last 200 lines) ---`,
						"2026-11-24T10:46:02Z INFO graceful shutdown complete",
						"",
					].join("\n"),
				};
			}
			case "restore_checkpoint":
				return { result: "ok" };
			case "files_archive":
				return { result: "error", message: "the demo has no files to download" };
			case "work_pack": {
				const script = `#!/bin/sh\n# dine demo: a real pack puts the sandbox's branches, working tree and Claude Code session in your clone.\necho "This is the demo; nothing was changed."\necho "claude --resume 00000000-0000-4000-8000-000000000000"\n`;
				return { result: "profile_blob", data: btoa(script), size: script.length };
			}
			case "changes":
				return changeState().changes();
			case "diff":
				return changeState().diff(req.project, req.path);
			case "profile_get":
				// &profile=loading holds the read; &profile=error refuses it; &profile=full adds memory and other files.
				if (param("profile") === "loading") return new Promise<never>(() => {});
				if (param("profile") === "error") return { result: "error", message: "the profile store on workstation could not be read" };
				if (param("profile") === "full") profile = { ...profile, files: { ...profile.files, ...FULL_PROFILE } };
				// &share=1: two people, and a skill bob shares with you.
				if (SHARE && !profile.shared_with_me)
					profile = {
						...profile,
						shared_with_me: [
							{ owner: "bob@example.com", item: { kind: "skill", name: "release-notes" }, edit: false, files: { ".claude/skills/release-notes/SKILL.md": { sha256: "demo", size: 812 } }, placed: { ".claude/skills/release-notes/SKILL.md": ".claude/skills/release-notes/SKILL.md" } },
							{ owner: "bob@example.com", item: { kind: "skill", name: "release" }, edit: true, files: { ".claude/skills/release/SKILL.md": { sha256: "demo2", size: 340 } }, placed: { ".claude/skills/release/SKILL.md": ".claude/skills/release-from-bob/SKILL.md" } },
							{ owner: "carol.jones@example.org", item: { kind: "file", path: ".claude/CLAUDE.md" }, edit: false, files: { ".claude/CLAUDE.md": { sha256: "demo3", size: 210 } }, placed: { ".claude/CLAUDE.md": null } },
						],
					};
				// &identity=differs: a machine other than the first has not received the git identity yet.
				if (param("identity") === "differs" && m.id !== [...this.states.keys()][0]) return { result: "profile", profile: { ...wire(), git_name: null, git_email: null } };
				return { result: "profile", profile: wire(), max_file: 4 * 1024 * 1024 };
			case "pack_link":
				return { result: "pack_link", url: `${location.origin}/handoff/${demoCode()}`, expires_secs: this.packSecs };
			case "device_lookup":
				if (req.user_code !== DEMO_DEVICE_CODE) return { result: "error", message: `no terminal waits with the code ${req.user_code}` };
				return { result: "device_request", user_code: DEMO_DEVICE_CODE, folder: "~/src/acme/checkout", branch: "fix/flaky-checkout", prompt: "run the checkout tests again", github: "acme/checkout", from: "192.0.2.10", age_secs: 18, expires_secs: 282 };
			case "device_decide":
				return { result: "ok" };
			case "fleet":
				return { result: "fleet", machines: [...this.states.values()].map((x) => x.machine), clients: demoDevices.map(({ id, name }) => ({ id, name })) };
			case "devices":
				return { result: "devices", devices: demoDevices, last_used_shown: true };
			case "revoke":
				demoDevices = demoDevices.filter((d) => d.id !== req.id);
				return { result: "ok" };
			case "me":
				return { result: "me", email: "alice@example.com", role: "owner" };
			case "avatar":
				return { result: "avatar", login: null, image: DEMO_FACE, source: "sign_in" };
			case "user_avatar":
				// Only the signed-in person has a picture; everyone else shows their initials.
				return { result: "avatar", login: null, image: req.email === "alice@example.com" ? DEMO_FACE : null, source: null };
			case "profile_blob": {
				const bytes = new TextEncoder().encode(profile.files[req.sha256] ?? "");
				return { result: "profile_blob", data: btoa(String.fromCharCode(...bytes)), size: bytes.length };
			}
			case "net_default_set": {
				const networks = { ...profile.networks };
				if (req.network) networks["alice@example.com"] = req.network;
				else delete networks["alice@example.com"];
				profile = { ...profile, networks };
				return { result: "profile", profile: wire() };
			}
			case "update_policy":
			case "cred_add":
				// &sandbox=refused: the machine refuses changes, as for a connection without the rights.
				if (param("sandbox") === "refused") return { result: "error", message: "not allowed" };
				if (req.op === "update_policy" && req.change.change === "net_set") {
					const net = req.change.network;
					const w = this.states.get(m.id)?.workspaces.find((x) => x.id === req.workspace);
					if (w) w.policy = { ...w.policy, network: net };
					this.emit();
				}
				if (req.op === "update_policy" && (req.change.change === "grant" || req.change.change === "revoke")) {
					const { change, credential } = req.change;
					const w = this.states.get(m.id)?.workspaces.find((x) => x.id === req.workspace);
					if (w) w.policy = { ...w.policy, credentials: change === "grant" ? [...w.policy.credentials.filter((c) => c !== credential), credential] : w.policy.credentials.filter((c) => c !== credential) };
					this.emit();
				}
				return { result: "ok" };
			case "profile_update": {
				const c = req.change;
				const files = { ...profile.files };
				if (c.change === "put_files") Object.assign(files, c.files);
				if (c.change === "remove_file") delete files[c.path];
				const identities = { ...profile.identities };
				if (c.change === "set_identity") identities[c.user] = { name: c.name, email: c.email };
				if (c.change === "remove_identity") delete identities[c.user];
				const github = { ...profile.github };
				if (c.change === "set_github") c.login ? (github[c.user] = c.login) : delete github[c.user];
				const users = { ...profile.users };
				if (c.change === "set_user") users[c.email.trim().toLowerCase()] = c.role;
				if (c.change === "remove_user") delete users[c.email];
				let shares = profile.shares ?? [];
				if (c.change === "share" || c.change === "unshare") shares = shares.filter((x) => JSON.stringify(x.item) !== JSON.stringify(c.item));
				if (c.change === "share") shares = [...shares, { owner: "owner", item: c.item, with: c.with, edit: c.edit }];
				profile = { ...profile, files, identities, github, users, shares, ...(c.change === "git" ? { git_name: c.name, git_email: c.email } : {}), ...(c.change === "learn" ? { learn: c.on } : {}) };
				return { result: "profile", profile: wire() };
			}
			case "resize_plan":
			case "resize": {
				const w = this.states.get(m.id)?.workspaces.find((x) => x.id === req.workspace);
				if (!w) return { result: "error", message: `no workspace ${req.workspace}` };
				const plan = demoPlan(this.states.get(m.id)!, w, req.resize);
				if (req.op === "resize_plan") return { result: "resize_plan", plan };
				if (plan.refused) return { result: "error", message: plan.refused };
				w.policy = { ...w.policy, cpus: plan.target.cpus, memory_mib: plan.target.memory_mib, disk_mib: plan.target.disk_mib };
				if (plan.how === "restart") {
					BOOT_MAX.delete(w.id);
					w.state = "restarting";
					w.detail = "restarting with the new sizes";
					setTimeout(() => {
						w.state = "running";
						w.detail = null;
						this.emit();
					}, 1600);
				}
				this.emit();
				return { result: "resize_plan", plan };
			}
			case "file_upload":
				// &upload=big: this machine takes files up to 1 MB, to see the refusal.
				if (req.size > (param("upload") === "big" ? 1 : 50) * 1024 * 1024) return { result: "error", message: `the file is ${Math.ceil(req.size / 1048576)} MB; this machine takes files up to ${param("upload") === "big" ? 1 : 50} MB` };
				await new Promise((r) => setTimeout(r, 250));
				return { result: "ok" };
			case "file_place": {
				const at = Date.now();
				return { result: "placed", paths: req.files.map((f) => `/workspace/.dine/uploads/${at}-${f.name.replace(/[^A-Za-z0-9._-]+/g, "-")}`) };
			}
			case "new":
				// rack is full until idle sandboxes pause.
				if (m.id === "m-rack" && rackRefusal(this.states.get(m.id)!, 4 * GiB)) return { result: "error", message: rackRefusal(this.states.get(m.id)!, 4 * GiB)! };
				if (na === "fail") return { result: "error", message: `not enough free disk on ${m.name}: 1.2 GB left, a sandbox needs 4 GB. Remove an agent's sandbox there, or start on another machine.` };
				// The machine adds the files' paths to the prompt.
				return this.boot(m, req.files?.length ? { ...req, agent: { ...req.agent, prompt: `${req.agent.prompt ?? ""}\n\nAttached files:\n${req.files.map((f) => `/workspace/.dine/uploads/${Date.now()}-${f.name}`).join("\n")}`.trim() } } : req);
			case "add_agent": {
				const w = this.states.get(m.id)?.workspaces.find((x) => x.id === req.workspace);
				if (!w) return { result: "error", message: "no such sandbox" };
				const id = `${w.id}:${w.agents.length}`;
				w.agents.push(agent(id, req.agent.harness, req.agent.prompt, { state: "working" }, 0, null));
				this.emit();
				return { result: "created", agent: id };
			}
			case "set_delegate": {
				const w = this.states.get(m.id)?.workspaces.find((x) => x.id === req.workspace);
				if (w) {
					w.delegate = req.delegate;
					this.emit();
				}
				return { result: "ok" };
			}
			case "browser": {
				const w = this.states.get(m.id)?.workspaces.find((x) => x.id === req.workspace);
				if (w) setTimeout(() => {
					w.browser_port = req.on ? BROWSER_PORT : null;
					w.ports = [...w.ports.filter((p) => p !== BROWSER_PORT), ...(req.on ? [BROWSER_PORT] : [])];
					this.emit();
				}, 900);
				return { result: "ok" };
			}
			default:
				return { result: "ok" };
		}
	}

	private creds(): CredInfo[] {
		return [...DEMO_CREDS, ...demoSshKeys(), DEMO_GOOGLE, DEMO_GOOGLE_SEND, ...demoConnections()].map((c) => {
			const key = demoTags.has(c.id ?? "") ? c.id! : c.name;
			const label = demoLabels.get(c.id ?? "") ?? demoLabels.get(c.name);
			return { ...c, grant_by_default: demoDefaults.get(c.name) ?? false, ...(demoTags.get(key)?.length ? { tags: demoTags.get(key) } : {}), ...(label ? { label } : {}) };
		});
	}

	/** A new agent walks through the boot steps, then runs. */
	private boot(m: MachineInfo, req: Extract<Request, { op: "new" }>): Response {
		const s = this.states.get(m.id)!;
		const id = Math.random().toString(36).slice(2, 10).padEnd(8, "x");
		const name = req.projects[0]?.kind === "git" ? req.projects[0].url.split("/").pop()! : "work";
		const w = ws(id, [name], [{ id: `${id}:0`, harness: req.agent.harness, prompt: req.agent.prompt, status: { state: "starting" } }]);
		w.delegate = req.delegate ?? 0;
		w.state = "creating";
		w.detail = "creating the sandbox";
		if (req.network) w.policy = { ...w.policy, network: req.network };
		s.workspaces = [...s.workspaces, w];
		const h = req.agent.harness;
		const p = PRESETS.find((x) => x.id === (h.kind === "preset" ? h.id : h.kind));
		const install = p?.install === "on_demand" ? [`Installing ${p.name} ${p.version}`, "starting the agent"] : [];
		const steps = ["booting the sandbox", `preparing ${name}`, "starting the agent", ...install];
		// &newagent=bootfail: the clone fails after the sandbox boots.
		if (param("newagent") === "bootfail") {
			setTimeout(() => {
				w.detail = "booting the sandbox";
				this.emit();
			}, 900);
			setTimeout(() => {
				w.state = "failed";
				w.detail = `could not clone ${name}: the repository was not found, or the github credential cannot read it`;
				this.emit();
			}, 1800);
			this.emit();
			return { result: "created", agent: `${id}:0` } as Response;
		}
		steps.forEach((d, i) =>
			setTimeout(() => {
				w.detail = d;
				this.emit();
			}, 900 * (i + 1)),
		);
		setTimeout(() => {
			w.state = "running";
			w.detail = null;
			w.agents[0].status = { state: "working" };
			this.emit();
		}, 900 * (steps.length + 1) + 400);
		this.emit();
		return { result: "created", agent: `${id}:0` } as Response;
	}

	/** The voice stream: the demo's speech server (demo-voice.ts). */
	async voice(_m: MachineInfo, _dictate = false) {
		return demoVoiceTunnel();
	}

	async attach(m: MachineInfo, agent: string, cols: number) {
		// &term=connecting holds the terminal at its connecting state.
		if (new URLSearchParams(location.search).get("term") === "connecting") return new Promise<never>(() => {});
		// &term=dropped fails the link, for the disconnected state.
		if (new URLSearchParams(location.search).get("term") === "dropped") throw new Error(`The link to ${m.name} dropped. Check that it is online, then reconnect.`);
		const info = this.states.get(m.id)?.workspaces.flatMap((w) => w.agents).find((a) => a.id === agent);
		const status = info?.status;
		// Answered, the agent goes back to work: Working, doing what its run does next.
		return new DemoTerm(cols, status?.state === "exited" ? status.code : null, () => {
			if (!info || info.status.state !== "needs_input") return;
			info.status = { state: "working" };
			info.activity = "Running make migrate ENV=staging";
			info.since = Date.now();
			this.emit();
		}, browserModel());
	}
	/** &preview=fail (or lan-fail): every page fails to open, as when the server stopped answering.
	 * &preview=unreachable (or lan-unreachable): the machine cannot be reached. */
	async previewLink(m: MachineInfo, w: string, port: number): Promise<string> {
		await new Promise((r) => setTimeout(r, 300));
		if (param("preview")?.includes("fail")) throw new Error(`nothing answered on port ${port} in the sandbox`);
		if (param("preview")?.includes("unreachable")) throw new Error(`could not reach ${m.name}`);
		return `https://${port}-${w}.preview.example.net/__dine/open?t=0123456789abcdef`;
	}
	async openPreview(m: MachineInfo, w: string, port: number, _go: (url: string) => void) {
		await this.previewLink(m, w, port);
	}
	async tunnel(): Promise<never> {
		throw new Error("the demo has no tunnels");
	}
	async chrome(m: MachineInfo, workspace: string): Promise<ChromeLink> {
		const w = this.states.get(m.id)?.workspaces.find((x) => x.id === workspace);
		return new DemoChrome(w?.port_info ?? []);
	}
}

const param = (name: string) => new URLSearchParams(location.search).get(name);
// Read when the app loads, before it moves to another address.
const MANY_REPOS = typeof location !== "undefined" && param("repos") === "many";
/** &pairing=1: a new device scans Add a device's QR code (docs/pairing.md). */
const PAIRING = typeof location !== "undefined" && param("pairing") === "1";
const SILENT_PAIR = typeof location !== "undefined" && param("pair") === "silent";
const DEMO_PAIRING = { name: "iPhone app", key: "9c4e7a12b3f5d6e8091a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d5e6f7a", user_code: "LMNPQRST", age_secs: 12, expires_secs: 588 };
/** &osc52=1: the demo agent copies once its transcript ends; &osc52=select: on each mouse release. */
const OSC52 = typeof location !== "undefined" ? param("osc52") : null;
/** &share=1: a skill someone shares with you. */
const SHARE = typeof location !== "undefined" && param("share") === "1";

/** A stand-in for the sandbox's Chrome: it draws a plausible page for the address it is on. */
class DemoChrome implements ChromeLink {
	onClose: (() => void) | null = null;
	private handlers = new Map<string, (p: any) => void>();
	private url = "http://localhost:3000/checkout";
	private pages: PortInfo[];
	constructor(pages: PortInfo[]) {
		this.pages = pages;
	}

	on(method: string, h: (p: any) => void) {
		this.handlers.set(method, h);
	}
	close() {}

	private title(): string {
		const port = Number(new URL(this.url).port || 80);
		return this.pages.find((p) => p.port === port)?.title ?? new URL(this.url).host;
	}

	private frame() {
		const data = drawPage(this.title(), this.url);
		if (data) this.handlers.get("Page.screencastFrame")?.({ data, sessionId: 1, metadata: { deviceWidth: 1280, deviceHeight: 800 } });
	}

	async send(method: string, params: any = {}): Promise<any> {
		await new Promise((r) => setTimeout(r, 40));
		switch (method) {
			case "Page.startScreencast":
				setTimeout(() => this.frame(), 60);
				return {};
			case "Page.getNavigationHistory":
				return { currentIndex: 0, entries: [{ url: this.url }] };
			case "Runtime.evaluate":
				return { result: { value: this.title() } };
			case "Page.navigate":
				this.url = params.url;
				this.handlers.get("Page.frameNavigated")?.({ frame: { url: this.url } });
				this.frame();
				return {};
			default:
				return {};
		}
	}
}

/** A checkout page at 1280 by 800, as a base64 JPEG like a screencast frame. */
function drawPage(title: string, url: string): string | null {
	const c = document.createElement("canvas");
	c.width = 1280;
	c.height = 800;
	const g = c.getContext("2d");
	if (!g) return null;
	const font = (w: number, px: number) => `${w} ${px}px system-ui, -apple-system, "Segoe UI", sans-serif`;
	const box = (x: number, y: number, w: number, h: number, fill: string, r = 10) => {
		g.fillStyle = fill;
		g.beginPath();
		g.roundRect(x, y, w, h, r);
		g.fill();
	};
	const text = (t: string, x: number, y: number, w: number, px: number, fill: string, align: CanvasTextAlign = "left") => {
		g.font = font(w, px);
		g.fillStyle = fill;
		g.textAlign = align;
		g.fillText(t, x, y);
	};
	g.fillStyle = "#fbfaf7";
	g.fillRect(0, 0, 1280, 800);
	g.fillStyle = "#1e2a24";
	g.fillRect(0, 0, 1280, 72);
	text("acme", 64, 46, 800, 26, "#f2e7c9");
	text("Shop     Orders     Help", 1216, 44, 500, 17, "#c9d3cc", "right");
	if (!url.includes(":3000")) {
		text(title, 64, 160, 700, 40, "#1e2a24");
		text(url.replace(/^https?:\/\//, ""), 64, 204, 400, 18, "#6b736d");
		for (let i = 0; i < 4; i++) box(64 + i * 292, 260, 268, 180, ["#e4ded0", "#dfe7e1", "#e7e0e6", "#dde3ea"][i]);
		return c.toDataURL("image/jpeg", 0.8).split(",")[1];
	}
	text("Your cart", 64, 150, 700, 40, "#1e2a24");
	text("3 items, ships in 2 days", 64, 186, 400, 18, "#6b736d");
	const items: [string, string, string, string][] = [
		["Linen apron", "Oat, one size", "$18.00", "#d9c9a8"],
		["Enamel mug", "Forest green, 350 ml", "$12.00", "#5f7f6b"],
		["Tea towel set", "Set of two, striped", "$8.00", "#c8a48c"],
	];
	items.forEach(([name, detail, price, swatch], i) => {
		const y = 230 + i * 120;
		box(64, y, 720, 100, "#ffffff", 14);
		box(84, y + 14, 72, 72, swatch, 10);
		text(name, 180, y + 44, 700, 21, "#1e2a24");
		text(detail, 180, y + 72, 400, 17, "#6b736d");
		text(price, 760, y + 58, 700, 21, "#1e2a24", "right");
	});
	box(832, 230, 384, 340, "#ffffff", 14);
	text("Order summary", 860, 278, 700, 22, "#1e2a24");
	(
		[
			["Subtotal", "$38.00"],
			["Shipping", "$4.00"],
		] as const
	).forEach(([k, v], i) => {
		text(k, 860, 326 + i * 36, 400, 18, "#4b544e");
		text(v, 1188, 326 + i * 36, 500, 18, "#1e2a24", "right");
	});
	g.fillStyle = "#e5e1d8";
	g.fillRect(860, 384, 328, 1);
	text("Total", 860, 424, 700, 21, "#1e2a24");
	text("$42.00", 1188, 424, 800, 21, "#1e2a24", "right");
	box(860, 470, 328, 64, "#1e2a24", 12);
	text("Pay $42.00", 1024, 510, 700, 20, "#f2e7c9", "center");
	return c.toDataURL("image/jpeg", 0.8).split(",")[1];
}

/** One machine's network audit for the fleet Network page: a few sandboxes' calls this hour, or their refusals. */
function demoFleetNet(machine: string, sandboxes: string[], summary: boolean, now: number): NetPart {
	const hour = now - (now % 3_600_000);
	const seed = machine.length;
	// Each machine busier or quieter than the next, so the table is not three copies.
	const k = (n: number) => Math.round((n * seed) / 7);
	const row = (sandbox: string, host: string, requests: number, conns: number, dns: number, blocked: number, up: number, down: number, credentials?: string[]): NetSummaryRow => ({ hour_ms: hour, sandbox, owner: "owner", host, requests: k(requests), conns: k(conns), dns, blocked, up: k(up), down: k(down), ...(credentials ? { credentials } : {}) });
	const [a, b, c] = sandboxes;
	const rows = [
		...(a ? [row(a, "api.github.com", 14, 2, 1, 0, 18_200, 940_000, ["github"]), row(a, "registry.npmjs.org", 0, 31, 2, 0, 41_000, 23_800_000), row(a, "paste.example.net", 0, 0, 1, 2, 0, 0)] : []),
		...(b ? [row(b, "pypi.org", 0, 6, 1, 0, 3_400, 5_600_000), row(b, "api.anthropic.com", 22, 1, 1, 0, 410_000, 1_900_000, ["claude"]), row(b, "files.pythonhosted.org", 0, 9, 1, 0, 6_100, 48_000_000)] : []),
		...(c ? [row(c, "github.com", 0, 3, 1, 0, 9_800, 3_100_000), row(c, "telemetry.example.com", 0, 0, 1, 4, 0, 0)] : []),
	];
	const refused = (ago: number, sandbox: string, host: string, ip: string, reason: string, method?: string, path?: string) => ({ at_ms: now - ago, sandbox, owner: "owner", kind: "blocked", host, dst_ip: ip, dst_port: 443, ...(method ? { method, path } : {}), reason, by: "egress" }) as NetRecord;
	const records = [
		...(a ? [refused(1_900_000 + seed * 1000, a, "paste.example.net", "203.0.113.40", "not on this sandbox's allowlist", "POST", "/api/v1/paste"), refused(400_000 + seed * 1000, a, "paste.example.net", "203.0.113.40", "not on this sandbox's allowlist")] : []),
		...(c ? [refused(1_200_000, c, "telemetry.example.com", "198.51.100.7", "on the deny list")] : []),
	].sort((x, y) => x.at_ms - y.at_ms);
	// rack's writer fell behind once: the page says so.
	return { machine, records: summary ? [] : records, more: false, rows: summary ? rows : [], lost: machine === "rack" ? 3 : 0 };
}

/** One table row's calls for the Network page's details, as many of each kind as the row counts, spread over the time asked:
 * API requests, downloads, lookups and refusals. */
function demoHostCalls(row: NetSummaryRow, since: number, now: number, blockedOnly: boolean): NetRecord[] {
	const { host, sandbox } = row;
	const span = now - since;
	const ip = "203.0.113.20";
	const cred = row.credentials?.[0];
	const paths = host.includes("github") ? ["/repos/acme/web/pulls", "/repos/acme/web/commits", "/graphql", "/repos/acme/web/issues/12"] : ["/v1/messages", "/v1/messages", "/v1/messages/count_tokens", "/v1/messages"];
	// Spread n calls over the window, newest a little before now, in a fixed jitter so a reload looks the same.
	const when = (i: number, n: number, salt: number) => now - 20_000 - Math.round(((i + ((i * 7 + salt) % 5) / 10) / Math.max(n, 1)) * span * 0.95);
	const out: NetRecord[] = [];
	const base = (at_ms: number) => ({ at_ms, sandbox, owner: "owner" });
	for (let i = 0; i < row.blocked; i++) out.push({ ...base(when(i, row.blocked, 3)), kind: "blocked", host, dst_ip: ip, dst_port: 443, ...(i % 2 ? { method: "POST", path: "/api/v1/paste" } : {}), reason: host.startsWith("telemetry") ? "on the deny list" : "not on this sandbox's allowlist", by: "egress" } as NetRecord);
	if (blockedOnly) return out;
	for (let i = 0; i < row.requests; i++) out.push({ ...base(when(i, row.requests, 1)), kind: "http", conn: i, host, dst_ip: ip, dst_port: 443, method: i % 3 ? "GET" : "POST", path: paths[i % paths.length], status: i % 11 === 4 ? 429 : 200, up: 900 + i * 31, down: 12_000 + i * 970, dur_ms: 180 + (i % 9) * 95, ...(cred ? { credential: cred } : {}), via: "egress" } as NetRecord);
	for (let i = 0; i < row.conns; i++) {
		const at_ms = when(i, row.conns, 2);
		out.push({ ...base(at_ms), kind: "conn", id: i, phase: "close", proto: "tcp", dst_ip: ip, dst_port: 443, host, host_from: "sni", app: "tls", up: Math.round(row.up / row.conns), down: Math.round(row.down / row.conns), start_ms: at_ms - 2_000, dur_ms: 1_200 + (i % 7) * 400 } as NetRecord);
	}
	for (let i = 0; i < row.dns; i++) out.push({ ...base(when(i, row.dns, 4)), kind: "dns", qname: host, qtype: "A", rcode: "NOERROR", answers: [ip], dur_ms: 11 } as NetRecord);
	return out;
}

/** The one code a terminal waits with in the demo (/device?code=WXYZ-2345). */
const DEMO_DEVICE_CODE = "WXYZ-2345";

/** A made-up one-time code for a pack link. */
function demoCode(): string {
	const abc = "ABCDEFGHJKMNPQRSTUVWXYZ23456789";
	return Array.from({ length: 8 }, () => abc[Math.floor(Math.random() * abc.length)]).join("");
}

const SCENARIOS = ["agents", "empty", "offline", "broken", "signin", "states", "loading", "lan", "lan-offline"] as const;
const DEMO_KEY = "dine.demo";

/** The demo this tab shows: the one `?demo=` names, remembered for the tab, since moving around the app drops the
 * query and a reload must stay in the demo; null for a tab never opened as one. Storage that throws only loses the memory. */
export function demoScenario(search: string = location.search, tab: Pick<Storage, "getItem" | "setItem"> = sessionStorage): Scenario | null {
	const asked = new URLSearchParams(search).get("demo");
	if (asked !== null) {
		const s = SCENARIOS.find((x) => x === asked) ?? "agents";
		try {
			tab.setItem(DEMO_KEY, s);
		} catch {}
		return s;
	}
	try {
		const kept = tab.getItem(DEMO_KEY);
		return SCENARIOS.find((x) => x === kept) ?? null;
	} catch {
		return null;
	}
}

export function startDemo(s: Scenario): Dine {
	showDemoOwners();
	return new DemoDine(s) as unknown as Dine;
}
