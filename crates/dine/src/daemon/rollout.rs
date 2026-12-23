//! A deploy reaches running sandboxes on its own (docs/deploy.md). dine-
//! guest is copied into a sandbox when it boots; after dined starts with
//! another build of it, this copies the new build into every running
//! sandbox, so `dine` and the health checks there, and every session
//! started from then on, run it.
//!
//! A session that runs keeps the build it started with: its program is
//! never ended or started again for a new dine-guest. It moves onto the
//! new build when its program next starts (the agent is started again, or
//! its sandbox next boots). Before, each idle agent's program was ended
//! and started again on the new build about three minutes after every
//! upgrade, so an upgrade launched a new program for every agent.

use super::{Daemon, ms_env};
use crate::sandbox::{As, Backend, GUEST_BIN};
use dine_proto::SandboxState;
use std::sync::Arc;
use std::time::Duration;

/// How long after dined starts the rollout waits, so a deploy's gate
/// (`dine deploy-check compare`) looks at every sandbox first.
const DELAY: Duration = Duration::from_secs(180);
/// How often it looks again for sandboxes left on an old build.
const EVERY: Duration = Duration::from_secs(30);

/// The SHA-256 of the file at `path`, hex: a build of dine-guest, as
/// `dine-guest health` reports its own (`GuestHealth::guest`).
pub(super) fn build_of(path: &std::path::Path) -> std::io::Result<String> {
    use sha2::Digest;
    let bytes = std::fs::read(path)?;
    Ok(sha2::Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

impl Daemon {
    pub(super) async fn rollout_loop(self: Arc<Self>) {
        let Some(build) = self.guest_build.clone() else {
            return;
        };
        let wait = ms_env("DINE_GUEST_ROLLOUT_MS");
        tokio::time::sleep(wait.unwrap_or(DELAY)).await;
        loop {
            if !self.draining() {
                let ids: Vec<_> = self
                    .workspaces
                    .lock()
                    .unwrap()
                    .values()
                    .filter(|w| w.state == SandboxState::Running)
                    .map(|w| w.id.clone())
                    .collect();
                for id in ids {
                    if let Err(e) = self.roll_out(&id, &build).await {
                        tracing::warn!("{id}: copying in the new dine-guest: {e:#}");
                    }
                }
            }
            tokio::time::sleep(wait.unwrap_or(EVERY)).await;
        }
    }

    /// Copies dine-guest `build` into running sandbox `id` when it has
    /// another. Nothing that runs in it is touched.
    async fn roll_out(&self, id: &dine_proto::WorkspaceId, build: &str) -> anyhow::Result<()> {
        let Some(w) = self.get(id).filter(|w| w.state == SandboxState::Running) else {
            return Ok(());
        };
        if self.pausing(id) {
            return Ok(());
        }
        let h = self.health_of(&w, &[]).await?;
        if h.guest.as_deref() != Some(build) {
            self.install_guest(&self.msb_for(&w)?, &w.id.sandbox_name())
                .await?;
            tracing::info!("{id}: installed the new dine-guest");
        }
        Ok(())
    }

    /// Copies dine-guest into sandbox `name` next to the old one and
    /// renames it over it, so a program the old one runs never sees a
    /// half-written file, and the copy never opens the file a running
    /// dine-guest executes, which fails ("Text file busy").
    pub(super) async fn install_guest(&self, msb: &Backend, name: &str) -> anyhow::Result<()> {
        let next = format!("{GUEST_BIN}.new");
        msb.copy_in(&self.guest_bin, name, &next).await?;
        msb.exec(
            name,
            As::Root,
            &[
                "sh",
                "-c",
                "chmod 755 \"$1\" && mv -f \"$1\" \"$2\"",
                "sh",
                &next,
                GUEST_BIN,
            ],
        )
        .await?;
        Ok(())
    }
}
