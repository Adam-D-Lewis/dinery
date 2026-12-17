//! What keeps a Fly.io Sprite awake, and what lets it sleep
//! (docs/design/sprites.md, Awake mid-turn). An open exec keeps a Sprite
//! awake, so dined opens none into one that nothing needs: its agents'
//! status watches detach once a turn is over and stay off until someone
//! uses it again, and its pollers skip it. A watchdog stops a Sprite awake
//! past its daily hours, or kept awake by a lease dined did not take.

use super::Daemon;
use crate::model::Workspace;
use crate::sandbox::Backend;
use dine_proto::{AgentId, AgentStatus, SandboxState, WorkspaceId};
use std::sync::Arc;
use std::time::Duration;

/// How often the watchdog reads a Sprite's state (a read does not wake it).
const LOOK_EVERY: Duration = Duration::from_secs(60);

/// An agent in a turn: dined keeps watching it.
pub(super) fn in_turn(s: AgentStatus) -> bool {
    matches!(s, AgentStatus::Starting | AgentStatus::Working)
}

impl Daemon {
    /// Whether anything needs Sprite workspace `w` awake now: an agent in
    /// a turn, a terminal attached, or a message waiting to be typed.
    pub(super) fn sprite_in_use(&self, w: &Workspace) -> bool {
        w.agents
            .iter()
            .any(|a| in_turn(a.status) || !a.inbox.is_empty() || self.attached(&w.agent_id(a)))
    }

    /// For an agent on a Sprite whose status watch detached at
    /// `detached_ms`: true while nothing needs it watched again, so dined
    /// opens nothing into the Sprite. Someone using the sandbox since
    /// (`touch`, `hold`) wakes the watch. Never true for a sandbox here.
    pub(super) fn sprite_may_sleep(&self, agent: &AgentId, detached_ms: u64) -> bool {
        let Some(w) = self.get(&agent.workspace) else {
            return false;
        };
        !w.place.is_here() && !self.sprite_in_use(&w) && self.last_active(&w.id) <= detached_ms
    }

    /// Stops a Sprite awake too long today or held awake by a lease dined
    /// did not take, for as long as its sandbox runs.
    pub(super) async fn sprite_watchdog(self: Arc<Self>, id: WorkspaceId) {
        let mut awake = crate::sprites::Awake::default();
        let mut lease_unreadable = false;
        while let Ok(w) = self.running(&id) {
            tokio::time::sleep(LOOK_EVERY).await;
            let Ok(Backend::Sprite(s)) = self.backend_of(&w) else {
                return;
            };
            let name = id.sandbox_name();
            match s.api().state(&name).await {
                Ok(crate::sprites::State::Running) => {}
                Ok(_) => continue,
                Err(e) => {
                    tracing::warn!("{id}: reading its Sprite's state: {e:#}");
                    continue;
                }
            }
            let now = super::now_ms() / 1000;
            if awake.add(now, LOOK_EVERY) {
                self.stop_sprite(
                    &id,
                    "Stopped: its Fly.io Sprite was awake for more than 8 hours today",
                )
                .await;
                return;
            }
            let Some(w) = self.get(&id) else { return };
            if self.sprite_in_use(&w) {
                continue;
            }
            // dined takes no lease: one held now was taken inside the Sprite.
            match s.api().lease(&name).await {
                Ok(Some(until)) if until > super::now_ms() => {
                    self.stop_sprite(
                        &id,
                        "Stopped: something inside its Fly.io Sprite kept it awake with no turn running",
                    )
                    .await;
                    return;
                }
                Ok(_) => {}
                Err(e) if !lease_unreadable => {
                    lease_unreadable = true;
                    tracing::warn!("{id}: its Sprite's keep-awake lease cannot be read: {e:#}");
                }
                Err(_) => {}
            }
        }
    }

    async fn stop_sprite(&self, id: &WorkspaceId, why: &str) {
        tracing::warn!("{id}: {why}");
        match self.stop(id).await {
            Ok(_) => self.set_state(id, SandboxState::Stopped, Some(why.to_owned())),
            Err(e) => tracing::error!("{id}: stopping its Sprite: {e:#}"),
        }
    }
}
