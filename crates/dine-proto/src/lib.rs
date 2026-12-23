//! Wire types shared by dined, the CLI, dine-guest and the web client.

pub mod activity;
pub mod agents;
pub mod approvals;
pub mod artifacts;
pub mod audit;
pub mod bare;
pub mod browser;
pub mod calls;
pub mod changes;
pub mod chat;
pub mod cloud;
pub mod connectors;
pub mod control;
pub mod cred_plugin;
pub mod db;
pub mod delegate;
pub mod files;
pub mod frame;
pub mod github_access;
pub mod github_usage;
pub mod health;
pub mod kube;
pub mod models;
pub mod mux;
pub mod netaudit;
pub mod notify;
pub mod plugins;
pub mod ports;
pub mod profile;
pub mod pulls;
pub mod schedule;
pub mod share;
pub mod ssh;
pub mod term;
pub mod transcripts;
pub mod turn_end;
pub mod unpushed;
pub mod update;
pub mod voice;

use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

/// Short random id of a workspace. Also names its sandbox: `dine-<id>`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct WorkspaceId(String);

/// An agent inside a workspace: `<workspace>` for its first agent, `<workspace>.<n>` otherwise.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct AgentId {
    pub workspace: WorkspaceId,
    pub index: u32,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("invalid id {0:?}: expected 8 characters from a-z and 0-9, optionally followed by .<n>")]
pub struct BadId(String);

impl WorkspaceId {
    pub const LEN: usize = 8;

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn sandbox_name(&self) -> String {
        format!("dine-{}", self.0)
    }
}

impl FromStr for WorkspaceId {
    type Err = BadId;
    fn from_str(s: &str) -> Result<Self, BadId> {
        let ok = s.len() == Self::LEN
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
        if ok {
            Ok(WorkspaceId(s.to_owned()))
        } else {
            Err(BadId(s.to_owned()))
        }
    }
}

impl TryFrom<String> for WorkspaceId {
    type Error = BadId;
    fn try_from(s: String) -> Result<Self, BadId> {
        s.parse()
    }
}

impl From<WorkspaceId> for String {
    fn from(id: WorkspaceId) -> String {
        id.0
    }
}

impl fmt::Display for WorkspaceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for AgentId {
    type Err = BadId;
    fn from_str(s: &str) -> Result<Self, BadId> {
        let bad = || BadId(s.to_owned());
        let (ws, index) = match s.split_once('.') {
            None => (s, 0),
            Some((ws, n)) => {
                let n: u32 = n.parse().map_err(|_| bad())?;
                if n == 0 || n.to_string().len() != s.len() - ws.len() - 1 {
                    return Err(bad());
                }
                (ws, n)
            }
        };
        Ok(AgentId {
            workspace: ws.parse().map_err(|_| bad())?,
            index,
        })
    }
}

impl TryFrom<String> for AgentId {
    type Error = BadId;
    fn try_from(s: String) -> Result<Self, BadId> {
        s.parse()
    }
}

impl From<AgentId> for String {
    fn from(id: AgentId) -> String {
        id.to_string()
    }
}

impl fmt::Display for AgentId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.index {
            0 => write!(f, "{}", self.workspace),
            n => write!(f, "{}.{n}", self.workspace),
        }
    }
}

/// What runs in the agent's terminal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Harness {
    /// Claude Code and Codex keep their own variants, so stored workspaces
    /// and older peers keep working.
    Claude,
    Codex,
    /// Another agent from dined's preset table, by id.
    Preset {
        id: String,
    },
    /// Any command line, run by `sh -lc` inside the sandbox.
    Command {
        line: String,
    },
}

/// Ids of the ready presets besides `claude` and `codex`. dined's table
/// holds what each one runs; a test keeps the two in step.
pub const PRESET_IDS: &[&str] = &[
    "pi",
    "gemini",
    "opencode",
    "aider",
    "antigravity",
    "cursor",
    "amp",
    "copilot",
    "qwen",
    "kimi",
];

/// The command line of a shell. The app's `SHELL_LINE` must match.
pub const SHELL_LINE: &str = "bash -l";

impl Harness {
    /// `claude`, `codex` and the ids in `PRESET_IDS` pick a preset.
    /// Anything else is a command line.
    pub fn from_cli(s: &str) -> Harness {
        match s {
            "claude" => Harness::Claude,
            "codex" => Harness::Codex,
            id if PRESET_IDS.contains(&id) => Harness::Preset { id: id.to_owned() },
            line => Harness::Command {
                line: line.to_owned(),
            },
        }
    }

    /// A login bash: what the app's "Open shell" starts. It reads as a
    /// shell, not an agent, so it raises no status notifications.
    pub fn shell() -> Harness {
        Harness::Command {
            line: SHELL_LINE.into(),
        }
    }

    pub fn is_shell(&self) -> bool {
        matches!(self, Harness::Command { line } if line == SHELL_LINE)
    }

    /// The preset this harness runs, `None` for a command line.
    pub fn preset_id(&self) -> Option<&str> {
        match self {
            Harness::Claude => Some("claude"),
            Harness::Codex => Some("codex"),
            Harness::Preset { id } => Some(id),
            Harness::Command { .. } => None,
        }
    }
}

/// An agent preset as clients see it, for the picker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresetInfo {
    pub id: String,
    pub name: String,
    pub vendor: String,
    pub install: PresetInstall,
    /// Why installing it is a risk, for presets installed on demand.
    #[serde(default)]
    pub warning: Option<String>,
    /// The vault credential preset it signs in with.
    #[serde(default)]
    pub credential: Option<String>,
    /// Every credential kind it signs in with, preferred first (Google
    /// Antigravity: its Google connection, then a Gemini key).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sign_ins: Vec<String>,
    #[serde(default)]
    pub status: StatusMethod,
    /// Its MCP config drives the sandbox's Chrome.
    #[serde(default)]
    pub browser: bool,
    /// A restart continues its last session.
    #[serde(default)]
    pub resume: bool,
    /// It can start with a prompt. One that cannot starts without one;
    /// type the prompt into its terminal.
    #[serde(default = "yes")]
    pub prompt: bool,
    /// False while a fact it needs (a flag, a pinned version) is unverified.
    #[serde(default)]
    pub ready: bool,
    /// What is missing, when it is not ready.
    #[serde(default)]
    pub not_ready: Option<String>,
}

/// How many terminal lines `Request::Screen` returns when it does not say.
pub const SCREEN_LINES: u32 = 40;

/// The longest name, in characters, an owner may give an agent or a group
/// (`Request::RenameAgent`, `Request::RenameGroup`).
pub const MAX_NAME: usize = 80;

/// The name to keep for `raw`: trimmed, `None` when blank (which clears
/// it), refused when it is longer than `MAX_NAME` characters or holds a
/// control character (a line break, a terminal escape) or one that hides
/// or reorders text (`approvals::hides`).
pub fn given_name(raw: Option<&str>) -> Result<Option<String>, String> {
    let Some(name) = raw.map(str::trim).filter(|n| !n.is_empty()) else {
        return Ok(None);
    };
    if name.chars().count() > MAX_NAME {
        return Err(format!("a name is at most {MAX_NAME} characters"));
    }
    if name.chars().any(|c| c.is_control() || approvals::hides(c)) {
        return Err("a name is one line of text, with no control or invisible characters".into());
    }
    Ok(Some(name.to_owned()))
}

fn screen_lines() -> u32 {
    SCREEN_LINES
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PresetInstall {
    /// In the base image every sandbox starts from.
    Baked,
    /// Installed inside the sandbox when an agent of it starts.
    OnDemand,
}

/// How dine learns whether the agent works or waits.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StatusMethod {
    /// The agent's own hooks report working, idle and needs input.
    Hooks,
    /// The agent reports its state in terminal escape sequences.
    Osc,
    /// Recent terminal output means working, a quiet terminal idle.
    #[default]
    Activity,
}

/// Where dine reads an agent's final answer from: its harness's own record
/// of the conversation. A harness with none gives its terminal instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerSource {
    /// Claude Code's transcript, by the session id dine starts it with.
    Claude,
    /// What Codex's `notify` program was handed at the end of the turn.
    Codex,
    /// Pi's session file, by the session id dine starts it with.
    Pi,
}

impl AnswerSource {
    /// Its name on `dine-guest session answer`'s command line.
    pub fn name(self) -> &'static str {
        match self {
            AnswerSource::Claude => "claude",
            AnswerSource::Codex => "codex",
            AnswerSource::Pi => "pi",
        }
    }

    pub fn parse(s: &str) -> Option<AnswerSource> {
        [AnswerSource::Claude, AnswerSource::Codex, AnswerSource::Pi]
            .into_iter()
            .find(|a| a.name() == s)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum AgentStatus {
    Starting,
    Working,
    Idle,
    NeedsInput,
    Exited { code: i32 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProjectSource {
    Git {
        url: String,
        /// The branch to check out instead of the default one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch: Option<String>,
    },
    Empty {
        name: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSpec {
    pub harness: Harness,
    pub prompt: Option<String>,
}

/// Where a sandbox runs: on its machine's own backend, or as a Fly.io
/// Sprite the control plane runs (docs/design/sprites.md).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Place {
    #[default]
    Here,
    Sprite,
}

impl Place {
    pub fn is_here(&self) -> bool {
        *self == Place::Here
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxState {
    Creating,
    Running,
    Restarting,
    Stopped,
    Failed,
}

/// A message for an agent (`SendMessage`), kept on its machine until the
/// agent is ready for it: not working, its sandbox running. Then it is
/// typed in, and read once the agent's turn starts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentMessage {
    /// Counts up per agent.
    pub id: u64,
    pub text: String,
    /// Who sent it: a person's email, `owner`, or `dine` for dine's own.
    pub from: String,
    pub queued_ms: u64,
    /// Not delivered before this time, in Unix milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_before_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered_ms: Option<u64>,
    /// When the agent's status changed after delivery: it took it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_ms: Option<u64>,
    /// Typed in by a dined that waits for the answer: the agent has not
    /// answered it until a turn ends after `delivered_ms`. Messages an older
    /// dined delivered are not waited for.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub answer_due: bool,
    /// Typed in at once, even while the agent works (`dine send --now`),
    /// instead of waiting until it is ready.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub now: bool,
    /// From an orchestrator: typed in only while the agent is idle, never
    /// into a permission prompt or question (docs/design/orchestrator.md).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub idle_only: bool,
    /// Read only once its agent's session tells that the program submitted
    /// it (`Took`), and typed in again until then: its agent's prompt hook
    /// reports what it took. Otherwise read once a turn starts after it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub proof: bool,
    /// Each time it was typed in, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attempts: Vec<Attempt>,
}

/// One typing of a message into its agent's terminal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attempt {
    /// Told to the session before the typing (`term::TermFrame::Expect`).
    pub id: String,
    /// `prompt_hash` of the text typed in.
    pub hash: String,
    pub at_ms: u64,
    /// What a pause ended, told with it (`pause::told_of_ended`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub told: Vec<String>,
    /// Enter went after it. One without may have left its text in the
    /// agent's input box (dined stopped mid-typing, or the text never
    /// showed there).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub entered: bool,
    /// Enter alone: its text showed in the input box still.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub enter_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentInfo {
    pub id: AgentId,
    pub harness: Harness,
    pub prompt: Option<String>,
    /// The name its owner gave it (`RenameAgent`), shown in place of the
    /// first line of its prompt. None: it has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub status: AgentStatus,
    /// The last line of text the agent's terminal shows, cleaned by
    /// `activity::clean`. `None` until the screen shows any.
    #[serde(default)]
    pub activity: Option<String>,
    /// When the agent's current status began, in Unix milliseconds.
    #[serde(default)]
    pub since: Option<u64>,
    /// Someone stopped it with `StopAgent`: an exit that is no failure, and
    /// it does not come back when the sandbox restarts.
    #[serde(default)]
    pub stopped: bool,
    /// The email of the person who started it, when a signed-in person did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_by: Option<String>,
    /// Why it needs someone: it kept crashing, and `Recover` starts it again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Since when it has made no progress while reporting it works, in
    /// Unix milliseconds, once that lasted the stall window: shown as
    /// stalled. Progress is its screen changing beyond its spinner and
    /// timer, or the tool it runs using CPU or writing. dine types nothing
    /// into it; its owner may interrupt it (`Interrupt`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stalled_since: Option<u64>,
    /// Why it is stalled, in a line for people: "no progress for 12
    /// minutes; tool `sleep 600` running". Set while `stalled_since` is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stalled_why: Option<String>,
    /// The process id of the program its terminal session runs, as the
    /// sandbox last reported it. The same pid across a dined restart means
    /// the same program kept running. `None` until the watchdog looked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// Since when dined has not been able to see its program (the sandbox
    /// did not answer, or its program runs on without its terminal session
    /// server), in Unix milliseconds. Shown as "unknown, checking": no crash,
    /// and dined keeps looking. `status` is the last one it saw.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unseen_since: Option<u64>,
    /// Finished work its sandbox holds on no remote while it is idle:
    /// "2 finished branches not pushed: tree-lines, gh-filters".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unpushed: Option<String>,
    /// When dine last found something new left unpushed, in Unix ms: the
    /// app shows a dismissed notice again only after it changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unpushed_at: Option<u64>,
    /// Its last turn was cut short (an API error, a restart, a crash) and
    /// it waits: shown above its terminal with "Ask it to continue", which
    /// sends `prompt`. dine types nothing into it on its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cut_short: Option<CutShort>,
    /// The model it runs on when one was chosen (`provider/model`, or the
    /// agent's own name for it). None: the agent's own default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// A turn that ended before the agent was done, and what the owner may
/// send it to carry on (`AgentInfo::cut_short`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CutShort {
    /// Why, in a few words for the owner: "the API refused it: 401 ...".
    pub why: String,
    /// What "Ask it to continue" sends.
    pub prompt: String,
    pub at_ms: u64,
}

impl AgentStatus {
    /// `working`, `needs input`, `exited (code 2)`: the harness's own word.
    pub fn word(self) -> String {
        match self {
            AgentStatus::Starting => "starting".into(),
            AgentStatus::Working => "working".into(),
            AgentStatus::Idle => "idle".into(),
            AgentStatus::NeedsInput => "needs input".into(),
            AgentStatus::Exited { code } => format!("exited (code {code})"),
        }
    }
}

/// The status line `dine screen` prints for a `Response::Screen`: why it
/// is stalled, while it is, or its harness's own word.
pub fn screen_status(status: AgentStatus, stalled: Option<&str>) -> String {
    match stalled {
        Some(why) => format!("stalled: {why}"),
        None => status.word(),
    }
}

impl AgentInfo {
    /// The agent's state as dine sees it, for `dine ls` and `dine wait`, in
    /// a sandbox that is `sandbox`: stalled, lost (its session vanished) or
    /// needing someone outrank what its harness last said, and an agent of a
    /// stopped or failed sandbox is stopped or failed, whatever it last said.
    pub fn state_word(&self, sandbox: SandboxState) -> String {
        match self.status {
            _ if self.stopped => "stopped".into(),
            AgentStatus::Exited { code } if self.note.is_some() => {
                format!("needs you (exited, code {code})")
            }
            AgentStatus::Exited { code } if code < 0 => "lost".into(),
            AgentStatus::Exited { .. } => self.status.word(),
            _ if sandbox == SandboxState::Stopped => "stopped".into(),
            _ if sandbox == SandboxState::Failed => "failed".into(),
            _ if self.unseen_since.is_some() => "unknown, checking".into(),
            _ if self.stalled_since.is_some() => "stalled".into(),
            s => s.word(),
        }
    }
}

/// The guest kernel's last kill of a process for want of memory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OomEvent {
    /// When dine saw it, in Unix milliseconds.
    pub at_ms: u64,
    /// The killed process's command name.
    pub process: String,
    /// The sandbox's memory then.
    pub memory_mib: u32,
    /// What dine grew it to after, under the machine's auto-grow ceiling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grown_to_mib: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceInfo {
    pub id: WorkspaceId,
    pub name: String,
    /// The name its owner gave its group of agents (`RenameGroup`), shown
    /// in place of its repositories or project folder. None: it has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    pub state: SandboxState,
    /// Why the sandbox is `Failed`, or what it is doing while `Creating`.
    pub detail: Option<String>,
    pub projects: Vec<String>,
    pub agents: Vec<AgentInfo>,
    /// The email of the person it belongs to; `None`: no one person's (a
    /// device, the CLI or the machine started it), so it may hold none of
    /// a person's own credentials.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// TCP ports listening inside the sandbox.
    #[serde(default)]
    pub ports: Vec<u16>,
    /// What each listening port serves, probed inside the sandbox.
    /// Empty from older machines.
    #[serde(default)]
    pub port_info: Vec<ports::PortInfo>,
    #[serde(default)]
    pub policy: Policy,
    /// The sandbox's Chrome runs, with DevTools on this guest port.
    #[serde(default)]
    pub browser_port: Option<u16>,
    /// The machine answers `ResizePlan` and `Resize`. False from older machines.
    #[serde(default)]
    pub resize: bool,
    /// The checked-out branch of each git project, or the short commit when
    /// detached, as dine-guest last reported it. Empty from older machines.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub branches: std::collections::BTreeMap<String, String>,
    /// The GitHub repository ("owner/name") each project was cloned from,
    /// for the projects cloned from github.com.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub repos: std::collections::BTreeMap<String, String>,
    /// The agent that started this sandbox with `dine new` inside its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<delegate::Parent>,
    /// It runs with older credential rules than dine gives sandboxes now,
    /// and restarts to pick them up when no agent in it is mid-turn.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub new_rules: bool,
    /// What that restart waits for now, when something holds it back: an
    /// agent mid-turn, work an idle agent left running, an attached
    /// terminal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_rules_wait: Option<String>,
    /// Levels of agents this sandbox's agents may start (`Request::New`):
    /// 0, the default, means they cannot use `dine` at all.
    #[serde(default)]
    pub delegate: u8,
    /// It is its owner's orchestrator (docs/design/orchestrator.md).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub orchestrator: bool,
    /// A bare sandbox: none of the owner's profile, its output untrusted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bare: Option<bare::Bare>,
    /// The last time the guest kernel killed a process for want of memory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oom: Option<OomEvent>,
    /// A Chrome profile sign-in (`ChromeProfileSignIn`): the profile's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signin: Option<String>,
    /// The Chrome profiles its Chromes start with, by name: the first on
    /// `browser_port`, each next one on the port after.
    #[serde(
        default,
        alias = "browser_profile",
        deserialize_with = "browser::one_or_many",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub browser_profiles: Vec<String>,
    /// What it holds of the machine's memory. None from older machines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<SandboxMemory>,
    /// What its disk, logs and snapshots take on the machine's disk now
    /// (sparse disks count what they hold), measured every minute. None
    /// until measured, and from older machines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_used_mib: Option<u64>,
    /// dine paused it (its state is `Stopped`): when and why. It resumes
    /// on its own when anything needs it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused: Option<Paused>,
    /// It could be paused now: running, no agent working or waiting for
    /// input, no terminal attached.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pausable: bool,
    /// Its latest CPU and memory reading: None when it is not running or
    /// none came in the last few seconds, and from older machines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vitals: Option<Vitals>,
}

/// One reading of a sandbox's CPU and memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Vitals {
    /// When it was read, in Unix milliseconds.
    pub at_ms: u64,
    /// Memory in use inside the sandbox (its guest's size less what the guest reports available). None when not measured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_mib: Option<u32>,
    /// The most memory the sandbox has: its guest's size now (follows a live resize).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_limit_mib: Option<u32>,
    /// Thousandths of a core.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_milli: Option<u32>,
    /// On a point that summarizes a span (`step_ms` > 0), the most memory
    /// in use in it; `memory_mib` is then the average.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_max_mib: Option<u32>,
    /// On a point that summarizes a span, the most CPU in it, in
    /// thousandths of a core; `cpu_milli` is then the average.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_max_milli: Option<u32>,
}

/// Something that happened to a sandbox, kept for its whole life.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VitalsEvent {
    /// When dine saw it, in Unix milliseconds.
    pub at_ms: u64,
    pub kind: VitalsEventKind,
    /// The process an out-of-memory kill took.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process: Option<String>,
    /// The sandbox's memory limit from then on (start and resize).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_limit_mib: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VitalsEventKind {
    /// The kernel in the sandbox killed a process for want of memory.
    Oom,
    Start,
    Stop,
    /// Its memory limit changed.
    Resize,
}

/// A sandbox's share of its machine's memory (docs/pause.md).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxMemory {
    /// What admission counts it as holding: its working set plus headroom,
    /// or its full limit until it has been measured. 0 when not running.
    pub reserved_mib: u32,
    /// What it uses now (its unit's working set). None when not measured.
    pub used_mib: Option<u32>,
    /// The most it may use: its size plus the VM's own. Past it, only it
    /// is OOM-killed.
    pub limit_mib: u32,
}

/// How short a machine is of memory (docs/notes/sandbox-units.md#overcommit).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemoryPressure {
    /// Room to spare.
    #[default]
    Ok,
    /// A warning: sandboxes use most of what the machine gives them, or
    /// tasks begin to stall for memory. Idle sandboxes give back their
    /// page cache at once.
    Tight,
    /// Tasks stall for memory, or sandboxes nearly fill what the machine
    /// gives them: no sandbox boots, and idle ones are paused until it eases.
    High,
}

/// The disk dined's state and sandboxes live on, for `dine ls`, `dine
/// doctor` and the app (`dine::disk`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineDisk {
    /// A folder on it: dined's state, or the sandboxes' when that has less free.
    pub path: String,
    pub total_mib: u64,
    pub free_mib: u64,
    /// Free space below this is low: the owner is told.
    pub low_below_mib: u64,
    /// No sandbox is made or grown that would leave less than this.
    pub floor_mib: u64,
    /// What the sandboxes take on it together (their `disk_used_mib`).
    #[serde(default)]
    pub sandboxes_mib: u64,
    /// When it is low: the biggest folders dined can see on it, biggest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub biggest: Vec<DirUse>,
}

impl MachineDisk {
    pub fn low(&self) -> bool {
        self.free_mib < self.low_below_mib
    }
}

/// A folder and the space its files take on disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirUse {
    pub path: String,
    pub mib: u64,
}

/// A machine's memory as a whole, for `dine ls` and the app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineMemory {
    /// What admission counts live sandboxes as holding, together.
    pub held_mib: u32,
    /// What running sandboxes use together now (their working sets).
    pub used_mib: u32,
    /// What the machine gives sandboxes: `cap_mib` less `reserve_mib`.
    pub available_mib: u32,
    /// The machine's memory, or the cgroup limit dine runs under when lower.
    pub cap_mib: u32,
    /// Kept for dined, the relay and the host.
    pub reserve_mib: u32,
    pub pressure: MemoryPressure,
}

/// Why and when dine paused a sandbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Paused {
    /// Unix milliseconds.
    pub at_ms: u64,
    pub why: PauseReason,
    /// What its agents had left running that the pause ended, as "agent
    /// has work running: pid command line".
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ended: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PauseReason {
    /// No agent activity and no terminal for the idle time.
    Idle,
    /// The machine ran short of memory and it was the least recently active idle sandbox.
    Memory,
    /// Someone paused it (`Request::Pause`).
    Asked,
}

/// Everything about a sandbox that an orchestrator outside it can change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Policy {
    pub network: Network,
    /// Names of vault credentials the sandbox gets placeholders for.
    pub credentials: Vec<String>,
    pub mounts: Vec<Mount>,
    pub cpus: u32,
    pub memory_mib: u32,
    /// The root disk's size. `None`: the size it was made with, or no
    /// size at all where sandboxes use the machine's disk (gVisor).
    #[serde(default)]
    pub disk_mib: Option<u32>,
    /// Credentials granted with approval: the sandbox gets nothing of them,
    /// not even a placeholder; its agents ask the owner for each use, which
    /// dined then makes (`dine mail send`, docs/approvals.md).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ask: Vec<String>,
}

impl Default for Policy {
    fn default() -> Policy {
        Policy {
            network: Network::default(),
            credentials: vec![],
            mounts: vec![],
            cpus: 2,
            memory_mib: 1024,
            disk_mib: None,
            ask: vec![],
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Network {
    /// True: only `allow` hosts. False: the public internet minus `deny`.
    pub allowlist: bool,
    pub allow: Vec<String>,
    pub deny: Vec<String>,
}

impl Network {
    /// No host at all.
    pub fn none() -> Network {
        Network {
            allowlist: true,
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mount {
    pub host: String,
    pub guest: String,
    pub read_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "change", rename_all = "snake_case")]
pub enum PolicyChange {
    NetAllow {
        host: String,
    },
    NetDeny {
        host: String,
    },
    /// Only these hosts, nothing else.
    NetOnly {
        hosts: Vec<String>,
    },
    NetReset,
    /// The whole network at once: what the app's Network section edits.
    NetSet {
        network: Network,
    },
    Grant {
        credential: String,
    },
    /// Grants `credential` with approval: the sandbox gets nothing of it,
    /// and its agents ask the owner for each use (`Policy::ask`).
    GrantAsk {
        credential: String,
    },
    /// Takes `credential` away, granted either way.
    Revoke {
        credential: String,
    },
    Mount {
        host: String,
        guest: String,
        read_only: bool,
    },
    Unmount {
        guest: String,
    },
    Resources {
        cpus: Option<u32>,
        memory_mib: Option<u32>,
    },
}

/// A resize: the sizes to change, the rest left as they are.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resize {
    pub cpus: Option<u32>,
    pub memory_mib: Option<u32>,
    pub disk_mib: Option<u32>,
}

/// A sandbox's sizes. `disk_mib` is `None` where sandboxes have no disk
/// size of their own (gVisor uses the machine's disk).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resources {
    pub cpus: u32,
    pub memory_mib: u32,
    pub disk_mib: Option<u32>,
}

/// How a resize takes effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResizeHow {
    /// Nothing to change.
    Unchanged,
    /// Applied to the running sandbox; agents keep running.
    Live,
    /// The sandbox restarts on its own disk and its agents resume.
    Restart,
    /// The sandbox is stopped; its next start uses the new sizes.
    NextStart,
}

/// The machine's room for sandboxes, and what the other running
/// sandboxes on it hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capacity {
    pub cpus: u32,
    /// Memory sandboxes may use in all: the machine's, or less when dined
    /// runs under a memory limit.
    pub memory_mib: u32,
    /// Memory the machine has free right now.
    pub memory_free_mib: u32,
    /// Guest memory sandboxes may hold in all, in the terms of
    /// `others_memory_mib`: what the host backs less the reserve and this
    /// sandbox's VM's own (docs/notes/sandbox-units.md). Never past the machine.
    pub memory_limit_mib: u32,
    /// CPUs sandboxes may be promised in all: `cpus` times the CPU ratio.
    pub cpus_limit: u32,
    /// Free space where sandbox disks live.
    pub disk_free_mib: u64,
    /// What dine keeps free there, so running agents go on writing: no
    /// disk grows into it. 0 from older machines.
    #[serde(default)]
    pub disk_floor_mib: u64,
    /// The other running sandboxes: how many, and the CPUs and memory they
    /// hold (memory with each VM's own).
    pub others: u32,
    pub others_cpus: u32,
    pub others_memory_mib: u32,
}

/// What a resize would do, worked out before anything changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResizePlan {
    pub current: Resources,
    pub target: Resources,
    pub how: ResizeHow,
    /// Why it needs a restart, when it does.
    pub why: Option<String>,
    /// Why it cannot be applied, when it cannot.
    pub refused: Option<String>,
    /// Applies, but the owner should know: CPUs shared, memory tight.
    pub warnings: Vec<String>,
    pub capacity: Capacity,
    /// The smallest and largest sizes this sandbox can take now.
    pub min: Resources,
    pub max: Resources,
    /// Memory in use inside the sandbox, when it runs.
    pub memory_used_mib: Option<u32>,
    /// The most CPUs and memory a change can reach live; past it the
    /// sandbox restarts. `None` when nothing applies live (stopped, gVisor).
    #[serde(default)]
    pub live_max: Option<Resources>,
}

/// A vault credential as clients see it: never the value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialInfo {
    /// What a person calls it. For a signed-in person's own credential this
    /// leaves out the machine's private prefix; `id` is what requests use.
    pub name: String,
    /// The name the machine keeps it under: grant, revoke and remove use it.
    #[serde(default)]
    pub id: String,
    /// When it was last stored, in Unix seconds (0 if unknown).
    #[serde(default)]
    pub added: u64,
    pub env: String,
    pub hosts: Vec<String>,
    #[serde(default)]
    pub headers: Vec<String>,
    /// Whether an agent started without a chosen list gets it.
    #[serde(default)]
    pub grant_by_default: bool,
    /// Which account it is, as dined last found out. `None`: not checked yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<CredIdentity>,
    /// Set for an OAuth refresh credential, which dined refreshes itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth: Option<OauthInfo>,
    /// Set for an account connected in Settings > Connectors.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection: Option<connectors::ConnectionInfo>,
    /// The words its person tagged it with ("work", "finance"), see [`cred_tags`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// A name of its person's own ("aws-personal"), shown instead of its
    /// id (`CredRename`). `None`: its own words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Set for an SSH key, which a sandbox uses through an agent socket.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh: Option<ssh::SshKeyInfo>,
    /// Set for a Kubernetes cluster, which a sandbox reaches through dined.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kube: Option<kube::KubeInfo>,
    /// Set for a database, which a sandbox queries through dined's proxy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub db: Option<db::DbInfo>,
    /// Set for a cloud account (AWS, GCP, Azure), used through dined.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud: Option<cloud::CloudSpec>,
    /// Set for a credential a plug-in serves (see [`cred_plugin`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<cred_plugin::CredInfo>,
}

fn default_engine() -> String {
    "postgres".into()
}

/// An identifier a credential is not called by (an access key id, a client
/// id, a fingerprint), cut to its last four characters: `…MPLE`. Where one
/// has to be shown at all, it is shown only this way.
pub fn masked(id: &str) -> String {
    let chars: Vec<char> = id.trim().chars().collect();
    match chars.len() {
        n if n > 4 => std::iter::once('…')
            .chain(chars[n - 4..].iter().copied())
            .collect(),
        _ => "…".into(),
    }
}

/// A credential's own name, trimmed; empty is none. At most 80 characters
/// on one line.
pub fn cred_label(label: Option<String>) -> Result<Option<String>, String> {
    let label = label.map(|l| l.trim().to_owned()).filter(|l| !l.is_empty());
    if label
        .as_ref()
        .is_some_and(|l| l.chars().count() > 80 || l.chars().any(char::is_control))
    {
        return Err("a credential's name is at most 80 characters on one line".into());
    }
    Ok(label)
}

/// The most tags one credential takes, and the longest tag.
pub const MAX_CRED_TAGS: usize = 16;
pub const MAX_CRED_TAG: usize = 32;

/// A credential's tags as kept: trimmed, lowercase, each once, in the order
/// given. A tag is one word of letters, digits, `-` and `_`.
pub fn cred_tags(tags: &[String]) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    for t in tags {
        let t = t.trim().to_lowercase();
        let ok = !t.is_empty()
            && t.len() <= MAX_CRED_TAG
            && t.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if !ok {
            return Err(format!(
                "{t:?} is not a tag: one word of letters, digits, - and _, at most {MAX_CRED_TAG} characters"
            ));
        }
        if !out.contains(&t) {
            out.push(t);
        }
    }
    if out.len() > MAX_CRED_TAGS {
        return Err(format!("a credential takes at most {MAX_CRED_TAGS} tags"));
    }
    Ok(out)
}

/// What clients see of an OAuth refresh credential: never a token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OauthInfo {
    /// The scopes Google granted, as its last refresh said.
    pub scopes: Vec<String>,
    /// When the current access token expires, Unix seconds. It is renewed
    /// 10 minutes before.
    pub expires: u64,
    /// When it was last renewed, Unix seconds. None: before dine kept it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub renewed: Option<u64>,
    /// Why the last refresh failed, in plain words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The service refused the refresh token: it must be signed in again.
    #[serde(default)]
    pub refused: bool,
}

/// What kind of account a credential is, which decides how it is checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum IdentityKind {
    /// A GitHub token: asked of `GET https://api.github.com/user`.
    Github,
    /// A Claude subscription token (`claude setup-token`): asked of
    /// `GET https://api.anthropic.com/v1/models` (no model call) whether it
    /// works. Its account is never named: `/api/oauth/profile` needs the
    /// `user:profile` scope, and a setup-token has only `user:inference`.
    Claude,
    /// An Anthropic API key: asked of `GET /v1/organizations/me`, which names
    /// the organization only.
    AnthropicKey,
    /// Anything else: nothing to ask, only the last characters are shown.
    #[default]
    Key,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum IdentityStatus {
    /// The service accepted it and said whose it is.
    Ok,
    /// The service refused it: wrong, revoked or expired.
    Invalid,
    /// The check did not get an answer (network, rate limit, a refusal that
    /// is not about the token); what was known before is kept.
    Error,
    /// No check exists for this kind.
    #[default]
    Unchecked,
}

/// Whose account a stored credential is. Found by dined with the real value,
/// which never leaves the machine; only these facts do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct CredIdentity {
    pub kind: IdentityKind,
    pub status: IdentityStatus,
    /// When it was last checked, in Unix seconds.
    pub checked: u64,
    /// The GitHub username.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login: Option<String>,
    /// The person's name, as the service has it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    /// The account's picture as a `data:` URL, so the browser asks no third party.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<String>,
    /// The organization an Anthropic API key belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org: Option<String>,
    /// A classic GitHub token's scopes, comma separated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scopes: Option<String>,
    /// When the token expires, as the service wrote it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires: Option<String>,
    /// The value's last four characters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ending: Option<String>,
    /// Why the last check failed, in plain words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// A GitHub repository the stored token can see.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoInfo {
    /// "owner/name".
    pub name: String,
    pub private: bool,
    pub fork: bool,
    pub archived: bool,
    /// When it was last pushed to, as GitHub's UTC timestamp. Empty if never.
    #[serde(default)]
    pub pushed: String,
    /// The owner's (user or organization) picture on
    /// https://avatars.githubusercontent.com/. Empty if GitHub gave none.
    #[serde(default)]
    pub avatar: String,
}

/// What `Request::New` may set beyond `dine new`'s defaults: a workflow's
/// model, instructions and size, when New agent starts from one.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartTune {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// How hard the agent thinks: low, medium, high, xhigh or max.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<schedule::Size>,
    /// Starts on work from another computer (`dine handoff`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume: Option<Resume>,
    /// With a chosen list of credentials: also the one the agent signs in
    /// to its own model with, picked as `New` without a list picks it (so
    /// none when that is off by default). A machine from before this
    /// grants the list alone.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sign_in: bool,
    /// Where it runs: here, or on a Fly.io Sprite (`dine new --on fly`).
    /// A machine from before Sprites starts it here.
    #[serde(default, skip_serializing_if = "Place::is_here")]
    pub place: Place,
    /// What it may do on GitHub. None: a GitHub App connection it gets
    /// reaches the repositories it starts on, with all the connection may
    /// do there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github: Option<github_access::Ask>,
}

/// Work brought into a new sandbox: a pack (`dine::work_pack`, sent with
/// `FileUpload`) run in its one new project before its agent starts,
/// and the Claude Code session in it the agent resumes. With a session,
/// the prompt is sent to the agent as a message once it has resumed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resume {
    pub pack: files::Attachment,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// Where the work came from, for the sandbox's audit log.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// "owner/name" on GitHub, when the clone it was made from has that
    /// origin: the repository the agent works on, as if it started on it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github: Option<String>,
}

/// The shape of a proposed action (`Request::Propose`), shared with the app.
pub const INTENT_SCHEMA: &str = include_str!("intent-schema.json");

/// What a streamed `Propose` has done or decided so far.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProposeStep {
    /// The sentence went to `model` (`provider/model`) on machine `machine`.
    Asking { model: String, machine: String },
    /// The model's first output arrived.
    Answering,
    /// One field of the answer (`INTENT_SCHEMA`) is complete, as the model
    /// gave it, unchecked. The `Proposal` that follows has every field.
    Field {
        name: String,
        value: serde_json::Value,
    },
}

/// What a proposal may name: everything else is dropped by the app.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposeCatalog {
    #[serde(default)]
    pub machines: Vec<String>,
    #[serde(default)]
    pub repos: Vec<String>,
    /// Agent ids, `claude`, `pi` and so on.
    #[serde(default)]
    pub agents: Vec<String>,
    /// Credential ids, each with what it is, `google-alice: Google, Gmail read-only`.
    #[serde(default)]
    pub credentials: Vec<String>,
    /// Connector ids, each with what it reaches.
    #[serde(default)]
    pub connectors: Vec<String>,
    /// Workflow ids, each with its name.
    #[serde(default)]
    pub workflows: Vec<String>,
    /// Page ids, each with its name.
    #[serde(default)]
    pub pages: Vec<String>,
    /// The names of the asker's Chrome profiles.
    #[serde(default)]
    pub browser_profiles: Vec<String>,
}

/// The first frame of every request stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    /// Create a workspace with its first agent. Returns once the sandbox is
    /// being created; progress arrives through `Watch` and `List`.
    New {
        projects: Vec<ProjectSource>,
        agent: AgentSpec,
        /// Credentials to grant. `None` grants the stored credentials set to
        /// be granted by default (one per variable); a list, even an empty
        /// one, grants exactly those.
        #[serde(default)]
        credentials: Option<Vec<String>>,
        /// Files sent with `FileUpload`, written into the new sandbox under
        /// `files::UPLOAD_DIR` before the agent starts. Their paths are
        /// added to the prompt.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files: Vec<files::Attachment>,
        /// Which hosts the sandbox can reach, set before it boots. `None`:
        /// the starter's default (`Profile::network_for`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        network: Option<Network>,
        /// How many levels of agents this sandbox's agents may start with
        /// `dine` inside it: 0 (the default) none, 1 children, 2 children
        /// that may start their own. See `delegate`.
        #[serde(default)]
        delegate: u8,
        /// The asker's Chrome profiles (names) the sandbox gets, each in a
        /// Chrome of its own signed in to its sites. Empty (the default):
        /// none.
        #[serde(
            default,
            alias = "browser_profile",
            deserialize_with = "browser::one_or_many",
            skip_serializing_if = "Vec::is_empty"
        )]
        browser_profiles: Vec<String>,
        /// A bare sandbox (`bare`): none of the owner's agent profile, and
        /// strict defaults: no credentials and no network unless chosen,
        /// no delegation. `None`: the full profile.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bare: Option<bare::Bare>,
        /// The model, added instructions and size, as a workflow sets them
        /// (New agent prefilled from one). Unset: the agent's own defaults.
        #[serde(flatten)]
        tune: StartTune,
    },
    List,
    /// Switches the stream to terminal frames.
    Attach {
        agent: AgentId,
    },
    /// An agent's status and the last `lines` lines of its terminal as
    /// plain text (`Response::Screen`), for whoever may attach to it:
    /// `dine screen`. A stopped sandbox's text is empty.
    Screen {
        agent: AgentId,
        #[serde(default = "screen_lines")]
        lines: u32,
    },
    Stop {
        workspace: WorkspaceId,
    },
    Start {
        workspace: WorkspaceId,
    },
    /// Deletes a sandbox, after storing its transcript a last time
    /// (docs/design/transcripts.md). `force` deletes it even when that
    /// capture fails.
    Remove {
        workspace: WorkspaceId,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        force: bool,
    },
    /// Pauses a sandbox to give its memory back (docs/pause.md): refused
    /// while any agent in it works, waits for input or has a terminal
    /// attached. It comes back on its own on the next message, attach,
    /// schedule or API call naming it, or with `Start`.
    Pause {
        workspace: WorkspaceId,
    },
    /// Ends one agent's program; the sandbox and its other agents keep
    /// running. Replies once the program has exited.
    StopAgent {
        agent: AgentId,
    },
    /// Ends one agent if it runs and removes it from its sandbox, which
    /// keeps running with its other agents. Refused for the last agent.
    RemoveAgent {
        agent: AgentId,
    },
    /// Switches the stream to `Event` frames, starting with the current
    /// state. With `usage`, `Usage` events follow every few seconds too;
    /// machines from before them ignore the field.
    Watch {
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        usage: bool,
    },
    /// Admits a device key directly, for the owner at the control plane.
    /// `gateway` also marks it as a sign-in gateway, which may speak for
    /// the people signed in through it (another machine's `--lan-open`).
    AddClient {
        key: String,
        name: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        gateway: bool,
    },
    /// What the web app's config.json needs: the machines to sign in to,
    /// this one first.
    WebConfig,
    /// The web app on this machine's private network address, for a phone
    /// on the same Wi-Fi (`dine lan-app`): turns it on or off for good, or
    /// with `None` only asks. Local only.
    LanApp {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on: Option<bool>,
    },
    Fleet,
    /// The fleet's devices, each with when it was last used, from the
    /// control plane (a worker passes it on). Replies `Devices`.
    Devices,
    /// A worker's note of the devices that made requests to it since it
    /// last told, for the control plane to keep each device's latest. The
    /// machine is the one that sent it, never one it names. Replies `Ok`.
    DevicesUsed {
        used: Vec<DeviceUsed>,
    },
    /// Points every machine and device of the fleet at one relay, or back
    /// at the default relays with `None`. Local only.
    SetRelay {
        relay: Option<String>,
    },
    /// Whether dined, from its own service, reaches the relay at `host`
    /// over HTTPS (`dine relay check`). Local only.
    RelayReach {
        host: String,
    },
    /// Removes a client or machine from the fleet for good.
    Revoke {
        id: String,
    },
    /// Renames a machine of the fleet, by id or current name. Only that
    /// machine signs its name, so the request reaches it: another machine
    /// passes it on.
    RenameMachine {
        machine: String,
        name: String,
    },
    /// This machine's own settings (`MachineSettings`).
    MachineSettingsGet,
    /// Turns a sentence ("start an agent to triage my inbox") into one
    /// proposed action, with a model this machine already has: its Pi
    /// default model, else the asker's stored Claude credential. Answered
    /// with `Proposal`; nothing is started. With `stream`, `ProposeStep`
    /// frames come first on the same stream, one per thing done or
    /// decided, then the `Proposal` or `Error`; a dine without `stream`
    /// sends only the last frame.
    Propose {
        text: String,
        /// The names the model may choose from.
        catalog: ProposeCatalog,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        stream: bool,
    },
    /// Replaces this machine's settings. They apply to sandboxes made
    /// from then on; answered with the settings as kept.
    MachineSettingsSet {
        settings: MachineSettings,
    },
    /// This machine's setup script and its image (`SetupScript`). The
    /// owner at the machine only.
    SetupScriptGet,
    /// Sets (or with `None` removes) the script dine runs as root in a copy
    /// of the base image to make this machine's own image, which new
    /// sandboxes start from once it is built. Answered at once with
    /// `SetupScript`; the image builds in the background. The owner at the
    /// machine only: it runs as root in every new sandbox's image.
    SetupScriptSet {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        script: Option<String>,
    },
    /// How this machine updates itself, and how its last updates went.
    UpdateStatus,
    /// Replaces this machine's update settings: the owner at the machine
    /// only, as they say which credential reads the builds.
    UpdateSet {
        settings: update::UpdateSettings,
    },
    /// Stops or resumes installing updates; checks go on.
    UpdatePause {
        paused: bool,
    },
    /// Checks for a newer build now, and starts installing it when there
    /// is one and no other machine is updating. Answered after the check.
    UpdateNow,
    /// The fleet's voice settings and the asker's choice of voices.
    /// Replies `Voice`.
    VoiceGet,
    /// Sets the fleet's speech servers (owners only); `None` turns voice off.
    VoiceSet {
        settings: Option<voice::VoiceSettings>,
    },
    /// Keeps the asker's own choice of voices. Replies `Ok`.
    VoicePrefsSet {
        prefs: voice::VoicePrefs,
    },
    /// The voices the text-to-speech engine offers. Ask the speech
    /// machine. Replies `VoiceVoices`.
    VoiceVoices,
    /// A short sample of `voice`. Ask the speech machine. Replies `VoicePreview`.
    VoicePreview {
        voice: String,
    },
    /// Speaks a sentence and hears it back on the speech machine, timing
    /// each engine. Replies `VoiceCheck`.
    VoiceCheck,
    /// Switches the stream to voice frames (`voice::VoiceFrame`): the
    /// app's microphone up, what was heard and what to say down. Ask the
    /// speech machine. `dictate`: the words show while the owner speaks and
    /// Stop gives the whole clip's (dine::dictation), with no turns; a dined
    /// from before it reads the stream as a plain one.
    VoiceStream {
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        dictate: bool,
    },
    /// The text an agent ended its last turn with, from its harness's own
    /// record, when that turn's prompt came at or after `since_ms`. Replies
    /// `AgentAnswer`; `text: None` for a harness dine reads no record of.
    AgentAnswer {
        agent: AgentId,
        since_ms: u64,
    },
    /// Switches the stream to raw bytes to and from a TCP port in the sandbox.
    Tunnel {
        workspace: WorkspaceId,
        port: u16,
    },
    /// Switches the stream to HTTP/1 to this machine's preview server: the
    /// machine the HTTPS proxy reaches passes on previews of this machine's
    /// sandboxes (`docs/previews.md`). Each request is checked here.
    PreviewHttp,
    /// Lets a preview origin's key open one port, for `ttl_secs` (at most 12 hours).
    GrantPreview {
        workspace: WorkspaceId,
        port: u16,
        key: String,
        ttl_secs: Option<u64>,
    },
    /// A one-time link that opens one port on this machine's private
    /// network address, for phones on the same network.
    LanPreview {
        workspace: WorkspaceId,
        port: u16,
    },
    /// Changes a sandbox from outside. Restarts it on its own disk and
    /// resumes its agents; progress arrives through `Watch`.
    UpdatePolicy {
        workspace: WorkspaceId,
        change: PolicyChange,
    },
    /// What `Resize` would do, without changing anything. Replies `ResizePlan`.
    ResizePlan {
        workspace: WorkspaceId,
        resize: Resize,
    },
    /// Changes CPUs, memory or disk: live where the sandbox allows, else a
    /// restart on its own disk that resumes its agents. Replies with the
    /// plan it followed; a restart's progress arrives through `Watch`.
    Resize {
        workspace: WorkspaceId,
        resize: Resize,
    },
    /// Stores a real credential on this machine. It never enters a sandbox.
    CredAdd {
        name: String,
        env: String,
        hosts: Vec<String>,
        /// None keeps the value stored under `name`, to change only where it goes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<String>,
        /// The headers the real value may go in. Empty: any header.
        #[serde(default)]
        headers: Vec<String>,
    },
    CredList,
    /// The GitHub repositories a stored credential can see (owned, shared and
    /// its organizations'), most recently pushed first. The token stays on
    /// the machine. Replies `Repos`, or `Error` when there is no GitHub
    /// credential or GitHub refuses it. `credential` is a `CredentialInfo`
    /// id; `None` uses the one named "github". `refresh` skips the cache.
    /// `name` ("owner/name") asks GitHub for that one repository instead,
    /// for one the list does not hold yet; the reply lists only it.
    GithubRepos {
        #[serde(default)]
        credential: Option<String>,
        #[serde(default)]
        refresh: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    /// Each stored GitHub account's pull requests and issues: what needs
    /// the person, their open pull requests, and the ones on this machine's
    /// agents' branches. Answered from what dined knows, refreshed behind
    /// the answer when older than a minute or when `refresh`. Replies
    /// `GithubFeed`.
    GithubFeed {
        #[serde(default)]
        refresh: bool,
    },
    /// One pull request in full, asked of GitHub with credential
    /// `credential`. With `seen`, it counts as looked at now: its activity
    /// so far no longer makes it new. Replies `GithubPull`.
    GithubPull {
        credential: String,
        repo: String,
        number: u64,
        #[serde(default)]
        seen: bool,
    },
    /// Where the GitHub tokens' hourly limits went: this machine's dined's
    /// own calls in the last hour, by what asked and with which
    /// credential; each sandbox's calls to api.github.com from the network
    /// audit log; and each GitHub credential's limits now. Only what the
    /// asker may see. Replies `GithubUsage`.
    GithubUsage,
    CredRemove {
        name: String,
    },
    /// Asks the service again whose credential `name` (a `CredentialInfo`
    /// id) is, now. Replies `Ok`; `CredList` then shows the answer.
    CredCheck {
        name: String,
    },
    /// Sets whether agents started without a chosen list of credentials
    /// (`New` without one, a schedule's new sandbox, an agent started from
    /// inside a sandbox) get credential `name`, a `CredentialInfo` id.
    CredDefault {
        name: String,
        on: bool,
    },
    /// Replaces credential `name`'s tags (a `CredentialInfo` id) with
    /// `tags`, see [`cred_tags`]. Kept with the credential, on the control
    /// plane. Replies `Ok`.
    CredTags {
        name: String,
        tags: Vec<String>,
    },
    /// Replaces the value of token credential `name` (a `CredentialInfo`
    /// id) in place: its id, variable, hosts, headers, name, tags, default
    /// and every grant stay, and sandboxes holding it send `value` from
    /// their next connection on, with no restart. Refused for kinds that
    /// sign in again instead (connected accounts, OAuth, SSH keys,
    /// clusters, databases, cloud accounts, plug-ins). The value is never
    /// sent back. Replies `Ok`; `CredList` then shows whose it is.
    CredSetValue {
        name: String,
        value: control::Secret,
    },
    /// Gives credential `name` a name of its person's own, shown instead of
    /// its id ("aws-personal"); `None` goes back to its own words. Its id,
    /// which grants and workflows hold, does not change. Replies `Ok`.
    CredRename {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    /// Stores an SSH key (see [`ssh`]): the OpenSSH private key file's
    /// text in `private_key`, opened with `passphrase` when it has one, or
    /// a new Ed25519 key when `private_key` is `None`. Kept on the control
    /// plane, sealed; never sent back. Replies `SshKey`.
    SshKeyAdd {
        name: String,
        /// What people call it; empty: the key file's comment, else `name`.
        #[serde(default)]
        label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        private_key: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        passphrase: Option<String>,
        hosts: Vec<String>,
    },
    /// Stores one context of a kubeconfig as a Kubernetes cluster (see
    /// [`kube`]): everything inline, since dined reads no files it names.
    /// `name` defaults to `kube-<context>`. Kept on the control plane, the
    /// token or client key sealed; never sent back. Replies `Credentials`
    /// with the cluster.
    KubeAdd {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        kubeconfig: String,
        /// The context to take; `None`: the kubeconfig's current one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context: Option<String>,
        #[serde(default)]
        namespaces: Vec<String>,
        #[serde(default)]
        read_only: bool,
        /// For a cluster that logs in with its cloud's plugin (EKS, GKE,
        /// AKS): the cloud account dined makes its token from. `None`: the
        /// only account of that cloud.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cloud: Option<String>,
    },
    /// Stores a cloud account (see [`cloud`]): `secret` is the AWS secret
    /// access key, the GCP service account's JSON key, or the Azure client
    /// secret. `name` defaults to `<provider>-<account>`. Kept on the
    /// control plane, sealed; never sent back. Replies `Credentials` with it.
    CloudAdd {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        spec: cloud::CloudSpec,
        secret: String,
    },
    /// The newest entries of a sandbox's audit log (see [`audit`]).
    /// Replies `Audit`.
    SandboxAudit {
        workspace: WorkspaceId,
    },
    /// The network audit log (see [`netaudit`]): the records matching
    /// `query`, or with `summary` a count per hour, sandbox and host. A
    /// signed-in person gets their own sandboxes' only. With `fleet`, every
    /// machine of the fleet answers. Replies `NetAudit`.
    NetAudit {
        #[serde(default)]
        query: netaudit::NetQuery,
        #[serde(default)]
        summary: bool,
        #[serde(default)]
        fleet: bool,
    },
    /// `NetAudit` passed on by another machine of the fleet for `viewer`
    /// (a person's email; none: someone who sees every sandbox).
    NetAuditPeer {
        query: netaudit::NetQuery,
        #[serde(default)]
        summary: bool,
        #[serde(default)]
        viewer: Option<String>,
        /// The asker's signature on their `NetAudit`: a machine other than
        /// the control plane is answered only with it, for whoever signed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proof: Option<control::GrantProof>,
    },
    /// Checks every hash chain of this machine's network audit log.
    /// Replies `NetVerified`.
    NetVerify,
    /// Replaces cluster `name`'s limits. Replies `Ok`.
    KubeLimits {
        name: String,
        namespaces: Vec<String>,
        read_only: bool,
    },
    /// Stores a database credential (see [`db`]): the password is sealed on
    /// the control plane and never sent back. Read-only unless `read_only`
    /// is false. Replies `Credentials` with it.
    DbAdd {
        name: String,
        #[serde(default = "default_engine")]
        engine: String,
        host: String,
        port: u16,
        database: String,
        user: String,
        password: String,
        network: String,
        #[serde(default)]
        sslmode: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tls_name: Option<String>,
        /// A CA to trust, PEM.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ca: Option<String>,
        read_only: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        statement_timeout_ms: Option<u64>,
        #[serde(default)]
        tags: Vec<String>,
    },
    /// Installs the credential plug-in in folder `dir`, a path on this
    /// machine (see [`cred_plugin`]): its files are copied in and pinned.
    /// `name`, `port` and `upstreams` replace the manifest's; `exec` is a
    /// program to put at the manifest's `exec`. The owner at the machine
    /// only. Replies `CredPlugins` with it.
    CredPluginInstall {
        dir: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        port: Option<u16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        upstreams: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exec: Option<String>,
    },
    /// Removes plug-in `name` from this machine, killing every process of
    /// it and their sessions. The owner at the machine only. Replies `Ok`.
    CredPluginRemove {
        name: String,
    },
    /// The plug-ins installed on this machine. Replies `CredPlugins`.
    CredPluginList,
    /// Stores a credential served by plug-in `plugin`: `fields` are its
    /// plain fields, `secrets` its secret ones, sealed on the control plane
    /// and never sent back. Checked against the plug-in's manifest on a
    /// machine that has it installed. Replies `Credentials` with it.
    CredPluginAdd {
        name: String,
        plugin: String,
        #[serde(default)]
        fields: std::collections::BTreeMap<String, String>,
        secrets: cred_plugin::Secrets,
        #[serde(default)]
        tags: Vec<String>,
    },
    /// Replaces database `name`'s guard. Replies `Ok`.
    DbGuard {
        name: String,
        read_only: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        statement_timeout_ms: Option<u64>,
    },
    /// Logs in to database `name` from this machine, which must be on its
    /// network, and says what its role may do. Replies `DbTested`.
    DbTest {
        name: String,
    },
    /// Replaces SSH key `name`'s hosts (a `CredentialInfo` id), see
    /// [`ssh::SshHost`]. Replies `Ok`.
    SshKeyHosts {
        name: String,
        hosts: Vec<String>,
    },
    /// Pins host keys (`type base64` lines) for `host` on `port` of SSH
    /// key `name`, unless that host already has pinned keys: a changed
    /// host key is never replaced this way (`SshKeyUnpin` first). `from`
    /// names the machine that read them from the host; `None`: pasted.
    /// Replies `Ok`.
    SshKeyPin {
        name: String,
        host: String,
        port: u16,
        keys: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<String>,
    },
    /// A machine's record of the signatures its sandboxes' logins asked
    /// for, kept on the control plane. Replies `Ok`.
    SshUsesRecord {
        uses: Vec<ssh::SshUse>,
    },
    /// The latest signatures (of SSH key `key`, else every key the asker
    /// sees), newest first. Replies `SshUses`.
    SshUseList {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
    },
    /// Forgets the pinned host keys of `host` on `port`. Replies `Ok`.
    SshKeyUnpin {
        name: String,
        host: String,
        port: u16,
    },
    /// Clones a repository (or makes an empty one) in a running sandbox.
    AddProject {
        workspace: WorkspaceId,
        source: ProjectSource,
    },
    /// Deletes a project's directory from a running sandbox.
    RemoveProject {
        workspace: WorkspaceId,
        name: String,
    },
    /// Starts another agent in a running sandbox. Replies `Created`.
    AddAgent {
        workspace: WorkspaceId,
        agent: AgentSpec,
    },
    /// A one-time token that lets another machine join this fleet.
    CreateInvite,
    /// Makes this machine join the fleet behind an invite token. Local only.
    Join {
        token: String,
    },
    /// Sent by a joining machine on the join ALPN.
    JoinFleet {
        code: String,
        name: String,
        relay: String,
    },
    /// Machines exchange fleet logs; the reply is the merged log.
    SyncFleet {
        fleet: String,
        /// When the sender's agent profile last changed. The side with the
        /// older one fetches the newer with `ProfileGet` and `ProfileBlob`.
        #[serde(default)]
        profile_head: Option<profile::Head>,
        /// The sender's schedules and runs, deleted ones included.
        #[serde(default)]
        schedules: Option<ScheduleSync>,
        /// What the sender knows of each machine's updates (`update`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        updates: Option<Vec<update::UpdateRecord>>,
    },
    /// What changed in each project of a sandbox: files, commits, push status.
    Changes {
        workspace: WorkspaceId,
    },
    /// The diff of one changed file in a project.
    Diff {
        workspace: WorkspaceId,
        project: String,
        path: String,
    },
    /// Who the machine thinks is asking: the signed-in person's email and role.
    Me,
    /// The signed-in person's avatar, fetched by dined.
    Avatar,
    /// A listed person's avatar, fetched by dined: the picture only, never
    /// which GitHub account it came from.
    UserAvatar {
        email: String,
    },
    /// A request made for a signed-in person by another machine's LAN gateway
    /// (only a device of the fleet may send it): `request` runs with that
    /// person's role instead of a device's rights.
    AsUser {
        email: String,
        role: profile::Role,
        request: Box<Request>,
        /// The gateway machine's profile version: a machine with an older
        /// one takes the control plane's list of people before it decides
        /// who this is, so a person just added there is let in.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        profile_head: Option<profile::Head>,
    },
    /// The agent profile every sandbox on every machine gets.
    ProfileGet,
    ProfileUpdate {
        change: profile::ProfileChange,
    },
    /// Up to `profile::CHUNK` bytes of a profile file's contents from
    /// `offset`. Replies `ProfileBlob`.
    ProfileBlob {
        sha256: String,
        offset: u64,
    },
    /// One piece, in order, of contents that a `PutBlobs` change names
    /// next. `data` is base64.
    ProfileUpload {
        sha256: String,
        size: u64,
        offset: u64,
        data: String,
    },
    /// The fleet's Web Push public key and this device's subscription count here.
    PushKey,
    /// Notify this browser when an agent needs input or finishes.
    PushSubscribe {
        endpoint: String,
        p256dh: String,
        auth: String,
    },
    PushUnsubscribe {
        endpoint: String,
    },
    /// Starts or stops the sandbox's Chrome. Clients watch and drive it
    /// with the DevTools protocol through a `Tunnel` to `browser_port`.
    Browser {
        workspace: WorkspaceId,
        on: bool,
    },
    /// The asker's Chrome profiles, and when sandboxes used them. Replies
    /// `ChromeProfiles`.
    ChromeProfileList,
    /// Makes profile `name` from a Chrome profile directory: `archive` is a
    /// tar (in base64) of its `Default/Cookies` and `Default/Local Storage`.
    /// Replies `ChromeProfileSaved`.
    ChromeProfileImport {
        name: String,
        archive: String,
    },
    /// Renames profile `profile` or marks it read-only. Replies `Ok`.
    ChromeProfileSet {
        profile: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        read_only: Option<bool>,
    },
    /// Opens a short-lived sandbox whose Chrome the person drives from the
    /// app to sign in to sites: a new profile `name`, or, with `update`,
    /// their profile `name` as it is. `ChromeProfileSave` keeps it;
    /// `Remove` of the sandbox (or its time running out) keeps nothing.
    /// Replies `Created`.
    ChromeProfileSignIn {
        name: String,
        #[serde(default)]
        update: bool,
    },
    /// Keeps what the sign-in sandbox `workspace`'s Chrome holds as its
    /// profile, then removes the sandbox. Replies `ChromeProfileSaved`.
    ChromeProfileSave {
        workspace: WorkspaceId,
    },
    /// Deletes profile `profile`: no sandbox can start with it again.
    /// Replies `Ok`.
    ChromeProfileRemove {
        profile: String,
    },
    /// Builds the base image now, so the first `New` is fast. Replies when done.
    Prepare,
    /// The agent presets this machine can start.
    Presets,
    /// The fleet's model catalogue as this machine sees it
    /// (docs/design/models.md): every provider, its models, the harnesses
    /// that run them and the asker's credentials that fit.
    Models,
    /// Adds or changes one of the owner's providers in the fleet's Pi
    /// models.json, keeping everything else in it. Answered with
    /// `MachineSettings`.
    ProviderSave {
        provider: models::ProviderDraft,
    },
    /// Removes one of the owner's providers. Answered with `MachineSettings`.
    ProviderDelete {
        id: String,
    },
    /// A provider's models, read from its `GET {base_url}/models`, with the
    /// stored credential holding `env` when one is named (only when the
    /// base URL is on that credential's hosts). Answered with
    /// `ProviderModels`.
    ProviderModels {
        base_url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        env: Option<String>,
    },
    /// Every schedule of the fleet that is not deleted, with its recent runs.
    ScheduleList,
    /// Creates a schedule, or edits the one with that id. The machine that
    /// owns its workspace runs it; this machine sets `machine`, `created_ms`
    /// and `updated_ms`, so a client's values for them are ignored.
    ScheduleSave {
        schedule: Box<schedule::Schedule>,
    },
    ScheduleDelete {
        id: String,
    },
    SchedulePause {
        id: String,
        paused: bool,
    },
    /// Runs it once now, besides its times. The machine that owns it starts
    /// the run within seconds.
    ScheduleRunNow {
        id: String,
    },
    /// A sandbox on the sending machine asks this one (only a machine of
    /// the fleet may send it). It is answered with the sandbox's rights,
    /// never the machine's, and never passed on again.
    /// The owner allows or forbids a sandbox's agents to start agents
    /// (`New`'s `delegate`). Takes effect at once, without a restart.
    SetDelegate {
        workspace: WorkspaceId,
        delegate: u8,
    },
    /// Moves an agent to another model, keeping its conversation: it
    /// restarts on its session with the new model (docs/design/models.md).
    /// When the model's provider needs a credential the sandbox does not
    /// hold, it is refused naming it, unless `grant` names that credential:
    /// then it is granted too, and the sandbox restarts to take it.
    SetModel {
        agent: AgentId,
        model: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        grant: Option<String>,
    },
    FromSandbox {
        caller: delegate::Caller,
        request: delegate::SandboxRequest,
    },
    /// One piece, in order, of a file dropped into the app, kept on this
    /// machine by SHA-256. `data` is base64 of at most `files::CHUNK`
    /// bytes; a piece at offset 0 starts again. Replies `Ok`, or `Error` on
    /// the first piece when `size` is over this machine's limit
    /// (`DINE_UPLOAD_MAX_MIB`, default 50).
    FileUpload {
        sha256: String,
        size: u64,
        offset: u64,
        data: String,
    },
    /// Writes uploaded files into a running sandbox, under
    /// `files::UPLOAD_DIR`, as the agent's user, never over another file.
    /// Replies `Placed` with their paths, in order.
    FilePlace {
        workspace: WorkspaceId,
        files: Vec<files::Attachment>,
    },
    /// A piece of an uploaded file, for the machine that runs a schedule
    /// holding it. Machines only. Replies `ProfileBlob`.
    FileBlob {
        sha256: String,
        offset: u64,
    },
    /// The asker's notification settings and the mail server. Replies `Notify`.
    NotifyGet,
    /// Replaces the asker's own notification settings.
    NotifySet {
        prefs: notify::Prefs,
    },
    /// The asker's own default network for the sandboxes they start;
    /// `None` clears it. Read back from the profile's `networks`.
    NetDefaultSet {
        network: Option<Network>,
    },
    /// Sets the mail server (owners only) and makes the machine asked the
    /// one that sends. `password` is stored on that machine only; `None`
    /// keeps the one it holds. `smtp: None` turns email off.
    SmtpSet {
        smtp: Option<notify::Smtp>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        password: Option<String>,
    },
    /// Sends a test email to the asker's address now. Ask the machine that
    /// sends. Replies `Ok` once the server took it, or `Error` saying why.
    SmtpTest,
    /// The asker's bell on this machine, newest first. Replies `Inbox`.
    Inbox,
    /// Marks these of the asker's notices read here; none: all of them.
    InboxRead {
        #[serde(default)]
        ids: Vec<String>,
    },
    /// Emails for the machine that sends them (only a machine of the fleet
    /// may send it). Replies `Ok` once they are saved there.
    NotifyRelay {
        mails: Vec<notify::Mail>,
    },
    /// The fleet's custom agent definitions a person may use, with the
    /// least-privilege warnings for each against this machine's
    /// credentials, and their recent starts. Replies `AgentDefs`.
    AgentDefList,
    /// Creates a definition, or edits the one with that id. Replies `Ok`.
    AgentDefSave {
        def: Box<agents::AgentDef>,
    },
    AgentDefRemove {
        id: String,
    },
    /// The documents agents published on this machine that the asker may
    /// see, newest first. Replies `Artifacts`.
    ArtifactList,
    /// One document whole, when it is at most `artifacts::MAX_WHOLE`
    /// bytes: what older apps ask. Replies `Artifact`: a Markdown one as
    /// written, an HTML one sanitised (no scripts, handlers, frames or forms).
    ArtifactGet {
        id: String,
    },
    /// Up to `artifacts::CHUNK` bytes of document `id` as `ArtifactGet`
    /// shows it, from `offset`. After the first piece, `version` is the
    /// one it named, so pieces of two versions are never joined. Replies
    /// `ArtifactBytes`.
    ArtifactRead {
        id: String,
        /// One of its files (`Artifact::files`) instead, as kept.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        /// Only an image (a file, or an image document): a Markdown or HTML
        /// document is answered like a missing one, and never read.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        images: bool,
        offset: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        version: Option<String>,
    },
    /// Deletes a document for good. Replies `Ok`.
    ArtifactDelete {
        id: String,
    },
    /// The transcripts the asker may see, newest first; with `query`, those
    /// holding each of its words (`transcripts::Transcript::matches`); with
    /// `before`, those after that one (its `updated_ms` and workspace) in
    /// that order. Answered by the control plane. Replies `Transcripts`, a
    /// page that fits a frame.
    TranscriptList {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        query: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<(u64, WorkspaceId)>,
    },
    /// One workspace's transcript. Replies `Transcript`.
    TranscriptGet {
        workspace: WorkspaceId,
    },
    /// Up to `transcripts::PIECE` bytes of one of its logs from `offset`.
    /// Replies `TranscriptBytes`.
    TranscriptRead {
        workspace: WorkspaceId,
        name: String,
        offset: u64,
    },
    /// Deletes a transcript for good; its sandbox, if any, stays. Replies `Ok`.
    TranscriptDelete {
        workspace: WorkspaceId,
    },
    /// A worker stores what it knows of one of its workspaces
    /// (`transcripts::Meta`, as JSON), and with `deleted`, that the
    /// workspace is gone. Replies `TranscriptLogs`: the logs kept so far.
    CpTranscriptPut {
        workspace: WorkspaceId,
        meta: control::Secret,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        deleted: bool,
    },
    /// A worker stores a piece of one of a workspace's logs: with
    /// `replace`, of a new copy of it, begun at offset 0 and kept once
    /// the `last` piece arrives; else added at its end (`at` its size).
    /// `data` in base64. Replies `Ok`.
    CpTranscriptLog {
        workspace: WorkspaceId,
        name: String,
        at: u64,
        data: control::Secret,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        replace: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        last: bool,
    },
    /// Starts the asker's orchestrator (docs/design/orchestrator.md) on
    /// this machine, the control plane: one per owner. Replies `Created`.
    ChatStart {
        harness: Harness,
        /// The stored credential it signs in to its model with, which must
        /// be one of `harness`'s sign-ins; none: no credential at all (it
        /// signs in inside its terminal). Never chosen for the owner.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        credential: Option<String>,
    },
    /// The asker's orchestrator chat: every item changed after revision
    /// `after`, and the orchestrator as it is now. With `wait_ms`, waits up
    /// to that long (at most `chat::MAX_WAIT_MS`) for something new.
    /// Replies `Chat`.
    ChatGet {
        #[serde(default)]
        after: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wait_ms: Option<u32>,
    },
    /// A message from the owner to their orchestrator, starting its
    /// sandbox if it is not running. Replies `Ok`.
    ChatSend {
        text: String,
    },
    /// The owner's answer to a proposal. On approval it replies
    /// `ChatProposal` with the proposal, once: the app sends its request
    /// and reports with `ChatOutcome`. Declined: `ChatProposal` with none.
    ChatDecide {
        id: u64,
        approve: bool,
    },
    /// What the request of an approved proposal answered. Replies `Ok`.
    ChatOutcome {
        id: u64,
        ok: bool,
        text: String,
    },
    /// The phone calls agents asked for on this machine that the asker
    /// may see, newest first, and the calling settings. Replies `Calls`.
    CallList,
    /// The actions agents asked the owner to approve on this machine that
    /// the asker may see, newest first. Replies `Approvals`.
    ApprovalList,
    /// The owner's answer to an action waiting for approval: only an
    /// approval does it. Replies `Approval`.
    ApprovalDecide {
        id: String,
        approve: bool,
    },
    /// The owner's answer to a call waiting for approval: only an
    /// approval dials it. Replies `Call`.
    CallDecide {
        id: String,
        approve: bool,
    },
    /// Hangs up a call in progress. Replies `Call`.
    CallHangUp {
        id: String,
    },
    /// The owner's limits for every call on this machine. Replies `Ok`.
    CallLimitsSet {
        limits: calls::Limits,
    },
    /// Keeps the calling provider's API key on this machine, after asking
    /// the provider which phone numbers it has. Replies `Calls`.
    CallConnect {
        key: String,
    },
    /// Forgets the calling provider's key. Replies `Ok`.
    CallDisconnect,
    /// Starts a custom agent with exactly its definition's settings. Only
    /// the prompt (none: the definition's) and attached files are the
    /// starter's. Ask the machine it is pinned to. Replies `Created`; its
    /// final answer is kept as a run of the definition.
    AgentDefStart {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files: Vec<files::Attachment>,
    },
    /// Stores an OAuth refresh credential (Google's, as the gws CLI keeps
    /// it). dined refreshes it on the host and a sandbox only ever gets a
    /// placeholder for the short-lived access token, sent in the
    /// Authorization header to `hosts`; the refresh token and client
    /// secret never leave the machine. dined refreshes once before
    /// storing, so a refused token is an error here.
    CredAddOauth {
        name: String,
        env: String,
        hosts: Vec<String>,
        client_id: String,
        client_secret: String,
        refresh_token: String,
        /// Where the refresh goes; must be HTTPS.
        token_url: String,
    },
    /// The data providers this machine can connect, with the OAuth client
    /// set for each. Connected accounts are credentials (`CredList`).
    /// Replies `Connectors`.
    ConnectorList,
    /// Sets one of the owner's OAuth clients for `provider`: client
    /// `client` (an id), or, with none, the one with this `client_id`, or
    /// a new one under `label` (only the first may go without: it is the
    /// default). `client_secret` `None` keeps the one stored. Replies `Ok`.
    ConnectorClientSet {
        provider: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        client_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client_secret: Option<String>,
        redirect_uri: String,
    },
    /// Gives client `client` of `provider` another label. Replies `Ok`.
    ConnectorClientRename {
        provider: String,
        client: String,
        label: String,
    },
    /// Removes client `client` of `provider` (none: its default), refused
    /// while a connection still uses it. Replies `Ok`.
    ConnectorClientRemove {
        provider: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client: Option<String>,
    },
    /// Starts connecting an account: dined makes the state and PKCE
    /// verifier, keeps them, and replies `ConnectStart` with the address
    /// to send the browser to. `redirect_uri` must be the client's exactly.
    /// `reconnect` (a credential id) signs that connection in again with
    /// its own scopes and client; `scopes` and `client` are then ignored.
    /// `client` (an id) picks the OAuth client; none: the default.
    ConnectBegin {
        provider: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client: Option<String>,
        #[serde(default)]
        scopes: Vec<String>,
        redirect_uri: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reconnect: Option<String>,
        /// The account the person means to connect (alice@example.com),
        /// sent to the provider as its sign-in hint. None: the provider asks.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account: Option<String>,
    },
    /// What the provider sent back to the redirect URI. dined exchanges
    /// the code itself, so no token reaches the browser, and stores the
    /// connection as a credential. Replies `Connected`.
    ConnectFinish {
        state: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<String>,
        /// The provider's `error`, e.g. `access_denied`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// Starts signing Codex in with a ChatGPT plan through OpenAI's Sign in
    /// with ChatGPT token sharing (`dine connect chatgpt`). dined makes the
    /// sign-in's state, nonce and PKCE verifier, keeps them, and replies
    /// `ConnectStart` with OpenAI's page to open. `reconnect`: the name of a
    /// ChatGPT connection to sign in again with its own issued client.
    ChatgptConnectBegin {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reconnect: Option<String>,
    },
    /// Finishes a sign-in begun with `ChatgptConnectBegin`: `callback` is
    /// the address OpenAI sent the browser back to (on 127.0.0.1, which a
    /// machine without a browser does not serve: the person pastes it).
    /// dined exchanges its code, stores the connection, and replies
    /// `Connected`.
    ChatgptConnectFinish {
        callback: String,
    },
    /// Connects GitHub as the fleet's GitHub App (owner). Before the app
    /// exists, replies `GithubAppForm`, which makes it in the personal
    /// account's settings or organization `org`'s; GitHub then sends the
    /// browser to `redirect_uri` with a code and the state, for
    /// `ConnectFinish`, which replies `ConnectStart` with where to install
    /// it. Once it exists, replies `ConnectStart` with that address.
    GithubAppBegin {
        redirect_uri: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        org: Option<String>,
    },
    /// Starts connecting an AWS account through IAM Roles Anywhere
    /// (owner): dined makes a CA and certificate and a one-time code, keeps
    /// them sealed, and replies `AwsConnectStart` with the CloudFormation
    /// quick-create link, every parameter filled in, for the role to have
    /// managed policies `policies` (`AwsConnectUpload`, the template to
    /// upload, where the fleet hosts none). The stack reports back by itself
    /// (`CpAwsCallback`); `AwsConnectStatus` says how it went.
    AwsConnectBegin {
        region: String,
        #[serde(default)]
        policies: Vec<String>,
    },
    /// How Connect AWS `id` is going. Replies `AwsConnectState`.
    AwsConnectStatus {
        id: String,
    },
    /// Starts connecting a Google Cloud project with no key (owner):
    /// dined makes this connection's signing key and replies
    /// `GcpConnectStart` with Google's consent address (scope
    /// cloud-platform, asked once, never kept), through the Google OAuth
    /// client `client` (none: the default), whose redirect URI must be
    /// `redirect_uri`. `ConnectFinish` with Google's code then makes, in
    /// project `project_id`, a workload identity pool trusting only dine's
    /// key, a service account only dine may act as, and the roles of
    /// `preset` (read-only, cloud-run, storage) plus `roles`, revokes
    /// Google's token, and replies `CloudConnecting`; `GcpConnectStatus`
    /// says how it goes. `tags` tag the account.
    GcpConnectBegin {
        project_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preset: Option<String>,
        #[serde(default)]
        roles: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client: Option<String>,
        redirect_uri: String,
        #[serde(default)]
        tags: Vec<String>,
    },
    /// How Connect Google Cloud `id` is going. Replies `CloudConnectState`.
    GcpConnectStatus {
        id: String,
    },
    /// Where dine's CloudFormation template is hosted, in S3 (owner).
    /// dined fetches it and keeps the address only when it is exactly
    /// dine's template. Replies `Ok`.
    AwsTemplateSet {
        url: String,
    },
    /// From the machine serving the public connect callback: a stack's
    /// report. Only the control plane knows whether `code` is one it issued.
    CpAwsCallback {
        code: String,
        trust_anchor_arn: String,
        profile_arn: String,
        role_arn: String,
    },
    /// From the machine serving the public connect callback: where it is
    /// and the SHA-256 of its certificate, which stacks pin.
    CpCallbackRegister {
        url: String,
        pin: String,
    },
    /// Sets the owner's Entra app that Connect Azure goes through (owner):
    /// a multi-tenant app registered once, with no client secret. A new
    /// app gets dine's own certificate, whose key never leaves the control
    /// plane; the owner adds the certificate (`AzureAppInfo::cert_pem`) to
    /// the app. Setting an app with the same client id again keeps its
    /// certificate. Replies `AzureApps`.
    AzureAppSet {
        client_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        /// The app's address ending in /connectors/callback, as registered.
        redirect_uri: String,
    },
    /// Sets up the fleet's Entra app in one sign-in (the fleet's owner):
    /// dined starts Microsoft's device code sign-in for Microsoft's public
    /// Graph Command Line Tools client, asking for one Graph permission,
    /// `permission`: `create` (AppRegistration.Create, the least) or `all`
    /// (Application.ReadWrite.All, for a directory that refuses the first).
    /// Replies `AzureSetupStart` with the code to enter. Once the person
    /// signs in, dined makes the multi-tenant app with `redirect_uri` and
    /// dine's certificate (no secret), keeps it as `AzureAppSet` does, and
    /// drops the Graph token. `AzureSetupStatus` says how it went.
    AzureSetupBegin {
        permission: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tenant: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        redirect_uri: String,
    },
    /// How Set up Azure `id` is going. Replies `AzureSetupState`.
    AzureSetupStatus {
        id: String,
    },
    /// Stops Set up Azure `id`: its sign-in code is no longer followed, and
    /// no app is made from it. Replies `Ok`.
    AzureSetupCancel {
        id: String,
    },
    /// The owner's Entra apps. Replies `AzureApps`.
    AzureAppList,
    /// Removes Entra app `id`, refused while an account uses it. Replies `AzureApps`.
    AzureAppRemove {
        id: String,
    },
    /// Starts Connect Azure (owner): dined replies `AzureConnectStart` with
    /// Microsoft's sign-in address for app `app` (none: the first). The
    /// person signs in to `tenant` (a directory id or domain; none: their
    /// work or school account's own); Microsoft sends the browser to the
    /// app's /connectors/callback with a code, for `ConnectFinish`, and
    /// dined lists the subscriptions and resource groups the person may
    /// give roles in. Nothing is given until `AzureConnectFinish`.
    /// `remove` (an account Connect Azure made) instead signs in to delete
    /// the role assignments dine made for it, then the account.
    AzureConnectBegin {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        app: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tenant: Option<String>,
        /// The app's address the browser comes back to; none: the app's own.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        redirect_uri: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        remove: Option<String>,
    },
    /// How Connect Azure `id` is going. Replies `AzureConnectState`.
    AzureConnectStatus {
        id: String,
    },
    /// Gives the app's identity role `role` (a preset's key, a role name
    /// or a role definition id) at `scope` (a subscription or resource
    /// group the sign-in listed), with the person's sign-in, then keeps
    /// the account; agents get tokens for `resources` (keys of dine's
    /// Azure resources; none: Resource Manager). Replies `AzureConnectState`.
    AzureConnectFinish {
        id: String,
        scope: String,
        role: String,
        #[serde(default)]
        resources: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default)]
        tags: Vec<String>,
    },
    /// GitHub installed the fleet's app as `installation_id` (sent to the
    /// setup URL). dined asks GitHub, as the app, which account it is on,
    /// mints its first token and keeps the connection. Replies `Connected`.
    GithubInstalled {
        installation_id: u64,
    },
    /// Connects API token service `provider` with `token`, made in the
    /// service with `scope`. dined asks the service whose token it is and
    /// keeps it only when the service agrees on the scope; the token is
    /// never sent back. Connecting a service on the home network adds its
    /// hosts to the machine's LAN hosts (owner only). `label` names the
    /// new connection as `ConnectionRename` does, `tags` tag it as
    /// `CredTags` does. Replies `Connected`.
    TokenConnect {
        provider: String,
        scope: String,
        token: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tags: Vec<String>,
    },
    /// Limits what the tokens of GitHub App connection `credential` may
    /// do: only `repositories` of its installation (names, or owner/name
    /// with the installation's account; none: all of them), and change
    /// workflow files only with `workflows`. dined mints a token with the
    /// new limits first, so limits GitHub refuses change nothing, then
    /// revokes the old token. `copy` (a name) leaves the connection as it
    /// is and makes a second one on the same installation with these
    /// limits, to grant only the sandboxes that need them. Replies
    /// `Connected`. `access` leaves less than everything but workflow files
    /// to its tokens. The parts of the connection dine made for agents
    /// (`github_access::Reach::part_of`) never keep more than its new limits.
    GithubLimits {
        credential: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        repositories: Vec<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        workflows: bool,
        #[serde(default, skip_serializing_if = "github_access::Access::is_full")]
        access: github_access::Access,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        copy: Option<String>,
    },
    /// Names a connection (a credential id) as its person likes; `None`
    /// goes back to the provider's words. Its id does not change. Replies `Ok`.
    ConnectionRename {
        credential: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    /// Queues a message for an agent, delivered once it is ready, also
    /// after dined restarts. Replies `MessageQueued`.
    SendMessage {
        agent: AgentId,
        text: String,
        /// Type it in at once, even while the agent works: harnesses such
        /// as Claude Code and Codex queue what is typed mid-turn.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        now: bool,
    },
    /// An agent's messages, oldest first. Replies `Messages`.
    Messages {
        agent: AgentId,
    },
    /// Sends Esc to an agent's terminal, as its owner would press it to
    /// stop what the agent does (a stalled agent's hung tool): nothing else
    /// is typed. Only on request; dine never does it on its own. Replies `Ok`.
    Interrupt {
        agent: AgentId,
    },
    /// Gives an agent a name of its owner's, shown in place of the first
    /// line of its prompt in lists, notifications and transcripts. A blank
    /// or missing name clears it. Starts nothing: a stopped or paused
    /// sandbox stays so. Replies `Ok`.
    RenameAgent {
        agent: AgentId,
        #[serde(default)]
        name: Option<String>,
    },
    /// Gives a sandbox the name of its group of agents in the app, in
    /// place of its repositories or project folder (whose own name stays).
    /// A blank or missing name clears it. Starts nothing. Replies `Ok`.
    RenameGroup {
        workspace: WorkspaceId,
        #[serde(default)]
        name: Option<String>,
    },
    /// Brings back a sandbox that failed or stopped, or the agents in it
    /// that crashed, with their files and conversations: starts it again,
    /// or, when its disk is gone, builds it again from its last checkpoint.
    Recover {
        workspace: WorkspaceId,
    },
    /// The full log of the sandbox's last failure: the error, the exact
    /// command dined ran, how it ended, all it printed, its systemd unit's
    /// journal and the end of the sandbox's own logs. Replies `FailureLog`.
    FailureLog {
        workspace: WorkspaceId,
    },
    /// A sandbox's CPU and memory from `from_ms` to `to_ms` (default now),
    /// at most `max_points` of them (default 1000), and what happened to it
    /// then. Without `from_ms`: the last 15 minutes, every reading. Replies
    /// `Vitals`.
    Vitals {
        workspace: WorkspaceId,
        #[serde(default)]
        from_ms: Option<u64>,
        #[serde(default)]
        to_ms: Option<u64>,
        #[serde(default)]
        max_points: Option<u32>,
    },
    /// The checkpoints of a sandbox's projects, newest first. Replies
    /// `Checkpoints`; works while the sandbox is down.
    Checkpoints {
        workspace: WorkspaceId,
    },
    /// Puts a project's files back as a checkpoint had them, after saving
    /// a checkpoint of how they are now.
    RestoreCheckpoint {
        workspace: WorkspaceId,
        project: String,
        checkpoint: String,
    },
    /// A piece, from `offset`, of a gzipped tar of each project's files as
    /// of its newest checkpoint (taken now if the sandbox runs). Works while
    /// the sandbox is down. Replies `ProfileBlob`.
    FilesArchive {
        workspace: WorkspaceId,
        offset: u64,
    },
    /// A piece, from `offset`, of a pack of project `project`'s work (the
    /// only project when `None`) to carry it to another computer: a shell
    /// script holding every branch, the working tree as it is now and the
    /// project's Claude Code sessions, scrubbed of secrets. `sh pack.sh`
    /// in a clone puts it in place (`dine pull`). Made at offset 0; the
    /// sandbox must run. Replies `ProfileBlob`. `haves` names commits the
    /// clone has (`dine::work_pack::HAVES`), which the pack leaves out;
    /// without it, what the sandbox's remote-tracking branches hold is left
    /// out, and the pack fetches it from the remote when the clone lacks it.
    WorkPack {
        workspace: WorkspaceId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<String>,
        offset: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        haves: Option<Vec<String>>,
    },
    /// The pack `WorkPack` makes, in one go: replies `PackStream { size }`,
    /// then exactly `size` raw bytes of it on the same stream. `haves` as
    /// `WorkPack`'s (empty: what the sandbox's remote-tracking branches
    /// hold is left out). With `no_session`, the code only: the project's
    /// Claude Code sessions are not read.
    WorkPackStream {
        workspace: WorkspaceId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<String>,
        #[serde(default)]
        haves: Vec<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        no_session: bool,
    },
    /// A one-time address (`/handoff/<code>` on the app's origin) that brings
    /// project `project` of sandbox `workspace` on machine `machine` to a
    /// computer: `curl -fsSL <url> | sh` in a clone. Only the LAN-open
    /// gateway answers it; the code is single use, expires in minutes and
    /// is redeemed as the person who asked. Replies `PackLink`.
    PackLink {
        machine: String,
        workspace: WorkspaceId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<String>,
    },
    /// The terminal waiting for approval with this user code
    /// (`curl .../handoff | sh`, RFC 8628). Replies `DeviceRequest`.
    DeviceLookup {
        user_code: String,
    },
    /// Approves that terminal (its work then starts an agent on `machine`,
    /// this one when `None`, as the person approving, with their default
    /// credentials only when `credentials`), or denies it.
    DeviceDecide {
        user_code: String,
        approve: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        machine: Option<String>,
        #[serde(default)]
        credentials: bool,
    },
    /// A device that is not in the fleet asks to join, on the pair ALPN
    /// (docs/pairing.md). It shows `user_code` from the reply
    /// (`PairStarted`) until someone signed in types it and approves.
    PairStart {
        name: String,
    },
    /// It asks whether it was let in (RFC 8628 3.4). Replies `PairStatus`.
    PairPoll {
        device_code: String,
    },
    /// It scanned a one-time code from "Add a device" (`PairInvite`): it
    /// asks to join as with `PairStart`, and the code's maker sees it
    /// (`PairInviteStatus`) to approve. Replies `PairStarted`.
    PairRedeem {
        token: String,
        name: String,
    },
    /// The device waiting with the code `code`, as typed by someone signed
    /// in. Replies `Pairing`.
    PairLookup {
        code: String,
    },
    /// Lets in (`approve`) or refuses the device waiting with `code`.
    /// Replies `Ok` once it is in the fleet.
    PairDecide {
        code: String,
        approve: bool,
        /// The key of the device being let in, as `PairLookup` showed it:
        /// signed with the code, so the control plane admits that key and
        /// no other when a worker passes the approval on.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
    },
    /// A one-time code, for a QR code, that a new device scans to ask to
    /// join, within minutes. Replies `PairInvited`.
    PairInvite,
    /// The device that scanned this machine's code `token`, once one has.
    /// Replies `PairInviteStatus`.
    PairInviteStatus {
        token: String,
    },
    /// `FileUpload` in one go: replies `Ok`, then takes exactly `size` raw
    /// bytes on the same stream and replies `Ok` once they are kept (or
    /// `Error`, the SHA-256 or the limit failing).
    FileUploadStream {
        sha256: String,
        size: u64,
    },
    /// A worker passes on a request for the fleet's state (credentials,
    /// profile, schedules, ...) to the control plane, which answers it with
    /// `from`'s rights. `machine` is the worker, where "here" means.
    ToControlPlane {
        from: control::Forwarded,
        machine: String,
        request: Box<Request>,
        /// The asker's signature on `request` (a device's, the CLI's
        /// device key's, or the sign-in gateway's for a person): the
        /// control plane changes nothing for a worker without one
        /// (`control::SIGNED_OPS`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proof: Option<control::GrantProof>,
    },
    /// A worker asks the control plane for credentials. Without `names`,
    /// every one with no value (to choose a new sandbox's grants). With
    /// `names`, the values of those the grant ledger holds for `workspace`
    /// on the asking machine, and nothing else; `proofs` first open grants
    /// for it (a device's signed request, a run the control plane started,
    /// a child of a sandbox there). The ledger keeps only `names` of what
    /// it held, so a revoke or a removal (`Some(vec![])`) narrows it.
    /// Replies `HeldCredentials`.
    CpCredentials {
        #[serde(default)]
        names: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace: Option<WorkspaceId>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        proofs: Vec<control::GrantProof>,
        /// The sandbox was removed: every grant of it ends, Chrome
        /// profiles too. Otherwise an empty `names` only ends its
        /// credentials (a revoke of its last one).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        removed: bool,
        /// Credentials granted to it with approval: the ledger keeps them
        /// (opened by the same proofs) and no value of theirs is sent.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        ask: Vec<String>,
        /// The sandbox as it was made (`Workspace::born`): another mark
        /// under the same id is a new sandbox, whose grants start afresh.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        born: Option<String>,
    },
    /// From a worker: a sandbox there asks its owner to approve `action`
    /// with a credential the grant ledger gives it with approval
    /// (`credential`, or the only one that can). The control plane keeps
    /// the request, rings the owner's bell, and does it once approved, with
    /// the credential no worker holds. Replies `ApprovalAsked`.
    CpApprovalAsk {
        workspace: WorkspaceId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        born: Option<String>,
        action: approvals::Action,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        credential: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<AgentId>,
        agent_title: String,
    },
    /// From a worker: one of its sandbox `workspace`'s requests kept on the
    /// control plane. Replies `Approval`.
    CpApprovalGet {
        workspace: WorkspaceId,
        /// The sandbox as it was made: a later one of the same id reads none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        born: Option<String>,
        id: String,
    },
    /// A worker about to start the sandbox a device's signed `Request::New`
    /// asks for: which GitHub connections it gets in place of those that
    /// reach more than its repositories. The control plane works it out from
    /// what was signed, and makes them. Uses up no signature. Replies
    /// `GithubParts`.
    CpGithubParts {
        proof: control::GrantProof,
    },
    /// A worker reports its sandboxes' grants once, after the upgrade that
    /// brought the grant ledger. Taken only from machines that were in the
    /// fleet when the ledger began, and once each. Replies `Ok`.
    CpGrantImport {
        grants: Vec<control::ImportedGrant>,
    },
    /// The grant ledger: which sandbox on which machine holds which
    /// credentials and why, and its audit log. Owner only. Replies `GrantLedger`.
    GrantLedger,
    /// A worker's AWS proxy hands the control plane a call it checked that
    /// an access-key account's session cannot make (IAM, most of STS), as
    /// JSON (`dine::aws_proxy::Relayed`). The control plane checks it
    /// again, signs it with the account's long-lived key and replies
    /// `AwsSigned`. Nothing in it is secret of dine's; the sandbox's data
    /// is, so it is a `Secret`.
    CpAwsSign {
        request: control::Secret,
    },
    /// A worker starting a sandbox's Chrome on profile `profile` (an id)
    /// of `owner` asks the control plane for it, which records the use.
    /// Replies `HeldChromeProfile`.
    CpChromeProfileGet {
        profile: String,
        #[serde(default)]
        owner: Option<String>,
        workspace: WorkspaceId,
        /// What uses it, for the record: the agent's name, or "Sign-in".
        agent: String,
        #[serde(default)]
        started_by: Option<String>,
    },
    /// A worker whose sandbox stopped hands back the profile's state as
    /// the sandbox left it (`archive`, a tar in base64), or nothing. The
    /// control plane keeps it unless the profile is read-only, and ends the
    /// use. Replies `Ok`.
    CpChromeProfilePut {
        profile: String,
        workspace: WorkspaceId,
        #[serde(default)]
        archive: Option<control::Secret>,
        /// The person's own sign-in: kept even when the profile is read-only.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        force: bool,
    },
    /// The control plane tells a worker that these credentials changed, so
    /// sandboxes holding them get the new values.
    CredsChanged {
        names: Vec<String>,
    },
    /// The control plane asks a machine for the fleet state it kept before
    /// the control plane existed. Replies `StateExport`.
    StateExport,
    /// A piece of one of that state's profile files.
    StateBlob {
        sha256: String,
        offset: u64,
    },
    /// From a control plane that stored the state without confirming it.
    /// Refused: nothing is deleted on its word alone.
    StateDrop,
    /// The control plane stored that state and confirms what it got: the
    /// machine checks it against what it holds and only then lets go of
    /// it, keeping a dated backup of its old database.
    StateRelease {
        manifest: control::Manifest,
    },
    /// A worker asks whether the control plane still has what it confirmed
    /// taking from it: each piece `manifest` names, with the same contents.
    StateVerify {
        manifest: control::Manifest,
    },
    /// The control plane has a worker boot a scheduled run. Replies `Created`.
    RunStart {
        run: Box<schedule::Run>,
        schedule: Box<schedule::Schedule>,
        #[serde(default)]
        def: Option<Box<agents::AgentDef>>,
        /// For one that names no credentials: the parts of GitHub
        /// connections its sandbox gets in place of the default ones.
        #[serde(default)]
        github: github_access::Swap,
    },
    /// The control plane asks a worker how a run it holds is doing. Replies
    /// `RunReport`.
    RunCheck {
        run: Box<schedule::Run>,
    },
    /// Sandboxes of finished runs that are no longer kept.
    RunCleanup {
        workspaces: Vec<WorkspaceId>,
    },
    /// What importing the machines' old state found. Replies `Conflicts`.
    ConflictList,
    ConflictDismiss {
        id: i64,
    },
    /// Moves the fleet's control plane. On the control plane, `to` names
    /// the machine that takes it over; on any other machine (`to` empty or
    /// that machine), it takes it over itself, which only a device's
    /// signature on this request allows (the CLI's own device key). Local
    /// only.
    ControlPlaneSet {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to: Option<String>,
    },
    /// How the control plane is. Replies `ControlPlaneStatus`.
    ControlPlaneStatus,
}

/// One saved state of a project's files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointInfo {
    pub project: String,
    pub id: String,
    /// When it was taken, in Unix milliseconds.
    pub at_ms: u64,
    /// The branch the project was on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
}

/// Where an avatar came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AvatarSource {
    /// The picture the sign-in provider gave when the person signed in.
    SignIn,
    /// The person's GitHub account.
    Github,
}

/// What one machine offers its sandboxes from its own network, set by its
/// owner at run time (`dine machine set`, or Settings > Machines in the
/// app). Each machine keeps its own; nothing here is built in.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineSettings {
    /// A whole Pi `models.json`: providers beyond Pi's own, say a model
    /// server on this machine's network. Written into each new Pi sandbox.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pi_models: Option<String>,
    /// Pi's model in a new sandbox, `provider/model`. Unset, Claude.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pi_default_model: Option<String>,
    /// Host names (or addresses) on this machine's network every new
    /// sandbox may reach, on TCP 443 only.
    #[serde(default)]
    pub lan_hosts: Vec<String>,
    /// After an out-of-memory kill, dine doubles the sandbox's memory up to
    /// this much (when that applies live) before its agent goes on. Unset,
    /// it never grows on its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_grow_max_mib: Option<u32>,
    /// Minutes a working agent may go without progress (its screen changing
    /// beyond its spinner and timer, its tool using CPU or writing) before
    /// it shows as stalled. Unset, 3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stall_minutes: Option<u32>,
    /// CPUs a new sandbox here gets when `dine new` names none. Unset,
    /// half the machine's, 4 to 16.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox_cpus: Option<u32>,
    /// Memory (MiB) a new sandbox here gets when `dine new` names none.
    /// Unset, a quarter of the machine's, 4 to 16 GB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox_memory_mib: Option<u32>,
    /// The private networks this machine is on (a WireGuard network, say).
    /// dine does not run them; it only knows that services in them, such as
    /// a database, are reached from this machine and not from others.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub networks: Vec<MachineNetwork>,
}

/// A machine's setup script and the image it makes (`Request::SetupScriptSet`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetupScript {
    /// The SHA-256 of the script set, hex; `None` when there is none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// The image new sandboxes start from: this machine's own (a snapshot
    /// name), or `None` for the plain base.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    /// The base snapshot that image was built on: an older base than this
    /// build's while the image for the new one builds, or after it failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_base: Option<String>,
    /// The image the script set makes, built or not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wanted: Option<String>,
    /// That image is being built now.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub building: bool,
    /// The last build that failed, when it is of the image wanted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<SetupFailure>,
}

impl SetupScript {
    /// The image wanted is the one new sandboxes start from.
    pub fn current(&self) -> bool {
        self.wanted.is_some() && self.wanted == self.image
    }
}

/// A build of the setup script's image that failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetupFailure {
    pub image: String,
    pub at_ms: u64,
    /// Why, and the end of what the script printed (control characters
    /// removed).
    pub output: String,
}

/// How a machine is joined to one of its private networks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkKind {
    Wireguard,
}

impl NetworkKind {
    pub fn words(self) -> &'static str {
        match self {
            NetworkKind::Wireguard => "WireGuard",
        }
    }
}

/// One private network a machine is on: a name credentials refer to, how
/// it is joined, and its address ranges (CIDR).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineNetwork {
    pub name: String,
    pub kind: NetworkKind,
    pub cidrs: Vec<String>,
}

impl MachineNetwork {
    /// `name:kind:range[,range...]`, as `dine machine set --network` takes it.
    pub fn parse(spec: &str) -> Result<MachineNetwork, String> {
        let mut parts = spec.trim().splitn(3, ':');
        let (Some(name), Some(kind), Some(cidrs)) = (parts.next(), parts.next(), parts.next())
        else {
            return Err(format!(
                "{spec:?} is not a network: write name:wireguard:range[,range], for example wg-ops:wireguard:10.20.0.0/24"
            ));
        };
        let kind = match kind.trim().to_ascii_lowercase().as_str() {
            "wireguard" | "wg" => NetworkKind::Wireguard,
            other => {
                return Err(format!(
                    "{other:?} is not a network kind dine knows: use wireguard"
                ));
            }
        };
        Ok(MachineNetwork {
            name: name.trim().to_owned(),
            kind,
            cidrs: cidrs
                .split(',')
                .map(|c| c.trim().to_owned())
                .filter(|c| !c.is_empty())
                .collect(),
        })
    }
}

impl std::fmt::Display for MachineNetwork {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} ({}, {})",
            self.name,
            self.kind.words(),
            self.cidrs.join(", ")
        )
    }
}

/// A network name as kept: lowercase letters, digits and `-`, up to 32,
/// not starting with `-`. `None` when `name` cannot be one.
pub fn network_name(name: &str) -> Option<String> {
    let n = name.trim().to_ascii_lowercase();
    let ok = !n.is_empty()
        && n.len() <= 32
        && !n.starts_with('-')
        && n.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    ok.then_some(n)
}

/// A private address range (`10.20.0.0/24`, `fd00::/8`) as kept: in its
/// plain form, with no host bits set. Only private ranges: RFC 1918, the
/// shared range RFC 6598 (100.64.0.0/10, used by Tailscale and others) and
/// IPv6 unique local addresses. `None` for anything else.
pub fn private_cidr(cidr: &str) -> Option<String> {
    use std::net::IpAddr;
    let (addr, len) = cidr.trim().split_once('/')?;
    let addr: IpAddr = addr.parse().ok()?;
    let len: u8 = len.parse().ok()?;
    let (bits, max) = match addr {
        IpAddr::V4(v4) => (u32::from(v4) as u128, 32u8),
        IpAddr::V6(v6) => (u128::from(v6), 128u8),
    };
    if len > max || len == 0 {
        return None;
    }
    let host = if len == max {
        0
    } else {
        (1u128 << (max - len)) - 1
    };
    if bits & host != 0 {
        return None;
    }
    let inside =
        |base: u128, blen: u8| len >= blen && (bits >> (max - blen)) == (base >> (max - blen));
    let private = match addr {
        IpAddr::V4(_) => {
            let v4 = |a: u8, b: u8| ((a as u128) << 24) | ((b as u128) << 16);
            inside(v4(10, 0), 8)
                || inside(v4(172, 16), 12)
                || inside(v4(192, 168), 16)
                || inside(v4(100, 64), 10)
        }
        IpAddr::V6(_) => inside(0xfc00u128 << 112, 7),
    };
    private.then(|| format!("{addr}/{len}"))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Response {
    Ok,
    /// The action a sentence asks for, shaped by `INTENT_SCHEMA`, as the
    /// model proposed it: the app checks every name in it before showing it.
    Proposal {
        action: serde_json::Value,
        /// The model that proposed it, `provider/model`.
        model: String,
    },
    /// One step of a streamed `Propose`, before its `Proposal` or `Error`.
    ProposeStep {
        step: ProposeStep,
    },
    /// What happened to a `dine notify` message on each channel, one line each.
    Notified {
        lines: Vec<String>,
    },
    MachineSettings {
        settings: MachineSettings,
    },
    SetupScript {
        status: SetupScript,
    },
    Update {
        status: Box<update::UpdateStatus>,
    },
    Error {
        message: String,
    },
    MessageQueued {
        id: u64,
    },
    Messages {
        messages: Vec<AgentMessage>,
    },
    Created {
        agent: AgentId,
        /// Plain-words remarks for the person who started it, e.g. which
        /// of two accounts was picked.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        notes: Vec<String>,
    },
    Workspaces {
        workspaces: Vec<WorkspaceInfo>,
        /// This machine's memory as a whole. None from older machines.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        memory: Option<MachineMemory>,
        /// This machine's disk. None from older machines.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        disk: Option<MachineDisk>,
    },
    WebConfig {
        machines: Vec<MachineInfo>,
        /// The fleet relay (`SetRelay`), when one is set.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        relay: Option<String>,
        /// The id of the machine that holds the fleet's state.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        control_plane: Option<String>,
    },
    /// Where the web app is served on this machine's private address
    /// (`LanApp`); `None` while it is off.
    LanApp {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
    },
    Fleet {
        machines: Vec<MachineInfo>,
        clients: Vec<ClientInfo>,
        /// The fleet relay (`SetRelay`), when one is set.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        relay: Option<String>,
        /// The id of the machine that holds the fleet's state.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        control_plane: Option<String>,
    },
    /// The fleet's devices (`Request::Devices`). `last_used_shown` says
    /// whether the asker may see when devices were used: when false (a
    /// member or a viewer, whose own no device is), no device has a
    /// `last_used`.
    Devices {
        devices: Vec<DeviceInfo>,
        #[serde(default)]
        last_used_shown: bool,
    },
    /// The grant ledger and its audit log, as JSON (`dine::grants::Ledger`).
    GrantLedger {
        ledger: serde_json::Value,
    },
    /// Credentials as JSON (`CpCredentials`).
    HeldCredentials {
        credentials: control::Secret,
        /// The names the ledger gives the sandbox with approval (no value).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        ask: Vec<String>,
    },
    /// The credentials (vault names) a sandbox gets besides, and those it
    /// does not get after all (`CpGithubParts`), with a sentence each for
    /// whoever starts it.
    GithubParts {
        add: Vec<String>,
        drop: Vec<String>,
        notes: Vec<String>,
    },
    /// AWS's answer to `CpAwsSign`, as JSON (`dine::aws_proxy::Answered`).
    AwsSigned {
        answer: control::Secret,
    },
    /// A machine's state from before the control plane, as JSON.
    StateExport {
        bundle: control::Secret,
    },
    RunReport {
        #[serde(default)]
        report: Option<control::RunReport>,
    },
    Conflicts {
        conflicts: Vec<control::ImportConflict>,
    },
    ControlPlaneStatus {
        status: control::Status,
    },
    /// Unix time when a preview grant expires.
    Granted {
        expires: u64,
    },
    LanPreview {
        url: String,
    },
    Credentials {
        credentials: Vec<CredentialInfo>,
    },
    /// A machine's credential plug-ins.
    CredPlugins {
        plugins: Vec<cred_plugin::PluginInfo>,
    },
    /// A sandbox's audit log, oldest first.
    Audit {
        entries: Vec<audit::Entry>,
    },
    /// Each machine's part of the network audit log.
    NetAudit {
        parts: Vec<netaudit::Part>,
    },
    NetVerified {
        report: netaudit::Verified,
    },
    DbTested {
        report: db::DbTest,
    },
    SshUses {
        uses: Vec<ssh::SshUse>,
    },
    /// The SSH key just stored (`SshKeyAdd`), its public key to copy.
    SshKey {
        key: Box<CredentialInfo>,
    },
    Repos {
        repos: Vec<RepoInfo>,
        /// More of the list, or a fresher one, is still being fetched: ask
        /// again shortly for it.
        #[serde(default)]
        loading: bool,
    },
    GithubFeed {
        accounts: Vec<pulls::Account>,
    },
    GithubPull {
        pull: Box<pulls::Pull>,
    },
    GithubUsage {
        usage: github_usage::Usage,
    },
    Invite {
        token: String,
    },
    /// A fleet log, as JSON. `push_key` is the fleet's VAPID private key,
    /// sent only to a machine that just joined.
    FleetLog {
        fleet: String,
        #[serde(default)]
        push_key: Option<String>,
        #[serde(default)]
        profile_head: Option<profile::Head>,
        #[serde(default)]
        schedules: Option<ScheduleSync>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        updates: Option<Vec<update::UpdateRecord>>,
    },
    Profile {
        profile: Box<profile::Profile>,
        /// The largest profile file this dined takes, so the app's own check
        /// never disagrees with it. None from a dined before it said.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_file: Option<u64>,
    },
    /// The signed-in person's email (none for a device or the owner at the
    /// machine) and what they may do.
    Me {
        email: Option<String>,
        role: profile::Role,
    },
    /// The picture as a `data:` URL, where it came from, and the GitHub
    /// account for a GitHub picture of the asker; all `None` when there is
    /// no picture (the app draws the initials).
    Avatar {
        login: Option<String>,
        image: Option<String>,
        #[serde(default)]
        source: Option<AvatarSource>,
    },
    /// A piece of a profile file's contents, base64, and the whole size.
    ProfileBlob {
        data: String,
        size: u64,
    },
    /// `size` raw bytes follow on the stream (`WorkPackStream`).
    PackStream {
        size: u64,
    },
    /// `PackLink`: the address, and how long it lasts.
    PackLink {
        url: String,
        expires_secs: u64,
    },
    /// `DeviceLookup`: what asks to be approved. `folder`, `branch` and
    /// `github` are the terminal's own words; `from` is its address as the sign-in
    /// proxy saw it.
    DeviceRequest {
        user_code: String,
        folder: String,
        branch: String,
        /// The agent's first message, which it will be sent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt: Option<String>,
        /// The GitHub repository ("owner/name") the folder is a clone of:
        /// with credentials, the agent's GitHub access is for this one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        github: Option<String>,
        from: String,
        age_secs: u64,
        expires_secs: u64,
    },
    /// `PairStart`: the code the device shows, and how to ask (RFC 8628 3.2).
    PairStarted {
        device_code: String,
        user_code: String,
        expires_secs: u64,
        interval_secs: u64,
    },
    /// `PairPoll`: `admitted`, or RFC 8628's `authorization_pending`,
    /// `slow_down`, `access_denied`, `expired_token`, `invalid_grant`.
    PairStatus {
        status: String,
    },
    /// `PairLookup`.
    Pairing {
        pairing: PairingInfo,
    },
    /// `PairInviteStatus`: the device that scanned the code, while it
    /// waits; none before one has.
    PairInviteStatus {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pairing: Option<PairingInfo>,
    },
    /// `PairInvite`.
    PairInvited {
        token: String,
        expires_secs: u64,
    },
    Changes {
        projects: Vec<changes::ProjectChanges>,
    },
    Diff {
        text: String,
    },
    PushKey {
        key: String,
        subscriptions: usize,
    },
    Presets {
        presets: Vec<PresetInfo>,
    },
    ProviderModels {
        models: Vec<models::ModelEntry>,
    },
    Models {
        providers: Vec<models::ProviderInfo>,
        /// The fleet's default model for Pi, `provider/model`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        default_model: Option<String>,
    },
    ResizePlan {
        plan: ResizePlan,
    },
    /// `next` has each running schedule's next time (Unix seconds), `null`
    /// when it has none (paused, or a one-time schedule that ran).
    /// A sandbox and its children, for `dine ls` inside it.
    Delegates {
        delegates: Vec<delegate::Delegate>,
    },
    /// An agent's status and the end of its terminal, as plain text.
    Screen {
        status: AgentStatus,
        text: String,
        /// Why it is stalled (`AgentInfo::stalled_why`), while it is.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stalled: Option<String>,
    },
    /// Where `FilePlace` wrote each file in the sandbox.
    Placed {
        paths: Vec<String>,
    },
    Notify {
        settings: notify::Settings,
    },
    Voice {
        voice: voice::VoiceStatus,
    },
    VoiceVoices {
        voices: Vec<voice::VoiceInfo>,
    },
    /// Base64 of 16-bit little-endian mono PCM at `voice::SPEECH_RATE`.
    VoicePreview {
        audio: String,
    },
    VoiceCheck {
        check: voice::VoiceCheck,
    },
    AgentAnswer {
        text: Option<String>,
    },
    Inbox {
        items: Vec<notify::InboxItem>,
    },
    Artifacts {
        artifacts: Vec<artifacts::Artifact>,
    },
    /// A page of transcripts; `more`: ask again with `before` its last.
    Transcripts {
        transcripts: Vec<transcripts::Transcript>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        more: bool,
    },
    Transcript {
        transcript: transcripts::Transcript,
    },
    /// A piece of a log (`Request::TranscriptRead`): `data` in base64, and
    /// the size of all of it.
    TranscriptBytes {
        data: String,
        size: u64,
    },
    /// The logs a transcript keeps (`Request::CpTranscriptPut`).
    TranscriptLogs {
        logs: Vec<transcripts::Log>,
    },
    /// A document and its body (see `Request::ArtifactGet`).
    Artifact {
        artifact: artifacts::Artifact,
        body: String,
    },
    /// A piece of a document (`Request::ArtifactRead`): `data` in base64,
    /// the size of all of it, and which version of it the pieces are of.
    ArtifactBytes {
        data: String,
        size: u64,
        version: String,
        /// The content type of an image (a file, or an image document);
        /// none for a Markdown or HTML document itself.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        media: Option<String>,
    },
    /// An upload `SandboxRequest::ArtifactBegin` started.
    ArtifactUpload {
        upload: String,
    },
    /// Calls, newest first (`Request::CallList`, `SandboxRequest::CallList`),
    /// and, for the app, the calling settings.
    Calls {
        calls: Vec<calls::Call>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        settings: Option<calls::Settings>,
    },
    /// One call.
    Call {
        call: calls::Call,
    },
    /// Actions waiting for, or given, the owner's approval, newest first
    /// (`Request::ApprovalList`).
    Approvals {
        approvals: Vec<approvals::Approval>,
    },
    /// One action asked for with approval.
    Approval {
        approval: approvals::Approval,
    },
    /// An action an agent asked for, waiting for approval at `url`.
    ApprovalAsked {
        approval: approvals::Approval,
        url: String,
    },
    /// The orchestrator chat since a revision (`ChatGet`).
    Chat {
        items: Vec<chat::ChatItem>,
        rev: u64,
        /// None: the asker has no orchestrator yet.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        orchestrator: Option<chat::Orchestrator>,
    },
    /// The proposal the owner approved, to send (`ChatDecide`).
    ChatProposal {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proposal: Option<chat::Proposal>,
    },
    /// A proposal `dine ask` put in the chat.
    ChatAsked {
        id: u64,
    },
    /// A call `dine call` asked for, waiting for approval at `url`.
    CallAsked {
        call: calls::Call,
        url: String,
    },
    /// A document `dine artifact publish` stored, and its page in the app.
    ArtifactPublished {
        artifact: artifacts::Artifact,
        url: String,
        /// The addresses of its links the sanitiser removes (an HTML
        /// document's), each shown as plain text: said so the agent can fix them.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        removed_links: Vec<String>,
    },
    Checkpoints {
        checkpoints: Vec<CheckpointInfo>,
    },
    /// `None` when the sandbox never failed.
    FailureLog {
        log: Option<String>,
    },
    Vitals {
        workspace: WorkspaceId,
        /// How often dined reads each sandbox.
        every_ms: u32,
        /// 0 when `samples` are readings; otherwise each sample sums up
        /// `step_ms` from its `at_ms` (average and max).
        #[serde(default)]
        step_ms: u64,
        /// Oldest first.
        samples: Vec<Vitals>,
        /// When dine saw out-of-memory kills in it in that time, in Unix ms.
        ooms: Vec<u64>,
        /// Out-of-memory kills, starts, stops and resizes in that time.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        events: Vec<VitalsEvent>,
        /// The earliest reading kept of it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kept_from_ms: Option<u64>,
    },
    Schedules {
        schedules: Vec<schedule::Schedule>,
        runs: Vec<schedule::Run>,
        next: std::collections::BTreeMap<String, Option<u64>>,
    },
    Connectors {
        providers: Vec<connectors::ProviderStatus>,
        /// The services connected with an API token (`TokenConnect`).
        #[serde(default)]
        token_providers: Vec<connectors::TokenProvider>,
        /// The fleet's GitHub App, once the owner made it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        github_app: Option<connectors::GithubAppInfo>,
    },
    /// Connect AWS `id` began: `url` is the CloudFormation quick-create
    /// link to open.
    AwsConnectStart {
        id: String,
        url: String,
    },
    /// Connect AWS `id` began on a fleet that hosts no template: `template`
    /// is dine's, every parameter's default filled in for this connection,
    /// for the owner to upload on the CloudFormation console's Create stack
    /// page (`console_url`). The stack reports back as a quick-create's does.
    AwsConnectUpload {
        id: String,
        template: String,
        console_url: String,
    },
    /// How a Connect AWS is going: `waiting` (for the stack), `connected`
    /// (with the account) or `failed` (with why).
    AwsConnectState {
        state: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        credential: Option<Box<CredentialInfo>>,
    },
    /// The owner's Entra apps for Connect Azure.
    AzureApps {
        apps: Vec<cloud::AzureAppInfo>,
    },
    /// Set up Azure `id` began: enter `user_code` at `verification_uri`
    /// before `expires` (Unix seconds), consenting to `scope` only.
    AzureSetupStart {
        id: String,
        user_code: String,
        verification_uri: String,
        expires: u64,
        scope: String,
    },
    /// How Set up Azure is going: `waiting` (for the sign-in), `done` (with
    /// the app, the directory it was made in and who signed in),
    /// `cancelled` or `failed` (with why).
    AzureSetupState {
        id: String,
        state: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tenant: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        app: Option<cloud::AzureAppInfo>,
    },
    /// Connect Azure `id` began: `url` is Microsoft's sign-in to open.
    AzureConnectStart {
        id: String,
        url: String,
    },
    /// How a Connect Azure is going: `signin` (waiting for Microsoft),
    /// `choose` (signed in: pick a scope and role among those listed),
    /// `connected` (with the account), `removed` (with what stays in
    /// Azure, in `message`) or `failed` (with why).
    AzureConnectState {
        id: String,
        state: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        /// The directory signed in to, and who signed in.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tenant: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        subscriptions: Vec<cloud::AzureSubscription>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        roles: Vec<cloud::AzureRole>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        credential: Option<Box<CredentialInfo>>,
    },
    /// Connect Google Cloud `id` began: `url` is Google's consent page.
    GcpConnectStart {
        id: String,
        url: String,
    },
    /// A one-time consent was taken and the cloud is being set up in the
    /// background: ask how it goes by `id`.
    CloudConnecting {
        id: String,
    },
    /// How a cloud connection is going: `consent` (waiting for the owner
    /// to agree), `working`, `connected` (with the account) or `failed`
    /// (with why). `steps` is what was made so far, in words; `cleanup`
    /// the commands that remove it from the cloud, when dine cannot.
    CloudConnectState {
        state: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        #[serde(default)]
        steps: Vec<String>,
        #[serde(default)]
        cleanup: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        credential: Option<Box<CredentialInfo>>,
    },
    /// The form the browser posts to GitHub to make the fleet's GitHub
    /// App: `manifest` in a field of that name, to `action`.
    GithubAppForm {
        action: String,
        manifest: String,
    },
    ConnectStart {
        url: String,
    },
    Connected {
        credential: Box<CredentialInfo>,
    },
    ChromeProfiles {
        profiles: Vec<browser::ChromeProfile>,
        /// Newest first.
        #[serde(default)]
        uses: Vec<browser::ProfileUse>,
    },
    ChromeProfileSaved {
        profile: browser::ChromeProfile,
    },
    /// A profile and its archive (a tar in base64), or `None` when it was
    /// removed.
    HeldChromeProfile {
        #[serde(default)]
        held: Option<(browser::ChromeProfile, control::Secret)>,
    },
    AgentDefs {
        defs: Vec<agents::AgentDef>,
        /// Each definition's warnings, by id.
        warnings: std::collections::BTreeMap<String, Vec<agents::Warning>>,
        /// Recent starts of definitions (`Run::schedule` is
        /// `agents::run_key(id)`), newest first.
        runs: Vec<schedule::Run>,
    },
}

impl Response {
    /// A profile, with the limits this build checks it against.
    pub fn profile(profile: profile::Profile) -> Self {
        Response::Profile {
            profile: Box::new(profile),
            max_file: Some(profile::MAX_FILE as u64),
        }
    }
}

/// What machines exchange to keep schedules the same everywhere.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ScheduleSync {
    pub schedules: Vec<schedule::Schedule>,
    pub runs: Vec<schedule::Run>,
    /// Each machine's last word on its room for a new sandbox, by machine id.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub rooms: std::collections::BTreeMap<String, schedule::Room>,
    /// Custom agent definitions, deleted ones included.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<agents::AgentDef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    Workspaces {
        workspaces: Vec<WorkspaceInfo>,
        /// The build dined runs, on the first event of each watch only, so
        /// an app learns it on every connect and reconnect. None from older
        /// machines.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        build: Option<ServedBuild>,
        /// How this machine's previews open, on the first event of each
        /// watch only. None from older machines.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        previews: Option<PreviewPath>,
        /// The machine's operating system, on the first event of each watch
        /// only. None from older machines.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        os: Option<HostOs>,
    },
    /// The machine's resource use, sent only to watchers that asked.
    Usage { usage: HostUsage },
}

/// A device waiting to be let in, as the person approving sees it: the
/// name it gave itself (its own words), its key and the code it shows
/// (docs/pairing.md).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingInfo {
    pub name: String,
    pub key: String,
    pub user_code: String,
    pub age_secs: u64,
    pub expires_secs: u64,
}

/// The level of this API as an open web page speaks it. Raise it only when
/// a change means a page of an older build can no longer work with this
/// dined (it would misread a reply or event, or send what is refused): such
/// a page then says so and reloads onto the new build. Any other change is
/// offered to open pages and never forces a reload (web/src/app-version.ts).
/// The web app's own level is web/src/api-level.json: raise both together.
pub const API_LEVEL: u32 = 1;

/// A machine's operating system, as the app shows it: its logo and a line
/// such as "Ubuntu 24.04" or "macOS 15.6".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostOs {
    /// os-release's `ID` ("ubuntu", "debian", "fedora", "arch"), "linux"
    /// when it names none, or "macos".
    pub id: String,
    /// os-release's `ID_LIKE`: the distributions this one derives from.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub like: Vec<String>,
    /// Its full name: os-release's `PRETTY_NAME` (else `NAME`), or "macOS 15.6".
    pub name: String,
    /// os-release's `VERSION_ID`, or macOS's `ProductVersion`; None for a
    /// rolling release.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The CPU architecture dined runs on ("x86_64", "aarch64").
    pub arch: String,
}

impl HostOs {
    /// From the text of `/etc/os-release` (os-release(5)): `KEY=value`
    /// lines, values bare or in single or double quotes.
    pub fn from_os_release(text: &str, arch: &str) -> HostOs {
        let mut keys = std::collections::HashMap::new();
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            keys.insert(k.trim(), unquote(v.trim()));
        }
        let get = |k: &str| keys.get(k).filter(|v| !v.is_empty()).cloned();
        HostOs {
            id: get("ID")
                .unwrap_or_else(|| "linux".into())
                .to_ascii_lowercase(),
            like: get("ID_LIKE")
                .map(|v| {
                    v.split_whitespace()
                        .map(|s| s.to_ascii_lowercase())
                        .collect()
                })
                .unwrap_or_default(),
            name: get("PRETTY_NAME")
                .or_else(|| get("NAME"))
                .unwrap_or_else(|| "Linux".into()),
            version: get("VERSION_ID"),
            arch: arch.to_owned(),
        }
    }

    /// From the output of macOS's `sw_vers`: `Key:<tabs>value` lines.
    pub fn from_sw_vers(text: &str, arch: &str) -> HostOs {
        let version = text.lines().find_map(|l| {
            let (k, v) = l.split_once(':')?;
            (k.trim() == "ProductVersion" && !v.trim().is_empty()).then(|| v.trim().to_owned())
        });
        HostOs {
            id: "macos".into(),
            like: Vec::new(),
            name: version
                .as_ref()
                .map_or_else(|| "macOS".into(), |v| format!("macOS {v}")),
            version,
            arch: arch.to_owned(),
        }
    }
}

/// An os-release value without its quotes and backslash escapes.
fn unquote(v: &str) -> String {
    let q = v.chars().next();
    let inner = match q {
        Some(c @ ('"' | '\'')) if v.len() >= 2 && v.ends_with(c) => &v[1..v.len() - 1],
        _ => v,
    };
    let mut out = String::new();
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' && q == Some('"') {
            if let Some(n) = chars.next() {
                out.push(n);
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// How a machine's previews reach a browser (docs/previews.md), so the app
/// says the right thing about them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "path", rename_all = "snake_case")]
pub enum PreviewPath {
    /// At their own HTTPS address, `https://<port>-<sandbox>.<domain>/`.
    Domain { domain: String },
    /// At the machine's address on its home network or tailnet.
    Lan,
    /// Neither: links to this machine's ports cannot be made.
    Unavailable,
}

/// A dined's build, as the app sees it: `web` names the web bundle its binary
/// carries (crates/dine/src/web_bundle.rs). An open tab on another bundle
/// is offered the one its origin serves (web/src/app-version.ts).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServedBuild {
    #[serde(flatten)]
    pub build: update::Build,
    /// Empty when the binary was built without the web app.
    pub web: String,
    /// Its `API_LEVEL`; 0 from machines built before levels.
    #[serde(default)]
    pub api: u32,
}

/// What a machine and its sandboxes use right now, sampled by dined every
/// few seconds. "Committed" is what live sandboxes' units may use; dined
/// never lets it pass the limit (docs/notes/sandbox-units.md).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostUsage {
    pub memory: MemoryUsage,
    pub cpu: CpuUsage,
    pub disk: DiskUsage,
    /// The sandboxes the watcher may see, the busiest first.
    pub sandboxes: Vec<SandboxUsage>,
    /// What dined's watchdog found and did. None from older machines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watchdog: Option<WatchdogStats>,
}

/// dined's watchdog: it checks every running sandbox every few seconds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchdogStats {
    /// When its last pass ended, in Unix milliseconds.
    pub last_pass_ms: u64,
    /// Passes since dined started.
    pub passes: u64,
    /// Things it set right since dined started: a status that missed an
    /// exit, monitors that were not running, a VM found down.
    pub repairs: u64,
    /// Agents dine started again on their conversation on its own: after a
    /// crash, a stall or a vanished session.
    pub recoveries: u64,
    /// Agents it found stalled.
    pub stalls: u64,
    /// Out-of-memory kills it saw in sandboxes.
    pub oom_kills: u64,
    /// What is wrong now, one line each, as of the last pass.
    pub problems: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryUsage {
    /// In use under dine's memory cap (its cgroup's `memory.current`), or
    /// the machine's in-use memory when dine has no cap.
    pub used_mib: u32,
    /// The cgroup memory limit dine runs under, if any.
    pub cap_mib: Option<u32>,
    pub host_total_mib: u32,
    pub host_available_mib: u32,
    /// What live sandboxes' units may use: each one's size plus its VM's own.
    pub committed_mib: u32,
    /// What admission counts running sandboxes as holding (their
    /// `SandboxMemory::reserved_mib`). 0 from older machines.
    #[serde(default)]
    pub reserved_mib: u32,
    /// What running sandboxes use together now. 0 from older machines.
    #[serde(default)]
    pub sandboxes_used_mib: u32,
    /// What the host backs for sandboxes: the cap (or the machine) less a
    /// reserve for dined and the host. dined refuses a sandbox past it.
    pub limit_mib: u32,
    /// Ok from older machines.
    #[serde(default)]
    pub pressure: MemoryPressure,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CpuUsage {
    pub cores: u32,
    /// CPU time dine's cgroup used over the last sample, in thousandths of
    /// a core. `None` until two samples exist.
    pub used_milli: Option<u32>,
    /// The 1, 5 and 15 minute load averages, times 100.
    pub load_centi: [u32; 3],
    /// CPUs promised to running sandboxes.
    pub committed: u32,
    pub limit: u32,
}

/// The filesystem that holds sandbox disks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskUsage {
    pub total_mib: u64,
    pub free_mib: u64,
    /// Disk sizes of every sandbox, running or not. Disks are sparse, so
    /// this can pass what is used.
    pub committed_mib: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxUsage {
    pub workspace: WorkspaceId,
    pub state: SandboxState,
    /// Memory in use inside it; `None` when stopped or not yet measured.
    pub memory_mib: Option<u32>,
    /// Thousandths of a core.
    pub cpu_milli: Option<u32>,
    /// The most memory it has: its guest's size now (follows a live
    /// resize). None when stopped or not measured, and from older machines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_limit_mib: Option<u32>,
    /// Its configured size.
    pub size: Resources,
    /// What it holds of the machine's memory. None from older machines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reserved: Option<SandboxMemory>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused: Option<Paused>,
}

/// How a client reaches a machine: its iroh endpoint id and relay URL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineInfo {
    pub id: String,
    pub name: String,
    pub relay: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientInfo {
    pub id: String,
    pub name: String,
}

/// A device of the fleet, as `Request::Devices` answers it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInfo {
    /// Its key.
    pub id: String,
    pub name: String,
    /// A machine's LAN gateway (a sign-in gateway), not a person's device.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub gateway: bool,
    /// Its last request to a machine of the fleet; none if it never made
    /// one since dine began keeping them (or the asker may not see it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used: Option<LastUsed>,
}

/// A device's last request: when, the machine it reached (by id) and how.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastUsed {
    pub at_ms: u64,
    pub machine: String,
    pub via: Via,
}

/// How a device's request reached a machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Via {
    /// Through the fleet's relay (the web app always is: a browser has no
    /// direct path).
    Relay,
    /// Directly, from a private address (the same network, or loopback).
    Lan,
    /// Directly, from a public address.
    Direct,
    /// On the machine itself: its CLI, signed with its device key.
    Local,
}

/// One device's last request, as a worker tells the control plane
/// (`Request::DevicesUsed`). The control plane takes `last.machine` from
/// the connection, not from here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceUsed {
    pub key: String,
    #[serde(flatten)]
    pub last: LastUsed,
}

/// What `dine invite` hands a new machine: the inviting machine and a
/// one-time code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairLink {
    pub machine: MachineInfo,
    pub code: String,
}

#[derive(Debug, thiserror::Error)]
#[error("not a dine invite")]
pub struct BadPairLink;

impl PairLink {
    /// The `dine join` form of an invite.
    pub fn to_token(&self) -> String {
        let json = serde_json::to_vec(self).expect("serializes");
        format!(
            "dine-invite-{}",
            data_encoding::BASE64URL_NOPAD.encode(&json)
        )
    }

    pub fn from_token(token: &str) -> Result<PairLink, BadPairLink> {
        let b64 = token
            .trim()
            .strip_prefix("dine-invite-")
            .ok_or(BadPairLink)?;
        let json = data_encoding::BASE64URL_NOPAD
            .decode(b64.as_bytes())
            .map_err(|_| BadPairLink)?;
        serde_json::from_slice(&json).map_err(|_| BadPairLink)
    }
}

/// What a client wants from an attach stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachHello {
    /// False for clients that only watch status (dined's own monitor).
    pub interactive: bool,
    pub cols: u16,
    pub rows: u16,
    /// A watcher that also wants `Activity` frames.
    #[serde(default)]
    pub activity: bool,
    /// Wants to hear which prompts the program submitted: `Proofs` first,
    /// then, as a watcher, each `Took` (`term::TermFrame`).
    #[serde(default)]
    pub proofs: bool,
    /// A viewer attaching again: how much of the output it has. It is told
    /// where what it gets starts (`term::TermFrame::At`): there, when the
    /// session still has all that came after, else at its scrollback's start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<At>,
}

/// A place in a session's output: after its first `bytes`, counted by the
/// session server started at `run` (Unix milliseconds).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct At {
    pub run: u64,
    pub bytes: u64,
}

/// Where the output a viewer is sent from here on starts. When that is not
/// where its screen ends, it clears the screen first and sets `modes`: the
/// sequences for the terminal modes in effect there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Start {
    #[serde(flatten)]
    pub at: At,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub modes: String,
}

/// A prompt an agent's program submitted, as its session tells it: its
/// `prompt_hash`, and the ids of the attempts typed in before it (the last
/// few). A message dine typed in is taken when one names its attempt and
/// has its hash; a prompt from before the attempt never does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Took {
    pub hash: String,
    #[serde(default)]
    pub attempts: Vec<String>,
    /// Whose report it is (`Submitted::by`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
}

/// A prompt a hook says the program submitted: its `prompt_hash`, and
/// which hook says so (`"claude"`, `"codex"`, `"log:aider-chat"`): another
/// program in the sandbox (an agent run as another's tool) reports under
/// its own name, so it never stands for this agent's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Submitted {
    pub hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
}

/// What dine compares to know an agent submitted the text it typed in:
/// SHA-256 of the text without whitespace or control characters, in hex.
/// Agents hand their hooks the prompt trimmed, with their own line ends,
/// tabs turned into spaces and control characters dropped; the words stay.
pub fn prompt_hash(text: &str) -> String {
    use sha2::Digest;
    let kept: String = text
        .chars()
        .filter(|c| !c.is_whitespace() && !c.is_control())
        .collect();
    sha2::Sha256::digest(kept.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A DNS name with at least two labels, optionally `*.` in front.
pub fn valid_domain(h: &str) -> bool {
    let name = h.strip_prefix("*.").unwrap_or(h);
    let labels: Vec<&str> = name.split('.').collect();
    let label_ok = |l: &&str| {
        !l.is_empty()
            && l.len() <= 63
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    };
    name.len() <= 253 && labels.len() >= 2 && labels.iter().all(label_ok) && labels.last().is_some_and(|tld| !tld.bytes().all(|b| b.is_ascii_digit()))
        // A wildcard must keep two labels after the star, so `*.com` is out.
        && (!h.starts_with("*.") || labels.len() >= 2)
}
