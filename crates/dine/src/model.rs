//! dined's own records. The wire types in dine-proto are views of these.

use dine_proto::ports::PortInfo;
use dine_proto::{
    AgentId, AgentInfo, AgentStatus, Harness, Policy, ProjectSource, SandboxState, WorkspaceId,
    WorkspaceInfo,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Workspace {
    pub id: WorkspaceId,
    pub name: String,
    /// The name its owner gave its group of agents (`RenameGroup`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    pub state: SandboxState,
    pub detail: Option<String>,
    pub projects: Vec<Project>,
    pub agents: Vec<Agent>,
    #[serde(default)]
    pub policy: Policy,
    /// Where it runs: this machine's backend, or a Fly.io Sprite.
    #[serde(default, skip_serializing_if = "dine_proto::Place::is_here")]
    pub place: dine_proto::Place,
    /// The policy changed while the sandbox was stopped; the next start
    /// rebuilds it.
    #[serde(default)]
    pub pending_policy: bool,
    /// A disk snapshot taken during a rebuild, kept until the rebuild
    /// succeeds so a crash halfway loses nothing.
    #[serde(default)]
    pub recovery: Option<String>,
    /// The sandbox's Chrome should run; restarts bring it back.
    #[serde(default)]
    pub browser: bool,
    /// The Chrome profiles its Chromes start with, one Chrome each (see
    /// `daemon::chrome::Slot`), loaded at every boot and handed back when
    /// the sandbox stops.
    #[serde(
        default,
        deserialize_with = "chrome_uses",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub chrome: Vec<ChromeUse>,
    /// A Chrome profile sign-in: its sandbox is removed when it is saved or
    /// its time runs out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signin: Option<SignIn>,
    /// The agent that started this sandbox from inside its own, if one did.
    #[serde(default)]
    pub parent: Option<dine_proto::delegate::Parent>,
    /// Who it belongs to, kept here once its first agent is removed.
    #[serde(default)]
    pub owner: Option<Owner>,
    /// Its address at the egress proxy, once it booted with its traffic
    /// logged (`crate::egress`); kept for its life, since msb fixes it at
    /// boot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub net_addr: Option<std::net::Ipv4Addr>,
    /// Above every index an agent of it ever had, so a removed agent's id
    /// is never given to a later one.
    #[serde(default)]
    pub next_agent: u32,
    /// A new sandbox whose VM has not finished its first boot from the base.
    /// A restart mid-creation boots it from the base again.
    #[serde(default)]
    pub fresh_vm: bool,
    /// Projects whose clone (or `git init`) has not completed. Whatever is in
    /// their folders is a leftover of an interrupted clone.
    #[serde(default)]
    pub unprepared: Vec<String>,
    /// Files a new sandbox gets before its agent starts, and the path of
    /// each, until written there.
    #[serde(default)]
    pub unplaced: Vec<(dine_proto::files::Attachment, String)>,
    /// Work from another computer, put in its project before its agent
    /// starts, until it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unresumed: Option<dine_proto::Resume>,
    /// When its VM last went down on its own, in Unix milliseconds, for the
    /// automatic restarts' limit. Cleared by `Recover`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub crashes: Vec<u64>,
    /// Its agents may not start other agents, here or in new sandboxes:
    /// a custom agent's sandbox unless its definition allows it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_delegate: bool,
    /// When dined found its VM running with older secret rules than dine
    /// generates now, in Unix milliseconds. It restarts at a safe moment
    /// (see `daemon::rules`); kept so a dined restart keeps the deadline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_rules_since: Option<u64>,
    /// What that restart waits for now, in words for the app; none while
    /// nothing holds it back. Found again after a dined restart.
    #[serde(skip)]
    pub new_rules_wait: Option<String>,
    /// Levels of agents its agents may start; 0 (the default) means none.
    #[serde(default)]
    pub delegate: u8,
    /// Its owner's orchestrator (docs/design/orchestrator.md): its agents
    /// reach every sandbox of its owner, and it keeps a chat.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub orchestrator: bool,
    /// A bare sandbox: none of the owner's agent profile (`dine_proto::bare`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bare: Option<dine_proto::bare::Bare>,
    /// Its agents read input dine does not trust: a workflow that reads
    /// untrusted input, or a child of an untrusted sandbox. See `untrusted`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reads_untrusted: bool,
    /// The guest kernel's last out-of-memory kill, for the agent page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oom: Option<dine_proto::OomEvent>,
    /// The last out-of-memory kill dined accounted for, so none is told
    /// twice, across dined restarts too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oom_seen: Option<crate::watchdog::OomSeen>,
    /// Finished work its agents left on no remote, as dined last saw it
    /// (`daemon::leftover`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leftover: Option<Leftover>,
    /// dine stopped it to give its memory back, keeping its disk
    /// (docs/pause.md). Set only while it is stopped; anything that needs
    /// it starts it again, and a dined restart leaves it stopped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused: Option<dine_proto::Paused>,
    /// On a worker: why it may hold credentials the control plane has not
    /// granted it yet (`crate::grants`), handed on at its next hold.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub proofs: Vec<dine_proto::control::GrantProof>,
    /// Grants dined believed wrong and told the owners about, as
    /// "credential:reason", so each is told once (docs/design/grants.md).
    /// The grants themselves are never changed for it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub grant_notices: Vec<String>,
    /// Who made each grant in `policy.credentials` and as whom, by
    /// credential name, so whose it is is never worked out again from rules
    /// that change (docs/design/grants.md). Kept with the grant; a revoke
    /// removes both.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub granted: BTreeMap<String, GrantRecord>,
    /// 16 random hex characters given when it was made: what it asked for
    /// with approval is done only for it, never for a sandbox made later
    /// under the same id (`daemon::approvals`). None: made before this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub born: Option<String>,
}

/// Who made a grant and as whom.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrantRecord {
    /// The person whose rights it was checked with; none for the
    /// machine's own (its owner at the machine, a device acting for no one
    /// person).
    pub by: Option<String>,
    /// Who asked, and how, in words.
    pub via: String,
    /// When, in Unix milliseconds.
    pub at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignIn {
    /// The profile's name: a new one, or the one in `chrome`.
    pub name: String,
    /// When it ends on its own, in Unix milliseconds: set once its sandbox
    /// is up (`chrome::expire_signin`); none while it is being made.
    pub until_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChromeUse {
    /// The profile's id on the control plane.
    pub profile: String,
    /// Its name when the sandbox was made, for messages.
    pub name: String,
    /// The person it belongs to.
    #[serde(default)]
    pub owner: Option<String>,
    /// The sites it was signed in to when chosen, to check the network.
    #[serde(skip)]
    pub sites: Vec<String>,
}

/// A sandbox's Chrome profiles as kept now, or as kept when it could have
/// only one (one, or `null`).
fn chrome_uses<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<ChromeUse>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Uses {
        Many(Vec<ChromeUse>),
        One(ChromeUse),
    }
    Ok(match Option::<Uses>::deserialize(d)? {
        Some(Uses::Many(v)) => v,
        Some(Uses::One(c)) => vec![c],
        None => vec![],
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Owner {
    /// None: started from a device, by no signed-in person.
    pub email: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Project {
    pub name: String,
    pub source: ProjectSource,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Agent {
    pub index: u32,
    pub harness: Harness,
    pub prompt: Option<String>,
    /// The name its owner gave it (`RenameAgent`), shown in place of its prompt's first line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Claude Code takes this up front, so resume is exact.
    pub session_id: String,
    /// The project directory the agent starts in.
    pub cwd: String,
    pub status: AgentStatus,
    /// When `status` began, in Unix milliseconds. Older records have none
    /// until dined loads them.
    #[serde(default)]
    pub since: Option<u64>,
    /// Stopped with `StopAgent`: its exit is no failure, and restarts leave it stopped.
    #[serde(default)]
    pub stopped: bool,
    /// The email of the signed-in person who started it, if one did.
    #[serde(default)]
    pub started_by: Option<String>,
    /// Its program was started once in the sandbox, so later starts resume
    /// its session. Until then, a start launches it with its prompt.
    #[serde(default = "yes")]
    pub launched: bool,
    /// Its prompt hook reported a prompt (`presets::Hook::OnceSeen`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub prompt_hook_seen: bool,
    /// The config its program was last started with has the proofs of
    /// `presets::PROOF_CONFIG`: one started before has none of their hooks
    /// loaded (an upgrade never starts a program again).
    #[serde(default)]
    pub proof_config: u32,
    /// When its program last crashed, in Unix milliseconds, for the
    /// automatic restarts' limit. Cleared by `Recover`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub crashes: Vec<u64>,
    /// Why it needs someone, once dine stopped restarting it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Since when it has made no progress while working, once the
    /// watchdog found it stalled, in Unix milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stalled_since: Option<u64>,
    /// Why, while stalled: "no progress for 12 minutes; tool `sleep 600` running".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stalled_why: Option<String>,
    /// Since when dined cannot see its program, in Unix milliseconds:
    /// "unknown, checking", never a crash.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unseen_since: Option<u64>,
    /// The model it starts on, from a custom agent's definition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Added to its system prompt, from a custom agent's definition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// How hard it thinks (`harness::EFFORTS`), from `dine new --effort`
    /// or a custom agent's definition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// Messages for it (`dine send`), oldest first: those not yet
    /// delivered, and the last few delivered (`daemon::messages`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inbox: Vec<dine_proto::AgentMessage>,
    /// What it left running that a pause of its sandbox ended, as "pid
    /// command line": it is told with the next message it gets.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ended_by_pause: Vec<String>,
    /// How its turns ended, for continuing one an error cut short.
    #[serde(default, skip_serializing_if = "Turns::is_empty")]
    pub turns: Turns,
}

/// What dined knows of how an agent's turns ended (`daemon::leftover`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Turns {
    /// When its last turn began: it went from idle or waiting to working,
    /// in Unix milliseconds. Working straight after a start is its program
    /// drawing itself, not a turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started: Option<u64>,
    /// When its last turn ended (working since `started`, then idle or
    /// waiting), in Unix milliseconds: the answer to every message typed in
    /// before it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<u64>,
    /// The `since` of the last idle or waiting status that was checked
    /// for an error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked: Option<u64>,
    /// When dine told it to continue after a turn that ended on an error,
    /// in this streak of such turns.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub continued: Vec<u64>,
    /// Its last turn was cut short and it waits for its owner to ask it to
    /// continue (`AgentInfo::cut_short`). Cleared once it works again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cut_short: Option<dine_proto::CutShort>,
    /// Its program was last launched with its prompt, so working straight
    /// after is that prompt's turn. Otherwise (started again on its
    /// session, or with no prompt) it is the program drawing itself, and
    /// what is typed then may be lost.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub prompted: bool,
}

impl Turns {
    pub fn is_empty(&self) -> bool {
        self == &Turns::default()
    }
}

/// Finished work on no remote in a sandbox, and whom dine told of it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Leftover {
    /// How it reads on the agents, while there is any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Each finding's key, as last seen.
    #[serde(default)]
    pub keys: Vec<String>,
    /// The findings the agent was told of, and when last.
    #[serde(default)]
    pub told: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub told_ms: Option<u64>,
    /// The findings the owner was told of.
    #[serde(default)]
    pub owner_told: Vec<String>,
}

impl Agent {
    /// Its program was just started: on its session (`resume`), or
    /// launched with its prompt, if it has one.
    pub fn note_launch(&mut self, resume: bool) {
        self.turns.prompted = !resume && self.prompt.is_some();
        self.launched = true;
    }

    /// Its program was just started again, at `at`: on its session when
    /// it was launched before. Starting until its program says otherwise.
    pub fn started_again(&mut self, at: u64) {
        self.note_launch(self.launched);
        self.status = AgentStatus::Starting;
        self.since = Some(at);
    }

    /// The model, instructions and effort it launches and resumes with.
    pub fn tune(&self) -> crate::harness::Tune<'_> {
        crate::harness::Tune {
            model: self.model.as_deref(),
            instructions: self.instructions.as_deref(),
            effort: self.effort.as_deref(),
        }
    }
}

fn yes() -> bool {
    true
}

impl Workspace {
    /// Whether credential `name` is granted to it, either way: with a
    /// placeholder or with approval (`Policy::ask`).
    pub fn holds(&self, name: &str) -> bool {
        self.policy.credentials.iter().any(|c| c == name)
            || self.policy.ask.iter().any(|c| c == name)
    }

    /// Whether its agents may start, list, read and prompt agents with
    /// `dine`: only when its owner allowed it, and never in a custom
    /// agent's sandbox whose definition forbids it.
    pub fn may_delegate(&self) -> bool {
        self.delegate > dine_proto::delegate::OFF && !self.no_delegate
    }

    /// Whether what its agents print may be a stranger's orders: a bare
    /// sandbox, or one that reads untrusted input. The orchestrator never
    /// reaches it (`delegate::orchestrator_may`).
    pub fn untrusted(&self) -> bool {
        self.reads_untrusted || self.bare.is_some()
    }

    /// Who the sandbox belongs to: whoever started its first agent.
    pub fn owner(&self) -> Option<&str> {
        match &self.owner {
            Some(o) => o.email.as_deref(),
            None => self.agents.first().and_then(|a| a.started_by.as_deref()),
        }
    }

    /// The index for the next agent.
    pub fn next_agent_index(&self) -> u32 {
        let past = self.agents.iter().map(|a| a.index + 1).max().unwrap_or(0);
        past.max(self.next_agent)
    }

    /// Takes one agent out of the record for good. Refuses the sandbox's
    /// last agent (shells are not agents): that is deleting the sandbox.
    pub fn remove_agent(&mut self, index: u32) -> anyhow::Result<Agent> {
        let Some(at) = self.agents.iter().position(|a| a.index == index) else {
            anyhow::bail!("{} has no agent {index}", self.id);
        };
        let others = self
            .agents
            .iter()
            .any(|a| a.index != index && !a.harness.is_shell());
        if !others {
            anyhow::bail!("it is the sandbox's last agent; delete the sandbox instead");
        }
        let owner = self.owner().map(str::to_owned);
        self.owner = Some(Owner { email: owner });
        self.next_agent = self.next_agent_index();
        Ok(self.agents.remove(at))
    }

    pub fn agent_id(&self, a: &Agent) -> AgentId {
        AgentId {
            workspace: self.id.clone(),
            index: a.index,
        }
    }

    /// `activity` holds each agent's last terminal line, which dined keeps
    /// only in memory.
    pub fn info(
        &self,
        (ports, port_info): GuestPorts,
        activity: &HashMap<AgentId, String>,
        pids: &HashMap<AgentId, u32>,
        branches: BTreeMap<String, String>,
    ) -> WorkspaceInfo {
        WorkspaceInfo {
            id: self.id.clone(),
            name: self.name.clone(),
            group: self.group.clone(),
            state: self.state,
            detail: self.detail.clone(),
            projects: self.projects.iter().map(|p| p.name.clone()).collect(),
            owner: self.owner().map(str::to_owned),
            agents: self
                .agents
                .iter()
                .map(|a| AgentInfo {
                    activity: activity.get(&self.agent_id(a)).cloned(),
                    since: a.since,
                    id: self.agent_id(a),
                    harness: a.harness.clone(),
                    prompt: a.prompt.as_deref().map(|p| clip(p, 500)),
                    name: a.name.clone(),
                    status: a.status,
                    stopped: a.stopped,
                    started_by: a.started_by.clone(),
                    note: a.note.clone(),
                    stalled_since: a.stalled_since,
                    stalled_why: a.stalled_since.and(a.stalled_why.clone()),
                    pid: pids.get(&self.agent_id(a)).copied(),
                    unseen_since: a.unseen_since,
                    unpushed: match a.status {
                        AgentStatus::Exited { .. } => None,
                        _ => self.leftover.as_ref().and_then(|l| l.summary.clone()),
                    },
                    unpushed_at: self.leftover.as_ref().and_then(|l| l.told_ms),
                    cut_short: match a.status {
                        AgentStatus::Idle | AgentStatus::NeedsInput => a.turns.cut_short.clone(),
                        _ => None,
                    },
                    model: a.model.clone(),
                })
                .collect(),
            ports,
            port_info,
            policy: self.policy.clone(),
            browser_port: self.browser.then_some(crate::base::CHROME_PORT),
            resize: true,
            branches,
            repos: self
                .projects
                .iter()
                .filter_map(|p| match &p.source {
                    ProjectSource::Git { url, .. } => {
                        Some((p.name.clone(), crate::projects::github_repo(url)?))
                    }
                    ProjectSource::Empty { .. } => None,
                })
                .collect(),
            parent: self.parent.clone(),
            new_rules: self.new_rules_since.is_some(),
            new_rules_wait: self.new_rules_wait.clone(),
            delegate: self.delegate,
            orchestrator: self.orchestrator,
            bare: self.bare,
            oom: self.oom.clone(),
            signin: self.signin.as_ref().map(|s| s.name.clone()),
            browser_profiles: self.chrome.iter().map(|c| c.name.clone()).collect(),
            memory: None,
            disk_used_mib: None,
            paused: self
                .paused
                .clone()
                .filter(|_| self.state == SandboxState::Stopped),
            // Filled in by dined, which knows its terminals and runs.
            pausable: false,
            vitals: None,
        }
    }
}

/// Cuts text to at most `max` bytes on a character boundary. Lists and
/// status lines carry text from agents and failed commands, and every
/// frame must stay under the protocol's size limit.
pub fn clip(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_owned();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

pub fn random_workspace_id() -> WorkspaceId {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut out = String::with_capacity(WorkspaceId::LEN);
    while out.len() < WorkspaceId::LEN {
        let mut b = [0u8; 16];
        getrandom::fill(&mut b).expect("OS random source");
        // Reject bytes past the largest multiple of 36 to avoid bias.
        out.extend(
            b.iter()
                .filter(|&&x| x < 252)
                .map(|&x| ALPHABET[(x % 36) as usize] as char),
        );
    }
    out.truncate(WorkspaceId::LEN);
    out.parse().expect("alphabet matches WorkspaceId")
}

pub fn random_uuid() -> String {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).expect("OS random source");
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

/// A sandbox's listening ports and, from a current guest, what each serves.
pub type GuestPorts = (Vec<u16>, Vec<PortInfo>);

/// The most ports listed per sandbox.
pub const MAX_PORTS: usize = 64;

/// Reads `dine-guest ports` output. The guest and the pages it probes
/// control all of it: entries are sorted, deduplicated and capped, titles
/// cleaned again, and anything unreadable lists nothing. An older guest
/// prints bare port numbers, which list without what they serve.
pub fn ports_from_guest(out: &str) -> GuestPorts {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Reported {
        Info(Vec<PortInfo>),
        Bare(Vec<u16>),
    }
    match serde_json::from_str(out.trim()) {
        Ok(Reported::Info(mut info)) => {
            info.sort_by_key(|i| i.port);
            info.dedup_by_key(|i| i.port);
            info.truncate(MAX_PORTS);
            for i in &mut info {
                i.title = i.title.as_deref().and_then(dine_proto::ports::clean_title);
            }
            (info.iter().map(|i| i.port).collect(), info)
        }
        Ok(Reported::Bare(mut ports)) => {
            ports.sort_unstable();
            ports.dedup();
            ports.truncate(MAX_PORTS);
            (ports, vec![])
        }
        Err(_) => (vec![], vec![]),
    }
}

/// The most projects whose branch is kept per sandbox.
pub const MAX_BRANCHES: usize = 64;

/// Reads `dine-guest git branches` output. The guest controls it: control
/// characters are dropped, names are cut short, and anything unreadable
/// lists nothing.
pub fn branches_from_guest(out: &str) -> BTreeMap<String, String> {
    let Ok(raw) = serde_json::from_str::<BTreeMap<String, String>>(out.trim()) else {
        return BTreeMap::new();
    };
    raw.into_iter()
        .take(MAX_BRANCHES)
        .map(|(project, branch)| {
            let branch: String = branch.chars().filter(|c| !c.is_control()).collect();
            (clip(&project, 255), clip(&branch, 255))
        })
        .collect()
}

/// Clips a guest's report on a project's changes to sizes a client can
/// use. The guest controls every field, so none is trusted as is.
pub fn sanitize_changes(
    mut c: dine_proto::changes::ProjectChanges,
    project: &str,
) -> dine_proto::changes::ProjectChanges {
    use dine_proto::changes::{MAX_COMMITS, MAX_FILES};
    c.name = project.to_owned();
    c.branch = c.branch.map(|b| clip(&b, 255));
    c.upstream = c.upstream.map(|u| clip(&u, 255));
    if c.files.len() > MAX_FILES {
        c.files.truncate(MAX_FILES);
        c.more_files = true;
    }
    for f in &mut c.files {
        f.path = clip(&f.path, 1024);
        f.from = f.from.as_deref().map(|p| clip(p, 1024));
    }
    c.commits.truncate(MAX_COMMITS);
    for k in &mut c.commits {
        k.hash = k.hash.chars().take(64).collect();
        k.subject = clip(&k.subject, 500);
        k.author = clip(&k.author, 200);
    }
    c
}
