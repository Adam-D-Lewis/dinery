//! msb fixes a sandbox's secret rules (where each value goes, in which
//! headers, where its placeholder may go) when it is made and keeps them, so
//! a change to the rules dine generates never reached a sandbox made before
//! it. dined compares what msb holds with what `policy::secret_rules`
//! generates now and changes what differs:
//!
//! - before every boot of a stopped VM, with `msb modify` (saved for the
//!   start that follows);
//! - for a VM that runs when dined starts, by restarting it at a safe
//!   moment, through the same path as a crash restart: its work is
//!   checkpointed and each agent resumes its own conversation. A safe moment
//!   is one where no agent is in a turn: each is idle, waiting for input
//!   (an agent the old rules blocked waits there), or exited. Until
//!   `DEADLINE` it must also have lasted `QUIET`; after it, any will do.
//!   A working agent is never interrupted.

use super::Daemon;
use super::lifecycle::Resume;
use crate::model::Workspace;
use crate::policy::secret_rules;
use crate::sandbox::{Backend, Modify};
use dine_proto::{AgentStatus, SandboxState, WorkspaceId};
use std::sync::Arc;
use std::time::Duration;

/// How long every agent must have been out of a turn before its sandbox
/// restarts, so a person answering a question is not cut off.
const QUIET: Duration = Duration::from_secs(60);
/// After this long waiting, a pending change takes the first safe moment.
const DEADLINE: Duration = Duration::from_secs(10 * 60);

/// `default`, or the milliseconds in `var` (for tests).
fn wait(var: &str, default: Duration) -> Duration {
    std::env::var(var)
        .ok()
        .and_then(|v| v.parse().ok())
        .map_or(default, Duration::from_millis)
}

/// No agent in `w` is in a turn, and when `quiet` is given, none has
/// changed state for that long.
fn safe(w: &Workspace, now_ms: u64, quiet: Option<Duration>) -> bool {
    let quiet = quiet.map_or(0, |q| q.as_millis() as u64);
    w.agents.iter().all(|a| match a.status {
        AgentStatus::Exited { .. } => true,
        AgentStatus::Idle | AgentStatus::NeedsInput => {
            a.since.is_some_and(|t| now_ms.saturating_sub(t) >= quiet)
        }
        AgentStatus::Starting | AgentStatus::Working => false,
    })
}

/// Why `w` is not ready for its restart, in words: it does not run, or
/// an agent is mid-turn or changed state less than `quiet` ago.
fn not_ready(w: &Workspace, now_ms: u64, quiet: Duration) -> String {
    if w.state != SandboxState::Running {
        return "it is not running".into();
    }
    let quiet_ms = quiet.as_millis() as u64;
    for a in &w.agents {
        let id = w.agent_id(a);
        match a.status {
            AgentStatus::Starting | AgentStatus::Working => return format!("{id} is mid-turn"),
            AgentStatus::Idle | AgentStatus::NeedsInput
                if a.since.is_none_or(|t| now_ms.saturating_sub(t) < quiet_ms) =>
            {
                return format!(
                    "{id} changed state less than {} s ago",
                    quiet.as_secs().max(1)
                );
            }
            _ => {}
        }
    }
    "an agent changed state".into()
}

impl Daemon {
    /// Flags for `msb modify` that make the rules msb saved for `w` the
    /// ones dine generates now; `None` when they are already.
    pub(super) async fn rules_to_save(
        &self,
        msb: &Backend,
        w: &Workspace,
    ) -> anyhow::Result<Option<Vec<String>>> {
        let Some(held) = msb.secret_rules(&w.id.sandbox_name()).await? else {
            return Ok(None);
        };
        let vault = self.hold_credentials(w).await?;
        let w = &self.require(&w.id)?;
        let want = secret_rules(&w.policy, &vault)?;
        let args = want.sync_args(&held.saved);
        if args.is_some() {
            tracing::info!(
                "{}: new secret rules {} (it had {})",
                w.id,
                want.fingerprint(),
                held.saved.fingerprint()
            );
        }
        Ok(args)
    }

    /// At dined's start: brings stopped sandbox `id`'s saved rules up to
    /// those dine generates now, through the same sync a start makes
    /// (`rules_to_save`), without starting it. A rule dined no longer makes
    /// (its credential gone, renamed, or connected under another variable)
    /// is dropped, one renamed is re-made under its new name, so nothing
    /// msb would refuse at the next boot is left in its config.
    pub(super) async fn repair_rules(self: Arc<Self>, id: WorkspaceId) {
        let lock = self.lock_for(&id);
        let _held = lock.lock().await;
        let Some(w) = self.get(&id) else { return };
        if !matches!(w.state, SandboxState::Stopped | SandboxState::Failed) {
            return;
        }
        // Its next start makes the VM afresh (an unfinished creation, a
        // rebuild for a new policy or one cut short), with today's rules.
        if w.fresh_vm || w.pending_policy || w.recovery.is_some() {
            return;
        }
        let repaired = async {
            // Fetched first: a worker holds no credentials until asked.
            self.hold_credentials(&w).await?;
            let msb = self.msb_for(&w)?;
            if msb.state(&id.sandbox_name()).await? == crate::sandbox::VmState::Missing {
                return anyhow::Ok(false);
            }
            let Some(args) = self.rules_to_save(&msb, &w).await? else {
                return Ok(false);
            };
            msb.modify(
                &id.sandbox_name(),
                &Modify {
                    secrets: &args,
                    ..Modify::default()
                },
            )
            .await?;
            Ok(true)
        }
        .await;
        match repaired {
            Ok(true) => tracing::info!("{id}: its saved secret rules were brought up to date"),
            Ok(false) => {}
            Err(e) => tracing::warn!(
                "{id}: its saved secret rules could not be checked now ({e:#}); its next start checks them again"
            ),
        }
    }

    /// Boots stopped VM `w` with the rules dine generates now.
    pub(super) async fn start_vm(&self, msb: &Backend, w: &Workspace) -> anyhow::Result<()> {
        let name = w.id.sandbox_name();
        if let Some(args) = self.rules_to_save(msb, w).await? {
            let m = Modify {
                secrets: &args,
                ..Modify::default()
            };
            msb.modify(&name, &m).await?;
        }
        msb.start(&name, w.policy.memory_mib).await?;
        self.rules_current(&w.id);
        Ok(())
    }

    /// The VM booted with the current rules.
    pub(super) fn rules_current(&self, id: &WorkspaceId) {
        if self
            .get(id)
            .is_some_and(|w| w.new_rules_since.is_some() || w.new_rules_wait.is_some())
        {
            self.update(id, |w| {
                w.new_rules_since = None;
                w.new_rules_wait = None;
            });
            self.changed();
        }
    }

    /// Records, for the app and the journal, what sandbox `id`'s restart
    /// for new rules waits for now (`None`: nothing).
    fn waits_for(&self, id: &WorkspaceId, why: Option<&str>) {
        if self
            .get(id)
            .is_none_or(|w| w.new_rules_wait.as_deref() == why)
        {
            return;
        }
        if let Some(why) = why {
            tracing::info!("{id}: its restart for new rules waits: {why}");
        }
        self.update(id, |w| w.new_rules_wait = why.map(str::to_owned));
        self.changed();
    }

    /// For a VM that runs: when it booted with other rules than dine
    /// generates now, marks it and restarts it once its agents are idle.
    pub(super) async fn check_rules(self: &Arc<Self>, id: &WorkspaceId) {
        let stale = async {
            let w = self.require(id)?;
            let backend = self.backend_of(&w)?;
            let Some(held) = backend.secret_rules(&id.sandbox_name()).await? else {
                return Ok(false);
            };
            let vault = self.hold_credentials(&w).await?;
            let w = self.require(id)?;
            let want = secret_rules(&w.policy, &vault)?;
            let Some(active) = held.active else {
                return Ok(false);
            };
            if want.holds(&active) {
                return Ok(false);
            }
            tracing::info!(
                "{id}: runs with secret rules {}, not {}; restarting it when no agent is mid-turn",
                active.fingerprint(),
                want.fingerprint()
            );
            anyhow::Ok(true)
        }
        .await;
        match stale {
            Ok(true) => {
                let now = super::now_ms();
                self.update(id, |w| {
                    w.new_rules_since.get_or_insert(now);
                });
                self.changed();
                tokio::spawn(self.clone().restart_when_idle(id.clone()));
            }
            Ok(false) => self.rules_current(id),
            Err(e) => tracing::warn!("{id}: checking its secret rules: {e:#}"),
        }
    }

    /// Waits for a safe moment, then saves the sandbox's work, stops its VM
    /// and starts it again as after a crash, which applies the new rules
    /// before it boots. Ends when another boot applied them, or the sandbox
    /// was stopped or removed (its next start applies them).
    async fn restart_when_idle(self: Arc<Self>, id: WorkspaceId) {
        let quiet = wait("DINE_RULES_QUIET_MS", QUIET);
        let deadline = wait("DINE_RULES_DEADLINE_MS", DEADLINE).as_millis() as u64;
        let every = (quiet.min(Duration::from_millis(deadline)) / 4)
            .clamp(Duration::from_millis(50), Duration::from_secs(5));
        loop {
            tokio::time::sleep(every).await;
            let ready = |w: &Workspace| {
                let now = super::now_ms();
                let overdue = w
                    .new_rules_since
                    .is_some_and(|t| now.saturating_sub(t) >= deadline);
                w.state == SandboxState::Running && safe(w, now, (!overdue).then_some(quiet))
            };
            let Some(w) = self.get(&id) else { return };
            if w.new_rules_since.is_none()
                || self.draining()
                || matches!(w.state, SandboxState::Stopped | SandboxState::Failed)
            {
                return;
            }
            // An agent out of a turn may have left work running.
            let why = match ready(&w) {
                false => Some(not_ready(&w, super::now_ms(), quiet)),
                true => self.work_running(&w, None).await,
            };
            self.waits_for(&id, why.as_deref());
            if why.is_some() {
                continue;
            }
            if let Err(e) = self.checkpoint_now(&id).await {
                tracing::warn!("checkpoint of {id} before its restart: {e:#}");
            }
            let lock = self.lock_for(&id);
            let held = lock.lock().await;
            // Checked again under the lock: an agent may have started a turn.
            let Some(w) = self
                .get(&id)
                .filter(|w| w.new_rules_since.is_some() && ready(w))
            else {
                continue;
            };
            if self.work_running(&w, None).await.is_some() {
                continue;
            }
            self.stop_monitors(&id);
            self.set_state(
                &id,
                SandboxState::Restarting,
                Some("restarting to pick up new rules".into()),
            );
            let stopped = async { self.msb_for(&w)?.stop(&id.sandbox_name()).await }.await;
            drop(held);
            if let Err(e) = stopped {
                tracing::error!("{id}: stopping it for new credential rules: {e:#}");
                self.set_state(&id, SandboxState::Running, None);
                self.start_monitors(&id);
                return;
            }
            return self.resume(id, Resume::NewRules).await;
        }
    }
}
