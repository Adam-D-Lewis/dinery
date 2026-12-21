//! The agent profile: one per fleet, kept on every machine and written into
//! every sandbox's agent home. The newest version wins everywhere.
//!
//! The profile lists files by SHA-256; their contents sit in
//! `profile-blobs/`. Contents move only where their hash is missing:
//!
//! - Between machines, every fleet sync carries just the profile's version.
//!   The machine with the older one fetches the list (`ProfileGet`) and
//!   then only the contents it lacks (`ProfileBlob`, in chunks).
//! - Into a sandbox, dined asks dine-guest for the hash of each file it
//!   holds (`profile have`) and sends the list with only the contents that
//!   differ (`profile apply`).
//!
//! With learning on, memory agents write in a sandbox flows back: dined
//! asks dine-guest what changed when an agent goes idle, every few minutes,
//! and just before writing the profile into a sandbox, then takes it in
//! as profile changes. Learning is off unless the owner turns it on: it
//! lets one agent write notes every other agent reads.

use super::{Daemon, now};
use crate::blobs::{Blobs, download};
use crate::client::Client;
use crate::model::Workspace;
use crate::net;
use crate::sandbox::{As, Backend};
use data_encoding::BASE64;
use dine_proto::profile::{
    Delivery, FileRef, Head, Learned, MAX_LEARNED_JSON, Profile, ProfileChange,
};
use dine_proto::{AgentStatus, MachineInfo, Request, Response, SandboxState};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncReadExt;

/// How often running sandboxes are asked for memory, besides when an agent
/// goes idle.
const LEARN_EVERY: Duration = Duration::from_secs(300);
const COLLECT_TIMEOUT: Duration = Duration::from_secs(20);
/// Contents no profile names are kept this long, for an upload whose
/// `PutBlobs` is still on its way.
const KEEP_UNNAMED: Duration = Duration::from_secs(600);

/// `KEEP_UNNAMED`, or `DINE_PROFILE_KEEP_MS` (tests).
fn keep_unnamed() -> Duration {
    std::env::var("DINE_PROFILE_KEEP_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .map_or(KEEP_UNNAMED, Duration::from_millis)
}
/// The most `dine-guest profile have` prints: a path and hash per file.
const MAX_HAVE_JSON: usize = dine_proto::frame::MAX_FRAME;

/// A profile saved before files were named by hash: text in place.
#[derive(Deserialize)]
struct Legacy {
    #[serde(default)]
    git_name: Option<String>,
    #[serde(default)]
    git_email: Option<String>,
    #[serde(default)]
    files: BTreeMap<String, String>,
    #[serde(default)]
    updated: u64,
    #[serde(default)]
    by: String,
    #[serde(default)]
    learn: bool,
}

/// The profile's name among the database's documents.
pub(super) const DOC: &str = "profile";

/// The control plane's profile, from its database; Err when it is there
/// but cannot be read, which is never taken for an empty one.
pub(super) fn from_db(
    db: &crate::state::Db,
    blobs: &crate::blobs::ProfileBlobs,
) -> Result<Profile, ()> {
    let mut p: Profile = match db.doc_get(DOC) {
        Ok(Some(p)) => p,
        Ok(None) => return Ok(Profile::default()),
        Err(e) => {
            tracing::error!(
                "the saved agent profile cannot be read ({e}): nobody signs in through LAN-open and nothing changes it until it is repaired"
            );
            return Err(());
        }
    };
    p.files.retain(|path, f| {
        let kept = blobs.has(&f.sha256);
        if !kept {
            tracing::warn!("the agent profile's {path} has lost its contents; dropping it");
        }
        kept
    });
    Ok(p)
}

/// A profile file from before the control plane, with its contents in
/// `blobs`, for the import.
pub(super) fn load(path: &Path, blobs: &Blobs) -> Profile {
    let Ok(bytes) = std::fs::read(path) else {
        return Profile::default();
    };
    let mut p = match serde_json::from_slice::<Profile>(&bytes) {
        Ok(p) => p,
        Err(_) => match serde_json::from_slice::<Legacy>(&bytes) {
            Ok(old) => migrate(old, blobs),
            Err(e) => {
                tracing::warn!("ignoring the saved agent profile: {e}");
                return Profile::default();
            }
        },
    };
    p.files.retain(|path, f| {
        let kept = blobs.has(&f.sha256);
        if !kept {
            tracing::warn!("the agent profile's {path} has lost its contents; dropping it");
        }
        kept
    });
    match p.validate() {
        Ok(()) => p,
        Err(e) => {
            tracing::warn!("ignoring the saved agent profile: {e}");
            Profile::default()
        }
    }
}

fn migrate(old: Legacy, blobs: &Blobs) -> Profile {
    let mut files = BTreeMap::new();
    for (path, body) in old.files {
        match blobs.put(body.as_bytes()) {
            Ok(f) => {
                files.insert(path, f);
            }
            Err(e) => tracing::warn!("keeping {path} of the agent profile: {e}"),
        }
    }
    Profile {
        git_name: old.git_name,
        git_email: old.git_email,
        files,
        updated: old.updated,
        by: old.by,
        learn: old.learn,
        plugins: Default::default(),
        users: Default::default(),
        identities: Default::default(),
        github: Default::default(),
        pictures: Default::default(),
        terminals: Default::default(),
        notify: Default::default(),
        networks: Default::default(),
        pi_models: None,
        pi_default_model: None,
        ..Default::default()
    }
}

impl Daemon {
    pub(super) fn profile(&self) -> Profile {
        self.profile.lock().unwrap().clone()
    }

    /// Whose stored credentials `p` may see and use here: the fleet's
    /// devices and the local owner also see the one owner person's own.
    pub(super) fn scope_of(&self, p: &crate::authz::Principal) -> crate::scope::Scope {
        crate::scope::Scope::of_in(p, &self.owner_people())
    }

    /// What the fleet's devices see (`Scope::device`).
    pub(super) fn device_scope(&self) -> crate::scope::Scope {
        crate::scope::Scope::device(&self.owner_people())
    }

    fn owner_people(&self) -> Vec<String> {
        self.profile
            .lock()
            .unwrap()
            .users
            .iter()
            .filter(|(_, r)| **r == dine_proto::profile::Role::Owner)
            .map(|(e, _)| e.clone())
            .collect()
    }

    /// Whether the control plane's saved profile could not be read.
    pub(super) fn profile_unreadable(&self) -> bool {
        self.profile_unreadable
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The profile's head to tell workers, none while it cannot be read:
    /// a worker then lets nobody in, as before it hears from the control
    /// plane, instead of taking an empty list for the real one.
    pub(super) fn profile_head_to_share(&self) -> Option<Head> {
        (!self.profile_unreadable()).then(|| self.profile_head())
    }

    /// The profile as `p` is shown it: all of it to another machine, else
    /// only what is theirs and what is shared with them.
    pub(super) fn profile_view(&self, p: &crate::authz::Principal) -> Profile {
        match p {
            crate::authz::Principal::Machine(_) => self.profile(),
            _ => {
                let full = self.profile();
                full.view_for(&full.person_key(p.email().as_deref()))
            }
        }
    }

    pub(super) fn profile_head(&self) -> Head {
        self.profile.lock().unwrap().head()
    }

    /// Sets or clears the asker's own default network, its hosts checked
    /// as a sandbox's are.
    pub(super) fn net_default_set(
        self: &Arc<Self>,
        network: Option<dine_proto::Network>,
        p: &crate::authz::Principal,
    ) -> anyhow::Result<Response> {
        let network = network
            .map(|n| {
                crate::policy::apply(
                    &dine_proto::Policy::default(),
                    &dine_proto::PolicyChange::NetSet { network: n },
                )
                .map(|p| p.network)
            })
            .transpose()?;
        self.profile_update(ProfileChange::SetNetwork {
            subject: super::notify::subject_of(p)?,
            network,
        })
    }

    /// A fleet-wide change, made as the owner.
    pub(super) fn profile_update(
        self: &Arc<Self>,
        change: ProfileChange,
    ) -> anyhow::Result<Response> {
        self.profile_update_by(change, &crate::authz::Principal::Owner)
    }

    /// `change`, made by `p`: a change to files or learning goes to `p`'s
    /// own profile; the answer is the profile as `p` is shown it.
    pub(super) fn profile_update_by(
        self: &Arc<Self>,
        change: ProfileChange,
        asker: &crate::authz::Principal,
    ) -> anyhow::Result<Response> {
        if self.profile_unreadable() {
            anyhow::bail!(
                "the saved agent profile cannot be read (see dined's log), so nothing is written over it until it is repaired"
            );
        }
        self.start_profile_task();
        if !self.is_control_plane() {
            // Changes a worker makes itself (a sign-in picture, learned
            // memory) go to the control plane, which spreads them back.
            let (d, asker2) = (self.clone(), asker.clone());
            tokio::spawn(async move {
                let req = Request::ProfileUpdate { change };
                if let Err(e) = d.to_control_plane(req, &asker2).await {
                    tracing::warn!("passing a profile change to the control plane: {e:#}");
                }
            });
            return Ok(Response::profile(self.profile_view(asker)));
        }
        if let ProfileChange::SetPi {
            models,
            default_model,
        } = &change
        {
            crate::machine::check(dine_proto::MachineSettings {
                pi_models: models.clone(),
                pi_default_model: default_model.clone(),
                ..Default::default()
            })
            .map_err(anyhow::Error::msg)?;
        }
        let change = self.hold_contents(change)?;
        let me = self.identity.public().to_string();
        let who = asker.email();
        let people = matches!(
            change,
            ProfileChange::SetUser { .. } | ProfileChange::RemoveUser { .. }
        );
        self.edit_profile(|p| {
            if let ProfileChange::SetUser { email, .. } = &change {
                super::users::tag_free(&p.users, email)?;
            }
            let key = p.person_key(who.as_deref());
            Ok(Some(p.apply_as(&key, change, now(), &me)?))
        })?;
        // A person no longer an owner takes the devices they let in along.
        if people {
            self.revoke_orphans();
        }
        Ok(Response::profile(self.profile_view(asker)))
    }

    /// Keeps the text a change carries, and checks that contents a change
    /// names are here, describing them as they are rather than as claimed.
    fn hold_contents(&self, change: ProfileChange) -> anyhow::Result<ProfileChange> {
        Ok(match change {
            ProfileChange::PutFiles { files } => {
                for body in files.values() {
                    self.profile_blobs.put(body.as_bytes())?;
                }
                ProfileChange::PutFiles { files }
            }
            ProfileChange::PutBlobs { files } => ProfileChange::PutBlobs {
                files: self.held(files)?,
            },
            ProfileChange::SetPlugins { plugins, files } => ProfileChange::SetPlugins {
                plugins,
                files: self.held(files)?,
            },
            ProfileChange::InShared { owner, inner } => ProfileChange::InShared {
                owner,
                inner: Box::new(self.hold_contents(*inner)?),
            },
            other => other,
        })
    }

    /// `files` as the contents this machine holds are, refusing any it lacks.
    fn held(&self, files: BTreeMap<String, FileRef>) -> anyhow::Result<BTreeMap<String, FileRef>> {
        let mut held = BTreeMap::new();
        for (path, f) in files {
            let body = self
                .profile_blobs
                .get(&f.sha256)
                .map_err(|_| anyhow::anyhow!("the contents of {path} were not uploaded"))?;
            held.insert(path, FileRef::of(&body));
        }
        Ok(held)
    }

    pub(super) fn profile_blob(
        &self,
        sha256: &str,
        offset: u64,
        p: &crate::authz::Principal,
    ) -> anyhow::Result<Response> {
        // Another machine syncs all of it; a person reads only theirs and
        // what is shared with them.
        if !matches!(p, crate::authz::Principal::Machine(_)) {
            let full = self.profile();
            let key = full.person_key(p.email().as_deref());
            if !full.may_read(&key, sha256) {
                anyhow::bail!("no profile contents {sha256}");
            }
        }
        let (data, size) = self
            .profile_blobs
            .chunk(sha256, offset)
            .map_err(|e| anyhow::anyhow!("no profile contents {sha256}: {e}"))?;
        Ok(Response::ProfileBlob {
            data: BASE64.encode(&data),
            size,
        })
    }

    pub(super) fn profile_upload(
        &self,
        sha256: &str,
        size: u64,
        offset: u64,
        data: &str,
    ) -> anyhow::Result<Response> {
        let data = BASE64.decode(data.as_bytes())?;
        self.profile_blobs.upload(sha256, size, offset, &data)?;
        Ok(Response::Ok)
    }

    /// Fetches the profile of machine `m` if it is newer than ours, and
    /// then only the contents this machine lacks.
    pub(super) async fn pull_profile(self: &Arc<Self>, m: &MachineInfo) -> anyhow::Result<()> {
        let _one = self.profile_pull.lock().await;
        let conn =
            tokio::time::timeout(Duration::from_secs(15), self.dial(m, net::FLEET_ALPN)).await??;
        let request = |req: Request| {
            let conn = conn.clone();
            async move {
                Client::from_stream(net::open_stream(&conn).await?)
                    .request(&req)
                    .await
            }
        };
        let theirs = match request(Request::ProfileGet).await? {
            Response::Profile { profile, .. } => profile,
            Response::Error { message } => anyhow::bail!(message),
            other => anyhow::bail!("unexpected reply {other:?}"),
        };
        if !theirs.newer_than(&self.profile()) {
            self.profile_reached();
            return Ok(());
        }
        theirs.validate()?;
        let lacking: BTreeSet<&String> = theirs
            .files
            .values()
            .map(|f| &f.sha256)
            .filter(|h| !self.profile_blobs.has(h))
            .collect();
        for sha256 in lacking {
            let body = download(request, sha256).await?;
            self.profile_blobs.put(&body)?;
        }
        conn.close(0u32.into(), b"synced");
        self.merge_profile(*theirs);
        self.profile_reached();
        Ok(())
    }

    /// On a worker: the control plane's profile is here, so grants can be
    /// judged (`doubtful_grants`); the owners are told of doubtful ones,
    /// which stay as they are (docs/design/grants.md).
    pub(super) fn profile_reached(self: &Arc<Self>) {
        // Once: later changes to the list of people are judged on their own
        // (`start_profile_task`).
        if !self
            .cp_profile
            .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            self.tell_all_doubtful_grants();
        }
    }

    /// Fetches machine `m`'s profile in the background when `theirs` says
    /// it is newer.
    pub(super) fn pull_if_newer(self: &Arc<Self>, theirs: Option<Head>, m: MachineInfo) {
        if !theirs.is_some_and(|h| h.newer_than(&self.profile_head())) {
            return;
        }
        let d = self.clone();
        tokio::spawn(async move {
            if let Err(e) = d.pull_profile(&m).await {
                tracing::warn!("fetching the agent profile from {}: {e:#}", m.name);
            }
        });
    }

    /// Adopts another machine's profile if it is newer, valid, and every
    /// file's contents are here.
    fn merge_profile(self: &Arc<Self>, theirs: Profile) {
        self.start_profile_task();
        let merged = self.edit_profile(|mine| {
            if !theirs.newer_than(mine) {
                return Ok(None);
            }
            if let Err(e) = theirs.validate() {
                tracing::warn!("refusing an agent profile from {}: {e}", theirs.by);
                return Ok(None);
            }
            if let Some((path, _)) = theirs
                .files
                .iter()
                .find(|(_, f)| !self.profile_blobs.has(&f.sha256))
            {
                tracing::warn!("an agent profile from {} lacks {path}", theirs.by);
                return Ok(None);
            }
            Ok(Some(theirs))
        });
        if let Err(e) = merged {
            tracing::warn!("saving the agent profile: {e:#}");
        }
    }

    /// Changes the profile one edit at a time, so two edits made at once
    /// (say, memory from two sandboxes) both land. `edit` returns the new
    /// profile, or `None` to leave it as it is.
    fn edit_profile(
        &self,
        edit: impl FnOnce(&Profile) -> anyhow::Result<Option<Profile>>,
    ) -> anyhow::Result<Option<Profile>> {
        let _one = self.profile_edits.lock().unwrap();
        let next = edit(&self.profile())?;
        if let Some(p) = &next {
            self.set_profile(p.clone())?;
        }
        Ok(next)
    }

    /// Saves the profile, lets the fleet sync carry it to the other
    /// machines, and has the profile task write it into running sandboxes.
    fn set_profile(&self, p: Profile) -> anyhow::Result<()> {
        // A worker keeps the control plane's profile in memory only.
        if let Some(db) = &self.db {
            db.doc_put(DOC, &p)?;
        }
        // Everyone's own files count, not only the owner's.
        let named: BTreeSet<String> = p
            .files
            .values()
            .chain(p.parts.values().flat_map(|part| part.files.values()))
            .map(|f| f.sha256.clone())
            .collect();
        *self.profile.lock().unwrap() = p;
        if let Err(e) = self.profile_blobs.prune(&named, keep_unnamed()) {
            tracing::warn!("removing old profile contents: {e}");
        }
        self.fleet_changes.send_modify(|v| *v += 1);
        self.profile_changed.notify_one();
        Ok(())
    }

    /// Starts, once, the task that writes each new profile into running
    /// sandboxes and asks them for memory every few minutes.
    pub(super) fn start_profile_task(self: &Arc<Self>) {
        let d = self.clone();
        self.profile_task.call_once(move || {
            tokio::spawn(async move {
                let mut every = tokio::time::interval(LEARN_EVERY);
                every.tick().await;
                loop {
                    tokio::select! {
                        () = d.profile_changed.notified() => {
                            d.write_into_running();
                            d.tell_all_doubtful_grants();
                        }
                        _ = every.tick() => {
                            // Each sandbox's starter decides (`learn_from`).
                            let p = d.profile();
                            if p.learn || p.parts.values().any(|part| part.learn) {
                                for w in d.running_workspaces() {
                                    d.clone().learn(w).await;
                                }
                            }
                        }
                    }
                }
            });
        });
    }

    fn write_into_running(self: &Arc<Self>) {
        for w in self.running_workspaces() {
            let d = self.clone();
            tokio::spawn(async move {
                let applied = match d.msb_for(&w) {
                    Ok(msb) => d.apply_profile(&msb, &w.id.sandbox_name()).await,
                    Err(e) => Err(e),
                };
                if let Err(e) = applied {
                    tracing::warn!("writing the agent profile into {}: {e:#}", w.id);
                }
            });
        }
    }

    /// After the list of people changes (an owner added, demoted or
    /// removed): tells the owners of every grant now doubtful. No grant
    /// changes (docs/design/grants.md).
    fn tell_all_doubtful_grants(self: &Arc<Self>) {
        let ids: Vec<_> = self.workspaces.lock().unwrap().keys().cloned().collect();
        for id in ids {
            self.tell_doubtful_grants(&id);
        }
    }

    fn running_workspaces(&self) -> Vec<Workspace> {
        self.workspaces
            .lock()
            .unwrap()
            .values()
            .filter(|w| w.state == SandboxState::Running)
            .cloned()
            .collect()
    }

    /// One turn at a time per sandbox for reading memory from it and
    /// writing the profile into it.
    fn profile_turn(&self, sandbox: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.profile_writes
            .lock()
            .unwrap()
            .entry(sandbox.to_owned())
            .or_default()
            .clone()
    }

    /// Writes the profile into one sandbox, sending only the contents it
    /// lacks. Without a git identity in the profile, the agent uses this
    /// machine's. A bare sandbox gets none of it (`bare_profile`).
    pub(super) async fn apply_profile(&self, msb: &Backend, sandbox: &str) -> anyhow::Result<()> {
        // Writes into one sandbox take turns, and each reads the profile
        // once it has its turn, so the last write is always the newest.
        let turn = self.profile_turn(sandbox);
        let _turn = turn.lock().await;
        // Take in what the agent wrote first, or the write below would
        // replace it.
        if let Err(e) = self.learn_from(msb, sandbox).await {
            tracing::warn!("reading agent memory from {sandbox}: {e:#}");
        }
        let (who, bare, orchestrator) = self
            .workspaces
            .lock()
            .unwrap()
            .values()
            .find(|w| w.id.sandbox_name() == sandbox)
            .map_or((None, false, false), |w| {
                (
                    w.owner().map(str::to_owned),
                    w.bare.is_some(),
                    w.orchestrator,
                )
            });
        let mut p = match bare {
            true => bare_profile(),
            false => self.profile_for(who.as_deref()).await,
        };
        // Project memory may have been learned from any agent; the
        // orchestrator, which drives them all, reads none of it.
        if orchestrator {
            p.files
                .retain(|path, _| !dine_proto::profile::project_memory(path));
        }
        self.deliver_profile(msb, sandbox, p).await
    }

    /// The fleet's profile as `who`'s sandboxes get it: their git identity,
    /// nothing about anyone else.
    async fn profile_for(&self, who: Option<&str>) -> Profile {
        let full = self.profile();
        // Each sandbox commits as whoever started it, and gets their own
        // files and what is shared with them. Everything about people stays
        // on the machines: no sandbox reads it.
        let id = full.identity_for(who);
        let mut p = full.for_sandbox_of(&full.person_key(who)).without_people();
        p.git_name = id.name;
        p.git_email = id.email;
        if id.host_fallback {
            if p.git_name.is_none() {
                p.git_name = host_git_config("user.name").await;
            }
            if p.git_email.is_none() {
                p.git_email = host_git_config("user.email").await;
            }
        }
        // The host's git config is not checked like a profile; drop what fails.
        if p.validate().is_err() {
            p.git_name = None;
            p.git_email = None;
        }
        p
    }

    /// Writes `p` into the sandbox; dine-guest removes what an earlier
    /// profile wrote that `p` lacks.
    async fn deliver_profile(
        &self,
        msb: &Backend,
        sandbox: &str,
        p: Profile,
    ) -> anyhow::Result<()> {
        let have = guest_output(msb, sandbox, "have", MAX_HAVE_JSON).await?;
        let have: BTreeMap<String, String> = serde_json::from_slice(&have)?;
        let mut contents = BTreeMap::new();
        for sha256 in p.missing(&have) {
            let body = self.profile_blobs.get(&sha256)?;
            contents.insert(sha256, BASE64.encode(&body));
        }
        let sent = contents.len();
        let delivery = Delivery {
            profile: p,
            contents,
        };
        msb.exec_input(
            sandbox,
            As::Agent,
            &["dine-guest", "profile", "apply"],
            &serde_json::to_vec(&delivery)?,
        )
        .await?;
        tracing::info!(
            "wrote the agent profile into {sandbox}: sent {sent} of {} files",
            delivery.profile.files.len()
        );
        Ok(())
    }

    /// Called on every agent status change: an agent that went idle has
    /// likely just written its memory.
    pub(super) fn learn_on_status(self: &Arc<Self>, w: &Workspace, status: AgentStatus) {
        self.start_profile_task();
        let full = self.profile();
        if status == AgentStatus::Idle && full.part(&full.person_key(w.owner())).learn {
            tokio::spawn(self.clone().learn(w.clone()));
        }
    }

    async fn learn(self: Arc<Self>, w: Workspace) {
        let sandbox = w.id.sandbox_name();
        let turn = self.profile_turn(&sandbox);
        let _turn = turn.lock().await;
        let learned = match self.msb_for(&w) {
            Ok(msb) => self.learn_from(&msb, &sandbox).await,
            Err(e) => Err(e),
        };
        if let Err(e) = learned {
            tracing::warn!("reading agent memory from {}: {e:#}", w.id);
        }
    }

    /// Asks dine-guest what memory changed in `sandbox` and takes it into
    /// the profile. The caller holds the sandbox's turn. Does nothing while
    /// learning is off.
    async fn learn_from(&self, msb: &Backend, sandbox: &str) -> anyhow::Result<()> {
        let (who, keys) = self
            .workspaces
            .lock()
            .unwrap()
            .values()
            .find(|w| w.id.sandbox_name() == sandbox)
            .map_or((None, Vec::new()), |w| {
                let keys = w
                    .agents
                    .iter()
                    .map(|a| dine_proto::profile::project_key(&a.cwd))
                    .collect::<Vec<_>>();
                (w.owner().map(str::to_owned), keys)
            });
        let full = self.profile();
        let key = full.person_key(who.as_deref());
        if !full.part(&key).learn || !self.learns_from(sandbox) {
            return Ok(());
        }
        let out = guest_output(msb, sandbox, "collect", MAX_LEARNED_JSON).await?;
        let mut learned = Learned::from_guest(&out).map_err(anyhow::Error::msg)?;
        // Only its own projects' memory: what it writes for another project
        // would reach that project's agents.
        learned.only_projects(&keys);
        if learned.files.is_empty() {
            return Ok(());
        }
        let me = self.identity.public().to_string();
        let read = |f: &FileRef| {
            let body = self.profile_blobs.get(&f.sha256).ok()?;
            String::from_utf8(body).ok()
        };
        // Taken in as the person whose sandbox it is, into their own.
        let starter = self.owner_principal(who.as_deref());
        if !self.is_control_plane() {
            for c in self.profile().learned_as(&key, &learned, read) {
                let req = Request::ProfileUpdate { change: c };
                if let Response::Error { message } = self.to_control_plane(req, &starter).await? {
                    anyhow::bail!(message)
                }
            }
            return Ok(());
        }
        self.edit_profile(|p| {
            let key = p.person_key(who.as_deref());
            let changes = p.learned_as(&key, &learned, read);
            if changes.is_empty() {
                return Ok(None);
            }
            let mut next = p.clone();
            for c in changes {
                next = next.apply_as(&key, self.hold_contents(c)?, now(), &me)?;
            }
            tracing::info!("learned agent memory from {sandbox}");
            Ok(Some(next))
        })?;
        Ok(())
    }
}

/// Runs `dine-guest profile <what>`, reading at most `max` bytes of what it
/// prints.
/// What a bare sandbox gets in place of the profile: no files, no
/// plugins, a git identity that is no person's.
fn bare_profile() -> Profile {
    Profile {
        git_name: Some(dine_proto::bare::GIT_NAME.into()),
        git_email: Some(dine_proto::bare::GIT_EMAIL.into()),
        ..Profile::default()
    }
}

impl Daemon {
    /// Whether `sandbox`'s memory may flow back into the profile: not an
    /// untrusted one's (bare, or reading untrusted input), and not the
    /// orchestrator's, which reads every agent's screen.
    fn learns_from(&self, sandbox: &str) -> bool {
        self.workspaces
            .lock()
            .unwrap()
            .values()
            .find(|w| w.id.sandbox_name() == sandbox)
            .is_some_and(|w| !w.untrusted() && !w.orchestrator)
    }
}

async fn guest_output(
    msb: &Backend,
    sandbox: &str,
    what: &str,
    max: usize,
) -> anyhow::Result<Vec<u8>> {
    let mut child = msb
        .exec_stream(sandbox, As::Agent, &["dine-guest", "profile", what])
        .await?;
    drop(child.stdin.take());
    let stdout = child.stdout.take().expect("piped");
    let mut out = Vec::new();
    let read = async {
        stdout.take(max as u64 + 1).read_to_end(&mut out).await?;
        anyhow::Ok(child.wait().await?)
    };
    let status = tokio::time::timeout(COLLECT_TIMEOUT, read)
        .await
        .map_err(|_| anyhow::anyhow!("dine-guest profile {what} timed out"))??;
    anyhow::ensure!(status.success(), "dine-guest profile {what} failed");
    anyhow::ensure!(
        out.len() <= max,
        "dine-guest profile {what} printed too much"
    );
    Ok(out)
}

async fn host_git_config(key: &'static str) -> Option<String> {
    tokio::task::spawn_blocking(move || crate::profile_import::git_config(key))
        .await
        .ok()
        .flatten()
}
