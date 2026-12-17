//! Whether a running agent's session may be ended now. Ending it (to move
//! it onto a new dine-guest, to pause or restart its sandbox, to restart a
//! stalled agent) ends everything it started too: a build, a test run, a
//! watcher its agent left running in the background after its turn ended.
//! So an agent counts as idle only when its turn ended, no terminal is
//! attached to it, and its session runs nothing but its program and its
//! MCP servers (`dine-guest health`'s `busy`).

use super::Daemon;
use crate::model::Workspace;
use dine_proto::health::GuestHealth;
use dine_proto::{AgentId, AgentStatus, WorkspaceId};

/// Why an agent's session must not be ended now.
pub(super) enum Running {
    /// A terminal is attached, or what the session runs cannot be seen.
    Other(String),
    /// Processes its agent left running after its turn ended, as "pid
    /// command line", first the agent's.
    Left(Vec<String>),
}

impl std::fmt::Display for Running {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Running::Other(why) => f.write_str(why),
            Running::Left(work) => write!(
                f,
                "{}{}",
                work.first().map(String::as_str).unwrap_or_default(),
                match work.len() {
                    0 | 1 => String::new(),
                    n => format!(" and {} more", n - 1),
                }
            ),
        }
    }
}

impl Daemon {
    /// Why the session of `only` (or of every running agent of `w`, when
    /// none is named) must not be ended now, or `None` when it may.
    pub(super) async fn work_running(
        &self,
        w: &Workspace,
        only: Option<&AgentId>,
    ) -> Option<String> {
        self.work_state(w, only).await.map(|r| r.to_string())
    }

    /// `work_running`, with left-over processes told apart.
    pub(super) async fn work_state(
        &self,
        w: &Workspace,
        only: Option<&AgentId>,
    ) -> Option<Running> {
        let agents: Vec<AgentId> = w
            .agents
            .iter()
            .filter(|a| !a.stopped && !matches!(a.status, AgentStatus::Exited { .. }))
            .map(|a| w.agent_id(a))
            .filter(|a| only.is_none_or(|o| o == a))
            .collect();
        if agents.is_empty() {
            return None;
        }
        if let Some(a) = agents.iter().find(|a| self.attached(a)) {
            return Some(Running::Other(format!("a terminal is attached to {a}")));
        }
        let sessions: Vec<String> = agents.iter().map(AgentId::to_string).collect();
        let h = match self.health_of(w, &sessions).await {
            Ok(h) => h,
            Err(e) => {
                return Some(Running::Other(format!(
                    "what runs in {} cannot be seen: {e:#}",
                    w.id
                )));
            }
        };
        match left_in(&h, &sessions) {
            Err(why) => Some(Running::Other(why)),
            Ok(left) => (!left.is_empty()).then_some(Running::Left(left)),
        }
    }

    /// Keeps what sandbox `id`'s agents left running, as just seen, for the
    /// pause rules (`pause::Facts::left`).
    pub(super) fn note_left(&self, id: &WorkspaceId, left: Result<Vec<String>, String>) {
        let mut m = self.presence.lock().unwrap();
        m.entry(id.clone()).or_default().left = Some(left);
    }

    /// `work_state` of every agent of `w`, kept for the pause rules.
    pub(super) async fn look_at_left(&self, w: &Workspace) {
        let left = match self.work_state(w, None).await {
            None => Ok(Vec::new()),
            Some(Running::Left(work)) => Ok(work),
            Some(Running::Other(why)) => Err(why),
        };
        self.note_left(&w.id, left);
    }
}

/// What the agent sessions `sessions` run besides their programs, by the
/// guest's health `h`, as "agent has work running: pid command line"; why
/// not, when one cannot be seen.
pub(super) fn left_in(h: &GuestHealth, sessions: &[String]) -> Result<Vec<String>, String> {
    let mut left = Vec::new();
    for a in sessions {
        match h.sessions.get(a).and_then(|s| s.busy.as_ref()) {
            None => {
                return Err(format!(
                    "what {a} runs cannot be seen (an older dine-guest)"
                ));
            }
            Some(work) => left.extend(work.iter().map(|p| format!("{a} has work running: {p}"))),
        }
    }
    Ok(left)
}
