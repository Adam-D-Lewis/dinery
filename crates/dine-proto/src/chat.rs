//! The orchestrator chat (docs/design/orchestrator.md): what the owner and
//! their orchestrator agent say to each other, and the proposals the
//! orchestrator makes for the owner to approve. The app shows a proposal
//! from its fields alone, and approving it is the app sending the ordinary
//! request with the owner's own rights.

use crate::{AgentId, AgentStatus, Harness, ProjectSource, SandboxState, WorkspaceId};
use serde::{Deserialize, Serialize};

/// The longest message, in bytes.
pub const MAX_TEXT: usize = 16 * 1024;
/// The longest reason given with a proposal, in bytes.
pub const MAX_WHY: usize = 2000;
/// The longest prompt a proposed agent starts with, in bytes.
pub const MAX_PROMPT: usize = 32 * 1024;
/// The longest answer a proposal types into an agent, in bytes.
pub const MAX_ANSWER: usize = 4096;
/// Proposals that may wait for the owner at once.
pub const MAX_PENDING: usize = 5;
/// A proposal nobody answered in this long can no longer be approved.
pub const PROPOSAL_TTL_MS: u64 = 24 * 60 * 60 * 1000;
/// The longest a `ChatGet` waits for something new.
pub const MAX_WAIT_MS: u32 = 25_000;

/// Who said it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Speaker {
    Owner,
    Orchestrator,
    /// dine itself: the orchestrator started, a proposal's outcome.
    Dine,
}

/// Something the orchestrator may not do itself and asks the owner for.
/// Each names exactly one request the app sends on approval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Proposal {
    /// Delete a sandbox and everything in it (`remove`).
    Remove { workspace: WorkspaceId },
    /// Give a sandbox a credential (`update_policy` with `grant`).
    Grant {
        workspace: WorkspaceId,
        credential: String,
    },
    /// Start an agent with exactly these credentials (`new`).
    New {
        projects: Vec<ProjectSource>,
        harness: Harness,
        prompt: String,
        credentials: Vec<String>,
        /// The machine's id or name; none: the control plane.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        machine: Option<String>,
        /// The model it starts on, `provider/model`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
    },
    /// Type `text` into an agent that waits for input (`send_message`).
    Answer {
        agent: AgentId,
        text: String,
        /// The end of the agent's screen when the orchestrator asked, as
        /// dine read it (whatever the orchestrator sent is replaced), so the
        /// owner sees what they are answering.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        screen: String,
    },
    /// Type `text` into an agent the orchestrator did not start whose
    /// sandbox holds credentials beyond a model sign-in (`send_message`,
    /// queued until it is idle).
    Send {
        agent: AgentId,
        text: String,
        /// What its sandbox holds, as dine read it when the orchestrator
        /// asked (whatever the orchestrator sent is replaced), so the owner
        /// sees what the text could use.
        #[serde(default)]
        credentials: Vec<String>,
    },
}

impl Proposal {
    /// The sandbox it acts on, when it names one.
    pub fn workspace(&self) -> Option<&WorkspaceId> {
        match self {
            Proposal::Remove { workspace } | Proposal::Grant { workspace, .. } => Some(workspace),
            Proposal::Answer { agent, .. } | Proposal::Send { agent, .. } => Some(&agent.workspace),
            Proposal::New { .. } => None,
        }
    }
}

/// Where a proposal is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Decision {
    Pending,
    /// The owner approved it; the app is sending its request.
    Approved {
        at_ms: u64,
    },
    Declined {
        at_ms: u64,
    },
    /// Nobody answered it within `PROPOSAL_TTL_MS`.
    Expired,
    /// What the request answered.
    Done {
        at_ms: u64,
        ok: bool,
        text: String,
    },
}

/// One message or proposal in the chat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatItem {
    pub id: u64,
    /// The chat's revision when it last changed: a `ChatGet` with `after`
    /// returns every item changed since.
    pub rev: u64,
    pub at_ms: u64,
    pub from: Speaker,
    /// The message; for a proposal, the orchestrator's reason.
    #[serde(default)]
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposal: Option<Proposal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<Decision>,
}

/// The orchestrator as the chat shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Orchestrator {
    pub agent: AgentId,
    pub harness: Harness,
    pub state: SandboxState,
    pub status: AgentStatus,
    /// The last line its terminal shows, while it works.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity: Option<String>,
    /// The credentials its sandbox holds: its model sign-in, the account the
    /// owner picked.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub credentials: Vec<String>,
}
