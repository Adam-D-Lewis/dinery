//! Who may do what: the fleet, invites, preview grants and the
//! credential vault.

use super::{Daemon, now};
use crate::authz::Grant;
use crate::authz::Principal;
use crate::client::Client;
use crate::fleet::Fleet;
use crate::fsutil::write_private;
use crate::net;
use crate::vault::Credential;
use dine_proto::profile::Head;
use dine_proto::{
    ClientInfo, CredentialInfo, MachineInfo, PairLink, Request, Response, WorkspaceId,
};
use iroh::endpoint::Connection;
use iroh::{Endpoint, PublicKey};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

const MAX_GRANT_SECS: u64 = 12 * 60 * 60;

/// A preview grant and the device that asked for it (none for the local
/// owner), so revoking a device also ends its previews.
pub(super) type StoredGrant = (PublicKey, Grant, Option<PublicKey>);

/// How old a credential's account check may get before it is checked again, in seconds.
const IDENTITY_EVERY: u64 = 6 * 3600;

impl Daemon {
    pub fn is_client(&self, k: &PublicKey) -> bool {
        self.fleet.lock().unwrap().is_client(k)
    }

    /// Remembers an open connection so a revoke can close it at once.
    pub fn track_connection(&self, k: PublicKey, c: Connection) {
        let mut map = self.connections.lock().unwrap();
        let list = map.entry(k).or_default();
        list.retain(|c| c.close_reason().is_none());
        list.push(c);
    }

    pub fn is_machine(&self, k: &PublicKey) -> bool {
        self.fleet.lock().unwrap().is_machine(k)
    }

    /// Whether `k` is a sign-in gateway: a device that may speak for the
    /// people signed in through it.
    pub fn is_gateway(&self, k: &PublicKey) -> bool {
        self.fleet.lock().unwrap().is_gateway(k)
    }

    /// Saves the fleet log and starts spreading it to the other machines.
    pub(super) fn save_fleet(&self) -> anyhow::Result<()> {
        // One save at a time: two would share the temporary file, and an
        // older log could land after a newer one.
        let _saving = self.fleet_saving.lock().unwrap();
        let (json, pins, forks) = {
            let f = self.fleet.lock().unwrap();
            (serde_json::to_vec_pretty(&*f)?, f.pins(), f.equivocations())
        };
        if !forks.is_empty() {
            tracing::error!(
                "the fleet log holds two handovers of the control plane for number(s) {forks:?}, signed by the same machine: a control plane's key may be stolen. This machine keeps the one it accepted first"
            );
        }
        // Pinned first: a restart never weighs a rewritten past again.
        write_private(&pins_path(&self.fleet_path), &serde_json::to_vec(&pins)?)?;
        self.fleet.lock().unwrap().set_pins(pins);
        write_private(&self.fleet_path, &json)?;
        self.fleet_changes.send_modify(|v| *v += 1);
        // Any change of the log can move the control plane (a join, a
        // claim, a merge, a revoke): dined then restarts in its new role.
        // Only once the log is on disk, where the restart reads its role:
        // until then `refuse_while_role_moves` answers nothing of either role.
        self.check_role();
        Ok(())
    }

    /// Records this machine's current relay in the log when it moved, so
    /// clients and other machines dial the right one.
    pub(super) fn announce_relay(&self) {
        let relay = home_relay(&self.endpoint);
        let me = self.identity.public();
        let mut f = self.fleet.lock().unwrap();
        let known = f.members().machines.get(&me).map(|(_, r)| r.clone());
        if !relay.is_empty() && known.as_deref() != Some(relay.as_str()) {
            let _ = f.move_relay(&self.identity, &relay, now());
        }
    }

    /// The name the fleet knows this machine by.
    pub fn name(&self) -> String {
        let me = self.identity.public();
        let members = self.fleet.lock().unwrap().members();
        members
            .machines
            .get(&me)
            .map_or_else(super::machine_name, |(n, _)| n.clone())
    }

    /// Renames `machine`, an id or a current name. A machine signs only its
    /// own name, so another machine's rename is passed on to it; a rename
    /// that arrived from a machine is never passed on again.
    pub(super) async fn rename_machine(
        self: &Arc<Self>,
        machine: &str,
        name: &str,
        from_machine: bool,
    ) -> anyhow::Result<Response> {
        let target = self.find_machine(machine)?;
        if target.id == self.identity.public().to_string() {
            let old = self.name();
            let new = self
                .fleet
                .lock()
                .unwrap()
                .rename(&self.identity, name, now())?;
            self.save_fleet()?;
            tracing::info!("renamed this machine from {old} to {new}");
            return Ok(Response::Ok);
        }
        if from_machine {
            anyhow::bail!("a machine renames only itself");
        }
        let req = Request::RenameMachine {
            machine: target.id.clone(),
            name: name.into(),
        };
        let asked = async {
            let conn =
                tokio::time::timeout(Duration::from_secs(15), self.dial(&target, net::FLEET_ALPN))
                    .await??;
            let resp = Client::from_stream(net::open_stream(&conn).await?)
                .request(&req)
                .await;
            conn.close(0u32.into(), b"renamed");
            resp
        };
        match asked.await {
            Ok(Response::Ok) => {}
            Ok(Response::Error { message }) => anyhow::bail!(message),
            Ok(other) => anyhow::bail!("unexpected reply {other:?}"),
            // An older dined closes the stream on a request it cannot read.
            Err(e) => anyhow::bail!(
                "{} did not rename itself ({e:#}): it is offline, or its dine is too old to rename machines; update it and try again",
                target.name
            ),
        }
        // Fetch its log now, so this machine shows the new name at once.
        if let Err(e) = self.push_fleet(&target).await {
            tracing::debug!("fleet sync with {} after a rename: {e:#}", target.name);
        }
        Ok(Response::Ok)
    }

    /// A machine of the fleet by id, or by a name only it has (any case).
    pub(super) fn find_machine(&self, s: &str) -> anyhow::Result<MachineInfo> {
        let Response::Fleet { machines, .. } = self.fleet_info() else {
            unreachable!("fleet_info answers Fleet")
        };
        if let Some(m) = machines.iter().find(|m| m.id == s) {
            return Ok(m.clone());
        }
        let named: Vec<&MachineInfo> = machines
            .iter()
            .filter(|m| m.name.to_lowercase() == s.trim().to_lowercase())
            .collect();
        match named.as_slice() {
            [m] => Ok((*m).clone()),
            [] => anyhow::bail!("no machine of this fleet is called {s:?}; see dine fleet"),
            many => anyhow::bail!(
                "{} machines are called {s:?}; name one by its id from dine fleet",
                many.len()
            ),
        }
    }

    pub(super) async fn create_invite(&self) -> anyhow::Result<Response> {
        self.wait_online().await?;
        let code = self.invites.lock().unwrap().create(Instant::now());
        Ok(Response::Invite {
            token: PairLink {
                machine: self.machine_info(),
                code,
            }
            .to_token(),
        })
    }

    /// Joins the fleet behind `token`: dials that machine, redeems the code,
    /// and adopts its log, which now names this machine.
    pub(super) async fn join(self: &Arc<Self>, token: &str) -> anyhow::Result<Response> {
        let link = PairLink::from_token(token)
            .map_err(|_| anyhow::anyhow!("that is not a dine invite"))?;
        {
            let mut members = self.fleet.lock().unwrap().members();
            if let Some(g) = &self.gateway {
                members.clients.remove(&g.public());
            }
            if members.machines.len() > 1 || !members.clients.is_empty() {
                anyhow::bail!(
                    "this machine already has devices or other machines; join from a fresh dine install"
                );
            }
        }
        let conn = self.dial(&link.machine, net::JOIN_ALPN).await.map_err(|e| {
            anyhow::anyhow!(
                "cannot reach {}: {e:#}. A fleet on its own relay lets on only its members: on the relay's host the owner first runs: dine relay admit {}",
                link.machine.name,
                self.identity.public()
            )
        })?;
        let req = Request::JoinFleet {
            code: link.code,
            name: self.name(),
            relay: home_relay(&self.endpoint),
        };
        let resp = Client::from_stream(net::open_stream(&conn).await?)
            .request(&req)
            .await;
        conn.close(0u32.into(), b"joined");
        let (fleet, profile_head) = match resp? {
            Response::FleetLog {
                fleet,
                push_key,
                profile_head,
                ..
            } => {
                if let Some(k) = push_key {
                    self.push.lock().unwrap().adopt(&k)?;
                }
                (Fleet::from_json(&fleet)?, profile_head)
            }
            Response::Error { message } => anyhow::bail!(message),
            other => anyhow::bail!("unexpected reply {other:?}"),
        };
        if !fleet.is_machine(&self.identity.public()) {
            anyhow::bail!("the other machine did not add this one to its fleet");
        }
        *self.fleet.lock().unwrap() = fleet;
        // The gateway was a client of the fleet this machine left.
        let admitted = match &self.gateway {
            Some(g) => {
                let name = self.name();
                let mut f = self.fleet.lock().unwrap();
                crate::gateway::admit(&mut f, &self.identity, &g.public(), &name, now())
            }
            None => Ok(false),
        };
        // Saved, and the role checked, even when the gateway was not let in:
        // this machine is in the new fleet from here on.
        self.save_fleet()?;
        admitted?;
        self.enforce_membership();
        tracing::info!("joined the fleet of {}", link.machine.name);
        // A machine that was its own control plane restarts as a worker and
        // its own profile goes to the control plane first: pulled now, the
        // fleet's would overwrite it in its old database.
        if !self.role_changed() {
            self.pull_if_newer(profile_head, link.machine);
        }
        Ok(Response::Ok)
    }

    /// The other side of `join`: a new machine redeems an invite code.
    pub fn join_fleet(
        &self,
        remote: PublicKey,
        code: &str,
        name: &str,
        relay: &str,
    ) -> anyhow::Result<Response> {
        self.invites.lock().unwrap().redeem(code, Instant::now())?;
        let relay: iroh::RelayUrl = relay
            .parse()
            .map_err(|_| anyhow::anyhow!("bad relay URL"))?;
        let name: String = name.chars().filter(|c| !c.is_control()).take(64).collect();
        self.fleet.lock().unwrap().add_machine(
            &self.identity,
            remote,
            &name,
            relay.as_str(),
            now(),
        )?;
        self.save_fleet()?;
        tracing::info!("machine {remote} ({name}) joined");
        // The new machine sends notifications with the fleet's key.
        let push_key = self.push.lock().unwrap().private_b64();
        self.fleet_log(Some(push_key))
    }

    /// Merges another machine's log into ours and answers with the result.
    /// If that machine's profile is newer, it is fetched in the background.
    pub fn sync_fleet(
        self: &Arc<Self>,
        theirs: &str,
        profile_head: Option<Head>,
        schedules: Option<dine_proto::ScheduleSync>,
        updates: Option<Vec<dine_proto::update::UpdateRecord>>,
        from: Option<PublicKey>,
    ) -> anyhow::Result<Response> {
        self.merge_fleet(&Fleet::from_json(theirs)?)?;
        self.merge_schedule_sync(schedules);
        self.merge_updates(updates, from.as_ref());
        let sender = from.and_then(|k| {
            let (name, relay) = self.fleet.lock().unwrap().members().machines.remove(&k)?;
            Some(MachineInfo {
                id: k.to_string(),
                name,
                relay,
            })
        });
        // The profile comes from the control plane only.
        if let Some(m) = sender.filter(|m| self.is_from_control_plane(m)) {
            self.cp_profile_head(profile_head, m);
        }
        let answer = self.fleet_log(None);
        // The machine taking the role over now has the log naming it.
        if from.is_some_and(|k| self.handover_heard_by(&k)) {
            let d = self.clone();
            tokio::spawn(async move {
                // Once the answer is on its way.
                tokio::time::sleep(Duration::from_millis(500)).await;
                d.handed_over();
            });
        }
        answer
    }

    /// The answer to a join or a fleet push: our log and what goes with it.
    /// Each part is read in a statement of its own. Read inside the
    /// `Response` literal, the fleet lock's guard lived until the whole
    /// literal was built, and `update_records` takes that lock again (for
    /// this machine's name): a std mutex is not reentrant, so the thread
    /// blocked forever and every request after it queued behind the lock.
    fn fleet_log(&self, push_key: Option<String>) -> anyhow::Result<Response> {
        let fleet = serde_json::to_string(&*self.fleet.lock().unwrap())?;
        let profile_head = self.profile_head_to_share();
        let schedules = self.schedule_sync();
        let updates = self.update_records();
        Ok(Response::FleetLog {
            fleet,
            push_key,
            profile_head,
            schedules: Some(schedules),
            updates: Some(updates),
        })
    }

    fn merge_fleet(&self, theirs: &Fleet) -> anyhow::Result<()> {
        let changed = {
            let mut f = self.fleet.lock().unwrap();
            let before = serde_json::to_string(&*f)?;
            f.merge(theirs)?;
            serde_json::to_string(&*f)? != before
        };
        if changed {
            self.save_fleet()?;
            self.enforce_membership();
        }
        Ok(())
    }

    /// Closes connections and drops grants that the current fleet no longer
    /// allows, for example after a revoke made on another machine.
    fn enforce_membership(&self) {
        self.revoke_orphans();
        let members = self.fleet.lock().unwrap().members();
        let member =
            |k: &PublicKey| members.clients.contains_key(k) || members.machines.contains_key(k);
        let previews: Vec<PublicKey> = {
            let mut grants = self.grants.lock().unwrap();
            grants.retain(|(_, _, by)| by.is_none_or(|b| member(&b)));
            grants.iter().map(|(k, _, _)| *k).collect()
        };
        self.prune_lan(member);
        let _ = self.save_grants();
        self.push
            .lock()
            .unwrap()
            .retain_clients(|k| members.clients.contains_key(k));
        {
            let mut conns = self.connections.lock().unwrap();
            conns.retain(|k, list| {
                let keep = member(k) || previews.contains(k);
                if !keep {
                    list.iter().for_each(|c| c.close(2u32.into(), b"revoked"));
                }
                keep
            });
        }
        // Their records of use go, from the disk at once.
        self.save_device_use();
    }

    /// Pushes our log to every other machine when it changes, and every 30
    /// seconds, so new devices and revocations reach the whole fleet.
    pub(super) async fn sync_loop(self: Arc<Self>) {
        let mut changes = self.fleet_changes.subscribe();
        loop {
            changes.borrow_and_update();
            // The list of people may have changed: links of people gone end.
            self.prune_lan_people();
            for m in self.other_machines() {
                let r = self.push_fleet(&m).await;
                if let Err(e) = &r {
                    tracing::debug!("fleet sync with {}: {e:#}", m.name);
                }
                self.machine_seen(&m, r.is_ok());
            }
            // After the push, so the others hear of a new fleet relay
            // while this machine is still on the old one.
            self.follow_relay();
            // The control plane takes in what workers kept before it.
            self.import_from_workers().await;
            let _ = tokio::time::timeout(Duration::from_secs(30), changes.changed()).await;
        }
    }

    pub(super) async fn push_fleet(self: &Arc<Self>, m: &MachineInfo) -> anyhow::Result<()> {
        let fleet = serde_json::to_string(&*self.fleet.lock().unwrap())?;
        let profile_head = self.profile_head_to_share();
        let conn =
            tokio::time::timeout(Duration::from_secs(15), self.dial(m, net::FLEET_ALPN)).await??;
        let resp = Client::from_stream(net::open_stream(&conn).await?)
            .request(&Request::SyncFleet {
                fleet,
                profile_head,
                schedules: Some(self.schedule_sync()),
                updates: Some(self.update_records()),
            })
            .await;
        conn.close(0u32.into(), b"synced");
        match resp? {
            Response::FleetLog {
                fleet,
                profile_head,
                schedules,
                updates,
                ..
            } => {
                self.merge_schedule_sync(schedules);
                self.merge_updates(updates, m.id.parse().ok().as_ref());
                if self.is_from_control_plane(m) {
                    self.cp_profile_head(profile_head, m.clone());
                }
                self.merge_fleet(&Fleet::from_json(&fleet)?)
            }
            Response::Error { message } => anyhow::bail!(message),
            other => anyhow::bail!("unexpected reply {other:?}"),
        }
    }

    /// Every machine of the fleet but this one.
    pub(super) fn other_machines(&self) -> Vec<MachineInfo> {
        let me = self.identity.public();
        self.fleet
            .lock()
            .unwrap()
            .members()
            .machines
            .into_iter()
            .filter(|(k, _)| *k != me)
            .map(|(k, (name, relay))| MachineInfo {
                id: k.to_string(),
                name,
                relay,
            })
            .collect()
    }

    pub(super) fn machine_info(&self) -> MachineInfo {
        MachineInfo {
            id: self.identity.public().to_string(),
            name: self.name(),
            relay: home_relay(&self.endpoint),
        }
    }

    /// The control plane admits a device key, as its sign-in screen shows
    /// it (`gateway`: as a sign-in gateway too): every machine of the fleet
    /// then serves it. Only the control plane signs a device in: a worker
    /// says where to do it instead.
    pub(super) fn add_client(
        &self,
        key: &str,
        name: &str,
        gateway: bool,
    ) -> anyhow::Result<Response> {
        let device: PublicKey = key
            .parse()
            .map_err(|_| anyhow::anyhow!("{key:?} is not a device key"))?;
        if !self.is_control_plane() {
            let cp = self.control_plane().map_or_else(|| "?".into(), |m| m.name);
            anyhow::bail!(
                "only the fleet's control plane {cp} lets a device in: there, run dine device add {key}{}, or let it in from the app (Add a device)",
                if gateway { " --gateway" } else { "" }
            );
        }
        let name: String = name.chars().filter(|c| !c.is_control()).take(64).collect();
        {
            let mut f = self.fleet.lock().unwrap();
            if !f.is_client(&device) {
                f.add_client(&self.identity, device, &name, now())?;
            }
            if gateway {
                f.mark_gateway(&self.identity, device)?;
            }
        }
        self.save_fleet()?;
        tracing::info!(
            "admitted device {device} ({name}){}",
            if gateway { " as a sign-in gateway" } else { "" }
        );
        Ok(Response::Ok)
    }

    /// Adds a device to the fleet (`dine device add`, or a pairing) on the
    /// control plane, and tells every other machine at once: a device
    /// reaches them, and a grant it signs is checked, right after.
    pub(super) async fn admit_device(
        self: &Arc<Self>,
        key: &str,
        name: &str,
        gateway: bool,
    ) -> anyhow::Result<Response> {
        let r = self.add_client(key, name, gateway)?;
        for m in self.other_machines() {
            let push =
                tokio::time::timeout(std::time::Duration::from_secs(20), self.push_fleet(&m));
            match push.await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => tracing::debug!("telling {} of {key}: {e:#}", m.name),
                Err(_) => tracing::debug!("telling {} of {key}: no answer", m.name),
            }
        }
        Ok(r)
    }

    /// This machine's LAN gateway key, with `--lan-open`.
    pub(super) fn gateway_key(&self) -> Option<PublicKey> {
        self.gateway.as_ref().map(|g| g.public())
    }

    pub(super) fn web_config(&self) -> Response {
        // The fleet lists the control plane first, the one machine that
        // lets a device in, so a new device signs in there.
        let (mut machines, control_plane) = match self.fleet_info() {
            Response::Fleet {
                machines,
                control_plane,
                ..
            } => (machines, control_plane),
            _ => (vec![self.machine_info()], None),
        };
        machines.sort_by_key(|m| Some(&m.id) != control_plane.as_ref());
        let relay = self.fleet_relay();
        Response::WebConfig {
            machines,
            relay,
            control_plane,
        }
    }

    /// `dine lan-app [on|off]`.
    pub(super) async fn lan_app(self: &Arc<Self>, on: Option<bool>) -> anyhow::Result<Response> {
        let url = match on {
            None => self.lan_app.url(),
            Some(true) if !crate::app::built_in() => anyhow::bail!(
                "this dine binary was built without the web app; run scripts/build-web.sh and rebuild"
            ),
            Some(on) => {
                let url = self.lan_app.set(on, self.lan_app_config()).await?;
                match &url {
                    Some(u) => tracing::warn!(
                        "serving the web app for this network at {u} (dine lan-app on)"
                    ),
                    None => tracing::info!(
                        "no longer serving the web app for this network (dine lan-app off)"
                    ),
                }
                url
            }
        };
        Ok(Response::LanApp { url })
    }

    /// What `dine web-config` prints, for the app served on this machine's
    /// private address: made fresh for each request, so a machine added
    /// later is in it.
    pub(super) fn lan_app_config(self: &Arc<Self>) -> crate::lan_app::Config {
        let d = Arc::downgrade(self);
        Arc::new(move || {
            let mut json = crate::app::FleetConfig::new();
            if let Some(Response::WebConfig {
                machines, relay, ..
            }) = d.upgrade().map(|d| d.web_config())
            {
                json.insert(
                    "machines".into(),
                    serde_json::to_value(machines).unwrap_or_default(),
                );
                if let Some(r) = relay {
                    json.insert("relay".into(), r.into());
                }
            }
            json
        })
    }

    /// Invites carry the relay URL, which exists only once the
    /// endpoint has reached a relay.
    async fn wait_online(&self) -> anyhow::Result<()> {
        tokio::time::timeout(Duration::from_secs(20), self.endpoint.online())
            .await
            .map_err(|_| {
                anyhow::anyhow!("cannot reach a relay; check this machine's internet connection")
            })
    }

    pub(super) fn fleet_info(&self) -> Response {
        let members = self.fleet.lock().unwrap().members();
        let me = self.identity.public();
        let machines = members
            .machines_from(&me)
            .into_iter()
            .map(|(k, (name, relay))| {
                if k == me {
                    self.machine_info()
                } else {
                    MachineInfo {
                        id: k.to_string(),
                        name,
                        relay,
                    }
                }
            })
            .collect();
        let clients = members
            .clients
            .into_iter()
            .map(|(k, name)| ClientInfo {
                id: k.to_string(),
                name,
            })
            .collect();
        // Each read in a statement of its own: both take the fleet lock.
        let relay = self.fleet_relay();
        let control_plane = self
            .fleet
            .lock()
            .unwrap()
            .control_plane()
            .map(|k| k.to_string());
        Response::Fleet {
            machines,
            clients,
            relay,
            control_plane,
        }
    }

    /// Removes a key from the fleet, with every key only it vouched for and
    /// every preview grant those keys made. Open connections close now.
    pub(super) fn revoke(&self, id: &str, by_owner: bool) -> anyhow::Result<Response> {
        let key: PublicKey = id
            .parse()
            .map_err(|_| anyhow::anyhow!("{id:?} is not a key"))?;
        // A device may remove devices, but removing a machine (and all
        // it vouched for) takes the owner at a machine.
        if !by_owner && self.is_machine(&key) {
            anyhow::bail!(
                "only the owner can remove a machine: run dine revoke on one of the machines"
            );
        }
        let dropped = {
            let mut f = self.fleet.lock().unwrap();
            let mut dropped = f.would_drop(&key);
            f.revoke(&self.identity, key, now())?;
            if !dropped.contains(&key) {
                dropped.push(key);
            }
            dropped
        };
        self.save_fleet()?;
        let previews: Vec<PublicKey> = {
            let mut grants = self.grants.lock().unwrap();
            let gone: Vec<PublicKey> = grants
                .iter()
                .filter(|(_, _, by)| by.is_some_and(|b| dropped.contains(&b)))
                .map(|(k, _, _)| *k)
                .collect();
            grants.retain(|(k, _, _)| !gone.contains(k));
            gone
        };
        self.prune_lan(|k| !dropped.contains(k));
        self.save_grants()?;
        {
            let mut conns = self.connections.lock().unwrap();
            for k in dropped.iter().chain(previews.iter()) {
                for c in conns.remove(k).unwrap_or_default() {
                    c.close(2u32.into(), b"revoked");
                }
            }
        }
        // Devices the revoked one let in go too (`crate::paired`).
        self.enforce_membership();
        Ok(Response::Ok)
    }

    pub(super) fn grant_preview(
        &self,
        workspace: WorkspaceId,
        port: u16,
        key: &str,
        ttl: Option<u64>,
        issuer: Option<PublicKey>,
        person: Option<String>,
    ) -> anyhow::Result<Response> {
        self.require(&workspace)?;
        let key: PublicKey = key
            .parse()
            .map_err(|_| anyhow::anyhow!("{key:?} is not a key"))?;
        let expires = now() + ttl.unwrap_or(MAX_GRANT_SECS).min(MAX_GRANT_SECS);
        self.grants.lock().unwrap().push((
            key,
            Grant {
                workspace,
                port,
                expires,
                person,
            },
            issuer,
        ));
        self.save_grants()?;
        Ok(Response::Granted { expires })
    }

    pub fn grants_for(&self, k: &PublicKey) -> Vec<Grant> {
        let now = now();
        self.grants
            .lock()
            .unwrap()
            .iter()
            .filter(|(key, g, _)| key == k && g.expires > now)
            .filter(|(_, g, _)| {
                g.person
                    .as_deref()
                    .is_none_or(|e| self.may_preview(e, &g.workspace))
            })
            .map(|(_, g, _)| g.clone())
            .collect()
    }

    pub(super) fn save_grants(&self) -> anyhow::Result<()> {
        let now = now();
        let mut grants = self.grants.lock().unwrap();
        grants.retain(|(_, g, _)| g.expires > now);
        let list: Vec<(String, Grant, Option<String>)> = grants
            .iter()
            .map(|(k, g, by)| (k.to_string(), g.clone(), by.map(|b| b.to_string())))
            .collect();
        Ok(write_private(
            &self.grants_path,
            &serde_json::to_vec(&list)?,
        )?)
    }

    /// Stores a credential. A signed-in person's is kept under their own
    /// prefix, so it replaces only their own of that name. With
    /// `keep_value`, the value already stored under that name is kept.
    pub(super) async fn cred_add(
        &self,
        mut c: Credential,
        keep_value: bool,
        p: &Principal,
    ) -> anyhow::Result<Response> {
        let scope = self.scope_of(p);
        let shown = c.name.clone();
        c.name = scope.stored_name(&c.name).map_err(|e| anyhow::anyhow!(e))?;
        // Sending a stored value to other hosts, or in other headers, gives
        // it a new destination: whoever does it gives the value again,
        // unless they are the owner at the control plane. A stolen device
        // cannot copy a secret out to a host of its own.
        if keep_value
            && *p != Principal::Owner
            && let Some(stored) = self.vault.list()?.into_iter().find(|s| s.name == c.name)
        {
            let set = |v: &[String]| -> BTreeSet<String> {
                v.iter().map(|h| h.to_ascii_lowercase()).collect()
            };
            if set(&stored.hosts) != set(&c.hosts) || set(&stored.headers) != set(&c.headers) {
                anyhow::bail!(
                    "{shown} would go to other hosts or headers: give its value again to change where it goes (or, as the owner, run dine cred add on the control plane)"
                );
            }
        }
        if keep_value {
            self.vault
                .add_keeping_value(c.clone())
                .map_err(|e| match e {
                    crate::vault::VaultError::Missing(_) => {
                        anyhow::anyhow!("no credential named {shown} to keep the value of")
                    }
                    e => e.into(),
                })?;
        } else {
            self.vault.add(c.clone())?;
        }
        // A new token may see other repositories, and running sandboxes
        // holding it send it from now on; the list read back after storing
        // says whose it is.
        self.revalued(&c.name).await;
        Ok(Response::Ok)
    }

    /// Asks the service again whose credential `name` is: only one `p` may see.
    pub(super) async fn cred_check(&self, name: &str, p: &Principal) -> anyhow::Result<Response> {
        if !self.scope_of(p).sees(name) {
            anyhow::bail!("no credential named {name}");
        }
        if !self.vault.list()?.iter().any(|c| c.name == name) {
            anyhow::bail!("no credential named {name}");
        }
        self.check_identity(name).await;
        Ok(Response::Ok)
    }

    /// Finds out whose credential `name` is with its real value, and records
    /// it with the credential. What an unanswered check cannot say is kept
    /// from the check before.
    pub(super) async fn check_identity(&self, name: &str) {
        let Some(c) = self
            .vault
            .list()
            .ok()
            .and_then(|l| l.into_iter().find(|c| c.name == name))
        else {
            return;
        };
        // OAuth refreshes say whether it works; an SSH key has no account to ask.
        if c.oauth.is_some() || c.brokered() {
            return;
        }
        let found = self.identities.check(&c, now()).await;
        let found = crate::identity::merged(c.identity.as_ref(), found);
        if let Err(e) = self.vault.set_identity(&c.name, &c.value, found) {
            tracing::warn!("recording whose {} is: {e}", c.name);
        }
    }

    /// Checks every credential when dined starts (a new dine may check
    /// differently), then hourly each one not checked in the last
    /// `IDENTITY_EVERY`, so a revoked or expired token shows as one without
    /// anyone asking.
    pub(super) async fn identity_loop(self: std::sync::Arc<Self>) {
        let mut every = 0;
        loop {
            let due: Vec<String> = self
                .vault
                .list()
                .unwrap_or_default()
                .into_iter()
                // An OAuth credential's access token changes every hour; its
                // refreshes say whether it still works.
                .filter(|c| c.oauth.is_none() && !c.brokered())
                .filter(|c| {
                    c.identity
                        .as_ref()
                        .is_none_or(|i| now().saturating_sub(i.checked) >= every)
                })
                .map(|c| c.name)
                .collect();
            for name in due {
                self.check_identity(&name).await;
            }
            every = IDENTITY_EVERY;
            tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
        }
    }

    /// The credentials `p` may see: never the values, and only its own.
    pub(super) fn cred_list(&self, p: &Principal) -> anyhow::Result<Response> {
        let scope = self.scope_of(p);
        let credentials = self
            .vault
            .list()?
            .into_iter()
            .filter(|c| scope.sees(&c.name) || self.orphaned(p, &c.name))
            .map(|c| self.cred_info(c, &scope))
            .collect();
        Ok(Response::Credentials { credentials })
    }

    /// What `scope` sees of credential `c`: never a value or token.
    pub(super) fn cred_info(&self, c: Credential, scope: &crate::scope::Scope) -> CredentialInfo {
        // Only the names of its secrets.
        let plugin_info = c
            .plugin
            .as_ref()
            .map(|p| dine_proto::cred_plugin::CredInfo {
                plugin: p.plugin.clone(),
                fields: p.fields.clone(),
                secrets: c
                    .plugin_secrets()
                    .map(|s| s.into_keys().collect())
                    .unwrap_or_default(),
            });
        CredentialInfo {
            added: self.vault.added(&c.name),
            grant_by_default: c.granted_by_default(),
            name: scope.shown(&c.name),
            connection: super::connectors::connection_info(&c),
            label: match &c.connection {
                Some(conn) => conn.label.clone(),
                None => c.label.clone(),
            },
            id: c.name,
            tags: c.tags,
            kube: c.kube.as_ref().map(|k| dine_proto::kube::KubeInfo {
                context: k.context.clone(),
                server: k.server.clone(),
                auth: match (&k.client_cert, &k.cloud) {
                    (Some(_), _) => "client certificate".into(),
                    (None, Some(c)) => format!(
                        "token made from {} ({})",
                        scope.shown(&c.account),
                        match c.login {
                            crate::kubeconfig::CloudLogin::Eks { .. } => "EKS",
                            crate::kubeconfig::CloudLogin::Gke => "GKE",
                            crate::kubeconfig::CloudLogin::Aks { .. } => "AKS",
                        }
                    ),
                    (None, None) => "token".into(),
                },
                namespace: k.namespace.clone(),
                namespaces: k.namespaces.clone(),
                read_only: k.read_only,
            }),
            cloud: c.cloud.clone(),
            db: c.db.as_ref().map(|d| dine_proto::db::DbInfo {
                engine: d.engine.clone(),
                host: d.host.clone(),
                port: d.port,
                database: d.database.clone(),
                user: d.user.clone(),
                network: d.network.clone(),
                sslmode: sslmode_name(d.sslmode).into(),
                tls_name: d.tls_name.clone(),
                ca: d.ca.is_some(),
                read_only: d.read_only,
                statement_timeout_ms: d.statement_timeout_ms,
            }),
            plugin: plugin_info,
            ssh: c.ssh.map(|k| dine_proto::ssh::SshKeyInfo {
                fingerprint: crate::ssh_key::PrivateKey::from_value(&c.value)
                    .map(|p| p.fingerprint())
                    .unwrap_or_default(),
                label: k.label,
                public: k.public,
                hosts: k.hosts,
                known_hosts: k.known_hosts,
            }),
            env: c.env,
            hosts: c.hosts,
            headers: c.headers,
            identity: c.identity,
            oauth: c.oauth.map(|o| dine_proto::OauthInfo {
                scopes: o.scopes,
                expires: o.expires,
                renewed: o.renewed,
                error: o.error,
                refused: o.refused,
            }),
        }
    }

    /// The repositories the GitHub credential `id` (default: the one named
    /// "github") can see, asked of GitHub with the stored token; with
    /// `name`, only that one.
    pub(super) async fn github_repos(
        &self,
        id: Option<&str>,
        refresh: bool,
        name: Option<&str>,
        p: &Principal,
    ) -> anyhow::Result<Response> {
        let scope = self.scope_of(p);
        let cred = self
            .vault
            .list()?
            .into_iter()
            .filter(|c| scope.sees(&c.name))
            .find(|c| match id {
                Some(id) => c.name == id,
                None => scope.shown(&c.name) == "github",
            })
            .filter(|c| c.hosts.iter().any(|h| h == "api.github.com"))
            .ok_or_else(|| anyhow::anyhow!("no GitHub credential is stored"))?;
        let fetch = self.repo_fetch(&cred);
        if let Some(name) = name {
            let repo = self.repo_lists.lookup(&cred.name, fetch, name).await?;
            return Ok(Response::Repos {
                repos: vec![repo],
                loading: false,
            });
        }
        let answer = self
            .repo_lists
            .list(&cred.name, fetch, refresh, super::now_ms())
            .await?;
        Ok(Response::Repos {
            repos: answer.repos,
            loading: answer.loading,
        })
    }

    /// The action `text` asks for, proposed by a model this machine has
    /// (`intent::backend`), with only the credentials `p` may see. Each
    /// step goes to `step` as it happens; the answer is the last frame.
    pub(super) async fn propose(
        &self,
        text: &str,
        catalog: &dine_proto::ProposeCatalog,
        p: &Principal,
        mut step: impl FnMut(dine_proto::ProposeStep),
    ) -> anyhow::Result<Response> {
        let scope = self.scope_of(p);
        let creds: Vec<Credential> = self
            .vault
            .list()?
            .into_iter()
            .filter(|c| scope.sees(&c.name))
            .collect();
        let Some(b) = crate::intent::backend(&self.machine_settings(), &creds) else {
            return Ok(Response::Error {
                message: "no model to ask: set a Pi default model in Settings > Machines, or store a Claude credential".into(),
            });
        };
        step(dine_proto::ProposeStep::Asking {
            model: b.name(),
            machine: self.name(),
        });
        Ok(
            match crate::intent::propose(&b, text, catalog, step).await {
                Ok(action) => Response::Proposal {
                    action,
                    model: b.name(),
                },
                Err(message) => Response::Error { message },
            },
        )
    }

    /// A streamed `Propose` (`api::serve`): each step as a frame as it
    /// happens, then the answer. A worker relays the control plane's
    /// frames. The ask stops when the asker hangs up (its side of the
    /// stream ends), so a model is not kept busy for nobody.
    pub async fn propose_stream(
        self: &Arc<Self>,
        s: impl crate::client::Stream,
        text: String,
        catalog: dine_proto::ProposeCatalog,
        p: &Principal,
    ) -> anyhow::Result<()> {
        use tokio::io::AsyncReadExt;
        let (mut r, mut w) = tokio::io::split(s);
        let hung_up = async move {
            let mut buf = [0u8; 256];
            while let Ok(n) = r.read(&mut buf).await
                && n > 0
            {}
        };
        let asked = async {
            if !self.is_control_plane() {
                return self.propose_from_cp(&mut w, text, catalog, p).await;
            }
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let answer = self.propose(&text, &catalog, p, |step| {
                let _ = tx.send(step);
            });
            tokio::pin!(answer);
            let last = loop {
                tokio::select! {
                    biased;
                    Some(step) = rx.recv() => {
                        crate::wire::write_frame(&mut w, &Response::ProposeStep { step }).await?;
                    }
                    r = &mut answer => break r,
                }
            };
            while let Ok(step) = rx.try_recv() {
                crate::wire::write_frame(&mut w, &Response::ProposeStep { step }).await?;
            }
            let last = last.unwrap_or_else(|e| Response::Error {
                message: format!("{e:#}"),
            });
            crate::wire::write_frame(&mut w, &last).await
        };
        tokio::select! {
            r = asked => r,
            () = hung_up => Ok(()),
        }
    }

    /// The GitHub credentials `p` may see, with the names it knows them by.
    /// What a part of a connection reaches, the connection does too.
    pub(super) fn github_creds(&self, p: &Principal) -> anyhow::Result<Vec<(Credential, String)>> {
        let scope = self.scope_of(p);
        Ok(self
            .vault
            .list()?
            .into_iter()
            .filter(|c| scope.sees(&c.name) && c.hosts.iter().any(|h| h == "api.github.com"))
            .filter(|c| crate::github_limit::part_of(c).is_none())
            .map(|c| {
                let shown = scope.shown(&c.name);
                (c, shown)
            })
            .collect())
    }

    /// The GitHub branches this machine's agents have checked out.
    /// The branches of the sandboxes `p` may see.
    fn agent_heads(&self, p: &Principal) -> BTreeSet<dine_proto::pulls::Head> {
        self.infos_for(p)
            .into_iter()
            .flat_map(|w| {
                w.repos
                    .iter()
                    .filter_map(|(project, repo)| {
                        Some(dine_proto::pulls::Head {
                            repo: repo.clone(),
                            branch: w.branches.get(project)?.clone(),
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    /// Each GitHub account `p` may see, its feed; the agents' branches are this machine's.
    pub(super) async fn github_feeds(
        &self,
        refresh: bool,
        p: &Principal,
    ) -> anyhow::Result<Vec<dine_proto::pulls::Account>> {
        let heads = self.agent_heads(p);
        let now = super::now_ms();
        // Every account at once: a first fetch waits on GitHub.
        let mut asks = tokio::task::JoinSet::new();
        for (i, (c, shown)) in self.github_creds(p)?.into_iter().enumerate() {
            let post = crate::pulls::poster(
                self.github.clone(),
                crate::github_api::Source::PrFeed,
                c.name.clone(),
                c.value.clone(),
            );
            let (pulls, heads) = (self.pulls.clone(), heads.clone());
            asks.spawn(async move {
                (
                    i,
                    pulls.feed(&c.name, &shown, post, heads, refresh, now).await,
                )
            });
        }
        let mut accounts = asks.join_all().await;
        accounts.sort_by_key(|(i, _)| *i);
        Ok(accounts.into_iter().map(|(_, a)| a).collect())
    }

    /// One pull request in full, asked with credential `id`.
    pub(super) async fn github_pull(
        &self,
        id: &str,
        repo: &str,
        number: u64,
        seen: bool,
        p: &Principal,
    ) -> anyhow::Result<Response> {
        let (cred, _) = self
            .github_creds(p)?
            .into_iter()
            .find(|(c, _)| c.name == id)
            .ok_or_else(|| anyhow::anyhow!("no GitHub credential named {id}"))?;
        let post = crate::pulls::poster(
            self.github.clone(),
            crate::github_api::Source::PrDetail,
            cred.name.clone(),
            cred.value,
        );
        let now = super::now_ms();
        let pull = self.pulls.pull(post, repo, number, now).await?;
        if seen {
            self.pulls.seen(&cred.name, repo, number, now);
        }
        Ok(Response::GithubPull {
            pull: Box::new(pull),
        })
    }

    /// How GitHub credential `c`'s repository list is asked for: a GitHub
    /// App installation's token lists the repositories it was installed on.
    fn repo_fetch(&self, c: &Credential) -> crate::github::Fetch {
        let fetch = crate::github::fetcher(self.github.clone(), c.name.clone(), c.value.clone());
        match c
            .oauth
            .as_ref()
            .is_some_and(|o| o.github_installation.is_some())
        {
            true => crate::github::for_installation(fetch),
            false => fetch,
        }
    }

    /// Where the GitHub tokens' limits went, as far as `p` may see: dined's
    /// own calls in the last hour, each sandbox's from the network audit
    /// log, and each GitHub credential's limits now (free to ask).
    pub(super) async fn github_usage(&self, p: &Principal) -> anyhow::Result<Response> {
        use dine_proto::github_usage::{Bucket, DineCalls, Limit, Usage};
        let scope = self.scope_of(p);
        let dine = self
            .github
            .usage()
            .into_iter()
            .filter(|u| u.credential == "anonymous" || scope.sees(&u.credential))
            .map(|u| DineCalls {
                credential: match u.credential.as_str() {
                    "anonymous" => u.credential.clone(),
                    c => scope.shown(c),
                },
                source: u.source,
                calls: u.calls,
                not_modified: u.not_modified,
                held: u.held,
            })
            .collect();
        let seen: BTreeSet<String> = self.infos_for(p).iter().map(|w| w.id.to_string()).collect();
        let dir = self.data_dir.join(crate::netlog::DIR);
        let since = super::now_ms().saturating_sub(3600 * 1000);
        let mut sandboxes =
            tokio::task::spawn_blocking(move || crate::github_api::sandbox_calls(&dir, since))
                .await?;
        sandboxes.retain(|s| seen.contains(&s.sandbox));
        let mut asks = tokio::task::JoinSet::new();
        for (i, (c, shown)) in self.github_creds(p)?.into_iter().enumerate() {
            let gh = self.github.clone();
            asks.spawn(async move {
                let bucket = |v: &serde_json::Value| {
                    Some(Bucket {
                        limit: v["limit"].as_u64()?,
                        remaining: v["remaining"].as_u64()?,
                        used: v["used"].as_u64()?,
                        reset: v["reset"].as_u64()?,
                    })
                };
                let limit = match gh.rate_limit(&c.name, &c.value).await {
                    Ok(r) => Limit {
                        credential: shown,
                        core: bucket(&r["core"]),
                        graphql: bucket(&r["graphql"]),
                        error: None,
                    },
                    Err(e) => Limit {
                        credential: shown,
                        error: Some(e.to_string()),
                        ..Limit::default()
                    },
                };
                (i, limit)
            });
        }
        let mut limits = asks.join_all().await;
        limits.sort_by_key(|(i, _)| *i);
        Ok(Response::GithubUsage {
            usage: Usage {
                machine: self.name(),
                dine,
                sandboxes,
                limits: limits.into_iter().map(|(_, l)| l).collect(),
            },
        })
    }

    /// Starts fetching the repository list of `c`, when it is a GitHub
    /// credential whose list is unknown or stale.
    pub(super) fn warm_repos(&self, c: &Credential) {
        if !c.hosts.iter().any(|h| h == "api.github.com") {
            return;
        }
        self.repo_lists
            .warm(&c.name, self.repo_fetch(c), super::now_ms());
    }

    /// Deletes a credential no sandbox holds, on any machine of the fleet:
    /// a grant left without its credential could otherwise take a
    /// different one added later under the same name (docs/design/grants.md).
    /// A connection's token is revoked at its provider first, so a deleted
    /// one no longer works.
    pub(super) async fn cred_remove(&self, name: &str, p: &Principal) -> anyhow::Result<Response> {
        if !self.scope_of(p).sees(name) && !self.orphaned(p, name) {
            anyhow::bail!("no credential named {name}");
        }
        // No part of a GitHub App connection is made, and none is renewed,
        // while it goes: one made meanwhile would stay without it.
        let app = |l: &[Credential]| {
            l.iter()
                .any(|c| c.name == name && crate::github_limit::is_app(c))
        };
        let still = match app(&self.vault.list()?) {
            true => Some((
                self.github_parting.lock().await,
                self.oauth_refreshing.lock().await,
            )),
            false => None,
        };
        let stored = self.vault.list()?;
        // A GitHub App connection goes with the parts of it agents had.
        let gone: Vec<&Credential> = stored
            .iter()
            .filter(|c| c.name == name)
            .chain(crate::github_limit::parts_of(&stored, name))
            .collect();
        let mut users: Vec<String> = self
            .workspaces
            .lock()
            .unwrap()
            .values()
            .filter(|w| w.holds(name) || gone.iter().any(|c| w.holds(&c.name)))
            .map(|w| w.id.to_string())
            .collect();
        users.extend(self.ledger_holders(name)?);
        for c in gone.iter().filter(|c| c.name != name) {
            users.extend(self.ledger_holders(&c.name)?);
        }
        if !users.is_empty() {
            anyhow::bail!(
                "{name} is granted to {}; revoke it there first",
                users.join(", ")
            );
        }
        // Another provider may refuse, and then nothing is removed. GitHub
        // App tokens go after their connection, with nobody waiting: no
        // more are made once it is gone.
        if still.is_none() {
            for c in &gone {
                self.revoke_connection(c).await?;
            }
        }
        for c in gone.iter().filter(|c| c.name != name) {
            self.vault.remove(&c.name)?;
        }
        self.vault.remove(name)?;
        self.repo_lists.forget(name);
        self.pulls.forget(name);
        if still.is_some() {
            drop(still);
            for c in &gone {
                self.revoke_connection(c).await?;
            }
        }
        Ok(Response::Ok)
    }

    /// Sets whether new agents get `name` by default: only a credential `p` may see.
    pub(super) fn cred_default(
        &self,
        name: &str,
        on: bool,
        p: &Principal,
    ) -> anyhow::Result<Response> {
        if !self.scope_of(p).sees(name) {
            anyhow::bail!("no credential named {name}");
        }
        if on
            && self
                .vault
                .list()?
                .iter()
                .any(|c| c.name == name && c.ask_only())
        {
            anyhow::bail!(
                "{name} is granted only with approval, never by default: grant it to a sandbox with dine cred grant SANDBOX {name} --ask"
            );
        }
        self.vault.set_default(name, on)?;
        Ok(Response::Ok)
    }

    /// Names credential `name` as its person likes ("aws-personal").
    pub(super) fn cred_rename(
        &self,
        name: &str,
        label: Option<String>,
        p: &Principal,
    ) -> anyhow::Result<Response> {
        if !self.scope_of(p).sees(name) {
            anyhow::bail!("no credential named {name}");
        }
        let label = dine_proto::cred_label(label).map_err(anyhow::Error::msg)?;
        match self.vault.set_label(name, label) {
            Err(crate::vault::VaultError::Missing(_)) => {
                anyhow::bail!("no credential named {name}")
            }
            r => r?,
        }
        Ok(Response::Ok)
    }

    pub(super) async fn cred_set_value(
        &self,
        name: &str,
        value: &str,
        p: &Principal,
    ) -> anyhow::Result<Response> {
        if !self.scope_of(p).sees(name) {
            anyhow::bail!("no credential named {name}");
        }
        match self.vault.set_value(name, value.trim()) {
            Err(crate::vault::VaultError::Missing(_)) => {
                anyhow::bail!("no credential named {name}")
            }
            r => r?,
        }
        self.revalued(name).await;
        Ok(Response::Ok)
    }

    /// After credential `name` got a new value: what was learned with the
    /// old one is forgotten, this machine's running sandboxes holding it
    /// swap in the new one live (workers' do when told, `creds_changed`),
    /// and whose it is is asked again.
    async fn revalued(&self, name: &str) {
        self.repo_lists.forget(name);
        self.pulls.forget(name);
        let Some(c) = self
            .vault
            .list()
            .ok()
            .and_then(|l| l.into_iter().find(|c| c.name == name))
        else {
            return;
        };
        self.warm_repos(&c);
        let holders: Vec<crate::model::Workspace> = self
            .workspaces
            .lock()
            .unwrap()
            .values()
            .filter(|w| matches!(w.state, dine_proto::SandboxState::Running))
            .filter(|w| w.policy.credentials.iter().any(|n| n == name))
            .cloned()
            .collect();
        for w in &holders {
            self.give_value(w, &c).await;
        }
        self.check_identity(name).await;
    }

    pub(super) fn cred_tags(
        &self,
        name: &str,
        tags: &[String],
        p: &Principal,
    ) -> anyhow::Result<Response> {
        if !self.scope_of(p).sees(name) {
            anyhow::bail!("no credential named {name}");
        }
        let tags = dine_proto::cred_tags(tags).map_err(anyhow::Error::msg)?;
        self.vault.set_tags(name, tags)?;
        Ok(Response::Ok)
    }

    /// Stores an SSH key: the private key file given, opened with its
    /// passphrase, or a new one. A signed-in person's is kept under their
    /// own prefix. An existing credential of that name is never replaced.
    pub(super) fn ssh_key_add(
        &self,
        name: &str,
        label: &str,
        private_key: Option<&str>,
        passphrase: Option<&str>,
        hosts: &[String],
        p: &Principal,
    ) -> anyhow::Result<Response> {
        let scope = self.scope_of(p);
        let stored = scope.stored_name(name).map_err(|e| anyhow::anyhow!(e))?;
        if self.vault.list()?.iter().any(|c| c.name == stored) {
            anyhow::bail!(
                "a credential named {name} exists already; pick another name or remove it first"
            );
        }
        let hosts = dine_proto::ssh::ssh_hosts(hosts).map_err(anyhow::Error::msg)?;
        let key = match private_key {
            Some(text) => crate::ssh_key::PrivateKey::from_openssh(text, passphrase)?,
            None => crate::ssh_key::PrivateKey::generate(),
        };
        let label = [label.trim(), key.comment().trim(), name]
            .into_iter()
            .find(|l| !l.is_empty())
            .unwrap_or(name)
            .chars()
            .filter(|c| !c.is_control())
            .take(80)
            .collect::<String>();
        self.vault.add(Credential {
            name: stored.clone(),
            env: crate::vault::SSH_ENV.into(),
            value: key.to_value(),
            grant_by_default: Some(false),
            ssh: Some(crate::vault::SshKey {
                public: key.public_line(&label),
                label,
                hosts,
                known_hosts: Vec::new(),
            }),
            ..Default::default()
        })?;
        let c = self
            .vault
            .list()?
            .into_iter()
            .find(|c| c.name == stored)
            .ok_or_else(|| anyhow::anyhow!("the key was not kept"))?;
        Ok(Response::SshKey {
            key: Box::new(self.cred_info(c, &scope)),
        })
    }

    /// `KubeAdd`, whose fields `a` holds.
    pub(super) fn kube_add(&self, a: KubeAdd<'_>, p: &Principal) -> anyhow::Result<Response> {
        let KubeAdd {
            name,
            kubeconfig,
            context,
            namespaces,
            read_only,
            cloud,
        } = a;
        // dined reads no files a kubeconfig names: the CLI inlines them.
        let k = crate::kubeconfig::parse(kubeconfig, context, None).map_err(anyhow::Error::msg)?;
        let namespaces = dine_proto::kube::namespaces(namespaces).map_err(anyhow::Error::msg)?;
        let name = match name {
            Some(n) => n.to_owned(),
            None => kube_name(&k.name),
        };
        let scope = self.scope_of(p);
        let stored = scope.stored_name(&name).map_err(|e| anyhow::anyhow!(e))?;
        if self.vault.list()?.iter().any(|c| c.name == stored) {
            anyhow::bail!(
                "a credential named {name} exists already; pick another name with --name or remove it first"
            );
        }
        let mut cloud_login = None;
        let (value, client_cert) = match k.auth {
            crate::kubeconfig::KubeAuth::Token(t) => (t, None),
            crate::kubeconfig::KubeAuth::ClientCert { cert_pem, key_pem } => (
                data_encoding::BASE64.encode(key_pem.as_bytes()),
                Some(cert_pem),
            ),
            // No secret of its own: the control plane makes its token.
            crate::kubeconfig::KubeAuth::Cloud(login) => {
                let account = self.kube_cloud_account(&login, cloud, &scope)?;
                cloud_login = Some(crate::vault::KubeCloud { login, account });
                ("cloud".to_owned(), None)
            }
        };
        let c = Credential {
            name: stored.clone(),
            env: crate::vault::KUBE_ENV.into(),
            value,
            grant_by_default: Some(false),
            kube: Some(crate::vault::KubeCluster {
                context: k.name,
                server: k.server,
                ca: k.ca,
                client_cert,
                namespace: k.namespace,
                namespaces,
                read_only,
                cloud: cloud_login,
            }),
            ..Default::default()
        };
        // Checked here first so a bad cluster names its problem.
        if c.kube.as_ref().is_some_and(|k| k.cloud.is_none()) && c.kube_upstream().is_none() {
            anyhow::bail!("the client key is not text");
        }
        self.vault.add(c).map_err(|e| match e {
            crate::vault::VaultError::BadValue => anyhow::anyhow!(
                "dine cannot keep this cluster: its server, CA, certificate or token is not one it takes"
            ),
            e => e.into(),
        })?;
        let c = self
            .vault
            .list()?
            .into_iter()
            .find(|c| c.name == stored)
            .ok_or_else(|| anyhow::anyhow!("the cluster was not kept"))?;
        Ok(Response::Credentials {
            credentials: vec![self.cred_info(c, &scope)],
        })
    }

    /// Stores a database credential, read-only unless asked otherwise.
    pub(super) fn db_add(&self, req: Request, p: &Principal) -> anyhow::Result<Response> {
        let Request::DbAdd {
            name,
            engine,
            host,
            port,
            database,
            user,
            password,
            network,
            sslmode,
            tls_name,
            ca,
            read_only,
            statement_timeout_ms,
            tags,
        } = req
        else {
            unreachable!("only DbAdd comes here")
        };
        let mode = match dine_proto::db::sslmode(&sslmode).map_err(anyhow::Error::msg)? {
            "disable" => crate::pg_proxy::SslMode::Disable,
            "require" => crate::pg_proxy::SslMode::Require,
            _ => crate::pg_proxy::SslMode::VerifyFull,
        };
        let d = crate::vault::Database {
            engine: engine.trim().to_ascii_lowercase(),
            host: host.trim().to_ascii_lowercase(),
            port,
            database,
            user,
            network: network.trim().to_ascii_lowercase(),
            sslmode: mode,
            tls_name: tls_name
                .map(|n| n.trim().to_ascii_lowercase())
                .filter(|n| !n.is_empty()),
            ca: crate::vault::database_ca(&host, ca).map_err(anyhow::Error::msg)?,
            read_only,
            statement_timeout_ms,
        };
        crate::vault::check_database(&d).map_err(anyhow::Error::msg)?;
        let password = password.trim_end_matches(['\n', '\r']).to_owned();
        if password.is_empty() {
            anyhow::bail!("the database password is empty: send it on standard input");
        }
        let tags = dine_proto::cred_tags(&tags).map_err(anyhow::Error::msg)?;
        let scope = self.scope_of(p);
        let stored = scope.stored_name(&name).map_err(|e| anyhow::anyhow!(e))?;
        if self.vault.list()?.iter().any(|c| c.name == stored) {
            anyhow::bail!(
                "a credential named {name} exists already; pick another name or remove it first"
            );
        }
        let c = Credential {
            name: stored.clone(),
            env: crate::vault::DB_ENV.into(),
            value: password,
            grant_by_default: Some(false),
            tags,
            db: Some(d),
            ..Default::default()
        };
        self.vault.add(c).map_err(|e| match e {
            crate::vault::VaultError::BadValue => anyhow::anyhow!(
                "dine cannot keep this password: at most 4096 characters, with no line break"
            ),
            e => e.into(),
        })?;
        let c = self
            .vault
            .list()?
            .into_iter()
            .find(|c| c.name == stored)
            .ok_or_else(|| anyhow::anyhow!("the database was not kept"))?;
        Ok(Response::Credentials {
            credentials: vec![self.cred_info(c, &scope)],
        })
    }

    pub(super) fn db_guard(
        &self,
        name: &str,
        read_only: bool,
        statement_timeout_ms: Option<u64>,
        p: &Principal,
    ) -> anyhow::Result<Response> {
        if !self.scope_of(p).sees(name) {
            anyhow::bail!("no credential named {name}");
        }
        self.vault
            .set_db_guard(name, read_only, statement_timeout_ms)
            .map_err(|e| match e {
                crate::vault::VaultError::BadValue => {
                    anyhow::anyhow!("the statement timeout must be between 1 ms and a day")
                }
                e => e.into(),
            })?;
        Ok(Response::Ok)
    }

    /// Logs in to database `name` from this machine, which must be on its
    /// network: on a worker the password comes from the control plane, for
    /// this login only.
    pub(super) async fn db_test(&self, name: &str, p: &Principal) -> anyhow::Result<Response> {
        let scope = self.scope_of(p);
        let stored = match scope.sees(name) {
            true => name.to_owned(),
            false => scope.stored_name(name).map_err(|e| anyhow::anyhow!(e))?,
        };
        if !scope.sees(&stored) {
            anyhow::bail!("no credential named {name}");
        }
        let c = match self.is_control_plane() {
            true => self.vault.list()?.into_iter().find(|c| c.name == stored),
            false => super::control::held_from(
                self.ask_cp_ok(&Request::CpCredentials {
                    names: Some(vec![stored.clone()]),
                    workspace: None,
                    proofs: super::grants::current_proof().into_iter().collect(),
                    removed: false,
                    ask: vec![],
                    born: None,
                })
                .await?,
            )?
            .into_iter()
            .find(|c| c.name == stored),
        }
        .ok_or_else(|| anyhow::anyhow!("no credential named {name}"))?;
        let d =
            c.db.as_ref()
                .ok_or_else(|| anyhow::anyhow!("{name} is not a database"))?;
        let here = self.machine_settings().networks;
        if !here.iter().any(|n| n.name == d.network) {
            anyhow::bail!(
                "{name} lives on network {}, and this machine is not on it: test it from a machine on {} (dine machine set --network lists a machine's networks)",
                d.network,
                d.network
            );
        }
        let (up, _) = c.db_upstream().expect("a database");
        let report = crate::pg_proxy::probe(&up)
            .await
            .map_err(|e| anyhow::anyhow!("dine could not log in to {name}: {e}"))?;
        Ok(Response::DbTested { report })
    }

    pub(super) fn cloud_add(
        &self,
        name: Option<&str>,
        spec: &dine_proto::cloud::CloudSpec,
        secret: &str,
        p: &Principal,
    ) -> anyhow::Result<Response> {
        if let Some(why) = spec.problem() {
            anyhow::bail!(why);
        }
        let value = cloud_secret(spec, secret.trim()).map_err(anyhow::Error::msg)?;
        let name = match name {
            Some(n) => n.to_owned(),
            // An Azure id is long: its first part names it well enough. An
            // AWS key without a role is named by its key id's last four
            // characters, never the whole id.
            None => {
                let short = match spec {
                    dine_proto::cloud::CloudSpec::Aws {
                        access_key_id,
                        role_arn: None,
                        ..
                    } => dine_proto::masked(access_key_id).replace('…', ""),
                    dine_proto::cloud::CloudSpec::Azure { .. } => spec
                        .account()
                        .unwrap_or_default()
                        .split('-')
                        .next()
                        .unwrap_or_default()
                        .to_owned(),
                    _ => spec.account().unwrap_or_default(),
                }
                .to_ascii_lowercase();
                format!("{}-{short}", spec.provider())
            }
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .take(40)
            .collect(),
        };
        let scope = self.scope_of(p);
        let stored = scope.stored_name(&name).map_err(|e| anyhow::anyhow!(e))?;
        if self.vault.list()?.iter().any(|c| c.name == stored) {
            anyhow::bail!(
                "a credential named {name} exists already; pick another name with --name or remove it first"
            );
        }
        self.vault.add(Credential {
            name: stored.clone(),
            env: crate::vault::cloud_env(spec).into(),
            value,
            grant_by_default: Some(false),
            cloud: Some(spec.clone()),
            ..Default::default()
        })?;
        let c = self
            .vault
            .list()?
            .into_iter()
            .find(|c| c.name == stored)
            .ok_or_else(|| anyhow::anyhow!("the account was not kept"))?;
        Ok(Response::Credentials {
            credentials: vec![self.cred_info(c, &scope)],
        })
    }

    /// The cloud account a managed cluster logs in through: the one named,
    /// else the only account of its cloud that `scope` sees.
    fn kube_cloud_account(
        &self,
        login: &crate::kubeconfig::CloudLogin,
        named: Option<&str>,
        scope: &crate::scope::Scope,
    ) -> anyhow::Result<String> {
        use crate::kubeconfig::CloudLogin;
        let provider = match login {
            CloudLogin::Eks { .. } => "aws",
            CloudLogin::Gke => "gcp",
            CloudLogin::Aks { .. } => "azure",
        };
        let fits: Vec<String> = self
            .vault
            .list()?
            .into_iter()
            .filter(|c| scope.sees(&c.name))
            .filter(|c| c.cloud.as_ref().is_some_and(|s| s.provider() == provider))
            .filter(|c| named.is_none_or(|n| scope.shown(&c.name) == n || c.name == n))
            .map(|c| c.name)
            .collect();
        match (fits.as_slice(), named) {
            ([one], _) => Ok(one.clone()),
            ([], Some(n)) => anyhow::bail!(
                "{n} is not a {provider} account of yours; add it with dine cloud add {provider}"
            ),
            ([], None) => anyhow::bail!(
                "this cluster logs in through {provider}: add the {provider} account it uses first (dine cloud add {provider}), least privilege"
            ),
            (_, _) => {
                anyhow::bail!("name the {provider} account this cluster logs in through (--cloud)")
            }
        }
    }

    pub(super) fn kube_limits(
        &self,
        name: &str,
        namespaces: &[String],
        read_only: bool,
        p: &Principal,
    ) -> anyhow::Result<Response> {
        if !self.scope_of(p).sees(name) {
            anyhow::bail!("no credential named {name}");
        }
        let namespaces = dine_proto::kube::namespaces(namespaces).map_err(anyhow::Error::msg)?;
        self.vault.set_kube_limits(name, namespaces, read_only)?;
        Ok(Response::Ok)
    }

    /// Refuses a key `p` may not see. A machine of the fleet sees every
    /// key, as it is given every credential its sandboxes hold.
    pub(super) fn ssh_key_visible(&self, name: &str, p: &Principal) -> anyhow::Result<()> {
        if matches!(p, Principal::Machine(_)) || self.scope_of(p).sees(name) {
            return Ok(());
        }
        anyhow::bail!("no credential named {name}")
    }

    /// Whether `p` may pin host keys of `host`:`port` for SSH key `name`. A
    /// machine pins what its sandboxes' first logins read, so only for a
    /// key a sandbox of its holds (the grant ledger) and a host that key
    /// may log in to: a compromised worker cannot pin a host key of its
    /// choosing for anyone else's key.
    pub(super) fn ssh_key_pin_allowed(
        &self,
        name: &str,
        host: &str,
        port: u16,
        p: &Principal,
    ) -> anyhow::Result<()> {
        let Principal::Machine(k) = p else {
            return self.ssh_key_visible(name, p);
        };
        if !self.machine_holds(&k.to_string(), name)? {
            anyhow::bail!("no sandbox on that machine holds {name}");
        }
        let stored = self.vault.list()?.into_iter().find(|c| c.name == name);
        let hosts = stored
            .and_then(|c| c.ssh)
            .map(|s| s.hosts)
            .ok_or_else(|| anyhow::anyhow!("no SSH key named {name}"))?;
        let allowed = hosts
            .iter()
            .filter_map(|h| h.parse::<dine_proto::ssh::SshHost>().ok())
            .any(|h| h.matches_host(host, port));
        if !allowed {
            anyhow::bail!("{name} may not log in to {host}:{port}");
        }
        Ok(())
    }

    pub(super) fn ssh_key_hosts(
        &self,
        name: &str,
        hosts: &[String],
        p: &Principal,
    ) -> anyhow::Result<Response> {
        if !self.scope_of(p).sees(name) {
            anyhow::bail!("no credential named {name}");
        }
        let hosts = dine_proto::ssh::ssh_hosts(hosts).map_err(anyhow::Error::msg)?;
        self.vault.set_ssh_hosts(name, hosts)?;
        Ok(Response::Ok)
    }

    /// A person may set or clear only their own git identity, GitHub
    /// account and terminal typography.
    pub(super) fn check_identity_owner(
        &self,
        change: &dine_proto::profile::ProfileChange,
        p: &Principal,
    ) -> anyhow::Result<()> {
        use dine_proto::profile::{ProfileChange, normalize_email};
        let (ProfileChange::SetIdentity { user, .. }
        | ProfileChange::RemoveIdentity { user }
        | ProfileChange::SetGithub { user, .. }
        | ProfileChange::SetTerminal { user, .. }) = change
        else {
            return Ok(());
        };
        if let Principal::User { email, .. } = p
            && normalize_email(user)? != *email
        {
            anyhow::bail!("you can change only your own settings");
        }
        Ok(())
    }
}

/// Where a machine keeps the handovers it accepted, beside the fleet log.
fn pins_path(fleet: &Path) -> std::path::PathBuf {
    fleet.with_file_name("fleet-pins.json")
}

/// The handovers this machine accepted (`crate::fleet::Pins`), none when
/// there is no file yet.
pub(super) fn load_pins(data: &Path) -> crate::fleet::Pins {
    std::fs::read(pins_path(&data.join("fleet.json")))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub(super) fn load_grants(path: &Path) -> Vec<StoredGrant> {
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    let list: Vec<(String, Grant, Option<String>)> =
        serde_json::from_slice(&bytes).unwrap_or_default();
    list.into_iter()
        .filter_map(|(k, g, by)| Some((k.parse().ok()?, g, by.and_then(|b| b.parse().ok()))))
        .collect()
}

pub(super) fn home_relay(ep: &Endpoint) -> String {
    ep.addr()
        .relay_urls()
        .next()
        .map(|u| u.to_string())
        .unwrap_or_default()
}

/// The name a cluster is kept under by default: `kube-<context>`, in the
/// vault's letters, at most 40.
fn kube_name(context: &str) -> String {
    let mut s = String::from("kube-");
    for c in context.chars().map(|c| c.to_ascii_lowercase()) {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            s.push(c);
        } else if !s.ends_with('-') {
            s.push('-');
        }
    }
    s.truncate(40);
    s.trim_end_matches('-').to_owned()
}

/// An sslmode as libpq names it.
pub(super) fn sslmode_name(m: crate::pg_proxy::SslMode) -> &'static str {
    match m {
        crate::pg_proxy::SslMode::Disable => "disable",
        crate::pg_proxy::SslMode::Require => "require",
        crate::pg_proxy::SslMode::VerifyFull => "verify-full",
    }
}

/// The value a cloud account is kept under, checked against its spec: the
/// AWS secret key, the GCP JSON key (base64, as it spans lines), the Azure
/// client secret.
fn cloud_secret(spec: &dine_proto::cloud::CloudSpec, secret: &str) -> Result<String, String> {
    use dine_proto::cloud::CloudSpec;
    let one_line = |s: &str| !s.is_empty() && s.len() <= 4096 && !s.contains(char::is_control);
    match spec {
        CloudSpec::Aws { .. } if one_line(secret) && secret.len() >= 16 => Ok(secret.to_owned()),
        CloudSpec::Aws { .. } => Err("that is not an AWS secret access key".into()),
        // Its roles were given through dine's own sign-in, and removing it
        // deletes what it names: only Connect Azure makes one.
        CloudSpec::Azure {
            connect: Some(_), ..
        } => Err("an account reached without a secret is made by Connect Azure, not added".into()),
        CloudSpec::Azure { .. } if one_line(secret) => Ok(secret.to_owned()),
        CloudSpec::Azure { .. } => Err("that is not an Azure client secret".into()),
        CloudSpec::Gcp {
            federation: Some(_),
            ..
        } => Err(
            "an account reached without a key is made by Connect Google Cloud, not added".into(),
        ),
        CloudSpec::Gcp {
            project_id,
            client_email,
            ..
        } => {
            let key: serde_json::Value =
                serde_json::from_str(secret).map_err(|_| "the key file is not JSON".to_string())?;
            if key["type"] != "service_account" || !key["private_key"].is_string() {
                return Err(
                    "the key file is not a service account key (type service_account)".into(),
                );
            }
            if key["client_email"] != client_email.as_str()
                || key["project_id"] != project_id.as_str()
            {
                return Err("the key file is for another service account or project".into());
            }
            Ok(data_encoding::BASE64.encode(secret.as_bytes()))
        }
    }
}

/// What `KubeAdd` asks for.
pub(super) struct KubeAdd<'a> {
    pub name: Option<&'a str>,
    pub kubeconfig: &'a str,
    pub context: Option<&'a str>,
    pub namespaces: &'a [String],
    pub read_only: bool,
    pub cloud: Option<&'a str>,
}
