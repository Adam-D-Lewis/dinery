// JSON shapes from crates/dine-proto. Keep in step with its serde attributes.
import type { Bare } from "./bare";
import type { Run, Schedule } from "./schedules-view";
import type { Attachment } from "./files";
import type { TermType } from "./terminal-type";

export type Harness = { kind: "claude" } | { kind: "codex" } | { kind: "preset"; id: string } | { kind: "command"; line: string };

/** A device waiting to be let in: the name it gave itself, its key and the code it shows (docs/pairing.md). */
export interface PairingInfo {
	name: string;
	key: string;
	user_code: string;
	age_secs: number;
	expires_secs: number;
}

/** An agent preset for the picker, from `presets`. Older machines lack the request. */
/** A model of the catalogue (`op: "models"`). */
export interface ModelEntry {
	id: string;
	name: string;
	context?: number | null;
	reasoning?: boolean;
	images?: boolean;
}

/** A provider of the catalogue: where its models are served, the key it needs, and the harnesses that run them. */
export interface ProviderInfo {
	/** The first half of a model's name: `fireworks` in `fireworks/accounts/...`. */
	id: string;
	name: string;
	api: "open_ai" | "anthropic" | "google";
	base_url: string;
	/** The variable its key is read from; absent when it needs none. */
	env?: string | null;
	/** The credential preset that makes such a key. */
	preset?: string | null;
	/** The asker's stored credentials that fit it. */
	credentials: string[];
	source: "builtin" | "added" | "pi_models";
	/** The harnesses that run its models, the one a start picks first. */
	harnesses: string[];
	/** Why its models cannot be used from this machine. */
	unavailable?: string | null;
	models: ModelEntry[];
}

export interface PresetInfo {
	id: string;
	name: string;
	vendor: string;
	install: "baked" | "on_demand";
	/** Why installing it is a risk, for presets installed on demand. */
	warning: string | null;
	/** The vault credential preset it signs in with. */
	credential: string | null;
	/** Every credential kind it signs in with, preferred first; absent from an older machine. */
	sign_ins?: string[];
	status: "hooks" | "osc" | "activity";
	browser: boolean;
	resume: boolean;
	/** False: it starts without a prompt; type it into its terminal. */
	prompt: boolean;
	ready: boolean;
	not_ready: string | null;
}

export type AgentStatus =
	| { state: "starting" }
	| { state: "working" }
	| { state: "idle" }
	| { state: "needs_input" }
	| { state: "exited"; code: number };

export type SandboxState = "creating" | "running" | "restarting" | "stopped" | "failed";

export interface AgentInfo {
	id: string;
	harness: Harness;
	prompt: string | null;
	/** The name its owner gave it (rename_agent), listed in place of its first message; absent: none. */
	name?: string;
	status: AgentStatus;
	/** The last line of text the agent's terminal shows; absent from older machines. */
	activity?: string | null;
	/** When the current status began, in Unix milliseconds; absent from older machines. */
	since?: number | null;
	/** Someone stopped it: its exit is no failure. Absent from older machines. */
	stopped?: boolean;
	/** The email of the person who started it. */
	started_by?: string;
	/** Why it needs someone: it kept crashing, and Recover starts it again. */
	note?: string | null;
	/** Since when dine's watchdog has seen no progress while it reports working, in Unix ms. */
	stalled_since?: number | null;
	/** Why it is stalled: "no progress for 12 minutes; tool `sleep 600` running". */
	stalled_why?: string | null;
	/** Since when dine cannot see its program: shown as checking, never as a crash. */
	unseen_since?: number | null;
	/** Finished work its sandbox holds on no remote while it is idle; absent when none. */
	unpushed?: string | null;
	/** When dine last found something new left unpushed, in Unix ms. */
	unpushed_at?: number | null;
	/** Its last turn was cut short and it waits: why, and what "Ask it to continue" sends. dine types nothing on its own. */
	cut_short?: { why: string; prompt: string; at_ms: number } | null;
	/** The model it runs on when one was chosen: `provider/model`, or the agent's own name for it. */
	model?: string | null;
}

/** A message queued for an agent: typed in once it is ready, read once its turn starts. */
export interface AgentMessage {
	id: number;
	text: string;
	from: string;
	queued_ms: number;
	not_before_ms?: number | null;
	delivered_ms?: number | null;
	read_ms?: number | null;
}

/** One reading of a sandbox's CPU and memory; absent fields were not measured. A summarized point (`step_ms` > 0)
 * carries its bucket's averages in `memory_mib` and `cpu_milli`, and its highest in the `_max_` fields. */
export interface Vitals {
	at_ms: number;
	memory_mib?: number;
	/** The guest's memory size at the time: what it can use before Linux kills a program. */
	memory_limit_mib?: number;
	/** Thousandths of a core. */
	cpu_milli?: number;
	memory_max_mib?: number;
	cpu_max_milli?: number;
}

/** Something that happened to a sandbox, kept for its whole life. */
export interface VitalsEvent {
	at_ms: number;
	kind: "oom" | "start" | "stop" | "resize";
	/** The program killed, for an OOM. */
	process?: string;
	/** The memory size after a resize. */
	memory_limit_mib?: number;
}

/** The guest kernel's last kill of a process for want of memory. */
export interface OomEvent {
	at_ms: number;
	process: string;
	memory_mib: number;
	/** What dine grew the sandbox to after, under the machine's auto-grow ceiling. */
	grown_to_mib?: number;
}

/** One saved state of a project's files. */
export interface CheckpointInfo {
	project: string;
	id: string;
	at_ms: number;
	branch?: string;
}

export interface WorkspaceInfo {
	id: string;
	name: string;
	/** The name its owner gave its group on the Agents page (rename_group), in place of its repositories or folder; absent: none. */
	group?: string;
	/** Its owner's orchestrator, which the chat talks to (docs/design/orchestrator.md); absent: not one. */
	orchestrator?: boolean;
	state: SandboxState;
	detail: string | null;
	projects: string[];
	agents: AgentInfo[];
	/** The email of the person it belongs to; absent: no one person's (a device, the CLI or the machine started it), so none of a person's own credentials. */
	owner?: string;
	ports: number[];
	/** What each port serves; absent from older machines. The title is text the page chose. */
	port_info?: PortInfo[];
	policy: Policy;
	browser_port: number | null;
	/** The machine answers resize_plan and resize; absent from older machines. */
	resize?: boolean;
	/** The checked-out branch of each project, or the short commit when detached; absent from older machines. */
	branches?: Record<string, string>;
	/** The GitHub repository ("owner/name") each project was cloned from; absent from older machines. */
	repos?: Record<string, string>;
	/** The agent that started this sandbox with `dine new` inside its own; absent when a person did. */
	parent?: { machine: string; agent: string; depth: number };
	/** It runs with older credential rules than its machine gives sandboxes now, and restarts to pick them up once its agents are idle; absent when it has them. */
	new_rules?: boolean;
	/** What its restart for new rules waits for now, when something holds it back. */
	new_rules_wait?: string;
	/** Levels of agents its agents may start with `dine`: 0 (or absent) none, 1 children, 2 children that start their own. */
	delegate?: number;
	/** The last out-of-memory kill in the sandbox; absent when none, or from older machines. */
	oom?: OomEvent;
	/** Its latest CPU and memory reading; absent from older machines. */
	vitals?: Vitals;
	/** A Chrome profile sign-in: the profile's name. Not an agent: the list leaves it out. */
	signin?: string;
	/** The Chrome profiles its Chromes start on, by name: the first on browser_port. */
	browser_profiles?: string[];
	/** What it holds of the machine's memory; absent from older machines. */
	memory?: SandboxMemory;
	/** dine paused it to give its memory back (its state is "stopped"); it resumes on its own on the next message, terminal attach, schedule or API call. */
	paused?: Paused;
	/** It could be paused now: running, no agent working or waiting for input, no terminal attached. */
	pausable?: boolean;
	/** A bare sandbox: none of the owner's agent profile, its output untrusted (bare.ts). Absent: the full profile. */
	bare?: Bare | null;
}

/** A sandbox's share of its machine's memory. */
export interface SandboxMemory {
	/** What admission counts it as holding: its working set plus headroom, or its full limit until measured. 0 when not running. */
	reserved_mib: number;
	/** What it uses now; null when not measured. */
	used_mib: number | null;
	/** The most it may use: its size plus the VM's own. */
	limit_mib: number;
}

export interface Paused {
	at_ms: number;
	why: "idle" | "memory" | "asked";
}

export interface PortInfo {
	port: number;
	title: string | null;
	kind: "http" | "other";
}

/** Which hosts a sandbox can reach. allowlist: only `allow` (and its credentials' hosts); else the public internet minus `deny`, plus `allow`. */
export interface Network {
	allowlist: boolean;
	allow: string[];
	deny: string[];
}

export interface Policy {
	network: Network;
	credentials: string[];
	mounts: { host: string; guest: string; read_only: boolean }[];
	cpus: number;
	memory_mib: number;
	/** The root disk's size; null or absent: the size it was made with. */
	disk_mib?: number | null;
	/** Credentials granted with approval: nothing of them reaches the sandbox. */
	ask?: string[];
}

/** Sizes to change; null leaves one as it is. */
export interface Resize {
	cpus: number | null;
	memory_mib: number | null;
	disk_mib: number | null;
}

/** A sandbox's sizes. disk_mib is null where sandboxes have no disk size (gVisor). */
export interface Resources {
	cpus: number;
	memory_mib: number;
	disk_mib: number | null;
}

export type ResizeHow = "unchanged" | "live" | "restart" | "next_start";

export interface Capacity {
	cpus: number;
	memory_mib: number;
	memory_free_mib: number;
	/** Guest memory one sandbox may reach with the others' (`others_memory_mib`): what the host backs less the reserve and its VM's own. CPUs: the machine's times its overcommit ratio. */
	memory_limit_mib: number;
	cpus_limit: number;
	disk_free_mib: number;
	/** The machine's other running sandboxes, and the CPUs and memory they hold. */
	others: number;
	others_cpus: number;
	others_memory_mib: number;
}

/** What a resize would do, from the machine, before anything changes. */
export interface ResizePlan {
	current: Resources;
	target: Resources;
	how: ResizeHow;
	why: string | null;
	refused: string | null;
	warnings: string[];
	capacity: Capacity;
	min: Resources;
	max: Resources;
	memory_used_mib: number | null;
	/** The most CPUs and memory a change reaches live; past it the sandbox restarts. */
	live_max?: Resources | null;
}

export type PolicyChange =
	| { change: "net_allow"; host: string }
	| { change: "net_deny"; host: string }
	| { change: "net_only"; hosts: string[] }
	| { change: "net_reset" }
	| { change: "net_set"; network: Network }
	| { change: "grant"; credential: string }
	| { change: "revoke"; credential: string }
	| { change: "mount"; host: string; guest: string; read_only: boolean }
	| { change: "unmount"; guest: string }
	| { change: "resources"; cpus: number | null; memory_mib: number | null };

/** How a device's request reached a machine: through the relay, directly from a private or a public address, or the CLI at the machine. */
export type Via = "relay" | "lan" | "direct" | "local";

/** A device's last request: when, the machine it reached (by id) and how. */
export interface LastUsed {
	at_ms: number;
	machine: string;
	via: Via;
}

/** A device of the fleet (`devices`); `last_used` only for those who may see it. */
export interface DeviceInfo {
	id: string;
	name: string;
	gateway?: boolean;
	last_used?: LastUsed;
}

export interface MachineInfo {
	id: string;
	name: string;
	relay: string;
}

export type ProjectSource = { kind: "git"; url: string; branch?: string } | { kind: "empty"; name: string };

export type Request =
	| { op: "new"; projects: ProjectSource[]; agent: { harness: Harness; prompt: string | null }; credentials?: string[]; files?: Attachment[]; network?: Network; delegate?: number; browser_profiles?: string[]; bare?: Bare; model?: string; instructions?: string; size?: { cpus: number | null; memory_mib: number | null }; github?: GithubAsk }
	| { op: "chrome_profile_list" }
	| { op: "chrome_profile_import"; name: string; archive: string }
	| { op: "chrome_profile_set"; profile: string; rename?: string; read_only?: boolean }
	| { op: "chrome_profile_remove"; profile: string }
	| { op: "chrome_profile_sign_in"; name: string; update?: boolean }
	| { op: "chrome_profile_save"; workspace: string }
	| { op: "file_upload"; sha256: string; size: number; offset: number; data: string }
	| { op: "file_place"; workspace: string; files: Attachment[] }
	| { op: "set_delegate"; workspace: string; delegate: number }
	| { op: "update_policy"; workspace: string; change: PolicyChange }
	| { op: "resize_plan"; workspace: string; resize: Resize }
	| { op: "resize"; workspace: string; resize: Resize }
	| { op: "cred_add"; name: string; env: string; hosts: string[]; value?: string; headers: string[] }
	| { op: "presets" }
	/** The fleet's model catalogue as this machine sees it (docs/design/models.md). */
	| { op: "models" }
	/** Moves a running agent to another model on its own conversation; `grant` names the credential it needs and the sandbox lacks. */
	| { op: "set_model"; agent: string; model: string; grant?: string }
	/** One of the owner's providers, kept with the fleet's Pi models. */
	| { op: "provider_save"; provider: { id: string; name: string; api: "open_ai" | "anthropic"; base_url: string; env?: string; models: { id: string; name: string }[] } }
	| { op: "provider_delete"; id: string }
	/** A provider's GET /models, with the credential holding `env` only when the base URL is on its hosts. */
	| { op: "provider_models"; base_url: string; env?: string }
	| { op: "cred_list" }
	| { op: "github_repos"; credential?: string; refresh?: boolean; name?: string }
	| { op: "github_feed"; refresh?: boolean }
	| { op: "github_pull"; credential: string; repo: string; number: number; seen?: boolean }
	| { op: "cred_remove"; name: string }
	| { op: "cred_check"; name: string }
	| { op: "cred_default"; name: string; on: boolean }
	| { op: "cred_tags"; name: string; tags: string[] }
	| { op: "cred_rename"; name: string; label?: string }
	| { op: "cred_set_value"; name: string; value: string }
	| { op: "kube_add"; name?: string; kubeconfig: string; context?: string; namespaces: string[]; read_only: boolean }
	| { op: "kube_limits"; name: string; namespaces: string[]; read_only: boolean }
	| { op: "db_add"; name: string; engine: string; host: string; port: number; database: string; user: string; password: string; network: string; sslmode: string; tls_name?: string; ca?: string; read_only: boolean; statement_timeout_ms?: number; tags: string[] }
	| { op: "db_guard"; name: string; read_only: boolean; statement_timeout_ms?: number }
	| { op: "db_test"; name: string }
	| { op: "ssh_key_add"; name: string; label: string; private_key?: string; passphrase?: string; hosts: string[] }
	| { op: "ssh_key_hosts"; name: string; hosts: string[] }
	| { op: "ssh_key_pin"; name: string; host: string; port: number; keys: string[]; from?: string }
	| { op: "ssh_key_unpin"; name: string; host: string; port: number }
	| { op: "ssh_use_list"; key?: string }
	| { op: "cloud_add"; name?: string; spec: CloudSpec; secret: string }
	| { op: "sandbox_audit"; workspace: string }
	| { op: "net_audit"; query: NetQuery; summary: boolean; fleet: boolean }
	| { op: "push_key" }
	| { op: "browser"; workspace: string; on: boolean }
	| { op: "push_subscribe"; endpoint: string; p256dh: string; auth: string }
	| { op: "add_project"; workspace: string; source: ProjectSource }
	| { op: "remove_project"; workspace: string; name: string }
	| { op: "add_agent"; workspace: string; agent: { harness: Harness; prompt: string | null } }
	| { op: "list" }
	| { op: "stop"; workspace: string }
	| { op: "start"; workspace: string }
	| { op: "pause"; workspace: string }
	| { op: "remove"; workspace: string; force?: boolean }
	| { op: "stop_agent"; agent: string }
	| { op: "remove_agent"; agent: string }
	| { op: "fleet" }
	| { op: "devices" }
	| { op: "conflict_list" }
	| { op: "conflict_dismiss"; id: number }
	| { op: "control_plane_status" }
	| { op: "revoke"; id: string }
	| { op: "rename_machine"; machine: string; name: string }
	| { op: "rename_agent"; agent: string; name: string | null }
	| { op: "rename_group"; workspace: string; name: string | null }
	| { op: "machine_settings_get" }
	| { op: "propose"; text: string; catalog: import("./intent").Catalog; stream?: boolean }
	| { op: "machine_settings_set"; settings: MachineSettings }
	| { op: "update_status" }
	| { op: "update_pause"; paused: boolean }
	| { op: "update_now" }
	| { op: "watch"; usage?: boolean }
	/** Without `from_ms`: the last 15 minutes of raw readings. With it: that range, summarized to at most `max_points` (default 1000). */
	| { op: "vitals"; workspace: string; from_ms?: number; to_ms?: number; max_points?: number }
	| { op: "attach"; agent: string }
	| { op: "tunnel"; workspace: string; port: number }
	| { op: "grant_preview"; workspace: string; port: number; key: string; ttl_secs: number | null }
	| { op: "lan_preview"; workspace: string; port: number }
	| { op: "changes"; workspace: string }
	| { op: "diff"; workspace: string; project: string; path: string }
	| { op: "profile_get" }
	| { op: "me" }
	| { op: "avatar" }
	| { op: "user_avatar"; email: string }
	| { op: "profile_blob"; sha256: string; offset: number }
	| { op: "profile_update"; change: ProfileChange }
	| { op: "schedule_list" }
	| { op: "schedule_save"; schedule: Schedule }
	| { op: "schedule_delete"; id: string }
	| { op: "schedule_pause"; id: string; paused: boolean }
	| { op: "schedule_run_now"; id: string }
	| { op: "notify_get" }
	| { op: "notify_set"; prefs: NotifyPrefs }
	| { op: "net_default_set"; network: Network | null }
	| { op: "smtp_set"; smtp: Smtp | null; password?: string }
	| { op: "smtp_test" }
	| { op: "inbox" }
	| { op: "inbox_read"; ids: string[] }
	| { op: "recover"; workspace: string }
	| { op: "send_message"; agent: string; text: string; now?: boolean }
	/** Sends Esc to the agent's terminal, as its owner would: no prompt is typed. */
	| { op: "interrupt"; agent: string }
	| { op: "voice_get" }
	| { op: "voice_set"; settings: VoiceSettings | null }
	| { op: "voice_check" }
	| { op: "voice_stream"; dictate?: boolean }
	| { op: "voice_voices" }
	| { op: "voice_prefs_set"; prefs: VoicePrefs }
	| { op: "voice_preview"; voice: string }
	| { op: "agent_answer"; agent: string; since_ms: number }
	| { op: "messages"; agent: string }
	| { op: "checkpoints"; workspace: string }
	| { op: "failure_log"; workspace: string }
	| { op: "restore_checkpoint"; workspace: string; project: string; checkpoint: string }
	| { op: "files_archive"; workspace: string; offset: number }
	| { op: "work_pack"; workspace: string; project?: string; offset: number }
	// Over a WebSocket, to the gateway machine itself (never forwarded): a one-time link to a sandbox's pack,
	// and a terminal's request to send its work here, looked up and approved or denied by its code.
	| { op: "pack_link"; machine: string; workspace: string; project?: string }
	| { op: "device_lookup"; user_code: string }
	| { op: "device_decide"; user_code: string; approve: boolean; machine?: string; credentials?: boolean }
	// docs/pairing.md: a device not in the fleet asks on the pair ALPN; a signed-in one lets it in.
	| { op: "pair_start"; name: string }
	| { op: "pair_poll"; device_code: string }
	| { op: "pair_redeem"; token: string; name: string }
	| { op: "pair_lookup"; code: string }
	| { op: "pair_decide"; code: string; approve: boolean; key?: string }
	| { op: "pair_invite" }
	| { op: "pair_invite_status"; token: string }
	| { op: "agent_def_list" }
	| { op: "artifact_list" }
	| { op: "artifact_get"; id: string }
		| { op: "artifact_read"; id: string; path?: string; offset: number; version?: string }
	| { op: "artifact_delete"; id: string }
	| { op: "transcript_list"; query?: string; before?: [number, string] }
	| { op: "transcript_get"; workspace: string }
	| { op: "transcript_read"; workspace: string; name: string; offset: number }
	| { op: "transcript_delete"; workspace: string }
	| { op: "call_list" }
	| { op: "approval_list" }
	| { op: "approval_decide"; id: string; approve: boolean }
	| { op: "call_decide"; id: string; approve: boolean }
	| { op: "call_hang_up"; id: string }
	| { op: "call_limits_set"; limits: CallLimits }
	| { op: "call_connect"; key: string }
	| { op: "call_disconnect" }
	| { op: "chat_start"; harness: Harness; credential?: string }
	| { op: "chat_get"; after: number; wait_ms: number | null }
	| { op: "chat_send"; text: string }
	| { op: "chat_decide"; id: number; approve: boolean }
	| { op: "chat_outcome"; id: number; ok: boolean; text: string }
	| { op: "agent_def_save"; def: AgentDef }
	| { op: "agent_def_remove"; id: string }
	| { op: "agent_def_start"; id: string; prompt?: string; files?: Attachment[] }
	| { op: "cred_add_oauth"; name: string; env: string; hosts: string[]; client_id: string; client_secret: string; refresh_token: string; token_url: string }
	| { op: "connector_list" }
	| { op: "connector_client_set"; provider: string; client?: string; label?: string; client_id: string; client_secret?: string; redirect_uri: string }
	| { op: "connector_client_rename"; provider: string; client: string; label: string }
	| { op: "connector_client_remove"; provider: string; client?: string }
	| { op: "connect_begin"; provider: string; client?: string; scopes: string[]; redirect_uri: string; reconnect?: string; account?: string }
	| { op: "github_app_begin"; redirect_uri: string; org?: string }
	| { op: "github_installed"; installation_id: number }
	| { op: "aws_connect_begin"; region: string; policies: string[] }
	| { op: "aws_connect_status"; id: string }
	| { op: "gcp_connect_begin"; project_id: string; preset?: string; roles?: string[]; client?: string; redirect_uri: string; tags?: string[] }
	| { op: "gcp_connect_status"; id: string }
	| { op: "azure_app_set"; client_id: string; label?: string; redirect_uri: string }
	| { op: "azure_app_list" }
	| { op: "azure_setup_begin"; permission: "create" | "all"; tenant?: string; label?: string; redirect_uri: string }
	| { op: "azure_setup_status"; id: string }
	| { op: "azure_setup_cancel"; id: string }
	| { op: "azure_app_remove"; id: string }
	| { op: "azure_connect_begin"; app?: string; tenant?: string; redirect_uri?: string; remove?: string }
	| { op: "azure_connect_status"; id: string }
	| { op: "azure_connect_finish"; id: string; scope: string; role: string; resources?: string[]; label?: string; tags?: string[] }
	| { op: "token_connect"; provider: string; scope: string; token: string; label?: string; tags?: string[] }
	| { op: "connect_finish"; state: string; code?: string; error?: string }
	/** Begins a ChatGPT (Codex) sign-in through OpenAI's token sharing; `reconnect` signs a connection in again with its own client. Answered `connect_start`. */
	| { op: "chatgpt_connect_begin"; reconnect?: string }
	/** Finishes it with the address OpenAI sent the browser back to (on 127.0.0.1). Answered `connected`. */
	| { op: "chatgpt_connect_finish"; callback: string }
	| { op: "connection_rename"; credential: string; label?: string };

export type Response =
	| { result: "ok" }
	| { result: "error"; message: string }
	| { result: "message_queued"; id: number }
	| { result: "messages"; messages: AgentMessage[] }
	| { result: "created"; agent: string; notes?: string[] }
	| { result: "workspaces"; workspaces: WorkspaceInfo[] }
	/** The last 15 minutes of a sandbox's readings, oldest first, and when out-of-memory kills happened in them (Unix ms). */
	| {
			result: "vitals";
			workspace: string;
			every_ms: number;
			/** 0: raw readings; else each point summarizes this long. Absent from machines that only keep 15 minutes. */
			step_ms?: number;
			samples: Vitals[];
			ooms: number[];
			events?: VitalsEvent[];
			/** The earliest reading the machine keeps: where "all" starts. */
			kept_from_ms?: number;
	  }
	| { result: "fleet"; machines: MachineInfo[]; clients: { id: string; name: string }[]; relay?: string; control_plane?: string }
	| { result: "devices"; devices: DeviceInfo[]; last_used_shown: boolean }
	| { result: "conflicts"; conflicts: ImportConflict[] }
	| { result: "control_plane_status"; status: ControlPlaneStatus }
	| { result: "granted"; expires: number }
	| { result: "lan_preview"; url: string }
	| { result: "pack_link"; url: string; expires_secs: number }
	| { result: "pair_started"; device_code: string; user_code: string; expires_secs: number; interval_secs: number }
	| { result: "pair_status"; status: string }
	| { result: "pairing"; pairing: PairingInfo }
	| { result: "pair_invited"; token: string; expires_secs: number }
	| { result: "pair_invite_status"; pairing?: PairingInfo }
	| { result: "device_request"; user_code: string; folder: string; branch: string; prompt?: string; github?: string; from: string; age_secs: number; expires_secs: number }
	| { result: "profile"; profile: Profile; /** The largest file this dined takes, in bytes. Absent from a dined before it said. */ max_file?: number }
	| { result: "me"; email: string | null; role: Role }
	| { result: "avatar"; login: string | null; image: string | null; source?: "sign_in" | "github" | null }
	| { result: "profile_blob"; data: string; size: number }
	| { result: "changes"; projects: ProjectChanges[] }
	| { result: "diff"; text: string }
	| { result: "push_key"; key: string; subscriptions: number }
	| { result: "credentials"; credentials: CredInfo[] }
	| { result: "connectors"; providers: ProviderStatus[]; token_providers?: TokenProvider[]; github_app?: GithubAppInfo | null }
	| { result: "github_app_form"; action: string; manifest: string }
	| { result: "aws_connect_start"; id: string; url: string }
	| { result: "aws_connect_upload"; id: string; template: string; console_url: string }
	| { result: "aws_connect_state"; state: "waiting" | "connected" | "failed"; message?: string; credential?: CredInfo }
	| { result: "gcp_connect_start"; id: string; url: string }
	| { result: "cloud_connecting"; id: string }
	| { result: "cloud_connect_state"; state: "consent" | "working" | "connected" | "failed"; message?: string; steps?: string[]; cleanup?: string[]; credential?: CredInfo }
	| { result: "azure_apps"; apps: AzureAppInfo[] }
	| ({ result: "azure_setup_start" } & AzureSetupStart)
	| { result: "azure_setup_state"; id: string; state: "waiting" | "done" | "cancelled" | "failed"; message?: string; tenant?: string; account?: string; app?: AzureAppInfo }
	| { result: "azure_connect_start"; id: string; url: string }
	| { result: "azure_connect_state"; id: string; state: "signin" | "choose" | "connected" | "removed" | "failed"; message?: string; tenant?: string; account?: string; subscriptions?: AzureSubscription[]; roles?: AzureRole[]; credential?: CredInfo }
	| { result: "connect_start"; url: string }
	| { result: "connected"; credential: CredInfo }
	| { result: "machine_settings"; settings: MachineSettings }
	/** One step of a streamed `propose`, before its `proposal` or `error`. */
	| { result: "propose_step"; step: ProposeStep }
	/** The model's proposed action, unchecked: `intent.proposalOf` checks it. */
	| { result: "proposal"; action: unknown; model: string }
	| { result: "update"; status: UpdateStatus }
	| { result: "repos"; repos: RepoInfo[]; loading?: boolean }
	| { result: "github_feed"; accounts: GhAccount[] }
	| { result: "github_pull"; pull: GhPull }
	| { result: "presets"; presets: PresetInfo[] }
	| { result: "models"; providers: ProviderInfo[]; default_model?: string | null }
	| { result: "provider_models"; models: ModelEntry[] }
	| { result: "resize_plan"; plan: ResizePlan }
	| { result: "placed"; paths: string[] }
	| { result: "schedules"; schedules: Schedule[]; runs: Run[]; next: Record<string, number | null> }
	| { result: "notify"; settings: NotifySettings }
	| { result: "voice"; voice: VoiceStatus }
	| { result: "voice_check"; check: VoiceCheck }
	| { result: "voice_voices"; voices: VoiceInfo[] }
	| { result: "voice_preview"; audio: string }
	| { result: "agent_answer"; text: string | null }
	| { result: "inbox"; items: InboxItem[] }
	| { result: "checkpoints"; checkpoints: CheckpointInfo[] }
	| { result: "failure_log"; log: string | null }
	| { result: "audit"; entries: AuditEntry[] }
	| { result: "net_audit"; parts: NetPart[] }
	| { result: "db_tested"; report: DbTest }
	| { result: "ssh_key"; key: CredInfo }
	| { result: "ssh_uses"; uses: SshUse[] }
	| { result: "agent_defs"; defs: AgentDef[]; warnings: Record<string, Warning[]>; runs: Run[] }
	| { result: "artifacts"; artifacts: Artifact[] }
	| { result: "transcripts"; transcripts: Transcript[]; more?: boolean }
	| { result: "transcript"; transcript: Transcript }
	| { result: "transcript_bytes"; data: string; size: number }
	| { result: "calls"; calls: Call[]; settings?: CallSettings }
	| { result: "call"; call: Call }
	| { result: "approvals"; approvals: Approval[] }
	| { result: "approval"; approval: Approval }
	| { result: "chat"; items: ChatItem[]; rev: number; orchestrator?: Orchestrator }
	| { result: "chat_proposal"; proposal?: Proposal }
	| { result: "artifact"; artifact: Artifact; body: string }
		| { result: "artifact_bytes"; data: string; size: number; version: string; media?: string }
	| { result: "chrome_profiles"; profiles: ChromeProfile[]; uses: ProfileUse[] }
	| { result: "chrome_profile_saved"; profile: ChromeProfile };

/** A person's Chrome profile: their sign-ins, which an agent's Chrome may start on (dine_proto::browser::ChromeProfile). Never its cookies. */
export interface ChromeProfile {
	id: string;
	name: string;
	owner?: string;
	/** An agent's changes (refreshed cookies) are not kept. */
	read_only: boolean;
	/** Sites it holds a usable cookie for. */
	sites: string[];
	cookies: number;
	/** Cookies sealed by the keychain of the computer they were imported from: no sandbox can use them. */
	locked_cookies: number;
	size: number;
	created_ms: number;
	updated_ms: number;
}

/** One time a sandbox's Chrome had a profile (dine_proto::browser::ProfileUse). */
export interface ProfileUse {
	/** The profile's id. */
	profile: string;
	workspace: string;
	/** The machine's name. */
	machine: string;
	/** The agent, or "Sign-in". */
	agent: string;
	started_by?: string;
	started_ms: number;
	ended_ms?: number;
	saved: boolean;
}

/** A workspace's conversation, kept on the control plane after its sandbox is deleted (dine_proto::transcripts::Transcript). */
export interface Transcript {
	meta: TranscriptMeta;
	created_ms: number;
	updated_ms: number;
	deleted_ms?: number;
	logs: { name: string; size: number }[];
}

export interface TranscriptMeta {
	workspace: string;
	name: string;
	owner?: string;
	machine: string;
	machine_name: string;
	projects: { name: string; repo?: string; branch?: string }[];
	/** The names of the credentials it held, never their values. */
	credentials: string[];
	agents: TranscriptAgent[];
	artifacts: { id: string; title: string }[];
	not_kept?: string[];
}

export interface TranscriptAgent {
	index: number;
	/** claude, codex, a preset's id, or command. */
	harness: string;
	title: string;
	prompt?: string;
	started_by?: string;
	session_id?: string;
	messages: AgentMessage[];
	final_report?: string;
	no_log?: boolean;
}

/** One entry of an agent's chat (dine_proto::transcripts::Entry). */
export interface ChatEntry {
	at?: number;
	role: "user" | "assistant" | "system";
	kind: "text" | "thinking" | "tool" | "result";
	text: string;
	tool?: string;
}

/** A document an agent published (dine_proto::artifacts::Artifact). */
export interface Artifact {
	id: string;
	title: string;
	/** A PDF is only ever saved, never shown inside the app (docs/artifacts.md, Safe to open). */
	format: "markdown" | "html" | "image" | "pdf";
	/** The document's size, without its files. */
	size: number;
	created_ms: number;
	workspace: string;
	agent: string | null;
	/** The publishing agent's title then, kept after its sandbox is gone. */
	agent_title: string;
	owner: string | null;
	/** The run of a workflow or schedule its sandbox was started for. */
	run?: { schedule: string; run: string };
		/** A bare agent published it: its content is untrusted. */
	untrusted?: boolean;
	/** An image document's type. */
	media?: string;
	/** The images a Markdown or HTML document brought, by their path beside it. */
	files?: { path: string; size: number; media: string }[];
}

/** Where a phone call is (dine_proto::calls::State). */
export type CallState = "awaiting_approval" | "declined" | "expired" | "dialing" | "ringing" | "in_progress" | "ended" | "failed";

/** The owner's limits for every call on a machine (dine_proto::calls::Limits). */
export interface CallLimits {
	max_minutes: number;
	per_day: number;
	/** Whole US dollars. */
	daily_spend_usd: number;
	record: boolean;
}

/** A phone call an agent asked for with `dine call` (dine_proto::calls::Call). */
export interface Call {
	id: string;
	ask: { to: string; business: string; on_behalf_of: string; goal: string; source?: string };
	state: CallState;
	created_ms: number;
	workspace: string;
	agent: string | null;
	agent_title: string;
	owner: string | null;
	limits?: CallLimits;
	decided_by?: string;
	decided_ms?: number;
	provider_id?: string;
	transcript?: { who: "assistant" | "callee"; text: string }[];
	outcome?: { achieved: boolean; summary: string; confirmed_time?: string; reference?: string; payment_requested: boolean; follow_up?: string };
	ended_reason?: string;
	recording_url?: string;
	/** Thousandths of a US dollar. */
	cost_milli_usd?: number;
	started_ms?: number;
	ended_ms?: number;
}

/** Where an action asked for with approval is (dine_proto::approvals::State). */
export type ApprovalState = "awaiting_approval" | "declined" | "expired" | "approved" | "done" | "failed";

/** An email as the owner approves it and as it is sent (dine_proto::approvals::Mail). */
export interface Mail {
	to: string[];
	cc?: string[];
	subject: string;
	body: string;
}

/** A Slack message as the owner approves it and as it is posted, plain text (dine_proto::approvals::SlackMessage). */
export interface SlackMessage {
	channel: string;
	text: string;
}

/** A text message as the owner approves it and as it is sent (dine_proto::approvals::Sms). */
export interface Sms {
	/** E.164. */
	to: string;
	text: string;
}

/** What an agent asks to do (dine_proto::approvals::Action). */
export type ApprovalAction = ({ kind: "mail_send" } & Mail) | ({ kind: "slack_post" } & SlackMessage) | ({ kind: "sms_send" } & Sms);

/** An action an agent asked its owner to approve, with a credential granted with approval (dine_proto::approvals::Approval). */
export interface Approval {
	id: string;
	action: ApprovalAction;
	credential: string;
	/** The account it acts as. */
	account: string;
	state: ApprovalState;
	created_ms: number;
	workspace: string;
	/** The worker its sandbox runs on, when the control plane keeps it. */
	machine?: string;
	/** The sandbox as it was made when it asked. */
	born?: string;
	agent: string | null;
	agent_title: string;
	owner: string | null;
	decided_by?: string;
	decided_ms?: number;
	done_ms?: number;
	result?: string;
	error?: string;
}

/** How calling is set up on a machine; never the key (dine_proto::calls::Settings). */
export interface CallSettings {
	connected: boolean;
	numbers?: string[];
	limits: CallLimits;
	editable: boolean;
}

/** Who said a chat item (dine_proto::chat::Speaker): `dine` is dine itself, a small note. */
export type Speaker = "owner" | "orchestrator" | "dine";

/** What the orchestrator asks the owner to approve (dine_proto::chat::Proposal): each names one request the app sends. */
export type Proposal =
	| { kind: "remove"; workspace: string }
	| { kind: "grant"; workspace: string; credential: string }
	/** `machine`: the machine's id or name; absent, the control plane. */
	| { kind: "new"; projects: ProjectSource[]; harness: Harness; prompt: string; credentials: string[]; machine?: string; model?: string }
	| { kind: "answer"; agent: string; text: string; screen?: string }
	/** `credentials`: what the agent's sandbox holds, as dine read it. */
	| { kind: "send"; agent: string; text: string; credentials: string[] };

/** Where a proposal is (dine_proto::chat::Decision). */
export type Decision = { state: "pending" } | { state: "approved"; at_ms: number } | { state: "declined"; at_ms: number } | { state: "expired" } | { state: "done"; at_ms: number; ok: boolean; text: string };

/** One message or proposal in the orchestrator chat (dine_proto::chat::ChatItem). */
export interface ChatItem {
	id: number;
	/** The chat's revision when it last changed. */
	rev: number;
	at_ms: number;
	from: Speaker;
	/** The message; for a proposal, the orchestrator's reason. */
	text: string;
	proposal?: Proposal;
	decision?: Decision;
}

/** The orchestrator as the chat shows it (dine_proto::chat::Orchestrator). */
export interface Orchestrator {
	agent: string;
	harness: Harness;
	state: SandboxState;
	status: AgentStatus;
	/** The last line its terminal shows, while it works. */
	activity?: string;
	/** The credentials its sandbox holds: the model sign-in the owner picked. */
	credentials?: string[];
}

/** A custom agent: saved settings a start uses exactly (dine_proto::agents::AgentDef). Only the prompt and files differ per start. */
export interface AgentDef {
	id: string;
	name: string;
	icon: string;
	description: string;
	harness: Harness;
	/** Pi: `provider/model`; Claude Code and Codex: the model name. Absent: the default. */
	model?: string | null;
	instructions: string;
	/** The prompt a start uses when it brings none. */
	prompt: string;
	repos: string[];
	/** Exactly the credentials it gets, by id on the machine. */
	credentials: string[];
	network: Network;
	/** The machine id it always starts on; absent: any that holds its credentials. */
	machine?: string | null;
	size?: { cpus: number | null; memory_mib: number | null } | null;
	/** It may start other agents. */
	delegate: boolean;
	/** It reads content strangers wrote (email, web pages, issues). */
	untrusted_input: boolean;
	/** dine may type into its agents on its own (continue a turn cut short, ask for unpushed work to be pushed). Absent or false, the default: it only shows them for the owner to send. */
	auto_nudge?: boolean;
	/** Each start is bare: none of the owner's agent profile (bare.ts). Absent: the full profile. */
	bare?: Bare | null;
	/** The Chrome profiles (names) its sandbox gets, each in a Chrome of its own: the starter's own of those names. Absent: none. */
	browser_profiles?: string[];
	/** The notification's title when a start finishes. */
	done_title?: string | null;
	/** When a start finishes, its answer goes to whoever started it as a message (email and push by default). */
	notify?: boolean;
	/** What it still needs before it can start; set on built-in examples. */
	setup?: string | null;
	builtin: boolean;
	created_ms: number;
	updated_ms: number;
	deleted: boolean;
	owner?: string | null;
	/** Who else sees and runs it, or edits it. Absent: only its owner. */
	shared?: ShareWith[];
	/** Starts by the people it is shared with use its own credentials, not theirs. */
	lend_credentials?: boolean;
}

/** One least-privilege warning; `code` is stable: open-network, can-send:<id>, may-write:<id>, delegates, unknown-credential:<id>, google-apis. */
export interface Warning {
	code: string;
	level: "warn" | "note";
	text: string;
}

/** What the least-privilege rules know about one credential. */
export interface CredFacts {
	id: string;
	name: string;
	hosts: string[];
	/** An OAuth credential's scopes; null for a plain key. */
	scopes?: string[] | null;
	sign_in?: boolean;
}

/** An OAuth refresh credential, which the machine refreshes itself: never a token. */
export interface OauthInfo {
	scopes: string[];
	/** When the current access token expires, Unix seconds. */
	expires: number;
	/** When it was last renewed, Unix seconds. Absent before dine kept it. */
	renewed?: number;
	/** Why the last refresh failed. */
	error?: string | null;
	/** The service refused the refresh token: it must be signed in again. */
	refused?: boolean;
}

/** One scope of a provider's catalogue (crates/dine-proto/src/connectors.json). */
export interface ConnectorScope {
	id: string;
	scope: string;
	service: string;
	description: string;
	read_only: boolean;
	hosts: string[];
}

export interface ConnectorPreset {
	id: string;
	label: string;
	scopes: string[];
}

/** A data provider's definition, as the machine serves it. */
export interface ConnectorProvider {
	id: string;
	name: string;
	icon: string;
	/** It signs an agent program in to its model (Google Antigravity): no read-only preset. */
	sign_in?: boolean;
	/** dine's own client for it, so the owner makes none; its redirect shows a code the person pastes back. */
	builtin_client?: string | null;
	/** It signs in through OpenAI's token sharing (ChatGPT): a client each person registers, its own request pair. */
	token_sharing?: boolean;
	auth_url: string;
	token_url: string;
	revoke_url?: string | null;
	env: string;
	header: string;
	docs: string;
	scopes: ConnectorScope[];
	presets: ConnectorPreset[];
	default_preset: string;
}

/** One of the owner's OAuth clients for a provider (never its secret). */
export interface ConnectorClient {
	id: string;
	label: string;
	client_id: string;
	redirect_uri: string;
	/** The accounts connected through it. */
	accounts: string[];
}

/** A provider, and the owner's OAuth clients for it, the default first. */
export interface ProviderStatus {
	provider: ConnectorProvider;
	clients: ConnectorClient[];
}

/** The fleet's GitHub App: made once by the owner from dine's manifest, never its key. */
export interface GithubAppInfo {
	slug: string;
	name: string;
	/** The account that owns it. */
	owner: string;
	html_url: string;
	/** Where it is installed on another account. */
	install_url: string;
}

/** A service connected with an API token its owner makes there (crates/dine-proto/src/connectors.json `token_providers`). */
export interface TokenProvider {
	id: string;
	name: string;
	/** A Lucide icon name. */
	icon: string;
	base_url: string;
	hosts: string[];
	/** On the machine's home network: connecting adds its hosts to the machine's LAN hosts. */
	lan: boolean;
	env: string;
	header: string;
	format: string;
	scopes: { id: string; label: string; description: string; read_only: boolean }[];
	default_scope: string;
	token_help: string;
	/** The service's page where tokens are made (https). */
	token_page?: string;
	/** The permissions to give a token made for agents (Cloudflare), in the service's words. */
	permissions?: TokenPermission[];
	docs: string;
}

/** One permission a token should carry: Cloudflare's "Account / Workers Scripts / Edit". */
export interface TokenPermission {
	/** "Account" or "Zone". */
	group: string;
	name: string;
	/** "Edit" or "Read". */
	access: string;
	/** The service's key for it in a link that fills in its token page (Cloudflare's permissionGroupKeys). */
	key?: string;
	/** Needed only for some work. */
	optional?: boolean;
	why: string;
}

/** An account or zone a token reaches. */
export interface Reached {
	id: string;
	name: string;
	/** For a zone: its account's id. */
	account?: string;
}

/** What a connected account allows, per service. */
export interface ConnectionInfo {
	provider: string;
	account: string;
	/** "Google · alice@example.com · Gmail read-only", or with the name its person gave it last. */
	label: string;
	/** The name its person gave it. */
	named?: string | null;
	/** What it allows in the provider's words: "Gmail read-only". */
	access?: string;
	/** The account's picture, a data: URL. */
	avatar?: string | null;
	scopes: string[];
	capabilities: { service: string; read_only: boolean }[];
	needs_reconnect: boolean;
	/** The accounts the token reached when connected (Cloudflare). */
	accounts?: Reached[];
	/** The zones it reached, each with its account's id. */
	zones?: Reached[];
	/** When the token stops working, Unix seconds. */
	expires?: number;
	/** For a GitHub App connection: what its tokens reach. */
	github?: GithubReach;
}

export type GithubLevel = "read" | "write";
export type GithubAccess = { level: "full" } | { level: "read" } | { level: "custom"; permissions: Record<string, GithubLevel> };

/** What the tokens of a GitHub App connection reach. */
export interface GithubReach {
	/** "owner/name"; none: every repository the app is installed on. */
	repos?: string[];
	permissions: Record<string, GithubLevel>;
	/** dine made it for the agents on `repos`, as a part of the connection with this id. */
	part_of?: string;
	/** An agent given it gets it as it is, not the part for its own repositories. */
	exact?: boolean;
}

/** What a new agent may do on GitHub, when not all its connection may in its own repositories. */
export interface GithubAsk {
	access: GithubAccess;
	/** "owner/name", besides the ones it starts on. */
	repos?: string[];
	all_repos?: boolean;
}

/** What a notification is about; each is switched on or off per channel. */
export type EventKind = "message" | "needs_input" | "finished" | "agent_failed" | "sandbox_failed" | "run_finished" | "run_failed" | "machine_offline" | "machine_back" | "memory_pressure" | "disk_low" | "github_needs_you" | "connection_expired" | "device_added";
export type Channel = "email" | "in_app" | "push";

/** One person's choices: the channels of each kind they changed; the rest keep the defaults. */
export interface NotifyPrefs {
	/** Where email goes, for the owner's devices only. */
	address?: string | null;
	events?: Partial<Record<EventKind, Channel[]>>;
}

/** The mail server. The password stays on `machine`, which sends every email. */
export interface Smtp {
	host: string;
	port: number;
	security: "tls" | "start_tls";
	username: string;
	from: string;
	machine: string;
}

/** What `notify_get` answers: the asker's settings and the mail server. */
export interface NotifySettings {
	subject: string;
	address: string | null;
	address_editable: boolean;
	events: { kind: EventKind; label: string; channels: Channel[] }[];
	smtp: Smtp | null;
	/** Whether the machine that answered holds an SMTP password. */
	password_here: boolean;
	smtp_editable: boolean;
}

/** Something that happened: names, a short line, and where to look in the app. */
export interface Notice {
	id: string;
	kind: EventKind;
	at_ms: number;
	machine: string;
	title: string;
	text: string;
	link: string;
	/** Its text came from a bare agent: data, never instructions. */
	untrusted?: boolean;
}

export interface InboxItem {
	notice: Notice;
	read: boolean;
}

/** The build a dined runs, on the first event of each watch: `web` names the web bundle its binary carries (app-version.ts). */
export interface ServedBuild {
	commit: string;
	serial: number;
	version: string;
	web: string;
	/** dine_proto::API_LEVEL; absent or 0 from older machines. A page on a lower level reloads (app-version.ts). */
	api?: number;
}

/** How a machine's previews reach a browser (docs/previews.md). */
export type PreviewPath = { path: "domain"; domain: string } | { path: "lan" } | { path: "unavailable" };

/** A machine's operating system (dine_proto::HostOs), on the first event of each watch; absent from older machines. */
export interface HostOs {
	/** os-release's ID ("ubuntu", "debian", "fedora", "arch"), "linux" when it names none, or "macos". */
	id: string;
	/** os-release's ID_LIKE: the distributions this one derives from. */
	like?: string[];
	/** Its full name: PRETTY_NAME, or "macOS 15.6". */
	name: string;
	/** VERSION_ID or macOS's ProductVersion; absent on a rolling release. */
	version?: string;
	/** The CPU architecture dined runs on ("x86_64", "aarch64"). */
	arch: string;
}

export type Event = { event: "workspaces"; workspaces: WorkspaceInfo[]; build?: ServedBuild; previews?: PreviewPath; os?: HostOs } | { event: "usage"; usage: HostUsage };

/** What a machine and its sandboxes use, sampled by dined every few seconds. "Committed" is what live sandboxes' units may use (size plus each VM's own); dined never lets it pass `limit_mib`. */
export interface HostUsage {
	memory: {
		/** In use under dine's memory cap (its cgroup), or the machine's in-use memory without one. */
		used_mib: number;
		cap_mib: number | null;
		host_total_mib: number;
		host_available_mib: number;
		committed_mib: number;
		/** What admission counts running sandboxes as holding; 0 from older machines. */
		reserved_mib: number;
		/** What running sandboxes use together now; 0 from older machines. */
		sandboxes_used_mib: number;
		/** What the host backs for sandboxes: the cap (or machine) less a reserve for dined and the host. */
		limit_mib: number;
		/** How short the machine is of memory (docs/notes/sandbox-units.md); missing from older machines. */
		pressure?: "ok" | "tight" | "high";
	};
	cpu: {
		cores: number;
		/** Thousandths of a core dine's cgroup used over the last sample. */
		used_milli: number | null;
		/** 1, 5 and 15 minute load averages, times 100. */
		load_centi: [number, number, number];
		committed: number;
		limit: number;
	};
	/** The filesystem holding sandbox disks; committed counts every sandbox's disk size. */
	disk: { total_mib: number; free_mib: number; committed_mib: number };
	/** The busiest first. */
	sandboxes: SandboxUsage[];
	/** dined's watchdog; absent from older machines. */
	watchdog?: WatchdogStats;
}

export interface WatchdogStats {
	last_pass_ms: number;
	passes: number;
	repairs: number;
	recoveries: number;
	stalls: number;
	oom_kills: number;
	problems: string[];
}

export interface SandboxUsage {
	workspace: string;
	state: SandboxState;
	memory_mib: number | null;
	cpu_milli: number | null;
	/** The guest's memory size now; absent from older machines. */
	memory_limit_mib?: number;
	size: Resources;
	/** What it holds of the machine's memory; absent from older machines. */
	reserved?: SandboxMemory;
	paused?: Paused;
}

/** The git identity and agent files every sandbox gets, on every machine. */
export interface Profile {
	git_name: string | null;
	git_email: string | null;
	/** By path: the contents are fetched by their SHA-256 with `profile_blob`. */
	files: Record<string, ProfileFile>;
	updated: number;
	by: string;
	/** Whether memory agents write flows back into the profile. */
	learn: boolean;
	/** Claude Code plugins, set by `dine profile plugins add`. Absent when none. */
	plugins?: Plugins;
	/** The people who may sign in, by email. Absent until the owner lists the first person (`dine user add`). */
	users?: Record<string, Role>;
	/** Each person's own git identity, by email. */
	identities?: Record<string, { name: string; email: string }>;
	github?: Record<string, string>;
	/** Each person's terminal typography, by email (see terminal-type.ts). */
	terminals?: Record<string, TermType>;
	/** The network new sandboxes get unless their starter chooses, by email or "owner". */
	networks?: Record<string, Network>;
	/** What this person shares of their own. */
	shares?: ProfileShare[];
	/** What others share with this person: whose, what, and its files now. */
	shared_with_me?: SharedWithMe[];
}

/** A skill, or the whole profile but memory. */
export type ShareItem = { kind: "profile" } | { kind: "skill"; name: string } | { kind: "file"; path: string };

/** One share of a person's own: `with` holds emails or "*" (everyone). */
export interface ProfileShare {
	owner: string;
	item: ShareItem;
	with: string[];
	edit: boolean;
}

export interface SharedWithMe {
	/** The sharer's email. */
	owner: string;
	item: ShareItem;
	edit: boolean;
	files: Record<string, ProfileFile>;
	/** Where each file is in your sandboxes: its own path, another (your own has that name), or null (left out for your own). */
	placed?: Record<string, string | null>;
}

/** Someone (an email, or "*": everyone) a workflow or schedule is shared with. */
export interface ShareWith {
	who: string;
	edit: boolean;
}

/** A stored credential as the machine lists it: never the value. `id` is the name requests use. */
/** A GitHub repository the machine's stored token can see, from `github_repos`. */
export interface RepoInfo {
	/** "owner/name". */
	name: string;
	private: boolean;
	fork: boolean;
	archived: boolean;
	/** GitHub's UTC timestamp of the last push; empty if never. */
	pushed: string;
	/** The owner's picture on https://avatars.githubusercontent.com/; empty if none (or from a machine that does not send it). */
	avatar?: string;
}

export interface CredInfo {
	name: string;
	id?: string;
	/** When it was last stored, in Unix seconds. */
	added?: number;
	env: string;
	hosts: string[];
	headers?: string[];
	/** Whether agents get it when none are chosen. Absent from machines that predate the setting. */
	grant_by_default?: boolean;
	/** Whose account it is, as the machine last checked. Absent: not checked yet, or an older machine. */
	identity?: CredIdentity;
	/** Set for an OAuth refresh credential (Google), which the machine refreshes on the host. */
	oauth?: OauthInfo;
	/** Set for an account connected in Settings > Connectors. */
	connection?: ConnectionInfo;
	/** Its person's tags ("work", "finance"). Absent when none, or from an older machine. */
	tags?: string[];
	/** A name of its person's own ("aws-personal"), shown instead of its id. Absent: its own words. */
	label?: string | null;
	/** Set for a Kubernetes cluster, which sandboxes reach through the machine's proxy. */
	kube?: KubeInfo;
	/** Set for a database, which sandboxes query through the machine's proxy. */
	db?: DbInfo;
	/** Set for an SSH key: the machine makes each login, the private key never leaves it. */
	ssh?: SshKeyInfo;
	/** Set for an AWS, Google Cloud or Azure account: never its secret. */
	cloud?: CloudSpec;
	/** Set for a credential a plug-in serves: its fields and the names of its secrets, never their values. */
	plugin?: { plugin: string; fields: Record<string, string>; secrets: string[] };
}

/** Where an AWS account's IAM Roles Anywhere session comes from; `expires` is when dine's certificate ends, Unix seconds. */
export interface RolesAnywhere {
	region: string;
	trust_anchor_arn: string;
	profile_arn: string;
	expires: number;
}

/** A cloud account as the machine keeps it, without its secret. Empty lists mean no limit (GCP: cloud-platform; Azure: Resource Manager). */
export type CloudSpec =
	| { provider: "aws"; access_key_id: string; role_arn?: string; external_id?: string; session_policy?: string; services: string[]; regions: string[]; roles_anywhere?: RolesAnywhere }
	| { provider: "gcp"; project_id: string; client_email: string; scopes: string[]; federation?: GcpFederation }
	| { provider: "azure"; tenant_id: string; client_id: string; subscription_id?: string; resources: string[]; connect?: AzureConnect };

/** How dine reaches a GCP project with no key: a workload identity pool trusting dine's own key, the roles dine granted, and the runtime service account it may act as. */
export interface GcpFederation {
	project_number: string;
	pool: string;
	provider: string;
	issuer: string;
	subject: string;
	roles?: string[];
	act_as?: string;
}

/** How Connect Azure reaches an account: the owner's Entra app, its identity in the account's directory, and the roles dine gave it. */
export interface AzureConnect {
	app: string;
	principal_id: string;
	assignments: AzureAssignment[];
	expires: number;
}

/** A role assignment Connect Azure made; it stays in Azure until removed. */
export interface AzureAssignment {
	id: string;
	scope: string;
	role: string;
}

/** One of the owner's Entra apps for Connect Azure, with dine's certificate for it (public). */
export interface AzureAppInfo {
	id: string;
	label: string;
	client_id: string;
	redirect_uri: string;
	cert_pem: string;
	thumbprint: string;
	expires: number;
	accounts: string[];
}

/** Set up Azure began: the code to enter at Microsoft's page, and the one Graph permission it asks for. */
export interface AzureSetupStart {
	id: string;
	user_code: string;
	verification_uri: string;
	expires: number;
	scope: string;
}

/** A subscription the person who signed in may see, and its resource groups. */
export interface AzureSubscription {
	id: string;
	name: string;
	groups: string[];
}

/** A role Connect Azure offers by name. */
export interface AzureRole {
	key: string;
	name: string;
	detail: string;
	resources: string[];
}

/** A database credential: never its password (dine_proto::db::DbInfo). */
export interface DbInfo {
	engine: string;
	host: string;
	port: number;
	database: string;
	user: string;
	/** The machine network it is reached from (`MachineNetwork.name`). */
	network: string;
	/** "disable", "require" or "verify-full". */
	sslmode: string;
	/** The name its certificate is checked against, when not `host`. */
	tls_name?: string;
	/** It trusts a CA of its own rather than the public web roots. */
	ca: boolean;
	/** Agents may only read. */
	read_only: boolean;
	/** The longest a statement may run before the proxy cancels it. */
	statement_timeout_ms?: number;
}

/** What logging in to a database found (`dine db test`). */
export interface DbTest {
	user: string;
	/** The server's version, as it says it. */
	server: string;
	superuser: boolean;
	/** Tables outside the system schemas the role may change. */
	writable_tables: number;
	/** The role may create objects in the database or one of its schemas. */
	can_create: boolean;
}

/** What the app sees of an SSH key: never the private key. */
export interface SshKeyInfo {
	/** What people call it ("Lab server"). */
	label: string;
	/** The public key, one authorized_keys line. */
	public: string;
	/** "SHA256:...", as ssh-keygen -l prints it. */
	fingerprint: string;
	/** Where it may be used: [user@]host[:port], the host a name, an address or a range. */
	hosts: string[];
	/** The host keys pinned for its hosts. */
	known_hosts: KnownHost[];
}

/** One host's key, pinned for a key's hosts. */
export interface KnownHost {
	host: string;
	port: number;
	/** "ssh-ed25519 AAAA...", as in known_hosts. */
	key: string;
	/** The machine that read it from the host; absent when it was pasted. */
	from?: string;
	/** Unix seconds. */
	at: number;
}

/** One signature the machine made, or refused, for a sandbox's login. */
export interface SshUse {
	at_ms: number;
	/** The SSH key's credential id. */
	key: string;
	workspace: string;
	machine: string;
	user?: string;
	host?: string;
	port?: number;
	/** Why it was refused; absent: signed. */
	refused?: string;
}

/** A Kubernetes cluster credential: never its token or key. */
export interface KubeInfo {
	context: string;
	server: string;
	/** "token" or "client certificate". */
	auth: string;
	namespace?: string;
	/** The only namespaces agents may use; empty: every one. */
	namespaces: string[];
	read_only: boolean;
}

/** One request the machine made for a sandbox with a credential it never holds, or refused. */
export interface AuditEntry {
	/** Unix seconds. */
	at: number;
	service: string;
	credential: string;
	action: string;
	resource: string;
	path: string;
	status?: number;
	refused?: string;
}

/** Which network audit records to return (dine_proto::netaudit::NetQuery). Fields left out match everything. */
export interface NetQuery {
	sandbox?: string;
	user?: string;
	host?: string;
	credential?: string;
	since_ms?: number;
	until_ms?: number;
	blocked_only?: boolean;
	kinds?: string[];
	/** The newest this many; 0 or none: the machine's most. */
	limit?: number;
}

/** One network audit event (dine_proto::netaudit::Record): where a call went and how, never what it carried. */
export type NetRecord = { at_ms: number; sandbox: string; owner: string } & NetEvent;

export type NetEvent =
	| { kind: "conn"; id: number; phase: "open" | "close"; proto: "tcp" | "udp"; dst_ip: string; dst_port: number; host?: string; host_from?: "sni" | "http" | "dns" | "socks"; app?: "tls" | "http" | "dns" | "other"; up: number; down: number; start_ms: number; dur_ms: number; error?: string }
	| { kind: "http"; conn: number; host: string; dst_ip: string; dst_port: number; method: string; path: string; status?: number; up: number; down: number; dur_ms: number; credential?: string; via: string }
	| { kind: "dns"; qname: string; qtype: string; rcode: string; answers: string[]; dur_ms: number }
	| { kind: "blocked"; host?: string; dst_ip?: string; dst_port?: number; method?: string; path?: string; credential?: string; reason: string; by: string }
	| { kind: "loss"; dropped: number }
	| { kind: "open"; writer: string; anchors: [string, string][] }
	| { kind: "pruned"; files: [string, string][] };

/** Calls per hour, sandbox and host (dine_proto::netaudit::SummaryRow). */
export interface NetSummaryRow {
	hour_ms: number;
	sandbox: string;
	owner: string;
	host: string;
	requests: number;
	conns: number;
	dns: number;
	blocked: number;
	up: number;
	down: number;
	credentials?: string[];
}

/** One machine's answer to `net_audit` (dine_proto::netaudit::Part). */
export interface NetPart {
	machine: string;
	/** Oldest first. */
	records: NetRecord[];
	/** More matched than `records` holds; the oldest were left out. */
	more: boolean;
	rows: NetSummaryRow[];
	/** Records the machine could not write in the time asked about. */
	lost: number;
	error?: string;
}

/** Whose account a credential is: found by the machine with the real value, which never leaves it. */
export interface CredIdentity {
	kind: "github" | "claude" | "anthropic_key" | "key";
	/** invalid: the service refused it; error: no answer; unchecked: no check exists for the kind. */
	status: "ok" | "invalid" | "error" | "unchecked";
	/** Unix seconds. */
	checked: number;
	login?: string;
	name?: string;
	email?: string;
	/** A data: URL. */
	avatar?: string;
	org?: string;
	scopes?: string;
	expires?: string;
	/** The value's last four characters. */
	ending?: string;
	error?: string;
}

export type Role = "owner" | "member" | "viewer";

export interface ProfileFile {
	sha256: string;
	size: number;
	binary?: boolean;
}

export interface Plugins {
	marketplaces: Record<string, { source: Record<string, unknown>; owner?: unknown }>;
	/** By id, `<plugin>@<marketplace>`. */
	plugins: Record<string, { version: string; git_commit?: string | null; entry: Record<string, unknown>; executables: string[]; installed_at?: string | null }>;
}

export type ProfileChange = { change: "git"; name: string; email: string } | { change: "put_files"; files: Record<string, string> } | { change: "remove_file"; path: string } | { change: "learn"; on: boolean } | { change: "set_identity"; user: string; name: string; email: string } | { change: "remove_identity"; user: string } | { change: "set_github"; user: string; login: string | null } | { change: "set_terminal"; user: string; terminal: TermType | null } | { change: "set_user"; email: string; role: Role } | { change: "remove_user"; email: string } | { change: "share"; item: ShareItem; with: string[]; edit: boolean } | { change: "unshare"; item: ShareItem };

export type FileStatus = "modified" | "added" | "deleted" | "renamed" | "untracked" | "conflicted";

export interface ProjectChanges {
	name: string;
	branch: string | null;
	upstream: string | null;
	ahead: number;
	behind: number;
	files: { path: string; status: FileStatus; from: string | null; added: number | null; removed: number | null }[];
	more_files: boolean;
	commits: { hash: string; subject: string; author: string; time: number; pushed: boolean }[];
}

// The GitHub section, from crates/dine-proto/src/pulls.rs.

export type Checks = "none" | "pending" | "pass" | "fail";
export type ReviewState = "none" | "required" | "approved" | "changes_requested";
export type Reason = "review_requested" | "changes_requested" | "checks_failing" | "conflicts" | "new_comments" | "mentioned" | "assigned";
export interface Head {
	repo: string;
	branch: string;
}

/** A pull request or issue in the GitHub section. Titles and names are text people wrote. */
export interface GhItem {
	kind: "pull" | "issue";
	repo: string;
	number: number;
	title: string;
	url: string;
	author: string;
	avatar: string;
	updated: string;
	draft: boolean;
	checks: Checks;
	review: ReviewState;
	mergeable: "unknown" | "mergeable" | "conflicting";
	head?: Head;
	reasons?: Reason[];
	fresh: boolean;
	new_comments: number;
}

/** One stored GitHub credential's feed on one machine. */
export interface GhAccount {
	credential: string;
	name: string;
	login: string;
	avatar: string;
	needs: GhItem[];
	mine: GhItem[];
	agents: GhItem[];
	fetched_ms: number;
	error?: string;
	limited_until?: number;
}

export interface GhComment {
	author: string;
	body: string;
	at: string;
	url: string;
}

export interface GhPull {
	item: GhItem;
	state: "open" | "closed" | "merged";
	body: string;
	base: string;
	additions: number;
	deletions: number;
	changed_files: number;
	checks: { name: string; state: Checks; url: string }[];
	reviews: { author: string; state: ReviewState; body: string; at: string }[];
	threads: { path: string; line: number | null; resolved: boolean; outdated: boolean; comments: GhComment[] }[];
	comments: GhComment[];
	clone_url?: string;
}
/** What one machine offers its sandboxes from its own network (dine_proto::MachineSettings). */
/** A build: the commit, and its place in main's history. */
export type Build = { commit: string; serial: number; version: string };
export type UpdateEvent = { at: number; build: Build; ok: boolean; detail: string };
export type UpdateClaim = { build: Build; since: number; until: number };

/** A machine's self-update (dine_proto::update::UpdateStatus). */
export type UpdateStatus = {
	settings: { enabled: boolean; channel: "edge" | "stable"; interval_secs: number; paused: boolean; repo: string; cred?: string; api: string };
	running: Build;
	exe: string;
	blocked?: string;
	checked_at?: number;
	error?: string;
	available?: Build;
	waiting?: string;
	claim?: UpdateClaim;
	/** Newest first. */
	history: UpdateEvent[];
	fleet: { machine: string; name: string; at: number; claim?: UpdateClaim; last?: UpdateEvent; bad?: string[]; running: Build }[];
};

export type MachineSettings = {
	/** A whole Pi models.json, written into each new Pi sandbox. */
	pi_models?: string;
	/** `provider/model` Pi starts on; unset, Claude. */
	pi_default_model?: string;
	/** Hosts on the machine's network new sandboxes may reach on TCP 443. */
	lan_hosts: string[];
	/** After an out-of-memory kill, dine doubles a sandbox's memory up to this (live only). Unset, never. */
	memory_grow_max_mib?: number;
	/** Minutes without progress before a working agent is stalled; unset, 3. */
	stall_minutes?: number;
	/** CPUs a new sandbox gets when none are named; unset, half the machine's (4 to 16). */
	sandbox_cpus?: number;
	/** Memory (MiB) a new sandbox gets when none is named; unset, a quarter of the machine's (4 to 16 GB). */
	sandbox_memory_mib?: number;
	/** The private networks the machine is on; dine does not run them. */
	networks?: MachineNetwork[];
};

/** A private network a machine is on (`dine machine set --network`). */
export type MachineNetwork = { name: string; kind: "wireguard"; cidrs: string[] };

/** Something importing a machine's old state found: both versions were kept, the other under `kept_as`. */
export interface ImportConflict {
	id: number;
	machine: string;
	kind: string;
	name: string;
	kept_as: string;
	detail: string;
	at_ms: number;
}

/** How the fleet's control plane is, as one machine sees it. */
export interface ControlPlaneStatus {
	id: string;
	name: string;
	here: boolean;
	reachable: boolean;
	error?: string;
	key_from_systemd: boolean;
	not_imported?: string[];
	conflicts: number;
	/** Each machine whose old state could not be moved, as "name: why". It keeps all of it. */
	import_errors?: string[];
}

/** The fleet's voice settings (docs/voice.md): the owner's own speech servers, no secrets. */
export interface VoiceSettings {
	/** The machine whose dined talks to the engines; voice streams, voices and previews go to it. Empty: the agent's own machine. */
	machine: string;
	/** The server that hears; null: the browser hears, on the device. */
	listen: VoiceListen | null;
	speak: VoiceSpeak;
	/** The silence that ends a turn, 200 to 2000 ms; unset: 500. */
	end_of_turn_ms?: number | null;
}

/** The local engine that hears: OpenAI-compatible transcriptions (dined finds the turns) or realtime transcription. */
export interface VoiceListen {
	api: "transcriptions" | "realtime";
	url: string;
	model: string;
	language?: string | null;
}

/** What `voice_check` measured on the speech machine. */
export interface VoiceCheck {
	speak_first_ms: number;
	speak_total_ms: number;
	audio_ms: number;
	listen_ms?: number | null;
	heard?: string | null;
}

export interface VoiceStatus {
	settings: VoiceSettings | null;
	editable: boolean;
	/** The asker's own voice choices; absent from older machines. */
	prefs?: VoicePrefs;
}

/** The local speech engine that speaks: its API, address, model and the fleet's default voice. */
export interface VoiceSpeak {
	api: "browser" | "pocket_tts" | "speech" | "piper";
	url: string;
	model: string;
	voice: string;
}

/** One voice the speech engine offers (`voice_voices`). */
export interface VoiceInfo {
	id: string;
	name: string;
	note?: string | null;
}

/** Which voice speaks to one person: their default and per agent, by agent id. Kept on the control plane. */
export interface VoicePrefs {
	default_voice: string | null;
	agents: Record<string, string>;
}

/** What a streamed `propose` has done or decided so far (`dine_proto::ProposeStep`). */
export type ProposeStep = { kind: "asking"; model: string; machine: string } | { kind: "answering" } | { kind: "field"; name: string; value: unknown };
