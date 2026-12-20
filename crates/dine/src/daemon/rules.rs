//! msb fixes a sandbox's secret rules (where each value goes, in which
//! headers, where its placeholder may go) when it is made and keeps them, so
//! a change to the rules dine generates never reached a sandbox made before
//! it. dined compares what msb holds with what `policy::secret_rules`
//! generates now and changes what differs:
//!
//! - before every boot of a stopped VM, with `msb modify` (saved for the
//!   start that follows);
//! - for a VM that runs, never: dine does not stop or restart a running
//!   sandbox, and so its agents' programs, for rules. A VM found running
//!   with other rules (a build that generates them differently, after an
//!   upgrade or a rollback) keeps them until it next boots, and the app
//!   shows that new rules wait for that. Before, dined restarted it at the
//!   first moment no agent was in a turn, so every upgrade that changed
//!   the rules, and the rollback after it, rebooted every idle sandbox and
//!   launched each of its agents again.

use super::Daemon;
use crate::model::Workspace;
use crate::policy::secret_rules;
use crate::sandbox::{Backend, Modify};
use dine_proto::{SandboxState, WorkspaceId};
use std::sync::Arc;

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

    /// For a VM that runs: when it booted with other rules than dine
    /// generates now, marks it as waiting for them until its next boot.
    /// Nothing in it is stopped or started again.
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
                "{id}: runs with secret rules {}, not {}; they wait for its next boot",
                active.fingerprint(),
                want.fingerprint()
            );
            anyhow::Ok(true)
        }
        .await;
        match stale {
            Ok(true) if self.get(id).is_some_and(|w| w.new_rules_since.is_none()) => {
                let now = super::now_ms();
                self.update(id, |w| {
                    w.new_rules_since.get_or_insert(now);
                });
                self.changed();
            }
            Ok(true) => {}
            Ok(false) => self.rules_current(id),
            Err(e) => tracing::warn!("{id}: checking its secret rules: {e:#}"),
        }
    }
}
