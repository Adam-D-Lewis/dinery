mod cli_agents;
mod cli_api;
mod cli_approvals;
mod cli_audit;
mod cli_azure;
mod cli_browser;
mod cli_cloud;
mod cli_connect;
mod cli_cred_plugin;
mod cli_db;
mod cli_files;
mod cli_gcp_connect;
mod cli_github;
mod cli_handoff;
mod cli_json;
mod cli_kube;
mod cli_mail;
mod cli_messages;
mod cli_models;
mod cli_policy;
mod cli_profile;
mod cli_pull;
mod cli_resize;
mod cli_schedule;
mod cli_setup;
mod cli_signin;
mod cli_ssh;
mod cli_transcripts;
mod cli_update;
mod cli_vitals;
mod cli_voice;

use clap::{Parser, Subcommand};
use dine::client::Client;
use dine::paths::Paths;
use dine_proto::{
    AgentId, AgentSpec, Harness, PolicyChange, ProjectSource, Request, Response, SandboxState,
    WorkspaceId, WorkspaceInfo,
};
use std::process::ExitCode;
use std::time::Duration;

#[derive(Parser)]
#[command(
    name = "dine",
    version,
    about = "Run coding agents in sandboxes and control them from any screen"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
    /// On a command that lists or shows: print dined's answer as JSON, the
    /// same JSON `dine api` prints (docs/api.md).
    #[arg(long, global = true)]
    json: bool,
    /// Act on this machine of the fleet (name or id, see `dine fleet`)
    /// instead of this one, as this CLI's own device (`dine device key`),
    /// the way the app reaches it. Commands that set up or check this host
    /// itself (setup, daemon, machine check, ...) refuse it.
    #[arg(long = "on", global = true, value_name = "MACHINE")]
    target: Option<String>,
}

#[derive(Subcommand)]
enum StateCmd {
    /// Lists the rows whose tags no longer bind them (an older dine rewrote
    /// them); with --yes, tags them again so they open as they now are.
    Retag {
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Subcommand)]
enum UserCmd {
    /// Add EMAIL, or change their role.
    Add {
        email: String,
        /// owner, member or viewer.
        #[arg(long, default_value = "member")]
        role: String,
    },
}

#[derive(Subcommand)]
enum Cmd {
    /// Run dined, the per-machine daemon.
    Daemon {
        /// Also accept WebSockets on port 7435 with no device key (or set
        /// DINE_LAN_OPEN=1). Anyone who reaches the port with an allowed Origin
        /// controls the agents: only behind an authenticating proxy.
        #[arg(long)]
        lan_open: bool,
        /// Also answer a self-hosted iroh-relay's access checks on this
        /// loopback address, such as 127.0.0.1:7436 (or set
        /// DINE_RELAY_ACCESS). See docs/relay.md.
        #[arg(long, value_name = "ADDR")]
        relay_access: Option<String>,
    },
    /// The egress proxy that logs every sandbox's traffic, started by
    /// dined (docs/notes/net-audit.md).
    #[command(hide = true)]
    Egress {
        #[arg(long)]
        data: std::path::PathBuf,
    },
    /// A byte pipe to a command in a Fly.io Sprite, run by dined: its
    /// orders and the API token come on the first line of stdin
    /// (`dine::sprites::run_pipe`).
    #[command(hide = true)]
    SpritePipe,
    /// Prepare this machine: build the sandbox base image (about a minute, once).
    Setup,
    /// Start an agent in a new sandbox: dine new [REPO...] --agent claude "prompt"
    New {
        /// Repository URLs (https://...; URL#BRANCH clones that branch). The
        /// last argument is the prompt when it is not a URL.
        args: Vec<String>,
        /// A preset id (claude, codex, see `dine presets`), or any command
        /// line. Default with --model: the agent that runs that model.
        #[arg(long, short, required_unless_present = "model")]
        agent: Option<String>,
        /// Print the agent id and return instead of attaching.
        #[arg(long)]
        no_attach: bool,
        /// Give the sandbox only this stored credential (a placeholder, never the
        /// value). Repeat for more. Without it, the credentials set on with
        /// `dine cred default NAME on` are given.
        #[arg(long = "cred", conflicts_with = "no_creds")]
        credentials: Vec<String>,
        /// Give the sandbox no credentials.
        #[arg(long)]
        no_creds: bool,
        #[command(flatten)]
        github: cli_connect::GithubArgs,
        #[command(flatten)]
        net: cli_policy::NetArgs,
        #[command(flatten)]
        delegate: cli_policy::DelegateArgs,
        /// Give the sandbox this Chrome profile of yours, in a Chrome of its
        /// own signed in to its sites (`dine browser profile ls`). Repeat
        /// for several. Off unless given.
        #[arg(long = "browser-profile")]
        browser_profiles: Vec<String>,
        #[command(flatten)]
        bare: cli_policy::BareArgs,
        /// The model it starts on, provider/model (see `dine models`); its
        /// provider's credential is given too. A bare name goes to the
        /// agent as it is. Default: the agent's own.
        #[arg(long)]
        model: Option<String>,
        /// Added to its system prompt.
        #[arg(long)]
        instructions: Option<String>,
        /// How hard it thinks: low, medium, high, xhigh or max (Claude
        /// Code, Codex, Pi). Default: the agent's own; high for Claude Code.
        #[arg(long)]
        effort: Option<String>,
        #[arg(long)]
        cpus: Option<u32>,
        /// Like 2G or 512M.
        #[arg(long)]
        memory: Option<String>,
        /// Send this file with it: it is in the sandbox under
        /// /workspace/.dine/uploads before the agent starts, and the prompt
        /// names it. Repeat for more.
        #[arg(long = "file")]
        files: Vec<std::path::PathBuf>,
    },
    /// Check this machine: dined answers, memory and disk. Exits 1 when
    /// something needs you, naming it.
    Doctor,
    /// List workspaces and agents.
    Ls {
        /// Print only workspace ids.
        #[arg(long)]
        ids: bool,
        /// Add each sandbox's PEAK memory and AVG CPU over this range:
        /// 1h, 24h, 7d, 30d or all.
        #[arg(long)]
        range: Option<String>,
    },
    /// A sandbox's CPU and memory over time: the last 15 minutes, every
    /// reading, or over --range (1h, 24h, 7d, 30d or all) by span, with its
    /// starts, stops, resizes and out-of-memory kills.
    Vitals {
        workspace: WorkspaceId,
        #[arg(long)]
        range: Option<String>,
    },
    /// Open an agent's terminal. Detach with Ctrl-].
    Attach { agent: AgentId },
    /// Stop one agent; its sandbox and other agents keep running.
    Kill { agent: AgentId },
    /// Your own model providers (docs/design/models.md): add or remove one.
    Provider {
        #[command(subcommand)]
        cmd: cli_models::ProviderCmd,
    },
    /// Change a running agent's model in place: it restarts on its own
    /// conversation with the new one (docs/design/models.md).
    Model {
        #[command(subcommand)]
        cmd: cli_models::ModelCmd,
    },
    /// Send an agent a message. It is kept on the machine until the agent
    /// is ready (not working, its sandbox running), also across dined
    /// restarts, then typed in. Prints when it is delivered and read.
    Send {
        agent: AgentId,
        text: String,
        /// Type it in at once, even while the agent works: Claude Code,
        /// Codex and the like queue what is typed mid-turn.
        #[arg(long)]
        now: bool,
        /// Return once it is queued.
        #[arg(long)]
        no_wait: bool,
        /// How long to follow it, in seconds.
        #[arg(long, default_value_t = 120)]
        timeout: u64,
    },
    /// An agent's messages and whether each was delivered and read.
    Messages { agent: AgentId },
    /// Send one API request (docs/api.md) as JSON, from JSON or stdin, and
    /// print the JSON answer: anything the app does. `{"op":"watch"}`
    /// prints one JSON line per event.
    Api {
        /// The request, such as {"op":"list"}. Read from stdin when left out.
        request: Option<String>,
    },
    /// What an agent's terminal shows now: its status and the last lines,
    /// as plain text. Reads only; nothing is typed.
    Screen {
        agent: AgentId,
        /// How many lines from the end.
        #[arg(long, default_value_t = dine_proto::SCREEN_LINES)]
        lines: u32,
    },
    /// Send Esc to an agent's terminal, as you would press it: stops what it
    /// does now (a hung tool), and types nothing else.
    Interrupt { agent: AgentId },
    /// Give an agent a name of your own, listed (in `dine ls`, the app,
    /// notifications and transcripts) in place of its first message. An
    /// empty name ("") clears it. Starts nothing.
    Rename {
        /// The agent; with --group, its sandbox or any agent in it.
        agent: AgentId,
        name: String,
        /// Name the group the sandbox's agents are listed under in the app
        /// instead, in place of its repositories or folder.
        #[arg(long)]
        group: bool,
    },
    /// Stop a workspace's sandbox. Agents resume on `dine start`.
    Stop { workspace: WorkspaceId },
    /// Start a stopped workspace and resume its agents.
    Start { workspace: WorkspaceId },
    /// Pause a sandbox to give its memory back, keeping its disk: refused
    /// while any agent in it works, waits for input or has a terminal
    /// attached. It starts again on its own when anything needs it.
    Pause {
        /// The sandbox, or any agent in it.
        agent: AgentId,
    },
    /// The full log of the sandbox's last failure: the error, the command
    /// dine ran, how it ended, all it printed, its unit's journal and the
    /// end of the sandbox's own logs.
    Logs { workspace: WorkspaceId },
    /// Continue this clone's work in a new sandbox: its branches, its
    /// uncommitted and untracked files and its newest Claude Code
    /// conversation go in, and the sandbox's Claude Code resumes it. The
    /// prompt, if any, is sent once it has. Credentials as `dine new`.
    Handoff {
        /// A message for the agent once it has resumed.
        prompt: Option<String>,
        /// The clone (default: the one this runs in).
        #[arg(long, value_name = "DIR")]
        dir: Option<std::path::PathBuf>,
        /// The session to resume (default: the newest of this clone).
        #[arg(long, conflicts_with = "no_session")]
        session: Option<String>,
        /// The code only: the agent starts a new conversation.
        #[arg(long)]
        no_session: bool,
        /// Print the agent id and return instead of attaching.
        #[arg(long)]
        no_attach: bool,
        #[arg(long = "cred", conflicts_with = "no_creds")]
        credentials: Vec<String>,
        #[arg(long)]
        no_creds: bool,
        #[command(flatten)]
        github: cli_connect::GithubArgs,
        /// Send it without asking (it lists what goes first).
        #[arg(long, short)]
        yes: bool,
    },
    /// Bring a sandbox's work here, to continue it on this computer: the
    /// project's branches and its uncommitted and untracked files into the
    /// clone this runs in (or a new one), and its Claude Code conversation,
    /// so `claude --resume` goes on with it. Stops, changing nothing, when
    /// the clone has uncommitted changes. See docs/work-handoff.md.
    Pull {
        workspace: WorkspaceId,
        /// The project, when the sandbox has several.
        project: Option<String>,
        /// Put it in DIR (a clone of the project, or a new folder).
        #[arg(long, value_name = "DIR")]
        into: Option<std::path::PathBuf>,
        /// Set uncommitted changes aside with git stash first.
        #[arg(long)]
        stash: bool,
        /// The code only, not the conversation: dined does not read it.
        #[arg(long)]
        no_session: bool,
        /// Also take changes to files that run commands by themselves
        /// (.claude/, .mcp.json, .envrc, .vscode/, git hooks).
        #[arg(long)]
        trust_config: bool,
        /// Save the pack to FILE instead of running it (sh FILE runs it).
        /// With --no-session, a pack of the code only.
        #[arg(long, value_name = "FILE", conflicts_with_all = ["into", "stash", "trust_config"])]
        save: Option<std::path::PathBuf>,
    },
    /// Every request dine made for the sandbox with a credential it never
    /// holds (a cluster), and every one it refused, oldest first. `dine
    /// audit net` is every sandbox's network audit log.
    #[command(args_conflicts_with_subcommands = true)]
    Audit {
        #[command(subcommand)]
        cmd: Option<cli_audit::AuditCmd>,
        workspace: Option<WorkspaceId>,
    },
    /// Delete a workspace and its sandbox. Its transcript is stored a
    /// last time first; if that fails, nothing is deleted.
    Rm {
        workspace: WorkspaceId,
        /// Delete it even when its transcript cannot be stored.
        #[arg(long)]
        force: bool,
    },
    /// Open a port served inside a sandbox in this computer's browser.
    Open {
        workspace: WorkspaceId,
        /// Defaults to the only listening port.
        port: Option<u16>,
        /// Print the URL without opening a browser.
        #[arg(long)]
        no_browser: bool,
    },
    /// Serve the web app on this computer at http://127.0.0.1:7433/.
    App {
        #[arg(long, default_value_t = 7433)]
        port: u16,
        /// Where previews open, e.g. https://preview.example.net. Defaults to
        /// this host on the next port.
        #[arg(long)]
        preview_origin: Option<String>,
    },
    /// Serve the web app on this machine's private network address too, for
    /// a phone on the same Wi-Fi: `on`, `off`, or without either, whether it
    /// is on. Plain HTTP: use it only on a network you trust.
    LanApp {
        #[arg(value_parser = ["on", "off"])]
        state: Option<String>,
    },
    /// Self-update: this machine installs each newer signed build of its
    /// channel, one machine of the fleet at a time, and puts the old one
    /// back when the new dined fails its health check. Without options,
    /// the status. See docs/deploy.md.
    Update(cli_update::UpdateArgs),
    /// GitHub: `usage` shows where the tokens' hourly limits went.
    Github {
        #[command(subcommand)]
        cmd: cli_github::GithubCmd,
    },
    /// Installs a staged build and restarts dined on it, putting the old
    /// one back if the new one does not come up. Started by dined in a
    /// unit of its own.
    /// This control plane's own state, on the machine.
    State {
        #[command(subcommand)]
        cmd: StateCmd,
    },
    /// This build, as JSON: commit, serial, version, and the newest state
    /// layout it reads (`state_version`), for installers and self-update
    /// to refuse a build that would act on newer state.
    #[command(hide = true)]
    BuildInfo,
    /// For installers: whether this build may replace the installed dine
    /// `--over` (no downgrade unless DINE_ALLOW_DOWNGRADE=1, never onto
    /// newer state), or whether the build `--put-back` may run again on
    /// this machine's state. Exits non-zero, saying why, when not.
    #[command(hide = true)]
    InstallCheck {
        #[arg(long)]
        over: Option<std::path::PathBuf>,
        #[arg(long)]
        put_back: Option<std::path::PathBuf>,
    },
    #[command(hide = true)]
    UpdateApply {
        #[arg(long)]
        dir: std::path::PathBuf,
        #[arg(long)]
        commit: String,
        #[arg(long)]
        serial: u64,
        #[arg(long)]
        version: String,
    },
    /// The deploy gate around a dined restart: `save FILE` before it,
    /// `compare FILE` after, which fails listing every sandbox and agent
    /// the restart disturbed. See docs/deploy.md.
    DeployCheck {
        #[command(subcommand)]
        cmd: DeployCheckCmd,
    },
    /// Let another machine join this fleet: prints a dine join command.
    Invite,
    /// Join the fleet of another machine, with the token from its dine invite.
    Join { token: String },
    /// List the fleet's machines and devices.
    Fleet,
    /// List the agents `--agent` starts by id, and whether each is ready.
    Presets,
    /// The models agents can start on, by provider, with the credential each
    /// needs: all providers, or one provider's models (or models matching).
    Models { filter: Option<String> },
    /// Remove a client or machine from the fleet for good.
    Revoke { id: String },
    /// The relay every machine and device of the fleet uses: dine relay
    /// set https://relay.example.com, dine relay reset, or dine relay to show it.
    Relay {
        #[command(subcommand)]
        cmd: Option<RelayCmd>,
    },
    /// Manage the fleet's machines.
    Machine {
        #[command(subcommand)]
        cmd: MachineCmd,
    },
    /// Add or remove projects in a running sandbox.
    Project {
        #[command(subcommand)]
        cmd: cli_policy::ProjectCmd,
    },
    /// Start another agent in a running sandbox: dine agent <ws> --agent codex "prompt"
    Agent {
        workspace: WorkspaceId,
        #[arg(long, short)]
        agent: String,
        prompt: Option<String>,
        #[arg(long)]
        no_attach: bool,
        /// Refuse unless the sandbox is bare (`dine new --bare`): the agent
        /// then never lands in a sandbox with your profile.
        #[arg(long)]
        bare: bool,
    },
    /// Allow or forbid a sandbox's agents to start other agents with `dine`
    /// inside it: off, children, or grandchildren (children that may start
    /// their own). Takes effect at once.
    Delegate {
        workspace: WorkspaceId,
        /// off, children or grandchildren.
        level: String,
    },
    /// Start the sandbox's Chrome (or stop it with --off). Watch and click it
    /// from the app. `dine browser profile` keeps your sign-ins for it.
    #[command(args_conflicts_with_subcommands = true)]
    Browser {
        #[command(subcommand)]
        cmd: Option<cli_browser::BrowserCmd>,
        workspace: Option<WorkspaceId>,
        #[arg(long)]
        off: bool,
    },
    /// Admit a device by the key its sign-in screen shows.
    Device {
        #[command(subcommand)]
        cmd: cli_signin::DeviceCmd,
    },
    /// List a person who may sign in through the sign-in proxy, with a
    /// role: the first owner is listed this way, at the control plane
    /// (docs/users.md).
    User {
        #[command(subcommand)]
        cmd: UserCmd,
    },
    /// Pin the LAN-open sign-in proxy's address and print the reverse-proxy
    /// config that sends dined its secret.
    LanProxy {
        /// The proxy's IP address, as dined sees it (repeat for more).
        /// None: any address may connect, with the secret.
        #[arg(long)]
        address: Vec<std::net::IpAddr>,
        /// The app's host name in the router rule (default: DINE_APP_URL's).
        #[arg(long)]
        host: Option<String>,
    },
    /// Write the web app this dine serves into DIR, with SHA256SUMS of its
    /// files: the build the iPhone app bundles (docs/ios.md).
    WebExport { dir: std::path::PathBuf },
    /// Print the web app's config.json: this fleet's machines.
    WebConfig {
        /// Also make the app talk to this machine over a WebSocket (LAN-open mode).
        #[arg(long)]
        websocket: Option<String>,
    },
    /// The git identity, instructions, skills and memory every agent gets.
    Profile {
        #[command(subcommand)]
        cmd: Option<cli_profile::ProfileCmd>,
    },
    /// Connect a service with an API token (`dine connect cloudflare`), and
    /// the OAuth clients accounts connect through (Settings > Connectors).
    Connect {
        #[command(subcommand)]
        cmd: cli_connect::ConnectCmd,
    },
    /// The speech servers voice uses (Settings > Connectors > Speech).
    Voice {
        #[command(subcommand)]
        cmd: cli_voice::VoiceCmd,
    },
    /// What agents asked to do with a credential granted with approval
    /// (dine cred grant --ask): list them, show one, approve or decline it.
    Approvals {
        #[command(subcommand)]
        cmd: Option<cli_approvals::ApprovalsCmd>,
    },
    /// The mail server notification emails go through.
    Mail {
        #[command(subcommand)]
        cmd: cli_mail::MailCmd,
    },
    /// Store credentials and grant them to sandboxes.
    Cred {
        #[command(subcommand)]
        cmd: cli_policy::CredCmd,
    },
    /// Credential plug-ins: programs the owner installs on this machine to
    /// log in to a service for sandboxes (Redis AUTH, say); the secret
    /// stays on the control plane and in the plug-in.
    CredPlugin {
        #[command(subcommand)]
        cmd: cli_cred_plugin::CredPluginCmd,
    },
    /// Databases agents query through dined's database proxy: the
    /// password stays on the control plane.
    Db {
        #[command(subcommand)]
        cmd: cli_db::DbCmd,
    },
    /// AWS, GCP and Azure accounts agents use through dined: the secret
    /// stays on the control plane, sandboxes get only placeholders.
    Cloud {
        #[command(subcommand)]
        cmd: cli_cloud::CloudCmd,
    },
    /// Kubernetes clusters agents use through dined's API proxy: the
    /// token or client key stays on the control plane.
    Kube {
        #[command(subcommand)]
        cmd: cli_kube::KubeCmd,
    },
    /// SSH keys agents log in with: kept on the control plane; dined makes
    /// each login itself, only to the key's hosts.
    SshKey {
        #[command(subcommand)]
        cmd: cli_ssh::SshKeyCmd,
    },
    /// Change which hosts a sandbox can reach.
    Net {
        #[command(subcommand)]
        cmd: cli_policy::NetCmd,
    },
    /// Mount a host directory into a running sandbox. Restarts it.
    ///
    /// Without --ro the agent can change the folder, so do not run git on
    /// the host inside a writable mount afterwards: an agent could have left
    /// git hooks, config or core.fsmonitor there that would run as you the
    /// next time you use git in that folder. Mount it --ro, or clone the
    /// repository inside the sandbox with `dine project add`.
    Mount {
        workspace: WorkspaceId,
        host: String,
        guest: String,
        /// The sandbox can read but not change the files.
        #[arg(long)]
        ro: bool,
    },
    /// Remove a mount from a sandbox. Restarts it.
    Unmount {
        workspace: WorkspaceId,
        guest: String,
    },
    /// Workflows (also `dine workflows`): saved agents with their own locked
    /// settings (agent, model, credentials, network, machine), started as they are.
    #[command(visible_alias = "workflows")]
    Agents {
        #[command(subcommand)]
        cmd: cli_agents::AgentsCmd,
    },
    /// Agents' conversations, kept after their sandboxes are deleted.
    Transcript {
        #[command(subcommand)]
        cmd: cli_transcripts::TranscriptCmd,
    },
    /// Work that starts on its own: new agents or prompts, once or on a cron.
    Schedule {
        #[command(subcommand)]
        cmd: cli_schedule::ScheduleCmd,
    },
    /// Resize a sandbox: CPUs, memory, disk. Says first whether it applies
    /// live or restarts the sandbox (the agents resume), and how much room
    /// the machine has.
    Set {
        workspace: WorkspaceId,
        #[arg(long)]
        cpus: Option<u32>,
        /// Like 2G or 512M, in steps of 128M.
        #[arg(long)]
        memory: Option<String>,
        /// Like 20G. A disk only grows.
        #[arg(long)]
        disk: Option<String>,
        /// Only show what would happen.
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Subcommand)]
enum RelayCmd {
    /// Move the whole fleet onto this relay, and off n0's public relays.
    Set { url: String },
    /// Move the whole fleet back onto n0's public relays.
    Reset,
    /// Run the fleet's own relay on this host: installs iroh-relay, its
    /// config and a user service, and has dined admit only fleet members.
    Enable {
        /// The relay's DNS name; its A/AAAA record points at this host.
        #[arg(long)]
        host: String,
        /// Email for the Let's Encrypt account.
        #[arg(long)]
        contact: String,
        /// Where dined answers the relay's access checks, on 127.0.0.1.
        #[arg(long, default_value_t = dine::relay_host::ACCESS_PORT)]
        access_port: u16,
        /// Also serve Connect AWS's callback on TCP 7843 of every address,
        /// the one dine listener that answers the internet on purpose
        /// (docs/relay.md). Without it, one served before is stopped.
        #[arg(long)]
        aws_callback: bool,
    },
    /// Stop running the relay on this host.
    Disable,
    /// Let one key that is not in the fleet yet onto this host's relay for
    /// a while, so a new machine can `dine join` (or a device ask to sign
    /// in) through it. The relay admits nobody else who is not a member.
    Admit {
        /// The new machine's id (`dine fleet` on it) or the device's key.
        key: String,
        #[arg(long, default_value_t = 10)]
        minutes: u64,
    },
    /// What the relay on this host needs, and the command for what is missing.
    Check,
    /// As root, once: lets the relay binary bind ports 80 and 443.
    AllowPorts {
        /// The relay binary (default: this user's).
        binary: Option<std::path::PathBuf>,
    },
    /// Downloads and checks the pinned iroh-relay into DIR (the tests use it).
    #[command(hide = true)]
    Fetch { dir: std::path::PathBuf },
    /// Connect AWS's public callback (run by dine-connect-callback.service):
    /// leaves each stack's report for dined in DIR. See docs/relay.md.
    #[command(hide = true)]
    Callback {
        #[arg(long, default_value = "[::]:7843")]
        listen: String,
        /// Where its certificate and inbox are.
        #[arg(long)]
        dir: std::path::PathBuf,
        /// The relay's host name, for a certificate made the first time.
        #[arg(long)]
        host: String,
    },
    /// Asks dined's access check about machine ID on 127.0.0.1:PORT, from
    /// this process (`relay check` runs it in the relay's service).
    #[command(hide = true)]
    ProbeAccess {
        #[arg(long)]
        port: u16,
        #[arg(long)]
        id: String,
    },
}

#[derive(Subcommand)]
enum DeployCheckCmd {
    /// Saves every sandbox and agent as dined reports them now, once each
    /// running agent's pid is known, and whether its terminal attaches.
    Save { file: std::path::PathBuf },
    /// Compares what dined reports now with FILE; fails with the differences.
    Compare { file: std::path::PathBuf },
}

#[derive(Subcommand)]
enum MachineCmd {
    /// Rename a machine everywhere: dine machine rename <id|name> <new name>
    Rename {
        /// The machine's id or current name, as `dine fleet` lists them.
        machine: String,
        /// 1 to 32 letters, digits, spaces, dots, dashes and underscores.
        name: String,
    },
    /// This machine's settings: the models Pi offers in its sandboxes, Pi's
    /// default model, and the hosts on its network sandboxes may reach.
    Show,
    /// Change this machine's settings for sandboxes made from now on. Only
    /// the options given change.
    Set {
        /// A Pi models.json file with providers beyond Pi's own (`-` reads
        /// standard input, `none` removes it).
        #[arg(long, value_name = "FILE")]
        pi_models: Option<String>,
        /// The model Pi starts on, `provider/model` (`none`: Claude).
        #[arg(long, value_name = "PROVIDER/MODEL")]
        pi_default_model: Option<String>,
        /// Hosts on this machine's network every new sandbox may reach on
        /// TCP 443, separated by commas or spaces (`none` for none).
        #[arg(long, value_name = "HOSTS")]
        lan_hosts: Option<String>,
        /// A private network this machine is on, `name:wireguard:range[,range]`
        /// (for example `wg-ops:wireguard:10.20.0.0/24`); repeat for several.
        /// Replaces the list; `none` for none. dine does not set the network up.
        #[arg(long = "network", value_name = "NAME:KIND:RANGES")]
        networks: Vec<String>,
        /// CPUs a new sandbox gets when `dine new` names none (`none`: half
        /// this machine's, 4 to 16).
        #[arg(long, value_name = "N")]
        sandbox_cpus: Option<String>,
        /// Memory a new sandbox gets when `dine new` names none, like 16G
        /// (`none`: a quarter of this machine's, 4 to 16 GB).
        #[arg(long, value_name = "SIZE")]
        sandbox_memory: Option<String>,
        /// A script dine runs as root in a copy of the base image, to make
        /// this machine's own image with the tools you add (`-` reads
        /// standard input, `none` removes it). Waits for the build and shows
        /// what the script printed if it fails. New sandboxes start from the
        /// last image that built; sandboxes made before keep theirs, and
        /// bare ones start from the plain base. It runs with the internet
        /// and no credential or folder of yours: put no secret in it, as
        /// every new sandbox's image holds what it leaves. At the machine
        /// only.
        #[arg(long, value_name = "FILE")]
        setup_script: Option<String>,
        /// Make this machine the fleet's control plane, which holds the
        /// fleet's state. Makes the database key and the systemd drop-in
        /// that hands it to dined, then restarts dined in its new role.
        /// Only the control plane hands its role on: run this first on the
        /// machine that takes it (to prepare it), then on the control plane
        /// with `--to` naming that machine.
        #[arg(long)]
        control_plane: bool,
        /// With --control-plane, on the control plane: the machine (id or
        /// name) that takes the role over.
        #[arg(long, value_name = "MACHINE", requires = "control_plane")]
        to: Option<String>,
    },
    /// What this machine needs as the fleet's control plane or a worker,
    /// and what is missing, with the dine command that fixes each.
    Check,
    /// On the control plane: which sandbox on which machine holds which
    /// credentials and why, and the log of every grant, refusal and handout.
    Grants,
}

async fn machine_settings(c: Client) -> anyhow::Result<dine_proto::MachineSettings> {
    match c.request(&Request::MachineSettingsGet).await? {
        Response::MachineSettings { settings } => Ok(settings),
        other => {
            ok(other)?;
            anyhow::bail!("dined answered without its settings")
        }
    }
}

/// `dine machine check`: the control plane as this machine sees it, and
/// what this host lacks for its role. Fails when anything is missing.
async fn machine_check(paths: &dine::paths::Paths) -> anyhow::Result<()> {
    let status = match Client::connect(&paths.socket).await {
        Err(e) => anyhow::bail!("dined is not running here ({e}); start it with the installer"),
        Ok(c) => match c.request(&Request::ControlPlaneStatus).await? {
            Response::ControlPlaneStatus { status } => status,
            other => {
                ok(other)?;
                anyhow::bail!("dined answered without its status")
            }
        },
    };
    let mut missing = 0;
    let mut line = |ok: bool, what: String, fix: &str| {
        let mark = if ok { "ok  " } else { "MISSING" };
        println!("{mark} {what}");
        if !ok {
            missing += 1;
            if !fix.is_empty() {
                println!("        {fix}");
            }
        }
    };
    match status.here {
        true => {
            println!("This machine is the fleet's control plane.");
            let host = dine::host::Host::from_env(paths.data.clone());
            for c in dine::host::check_control_plane(&host) {
                line(c.ok, c.what, &c.fix);
            }
            line(
                status.key_from_systemd || !host.unit_dir.join("dined.service").exists(),
                match status.key_from_systemd {
                    true => "dined got the key from systemd".into(),
                    false => "dined read the key from its file, not from systemd".into(),
                },
                "run: dine machine set --control-plane (it restarts dined with the key)",
            );
            line(
                status.not_imported.is_empty(),
                match status.not_imported.is_empty() {
                    true => "every machine's old state is imported".into(),
                    false => format!(
                        "old state not imported yet from: {}",
                        status.not_imported.join(", ")
                    ),
                },
                "bring those machines online with this dine version; the import runs on its own",
            );
            if status.conflicts > 0 {
                println!(
                    "note {} import conflicts kept both versions: see Settings > Machines in the app",
                    status.conflicts
                );
            }
        }
        false => {
            println!(
                "This machine is a worker; the control plane is {}.",
                status.name
            );
            line(
                status.reachable,
                match &status.error {
                    None => format!("{} answers", status.name),
                    Some(e) => e.clone(),
                },
                "start dined on the control plane; only it hands its role to another machine (dine machine set --control-plane --to MACHINE)",
            );
        }
    }
    for e in &status.import_errors {
        line(
            false,
            format!("moving the fleet's state: {e}"),
            "nothing was deleted; fix the cause and the move retries on its own",
        );
    }
    anyhow::ensure!(missing == 0, "{missing} missing");
    Ok(())
}

fn print_machine(s: &dine_proto::MachineSettings) {
    let providers: Vec<String> = s
        .pi_models
        .as_deref()
        .and_then(|m| serde_json::from_str::<serde_json::Value>(m).ok())
        .and_then(|v| {
            v["providers"]
                .as_object()
                .map(|p| p.keys().cloned().collect())
        })
        .unwrap_or_default();
    let or_none = |v: &[String]| {
        if v.is_empty() {
            "none".to_owned()
        } else {
            v.join(", ")
        }
    };
    println!("Pi providers: {}", or_none(&providers));
    match &s.pi_default_model {
        Some(m) => println!("Pi default model: {m}"),
        None => println!(
            "Pi default model: {} (none set)",
            dine::presets::PI_FALLBACK_MODEL
        ),
    }
    match (s.sandbox_cpus, s.sandbox_memory_mib) {
        (None, None) => println!(
            "New sandboxes: half this machine's CPUs (4 to 16) and a quarter of its memory (4 to 16 GB)"
        ),
        (cpus, memory) => println!(
            "New sandboxes: {}, {}",
            cpus.map_or(
                "half this machine's CPUs (4 to 16)".to_owned(),
                |c| format!("{c} CPUs")
            ),
            memory.map_or("a quarter of its memory (4 to 16 GB)".to_owned(), |m| {
                dine::resize::size(m)
            }),
        ),
    }
    println!("LAN hosts: {}", or_none(&s.lan_hosts));
    let nets: Vec<String> = s.networks.iter().map(|n| n.to_string()).collect();
    println!("Networks: {}", or_none(&nets));
}

/// Relay URLs as iroh writes them may end in a slash.
fn same_relay(a: &str, b: &str) -> bool {
    a.trim_end_matches('/') == b.trim_end_matches('/')
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    // dined answers every request in one large future, which in a debug
    // build is close to tokio's default 2 MiB thread stack: 8 MiB leaves room.
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_stack_size(8 << 20)
        .build()
        .expect("tokio runtime");
    if matches!(cli.cmd, Cmd::Daemon { .. }) {
        // A plain thread outside the runtime: it still runs when every
        // worker is blocked, and dined logs nothing.
        dine::stuck::watch(
            rt.handle().clone(),
            dine::stuck::EVERY,
            dine::stuck::LIMIT,
            |report| dine::stuck::exit_with(&report),
        );
    }
    let done = rt.block_on(async {
        let r = run(cli).await;
        dine::remote::close().await;
        r
    });
    match done {
        Ok(code) => code,
        Err(e) => {
            eprintln!("dine: {e:#}");
            ExitCode::FAILURE
        }
    }
}

/// Whether `cmd` may go to another machine with `--on`: only commands
/// that do nothing but ask a dined, so none acts on this host while
/// meaning another. Anything not listed is refused.
fn reaches_another_machine(cmd: &Cmd) -> bool {
    match cmd {
        Cmd::New { .. }
        | Cmd::Doctor
        | Cmd::Ls { .. }
        | Cmd::Attach { .. }
        | Cmd::Kill { .. }
        | Cmd::Send { .. }
        | Cmd::Messages { .. }
        | Cmd::Api { .. }
        | Cmd::Screen { .. }
        | Cmd::Interrupt { .. }
        | Cmd::Rename { .. }
        | Cmd::Stop { .. }
        | Cmd::Start { .. }
        | Cmd::Pause { .. }
        | Cmd::Logs { .. }
        | Cmd::Vitals { .. }
        | Cmd::Pull { .. }
        | Cmd::Handoff { .. }
        | Cmd::Audit { .. }
        | Cmd::Github { .. }
        | Cmd::Rm { .. }
        | Cmd::Open { .. }
        | Cmd::Fleet
        | Cmd::Presets
        | Cmd::Revoke { .. }
        | Cmd::Project { .. }
        | Cmd::Agent { .. }
        | Cmd::Delegate { .. }
        | Cmd::Browser { .. }
        | Cmd::Net { .. }
        | Cmd::Unmount { .. }
        | Cmd::Agents { .. }
        | Cmd::Schedule { .. }
        | Cmd::Transcript { .. }
        | Cmd::Set { .. }
        | Cmd::Update(_)
        | Cmd::Cred { .. }
        | Cmd::Cloud { .. } => true,
        // Pinning without keys scans the host from this machine's network.
        Cmd::SshKey { cmd } => !matches!(
            cmd,
            cli_ssh::SshKeyCmd::Pin { keys, .. } if keys.is_empty()
        ),
        // The control plane's setup and check are this host's files.
        Cmd::Machine { cmd } => match cmd {
            MachineCmd::Show | MachineCmd::Rename { .. } => true,
            // The setup script is set at the machine itself: it runs as
            // root in every new sandbox's image there.
            MachineCmd::Set {
                control_plane,
                setup_script,
                ..
            } => !control_plane && setup_script.is_none(),
            _ => false,
        },
        _ => false,
    }
}

async fn run(cli: Cli) -> anyhow::Result<ExitCode> {
    let paths = Paths::from_env();
    let connect = || Client::connect(&paths.socket);
    if let Some(target) = &cli.target {
        if !reaches_another_machine(&cli.cmd) {
            anyhow::bail!(
                "--on is for commands that ask a machine's dined, not for this machine's own setup"
            );
        }
        dine::remote::aim(&paths, target).await?;
    }
    if cli.json {
        let Some(req) = cli_json::request_for(&cli.cmd) else {
            anyhow::bail!("--json is only for commands that list or show something");
        };
        let resp = connect().await?.request(&req).await?;
        println!("{}", serde_json::to_string_pretty(&resp)?);
        return Ok(match resp {
            Response::Error { .. } => ExitCode::FAILURE,
            _ => ExitCode::SUCCESS,
        });
    }
    match cli.cmd {
        Cmd::Egress { data } => {
            tracing_subscriber::fmt()
                .with_env_filter(
                    tracing_subscriber::EnvFilter::try_from_default_env()
                        .unwrap_or_else(|_| "info".into()),
                )
                .with_writer(std::io::stderr)
                .with_ansi(false)
                .init();
            dine::egress::run(&data).await?;
        }
        Cmd::SpritePipe => {
            let status = dine::sprites::run_pipe(tokio::io::stdin(), tokio::io::stdout()).await?;
            return Ok(ExitCode::from(u8::try_from(status).unwrap_or(1)));
        }
        Cmd::Daemon {
            lan_open,
            relay_access,
        } => {
            tracing_subscriber::fmt()
                .with_env_filter(
                    tracing_subscriber::EnvFilter::try_from_default_env()
                        .unwrap_or_else(|_| "info".into()),
                )
                .with_writer(std::io::stderr)
                .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr()))
                .init();
            let lan_open = lan_open || std::env::var("DINE_LAN_OPEN").is_ok_and(|v| v == "1");
            let relay_access = relay_access.or_else(|| std::env::var("DINE_RELAY_ACCESS").ok());
            if dine::daemon::run(paths, lan_open, relay_access).await?
                == dine::daemon::Stopped::RestartInPlace
            {
                // The same program and arguments, in this process: a fresh
                // endpoint, with nothing cached from the old relay.
                use std::os::unix::process::CommandExt;
                let mut args = std::env::args_os();
                let program = args.next().unwrap_or_else(|| "dine".into());
                let e = std::process::Command::new(program).args(args).exec();
                anyhow::bail!("could not restart dined in place: {e}");
            }
        }
        Cmd::New {
            args,
            agent,
            no_attach,
            credentials,
            no_creds,
            github,
            net,
            delegate,
            browser_profiles,
            bare,
            model,
            instructions,
            effort,
            cpus,
            memory,
            files,
        } => {
            let network = net.network()?;
            let mut attached = Vec::new();
            for f in &files {
                attached.push(cli_files::upload(&paths, f).await?);
            }
            let memory_mib = memory.as_deref().map(cli_policy::parse_mib).transpose()?;
            let tune = dine_proto::StartTune {
                model,
                instructions,
                effort,
                size: (cpus.is_some() || memory_mib.is_some())
                    .then_some(dine_proto::schedule::Size { cpus, memory_mib }),
                resume: None,
                sign_in: false,
                place: dine::remote::place(),
                github: cli_connect::github_ask(&paths, github.ask()).await?,
            };
            if tune.place == dine_proto::Place::Sprite {
                eprintln!(
                    "This agent runs on a Fly.io Sprite. Anything you sign in to inside it is kept by Fly.io."
                );
            }
            let credentials = match (no_creds, credentials.is_empty()) {
                (true, _) => Some(Vec::new()),
                (false, true) => None,
                (false, false) => Some(credentials),
            };
            let (projects, prompt) = split_new_args(args);
            let agent = match (agent, &tune.model) {
                (Some(a), _) => a,
                (None, Some(m)) => {
                    let h = cli_models::harness_for(connect().await?, m).await?;
                    eprintln!(
                        "{m} runs in {}",
                        dine::presets::find(&h).map_or(h.as_str(), |p| p.name)
                    );
                    h
                }
                (None, None) => unreachable!("clap requires --agent without --model"),
            };
            let spec = AgentSpec {
                harness: Harness::from_cli(&agent),
                prompt,
            };
            let id = match dine::device_key::send(
                &paths,
                &Request::New {
                    projects,
                    agent: spec,
                    credentials,
                    files: attached,
                    network,
                    delegate: delegate.level(),
                    browser_profiles,
                    bare: bare.bare(),
                    tune,
                },
            )
            .await?
            {
                Response::Created { agent, notes } => {
                    notes.iter().for_each(|n| eprintln!("{n}"));
                    agent
                }
                other => return fail(other),
            };
            if no_attach {
                println!("{id}");
                return Ok(ExitCode::SUCCESS);
            }
            eprintln!("agent {id}");
            wait_started(&paths, &id).await?;
            return dine::attach::interactive(connect().await?, &id).await;
        }
        Cmd::Setup => {
            eprintln!("building the sandbox base image; this takes about a minute the first time");
            ok(connect().await?.request(&Request::Prepare).await?)?;
            println!("ready");
        }
        Cmd::Doctor => return doctor(connect().await, &paths).await,
        Cmd::Vitals { workspace, range } => {
            cli_vitals::show(connect().await?, &workspace, range.as_deref()).await?
        }
        Cmd::Ls { ids, range } => {
            let (workspaces, memory, disk) = match connect().await?.request(&Request::List).await? {
                Response::Workspaces {
                    workspaces,
                    memory,
                    disk,
                } => (workspaces, memory, disk),
                other => return fail(other),
            };
            if ids {
                workspaces.iter().for_each(|w| println!("{}", w.id));
            } else {
                let ranged = match &range {
                    Some(r) => Some(cli_vitals::ranged(connect, &workspaces, r).await?),
                    None => None,
                };
                print_table(&workspaces, ranged.as_ref());
                if let Some(m) = memory {
                    print_memory(&m);
                }
                if let Some(d) = disk {
                    print_disk(&d);
                }
            }
        }
        Cmd::Attach { agent } => return dine::attach::interactive(connect().await?, &agent).await,
        Cmd::Send {
            agent,
            text,
            now,
            no_wait,
            timeout,
        } => {
            let wait = (!no_wait).then(|| Duration::from_secs(timeout));
            cli_messages::send(&paths, agent, text, now, wait).await?
        }
        Cmd::Messages { agent } => cli_messages::messages(&paths, agent).await?,
        Cmd::Api { request } => return cli_api::run(&paths, request).await,
        Cmd::Screen { agent, lines } => cli_messages::screen(&paths, agent, lines).await?,
        Cmd::Interrupt { agent } => cli_messages::interrupt(&paths, agent).await?,
        Cmd::Rename { agent, name, group } => {
            let req = match group {
                true => Request::RenameGroup {
                    workspace: agent.workspace,
                    name: Some(name),
                },
                false => Request::RenameAgent {
                    agent,
                    name: Some(name),
                },
            };
            ok(connect().await?.request(&req).await?)?
        }
        Cmd::Model { cmd } => cli_models::model(connect().await?, cmd).await?,
        Cmd::Provider { cmd } => cli_models::provider(async || connect().await, cmd).await?,
        Cmd::Kill { agent } => ok(connect()
            .await?
            .request(&Request::StopAgent { agent })
            .await?)?,
        Cmd::Stop { workspace } => ok(connect()
            .await?
            .request(&Request::Stop { workspace })
            .await?)?,
        Cmd::Start { workspace } => ok(connect()
            .await?
            .request(&Request::Start { workspace })
            .await?)?,
        Cmd::Pause { agent } => ok(connect()
            .await?
            .request(&Request::Pause {
                workspace: agent.workspace,
            })
            .await?)?,
        Cmd::Audit {
            cmd: Some(cli_audit::AuditCmd::Net(args)),
            ..
        } => {
            let r = connect()
                .await?
                .request(&args.request(dine::netlog::now_ms())?)
                .await?;
            print!("{}", cli_audit::render(r, args.summary)?);
        }
        Cmd::Audit {
            cmd: Some(cli_audit::AuditCmd::Verify),
            ..
        } => {
            let r = connect().await?.request(&Request::NetVerify).await?;
            let (text, whole) = cli_audit::render_verified(r)?;
            print!("{text}");
            if !whole {
                return Ok(ExitCode::FAILURE);
            }
        }
        Cmd::Audit {
            cmd: None,
            workspace,
        } => {
            let Some(workspace) = workspace else {
                anyhow::bail!("dine audit takes a sandbox, or net or verify");
            };
            match connect()
                .await?
                .request(&Request::SandboxAudit { workspace })
                .await?
            {
                Response::Audit { entries } => {
                    for e in entries {
                        let when = jiff::Timestamp::from_second(e.at as i64)
                            .map(|t| t.to_string())
                            .unwrap_or_default();
                        let end = match (&e.refused, e.status) {
                            (Some(why), _) => format!("refused: {why}"),
                            (None, Some(s)) => s.to_string(),
                            (None, None) => String::new(),
                        };
                        println!(
                            "{when} {} {} {} {} {end}",
                            e.service, e.credential, e.action, e.resource
                        );
                    }
                }
                Response::Error { message } => anyhow::bail!(message),
                other => anyhow::bail!("unexpected answer: {other:?}"),
            }
        }
        Cmd::Handoff {
            prompt,
            dir,
            session,
            no_session,
            no_attach,
            credentials,
            no_creds,
            github,
            yes,
        } => {
            let credentials = match (no_creds, credentials.is_empty()) {
                (true, _) => Some(Vec::new()),
                (false, true) => None,
                (false, false) => Some(credentials),
            };
            let dir = match dir {
                Some(d) => d,
                None => std::env::current_dir()?,
            };
            let session = match no_session {
                true => cli_handoff::Session::None,
                false => session.map_or(cli_handoff::Session::Newest, cli_handoff::Session::Id),
            };
            let id = cli_handoff::handoff(
                &paths,
                &dir,
                session,
                prompt,
                credentials,
                cli_connect::github_ask(&paths, github.ask()).await?,
                yes,
            )
            .await?;
            if no_attach {
                println!("{id}");
                return Ok(ExitCode::SUCCESS);
            }
            eprintln!("agent {id}");
            wait_started(&paths, &id).await?;
            return dine::attach::interactive(connect().await?, &id).await;
        }
        Cmd::Pull {
            workspace,
            project,
            into,
            stash,
            no_session,
            trust_config,
            save,
        } => {
            let mut args: Vec<std::ffi::OsString> = Vec::new();
            if let Some(d) = into {
                args.extend(["--into".into(), d.into_os_string()]);
            }
            for (on, flag) in [
                (stash, "--stash"),
                (no_session, "--no-session"),
                (trust_config, "--trust-config"),
            ] {
                if on {
                    args.push(flag.into());
                }
            }
            let code = cli_pull::pull(&paths, workspace, project, no_session, args, save).await?;
            if code != 0 {
                return Ok(ExitCode::from(code));
            }
        }
        Cmd::Logs { workspace } => {
            match connect()
                .await?
                .request(&Request::FailureLog {
                    workspace: workspace.clone(),
                })
                .await?
            {
                Response::FailureLog { log: Some(log) } => print!("{log}"),
                Response::FailureLog { log: None } => {
                    println!("{workspace} has not failed, so there is no failure log")
                }
                Response::Error { message } => anyhow::bail!(message),
                other => anyhow::bail!("unexpected reply: {other:?}"),
            }
        }
        Cmd::Rm { workspace, force } => ok(connect()
            .await?
            .request(&Request::Remove { workspace, force })
            .await?)?,
        Cmd::Open {
            workspace,
            port,
            no_browser,
        } => {
            let port = match port {
                Some(p) => p,
                None => {
                    let w = list(&paths)
                        .await?
                        .into_iter()
                        .find(|w| w.id == workspace)
                        .ok_or_else(|| anyhow::anyhow!("no workspace {workspace}"))?;
                    match w.ports.as_slice() {
                        [p] => *p,
                        [] => anyhow::bail!("nothing is listening in {workspace} yet"),
                        many => anyhow::bail!(
                            "{workspace} listens on {many:?}; name one: dine open {workspace} <port>"
                        ),
                    }
                }
            };
            dine::open::forward(&paths.socket, workspace, port, !no_browser).await?;
        }
        Cmd::App {
            port,
            preview_origin,
        } => {
            // The machines to sign in to, when this machine's dined is running.
            let mut fleet = dine::app::FleetConfig::new();
            if let Ok(Response::WebConfig {
                machines, relay, ..
            }) = async { connect().await?.request(&Request::WebConfig).await }.await
            {
                fleet.insert("machines".into(), serde_json::to_value(machines)?);
                if let Some(r) = relay {
                    fleet.insert("relay".into(), r.into());
                }
            }
            // Where "Add a device" sends a phone: `dine lan-app on`.
            if let Ok(Response::LanApp { url: Some(url) }) = async {
                connect()
                    .await?
                    .request(&Request::LanApp { on: None })
                    .await
            }
            .await
            {
                fleet.insert("lanApp".into(), url.into());
            }
            tokio::spawn(dine::update::follow_installs(paths.data.clone()));
            dine::app::serve(port, preview_origin, fleet).await?
        }
        Cmd::LanApp { state } => {
            let on = state.map(|s| s == "on");
            match connect().await?.request(&Request::LanApp { on }).await? {
                Response::LanApp { url: Some(url) } => {
                    println!("The web app is on for this network: {url}");
                    println!();
                    println!(
                        "On your phone, on the same Wi-Fi: open {url} and sign it in, or on this machine open `dine app`, Profile, Devices, Add a device, Browser, and scan the QR code."
                    );
                    println!();
                    println!("{}", dine::lan_app::WARNING);
                }
                Response::LanApp { url: None } => match on {
                    Some(false) => println!("The web app is off for this network."),
                    _ => println!(
                        "The web app is off for this network. Turn it on with `dine lan-app on`."
                    ),
                },
                other => ok(other)?,
            }
        }
        Cmd::Fleet => match connect().await?.request(&Request::Fleet).await? {
            Response::Fleet {
                machines,
                clients,
                control_plane,
                ..
            } => {
                println!("MACHINES");
                machines.iter().for_each(|m| {
                    let cp = match control_plane.as_deref() == Some(m.id.as_str()) {
                        true => "  (control plane)",
                        false => "",
                    };
                    println!("  {}  {}  {}{cp}", m.id, m.name, m.relay)
                });
                println!("CLIENTS");
                clients
                    .iter()
                    .for_each(|c| println!("  {}  {}", c.id, c.name));
            }
            other => ok(other)?,
        },
        Cmd::Models { filter } => cli_models::list(connect().await?, filter).await?,
        Cmd::Presets => match connect().await?.request(&Request::Presets).await? {
            Response::Presets { presets } => {
                println!("{:<12} {:<20} {:<10} STATUS", "ID", "NAME", "INSTALL");
                for p in presets {
                    let install = format!("{:?}", p.install).to_lowercase();
                    let note = match (&p.not_ready, &p.warning) {
                        (Some(why), _) => format!("not ready: {why}"),
                        (None, Some(w)) => format!("warning: {w}"),
                        (None, None) => "ready".into(),
                    };
                    println!("{:<12} {:<20} {:<10} {note}", p.id, p.name, install);
                }
            }
            other => ok(other)?,
        },
        Cmd::Relay { cmd } => {
            let set = |relay| async {
                ok(connect()
                    .await?
                    .request(&Request::SetRelay { relay })
                    .await?)
            };
            match cmd {
                Some(RelayCmd::Set { url }) => {
                    set(Some(url)).await?;
                    println!(
                        "Every machine of the fleet moves to it within a minute; `dine relay` shows which have."
                    );
                }
                Some(RelayCmd::Reset) => {
                    set(None).await?;
                    println!("Every machine of the fleet moves back to n0's public relays.");
                }
                Some(RelayCmd::Enable {
                    host,
                    contact,
                    access_port,
                    aws_callback,
                }) => {
                    dine::relay_host::enable(&paths, &host, &contact, access_port, aws_callback)
                        .await?
                }
                Some(RelayCmd::Disable) => dine::relay_host::disable(&paths)?,
                Some(RelayCmd::Admit { key, minutes }) => {
                    let k: iroh::PublicKey = key.trim().parse().map_err(|_| {
                        anyhow::anyhow!("{key:?} is not a machine id or device key")
                    })?;
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)?
                        .as_millis() as u64;
                    dine::relay_access::admit(&paths.data, &k, minutes, now)?;
                    println!(
                        "{} may use this host's relay for {minutes} minutes; once it is a member it stays, else it is dropped then",
                        k.fmt_short()
                    );
                }
                Some(RelayCmd::Check) => {
                    if !dine::relay_host::check(&paths).await? {
                        return Ok(ExitCode::FAILURE);
                    }
                }
                Some(RelayCmd::AllowPorts { binary }) => match binary {
                    Some(b) => dine::relay_host::allow_ports(&b)?,
                    None => {
                        let l = dine::relay_host::Layout::from(&paths);
                        dine::relay_host::allow_ports(&l.bin())?;
                    }
                },
                Some(RelayCmd::Callback { listen, dir, host }) => {
                    dine::connect_callback::run(&listen, &dir, &host).await?;
                }
                Some(RelayCmd::ProbeAccess { port, id }) => {
                    if !dine::relay_host::probe_access(port, &id).await? {
                        return Ok(ExitCode::from(dine::relay_host::PROBE_REFUSED));
                    }
                }
                Some(RelayCmd::Fetch { dir }) => {
                    println!("{}", dine::relay_host::fetch(&dir).await?.display())
                }
                None => match connect().await?.request(&Request::Fleet).await? {
                    Response::Fleet {
                        machines, relay, ..
                    } => {
                        match &relay {
                            Some(r) => println!("Fleet relay: {r}"),
                            None => println!("Fleet relay: none (n0's public relays)"),
                        }
                        println!("MACHINES");
                        for m in machines {
                            let moved = relay.as_ref().is_none_or(|r| same_relay(r, &m.relay));
                            let note = if moved { "" } else { "  (not moved yet)" };
                            println!("  {}  {}  {}{note}", m.id, m.name, m.relay);
                        }
                    }
                    other => ok(other)?,
                },
            }
        }
        Cmd::Revoke { id } => ok(connect().await?.request(&Request::Revoke { id }).await?)?,
        Cmd::Machine {
            cmd: MachineCmd::Rename { machine, name },
        } => {
            let req = Request::RenameMachine {
                machine: machine.clone(),
                name: name.clone(),
            };
            ok(connect().await?.request(&req).await?)?;
            println!(
                "renamed {machine} to {}; the other machines and devices see it on their next sync",
                name.trim()
            );
        }
        Cmd::Machine {
            cmd: MachineCmd::Show,
        } => {
            print_machine(&machine_settings(connect().await?).await?);
            // The setup script is the owner's at the machine only.
            if cli.target.is_none() {
                cli_setup::show(&paths.socket).await?;
            }
        }
        Cmd::Machine {
            cmd:
                MachineCmd::Set {
                    pi_models,
                    pi_default_model,
                    lan_hosts,
                    networks,
                    sandbox_cpus,
                    sandbox_memory,
                    setup_script,
                    control_plane,
                    to,
                },
        } => {
            if control_plane {
                // Handing the role on prepares nothing here: the machine
                // taking it was prepared first.
                if to.is_none() {
                    let host = dine::host::Host::from_env(paths.data.clone());
                    for line in dine::host::prepare_control_plane(&host)? {
                        println!("{line}");
                    }
                }
                let req = Request::ControlPlaneSet { to: to.clone() };
                ok(dine::device_key::send(&paths, &req).await?)?;
                match &to {
                    Some(m) => println!(
                        "{m} is the fleet's control plane; dined restarts there and here in the new roles, \
                         and {m} imports what every machine kept before (dine machine check shows progress)"
                    ),
                    None => println!(
                        "this machine is the fleet's control plane; dined restarts in that role and \
                         imports what every machine kept before (dine machine check shows progress)"
                    ),
                }
                if pi_models.is_none()
                    && pi_default_model.is_none()
                    && lan_hosts.is_none()
                    && networks.is_empty()
                    && sandbox_cpus.is_none()
                    && sandbox_memory.is_none()
                    && setup_script.is_none()
                {
                    return Ok(ExitCode::SUCCESS);
                }
            }
            let only_script = pi_models.is_none()
                && pi_default_model.is_none()
                && lan_hosts.is_none()
                && networks.is_empty()
                && sandbox_cpus.is_none()
                && sandbox_memory.is_none();
            if let Some(f) = setup_script {
                cli_setup::set(&paths.socket, &f).await?;
                if only_script {
                    return Ok(ExitCode::SUCCESS);
                }
            }
            let mut s = machine_settings(connect().await?).await?;
            let unless_none = |v: String| (v.trim() != "none").then_some(v);
            if let Some(f) = pi_models {
                s.pi_models = match unless_none(f) {
                    None => None,
                    Some(f) if f == "-" => Some(std::io::read_to_string(std::io::stdin())?),
                    Some(f) => {
                        Some(std::fs::read_to_string(&f).map_err(|e| anyhow::anyhow!("{f}: {e}"))?)
                    }
                };
            }
            if let Some(m) = pi_default_model {
                s.pi_default_model = unless_none(m);
            }
            if let Some(h) = lan_hosts {
                s.lan_hosts = unless_none(h).map_or_else(Vec::new, |h| {
                    h.split(|c: char| c == ',' || c.is_whitespace())
                        .filter(|h| !h.is_empty())
                        .map(str::to_owned)
                        .collect()
                });
            }
            if !networks.is_empty() {
                s.networks = match networks.as_slice() {
                    [one] if one.trim() == "none" => Vec::new(),
                    specs => specs
                        .iter()
                        .map(|n| dine_proto::MachineNetwork::parse(n))
                        .collect::<Result<_, _>>()
                        .map_err(anyhow::Error::msg)?,
                };
            }
            if let Some(c) = sandbox_cpus {
                s.sandbox_cpus = unless_none(c)
                    .map(|c| c.trim().parse::<u32>())
                    .transpose()
                    .map_err(|_| {
                        anyhow::anyhow!("--sandbox-cpus takes a number of CPUs or none")
                    })?;
            }
            if let Some(m) = sandbox_memory {
                s.sandbox_memory_mib = unless_none(m)
                    .as_deref()
                    .map(cli_policy::parse_mib)
                    .transpose()?;
            }
            let req = Request::MachineSettingsSet { settings: s };
            match connect().await?.request(&req).await? {
                Response::MachineSettings { settings } => {
                    print_machine(&settings);
                    println!("New sandboxes get these; running ones keep what they have.");
                }
                other => ok(other)?,
            }
        }
        Cmd::Machine {
            cmd: MachineCmd::Grants,
        } => match connect().await?.request(&Request::GrantLedger).await? {
            Response::GrantLedger { ledger } => {
                println!("{}", serde_json::to_string_pretty(&ledger)?)
            }
            other => ok(other)?,
        },
        Cmd::Machine {
            cmd: MachineCmd::Check,
        } => {
            machine_check(&paths).await?;
            return Ok(ExitCode::SUCCESS);
        }
        Cmd::Update(args) => return cli_update::run(connect().await?, args, &paths).await,
        Cmd::Github { cmd } => cli_github::run(connect().await?, cmd).await?,
        Cmd::State {
            cmd: StateCmd::Retag { yes },
        } => {
            let rows = dine::daemon::retag_stale(&paths.data, yes)?;
            match (rows.is_empty(), yes) {
                (true, _) => println!("Every row's tag binds it; nothing to do."),
                (false, false) => {
                    println!("These rows' tags no longer bind them, so they do not open:");
                    for r in &rows {
                        println!("  {r}");
                    }
                    println!(
                        "An older dine rewrites rows without their tags. If one ran on this machine's data, \
                         `dine state retag --yes` makes them open as they now are. If none did, the \
                         database was changed outside dine: restore it from a backup instead."
                    );
                }
                (false, true) => {
                    for r in &rows {
                        println!("re-tagged {r}");
                    }
                }
            }
        }
        Cmd::BuildInfo => {
            let b = dine::state_version::BuildInfo::this();
            println!(
                "{}",
                serde_json::json!({
                    "commit": b.commit,
                    "serial": b.serial,
                    "version": b.version,
                    "state_version": b.state_version,
                })
            );
        }
        Cmd::InstallCheck { over, put_back } => {
            let checked = match (over, put_back) {
                (Some(old), None) => dine::state_version::may_replace(
                    &dine::state_version::BuildInfo::this(),
                    dine::state_version::BuildInfo::of(&old).as_ref(),
                    &paths.data,
                    std::env::var("DINE_ALLOW_DOWNGRADE").is_ok_and(|v| v == "1"),
                )
                .map(|note| {
                    if let Some(n) = note {
                        eprintln!("dine: installing anyway (DINE_ALLOW_DOWNGRADE=1): {n}");
                    }
                }),
                (None, Some(prev)) => dine::state_version::may_run(&prev, &paths.data),
                _ => Err("give one of --over or --put-back".into()),
            };
            if let Err(e) = checked {
                eprintln!("dine: {e}");
                return Ok(ExitCode::FAILURE);
            }
        }
        Cmd::UpdateApply {
            dir,
            commit,
            serial,
            version,
        } => {
            let build = dine_proto::update::Build {
                commit,
                serial,
                version,
            };
            if !dine::update::run_helper(&paths, &dir, build).await.ok {
                return Ok(ExitCode::FAILURE);
            }
        }
        Cmd::DeployCheck { cmd } => return deploy_check(&paths.socket, cmd).await,
        Cmd::Invite => match connect().await?.request(&Request::CreateInvite).await? {
            Response::Invite { token } => {
                println!("On the new machine, install dine and run:\n\n  dine join {token}\n");
                println!(
                    "The token works once and expires in 10 minutes. Signed-in devices see the new machine without signing in again."
                );
            }
            other => ok(other)?,
        },
        Cmd::Join { token } => {
            ok(connect().await?.request(&Request::Join { token }).await?)?;
            println!("joined the fleet; its devices will see this machine on their next connect");
        }
        Cmd::Device { cmd } => cli_signin::device(&paths, cmd).await?,
        Cmd::User {
            cmd: UserCmd::Add { email, role },
        } => {
            let role = match role.as_str() {
                "owner" => dine_proto::profile::Role::Owner,
                "member" => dine_proto::profile::Role::Member,
                "viewer" => dine_proto::profile::Role::Viewer,
                other => anyhow::bail!("{other:?} is not a role: owner, member or viewer"),
            };
            let change = dine_proto::profile::ProfileChange::SetUser {
                email: email.clone(),
                role,
            };
            match connect()
                .await?
                .request(&Request::ProfileUpdate { change })
                .await?
            {
                Response::Error { message } => anyhow::bail!(message),
                _ => println!("{email} may sign in as {role:?}"),
            }
        }
        Cmd::LanProxy { address, host } => print!(
            "{}",
            dine::lan_open::setup_proxy(&paths.data, &address, host.as_deref())?
        ),
        Cmd::WebExport { dir } => {
            let n = dine::app::export(&dir)?;
            println!("wrote {n} files and SHA256SUMS to {}", dir.display());
        }
        Cmd::WebConfig { websocket } => cli_signin::web_config(&paths, websocket).await?,
        Cmd::Profile { cmd } => {
            cli_profile::profile(&paths, cmd.unwrap_or(cli_profile::ProfileCmd::Show)).await?
        }
        Cmd::Cred { cmd } => cli_policy::cred(&paths, cmd).await?,
        Cmd::SshKey { cmd } => cli_ssh::run(&paths, cmd).await?,
        Cmd::Kube { cmd } => cli_kube::run(&paths, cmd).await?,
        Cmd::Cloud { cmd } => cli_cloud::run(&paths, cmd).await?,
        Cmd::CredPlugin { cmd } => cli_cred_plugin::run(&paths, cmd).await?,
        Cmd::Db { cmd } => cli_db::run(&paths, cmd).await?,
        Cmd::Connect { cmd } => cli_connect::run(&paths, cmd).await?,
        Cmd::Approvals { cmd } => cli_approvals::run(&paths, cmd).await?,
        Cmd::Mail { cmd } => cli_mail::run(&paths, cmd).await?,
        Cmd::Voice { cmd } => cli_voice::run(&paths, cmd).await?,
        Cmd::Project { cmd } => cli_policy::project(&paths, cmd).await?,
        Cmd::Schedule { cmd } => cli_schedule::run(&paths, cmd).await?,
        Cmd::Transcript { cmd } => cli_transcripts::run(&paths, cmd).await?,
        Cmd::Delegate { workspace, level } => {
            let delegate = match level.as_str() {
                "off" | "0" => 0,
                "children" | "on" | "1" => 1,
                "grandchildren" | "2" => 2,
                other => anyhow::bail!("say off, children or grandchildren, not {other:?}"),
            };
            ok(connect()
                .await?
                .request(&Request::SetDelegate {
                    workspace,
                    delegate,
                })
                .await?)?
        }
        Cmd::Agents { cmd } => {
            if let Some(id) = cli_agents::run(&paths, cmd).await? {
                return dine::attach::interactive(connect().await?, &id).await;
            }
        }
        Cmd::Browser { cmd: Some(cmd), .. } => cli_browser::run(&paths, cmd).await?,
        Cmd::Browser {
            cmd: None,
            workspace,
            off,
        } => {
            let Some(workspace) = workspace else {
                anyhow::bail!("dine browser WORKSPACE, or dine browser profile");
            };
            ok(connect()
                .await?
                .request(&Request::Browser {
                    workspace,
                    on: !off,
                })
                .await?)?
        }
        Cmd::Agent {
            workspace,
            agent,
            prompt,
            no_attach,
            bare,
        } => {
            if bare {
                let all = match connect().await?.request(&Request::List).await? {
                    Response::Workspaces { workspaces, .. } => workspaces,
                    other => return fail(other),
                };
                if !all.iter().any(|w| w.id == workspace && w.bare.is_some()) {
                    anyhow::bail!("{workspace} is not a bare sandbox");
                }
            }
            let spec = AgentSpec {
                harness: Harness::from_cli(&agent),
                prompt,
            };
            let id = match connect()
                .await?
                .request(&Request::AddAgent {
                    workspace,
                    agent: spec,
                })
                .await?
            {
                Response::Created { agent, .. } => agent,
                other => return fail(other),
            };
            if no_attach {
                println!("{id}");
                return Ok(ExitCode::SUCCESS);
            }
            return dine::attach::interactive(connect().await?, &id).await;
        }
        Cmd::Net { cmd } => cli_policy::net(&paths, cmd).await?,
        Cmd::Mount {
            workspace,
            host,
            guest,
            ro,
        } => {
            let host = std::fs::canonicalize(&host)?.to_string_lossy().into_owned();
            cli_policy::change(
                &paths,
                workspace,
                PolicyChange::Mount {
                    host,
                    guest,
                    read_only: ro,
                },
            )
            .await?
        }
        Cmd::Unmount { workspace, guest } => {
            cli_policy::change(&paths, workspace, PolicyChange::Unmount { guest }).await?
        }
        Cmd::Set {
            workspace,
            cpus,
            memory,
            disk,
            dry_run,
        } => {
            let mib = |s: Option<String>| s.as_deref().map(cli_policy::parse_mib).transpose();
            let resize = dine_proto::Resize {
                cpus,
                memory_mib: mib(memory)?,
                disk_mib: mib(disk)?,
            };
            cli_resize::set(&paths, workspace, resize, dry_run).await?
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// `https://` arguments are repositories. A final argument that is not one is the prompt.
fn split_new_args(mut args: Vec<String>) -> (Vec<ProjectSource>, Option<String>) {
    let prompt = match args.last() {
        Some(last) if !last.starts_with("https://") => args.pop(),
        _ => None,
    };
    let projects = args
        .into_iter()
        .map(|a| {
            if a.starts_with("https://") {
                // URL#BRANCH: that branch, as New agent's branch field.
                let (url, branch) = match a.split_once('#') {
                    Some((u, b)) => (u.to_owned(), Some(b.to_owned())),
                    None => (a, None),
                };
                ProjectSource::Git { url, branch }
            } else {
                ProjectSource::Empty { name: a }
            }
        })
        .collect();
    (projects, prompt)
}

async fn list(paths: &Paths) -> anyhow::Result<Vec<WorkspaceInfo>> {
    match Client::connect(&paths.socket)
        .await?
        .request(&Request::List)
        .await?
    {
        Response::Workspaces { workspaces, .. } => Ok(workspaces),
        other => anyhow::bail!("unexpected reply {other:?}"),
    }
}

/// Shows sandbox progress until the agent's terminal can be opened.
async fn wait_started(paths: &Paths, id: &AgentId) -> anyhow::Result<()> {
    let mut last = None;
    loop {
        let w = list(paths)
            .await?
            .into_iter()
            .find(|w| w.id == id.workspace)
            .ok_or_else(|| anyhow::anyhow!("{id} disappeared"))?;
        match w.state {
            SandboxState::Running => return Ok(()),
            SandboxState::Failed => {
                anyhow::bail!("sandbox failed: {}", w.detail.unwrap_or_default())
            }
            _ if w.detail != last => {
                if let Some(d) = &w.detail {
                    eprintln!("  {d}");
                }
                last = w.detail;
            }
            _ => {}
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// `ranged`: each sandbox's PEAK and AVG CPU over `dine ls --range`.
fn print_table(
    workspaces: &[WorkspaceInfo],
    ranged: Option<&std::collections::HashMap<WorkspaceId, (String, String)>>,
) {
    if workspaces.is_empty() {
        println!("No agents yet. Start one with: dine new <repo> --agent claude \"prompt\"");
        return;
    }
    let extra = |peak: &str, avg: &str| match ranged {
        Some(_) => format!("{peak:<7} {avg:<7} "),
        None => String::new(),
    };
    println!(
        "{:<12} {:<12} {:<10} {:<8} {:<8} {:<8} {:<8} {:<11} {:<5} {}{:<20} AGENT",
        "ID",
        "STATUS",
        "SANDBOX",
        "HELD",
        "USED",
        "LIMIT",
        "DISK",
        "MEM",
        "CPU",
        extra("PEAK", "AVG CPU"),
        "PROJECTS"
    );
    let mib = |m: Option<u32>| m.map_or("-".to_owned(), dine::resize::size);
    for w in workspaces {
        let m = w.memory;
        let row = |id: String, status: String, agent: &str| {
            println!(
                "{:<12} {:<12} {:<10} {:<8} {:<8} {:<8} {:<8} {:<11} {:<5} {}{:<20} {}",
                id,
                status,
                match w.paused {
                    Some(_) => "paused".to_owned(),
                    None => format!("{:?}", w.state).to_lowercase(),
                },
                mib(m.map(|m| m.reserved_mib).filter(|r| *r > 0)),
                mib(m.and_then(|m| m.used_mib)),
                mib(m.map(|m| m.limit_mib)),
                w.disk_used_mib.map_or("-".to_owned(), dine::resize::size64),
                dine::vitals::memory_cell(w.vitals),
                dine::vitals::cpu_cell(w.vitals),
                ranged
                    .and_then(|r| r.get(&w.id))
                    .map_or_else(|| extra("-", "-"), |(p, a)| extra(p, a)),
                w.projects.join(","),
                truncate(agent, 40)
            )
        };
        // A sandbox is listed even with no agent in it.
        if w.agents.is_empty() {
            row(w.id.to_string(), "-".into(), "-");
        }
        for a in &w.agents {
            let harness = match &a.harness {
                Harness::Claude => "claude".to_owned(),
                Harness::Codex => "codex".to_owned(),
                Harness::Preset { id } => id.clone(),
                Harness::Command { line } => line.clone(),
            };
            // A paused sandbox is stopped, and starts again when needed.
            let status = match a.state_word(w.state) {
                s if w.paused.is_some() && s == "stopped" && !a.stopped => "paused".to_owned(),
                s => s,
            };
            // A name its owner gave it stands first.
            let agent = match &a.name {
                Some(name) => format!("{name} ({harness})"),
                None => harness,
            };
            row(a.id.to_string(), status, &agent);
        }
    }
}

/// `dine doctor`: one line per check, ok or what is wrong.
async fn doctor(c: anyhow::Result<Client>, paths: &Paths) -> anyhow::Result<ExitCode> {
    use dine::resize::size64;
    let resp = match c {
        Ok(c) => c.request(&Request::List).await,
        Err(e) => Err(e),
    };
    let (memory, disk) = match resp {
        Ok(Response::Workspaces { memory, disk, .. }) => {
            println!("ok       dined answers");
            (memory, disk)
        }
        Ok(other) => {
            println!("PROBLEM  dined answered {other:?}");
            return Ok(ExitCode::FAILURE);
        }
        Err(e) => {
            println!("PROBLEM  dined does not answer: {e:#}");
            return Ok(ExitCode::FAILURE);
        }
    };
    let mut bad = false;
    match memory.map(|m| m.pressure) {
        Some(dine_proto::MemoryPressure::Ok) | None => println!("ok       memory"),
        Some(p) => {
            bad = true;
            println!("PROBLEM  memory is short ({p:?}): stop, pause or shrink a sandbox");
        }
    }
    match disk {
        Some(d) if d.low() => {
            bad = true;
            println!(
                "PROBLEM  disk is low: {} free of {} on {} (low below {})",
                size64(d.free_mib),
                size64(d.total_mib),
                shown(&d.path),
                size64(d.low_below_mib)
            );
            for b in &d.biggest {
                println!("           {:>8}  {}", size64(b.mib), shown(&b.path));
            }
        }
        Some(d) => println!(
            "ok       disk: {} free of {}",
            size64(d.free_mib),
            size64(d.total_mib)
        ),
        None => println!("ok       disk: this dined does not report it"),
    }
    // A refused key is never sealed or used in its place: it may have been
    // read, so only its owner replaces it.
    match dine::device_key::load(paths) {
        Ok(_) => println!("ok       the CLI's device key"),
        Err(why) => {
            bad = true;
            println!("PROBLEM  the CLI's device key is refused: {why:#}");
        }
    }
    Ok(if bad {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

/// A path as printed: no control characters reach the terminal.
fn shown(path: &str) -> String {
    path.chars().filter(|c| !c.is_control()).collect()
}

fn print_disk(d: &dine_proto::MachineDisk) {
    use dine::resize::size64;
    if !d.low() {
        println!(
            "Disk: {} free of {} ({}); sandboxes take {}.",
            size64(d.free_mib),
            size64(d.total_mib),
            shown(&d.path),
            size64(d.sandboxes_mib)
        );
        return;
    }
    println!(
        "Disk is low: {} free of {} on the disk of {} (low below {}); sandboxes take {}. New sandboxes are refused below {} free; running agents go on.",
        size64(d.free_mib),
        size64(d.total_mib),
        shown(&d.path),
        size64(d.low_below_mib),
        size64(d.sandboxes_mib),
        size64(d.floor_mib)
    );
    for b in &d.biggest {
        println!("  {:>8}  {}", size64(b.mib), shown(&b.path));
    }
}

/// The machine's memory under `dine ls`: what sandboxes hold and use of
/// what it gives them, and a warning before and under pressure.
fn print_memory(m: &dine_proto::MachineMemory) {
    use dine::resize::size;
    println!(
        "Memory: sandboxes hold {} and use {} of the {} this machine gives them ({} of memory, less {} kept for the host).",
        size(m.held_mib),
        size(m.used_mib),
        size(m.available_mib),
        size(m.cap_mib),
        size(m.reserve_mib)
    );
    match m.pressure {
        dine_proto::MemoryPressure::Ok => {}
        dine_proto::MemoryPressure::Tight => println!(
            "Memory is getting tight: idle sandboxes give back their page cache now; if it gets worse, no sandbox boots and idle ones are paused."
        ),
        dine_proto::MemoryPressure::High => println!(
            "This machine is under memory pressure: no sandbox boots until it eases, and idle sandboxes are paused (their work is saved first)."
        ),
    }
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_owned()
    } else {
        s.chars().take(n - 1).chain(['…']).collect()
    }
}

fn ok(r: Response) -> anyhow::Result<()> {
    match r {
        Response::Ok => Ok(()),
        Response::Error { message } => anyhow::bail!(message),
        other => anyhow::bail!("unexpected reply {other:?}"),
    }
}

fn fail(r: Response) -> anyhow::Result<ExitCode> {
    ok(r)?;
    anyhow::bail!("unexpected reply")
}

/// `dine deploy-check save|compare FILE`.
async fn deploy_check(socket: &std::path::Path, cmd: DeployCheckCmd) -> anyhow::Result<ExitCode> {
    use dine::update::gate;
    match cmd {
        DeployCheckCmd::Save { file } => {
            let snap = gate::take(socket, gate::PID_WAIT)
                .await
                .map_err(anyhow::Error::msg)?;
            dine::fsutil::write_private(&file, &serde_json::to_vec_pretty(&snap)?)?;
            let running: usize = snap
                .sandboxes
                .iter()
                .map(|s| s.running_agents().count())
                .sum();
            println!(
                "saved {} sandboxes, {running} running agents, to {}",
                snap.sandboxes.len(),
                file.display()
            );
            Ok(ExitCode::SUCCESS)
        }
        DeployCheckCmd::Compare { file } => {
            let before: gate::Snapshot = serde_json::from_slice(&std::fs::read(&file)?)?;
            match gate::compare(socket, &before, gate::PID_WAIT).await {
                Ok(()) => {
                    println!("no sandbox or agent was disturbed");
                    Ok(ExitCode::SUCCESS)
                }
                Err(d) => {
                    eprintln!("deploy-check: the restart disturbed:\n{d}");
                    Ok(ExitCode::FAILURE)
                }
            }
        }
    }
}
