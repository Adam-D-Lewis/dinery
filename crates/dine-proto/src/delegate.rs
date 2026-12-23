//! Delegation: an agent inside a sandbox starts and talks to other dine
//! agents with the `dine` command there. Requests travel up a pipe dined
//! holds open into that sandbox (`dine-guest uplink`), so dined knows which
//! sandbox asks from the pipe itself: the sandbox holds no key or token.

use crate::{AgentId, AgentInfo, AgentSpec, ProjectSource, Response, SandboxState, WorkspaceId};
use serde::{Deserialize, Serialize};

/// What `delegate` levels mean, on a sandbox: 0 (the default) means its
/// agents cannot use `dine` at all; 1, they may start children, who may
/// not start more; 2, those children may start their own.
pub const OFF: u8 = 0;

/// Sandboxes started from a top-level sandbox are depth 1, theirs depth 2.
/// A sandbox at this depth cannot start more.
pub const MAX_DEPTH: u8 = 2;
/// Children one sandbox may have running at once, across the fleet.
pub const MAX_LIVE_CHILDREN: usize = 4;
/// Agents an orchestrator may have running at once, across the fleet.
pub const MAX_ORCH_LIVE_CHILDREN: usize = 16;
/// The most terminal text `Show` returns.
pub const MAX_SHOW_BYTES: usize = 256 * 1024;
/// Where `dine` inside a sandbox finds the uplink.
pub const GUEST_SOCKET: &str = "/run/dine/dined.sock";

/// All a sandbox may ask. Anything else (removing, credentials, the fleet,
/// policy, other people's agents) cannot even be expressed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum SandboxRequest {
    /// A new sandbox with one agent, on `machine` (an id or name) or, when
    /// `None`, the fleet machine with the most free memory. It gets the
    /// machine's default credentials, like any `dine new`. Replies `Created`.
    New {
        projects: Vec<ProjectSource>,
        agent: AgentSpec,
        #[serde(default)]
        machine: Option<String>,
        /// The asking agent's session (`$DINE_SESSION`), to show which agent
        /// started the child.
        #[serde(default)]
        from: Option<String>,
        /// The model it starts on, `provider/model` (docs/design/models.md).
        /// Only a model whose credential is among the defaults: anything
        /// more takes the owner's yes (`Ask`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
    },
    /// The fleet's model catalogue, with the owner's credentials that fit
    /// each provider. Replies `Models`.
    Models,
    /// Moves an agent of the asking sandbox, or one it started, to another
    /// model on its own conversation. Never grants a credential. Replies `Ok`.
    SetModel { agent: AgentId, model: String },
    /// The asking sandbox and its children on every machine. Replies `Delegates`.
    List,
    /// Another agent in the asking sandbox or one of its children. Replies `Created`.
    AddAgent {
        workspace: WorkspaceId,
        agent: AgentSpec,
    },
    /// An agent's status and the last `lines` lines of its terminal. Replies `Screen`.
    Show { agent: AgentId, lines: u32 },
    /// Types `text` into an agent's terminal as a paste, then Enter. Replies `Ok`.
    Send { agent: AgentId, text: String },
    /// Tells the sandbox's owner something (`dine notify`): in the bell,
    /// and by email and push as their settings for "Messages from your
    /// agents" allow. `email` or `push` alone narrows it to that channel
    /// and the bell. There is no recipient to name: it is always the
    /// owner. Replies `Notified` once each channel was tried, or after a
    /// few seconds.
    Notify {
        #[serde(default)]
        title: Option<String>,
        text: String,
        #[serde(default)]
        email: bool,
        #[serde(default)]
        push: bool,
        /// The asking agent's session (`$DINE_SESSION`), for the link back.
        #[serde(default)]
        from: Option<String>,
    },
    /// Keeps a document for the sandbox's owner (`dine artifact
    /// publish`): Markdown or HTML by `file`'s extension, stored on this
    /// machine and kept after the sandbox is deleted. Replies
    /// `ArtifactPublished`.
    ArtifactPublish {
        /// Sent by older `dine`; newer ones send `ArtifactBegin`.
        /// The file's name, for its format and a title when none is given.
        file: String,
        content: String,
        #[serde(default)]
        title: Option<String>,
        /// The publishing agent's session (`$DINE_SESSION`).
        #[serde(default)]
        from: Option<String>,
    },
    /// Starts publishing a document of `size` bytes, sent next in
    /// `ArtifactPiece`s and kept by `ArtifactFinish`. Replies
    /// `ArtifactUpload`.
    ArtifactBegin {
        /// The file's name, for its format and a title when none is given.
        file: String,
        size: u64,
        #[serde(default)]
        title: Option<String>,
        /// The publishing agent's session (`$DINE_SESSION`).
        #[serde(default)]
        from: Option<String>,
        /// The images the document refers to, sent after it in this order.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files: Vec<crate::artifacts::FileDecl>,
    },
    /// The next piece, at most `artifacts::CHUNK` bytes from `offset`, of
    /// part `part` of upload `upload`: 0 the document, then each file in
    /// the order `ArtifactBegin` named them. `data` is base64. Replies `Ok`.
    ArtifactPiece {
        upload: String,
        #[serde(default, skip_serializing_if = "is_zero")]
        part: u32,
        offset: u64,
        data: String,
    },
    /// Keeps upload `upload` once all of it arrived. Replies
    /// `ArtifactPublished`.
    ArtifactFinish { upload: String },
    /// This sandbox's documents, newest first. Replies `Artifacts`.
    ArtifactList,
    /// Asks the sandbox's owner to approve a phone call (`dine call`).
    /// Nothing dials until they approve it in the app. Replies `CallAsked`.
    Call {
        ask: crate::calls::Ask,
        /// The asking agent's session (`$DINE_SESSION`).
        #[serde(default)]
        from: Option<String>,
    },
    /// One of this sandbox's calls, as it stands. Replies `Call`.
    CallGet { id: String },
    /// This sandbox's calls, newest first. Replies `Calls`.
    CallList,
    /// Asks the sandbox's owner to approve sending `mail` with a credential
    /// granted to the sandbox with approval: `credential`, or the only one
    /// that can send email (`dine mail send`). Nothing is sent until they
    /// approve it. Replies `ApprovalAsked`.
    MailSend {
        mail: crate::approvals::Mail,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        credential: Option<String>,
        /// The asking agent's session (`$DINE_SESSION`).
        #[serde(default)]
        from: Option<String>,
    },
    /// Asks the sandbox's owner to approve `action` (a Slack message, a
    /// text) with a credential granted to the sandbox with approval:
    /// `credential`, or the only one able to (`dine slack post`, `dine
    /// sms`). Nothing is done until they approve it. Replies `ApprovalAsked`.
    ApprovalAsk {
        action: crate::approvals::Action,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        credential: Option<String>,
        #[serde(default)]
        from: Option<String>,
    },
    /// One of this sandbox's actions asked for with approval. Replies `Approval`.
    ApprovalGet { id: String },
    /// The orchestrator says something in its chat (`dine say`). Replies `Ok`.
    Say { text: String },
    /// The orchestrator asks the owner to approve something it may not do
    /// itself (`dine ask`). Replies `ChatAsked`.
    Ask {
        proposal: crate::chat::Proposal,
        #[serde(default)]
        why: String,
    },
    /// The orchestrator pauses one of its owner's sandboxes. Replies `Ok`.
    Pause { workspace: WorkspaceId },
    /// The orchestrator stops one of its owner's sandboxes. Replies `Ok`.
    Stop { workspace: WorkspaceId },
    /// The orchestrator starts one of its owner's sandboxes. Replies `Ok`.
    Start { workspace: WorkspaceId },
    /// The orchestrator stops one agent. Replies `Ok`.
    StopAgent { agent: AgentId },
    /// The orchestrator presses Esc in an agent's terminal. Replies `Ok`.
    Interrupt { agent: AgentId },
}

/// Which sandbox a request comes from, as its own machine vouches for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Caller {
    /// The endpoint id of the machine the sandbox runs on.
    pub machine: String,
    pub workspace: WorkspaceId,
    /// 0 for a sandbox a person started.
    pub depth: u8,
    /// The signed-in person whose sandbox it is, if one started it.
    #[serde(default)]
    pub owner: Option<String>,
    /// How many levels of agents the owner allowed this sandbox to start
    /// (`WorkspaceInfo::delegate`). Missing means 0: nothing.
    #[serde(default)]
    pub delegate: u8,
    /// Its owner's orchestrator: it reaches every sandbox of its owner, not
    /// only its children, and may pause, stop and start them
    /// (docs/design/orchestrator.md). Missing means false, so a machine
    /// that does not know it gives it no more than any sandbox.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub orchestrator: bool,
    /// The most its children may hold: what it holds itself. Missing (a
    /// machine too old to send it) means nothing at all.
    #[serde(default)]
    pub limits: Limits,
}

/// What a sandbox holds, so that nothing it starts holds more
/// (`dine::delegate::child_policy`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    /// Its credentials, by name.
    pub credentials: Vec<String>,
    /// The hosts it reaches.
    pub network: crate::Network,
    /// Its size; 0 means not said.
    #[serde(default)]
    pub cpus: u32,
    #[serde(default)]
    pub memory_mib: u32,
    /// It reads input dine does not trust (a bare sandbox, a workflow that
    /// reads untrusted input, or a child of one), so its children do too.
    #[serde(default)]
    pub untrusted: bool,
}

impl Default for Limits {
    /// Nothing: no credential, no host, untrusted.
    fn default() -> Limits {
        Limits {
            credentials: Vec::new(),
            network: crate::Network::none(),
            cpus: 0,
            memory_mib: 0,
            untrusted: true,
        }
    }
}

/// Who started a sandbox that an agent started.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Parent {
    /// The endpoint id of the parent's machine.
    pub machine: String,
    pub agent: AgentId,
    /// This sandbox's depth: the parent's plus one.
    pub depth: u8,
}

/// One sandbox in a `List` reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Delegate {
    pub machine: String,
    pub machine_name: String,
    pub id: WorkspaceId,
    pub name: String,
    pub state: SandboxState,
    pub detail: Option<String>,
    pub projects: Vec<String>,
    pub agents: Vec<AgentInfo>,
    /// None for the asking sandbox itself.
    pub parent: Option<Parent>,
    /// For an orchestrator: why and since when dine paused it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused: Option<crate::Paused>,
    /// For an orchestrator: its latest CPU and memory reading.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vitals: Option<crate::Vitals>,
    /// For an orchestrator: what its idle agents left running, as "agent
    /// has work running: pid command line".
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left: Vec<String>,
    /// For an orchestrator: the credentials it holds, by name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub credentials: Vec<String>,
}

/// One request up the pipe, numbered so replies can come back in any order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Up {
    pub id: u32,
    pub request: SandboxRequest,
}

/// The reply to the `Up` with the same id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Down {
    pub id: u32,
    pub response: Response,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}
