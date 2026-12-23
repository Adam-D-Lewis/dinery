//! This machine's own image (`crate::own_image`): set by its owner at the
//! machine, built in the background, and the image new sandboxes start
//! from once built. A bare sandbox, which gets nothing of its owner's but
//! what was granted to it, and a Sprite, which runs the base recipe on
//! Fly.io, start from the plain base.

use super::Daemon;
use crate::model::Workspace;
use crate::notify::Audience;
use crate::sandbox::{Backend, Kind};
use dine_proto::notify::EventKind;
use dine_proto::{Response, SetupFailure, SetupScript};
use std::sync::Arc;

impl Daemon {
    pub(super) fn setup_script_status(&self) -> SetupScript {
        let building = self.own_building.lock().unwrap().clone();
        self.own_image
            .status(crate::base::BASE, building.as_deref())
    }

    /// Sets or removes the setup script, at once: the image is built (or,
    /// when removed, deleted, new sandboxes going back to the plain base)
    /// in the background, even while another build runs.
    pub(super) async fn set_setup_script(
        self: &Arc<Self>,
        script: Option<String>,
    ) -> anyhow::Result<Response> {
        if self.msb.kind() != Kind::Msb {
            anyhow::bail!(
                "this machine runs sandboxes with gVisor (it has no KVM): a setup script needs microVMs (msb)"
            );
        }
        if let Some(s) = &script {
            crate::own_image::check(s).map_err(anyhow::Error::msg)?;
        }
        self.own_image.set_script(script.as_deref())?;
        // Shown as building from now on, though the build may first wait
        // for one under way.
        *self.own_building.lock().unwrap() = script
            .as_deref()
            .map(|s| crate::own_image::image(crate::base::BASE, s.as_bytes()));
        tokio::spawn(self.clone().ensure_own_image());
        Ok(Response::SetupScript {
            status: self.setup_script_status(),
        })
    }

    /// Makes the image match the setup script: builds the one it makes,
    /// unless built, or with no script deletes the one built. Runs after
    /// each change and when dined starts (an update may have changed the
    /// base), one at a time. A build that fails is kept, with its output,
    /// for the owner, who is told; new sandboxes keep the last image that
    /// worked. The only writer of the image's state.
    pub(super) async fn ensure_own_image(self: Arc<Self>) {
        let _one = self.own_build.lock().await;
        crate::own_image::clear_builder(&self.msb).await;
        let mut tried: Option<String> = None;
        // The image the script wanted when this pass ended.
        let settled = loop {
            let mut state = self.own_image.state();
            let Some(script) = self.own_image.script() else {
                let old = state.built.take();
                if (old.is_some() || state.failed.is_some())
                    && let Err(e) = self.own_image.save(&Default::default())
                {
                    tracing::error!("forgetting this machine's image: {e}");
                }
                if let Some(old) = old {
                    self.clone().drop_own_image(old);
                }
                break None;
            };
            let wanted = crate::own_image::image(crate::base::BASE, &script);
            let built = state.built.as_deref() == Some(wanted.as_str())
                && self.msb.snapshot_exists(&wanted).await.unwrap_or(false);
            // Built, or just failed: a script changed meanwhile goes round again.
            if built || tried.as_deref() == Some(wanted.as_str()) {
                break Some(wanted);
            }
            tried = Some(wanted.clone());
            *self.own_building.lock().unwrap() = Some(wanted.clone());
            tracing::info!("building this machine's own image {wanted} (its setup script)");
            let result = match self.own_image.for_build(&script) {
                Ok(copy) => crate::own_image::build(&self.msb, copy, &wanted).await,
                Err(e) => Err(format!("copying the setup script for its build: {e}")),
            };
            match result {
                Ok(()) => {
                    tracing::info!("built this machine's own image {wanted}");
                    let old = state.built.replace(wanted.clone());
                    state.built_on = Some(crate::base::BASE.to_owned());
                    state.failed = None;
                    if let Err(e) = self.own_image.save(&state) {
                        tracing::error!("keeping which image new sandboxes start from: {e}");
                    }
                    if let Some(old) = old.filter(|o| *o != wanted) {
                        self.clone().drop_own_image(old);
                    }
                }
                Err(output) => {
                    tracing::warn!("this machine's own image {wanted} did not build:\n{output}");
                    state.failed = Some(SetupFailure {
                        image: wanted,
                        at_ms: super::now_ms(),
                        output,
                    });
                    if let Err(e) = self.own_image.save(&state) {
                        tracing::error!("keeping why the setup script failed: {e}");
                    }
                    self.tell_setup_failed(state.built.is_some());
                }
            }
        };
        // A script set since is shown as building until its own pass ends.
        let mut building = self.own_building.lock().unwrap();
        if *building == settled {
            *building = None;
        }
    }

    /// Deletes an image no new sandbox starts from any more, in the
    /// background, once no sandbox is being made from it. It never waits in
    /// line for the lock, which would hold up every sandbox made meanwhile
    /// behind one slow restore; after an hour of trying it is left on disk.
    fn drop_own_image(self: Arc<Self>, image: String) {
        tokio::spawn(async move {
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3600);
            loop {
                if let Ok(_no_one_restoring) = self.own_use.try_write() {
                    if let Err(e) = self.msb.remove_snapshot(&image).await {
                        tracing::warn!("removing the old image {image}: {e:#}");
                    }
                    return;
                }
                if tokio::time::Instant::now() > deadline {
                    tracing::warn!(
                        "the old image {image} stays: sandboxes kept being made from it"
                    );
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
        });
    }

    fn tell_setup_failed(&self, kept: bool) {
        let me = self.identity.public().to_string();
        let now = super::now_ms();
        let text = match kept {
            true => "New sandboxes keep starting from the image the last script that worked made.",
            false => "New sandboxes start from the plain base image.",
        };
        let n = self.notice_now(
            format!("setup-script:{me}:{now}"),
            EventKind::SandboxFailed,
            format!("Your setup script failed on {}", self.name()),
            format!("{text} `dine machine show` there shows what it printed."),
            format!("/h/{me}"),
        );
        self.notice(n, Audience::Owners);
    }

    /// Makes `w`'s VM from the image new sandboxes start from: this
    /// machine's own when it has one built and `w` may use it, else the
    /// base. The image cannot be deleted while it is restored.
    pub(super) async fn create_vm(&self, msb: &Backend, w: &Workspace) -> anyhow::Result<()> {
        let _in_use = self.own_use.read().await;
        let own = self.own_image_for(w).await;
        msb.create_from_base(
            &w.id.sandbox_name(),
            own.as_deref(),
            &w.policy,
            self.credential_hosts(w)?,
            &self.machine_settings().lan_hosts,
            self.net_audit(w)?,
        )
        .await
    }

    async fn own_image_for(&self, w: &Workspace) -> Option<String> {
        if w.bare.is_some() || !w.place.is_here() || self.msb.kind() != Kind::Msb {
            return None;
        }
        self.own_image.script()?;
        let image = self.own_image.state().built?;
        match self.msb.snapshot_exists(&image).await {
            Ok(true) => Some(image),
            _ => {
                tracing::warn!(
                    "{}: this machine's image {image} is missing; made from the base",
                    w.id
                );
                None
            }
        }
    }
}
