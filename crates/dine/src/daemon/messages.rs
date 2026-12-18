//! Messages for agents (`dine send`, the app, and dine's own notes): kept
//! in the agent's record until it is ready, then typed into its terminal
//! once, and marked read when its turn starts. Typing straight into a
//! terminal loses what arrives while the agent works or dined restarts;
//! this does not.

use super::Daemon;
use crate::messages::{in_turn, mark_read, next, push, ready_for};
use dine_proto::{AgentId, AgentMessage, AgentStatus, SandboxState};
use std::sync::Arc;
use std::time::Duration;

/// How often waiting messages are looked at.
const EVERY: Duration = Duration::from_secs(1);
/// The longest one delivery may take.
const DELIVER_MAX: Duration = Duration::from_secs(30);

#[derive(Default)]
pub(super) struct Deliveries {
    /// Agents a message is being typed into now.
    busy: std::collections::HashSet<AgentId>,
}

impl Daemon {
    /// Queues `text` for `agent`, not before `not_before_ms`.
    pub(super) fn queue_message(
        &self,
        agent: &AgentId,
        text: &str,
        from: &str,
        not_before_ms: Option<u64>,
    ) -> anyhow::Result<u64> {
        self.queue(agent, text, from, not_before_ms, false)
    }

    /// `queue_message`; with `now`, typed in at once even while it works.
    pub(super) fn queue(
        &self,
        agent: &AgentId,
        text: &str,
        from: &str,
        not_before_ms: Option<u64>,
        now_too: bool,
    ) -> anyhow::Result<u64> {
        self.queue_with(agent, text, from, not_before_ms, now_too, false)
    }

    fn queue_with(
        &self,
        agent: &AgentId,
        text: &str,
        from: &str,
        not_before_ms: Option<u64>,
        now_too: bool,
        idle_only: bool,
    ) -> anyhow::Result<u64> {
        let w = self.require(&agent.workspace)?;
        let a = w
            .agents
            .iter()
            .find(|a| a.index == agent.index)
            .ok_or_else(|| anyhow::anyhow!("no agent {agent}"))?;
        if a.stopped {
            anyhow::bail!("{agent} was stopped; start it again first");
        }
        let now = super::now_ms();
        let mut queued = Err("no agent".to_string());
        self.update(&agent.workspace, |w| {
            if let Some(a) = w.agents.iter_mut().find(|a| a.index == agent.index) {
                queued = push(&mut a.inbox, text, from, now, not_before_ms, now_too);
                // Marked under the same lock, before any delivery sees it.
                if let (Ok(id), true) = (&queued, idle_only)
                    && let Some(m) = a.inbox.iter_mut().find(|m| m.id == *id)
                {
                    m.idle_only = true;
                }
            }
        });
        let id = queued.map_err(anyhow::Error::msg)?;
        tracing::info!("{agent}: message {id} from {from} queued");
        Ok(id)
    }

    /// `queue_message`; with `idle_only`, typed in only while the agent is
    /// idle, never while it waits for input (an orchestrator's message).
    pub(super) fn queue_from(
        &self,
        agent: &AgentId,
        text: &str,
        from: &str,
        idle_only: bool,
    ) -> anyhow::Result<u64> {
        self.queue_with(agent, text, from, None, false, idle_only)
    }

    pub(super) fn agent_messages(&self, agent: &AgentId) -> anyhow::Result<Vec<AgentMessage>> {
        let w = self.require(&agent.workspace)?;
        w.agents
            .iter()
            .find(|a| a.index == agent.index)
            .map(|a| a.inbox.clone())
            .ok_or_else(|| anyhow::anyhow!("no agent {agent}"))
    }

    pub(super) async fn messages_loop(self: Arc<Self>) {
        let every = std::env::var("DINE_MESSAGES_MS")
            .ok()
            .and_then(|v| v.parse().ok())
            .map_or(EVERY, Duration::from_millis);
        loop {
            tokio::time::sleep(every).await;
            if !self.draining() {
                self.deliver_messages();
            }
        }
    }

    /// Marks what was read, and starts typing each ready agent's next
    /// message.
    fn deliver_messages(self: &Arc<Self>) {
        let now = super::now_ms();
        let waiting: Vec<crate::model::Workspace> = self
            .workspaces
            .lock()
            .unwrap()
            .values()
            .filter(|w| w.agents.iter().any(|a| !a.inbox.is_empty()))
            .cloned()
            .collect();
        for w in waiting {
            for a in w.agents.iter().filter(|a| !a.inbox.is_empty()) {
                let agent = w.agent_id(a);
                let mut inbox = a.inbox.clone();
                if mark_read(&mut inbox, &a.turns) {
                    self.update(&w.id, |w| {
                        if let Some(b) = w.agents.iter_mut().find(|b| b.index == agent.index) {
                            mark_read(&mut b.inbox, &b.turns);
                        }
                    });
                    tracing::info!("{agent}: took its message");
                }
                let can = w.state == SandboxState::Running
                    && !self.pausing(&w.id)
                    // Secret rules wait for a quiet moment to restart it.
                    && w.new_rules_since.is_none()
                    && !a.stopped
                    && !matches!(a.status, AgentStatus::Exited { .. })
                    // Its program is being started again on a new dine-guest.
                    && !self.handing_over.lock().unwrap().contains(&agent)
                    // A stalled agent is not stopped by dine: what its
                    // owner sends with `now` reaches it.
                    && a.unseen_since.is_none();
                let ready = ready_for(&inbox, a.status, a.since, now);
                let in_turn = in_turn(a.status, a.since, &a.turns);
                let Some(id) = next(&inbox, now, ready, in_turn).filter(|_| can) else {
                    continue;
                };
                if !self.deliveries.lock().unwrap().busy.insert(agent.clone()) {
                    continue;
                }
                let text = inbox
                    .iter()
                    .find(|m| m.id == id)
                    .map(|m| m.text.clone())
                    .unwrap_or_default();
                // What a pause ended of its work, told with this message.
                let told = a.ended_by_pause.clone();
                let text = crate::pause::told_of_ended(&told, &text);
                let (d, w) = (self.clone(), w.clone());
                tokio::spawn(async move {
                    // A status after typing began is the agent taking it.
                    let at = super::now_ms();
                    let typed =
                        tokio::time::timeout(DELIVER_MAX, d.type_prompt(&w, &agent, &text)).await;
                    match typed {
                        Ok(Ok(())) => {
                            d.update(&agent.workspace, |w| {
                                let Some(b) = w.agents.iter_mut().find(|b| b.index == agent.index)
                                else {
                                    return;
                                };
                                // A turn that ended while it was typed in answered it.
                                let answered = b.turns.ended.is_some_and(|e| e > at);
                                if let Some(m) = b.inbox.iter_mut().find(|m| m.id == id) {
                                    m.delivered_ms = Some(at);
                                    m.answer_due = !answered;
                                }
                                b.ended_by_pause.retain(|e| !told.contains(e));
                            });
                            tracing::info!("{agent}: message {id} delivered");
                        }
                        Ok(Err(e)) => tracing::warn!("{agent}: delivering message {id}: {e:#}"),
                        Err(_) => tracing::warn!(
                            "{agent}: delivering message {id} took over {DELIVER_MAX:?}"
                        ),
                    }
                    d.deliveries.lock().unwrap().busy.remove(&agent);
                });
            }
        }
    }
}
