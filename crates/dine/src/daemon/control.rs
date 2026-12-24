//! The control plane and its workers.
//!
//! One machine of the fleet, named in the signed fleet log (the first
//! machine unless another took it with `dine machine set --control-plane`),
//! holds the fleet's state in one SQLite database (`crate::state`):
//! credentials and connectors, the agent profile (with notification, mail
//! and Pi settings, people and their roles), schedules and their runs, and
//! custom agents. Every other machine is a worker:
//!
//! - A request for that state that reaches a worker is passed on to the
//!   control plane (`ToControlPlane`), which checks it again with the asker's
//!   rights and answers it.
//! - A worker starting a sandbox asks the control plane for the credentials
//!   that sandbox is granted, and only those (`CpCredentials`), and keeps
//!   them in memory (`Daemon::held`), with a copy sealed under the key that
//!   is never in the data directory (`save_held`), so a restart while the
//!   control plane is away still serves its sandboxes. Their OAuth
//!   refresh secrets never leave the control plane.
//! - The agent profile reaches workers through the fleet sync, into memory.
//! - Schedules fire on the control plane, which picks the machine and has
//!   that worker boot the run (`RunStart`), asks it how the run goes
//!   (`RunCheck`), and has it remove the run's sandbox when it is no longer
//!   kept (`RunCleanup`).
//!
//! With the control plane down, running agents go on everywhere; starting
//! an agent or a run, or changing fleet settings, fails with an error that
//! names the control plane. Nothing falls back to an old copy.
//!
//! On its first start the control plane imports the state every machine
//! kept in JSON files before (`Bundle`), its own and, over the fleet
//! connection, each worker's (`StateExport`): a former control plane sends
//! its whole old database. The import checks it stored every piece and
//! keeps a manifest of them; each machine deletes its copy only once that
//! manifest matches what it holds (`StateRelease`), keeping a dated backup
//! of an old database until a later check (`StateVerify`). A real conflict
//! keeps both versions and is listed for the owner (`ConflictList`).

use super::Daemon;

/// A worker's sealed copy of what its sandboxes hold, in its data directory.
const HELD_FILE: &str = "held.sealed";
use crate::authz::Principal;
use crate::client::Client;
use crate::model::Workspace;
use crate::net;
use crate::state::{Db, DbError, Import, Key, KeySource};
use crate::vault::Credential;
use anyhow::Context;
use data_encoding::BASE64;
use dine_proto::control::{Forwarded, GrantProof, ImportConflict, Manifest, Secret};
use dine_proto::profile::Profile;
use dine_proto::{MachineInfo, Request, Response, ScheduleSync, WorkspaceId};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// Why `tell_gone_grants` told: a granted credential's value did not come.
const MISSING: &str = "missing";

/// The database, in the data directory. Its key is not (`crate::state`).
pub const DB_FILE: &str = "state.db";

/// The rows of this control plane's database whose tags no longer bind
/// them (`Db::stale_tags`), and with `apply` those re-tagged so they open
/// as they now are (`Db::retag_stale`). For the owner, on the machine,
/// after an older dine wrote them: `dine state retag`.
pub fn retag_stale(data: &Path, apply: bool) -> anyhow::Result<Vec<String>> {
    let db = Db::open(&data.join(DB_FILE), Key::load(&KeySource::from_env(data))?)?;
    Ok(match apply {
        true => db.retag_stale()?,
        false => db.stale_tags()?,
    })
}

/// How long a worker waits for the control plane.
const CP_CONNECT: Duration = Duration::from_secs(10);
const CP_ANSWER: Duration = Duration::from_secs(90);
/// How much longer than the control plane's model may take a worker waits
/// for a `Propose`.
const CP_MARGIN: Duration = Duration::from_secs(20);

/// `CP_CONNECT`, or `DINE_CP_CONNECT_MS` (tests).
fn cp_connect() -> Duration {
    super::ms_env("DINE_CP_CONNECT_MS").unwrap_or(CP_CONNECT)
}

/// The words every "control plane is down" error ends with.
const DOWN: &str = "agents already running keep running; starting agents and runs and changing \
     the fleet's settings need it";

/// Where the control plane keeps, sealed, the manifest of what it took
/// over from a machine (`Manifest`), by that machine's id.
const MANIFEST_PREFIX: &str = "import-manifest:";

/// What a backup of an old database is named, before its date.
const BACKUP_PREFIX: &str = "state-backup-";

fn manifest_key(machine: &str) -> String {
    format!("{MANIFEST_PREFIX}{machine}")
}

/// Opens the control plane's database and imports this machine's own state
/// from before the control plane, once. Also returns why that import
/// failed, when it did: the old files then stay, and the next start tries
/// again.
pub(super) fn open_db(
    data: &Path,
    workspaces: &BTreeMap<WorkspaceId, Workspace>,
    me: &str,
    name: &str,
) -> anyhow::Result<(Arc<Db>, Option<String>)> {
    let keys = KeySource::from_env(data);
    let key = Key::load(&keys)?;
    let db = Arc::new(Db::open(&data.join(DB_FILE), key)?);
    // Bound once, never unbound again: an unbound database now is a copy
    // from before, put back by someone who could write the data directory.
    if keys.bound_marker().exists() && !db.is_bound() {
        anyhow::bail!(
            "{} is not bound to its key, but this machine bound it ({} says so): it was replaced \
             with an older copy. Restore the database you had, or remove {} if you put an older \
             backup back yourself",
            data.join(DB_FILE).display(),
            keys.bound_marker().display(),
            keys.bound_marker().display()
        );
    }
    if db.imported(me)? {
        return Ok((db, None));
    }
    let imported = Bundle::read(data, &keys, workspaces, false).and_then(|bundle| {
        let blobs = bundle.local_blobs(data, &keys)?;
        import(&db, me, name, bundle, &blobs, &HashMap::new(), me)
    });
    match imported {
        Ok(summary) => {
            tracing::info!("imported this machine's state into the control plane: {summary}");
            Bundle::remove_legacy(data);
            db.mark_dropped(me)?;
            Ok((db, None))
        }
        Err(e) => {
            tracing::error!("importing this machine's old state: {e:#}; it stays where it is");
            Ok((db, Some(format!("{e:#}"))))
        }
    }
}

/// One machine's fleet state from before the control plane: its JSON files,
/// or the whole database it kept while it was the control plane.
#[derive(Default, Clone, Serialize, Deserialize)]
pub(super) struct Bundle {
    #[serde(default)]
    credentials: Vec<Credential>,
    #[serde(default)]
    connector_clients: crate::connect::ClientSets,
    #[serde(default)]
    smtp_password: Option<String>,
    #[serde(default)]
    profile: Option<Profile>,
    #[serde(default)]
    schedules: ScheduleSync,
    /// Pi's models and default model, from the machine's own settings.
    #[serde(default)]
    pi: Option<(Option<String>, Option<String>)>,
    /// Every other secret and document of an old database, by name, such
    /// as what an earlier import kept both ways.
    #[serde(default)]
    secrets: BTreeMap<String, String>,
    #[serde(default)]
    docs: BTreeMap<String, serde_json::Value>,
    /// The profile files this machine holds the contents of, by SHA-256.
    #[serde(default)]
    files: BTreeSet<String>,
    /// Chrome profiles of an old database. Their archives travel apart
    /// (`StateBlob`, by SHA-256) and are stored sealed, never as files.
    #[serde(default)]
    chrome: Vec<ChromeEntry>,
}

/// A Chrome profile in a bundle: what anyone sees of it, the SHA-256 of its
/// archive, and its record of use.
#[derive(Clone, Serialize, Deserialize)]
struct ChromeEntry {
    meta: dine_proto::browser::ChromeProfile,
    archive: String,
    #[serde(default)]
    uses: Vec<dine_proto::browser::ProfileUse>,
}

fn sha_hex(b: &[u8]) -> String {
    data_encoding::HEXLOWER.encode(&Sha256::digest(b))
}

/// The id a conflicting Chrome profile from machine `short` is kept as.
fn chrome_kept_id(id: &str, short: &str) -> String {
    format!("{id}-{short}")
}

/// Chrome profile archive `sha256` in `db`, if it holds one.
fn chrome_archive_by_sha(db: &Db, sha256: &str) -> anyhow::Result<Option<Vec<u8>>> {
    for (id, _) in db.chrome_profiles()? {
        if let Some(a) = db.chrome_profile_archive(&id)?
            && sha_hex(&a) == sha256
        {
            return Ok(Some(a));
        }
    }
    Ok(None)
}

impl Bundle {
    /// What `data` holds. `old_db`: also a database left from when this
    /// machine was the control plane. Anything there that cannot be read
    /// is an error, never left out.
    fn read(
        data: &Path,
        keys: &KeySource,
        workspaces: &BTreeMap<WorkspaceId, Workspace>,
        old_db: bool,
    ) -> anyhow::Result<Bundle> {
        let mut b = Bundle::default();
        let old = match old_db {
            true => old_database(data, keys)?,
            false => None,
        };
        if let Some(db) = &old {
            b.add_db(db)?;
        }
        if let Ok(dir) = std::fs::read_dir(data.join("vault")) {
            for e in dir.flatten() {
                let p = e.path();
                if p.extension().is_none_or(|x| x != "json") {
                    continue;
                }
                let mut c: Credential = serde_json::from_slice(&std::fs::read(&p)?)
                    .with_context(|| format!("reading {}", p.display()))?;
                // An older dine dated a credential by its file.
                if c.stored.is_none() {
                    c.stored = std::fs::metadata(&p)
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| d.as_secs());
                }
                b.credentials.push(c);
            }
        }
        let connectors = data.join("connectors.json");
        if connectors.exists() {
            let c: crate::connect::ClientSets =
                serde_json::from_slice(&std::fs::read(&connectors)?)
                    .with_context(|| format!("reading {}", connectors.display()))?;
            b.connector_clients.extend(c);
        }
        if let Ok(pw) = std::fs::read_to_string(data.join("smtp-password")) {
            b.smtp_password = Some(pw);
        }
        let legacy_blobs = crate::blobs::Blobs::new(data.join("profile-blobs"));
        if data.join("profile.json").exists() {
            let p = super::profile::load(&data.join("profile.json"), &legacy_blobs);
            if b.profile.as_ref().is_none_or(|q| p.newer_than(q)) {
                b.profile = Some(p);
            }
        }
        if data.join("schedules.json").exists() {
            let s = super::schedule::load(&data.join("schedules.json"), workspaces);
            dine_proto::schedule::merge_schedules(&mut b.schedules.schedules, &s.schedules);
            dine_proto::schedule::merge_runs(&mut b.schedules.runs, &s.runs);
            dine_proto::agents::merge_defs(&mut b.schedules.agents, &s.agents);
        }
        let m = crate::machine::load(&data.join("machine.json"));
        if m.pi_models.is_some() || m.pi_default_model.is_some() {
            b.pi = Some((m.pi_models, m.pi_default_model));
        }
        for f in b.profile.iter().flat_map(|p| p.files.values()) {
            let here = legacy_blobs.get(&f.sha256).is_ok()
                || match &old {
                    Some(db) => db.blob_has(&f.sha256)?,
                    None => false,
                };
            if here {
                b.files.insert(f.sha256.clone());
            }
        }
        Ok(b)
    }

    /// Everything in `db`, the database of a former control plane.
    fn add_db(&mut self, db: &Db) -> anyhow::Result<()> {
        self.credentials = db.credentials()?;
        for name in db.secret_names()? {
            let Some(value) = db.secret_get(&name)? else {
                continue;
            };
            match name.as_str() {
                crate::connect::CLIENTS_SECRET => {
                    self.connector_clients = serde_json::from_str(&value)
                        .context("reading the connectors' OAuth clients")?
                }
                super::notify::SMTP_SECRET => self.smtp_password = Some(value),
                n if n.starts_with(MANIFEST_PREFIX) => {}
                _ => {
                    self.secrets.insert(name, value);
                }
            }
        }
        for name in db.doc_names()? {
            if name == super::profile::DOC {
                self.profile = db.doc_get(&name)?;
            } else if let Some(v) = db.doc_get(&name)? {
                self.docs.insert(name, v);
            }
        }
        self.schedules = db.schedules_load()?;
        for (id, meta) in db.chrome_profiles()? {
            let archive = db.chrome_profile_archive(&id)?.ok_or_else(|| {
                anyhow::anyhow!("the Chrome profile {} has no archive", meta.name)
            })?;
            self.chrome.push(ChromeEntry {
                meta: dine_proto::browser::ChromeProfile {
                    id: id.clone(),
                    ..meta
                },
                archive: sha_hex(&archive),
                uses: db.chrome_uses(&id)?,
            });
        }
        for f in self.profile.iter().flat_map(|p| p.files.values()) {
            if db.blob_has(&f.sha256)? {
                self.files.insert(f.sha256.clone());
            }
        }
        Ok(())
    }

    fn is_empty(&self) -> bool {
        self.credentials.is_empty()
            && self.connector_clients.is_empty()
            && self.smtp_password.is_none()
            && self
                .profile
                .as_ref()
                .is_none_or(|p| *p == Profile::default())
            && self.schedules.schedules.is_empty()
            && self.schedules.runs.is_empty()
            && self.schedules.agents.is_empty()
            && self.pi.is_none()
            && self.secrets.is_empty()
            && self.docs.is_empty()
            && self.chrome.is_empty()
    }

    /// Each piece of this state with a hash of its contents.
    fn manifest(&self) -> Manifest {
        fn h<T: Serialize>(v: &T) -> String {
            // Through a `Value`, whose maps are sorted, so the same state
            // always hashes the same.
            let v = serde_json::to_value(v).expect("the state is JSON");
            data_encoding::HEXLOWER.encode(&Sha256::digest(v.to_string().as_bytes()))
        }
        let mut m = BTreeMap::new();
        for c in &self.credentials {
            m.insert(format!("credential:{}", c.name), h(c));
        }
        for (p, c) in &self.connector_clients {
            m.insert(format!("connector_client:{p}"), h(c));
        }
        if let Some(pw) = &self.smtp_password {
            m.insert("smtp_password:".into(), h(pw));
        }
        if let Some(p) = &self.profile {
            m.insert("profile:".into(), h(p));
        }
        if let Some(pi) = &self.pi {
            m.insert("pi_models:".into(), h(pi));
        }
        for (n, v) in &self.secrets {
            m.insert(format!("secret:{n}"), h(v));
        }
        for (n, v) in &self.docs {
            m.insert(format!("document:{n}"), h(v));
        }
        for s in &self.schedules.schedules {
            m.insert(format!("schedule:{}", s.id), h(s));
        }
        for r in &self.schedules.runs {
            m.insert(format!("run:{}", r.id), h(r));
        }
        for d in &self.schedules.agents {
            m.insert(format!("workflow:{}", d.id), h(d));
        }
        for f in &self.files {
            m.insert(format!("profile_file:{f}"), f.clone());
        }
        for c in &self.chrome {
            m.insert(
                format!("chrome_profile:{}", c.meta.id),
                h(&(&c.meta, &c.archive)),
            );
        }
        Manifest(m)
    }

    /// The contents of the profile's files, from this machine's disk.
    fn local_blobs(
        &self,
        data: &Path,
        keys: &KeySource,
    ) -> anyhow::Result<HashMap<String, Vec<u8>>> {
        let legacy = crate::blobs::Blobs::new(data.join("profile-blobs"));
        let mut out = HashMap::new();
        let mut old = None;
        for sha in &self.files {
            let body = match legacy.get(sha) {
                Ok(b) => b,
                Err(_) => {
                    if old.is_none() {
                        old = old_database(data, keys)?;
                    }
                    old.as_ref()
                        .and_then(|db| db.blob_get(sha).transpose())
                        .transpose()?
                        .ok_or_else(|| anyhow::anyhow!("the profile file {sha} is gone"))?
                }
            };
            out.insert(sha.clone(), body);
        }
        Ok(out)
    }

    /// Deletes the JSON files and folders `read` found. Never the database.
    fn remove_legacy(data: &Path) {
        let _ = std::fs::remove_dir_all(data.join("vault"));
        let _ = std::fs::remove_dir_all(data.join("profile-blobs"));
        for f in [
            "connectors.json",
            "smtp-password",
            "profile.json",
            "schedules.json",
            // Caches the control plane now keeps.
            "github-repos.json",
            "github-pulls.json",
        ] {
            let _ = std::fs::remove_file(data.join(f));
        }
        let path = data.join("machine.json");
        let mut m = crate::machine::load(&path);
        if m.pi_models.is_some() || m.pi_default_model.is_some() {
            m.pi_models = None;
            m.pi_default_model = None;
            if let Err(e) = crate::machine::save(&path, &m) {
                tracing::warn!("removing Pi settings from {}: {e}", path.display());
            }
        }
    }
}

/// The database this machine kept while it was the control plane, if there
/// is one. One that is there but does not open is an error.
fn old_database(data: &Path, keys: &KeySource) -> anyhow::Result<Option<Db>> {
    let path = data.join(DB_FILE);
    if !path.exists() {
        return Ok(None);
    }
    let open = || -> anyhow::Result<Db> { Ok(Db::open(&path, Key::load(keys)?)?) };
    open()
        .map(Some)
        .context("reading the old state database (this machine was the control plane)")
}

/// On a machine that was the control plane, once the new one confirmed
/// `theirs`: checks it against what this machine holds and only on a match
/// lets go of it, keeping a dated backup of the database. Returns a summary.
fn release(
    data: &Path,
    keys: &KeySource,
    workspaces: &BTreeMap<WorkspaceId, Workspace>,
    theirs: &Manifest,
) -> anyhow::Result<String> {
    let b = Bundle::read(data, keys, workspaces, true)?;
    let mine = b.manifest();
    if let Some(why) = mine.first_missing_from(theirs) {
        anyhow::bail!(
            "the control plane did not confirm all of this machine's old state ({why} there); \
             everything stays here"
        );
    }
    if let Some(why) = theirs.first_missing_from(&mine) {
        anyhow::bail!(
            "the control plane confirmed state this machine does not hold ({why} here); \
             everything stays here"
        );
    }
    let backup = match old_database(data, keys)? {
        Some(db) => {
            let stamp = jiff::Timestamp::now()
                .strftime("%Y%m%dT%H%M%SZ")
                .to_string();
            let path = data.join(format!("{BACKUP_PREFIX}{stamp}.db"));
            db.backup_into(&path)?;
            drop(db);
            for f in [DB_FILE, "state.db-wal", "state.db-shm"] {
                match std::fs::remove_file(data.join(f)) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                    _ => {}
                }
            }
            Some(path)
        }
        None => None,
    };
    Bundle::remove_legacy(data);
    Ok(match backup {
        Some(p) => format!(
            "{}; the database is kept at {}",
            mine.summary(),
            p.display()
        ),
        None => mine.summary(),
    })
}

/// The backups of old databases in `data`.
fn backups(data: &Path) -> Vec<std::path::PathBuf> {
    let mut out: Vec<_> = std::fs::read_dir(data)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension().is_some_and(|x| x == "db")
                && p.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with(BACKUP_PREFIX))
        })
        .collect();
    out.sort();
    out
}

/// What backup `path` holds, piece by piece.
fn backup_manifest(path: &Path, keys: &KeySource) -> anyhow::Result<Manifest> {
    let db = Db::open(path, Key::load(keys)?)?;
    let mut b = Bundle::default();
    b.add_db(&db)?;
    Ok(b.manifest())
}

fn remove_backup(path: &Path) -> std::io::Result<()> {
    std::fs::remove_file(path)?;
    for suffix in ["-wal", "-shm"] {
        let mut p = path.as_os_str().to_owned();
        p.push(suffix);
        let _ = std::fs::remove_file(p);
    }
    Ok(())
}

/// A name for `name` kept from machine `short`, within the vault's limits.
/// Where an imported OAuth client that clashes with one kept is set aside.
fn kept_client(provider: &str, c: &crate::connect::Client, machine: &str) -> String {
    format!("connector-client:{provider}:{}:{machine}", c.client_id)
}

fn other_name(name: &str, short: &str) -> String {
    let suffix = format!("-{short}");
    let keep = 40 - suffix.len();
    let base: String = name.chars().take(keep).collect();
    format!("{}{suffix}", base.trim_end_matches('-'))
}

fn same_credential(a: &Credential, b: &Credential) -> bool {
    let secret = |c: &Credential| {
        (
            c.value.clone(),
            c.oauth.as_ref().map(|o| {
                (
                    o.client_id.clone(),
                    o.client_secret.clone(),
                    o.refresh_token.clone(),
                )
            }),
        )
    };
    a.env == b.env && a.hosts == b.hosts && a.headers == b.headers && secret(a) == secret(b)
}

/// Folds `b`, the state of machine `machine` (called `name`), into the
/// database in one transaction, then reads every piece back in it: one not
/// stored fails the whole import, and nothing is kept. The transaction also
/// keeps, sealed, the manifest of what was taken (`Bundle::manifest`). `cp`
/// is the control plane's id: the mail server's password now sits there,
/// so it sends the email. Returns a summary.
/// `chrome`: the Chrome profiles' archives, by SHA-256, kept apart from
/// `blobs` so they are stored sealed, never as profile files.
/// Tests only: a reload after an import waits between reading the database
/// and putting what it read in place while `hold` exists in the folder
/// `DINE_TEST_RELOAD_HOLD` names, having made `held` there, so a test can
/// change something in between.
fn reload_hold() {
    let Some(dir) = std::env::var_os("DINE_TEST_RELOAD_HOLD").filter(|_| cfg!(debug_assertions))
    else {
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    let _ = std::fs::write(dir.join("held"), b"");
    while dir.join("hold").exists() {
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn import(
    db: &Db,
    machine: &str,
    name: &str,
    b: Bundle,
    blobs: &HashMap<String, Vec<u8>>,
    chrome: &HashMap<String, Vec<u8>>,
    cp: &str,
) -> anyhow::Result<String> {
    let short: String = machine.chars().take(6).collect();
    let empty = b.is_empty();
    let manifest = b.manifest();
    if let Some(sha) = b.files.iter().find(|f| !blobs.contains_key(*f)) {
        anyhow::bail!("the contents of the profile file {sha} did not arrive");
    }
    for c in &b.chrome {
        let Some(a) = chrome.get(&c.archive) else {
            anyhow::bail!("the Chrome profile {} did not arrive", c.meta.name);
        };
        if sha_hex(a) != c.archive {
            anyhow::bail!("the Chrome profile {} arrived changed", c.meta.name);
        }
        crate::chrome_profile::Archive::parse(a)
            .map_err(|e| anyhow::anyhow!("the Chrome profile {}: {e}", c.meta.name))?;
    }
    for c in &b.credentials {
        if let Err(e) = crate::vault::check(c) {
            anyhow::bail!(
                "the credential {} is not valid ({e}); nothing was taken",
                c.name
            );
        }
    }
    let sent = b.clone();
    Ok(db.import(machine, name, |im: &mut Import<'_>| {
        let mut n = (0, 0);
        // A GitHub connection kept under another name is still the one its
        // parts were made from.
        let mut renamed = BTreeMap::new();
        for c in &b.credentials {
            if let Some(have) = im.credential_get(&c.name)?
                && !same_credential(&have, c)
            {
                renamed.insert(c.name.clone(), other_name(&c.name, &short));
            }
        }
        for mut c in b.credentials {
            if let Some(from) = c.oauth.as_mut().and_then(|o| o.github_part_of.as_mut())
                && let Some(now) = renamed.get(from)
            {
                from.clone_from(now);
            }
            match im.credential_get(&c.name)? {
                None => {
                    im.credential_put(&c)?;
                    n.0 += 1;
                }
                Some(have) if same_credential(&have, &c) => {}
                Some(_) => {
                    let kept = other_name(&c.name, &short);
                    im.credential_put(&Credential {
                        name: kept.clone(),
                        ..c.clone()
                    })?;
                    im.conflict(
                        "credential",
                        &c.name,
                        &kept,
                        &format!("{name} had a different {} under this name", c.env),
                    )?;
                    n.1 += 1;
                }
            }
        }
        if !b.connector_clients.is_empty() {
            let mut have: crate::connect::ClientSets = im
                .secret_get(crate::connect::CLIENTS_SECRET)?
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default();
            for (provider, list) in b.connector_clients {
                for c in list.0 {
                    let kept = kept_client(&provider, &c, machine);
                    match have.entry(provider.clone()).or_default().merge(c, name) {
                        crate::connect::Merged::Kept => {}
                        crate::connect::Merged::Clash(c) => {
                            im.secret_put(&kept, &serde_json::to_string(&c)?)?;
                            im.conflict(
                                "connector_client",
                                &provider,
                                &kept,
                                &format!(
                                    "{name} had the OAuth client {} for {provider} with another secret or redirect URI",
                                    c.client_id
                                ),
                            )?;
                            n.1 += 1;
                        }
                    }
                }
            }
            im.secret_put(
                crate::connect::CLIENTS_SECRET,
                &serde_json::to_string(&have)?,
            )?;
        }
        if let Some(pw) = b.smtp_password {
            match im.secret_get(super::notify::SMTP_SECRET)? {
                None => im.secret_put(super::notify::SMTP_SECRET, &pw)?,
                Some(h) if h == pw => {}
                Some(_) => {
                    let kept = format!("smtp-password:{machine}");
                    im.secret_put(&kept, &pw)?;
                    im.conflict(
                        "smtp_password",
                        "mail server password",
                        &kept,
                        &format!("{name} had another mail server password"),
                    )?;
                    n.1 += 1;
                }
            }
        }
        for (k, v) in b.secrets {
            match im.secret_get(&k)? {
                None => im.secret_put(&k, &v)?,
                Some(h) if h == v => {}
                Some(_) => {
                    let kept = format!("{k}:{machine}");
                    im.secret_put(&kept, &v)?;
                    im.conflict("secret", &k, &kept, &format!("{name} had another value"))?;
                    n.1 += 1;
                }
            }
        }
        for (k, v) in b.docs {
            match im.doc_get::<serde_json::Value>(&k)? {
                None => im.doc_put(&k, &v)?,
                Some(h) if h == v => {}
                Some(_) => {
                    let kept = format!("{k}:{machine}");
                    im.doc_put(&kept, &v)?;
                    im.conflict("document", &k, &kept, &format!("{name} had another copy"))?;
                    n.1 += 1;
                }
            }
        }
        for body in blobs.values() {
            im.blob_put(body)?;
        }
        for c in b.chrome {
            let archive = &chrome[&c.archive];
            let id = match im.chrome_get(&c.meta.id)? {
                None => c.meta.id.clone(),
                Some((have, a)) if sha_hex(&a) == c.archive && have == c.meta => continue,
                Some(_) => {
                    let kept = chrome_kept_id(&c.meta.id, &short);
                    im.conflict(
                        "chrome_profile",
                        &c.meta.name,
                        &kept,
                        &format!("{name} had another copy of this Chrome profile"),
                    )?;
                    n.1 += 1;
                    kept
                }
            };
            let meta = dine_proto::browser::ChromeProfile {
                id: id.clone(),
                name: match id == c.meta.id {
                    true => c.meta.name.clone(),
                    false => format!("{} ({name})", c.meta.name),
                },
                ..c.meta.clone()
            };
            im.chrome_put(&id, &meta, archive)?;
            for u in &c.uses {
                im.chrome_use_put(&id, u)?;
            }
        }
        let mut profile: Option<Profile> = im.doc_get(super::profile::DOC)?;
        if let Some(theirs) = b.profile {
            match &profile {
                Some(mine) if !theirs.newer_than(mine) => {
                    if theirs != *mine {
                        // An older copy of the profile every machine shared:
                        // kept, not used.
                        im.doc_put(&format!("{}:{machine}", super::profile::DOC), &theirs)?;
                    }
                }
                _ => {
                    if let Some(mine) = &profile {
                        im.doc_put(&format!("{}:replaced", super::profile::DOC), mine)?;
                    }
                    profile = Some(theirs);
                }
            }
        }
        if let Some((models, default_model)) = b.pi {
            let p = profile.get_or_insert_with(Profile::default);
            match (&p.pi_models, &p.pi_default_model) {
                (None, None) => {
                    p.pi_models = models;
                    p.pi_default_model = default_model;
                }
                (m, d) if *m == models && *d == default_model => {}
                _ => {
                    let kept = format!("pi-models:{machine}");
                    im.doc_put(&kept, &(models, default_model))?;
                    im.conflict(
                        "pi_models",
                        "Pi models",
                        &kept,
                        &format!("{name} offered other Pi models; the fleet keeps one list"),
                    )?;
                    n.1 += 1;
                }
            }
        }
        if let Some(mut p) = profile {
            // The password sits on the control plane now, which sends the mail.
            if let Some(s) = p.notify.smtp.as_mut() {
                s.machine = cp.to_owned();
            }
            im.doc_put(super::profile::DOC, &p)?;
        }
        let mut g = im.schedules_load()?;
        let s = b.schedules;
        dine_proto::schedule::merge_schedules(&mut g.schedules, &s.schedules);
        dine_proto::schedule::merge_runs(&mut g.runs, &s.runs);
        dine_proto::agents::merge_defs(&mut g.agents, &s.agents);
        im.schedules_save(&g)?;
        verify_stored(im, &sent, machine, &short)?;
        im.secret_put(&manifest_key(machine), &serde_json::to_string(&manifest)?)?;
        let summary = match empty {
            true => "nothing to import".to_owned(),
            false => format!(
                "{}; {} new credentials, {} conflicts kept both ways",
                manifest.summary(),
                n.0,
                n.1
            ),
        };
        Ok((summary.clone(), summary))
    })?)
}

/// Inside the import's transaction: whether every piece of `b` is stored,
/// under its own name or the one a conflict kept it as. Runs are left out:
/// only the latest of each schedule are kept, by design.
fn verify_stored(im: &Import<'_>, b: &Bundle, machine: &str, short: &str) -> Result<(), DbError> {
    let lost = |what: String| Err(DbError::Invalid(format!("{what} was not stored")));
    for c in &b.chrome {
        let mut ok = false;
        for id in [c.meta.id.clone(), chrome_kept_id(&c.meta.id, short)] {
            ok |= im
                .chrome_get(&id)?
                .is_some_and(|(_, a)| sha_hex(&a) == c.archive);
        }
        if !ok {
            return lost(format!("the Chrome profile {}", c.meta.name));
        }
    }
    for c in &b.credentials {
        let mut ok = false;
        for n in [c.name.clone(), other_name(&c.name, short)] {
            ok |= im
                .credential_get(&n)?
                .is_some_and(|have| same_credential(&have, c));
        }
        if !ok {
            return lost(format!("the credential {}", c.name));
        }
    }
    let have: crate::connect::ClientSets = im
        .secret_get(crate::connect::CLIENTS_SECRET)?
        .map(|s| serde_json::from_str(&s))
        .transpose()?
        .unwrap_or_default();
    for (p, list) in &b.connector_clients {
        for c in &list.0 {
            let held = have.get(p).is_some_and(|h| h.holds(c));
            if !held && im.secret_get(&kept_client(p, c, machine))?.is_none() {
                return lost(format!(
                    "the OAuth client {} for {p} (client id ending {})",
                    if c.label.is_empty() {
                        "default"
                    } else {
                        &c.label
                    },
                    dine_proto::masked(&c.client_id)
                ));
            }
        }
    }
    if let Some(pw) = &b.smtp_password {
        let kept = format!("smtp-password:{machine}");
        if im.secret_get(super::notify::SMTP_SECRET)?.as_ref() != Some(pw)
            && im.secret_get(&kept)?.as_ref() != Some(pw)
        {
            return lost("the mail server password".into());
        }
    }
    for (k, v) in &b.secrets {
        if im.secret_get(k)?.as_ref() != Some(v)
            && im.secret_get(&format!("{k}:{machine}"))?.as_ref() != Some(v)
        {
            return lost(format!("the secret {k}"));
        }
    }
    for (k, v) in &b.docs {
        if im.doc_get::<serde_json::Value>(k)?.as_ref() != Some(v)
            && im
                .doc_get::<serde_json::Value>(&format!("{k}:{machine}"))?
                .as_ref()
                != Some(v)
        {
            return lost(format!("the document {k}"));
        }
    }
    if b.profile.is_some()
        && im
            .doc_get::<serde_json::Value>(super::profile::DOC)?
            .is_none()
    {
        return lost("the profile".into());
    }
    for f in &b.files {
        if !im.blob_has(f)? {
            return lost(format!("the profile file {f}"));
        }
    }
    let g = im.schedules_load()?;
    for s in &b.schedules.schedules {
        if !g.schedules.iter().any(|x| x.id == s.id) {
            return lost(format!("the schedule {}", s.id));
        }
    }
    for d in &b.schedules.agents {
        if !g.agents.iter().any(|x| x.id == d.id) {
            return lost(format!("the workflow {}", d.id));
        }
    }
    Ok(())
}

/// Whether `r` asks for the fleet's state, which only the control plane holds.
pub(super) fn for_control_plane(r: &Request) -> bool {
    use Request::*;
    matches!(
        r,
        TranscriptList { .. }
            | TranscriptGet { .. }
            | TranscriptRead { .. }
            | TranscriptDelete { .. }
            | CredAdd { .. }
            | CredList
            | CredRemove { .. }
            | CredCheck { .. }
            | CredDefault { .. }
            | CredTags { .. }
            | CredRename { .. }
            | CredSetValue { .. }
            | SshKeyAdd { .. }
            | SshKeyHosts { .. }
            | KubeAdd { .. }
            | KubeLimits { .. }
            | CloudAdd { .. }
            | DbAdd { .. }
            | DbGuard { .. }
            | CredPluginAdd { .. }
            | SshKeyPin { .. }
            | SshKeyUnpin { .. }
            | SshUseList { .. }
            | CredAddOauth { .. }
            | GithubRepos { .. }
            | GithubFeed { .. }
            | GithubPull { .. }
            | GithubUsage
            | ChromeProfileList
            | ChromeProfileImport { .. }
            | ChromeProfileSet { .. }
            | ChromeProfileRemove { .. }
            | ConnectorList
            | ConnectorClientSet { .. }
            | ConnectorClientRename { .. }
            | ConnectorClientRemove { .. }
            | ConnectBegin { .. }
            | ConnectFinish { .. }
            | ChatgptConnectBegin { .. }
            | ChatgptConnectFinish { .. }
            | GithubAppBegin { .. }
            | GithubInstalled { .. }
            | AwsConnectBegin { .. }
            | AwsConnectStatus { .. }
            | AzureAppSet { .. }
            | AzureAppList
            | AzureSetupBegin { .. }
            | AzureSetupStatus { .. }
            | AzureSetupCancel { .. }
            | AzureAppRemove { .. }
            | AzureConnectBegin { .. }
            | AzureConnectStatus { .. }
            | AzureConnectFinish { .. }
            | AwsTemplateSet { .. }
            | TokenConnect { .. }
            | ConnectionRename { .. }
            | GithubLimits { .. }
            | ProfileGet
            | ProfileUpdate { .. }
            | ProfileBlob { .. }
            | ProfileUpload { .. }
            | NetDefaultSet { .. }
            | ScheduleList
            | ScheduleSave { .. }
            | ScheduleDelete { .. }
            | SchedulePause { .. }
            | ScheduleRunNow { .. }
            | AgentDefList
            | AgentDefSave { .. }
            | AgentDefRemove { .. }
            | AgentDefStart { .. }
            | NotifyGet
            | NotifySet { .. }
            | SmtpSet { .. }
            | SmtpTest
            | VoiceGet
            | VoiceSet { .. }
            | VoicePrefsSet { .. }
            | Avatar
            | UserAvatar { .. }
            | ConflictList
            | ConflictDismiss { .. }
            // The model's settings and credentials are the fleet's.
            | Propose { .. }
            // Only the control plane signs a revoke into the fleet log.
            | Revoke { .. }
            // Only it keeps when each device was last used.
            | Devices
    )
}

/// What a worker may pass on to the control plane without its asker's
/// signature: the two changes a worker makes itself, a person's sign-in
/// picture and what a sandbox there learned (into that person's own
/// profile only). Everything else, reads included (transcripts, the
/// profile, credentials' names), the control plane answers only with the
/// signature of a device of the fleet or a sign-in gateway
/// (`dine_proto::control::SIGNED_OPS`): the worker cannot make one, so it
/// can neither change nor read anything in anyone's name.
fn unsigned_ok(r: &Request) -> bool {
    matches!(
        r,
        Request::ProfileUpdate {
            change: dine_proto::profile::ProfileChange::Learn { .. }
                | dine_proto::profile::ProfileChange::SetPicture { .. }
        }
    )
}

/// Requests that change nothing: a signature on one may be used again
/// while it is fresh.
fn reads(r: &Request) -> bool {
    use Request::*;
    matches!(
        r,
        TranscriptList { .. }
            | TranscriptGet { .. }
            | TranscriptRead { .. }
            | CredList
            | CredCheck { .. }
            | SshUseList { .. }
            | GithubRepos { .. }
            | GithubFeed { .. }
            | GithubPull { .. }
            | GithubUsage
            | ChromeProfileList
            | ConnectorList
            | AwsConnectStatus { .. }
            | AzureAppList
            | AzureSetupStatus { .. }
            | AzureConnectStatus { .. }
            | ProfileGet
            | ProfileBlob { .. }
            | ProfileUpload { .. }
            | ScheduleList
            | AgentDefList
            | NotifyGet
            | SmtpTest
            | VoiceGet
            | Avatar
            | UserAvatar { .. }
            | ConflictList
            | Devices
            | Propose { .. }
    )
}

/// Whether `signed`, what a device signed, asks for `passed`, what a worker
/// passed on: the same request, or the one the worker makes of it (its Pi
/// models, the Chrome sign-in it saved, the asker's Chrome profiles).
fn asks_for(signed: &Request, passed: &Request) -> bool {
    use dine_proto::profile::ProfileChange;
    let same = |a: &Request, b: &Request| {
        serde_json::to_value(a)
            .ok()
            .map(|v| dine_proto::control::canonical(&v))
            == serde_json::to_value(b)
                .ok()
                .map(|v| dine_proto::control::canonical(&v))
    };
    match (signed, passed) {
        (
            Request::MachineSettingsSet { settings },
            Request::ProfileUpdate {
                change:
                    ProfileChange::SetPi {
                        models,
                        default_model,
                    },
            },
        ) => *models == settings.pi_models && *default_model == settings.pi_default_model,
        (Request::ChromeProfileSave { .. }, Request::ChromeProfileImport { .. }) => true,
        // Choosing the asker's Chrome profiles for what they started.
        (
            Request::New { .. }
            | Request::ChromeProfileSignIn { .. }
            | Request::ChromeProfileSave { .. }
            | Request::UpdatePolicy { .. },
            Request::ChromeProfileList,
        ) => true,
        (a, b) => same(a, b),
    }
}

/// Whether the answer to `r` comes from the fleet's state on the control
/// plane: what a client asks it (`for_control_plane`), passed on by a
/// worker or not, and what a worker asks it for its sandboxes.
fn of_fleet_state(r: &Request) -> bool {
    use Request::*;
    for_control_plane(r)
        || matches!(
            r,
            ToControlPlane { .. }
                | CpCredentials { .. }
                | CpApprovalAsk { .. }
                | CpApprovalGet { .. }
                | CpGithubParts { .. }
                | CpGrantImport { .. }
                | GrantLedger
                | CpAwsSign { .. }
                | CpChromeProfileGet { .. }
                | CpChromeProfilePut { .. }
                | CpTranscriptPut { .. }
                | CpTranscriptLog { .. }
                | CpAwsCallback { .. }
                | CpCallbackRegister { .. }
                // The control plane's database or credentials, though
                // not passed on by a worker.
                | GcpConnectBegin { .. }
                | GcpConnectStatus { .. }
                | SshUsesRecord { .. }
                | DevicesUsed { .. }
                | DbTest { .. }
        )
}

fn forwarded(p: &Principal) -> anyhow::Result<Forwarded> {
    Ok(match p {
        Principal::Owner => Forwarded::Owner,
        Principal::Client(k) => Forwarded::Device { key: k.to_string() },
        Principal::LanOpen => Forwarded::LanOpen,
        Principal::User { email, role } => Forwarded::User {
            email: email.clone(),
            role: *role,
        },
        _ => anyhow::bail!("not allowed"),
    })
}

impl Daemon {
    pub(super) fn is_control_plane(&self) -> bool {
        self.db.is_some()
    }

    /// The machine that holds the fleet's state.
    pub(super) fn control_plane(&self) -> Option<MachineInfo> {
        let cp = self.fleet.lock().unwrap().control_plane()?;
        match cp == self.identity.public() {
            true => Some(self.machine_info()),
            false => self
                .other_machines()
                .into_iter()
                .find(|m| m.id == cp.to_string()),
        }
    }

    /// Whether the fleet log now names another control plane than the one
    /// this process started as: dined then restarts to take its new role.
    pub(super) fn role_changed(&self) -> bool {
        let cp = self.fleet.lock().unwrap().control_plane();
        (cp == Some(self.identity.public())) != self.is_control_plane()
    }

    /// Refuses `r` while dined waits to restart in the role the fleet log
    /// now gives it: neither its old role's state (its own credentials, when
    /// it was the control plane) nor a role it has not taken yet answers.
    pub fn refuse_while_role_moves(&self, r: &Request) -> anyhow::Result<()> {
        if self.role_changed() && of_fleet_state(r) {
            anyhow::bail!(
                "{} is restarting in its new role in the fleet; ask again in a moment",
                self.name()
            );
        }
        Ok(())
    }

    /// Stops dined when the fleet log names another control plane.
    pub(super) fn check_role(&self) {
        let waiting = self
            .handing_over
            .lock()
            .unwrap()
            .is_some_and(|(_, until)| std::time::Instant::now() < until);
        if self.role_changed() && !waiting {
            tracing::warn!("the fleet's control plane moved; dined restarts in its new role");
            self.role_moved.notify_one();
        }
    }

    /// On a worker: whether the control plane's profile has reached it.
    pub(super) fn profile_from_cp(&self) -> bool {
        self.cp_profile.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// On a worker: the control plane said its profile is `head`. Either
    /// this machine has it already, or it fetches it now.
    pub(super) fn cp_profile_head(
        self: &Arc<Self>,
        head: Option<dine_proto::profile::Head>,
        m: MachineInfo,
    ) {
        let Some(head) = head else { return };
        if head.newer_than(&self.profile_head()) {
            self.pull_if_newer(Some(head), m);
        } else {
            self.profile_reached();
        }
    }

    /// Whether `m` is the control plane, and this machine a worker that
    /// takes the profile from it.
    pub(super) fn is_from_control_plane(&self, m: &MachineInfo) -> bool {
        !self.is_control_plane()
            && self
                .fleet
                .lock()
                .unwrap()
                .control_plane()
                .is_some_and(|k| k.to_string() == m.id)
    }

    /// The control plane, and a connection to it: the one kept from
    /// before while it is open, else a new one.
    async fn cp_conn(&self) -> anyhow::Result<(MachineInfo, iroh::endpoint::Connection)> {
        let cp = self.control_plane().ok_or_else(|| {
            anyhow::anyhow!("this fleet has no control plane: run dine machine set --control-plane on one machine")
        })?;
        let cached = self.cp_conn.lock().unwrap().clone();
        if let Some(c) = cached.filter(|c| c.close_reason().is_none()) {
            return Ok((cp, c));
        }
        let wait = cp_connect();
        let c = tokio::time::timeout(wait, self.dial(&cp, net::FLEET_ALPN))
            .await
            .map_err(|_| anyhow::anyhow!("no answer in {}s", wait.as_secs()))??;
        *self.cp_conn.lock().unwrap() = Some(c.clone());
        Ok((cp, c))
    }

    /// A new stream to the control plane with `req` sent on it, tried on a
    /// new connection when the kept one fails before `req` is sent.
    async fn cp_stream(
        &self,
        req: &Request,
    ) -> anyhow::Result<(MachineInfo, impl crate::client::Stream)> {
        let mut last = None;
        for _ in 0..2 {
            let (cp, conn) = match self.cp_conn().await {
                Ok(c) => c,
                Err(e) => {
                    last = Some(e);
                    continue;
                }
            };
            match net::open_stream(&conn).await {
                Ok(mut s) => match crate::wire::write_frame(&mut s, req).await {
                    Ok(()) => return Ok((cp, s)),
                    Err(e) => last = Some(e),
                },
                Err(e) => last = Some(e),
            }
            *self.cp_conn.lock().unwrap() = None;
        }
        let cp = self.control_plane().map_or_else(String::new, |m| m.name);
        let why = last.map_or_else(String::new, |e| format!(" ({e:#})"));
        anyhow::bail!("the control plane {cp} cannot be reached{why}: {DOWN}")
    }

    /// Sends `req` to the control plane on its own stream and returns its
    /// answer. Fails, naming the control plane, when it cannot be reached.
    /// A request that may be asked again is, once, on a new connection,
    /// when no answer comes on the kept one; a `Propose` is not, so a slow
    /// model is not asked twice, and is waited for longer than the control
    /// plane lets its model take, so the control plane's own error arrives.
    pub(super) async fn ask_cp(&self, req: &Request) -> anyhow::Result<Response> {
        let (wait, again) = match req {
            Request::ToControlPlane { request, .. }
                if matches!(**request, Request::Propose { .. }) =>
            {
                (crate::intent::limits().total + CP_MARGIN, false)
            }
            _ => (CP_ANSWER, true),
        };
        let mut last = None;
        for _ in 0..2 {
            let (cp, mut s) = self.cp_stream(req).await?;
            let answered = tokio::time::timeout(wait, crate::wire::read_frame(&mut s)).await;
            let e = match answered {
                Ok(Ok(r)) => return Ok(r),
                Ok(Err(e)) => e,
                Err(_) => anyhow::anyhow!("no answer in {}s", wait.as_secs()),
            };
            *self.cp_conn.lock().unwrap() = None;
            last = Some((cp, e));
            if !again {
                break;
            }
        }
        let (cp, e) = last.expect("asked at least once");
        anyhow::bail!(
            "the control plane {} cannot be reached ({e:#}): {DOWN}",
            cp.name
        )
    }

    /// On a worker: a streamed `Propose`, asked of the control plane, its
    /// frames written to `w` as they come, up to its answer. A control
    /// plane that does not stream sends only the answer.
    pub(super) async fn propose_from_cp(
        &self,
        w: &mut (impl tokio::io::AsyncWrite + Unpin),
        text: String,
        catalog: dine_proto::ProposeCatalog,
        p: &Principal,
    ) -> anyhow::Result<()> {
        let fwd = Request::ToControlPlane {
            from: forwarded(p)?,
            machine: self.identity.public().to_string(),
            request: Box::new(Request::Propose {
                text: text.clone(),
                catalog: catalog.clone(),
                stream: true,
            }),
            proof: self.proof_for(
                &Request::Propose {
                    text,
                    catalog,
                    stream: true,
                },
                p,
            ),
        };
        let wait = crate::intent::limits().total + CP_MARGIN;
        let relayed = async {
            let (cp, mut s) = self.cp_stream(&fwd).await?;
            let end = tokio::time::Instant::now() + wait;
            loop {
                let r: Response = tokio::time::timeout_at(end, crate::wire::read_frame(&mut s))
                    .await
                    .map_err(|_| anyhow::anyhow!("no answer in {}s", wait.as_secs()))
                    .and_then(|r| r)
                    .map_err(|e| {
                        anyhow::anyhow!("the control plane {} stopped answering ({e:#})", cp.name)
                    })?;
                let more = matches!(r, Response::ProposeStep { .. });
                crate::wire::write_frame(&mut *w, &r).await?;
                if !more {
                    return anyhow::Ok(());
                }
            }
        };
        if let Err(e) = relayed.await {
            let message = format!("{e:#}");
            crate::wire::write_frame(w, &Response::Error { message }).await?;
        }
        Ok(())
    }

    /// `ask_cp`, with an error answer as an error.
    pub(super) async fn ask_cp_ok(&self, req: &Request) -> anyhow::Result<Response> {
        match self.ask_cp(req).await? {
            Response::Error { message } => anyhow::bail!(message),
            r => Ok(r),
        }
    }

    /// Passes a client's request for the fleet's state to the control
    /// plane, with its asker's signature (`proof_for`).
    pub(super) async fn to_control_plane(
        &self,
        req: Request,
        p: &Principal,
    ) -> anyhow::Result<Response> {
        let proof = self.proof_for(&req, p);
        let fwd = Request::ToControlPlane {
            from: forwarded(p)?,
            machine: self.identity.public().to_string(),
            request: Box::new(req),
            proof,
        };
        self.ask_cp(&fwd).await
    }

    /// The signature the control plane needs on `req` from `p`: the one
    /// the request came with (a device's, or the CLI's device key's), else,
    /// for a person or the app on this machine's own LAN-open port, this
    /// machine's sign-in gateway's, for that person. None when there is
    /// neither, or nothing needs one.
    pub(super) fn proof_for(&self, req: &Request, p: &Principal) -> Option<GrantProof> {
        if unsigned_ok(req) {
            return None;
        }
        if let Some(proof) = super::grants::current_proof() {
            return Some(proof);
        }
        if !matches!(p, Principal::User { .. } | Principal::LanOpen) {
            return None;
        }
        let key = self.gateway.as_ref()?.key();
        let mut v = serde_json::to_value(req).ok()?;
        let me = self.identity.public().to_string();
        crate::grants::sign(key, &me, p.email().as_deref(), &mut v)
            .then(|| crate::grants::proof_of(&v))
            .flatten()
    }

    /// On the control plane: a request worker `machine` passed on, answered
    /// with the rights of whoever asked the worker, proved by their
    /// signature when it changes anything.
    pub async fn from_worker(
        self: &Arc<Self>,
        from: Forwarded,
        machine: String,
        req: Request,
        proof: Option<GrantProof>,
    ) -> anyhow::Result<Response> {
        let p = self.worker_asker(from, &machine, &req, proof.as_ref())?;
        match req {
            Request::AgentDefStart { id, prompt, files } => {
                self.agent_def_start(&id, prompt, files, &p, &machine).await
            }
            // Checked against the plug-in on the worker, where it is
            // installed: this machine may not have it.
            r @ Request::CredPluginAdd { .. } => self.cred_plugin_add(r, &p),
            other => self.handle(other, &p).await,
        }
    }

    /// On the control plane: whoever asked worker `machine` that passed
    /// `req` on, once they may ask it here. A request
    /// that changes the fleet's state needs `proof`, its asker's signature:
    /// a device of the fleet's, made for that worker, recently, used once,
    /// asking for exactly `req`; the asker is then that device, or the
    /// person a sign-in gateway signed for, whatever the worker says
    /// (`from`). Anything else is answered with `from`'s rights only when it
    /// changes nothing (`unsigned_ok`).
    pub fn worker_asker(
        &self,
        from: Forwarded,
        machine: &str,
        req: &Request,
        proof: Option<&GrantProof>,
    ) -> anyhow::Result<Principal> {
        if !self.is_control_plane() {
            anyhow::bail!("{} is not the fleet's control plane", self.name());
        }
        if !for_control_plane(req) {
            anyhow::bail!("not allowed");
        }
        if !unsigned_ok(req) {
            let (p, signed) = self.forwarded_signer(machine, req, proof)?;
            // What the signer asked is what they may ask.
            if !crate::authz::authorize(&p, &signed, super::now()) {
                anyhow::bail!("not allowed");
            }
            self.member_scope(&p, &signed).map_err(anyhow::Error::msg)?;
            self.member_scope(&p, req).map_err(anyhow::Error::msg)?;
            return Ok(p);
        }
        let p = match from {
            Forwarded::Owner => Principal::Owner,
            Forwarded::LanOpen => Principal::LanOpen,
            Forwarded::User { email, .. } => {
                self.listed_person(&email).map_err(anyhow::Error::msg)?
            }
            Forwarded::Device { key } => {
                let k: iroh::PublicKey = key.parse()?;
                if !self.is_client(&k) {
                    anyhow::bail!("this device was removed from the fleet");
                }
                Principal::Client(k)
            }
        };
        if !crate::authz::authorize(&p, req, super::now()) {
            anyhow::bail!("not allowed");
        }
        self.member_scope(&p, req).map_err(anyhow::Error::msg)?;
        Ok(p)
    }

    /// Who signed `proof` for worker `machine`, and what: a device of the
    /// fleet, or the person a sign-in gateway signed for (a gateway only),
    /// asking for `req`. The signature's nonce is used up.
    fn forwarded_signer(
        &self,
        machine: &str,
        req: &Request,
        proof: Option<&GrantProof>,
    ) -> anyhow::Result<(Principal, Request)> {
        let Some(GrantProof::Signed { signature, request }) = proof else {
            anyhow::bail!(
                "a worker changes nothing on the control plane for anyone without their signature: ask from the app, on the control plane, or sign this machine's CLI in as a device (dine device key; the control plane admits it). A CLI signed in already that gets this is on a worker whose dined is too old to pass signatures on: update that machine (dine update shows what each machine runs)"
            );
        };
        let v = crate::grants::verify(signature, request, machine, super::now_ms())
            .map_err(anyhow::Error::msg)?;
        if !self.is_client(&v.key) {
            anyhow::bail!("signed by a key that is no device of the fleet");
        }
        if !asks_for(&v.request, req) {
            anyhow::bail!("the signature is for another request than the one passed on");
        }
        let p = self
            .signed_principal(&v.key, v.as_user.as_deref())
            .map_err(anyhow::Error::msg)?;
        // A change is taken once; a read may be asked again.
        if !reads(req) && !self.ledger_use_nonce(&v.nonce)? {
            anyhow::bail!("that signed request was used already");
        }
        Ok((p, v.request))
    }

    // Credentials for sandboxes.

    /// Every credential, without values: what choosing a new sandbox's
    /// grants needs.
    pub(super) async fn known_credentials(&self) -> anyhow::Result<Vec<Credential>> {
        if self.is_control_plane() {
            return Ok(self.vault.list()?);
        }
        let r = self
            .ask_cp_ok(&Request::CpCredentials {
                names: None,
                workspace: None,
                proofs: vec![],
                removed: false,
                ask: vec![],
                born: None,
            })
            .await?;
        held_from(r)
    }

    /// The credentials sandbox `w` is granted, with their values, kept in
    /// memory for every msb call on it. On the control plane they are read
    /// from the database; on a worker, asked of the control plane.
    pub(super) async fn hold_credentials(&self, w: &Workspace) -> anyhow::Result<Vec<Credential>> {
        let names = &w.policy.credentials;
        // A sandbox about to boot gets cloud tokens that last.
        if self.is_control_plane() && !names.is_empty() {
            self.mint_clouds(Some(names)).await;
        }
        // A sandbox with no credential but a proof (its Chrome profiles) still
        // hands the proof on.
        let got = match (
            self.is_control_plane(),
            names.is_empty() && w.policy.ask.is_empty() && w.proofs.is_empty(),
        ) {
            (true, true) => Vec::new(),
            // On a worker, a sandbox left with no credential (a revoke of
            // its last one) tells the control plane, whose ledger would
            // otherwise still hand out what it held.
            (false, true) => {
                // Or one granted with approval until now, which holds no value.
                let had = self
                    .held
                    .lock()
                    .unwrap()
                    .get(&w.id)
                    .is_some_and(|h| !h.is_empty())
                    || self
                        .get(&w.id)
                        .is_some_and(|old| !old.policy.ask.is_empty());
                if had {
                    self.ask_cp_ok(&Request::CpCredentials {
                        names: Some(vec![]),
                        workspace: Some(w.id.clone()),
                        proofs: vec![],
                        removed: false,
                        ask: vec![],
                        born: None,
                    })
                    .await?;
                }
                Vec::new()
            }
            (true, false) => self
                .vault
                .list()?
                .into_iter()
                .filter(|c| names.contains(&c.name))
                .collect(),
            (false, false) => {
                let answer = self
                    .ask_cp_ok(&Request::CpCredentials {
                        names: Some(names.clone()),
                        workspace: Some(w.id.clone()),
                        proofs: w.proofs.clone(),
                        removed: false,
                        ask: w.policy.ask.clone(),
                        born: w.born.clone(),
                    })
                    .await?;
                if let Response::HeldCredentials { ask, .. } = &answer {
                    self.held_ask
                        .lock()
                        .unwrap()
                        .insert(w.id.clone(), ask.clone());
                }
                let got = held_from(answer)?;
                // The control plane recorded them: they are not sent again.
                if !w.proofs.is_empty() {
                    let sent = w.proofs.clone();
                    self.update(&w.id, |w| w.proofs.retain(|p| !sent.contains(p)));
                }
                got
            }
        };
        self.tell_gone_grants(w, &got);
        self.held.lock().unwrap().insert(w.id.clone(), got.clone());
        self.held_stale.lock().unwrap().remove(&w.id);
        self.save_held();
        Ok(got)
    }

    /// Credentials sandbox `w` is granted whose values did not come (`got`
    /// is what came): deleted, not yet on a control plane just taken over,
    /// or withheld by the control plane. The sandbox starts without them and
    /// keeps the grants, which only a revoke or its removal ends; the
    /// owners are told once (docs/design/grants.md).
    fn tell_gone_grants(&self, w: &Workspace, got: &[Credential]) {
        // Only grants already saved: `w` may be a change being checked
        // (`update_policy`), which a refusal leaves unsaved.
        let Some(saved) = self.get(&w.id) else { return };
        let gone: Vec<&String> = w
            .policy
            .credentials
            .iter()
            .filter(|n| saved.policy.credentials.contains(n))
            .filter(|n| !got.iter().any(|c| &c.name == *n))
            .collect();
        for c in got {
            self.grant_well(w, &c.name, MISSING);
        }
        for c in gone {
            self.tell_grant(
                w,
                c,
                MISSING,
                format!(
                    "Sandbox {} ({}) was given {c}, but {} could not get its value, so it runs without it. The grant is kept: it works again once the credential is back. Revoke it in the sandbox's settings if it is gone for good.",
                    w.id,
                    w.name,
                    self.name()
                ),
            );
        }
    }

    /// On a worker: keeps what its sandboxes hold, sealed under the key
    /// that never sits in the data directory (`crate::state::key`), so a
    /// restart while the control plane is away still serves them. A copy
    /// of the data directory holds nothing readable.
    fn save_held(&self) {
        if self.is_control_plane() {
            return;
        }
        let r = (|| -> anyhow::Result<()> {
            let key = crate::state::Key::load(&crate::state::KeySource::from_env(&self.data_dir))?;
            let held: Vec<(WorkspaceId, Vec<Credential>)> = self
                .held
                .lock()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            let plain = serde_json::to_vec(&held)?;
            crate::fsutil::write_private(
                &self.data_dir.join(HELD_FILE),
                &key.seal(&plain, HELD_FILE),
            )?;
            Ok(())
        })();
        if let Err(e) = r {
            tracing::warn!("keeping the sandboxes' credentials for a restart: {e:#}");
        }
    }

    /// On a worker at start: what it kept sealed, for the sandboxes it
    /// still has, held until the control plane gives them again.
    pub(super) fn load_held(&self) {
        if self.is_control_plane() {
            return;
        }
        let Ok(sealed) = std::fs::read(self.data_dir.join(HELD_FILE)) else {
            return;
        };
        let kept = crate::state::Key::load(&crate::state::KeySource::from_env(&self.data_dir))
            .ok()
            .and_then(|k| k.open(&sealed, HELD_FILE))
            .and_then(|p| serde_json::from_slice::<Vec<(WorkspaceId, Vec<Credential>)>>(&p).ok());
        let Some(kept) = kept else {
            tracing::warn!(
                "the sealed copy of the sandboxes' credentials does not open; waiting for the control plane"
            );
            return;
        };
        let ws = self.workspaces.lock().unwrap();
        let mut held = self.held.lock().unwrap();
        let mut stale = self.held_stale.lock().unwrap();
        for (id, creds) in kept.into_iter().filter(|(id, _)| ws.contains_key(id)) {
            stale.insert(id.clone());
            held.insert(id, creds);
        }
    }

    /// The credentials sandbox `w` holds now, without asking anyone: on the
    /// control plane from the database, on a worker from memory.
    pub(super) fn held_credentials(&self, w: &Workspace) -> anyhow::Result<Vec<Credential>> {
        let names = &w.policy.credentials;
        if names.is_empty() {
            return Ok(Vec::new());
        }
        if self.is_control_plane() {
            return Ok(self
                .vault
                .list()?
                .into_iter()
                .filter(|c| names.contains(&c.name))
                .collect());
        }
        // What the last hold got, which may lack a granted value the
        // control plane did not give (`tell_gone_grants`): the sandbox runs
        // without that one, never fails for it.
        match self.held.lock().unwrap().get(&w.id) {
            // Only what it is granted now: a hold for a change that was
            // then refused may have left more.
            Some(h) => Ok(h
                .iter()
                .filter(|c| names.contains(&c.name))
                .cloned()
                .collect()),
            None => {
                let cp = self.control_plane().map_or_else(|| "?".into(), |m| m.name);
                anyhow::bail!(
                    "the credentials of {} are not loaded yet: they come from the control plane {cp}, \
                     which has not answered since this machine started",
                    w.id
                )
            }
        }
    }

    /// On a worker after a start: loads the credentials of every sandbox it
    /// adopted, trying again at once and then every 2 s until the control
    /// plane answers. Each sandbox's services take them as they come; calls
    /// made meanwhile wait.
    pub(super) async fn hold_all_loop(self: Arc<Self>) {
        if self.is_control_plane() {
            return;
        }
        let mut pause = Duration::from_millis(100);
        loop {
            let missing: Vec<Workspace> = {
                let held = self.held.lock().unwrap();
                let stale = self.held_stale.lock().unwrap();
                self.workspaces
                    .lock()
                    .unwrap()
                    .values()
                    .filter(|w| {
                        !w.policy.credentials.is_empty()
                            && (!held.contains_key(&w.id) || stale.contains(&w.id))
                    })
                    .cloned()
                    .collect()
            };
            let mut failed = false;
            for w in &missing {
                match self.hold_credentials(w).await {
                    Ok(_) if self.running(&w.id).is_ok() => {
                        self.ensure_services(&w.id);
                        self.ensure_ssh_relay(&w.id);
                    }
                    Ok(_) => {}
                    Err(e) => {
                        tracing::debug!("loading the credentials of {}: {e:#}", w.id);
                        failed = true;
                        break;
                    }
                }
            }
            if !failed {
                return;
            }
            tokio::time::sleep(pause).await;
            pause = (pause * 2).min(Duration::from_secs(2));
        }
    }

    /// On a worker: credentials changed on the control plane. Sandboxes
    /// holding them load them again; new OAuth access tokens then reach them
    /// live (`oauth_loop`).
    pub(super) async fn creds_changed(&self, names: &[String]) -> anyhow::Result<Response> {
        let affected: Vec<Workspace> = self
            .workspaces
            .lock()
            .unwrap()
            .values()
            .filter(|w| w.policy.credentials.iter().any(|c| names.contains(c)))
            .cloned()
            .collect();
        // One sandbox the control plane refuses does not keep the rest on
        // the old values; the first refusal is the answer.
        let mut failed = None;
        for w in &affected {
            let before = self.held.lock().unwrap().get(&w.id).cloned();
            let got = match self.hold_credentials(w).await {
                Ok(got) => got,
                Err(e) => {
                    tracing::warn!("loading the changed credentials of {}: {e:#}", w.id);
                    failed.get_or_insert(e);
                    continue;
                }
            };
            if !matches!(w.state, dine_proto::SandboxState::Running) {
                continue;
            }
            // A token its owner replaced: msb swaps in the new one live.
            // OAuth access tokens come through `oauth_loop`.
            let replaced = got.iter().filter(|c| {
                c.oauth.is_none()
                    && before
                        .iter()
                        .flatten()
                        .any(|b| b.name == c.name && b.value != c.value)
            });
            for c in replaced {
                self.give_value(w, c).await;
            }
        }
        self.oauth_wake.notify_one();
        match failed {
            Some(e) => Err(e),
            None => Ok(Response::Ok),
        }
    }

    /// Running sandbox `w` swaps `c`'s current value in from its next
    /// connection on, with no restart. A failure is logged: the sandbox
    /// gets the value when it next starts.
    pub(super) async fn give_value(&self, w: &Workspace, c: &Credential) {
        match self.rotate(w, c).await {
            Ok(how) => tracing::info!("{} has the new value of {}, {how}", w.id, c.name),
            Err(e) => tracing::warn!(
                "giving {} the new value of {}: {e:#}; it gets it when it next starts",
                w.id,
                c.name
            ),
        }
    }

    /// Running sandboxes holding any of `names` get what their services
    /// (clusters, databases) hold now: a changed one cuts its sessions and
    /// the next follows the new credential, with no restart.
    pub(super) fn refresh_services(self: &Arc<Self>, names: &[String]) {
        let ids: Vec<WorkspaceId> = self
            .workspaces
            .lock()
            .unwrap()
            .values()
            .filter(|w| w.policy.credentials.iter().any(|c| names.contains(c)))
            .map(|w| w.id.clone())
            .collect();
        for id in ids.iter().filter(|id| self.running(id).is_ok()) {
            self.ensure_services(id);
        }
    }

    /// On the control plane: tells the workers of every credential change.
    pub(super) async fn creds_changed_loop(self: Arc<Self>) {
        if !self.is_control_plane() {
            return;
        }
        loop {
            let names = self.vault.changes().await;
            // Its own sandboxes' proxies first, then the workers'.
            self.refresh_services(&names);
            self.tell_workers_creds_changed(names);
        }
    }

    fn tell_workers_creds_changed(self: &Arc<Self>, names: Vec<String>) {
        for m in self.other_machines() {
            let d = self.clone();
            let req = Request::CredsChanged {
                names: names.clone(),
            };
            tokio::spawn(async move {
                if let Err(e) = d.ask_peer_ok(&m, &req).await {
                    tracing::debug!("telling {} of changed credentials: {e:#}", m.name);
                }
            });
        }
    }

    /// One request to another machine of the fleet, on a new connection.
    pub(super) async fn ask_peer(
        &self,
        m: &MachineInfo,
        req: &Request,
    ) -> anyhow::Result<Response> {
        let conn = tokio::time::timeout(cp_connect(), self.dial(m, net::FLEET_ALPN))
            .await
            .map_err(|_| anyhow::anyhow!("{} did not answer", m.name))??;
        let r = tokio::time::timeout(CP_ANSWER, async {
            Client::from_stream(net::open_stream(&conn).await?)
                .request(req)
                .await
        })
        .await
        .map_err(|_| anyhow::anyhow!("{} did not answer in time", m.name))?;
        conn.close(0u32.into(), b"done");
        r
    }

    /// `ask_machine`, with an error answer as an error.
    pub(super) async fn ask_peer_ok(
        &self,
        m: &MachineInfo,
        req: &Request,
    ) -> anyhow::Result<Response> {
        match self.ask_peer(m, req).await? {
            Response::Error { message } => anyhow::bail!("{}: {message}", m.name),
            other => Ok(other),
        }
    }

    // The import of the old state.

    /// Only the machine the fleet log names as control plane takes this
    /// machine's old state, and only once this dined no longer runs as it.
    /// Whether `p` is the fleet's control plane: scheduled runs are started,
    /// checked and cleaned up on a machine only at its word, never another
    /// machine's, which could otherwise remove every sandbox of the fleet.
    pub(super) fn sent_by_control_plane(&self, p: &Principal) -> anyhow::Result<()> {
        let cp = self.fleet.lock().unwrap().control_plane();
        match p {
            Principal::Machine(k) if Some(*k) == cp => Ok(()),
            _ => anyhow::bail!("only the fleet's control plane runs scheduled runs here"),
        }
    }

    fn asked_by_control_plane(&self, p: &Principal) -> anyhow::Result<()> {
        let cp = self.fleet.lock().unwrap().control_plane();
        match p {
            Principal::Machine(k) if Some(*k) == cp => {}
            _ => anyhow::bail!("only the fleet's control plane takes this machine's old state"),
        }
        if self.is_control_plane() {
            anyhow::bail!(
                "{} still runs as the control plane; it hands its state over once it restarts \
                 as a worker",
                self.name()
            );
        }
        Ok(())
    }

    fn keys(&self) -> KeySource {
        KeySource::from_env(&self.data_dir)
    }

    /// On a machine asked by the control plane: the state it kept before,
    /// its old database whole.
    pub(super) fn state_export(&self, p: &Principal) -> anyhow::Result<Response> {
        self.asked_by_control_plane(p)?;
        let workspaces = self.workspaces.lock().unwrap().clone();
        let b = Bundle::read(&self.data_dir, &self.keys(), &workspaces, true)?;
        tracing::info!(
            "the control plane asked for this machine's old state: {}",
            b.manifest().summary()
        );
        Ok(Response::StateExport {
            bundle: Secret(serde_json::to_string(&b)?),
        })
    }

    pub(super) fn state_blob(
        &self,
        p: &Principal,
        sha256: &str,
        offset: u64,
    ) -> anyhow::Result<Response> {
        self.asked_by_control_plane(p)?;
        let legacy = crate::blobs::Blobs::new(self.data_dir.join("profile-blobs"));
        let body = match legacy.get(sha256) {
            Ok(b) => b,
            Err(_) => {
                let db = old_database(&self.data_dir, &self.keys())?;
                let found = match &db {
                    Some(db) => match db.blob_get(sha256)? {
                        Some(b) => Some(b),
                        // A Chrome profile's archive, sealed there.
                        None => chrome_archive_by_sha(db, sha256)?,
                    },
                    None => None,
                };
                found.ok_or_else(|| anyhow::anyhow!("no profile contents {sha256}"))?
            }
        };
        let size = body.len() as u64;
        let from = offset.min(size) as usize;
        let to = (from + dine_proto::profile::CHUNK).min(body.len());
        Ok(Response::ProfileBlob {
            data: BASE64.encode(&body[from..to]),
            size,
        })
    }

    /// From a control plane that does not confirm what it stored.
    pub(super) fn state_drop(&self) -> anyhow::Result<Response> {
        anyhow::bail!(
            "this machine lets go of its old state only once the control plane confirms what it \
             stored: update dine on the control plane"
        )
    }

    /// On a worker: the control plane stored its old state and confirmed
    /// what it got.
    pub(super) fn state_release(
        &self,
        p: &Principal,
        manifest: &Manifest,
    ) -> anyhow::Result<Response> {
        self.asked_by_control_plane(p)?;
        let workspaces = self.workspaces.lock().unwrap().clone();
        match release(&self.data_dir, &self.keys(), &workspaces, manifest) {
            Ok(summary) => {
                tracing::info!(
                    "the control plane confirmed it holds this machine's old state ({summary}); \
                     removed it here"
                );
                Ok(Response::Ok)
            }
            Err(e) => {
                tracing::error!("not removing this machine's old state: {e:#}");
                Err(e)
            }
        }
    }

    /// On the control plane: whether it still has what it confirmed taking
    /// from the asking machine.
    pub(super) fn state_verify(
        &self,
        p: &Principal,
        manifest: &Manifest,
    ) -> anyhow::Result<Response> {
        let (Some(db), Principal::Machine(k)) = (&self.db, p) else {
            anyhow::bail!("{} is not the fleet's control plane", self.name());
        };
        let taken: Manifest = db
            .secret_get(&manifest_key(&k.to_string()))?
            .map(|s| serde_json::from_str(&s))
            .transpose()?
            .ok_or_else(|| anyhow::anyhow!("the control plane has no record of taking it over"))?;
        if let Some(why) = manifest.first_missing_from(&taken) {
            anyhow::bail!("the control plane did not take all of it over ({why} there)");
        }
        Ok(Response::Ok)
    }

    /// On a worker: each backup of its old database the control plane
    /// confirms it holds is deleted; why the others stay.
    async fn check_backups(&self) -> Vec<String> {
        let mut out = Vec::new();
        for path in backups(&self.data_dir) {
            let checked = async {
                let manifest = backup_manifest(&path, &self.keys())?;
                self.ask_cp_ok(&Request::StateVerify { manifest }).await?;
                remove_backup(&path)?;
                anyhow::Ok(())
            };
            match checked.await {
                Ok(()) => tracing::info!(
                    "the control plane holds everything in {}; deleted it",
                    path.display()
                ),
                Err(e) => out.push(format!(
                    "{} (backup {} kept): {e:#}",
                    self.name(),
                    path.display()
                )),
            }
        }
        out
    }

    fn handover_result(&self, machine: &str, r: Result<(), String>) {
        let mut h = self.handover.lock().unwrap();
        match r {
            Ok(()) => h.remove(machine),
            Err(e) => h.insert(machine.to_owned(), e),
        };
    }

    /// On the control plane: imports the old state of every machine not
    /// imported yet, then has each let go of its copy once it agrees with
    /// what was stored. Runs with the fleet sync.
    pub(super) async fn import_from_workers(self: &Arc<Self>) {
        let Some(db) = self.db.clone() else { return };
        for m in self.other_machines() {
            match db.imported(&m.id) {
                Ok(false) => {}
                _ => continue,
            }
            let r = match self.import_one(&db, &m).await {
                Ok(summary) => {
                    tracing::info!("imported the old state of {}: {summary}", m.name);
                    Ok(())
                }
                Err(e) => {
                    let e = without_name(&m, &e);
                    tracing::warn!("importing the old state of {}: {e}", m.name);
                    Err(format!(
                        "its old state is not taken over yet and stays there: {e}"
                    ))
                }
            };
            self.handover_result(&m.id, r);
        }
        for id in db.imports_not_dropped().unwrap_or_default() {
            let Some(m) = self.other_machines().into_iter().find(|m| m.id == id) else {
                continue;
            };
            let manifest = match db.secret_get(&manifest_key(&id)) {
                Ok(Some(s)) => serde_json::from_str::<Manifest>(&s).ok(),
                _ => None,
            };
            // Imported by a dine that kept no manifest: that machine keeps its copy.
            let Some(manifest) = manifest else { continue };
            let r = match self
                .ask_peer_ok(&m, &Request::StateRelease { manifest })
                .await
            {
                Ok(_) => db.mark_dropped(&id).map_err(|e| format!("{e:#}")),
                Err(e) => {
                    let e = without_name(&m, &e);
                    tracing::warn!("{} keeps its old state: {e}", m.name);
                    Err(format!("it keeps its old state: {e}"))
                }
            };
            self.handover_result(&m.id, r);
        }
    }

    async fn import_one(self: &Arc<Self>, db: &Arc<Db>, m: &MachineInfo) -> anyhow::Result<String> {
        let bundle: Bundle = match self.ask_peer_ok(m, &Request::StateExport).await? {
            Response::StateExport { bundle } => serde_json::from_str(&bundle.0)?,
            other => anyhow::bail!("unexpected reply {other:?}"),
        };
        let mut blobs = HashMap::new();
        for sha in &bundle.files {
            let ask = |sha256: String, offset| Request::StateBlob { sha256, offset };
            let request = |req: Request| async move { self.ask_peer_ok(m, &req).await };
            let body = crate::blobs::download_with(
                request,
                sha,
                ask,
                dine_proto::profile::MAX_FILE as u64,
            )
            .await?;
            blobs.insert(sha.clone(), body);
        }
        let mut chrome = HashMap::new();
        for c in &bundle.chrome {
            let ask = |sha256: String, offset| Request::StateBlob { sha256, offset };
            let request = |req: Request| async move { self.ask_peer_ok(m, &req).await };
            let body = crate::blobs::download_with(
                request,
                &c.archive,
                ask,
                2 * crate::chrome_profile::MAX_SIZE as u64,
            )
            .await?;
            chrome.insert(c.archive.clone(), body);
        }
        let me = self.identity.public().to_string();
        let summary = import(db, &m.id, &m.name, bundle, &blobs, &chrome, &me)?;
        self.reload_state()?;
        Ok(summary)
    }

    /// After an import: the profile and schedules as the database has them.
    fn reload_state(self: &Arc<Self>) -> anyhow::Result<()> {
        let Some(db) = &self.db else { return Ok(()) };
        // Each is read under the lock its edits take: one read before and
        // put in place after an edit would undo that edit here, though the
        // database keeps it (a person just added, a schedule just saved).
        {
            let mut g = self.schedules.lock().unwrap();
            let loaded = db.schedules_load()?;
            reload_hold();
            *g = loaded;
        }
        {
            let _one = self.profile_edits.lock().unwrap();
            let p = super::profile::from_db(db, &self.profile_blobs);
            self.profile_unreadable
                .store(p.is_err(), std::sync::atomic::Ordering::SeqCst);
            *self.profile.lock().unwrap() = p.unwrap_or_default();
        }
        self.fleet_changes.send_modify(|v| *v += 1);
        self.profile_changed.notify_one();
        self.schedules_wake.notify_one();
        Ok(())
    }

    /// How the control plane is: asked of it, from a worker.
    pub(super) async fn control_plane_status(&self) -> anyhow::Result<Response> {
        let cp = self
            .control_plane()
            .ok_or_else(|| anyhow::anyhow!("this fleet has no control plane"))?;
        if let Some(db) = &self.db {
            let machines = self.other_machines();
            let not_imported = machines
                .iter()
                .filter(|m| !db.imported(&m.id).unwrap_or(false))
                .map(|m| m.name.clone())
                .collect();
            let me = self.identity.public().to_string();
            let import_errors = self
                .handover
                .lock()
                .unwrap()
                .iter()
                .map(|(id, e)| {
                    let name = match *id == me {
                        true => self.name(),
                        false => machines
                            .iter()
                            .find(|m| m.id == *id)
                            .map_or_else(|| id.clone(), |m| m.name.clone()),
                    };
                    format!("{name}: {e}")
                })
                .collect();
            let key_from_systemd = std::env::var_os("CREDENTIALS_DIRECTORY")
                .is_some_and(|d| Path::new(&d).join(crate::state::CREDENTIAL).exists());
            return Ok(Response::ControlPlaneStatus {
                status: dine_proto::control::Status {
                    id: cp.id,
                    name: cp.name,
                    here: true,
                    reachable: true,
                    error: None,
                    key_from_systemd,
                    not_imported,
                    conflicts: db.conflicts()?.len(),
                    import_errors,
                },
            });
        }
        let mut status = match self.ask_cp_ok(&Request::ControlPlaneStatus).await {
            Ok(Response::ControlPlaneStatus { status }) => dine_proto::control::Status {
                here: false,
                ..status
            },
            Ok(other) => anyhow::bail!("unexpected reply {other:?}"),
            Err(e) => dine_proto::control::Status {
                id: cp.id,
                name: cp.name,
                error: Some(format!("{e:#}")),
                ..Default::default()
            },
        };
        // A worker shows what the control plane says of it, and the
        // backups it still keeps.
        let mine = format!("{}: ", self.name());
        status.import_errors.retain(|e| e.starts_with(&mine));
        status.import_errors.extend(self.check_backups().await);
        Ok(Response::ControlPlaneStatus { status })
    }

    pub(super) fn conflict_list(&self) -> anyhow::Result<Response> {
        let db = self
            .db
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("not the control plane"))?;
        let conflicts = db
            .conflicts()?
            .into_iter()
            .map(|c| ImportConflict {
                id: c.id,
                machine: self
                    .other_machines()
                    .into_iter()
                    .find(|m| m.id == c.machine)
                    .map_or(c.machine, |m| m.name),
                kind: c.kind,
                name: c.name,
                kept_as: c.kept_as,
                detail: c.detail,
                at_ms: c.at_ms,
            })
            .collect();
        Ok(Response::Conflicts { conflicts })
    }

    pub(super) fn conflict_dismiss(&self, id: i64) -> anyhow::Result<Response> {
        let db = self
            .db
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("not the control plane"))?;
        if !db.conflict_dismiss(id)? {
            anyhow::bail!("no conflict {id}");
        }
        Ok(Response::Ok)
    }

    /// Hands the control plane over to machine `to` in the fleet log: the
    /// owner at the control plane only, since the owner at a worker is
    /// whoever controls that worker. dined then restarts to take the role;
    /// so does the new control plane once the log reaches it.
    pub(super) async fn control_plane_set(
        self: &Arc<Self>,
        to: Option<&str>,
    ) -> anyhow::Result<Response> {
        let me = self.identity.public();
        let target = match to {
            Some(t) => self.find_machine(t)?,
            None => self.machine_info(),
        };
        let target_info = target.clone();
        let target: iroh::PublicKey = target.id.parse()?;
        let cp_name = self.control_plane().map_or_else(|| "?".into(), |m| m.name);
        let my_name = self.name();
        {
            let mut f = self.fleet.lock().unwrap();
            let cp = f.control_plane();
            if cp == Some(target) {
                return Ok(Response::Ok);
            }
            if cp != Some(me) {
                anyhow::bail!(
                    "only the control plane hands its role on, and the owner at {my_name} is whoever controls it: on the control plane {cp_name}, run: dine machine set --control-plane --to {}",
                    target_info.name
                );
            }
            f.hand_over(&self.identity, target, super::now())?;
        }
        // This machine restarts in its new role only once the machine taking
        // over has heard of it (told now, or asking for the log itself), or
        // a minute passed: restarted at once, nobody might know.
        *self.handing_over.lock().unwrap() =
            Some((target, std::time::Instant::now() + HANDOVER_WAIT));
        self.save_fleet()?;
        let d = self.clone();
        tokio::spawn(async move {
            let until = tokio::time::Instant::now() + HANDOVER_WAIT;
            while tokio::time::Instant::now() < until && d.still_handing_over() {
                let told =
                    tokio::time::timeout(Duration::from_secs(10), d.push_fleet(&target_info)).await;
                if matches!(told, Ok(Ok(()))) {
                    break;
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            d.handed_over();
        });
        Ok(Response::Ok)
    }

    fn still_handing_over(&self) -> bool {
        self.handing_over.lock().unwrap().is_some()
    }

    /// The machine this control plane handed its role to has heard of it
    /// (or the wait is over): this machine restarts in its new role.
    pub(super) fn handed_over(&self) {
        *self.handing_over.lock().unwrap() = None;
        self.check_role();
    }

    /// Whether `from`, syncing the fleet log, is the machine this control
    /// plane is handing its role to: it then holds the handover.
    pub(super) fn handover_heard_by(&self, from: &iroh::PublicKey) -> bool {
        self.handing_over
            .lock()
            .unwrap()
            .is_some_and(|(to, _)| to == *from)
    }
}

/// How long a control plane that handed its role on waits for the machine
/// taking it to hear of it before it restarts as a worker anyway.
const HANDOVER_WAIT: Duration = Duration::from_secs(60);

/// `e` from machine `m`, without the name `ask_peer_ok` puts first: the
/// status names the machine itself.
fn without_name(m: &MachineInfo, e: &anyhow::Error) -> String {
    let e = format!("{e:#}");
    match e.strip_prefix(&format!("{}: ", m.name)) {
        Some(rest) => rest.to_owned(),
        None => e,
    }
}

pub(super) fn without_secrets(o: crate::oauth::Refresh) -> crate::oauth::Refresh {
    crate::oauth::Refresh {
        client_secret: String::new(),
        refresh_token: String::new(),
        ..o
    }
}

pub(super) fn held_from(r: Response) -> anyhow::Result<Vec<Credential>> {
    match r {
        Response::HeldCredentials { credentials, .. } => Ok(serde_json::from_str(&credentials.0)?),
        other => anyhow::bail!("unexpected reply {other:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A data directory holding an old control plane's database with one
    /// credential, and the key it was sealed with.
    fn old_control_plane() -> (std::path::PathBuf, KeySource) {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("dine-release-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let keys = KeySource {
            credentials_dir: None,
            file: dir.join("db.key"),
            data_dir: dir.join("data"),
        };
        std::fs::create_dir_all(&keys.data_dir).unwrap();
        let db = Db::open(&keys.data_dir.join(DB_FILE), Key::load(&keys).unwrap()).unwrap();
        let c: Credential = serde_json::from_value(serde_json::json!({
            "name": "github", "env": "GH_TOKEN", "hosts": ["api.github.com"],
            "value": "placeholder-value",
        }))
        .unwrap();
        db.credential_put(&c).unwrap();
        (dir, keys)
    }

    #[test]
    fn a_confirmation_of_less_than_the_old_database_holds_deletes_nothing() {
        let (dir, keys) = old_control_plane();
        let data = &keys.data_dir;
        // What the new control plane got when it read only the JSON files.
        let e = release(data, &keys, &BTreeMap::new(), &Manifest::default()).unwrap_err();
        assert!(format!("{e:#}").contains("credential:github"), "{e:#}");
        assert!(data.join(DB_FILE).exists());
        assert!(backups(data).is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_old_database_that_does_not_open_is_an_error_not_an_empty_state() {
        let (dir, keys) = old_control_plane();
        std::fs::remove_file(&keys.file).unwrap();
        let e = Bundle::read(&keys.data_dir, &keys, &BTreeMap::new(), true)
            .err()
            .expect("reading fails");
        assert!(format!("{e:#}").contains("key"), "{e:#}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_matching_confirmation_keeps_a_dated_backup_that_holds_everything() {
        let (dir, keys) = old_control_plane();
        let data = &keys.data_dir;
        let b = Bundle::read(data, &keys, &BTreeMap::new(), true).unwrap();
        release(data, &keys, &BTreeMap::new(), &b.manifest()).unwrap();
        assert!(!data.join(DB_FILE).exists());
        let kept = backups(data);
        assert_eq!(kept.len(), 1, "{kept:?}");
        assert_eq!(backup_manifest(&kept[0], &keys).unwrap(), b.manifest());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A machine that joins brings its GitHub connection under a
    /// name the fleet has for another; its parts stay parts of its own.
    #[test]
    fn parts_follow_their_connection_when_an_import_renames_it() {
        let app = |name: &str, client: &str, from: Option<&str>, repos: &[&str]| {
            let c: Credential = serde_json::from_value(serde_json::json!({
                "name": name, "env": "GH_TOKEN", "hosts": ["api.github.com"],
                "value": format!("ghs_{client}_{name}"), "headers": ["Authorization"],
                "oauth": {
                    "token_url": "http://127.0.0.1:1/app/installations/42/access_tokens",
                    "client_id": client, "client_secret": "a2V5", "refresh_token": "42",
                    "github_installation": 42, "github_repositories": repos,
                    "github_copy": from.is_some(), "github_part_of": from,
                },
                "connection": { "provider": "github", "account": "octo-org" },
            }))
            .unwrap();
            c
        };
        let whole = "github-octo-org-app";
        let (fleet, keys) = old_control_plane();
        let db = Db::open(&keys.data_dir.join(DB_FILE), Key::load(&keys).unwrap()).unwrap();
        db.credential_put(&app(whole, "fleets-app", None, &[]))
            .unwrap();
        let (dir, theirs) = old_control_plane();
        {
            let d = Db::open(&theirs.data_dir.join(DB_FILE), Key::load(&theirs).unwrap()).unwrap();
            d.credential_put(&app(whole, "its-app", None, &["web"]))
                .unwrap();
            d.credential_put(&app(
                "github-octo-org-web-full",
                "its-app",
                Some(whole),
                &["web"],
            ))
            .unwrap();
        }
        let b = Bundle::read(&theirs.data_dir, &theirs, &BTreeMap::new(), true).unwrap();
        import(
            &db,
            "abcdef123",
            "laptop",
            b,
            &HashMap::new(),
            &HashMap::new(),
            "cp",
        )
        .unwrap();
        let all = db.credentials().unwrap();
        let part = all
            .iter()
            .find(|c| c.name == "github-octo-org-web-full")
            .unwrap();
        let from = part.oauth.as_ref().unwrap().github_part_of.clone().unwrap();
        let source = all.iter().find(|c| c.name == from).unwrap();
        let client = |c: &Credential| c.oauth.as_ref().unwrap().client_id.clone();
        let names: Vec<_> = all.iter().map(|c| (c.name.clone(), client_of(c))).collect();
        assert_eq!(
            client(source),
            client(part),
            "the part of another app's connection: {names:?}"
        );
        let _ = std::fs::remove_dir_all(fleet);
        let _ = std::fs::remove_dir_all(dir);
    }

    fn client_of(c: &Credential) -> Option<String> {
        c.oauth.as_ref().map(|o| o.client_id.clone())
    }
}
