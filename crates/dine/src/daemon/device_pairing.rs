//! Letting a new device into the fleet without a terminal (docs/pairing.md),
//! the RFC 8628 way (`crate::handoff_auth`): the device asks on the pair
//! ALPN and shows a code, on its own (`PairStart`) or having scanned a
//! one-time code from "Add a device" (`PairRedeem`); someone signed in sees
//! that device and code (`PairLookup` after typing it, `PairInviteStatus`
//! after showing the QR code) and approves (`PairDecide`). Nothing ever
//! asks a person unprompted. The device is then added as `dine device add`
//! adds it, every owner hears of it, and when a device approved it, it
//! leaves the fleet when that device does (`crate::paired`).

use super::Daemon;
use crate::authz::Principal;
use crate::handoff_auth::{Pairing, Poll, Who};
use crate::notify::Audience;
use dine_proto::notify::EventKind;
use dine_proto::{PairingInfo, Response};
use iroh::PublicKey;
use std::sync::Arc;

tokio::task_local! {
    /// The device that passed on the request being answered for a listed
    /// person (`AsUser`): the LAN gateway, or any device. A device let in
    /// that way leaves the fleet with it.
    pub(crate) static VOUCHED_BY: Option<PublicKey>;
}

/// The device whose say lets a device in: the asking device, or the one
/// that passed on a person's request. None for the owner at the machine.
fn approving_device(p: &Principal) -> Option<PublicKey> {
    match p {
        Principal::Client(k) => Some(*k),
        _ => VOUCHED_BY.try_with(|v| *v).ok().flatten(),
    }
}

/// Whose say let a device in: the device and the person (`crate::paired`).
/// A person signed in on this machine's own LAN-open port came through its
/// gateway (`here`).
pub(super) fn approval_by(p: &Principal, here: Option<PublicKey>) -> crate::paired::Approver {
    let device = approving_device(p).or(match p {
        Principal::User { .. } | Principal::LanOpen => here,
        _ => None,
    });
    crate::paired::Approver {
        device,
        person: p.email(),
    }
}

/// Who let a device in: for the log, the notice and the guess limiter.
fn approver(p: &Principal) -> anyhow::Result<Who> {
    Ok(Who::Person(match p {
        Principal::Owner => "the owner at the machine".into(),
        Principal::Client(k) => format!("device {k}"),
        Principal::User { email, .. } => email.clone(),
        _ => anyhow::bail!("not allowed"),
    }))
}

fn newcomer(p: &Principal) -> anyhow::Result<PublicKey> {
    match p {
        Principal::Pairing(k) => Ok(*k),
        _ => anyhow::bail!("this is asked on the pair ALPN only"),
    }
}

fn info(w: Pairing) -> PairingInfo {
    PairingInfo {
        name: w.name,
        key: w.key,
        user_code: w.user_code,
        age_secs: w.age_ms / 1000,
        expires_secs: w.expires_in_ms / 1000,
    }
}

impl Daemon {
    /// Devices are let in on the control plane only: it signs them into
    /// the fleet log, and a device's approval there needs no worker to pass
    /// on which key it saw (a worker could swap in a key of its own).
    fn pairs_here(&self) -> anyhow::Result<()> {
        if self.is_control_plane() {
            return Ok(());
        }
        let cp = self.control_plane().map_or_else(|| "?".into(), |m| m.name);
        anyhow::bail!(
            "{} is not the fleet's control plane: devices are let in on the control plane {cp} only",
            self.name()
        )
    }

    fn pair_miss(&self) -> anyhow::Result<()> {
        let ok = self
            .handoff
            .pair_misses
            .lock()
            .unwrap()
            .allow((), super::now_ms());
        anyhow::ensure!(ok, "too many unknown codes: wait a minute");
        Ok(())
    }

    /// `PairStart`, and `PairRedeem` with the scanned `invite`.
    pub(super) fn pair_start(
        &self,
        p: &Principal,
        name: &str,
        invite: Option<&str>,
    ) -> anyhow::Result<Response> {
        self.pairs_here()?;
        let key = newcomer(p)?;
        let ok = self
            .handoff
            .pair_starts
            .lock()
            .unwrap()
            .allow((), super::now_ms());
        anyhow::ensure!(ok, "too many devices are asking to sign in: wait a minute");
        let ask = crate::handoff_auth::DeviceAsk {
            key: key.to_string(),
            name: name.to_owned(),
        };
        let started = self
            .handoff
            .codes
            .lock()
            .unwrap()
            .start_device(ask, invite, super::now_ms());
        let s = match started {
            Ok(s) => s,
            Err(e) => {
                if invite.is_some() {
                    self.pair_miss()?;
                }
                anyhow::bail!(e)
            }
        };
        tracing::info!("pairing: device {key} asks to sign in");
        Ok(Response::PairStarted {
            device_code: s.device_code,
            user_code: s.user_code,
            expires_secs: s.expires_in,
            interval_secs: s.interval,
        })
    }

    /// `PairPoll`.
    pub(super) fn pair_poll(&self, device_code: &str) -> anyhow::Result<Response> {
        let poll = self
            .handoff
            .codes
            .lock()
            .unwrap()
            .poll(device_code, super::now_ms());
        if poll == Poll::Invalid {
            self.pair_miss()?;
        }
        let status = match poll {
            Poll::Admitted => "admitted",
            other => other.error().unwrap_or("invalid_grant"),
        };
        Ok(Response::PairStatus {
            status: status.into(),
        })
    }

    /// `PairLookup`: a typed code. Codes that fit no device count against
    /// the person, so nobody can try them until one fits.
    pub(super) fn pair_lookup(&self, p: &Principal, code: &str) -> anyhow::Result<Response> {
        self.pairs_here()?;
        let who = approver(p)?;
        let found = self
            .handoff
            .codes
            .lock()
            .unwrap()
            .device_waiting(code, super::now_ms());
        let Some(w) = found else {
            self.guessed(&who)?;
            anyhow::bail!("no device is waiting with that code: check it, or it may have expired");
        };
        Ok(Response::Pairing { pairing: info(w) })
    }

    /// `PairDecide`.
    pub(super) async fn pair_decide(
        self: &Arc<Self>,
        p: &Principal,
        code: &str,
        approve: bool,
        key: Option<&str>,
    ) -> anyhow::Result<Response> {
        self.pairs_here()?;
        let who = approver(p)?;
        let now = super::now_ms();
        if !approve {
            let denied = self.handoff.codes.lock().unwrap().deny_device(code, now);
            if let Err(e) = denied {
                self.guessed(&who)?;
                anyhow::bail!(e);
            }
            return Ok(Response::Ok);
        }
        // The key the approver saw is the one let in, or none is.
        if let Some(k) = key {
            let waiting = self.handoff.codes.lock().unwrap().device_waiting(code, now);
            if waiting.is_some_and(|w| w.key != k) {
                anyhow::bail!("another device waits with that code now: look it up again");
            }
        }
        let approved = self.handoff.codes.lock().unwrap().approve_device(code, now);
        let ask = match approved {
            Ok(a) => a,
            Err(e) => {
                self.guessed(&who)?;
                anyhow::bail!(e);
            }
        };
        let by = approval_by(p, self.gateway_key());
        let added = self.admit_approved(&ask.key, &ask.name, p, by, None).await;
        self.handoff
            .codes
            .lock()
            .unwrap()
            .device_added(code, added.is_ok(), super::now_ms());
        added?;
        self.paired(&ask.key, &ask.name, p, &who);
        Ok(Response::Ok)
    }

    /// On the control plane: lets device `key` in on `p`'s approval
    /// (`by`, through worker `through` when one passed it on), recording
    /// whose say it was, so it leaves with them.
    pub(super) async fn admit_approved(
        self: &Arc<Self>,
        key: &str,
        name: &str,
        p: &Principal,
        by: crate::paired::Approver,
        through: Option<&str>,
    ) -> anyhow::Result<Response> {
        let device: PublicKey = key
            .parse()
            .map_err(|_| anyhow::anyhow!("{key:?} is not a device key"))?;
        // Recorded before the key is added, so an approver revoked meanwhile
        // takes it along; a key never added is forgotten later.
        self.change_paired_by(|r| r.record(device, by));
        self.admit_device(key, name, false).await?;
        // The approver may have left while the key was added.
        self.revoke_orphans();
        if let Some(m) = through {
            tracing::info!("pairing: {} let device {key} in through {m}", p.describe());
        }
        Ok(Response::Ok)
    }

    /// `PairInvite`.
    pub(super) fn pair_invite(&self, p: &Principal) -> anyhow::Result<Response> {
        self.pairs_here()?;
        let who = approver(p)?;
        let token = self
            .handoff
            .codes
            .lock()
            .unwrap()
            .invite(who, super::now_ms())
            .map_err(anyhow::Error::msg)?;
        Ok(Response::PairInvited {
            token,
            expires_secs: crate::handoff_auth::INVITE_TTL_MS / 1000,
        })
    }

    /// `PairInviteStatus`.
    pub(super) fn pair_invite_status(
        &self,
        p: &Principal,
        token: &str,
    ) -> anyhow::Result<Response> {
        self.pairs_here()?;
        let who = approver(p)?;
        let found = self
            .handoff
            .codes
            .lock()
            .unwrap()
            .invited(token, super::now_ms());
        let Some(waiting) = found else {
            self.guessed(&who)?;
            anyhow::bail!("that code to add a device has expired: show a new one");
        };
        Ok(Response::PairInviteStatus {
            pairing: waiting.map(info),
        })
    }

    /// A device was let in: tell every owner who did it, and through which device.
    fn paired(&self, key: &str, name: &str, p: &Principal, who: &Who) {
        let by = match who {
            Who::Person(w) => w.clone(),
            Who::Anyone => "someone".into(),
        };
        tracing::info!("pairing: {by} let device {key} ({name}) in");
        let device_name = approving_device(p).map(|k| {
            let members = self.fleet.lock().unwrap().members();
            members
                .clients
                .get(&k)
                .cloned()
                .unwrap_or_else(|| k.to_string()[..10].to_owned())
        });
        let by_text = match (p, device_name) {
            (Principal::Client(_), Some(d)) => format!("the device {d}"),
            (_, Some(d)) => format!("{by}, through the device {d}"),
            _ => by.clone(),
        };
        let n = self.notice_now(
            format!("device-added:{key}"),
            EventKind::DeviceAdded,
            name.to_owned(),
            format!(
                "{name} (key {}…) was let into your fleet by {by_text}, on {}. Not you? Sign it out in Profile, Devices.",
                &key[..key.len().min(10)],
                self.name()
            ),
            "/profile".into(),
        );
        self.notice(n, Audience::Owners);
    }

    /// On the control plane: revokes devices whose approving device left
    /// the fleet, or whose approving person is no longer listed as an
    /// owner, down the chain. Only the control plane revokes.
    pub(super) fn revoke_orphans(&self) {
        if !self.is_control_plane() {
            return;
        }
        loop {
            let orphans = {
                let members = self.fleet.lock().unwrap().members();
                let member = |k: &PublicKey| {
                    members.clients.contains_key(k) || members.machines.contains_key(k)
                };
                let users = self.profile().users;
                let owner = |e: &str| users.get(e) == Some(&dine_proto::profile::Role::Owner);
                self.paired_by.lock().unwrap().orphans(member, owner)
            };
            if orphans.is_empty() {
                break;
            }
            for device in orphans {
                let revoked =
                    self.fleet
                        .lock()
                        .unwrap()
                        .revoke(&self.identity, device, super::now());
                match revoked {
                    Ok(()) => tracing::warn!(
                        "pairing: revoked device {device}: the device or person that let it in left the fleet"
                    ),
                    Err(e) => {
                        tracing::error!("revoking device {device} after its approver: {e}");
                        return;
                    }
                }
            }
            if let Err(e) = self.save_fleet() {
                tracing::error!("saving the fleet after revoking paired devices: {e}");
                return;
            }
        }
        let members = self.fleet.lock().unwrap().members();
        self.change_paired_by(|r| {
            r.forget_gone(|k| members.clients.contains_key(k) || members.machines.contains_key(k))
        });
        // The devices revoked here leave the record of use at once.
        self.save_device_use();
    }

    /// Changes who approved which device, and saves it.
    fn change_paired_by(&self, change: impl FnOnce(&mut crate::paired::PairedBy)) {
        let mut record = self.paired_by.lock().unwrap();
        change(&mut record);
        let saved = match &self.db {
            Some(db) => serde_json::from_slice::<serde_json::Value>(&record.to_json())
                .map_err(anyhow::Error::from)
                .and_then(|v| Ok(db.doc_put(crate::paired::DOC, &v)?)),
            None => crate::fsutil::write_private(&self.paired_by_path, &record.to_json())
                .map_err(anyhow::Error::from),
        };
        if let Err(e) = saved {
            tracing::error!("saving which device let which device in: {e:#}");
        }
    }
}
