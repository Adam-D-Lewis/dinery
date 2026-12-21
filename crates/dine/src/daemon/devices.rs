//! The fleet's devices and when each was last used (`crate::device_use`):
//! noted here per request, told by a worker to the control plane once a
//! period, kept and saved there, and answered to those who see every
//! device's.

use super::{Daemon, now_ms};
use crate::authz::Principal;
use crate::device_use::{self, DeviceUse};
use dine_proto::profile::Role;
use dine_proto::{DeviceInfo, DeviceUsed, LastUsed, Request, Response, Via};
use iroh::PublicKey;
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

/// What a worker that cannot tell the control plane on stopping waits for.
const TELL_ON_STOP: std::time::Duration = std::time::Duration::from_secs(2);

/// The record a machine starts with: on the control plane the one it
/// saved, without devices revoked meanwhile; on a worker none, and a file
/// left from when it was the control plane goes, so no stale copy of it
/// outlives later revocations.
pub(super) fn load(data: &Path, control_plane: bool, fleet: &crate::fleet::Fleet) -> DeviceUse {
    let path = data.join(device_use::FILE);
    match control_plane {
        true => DeviceUse::load(&path, |k| fleet.is_client(k)),
        false => {
            match std::fs::remove_file(&path) {
                Ok(()) => tracing::info!(
                    "removed {}: only the control plane keeps it",
                    path.display()
                ),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => tracing::warn!("removing {}: {e}", path.display()),
            }
            DeviceUse::default()
        }
    }
}

/// Whether `p` sees when every device was used. Devices act for the
/// fleet's owner and belong to no person, so a person sees them only with
/// the owner role; a member or viewer has no device of their own.
fn sees_device_use(p: &Principal) -> bool {
    match p {
        Principal::Owner | Principal::Client(_) | Principal::LanOpen => true,
        Principal::User { role, .. } => *role == Role::Owner,
        _ => false,
    }
}

impl Daemon {
    /// Notes a request by device `key` that reached this machine `via`.
    pub fn device_used(&self, key: PublicKey, via: Via) {
        self.device_use.note(
            key,
            LastUsed {
                at_ms: now_ms(),
                machine: self.identity.public().to_string(),
                via,
            },
        );
    }

    /// On the control plane: what worker `from` noted. Each record names
    /// `from` as the machine reached (from its connection, never its
    /// word), and no time after now; keys that are no devices of the fleet
    /// are left out. The control plane cannot check which devices reached
    /// a worker: a worker that lies can only claim use on itself.
    pub(super) fn devices_used(
        &self,
        from: &Principal,
        used: Vec<DeviceUsed>,
    ) -> anyhow::Result<Response> {
        let Principal::Machine(from) = from else {
            anyhow::bail!("not allowed");
        };
        anyhow::ensure!(
            self.is_control_plane(),
            "only the control plane keeps when devices were used"
        );
        let now = now_ms();
        for u in used {
            let Ok(k) = u.key.parse::<PublicKey>() else {
                continue;
            };
            if self.is_client(&k) {
                self.device_use.note(
                    k,
                    LastUsed {
                        at_ms: u.last.at_ms.min(now),
                        machine: from.to_string(),
                        via: u.last.via,
                    },
                );
            }
        }
        Ok(Response::Ok)
    }

    /// The fleet's devices, each with its last use when `p` may see it,
    /// on the control plane.
    pub(super) fn devices(&self, p: &Principal) -> Response {
        let shown = sees_device_use(p);
        let (clients, gateways): (Vec<(PublicKey, String)>, BTreeSet<PublicKey>) = {
            let f = self.fleet.lock().unwrap();
            let clients: Vec<_> = f.members().clients.into_iter().collect();
            let gateways = clients
                .iter()
                .map(|(k, _)| *k)
                .filter(|k| f.is_gateway(k))
                .collect();
            (clients, gateways)
        };
        let devices = clients
            .into_iter()
            .map(|(k, name)| DeviceInfo {
                id: k.to_string(),
                name,
                gateway: shown && gateways.contains(&k),
                last_used: shown.then(|| self.device_use.last(&k)).flatten(),
            })
            .collect();
        Response::Devices {
            devices,
            last_used_shown: shown,
        }
    }

    /// Keeps only the records of the fleet's devices now, and on the
    /// control plane saves the record if it changed. Run once a period,
    /// when dined stops, and whenever a device leaves the fleet (revoked
    /// here or elsewhere, or with the person or device that let it in),
    /// so a revoked device's record leaves the disk at once.
    pub(super) fn save_device_use(&self) {
        let clients: BTreeSet<PublicKey> = self
            .fleet
            .lock()
            .unwrap()
            .members()
            .clients
            .into_keys()
            .collect();
        let keep = |k: &PublicKey| clients.contains(k);
        if !self.is_control_plane() {
            return self.device_use.prune(keep);
        }
        let path = self.data_dir.join(device_use::FILE);
        if let Err(e) = self.device_use.save(&path, keep) {
            tracing::warn!("saving when devices were last used: {e}");
        }
    }

    /// On a worker: tells the control plane what was noted since it last
    /// told. What it could not tell is told the next time.
    async fn tell_device_use(&self) {
        let used = self.device_use.take_changed();
        if used.is_empty() {
            return;
        }
        let told = self
            .ask_cp_ok(&Request::DevicesUsed { used: used.clone() })
            .await;
        if let Err(e) = told {
            // An older control plane does not know the request: said once
            // a period at most, at debug.
            tracing::debug!("telling the control plane when devices were used: {e:#}");
            self.device_use.untold(&used);
        }
    }

    /// Once a period: a worker tells the control plane, the control
    /// plane saves.
    pub(super) async fn device_use_loop(self: Arc<Self>) {
        let mut every = tokio::time::interval(device_use::every());
        every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            every.tick().await;
            match self.is_control_plane() {
                true => self.save_device_use(),
                false => self.tell_device_use().await,
            }
        }
    }

    /// When dined stops: the control plane saves now, a worker tells it
    /// if it can within a moment.
    pub(super) async fn device_use_on_stop(&self) {
        match self.is_control_plane() {
            true => self.save_device_use(),
            false => {
                let _ = tokio::time::timeout(TELL_ON_STOP, self.tell_device_use()).await;
            }
        }
    }
}
