//! dined: owns every workspace on this machine.
//!
//! - `lifecycle`: create, start, stop, remove and rebuild sandboxes.
//! - `streams`: attach, tunnels, status monitors and port polling.
//! - `access`: the fleet, invites, preview grants and the credential vault.
//! - `changes`: what agents changed in each project, for the app.
//! - `profile`: the agent profile every sandbox gets, synced across the fleet.
//! - `forward`: LAN-open WebSockets to the fleet's other machines.

mod access;
pub mod activity;
mod agents;
mod approvals;
mod artifacts;
mod avatar;
mod aws_connect;
mod azure_connect;
mod azure_setup;
mod busy;
mod calls;
mod changes;
mod chrome;
mod cloud;
mod connectors;
mod control;
mod cred_plugins;
mod delegate;
mod device_pairing;
mod devices;
pub(crate) use device_pairing::VOUCHED_BY;
mod disk;
mod files;
mod forward;
mod gcp_connect;
mod github_app;
pub(crate) mod grants;
mod handoff;
mod leftover;
mod lifecycle;
mod memory;
mod messages;
mod migrate;
mod models;
mod netaudit;
pub mod notify;
mod oauth;
mod orchestrator;
mod own_image;
mod pause;
mod previews;
mod profile;
mod recover;
mod relay;
mod rename;
mod resize;
mod rollout;
mod rules;
mod schedule;
mod services;
mod sprites;
mod ssh;
mod streams;
mod transcripts;
mod update;
mod usage;
mod users;
mod voice;
mod watchdog;
pub use control::retag_stale;
pub(crate) use handoff::Starting;
pub use handoff::{MAX_UPLOAD as MAX_HANDOFF_UPLOAD, MAX_UPLOADS as MAX_HANDOFF_UPLOADS};
mod work_pack;

use crate::api;
use crate::authz::Principal;
use crate::fleet::Fleet;
use crate::model::{Workspace, clip};
use crate::net;
use crate::pairing::Pairings;
use crate::paths::Paths;
use crate::sandbox::Backend;
use crate::store::Store;
use crate::vault::Vault;
use dine_proto::{AgentId, Request, Response, SandboxState, WorkspaceId, WorkspaceInfo};
use iroh::endpoint::Connection;
use iroh::{Endpoint, PublicKey, SecretKey};
use std::collections::{BTreeMap, HashMap};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::watch;
use tokio::task::AbortHandle;

pub struct Daemon {
    msb: Backend,
    /// The Sprites API client and the token it was made with.
    sprites: Mutex<Option<(String, Arc<crate::sprites::Sprites>)>>,
    /// The CA gVisor sandboxes trust for dine-net, once read (`net_ca`).
    net_ca: std::sync::OnceLock<crate::gvisor_net::Ca>,
    guest_bin: PathBuf,
    /// The build of `guest_bin` (`rollout`); None when it cannot be read.
    guest_build: Option<String>,
    store: Store,
    vault: Vault,
    /// Asks GitHub and Anthropic whose each stored credential is.
    identities: crate::identity::Checker,
    /// Every call dined makes to GitHub's API with a stored token.
    github: crate::github_api::Client,
    /// Refreshes OAuth credentials' access tokens (`oauth`).
    oauth_http: reqwest::Client,
    /// Wakes the OAuth loop: a credential was stored.
    oauth_wake: tokio::sync::Notify,
    /// Connections being made in a browser right now.
    connector: crate::connect::Connector,
    /// ChatGPT (Codex) sign-ins in progress (`dine connect chatgpt`).
    codex: crate::codex::Flows,
    /// The owner's OAuth client per provider.
    connector_clients: crate::connect::Clients,
    /// Held while a connection is named and stored.
    connecting: Mutex<()>,
    avatars: avatar::Cache,
    workspaces: Mutex<BTreeMap<WorkspaceId, Workspace>>,
    /// One lock per workspace: create, start, stop, remove and rebuild never overlap.
    locks: Mutex<HashMap<WorkspaceId, Arc<tokio::sync::Mutex<()>>>>,
    /// The running creation of each new workspace, so `Remove` can cancel it.
    creating: Mutex<HashMap<WorkspaceId, AbortHandle>>,
    monitors: Mutex<HashMap<WorkspaceId, Vec<AbortHandle>>>,
    /// Bumped on every workspace change; `Watch` streams follow it.
    changes: watch::Sender<u64>,
    identity: SecretKey,
    endpoint: Endpoint,
    fleet: Mutex<Fleet>,
    /// When each device was last used: noted per request, kept on the
    /// control plane (`devices`).
    device_use: crate::device_use::DeviceUse,
    fleet_path: PathBuf,
    /// Held while the fleet log is written to `fleet_path` (`save_fleet`).
    fleet_saving: Mutex<()>,
    /// One-time codes that let another machine join.
    invites: Mutex<Pairings>,
    /// Bumped whenever the fleet log changes, so it spreads to the other machines.
    fleet_changes: watch::Sender<u64>,
    /// The relays the endpoints are on; one move at a time (`relay`).
    relays: tokio::sync::Mutex<Vec<iroh::RelayUrl>>,
    /// The fleet relay the endpoints were built on, if any: every machine
    /// is then dialed through it, never at an n0 relay it may still announce.
    dial_via: Option<iroh::RelayUrl>,
    app_url: String,
    /// `DINE_APP_URL` as the owner set it, if they did (`link_base`).
    app_url_given: Option<String>,
    connections: Mutex<HashMap<PublicKey, Vec<Connection>>>,
    /// Listening TCP ports per sandbox and what each serves, polled from
    /// dine-guest. Page titles are page-controlled and never logged.
    ports: Mutex<HashMap<WorkspaceId, crate::model::GuestPorts>>,
    /// The checked-out branch of each sandbox's projects, polled from dine-guest.
    branches: Mutex<HashMap<WorkspaceId, BTreeMap<String, String>>>,
    /// Each agent's last terminal line. Never saved or logged: it shows
    /// whatever the terminal shows.
    activity: Mutex<HashMap<AgentId, String>>,
    /// Each agent's program's pid, as the watchdog last saw it.
    pids: Mutex<HashMap<AgentId, u32>>,
    /// How many times dined started each agent's program (`forget_pid`):
    /// a pid read that began before the last start is of the program
    /// that ended.
    launches: Mutex<HashMap<AgentId, u64>>,
    /// Preview keys, what each may open, and who granted it.
    grants: Mutex<Vec<access::StoredGrant>>,
    grants_path: PathBuf,
    /// Which device let which device in (docs/pairing.md).
    paired_by: Mutex<crate::paired::PairedBy>,
    paired_by_path: PathBuf,
    tunnel_slots: Arc<tokio::sync::Semaphore>,
    /// This machine's private address for LAN previews, if it has one.
    lan_addr: Option<std::net::Ipv4Addr>,
    /// The web app on `lan_addr`, for a phone on the same Wi-Fi (`dine lan-app`).
    lan_app: crate::lan_app::LanApp,
    /// The agent profile, the same on every machine of the fleet.
    profile: Mutex<dine_proto::profile::Profile>,
    /// The contents of the profile's files, by SHA-256: in the database on
    /// the control plane, in memory on a worker.
    profile_blobs: crate::blobs::ProfileBlobs,
    /// One fetch of another machine's profile at a time.
    profile_pull: tokio::sync::Mutex<()>,
    /// One turn at a time per sandbox for writing the profile into it.
    profile_writes: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// One profile edit at a time, so concurrent edits all land.
    profile_edits: Mutex<()>,
    /// Wakes the task that writes a new profile into running sandboxes.
    profile_changed: tokio::sync::Notify,
    profile_task: std::sync::Once,
    /// LAN preview listeners, one per sandbox port.
    lan: Mutex<HashMap<(WorkspaceId, u16), streams::LanListener>>,
    /// Previews at their own HTTPS address, when a preview domain is set.
    preview_host: Option<previews::PreviewHost>,
    push: Mutex<notify::PushState>,
    /// The outbox, bells, and what the machine watches for notices.
    notifier: notify::Notifier,
    /// Notifications per agent: 3 a minute.
    notify_limit: Mutex<notify::RateLimit>,
    /// Status changes per agent that dined saves: 30 a minute.
    status_limit: Mutex<notify::RateLimit>,
    /// Per agent: how often an exit (or a return from one) is taken.
    exit_limit: Mutex<notify::RateLimit>,
    /// The order workspace files are written in (`update`).
    saves: Saves,
    /// In LAN-open mode, the fleet client that forwards WebSockets to the
    /// other machines.
    gateway: Option<forward::Gateway>,
    /// The gateway's one-time codes for moving work without dine (`handoff`).
    handoff: handoff::Handoff,
    /// The fleet's schedules and their runs, the same on every machine.
    schedules: Mutex<dine_proto::ScheduleSync>,
    /// The fleet's state database: on the control plane only (`control`).
    db: Option<Arc<crate::state::Db>>,
    /// On a worker, the credentials each of its sandboxes is granted, as
    /// the control plane gave them. In memory only, never on disk.
    held: Mutex<HashMap<WorkspaceId, Vec<crate::vault::Credential>>>,
    /// On a worker: per sandbox, what the control plane's ledger gave it
    /// with approval at the last hold, so a grant it refused is not taken
    /// for granted.
    held_ask: Mutex<HashMap<WorkspaceId, Vec<String>>>,
    /// On a worker: sandboxes whose credentials came from its sealed copy
    /// after a start, to load again from the control plane once it answers.
    held_stale: Mutex<std::collections::HashSet<WorkspaceId>>,
    /// On the control plane: one change to the grant ledger at a time.
    ledger: Mutex<()>,
    /// Opens and writes the data directory's sealed private keys.
    sealed: crate::state::Sealed,
    /// On a worker, the open connection to the control plane.
    cp_conn: Mutex<Option<Connection>>,
    /// On the control plane: why each machine's old state, by id, is not
    /// taken over or let go of yet (`control`).
    handover: Mutex<BTreeMap<String, String>>,
    /// The fleet log named another control plane: dined stops so its
    /// service manager starts it again in its new role.
    role_moved: tokio::sync::Notify,
    /// The machine this control plane just handed its role to, and until
    /// when it waits for that machine to hear of it before it restarts
    /// (`control_plane_set`): restarted at once, it could leave the fleet
    /// with no machine that knows it is the control plane.
    handing_over: Mutex<Option<(iroh::PublicKey, std::time::Instant)>>,
    /// The fleet relay changed and this machine's turn to move came: dined
    /// restarts in place on it (`relay`).
    relay_moved: tokio::sync::Notify,
    /// On a worker: the control plane's profile has reached it since start.
    cp_profile: std::sync::atomic::AtomicBool,
    /// On the control plane: its saved profile could not be read. Nobody
    /// signs in through LAN-open, nothing is written over it, and workers
    /// are not given the empty one in its place.
    profile_unreadable: std::sync::atomic::AtomicBool,
    /// Documents agents published here (`crate::artifacts`).
    artifacts: crate::artifacts::Store,
    /// Transcript captures under way, and what each sent (`daemon::transcripts`).
    captures: transcripts::Captures,
    /// Phone calls agents asked for here (`crate::calls`).
    calls: crate::calls::Store,
    approvals: crate::approvals::Store,
    /// Orchestrator chats kept here (`daemon::orchestrator`).
    chats: orchestrator::Chats,
    /// Each sandbox's last failure, in full (`fail`).
    failures: crate::failure::Logs,
    /// Sandboxes in a live state whose VM is down and whose boot admission
    /// has not taken yet (`holds`): they hold no memory until it does.
    unadmitted: Mutex<std::collections::HashSet<WorkspaceId>>,
    /// This machine's own settings (`crate::machine`), for new sandboxes.
    machine: Mutex<dine_proto::MachineSettings>,
    machine_path: PathBuf,
    /// The setup script and the image it makes (`crate::own_image`).
    own_image: crate::own_image::Store,
    /// One build of that image at a time (`ensure_own_image`).
    own_build: tokio::sync::Mutex<()>,
    /// The image being built, or about to be, for the owner to see.
    own_building: Mutex<Option<String>>,
    /// Held to read while a sandbox is made from the image, and to write
    /// while an old image is deleted.
    own_use: tokio::sync::RwLock<()>,
    /// Wakes the scheduler: a change, or a run for it to start.
    schedules_wake: tokio::sync::Notify,
    /// GitHub repository lists per credential, kept on disk.
    repo_lists: crate::github::RepoLists,
    /// The GitHub section's feed per credential, kept on disk.
    pulls: crate::pulls::Pulls,
    /// One new child at a time per sandbox that starts agents with `dine`.
    delegations: Mutex<HashMap<WorkspaceId, Arc<tokio::sync::Mutex<()>>>>,
    /// The task holding each running sandbox's uplink. Unlike the other
    /// monitors it is not restarted when an agent is added, so a reply in
    /// flight is never cut off.
    uplinks: Mutex<HashMap<WorkspaceId, tokio::task::JoinHandle<()>>>,
    /// One write at a time to the SSH signature log (`ssh`).
    ssh_log: Mutex<()>,
    /// The task holding each running sandbox's SSH relay (`ssh`).
    ssh_relays: Mutex<HashMap<WorkspaceId, tokio::task::JoinHandle<()>>>,
    /// Each running sandbox's host services (`services`): its cluster proxy.
    services: Mutex<HashMap<WorkspaceId, services::Held>>,
    /// Each running sandbox's Chrome profiles as dine holds them: their
    /// cookies on the host, behind the cookie proxy, by Chrome slot; none
    /// for one this machine could not get (`chrome_load`).
    chrome_held: Mutex<HashMap<WorkspaceId, Vec<Option<chrome::HeldProfile>>>>,
    /// Files dropped into the app, by SHA-256, until placed in a sandbox
    /// (or for as long as a schedule names them).
    files: crate::blobs::Blobs,
    /// The latest resource-use sample, for `Watch { usage: true }` streams.
    usage: watch::Sender<Option<Arc<dine_proto::HostUsage>>>,
    /// Each running sandbox's recent CPU and memory, and its OOM kills
    /// (`usage_loop`).
    vitals: Arc<crate::vitals::Store>,
    /// Set on SIGTERM: no new work starts, and work in progress stops at
    /// its next saved step.
    draining: std::sync::atomic::AtomicBool,
    /// Held for each scheduler pass, so a restart never cuts one in half.
    schedule_turn: tokio::sync::Mutex<()>,
    /// The host's copy of every sandbox's checkpoints.
    checkpoints: crate::checkpoint::Store,
    /// One checkpoint at a time per sandbox.
    checkpointing: Mutex<HashMap<WorkspaceId, Arc<tokio::sync::Mutex<()>>>>,
    /// dined's state directory: self-update keeps its files there.
    data_dir: PathBuf,
    /// What the other machines last said of their updates (`update`).
    updates: Mutex<BTreeMap<String, dine_proto::update::UpdateRecord>>,
    update_checked: Mutex<update::Checked>,
    /// The last verified update manifest, kept while its release is unchanged.
    update_manifest: crate::update::Remembered,
    /// When anyone last typed into an attached terminal (Unix seconds, 0:
    /// never), which holds back self-update (`crate::update::pace`).
    last_input: std::sync::atomic::AtomicU64,
    /// One update check at a time.
    update_turn: tokio::sync::Mutex<()>,
    update_wake: tokio::sync::Notify,
    /// What the watchdog keeps between passes, and its counts.
    watchdog: Mutex<watchdog::Watch>,
    deliveries: Mutex<messages::Deliveries>,
    /// Held while OAuth tokens refresh (`oauth::refresh_oauth`).
    oauth_refreshing: tokio::sync::Mutex<()>,
    /// Held while the part of a GitHub connection an agent needs is found
    /// or made (`github_part`).
    github_parting: tokio::sync::Mutex<()>,
    /// On a worker: the agent each run the control plane had it start
    /// began as, so a start sent again (its answer lost) starts nothing.
    runs_started: tokio::sync::Mutex<HashMap<String, AgentId>>,
    /// Each running sandbox's working set (`crate::memory`).
    memory: Mutex<crate::memory::Tracker>,
    /// msb's latest reading of each running sandbox (`usage_loop`).
    msb_samples: usage::Latest,
    /// How short the machine is of memory (`working_set_loop`).
    memory_pressure: Mutex<dine_proto::MemoryPressure>,
    /// The disk's biggest folders when it last was low, and whether the
    /// owner was told (`disk`).
    disk: Mutex<disk::Seen>,
    /// Each sandbox's terminals, requests in progress and last activity,
    /// for pausing it (`pause`).
    presence: pause::Presences,
    /// When this dined started, in Unix milliseconds: no sandbox counts as
    /// idle from before it.
    born_ms: u64,
    /// How long a sandbox has no activity before it is paused; `None`:
    /// never (`DINE_IDLE_PAUSE`).
    idle_pause: Option<std::time::Duration>,
    /// `DINE_IDLE_RECLAIM` (`pause::reclaim_loop`).
    idle_reclaim: Option<std::time::Duration>,
    /// `DINE_IDLE_STRAY` (`pause::left_over`): how long a sandbox is quiet
    /// before what its idle agents left running no longer stops a pause.
    idle_stray: Option<std::time::Duration>,
}

/// How long dined lets work in progress reach a saved step when told to
/// stop. systemd's TimeoutStopSec must be longer.
const DRAIN: std::time::Duration = std::time::Duration::from_secs(60);

/// `lan_open` also serves request streams over WebSockets on port 7435,
/// with no device key: see `lan_open`.
/// `relay_access` also answers a self-hosted iroh-relay's access checks on
/// that loopback address: see `crate::relay_access`.
/// What dined does once it has stopped.
#[derive(Debug, PartialEq, Eq)]
pub enum Stopped {
    /// Asked to stop: exit.
    Exit,
    /// The fleet relay changed: start again in this process (`relay`), so
    /// the new endpoints know only the new relay.
    RestartInPlace,
}

pub async fn run(
    paths: Paths,
    lan_open: bool,
    relay_access: Option<String>,
) -> anyhow::Result<Stopped> {
    // Before anything reads or writes state: never act on state a newer
    // dined wrote (docs/design/grants.md).
    let state_found = crate::state_version::admit(&paths.data)?;
    // As many open files as the system lets this user have: connections
    // never run dined out of them before its own limits apply.
    crate::accept::raise_fd_limit();
    // First, so no program dined starts inherits the passed sockets.
    let passed = crate::activation::passed();
    let relay_access = relay_access
        .as_deref()
        .map(crate::relay_access::listen_addr)
        .transpose()?;
    let guest_bin = find_guest_bin()?;
    if let Some(why) = crate::egress::ignored() {
        tracing::warn!("{why}");
    }
    let store = Store::open(paths.workspaces())?;

    for why in crate::token_providers::load(&paths.data) {
        tracing::warn!("left out of this machine's API token services: {why}");
    }
    let mut workspaces: BTreeMap<WorkspaceId, Workspace> = store
        .load_all()?
        .into_iter()
        .map(|w| (w.id.clone(), w))
        .collect();
    let migrated = migrate::run(state_found, &mut workspaces, &store, now_ms());
    // Only when it changes (a full disk must not keep dined from starting),
    // and only once every migration's changes are saved.
    if state_found < crate::state_version::MIGRATED && migrated.saved {
        crate::state_version::record(&paths.data)?;
    }
    // Records from before `since` existed start their status now.
    for w in workspaces.values_mut() {
        let mut dated = false;
        for a in w.agents.iter_mut().filter(|a| a.since.is_none()) {
            a.since = Some(now_ms());
            dated = true;
        }
        // An older dined marked a sandbox failed when it found it mid-creation,
        // whatever step it had reached. Its creation is finished on its next
        // start: a VM fresh from the base, then the clones and the agent.
        let cut = w.state == SandboxState::Failed
            && w.detail
                .as_deref()
                .is_some_and(|d| d.starts_with(lifecycle::CUT_SHORT));
        if cut && !w.fresh_vm {
            w.fresh_vm = true;
            dated = true;
        }
        if dated && let Err(e) = store.save(w) {
            tracing::error!("saving {}: {e}", w.id);
        }
    }
    let lan_addr = crate::lan::choose_addr(
        std::env::var("DINE_LAN_ADDR").ok().as_deref(),
        crate::lan::detect_addr(),
    )
    .map_err(anyhow::Error::msg)?;
    let preview_host = previews::PreviewHost::from_env(
        std::env::var("DINE_PREVIEW_DOMAIN").ok().as_deref(),
        std::env::var("DINE_PREVIEW_LISTEN").ok().as_deref(),
        std::env::var("DINE_PREVIEW_PROXY").ok().as_deref(),
    )
    .map_err(anyhow::Error::msg)?;
    // Every private key in the data directory is sealed under the key kept
    // outside it, so a copy of the directory alone starts as nobody.
    let sealed = crate::state::Sealed::for_data(&paths.data)?;
    let identity = sealed.identity()?;
    let name = machine_name();
    let fleet_path = paths.data.join("fleet.json");
    let saved = match std::fs::read_to_string(&fleet_path) {
        Ok(s) => Some(Fleet::from_json(&s)?),
        Err(_) => None,
    };
    // On the fleet relay from the start, when the fleet has one.
    let fleet_relay = saved.as_ref().and_then(Fleet::relay);
    let relays = net::relays(fleet_relay.as_deref())?;
    let dial_via = fleet_relay.map(|_| relays[0].clone());
    let endpoint = net::bind(identity.clone(), relays.clone()).await?;
    let mut fleet = match saved {
        Some(f) => f,
        None => {
            endpoint.online().await;
            Fleet::genesis(&identity, &name, &access::home_relay(&endpoint), now())
        }
    };
    // The handovers this machine accepted before: a different one for the
    // same number, signed later, never counts here.
    fleet.set_pins(access::load_pins(&paths.data));
    // The first machine gives a log from before handovers its first one:
    // from then on only the control plane adds devices or revokes keys.
    // After the pins, so it never signs one its own pin then refuses.
    let holds_state = paths.data.join("state.db").exists();
    if let Err(e) = fleet.migrate(&identity, holds_state, now()) {
        tracing::debug!("fleet handovers: {e}");
    }
    if fleet.has_handovers() && !fleet.is_ruled() {
        tracing::error!(
            "the fleet log holds handovers but none this machine follows: it is read by the rules from before them, where every device is a sign-in gateway"
        );
    }
    // A machine keeps the name the fleet knows it by, renamed or not.
    let name = fleet
        .members()
        .machines
        .remove(&identity.public())
        .map_or(name, |(n, _)| n);
    // Admitted here, so the fleet log saved below carries it to every machine.
    let gateway = match lan_open {
        true => {
            let path = paths.data.join(crate::gateway::KEY_FILE);
            let key =
                crate::gateway::prepare_key(&sealed, &path, &mut fleet, &identity, &name, now())?;
            Some(forward::Gateway::new(key, relays.clone(), dial_via.clone()).await?)
        }
        false => None,
    };
    let is_cp = fleet.control_plane() == Some(identity.public());
    let (db, own_import) = match is_cp {
        true => {
            let (db, failed) = control::open_db(
                &paths.data,
                &workspaces,
                &identity.public().to_string(),
                &name,
            )?;
            let me = identity.public().to_string();
            (Some(db), failed.map(|e| (me, e)))
        }
        false => (None, None),
    };
    let profile_blobs = match &db {
        Some(db) => crate::blobs::ProfileBlobs::on(db.clone()),
        None => crate::blobs::ProfileBlobs::in_memory(),
    };
    let schedules = match &db {
        Some(db) => db.schedules_load()?,
        None => Default::default(),
    };
    let (profile, profile_unreadable) =
        match db.as_ref().map(|db| profile::from_db(db, &profile_blobs)) {
            Some(Ok(p)) => (p, false),
            Some(Err(())) => (Default::default(), true),
            None => (Default::default(), false),
        };
    let github = crate::github_api::Client::new(crate::push::http_client()?);
    let d = Arc::new(Daemon {
        msb: Backend::from_env(),
        sprites: Mutex::default(),
        net_ca: std::sync::OnceLock::new(),
        guest_build: rollout::build_of(&guest_bin)
            .map_err(|e| tracing::error!("reading {}: {e}", guest_bin.display()))
            .ok(),
        guest_bin,
        store,
        vault: match &db {
            Some(db) => Vault::on(db.clone()),
            None => Vault::elsewhere(),
        },
        artifacts: crate::artifacts::Store::new(paths.data.join("artifacts")),
        captures: Default::default(),
        calls: crate::calls::Store::new(paths.data.join("calls")),
        approvals: crate::approvals::Store::new(paths.data.join("approvals")),
        chats: orchestrator::Chats::new(paths.data.join("chat")),
        failures: crate::failure::Logs::new(paths.data.join("failures")),
        unadmitted: Mutex::default(),
        repo_lists: crate::github::RepoLists::open(paths.data.join("github-repos.json")),
        pulls: crate::pulls::Pulls::open(paths.data.join("github-pulls.json")),
        avatars: avatar::Cache::new(github.clone())?,
        identities: crate::identity::Checker::new(crate::push::http_client()?, github.clone()),
        github,
        oauth_http: crate::push::http_client()?,
        oauth_wake: tokio::sync::Notify::new(),
        connector: crate::connect::Connector::new(crate::push::http_client()?),
        codex: crate::codex::Flows::default(),
        connector_clients: match &db {
            Some(db) => crate::connect::Clients::on(db.clone()),
            None => crate::connect::Clients::elsewhere(),
        },
        connecting: Mutex::default(),
        workspaces: Mutex::new(workspaces),
        locks: Mutex::default(),
        creating: Mutex::default(),
        monitors: Mutex::default(),
        changes: watch::channel(0).0,
        identity,
        endpoint: endpoint.clone(),
        device_use: devices::load(&paths.data, db.is_some(), &fleet),
        fleet: Mutex::new(fleet),
        fleet_path,
        fleet_saving: Mutex::default(),
        invites: Mutex::new(Pairings::default()),
        fleet_changes: watch::channel(0).0,
        relays: tokio::sync::Mutex::new(relays.clone()),
        dial_via,
        app_url_given: std::env::var("DINE_APP_URL").ok(),
        app_url: std::env::var("DINE_APP_URL").unwrap_or_else(|_| crate::app::LOCAL_URL.into()),
        connections: Mutex::default(),
        ports: Mutex::default(),
        activity: Mutex::default(),
        pids: Mutex::default(),
        launches: Mutex::default(),
        branches: Mutex::default(),
        grants: Mutex::new(access::load_grants(&paths.data.join("grants.json"))),
        grants_path: paths.data.join("grants.json"),
        // On the control plane, in its database, so it moves with the role.
        paired_by: Mutex::new(
            db.as_ref()
                .and_then(|db| {
                    db.doc_get::<serde_json::Value>(crate::paired::DOC)
                        .ok()
                        .flatten()
                })
                .map(crate::paired::PairedBy::from_value)
                .unwrap_or_else(|| {
                    crate::paired::PairedBy::load(&paths.data.join("paired-by.json"))
                }),
        ),
        paired_by_path: paths.data.join("paired-by.json"),
        notify_limit: Mutex::new(notify::RateLimit::new(
            3,
            std::time::Duration::from_secs(60),
        )),
        status_limit: Mutex::new(notify::RateLimit::new(
            30,
            std::time::Duration::from_secs(60),
        )),
        exit_limit: Mutex::new(notify::RateLimit::new(
            8,
            std::time::Duration::from_secs(10 * 60),
        )),
        saves: Saves::default(),
        push: Mutex::new(notify::PushState::load(
            &paths.data,
            &sealed,
            !crate::state::KeySource::from_env(&paths.data)
                .bound_marker()
                .exists(),
        )),
        notifier: notify::Notifier::open(&paths.data, db.clone()),
        tunnel_slots: Arc::new(tokio::sync::Semaphore::new(streams::MAX_TUNNELS)),
        lan_addr,
        lan_app: crate::lan_app::LanApp::new(&paths.data, lan_addr, crate::lan_app::PORT),
        lan: Mutex::default(),
        preview_host,
        profile: Mutex::new(profile),
        profile_blobs,
        profile_pull: tokio::sync::Mutex::new(()),
        profile_writes: Mutex::default(),
        profile_edits: Mutex::default(),
        profile_changed: tokio::sync::Notify::new(),
        profile_task: std::sync::Once::new(),
        gateway,
        handoff: handoff::Handoff::default(),
        schedules: Mutex::new(schedules),
        db,
        held: Mutex::default(),
        held_ask: Mutex::default(),
        held_stale: Mutex::default(),
        ledger: Mutex::default(),
        sealed: sealed.clone(),
        cp_conn: Mutex::default(),
        handover: Mutex::new(own_import.into_iter().collect()),
        role_moved: tokio::sync::Notify::new(),
        handing_over: Mutex::new(None),
        relay_moved: tokio::sync::Notify::new(),
        cp_profile: std::sync::atomic::AtomicBool::new(false),
        profile_unreadable: std::sync::atomic::AtomicBool::new(profile_unreadable),
        machine: Mutex::new(crate::machine::load(&paths.data.join("machine.json"))),
        machine_path: paths.data.join("machine.json"),
        own_image: crate::own_image::Store::new(&paths.data),
        own_build: tokio::sync::Mutex::new(()),
        own_building: Mutex::new(None),
        own_use: tokio::sync::RwLock::new(()),
        schedules_wake: tokio::sync::Notify::new(),
        delegations: Mutex::default(),
        uplinks: Mutex::default(),
        ssh_relays: Mutex::default(),
        services: Mutex::default(),
        chrome_held: Mutex::default(),
        ssh_log: Mutex::default(),
        files: files::store(paths.data.join("files")),
        usage: watch::channel(None).0,
        vitals: Arc::new(crate::vitals::Store::new(paths.data.join("vitals"))),
        draining: std::sync::atomic::AtomicBool::new(false),
        schedule_turn: tokio::sync::Mutex::new(()),
        checkpoints: crate::checkpoint::Store::new(paths.data.join("checkpoints")),
        checkpointing: Mutex::default(),
        data_dir: paths.data.clone(),
        updates: Mutex::default(),
        update_checked: Mutex::default(),
        update_manifest: Default::default(),
        last_input: Default::default(),
        update_turn: tokio::sync::Mutex::new(()),
        update_wake: tokio::sync::Notify::new(),
        watchdog: Mutex::default(),
        deliveries: Mutex::default(),
        oauth_refreshing: tokio::sync::Mutex::new(()),
        github_parting: tokio::sync::Mutex::new(()),
        runs_started: Default::default(),
        memory: Mutex::new(crate::memory::Tracker::from_env()),
        msb_samples: Default::default(),
        memory_pressure: Mutex::default(),
        disk: Mutex::default(),
        presence: Default::default(),
        born_ms: now_ms(),
        idle_pause: crate::pause::idle_after(std::env::var("DINE_IDLE_PAUSE").ok().as_deref())
            .unwrap_or_else(|e| {
                tracing::warn!("{e}; pausing after {:?}", crate::pause::IDLE_DEFAULT);
                Some(crate::pause::IDLE_DEFAULT)
            }),
        idle_stray: crate::pause::stray_after(std::env::var("DINE_IDLE_STRAY").ok().as_deref())
            .unwrap_or_else(|e| {
                tracing::warn!(
                    "{e}; ending left-over work after {:?}",
                    crate::pause::STRAY_DEFAULT
                );
                Some(crate::pause::STRAY_DEFAULT)
            }),
        idle_reclaim: {
            let v = std::env::var("DINE_IDLE_RECLAIM").ok();
            crate::pause::setting(
                "DINE_IDLE_RECLAIM",
                v.as_deref(),
                crate::pause::RECLAIM_DEFAULT,
            )
            .unwrap_or_else(|e| {
                tracing::warn!(
                    "{e}; dropping caches after {:?}",
                    crate::pause::RECLAIM_DEFAULT
                );
                Some(crate::pause::RECLAIM_DEFAULT)
            })
        },
    });
    // A full disk must not keep dined from serving the sandboxes it finds:
    // the log is in memory and saved again with its next change.
    // A full disk must not keep dined from serving the sandboxes it finds:
    // the log is in memory and saved again with its next change.
    if let Err(e) = d.save_fleet() {
        tracing::warn!("saving the fleet log: {e:#}");
    }
    // The relay URL is known once the endpoint is online; record it then.
    tokio::spawn({
        let d = d.clone();
        async move {
            d.endpoint.online().await;
            d.announce_relay();
            let _ = d.save_fleet();
        }
    });
    // Writes profile changes into running sandboxes and learns their memory.
    d.start_profile_task();
    // So New agent's first repository list is already known.
    for c in d.vault.list().unwrap_or_default() {
        d.warm_repos(&c);
    }
    // A worker loads the credentials of the sandboxes it adopted.
    // A worker holds its sandboxes' credentials at once from its sealed
    // copy, so their services answer before the control plane does.
    d.load_held();
    // What an older dine kept unbound or in the clear is bound, or
    // removed, once this build has outlived an update's health check
    // (`state::seal_after`): an older build put back still reads it until
    // then. The control plane's rows get their tags; the clear copy of the
    // push key goes.
    tokio::spawn({
        let d = d.clone();
        async move {
            tokio::time::sleep(crate::state::seal_after()).await;
            if let Some(db) = &d.db
                && let Err(e) = db.bind()
            {
                tracing::warn!("binding the control plane's rows to its key: {e}");
                return;
            }
            d.push.lock().unwrap().retire_legacy();
            d.mark_bound();
        }
    });
    // A machine with nothing unbound (a new one) is marked at once.
    if d.db.as_ref().is_none_or(|db| db.is_bound()) && !d.data_dir.join("push.json").exists() {
        d.mark_bound();
    }
    // The control plane's grant ledger; a worker reports its sandboxes to
    // it once after the upgrade, before asking for their credentials.
    if d.is_control_plane() {
        d.begin_ledger();
    }
    tokio::spawn({
        let d = d.clone();
        async move {
            d.clone().grant_import().await;
            d.hold_all_loop().await
        }
    });
    tokio::spawn(d.clone().chrome_rehold_loop());
    tokio::spawn(d.clone().grants_close_loop());
    // Sign-ins left open across a restart still end on time.
    d.expire_signins();
    tokio::spawn(d.clone().creds_changed_loop());
    tokio::spawn(d.clone().schedule_loop());
    tokio::spawn(d.clone().identity_loop());
    tokio::spawn(d.clone().oauth_loop());
    tokio::spawn(d.clone().cloud_loop());
    // A Connect AWS session check a restart cut short goes on.
    d.clone().aws_connect_resume();
    d.gcp_connect_resume();
    tokio::spawn(d.clone().working_set_loop());
    tokio::spawn(d.clone().usage_loop());
    tokio::spawn(d.clone().vitals_compact_loop());
    let log_key = d.net_material().ok().and_then(|m| m.log_key().ok());
    if let Err(e) = crate::netlog::set_dined(&d.data_dir, log_key) {
        tracing::error!("the network audit log cannot be written: {e}");
    }
    tokio::spawn(d.clone().net_audit_loop());
    d.start_notify_tasks();
    tokio::spawn(d.clone().disk_loop());
    tokio::spawn(d.clone().artifact_sweep_loop());
    d.resume_calls();
    d.resume_approvals();
    tokio::spawn(net::accept_loop(d.clone(), endpoint));
    tokio::spawn(d.clone().sync_loop());
    tokio::spawn(d.clone().device_use_loop());
    tokio::spawn(d.clone().update_loop());
    tokio::spawn(d.clone().update_alert_loop());
    // On a machine in use, an update whose base image recipe changed builds
    // the new base now, not when the next sandbox starts. A no-op when it
    // exists. A machine with no sandbox yet builds it on `dine setup` or
    // its first sandbox, so a throwaway dined pulls no image.
    let in_use = !d.workspaces.lock().unwrap().is_empty();
    tokio::spawn({
        let d = d.clone();
        async move {
            if in_use && let Err(e) = crate::base::ensure(&d.msb, |s| tracing::info!("{s}")).await {
                tracing::warn!("building the base image: {e:#}");
            }
            // The image the owner's setup script makes, on the base of
            // this build, or none when the script was removed.
            if d.msb.kind() == crate::sandbox::Kind::Msb {
                d.ensure_own_image().await;
            }
        }
    });
    d.serve_previews().await?;
    match d.lan_app.resume(d.lan_app_config()).await {
        Ok(Some(url)) => {
            tracing::info!("serving the web app for this network at {url} (dine lan-app)")
        }
        Ok(None) => {}
        Err(e) => tracing::warn!("not serving the web app for this network: {e:#}"),
    }
    if lan_open {
        let origins = crate::lan_open::Origins::new(
            &d.app_url,
            std::env::var("DINE_LAN_ORIGINS").ok().as_deref(),
        );
        let l = match passed.lan()? {
            Some(l) => {
                l.set_nonblocking(true)?;
                tokio::net::TcpListener::from_std(l)?
            }
            None => tokio::net::TcpListener::bind(("0.0.0.0", crate::lan_open::PORT)).await?,
        };
        crate::exposure::check_listen("LAN-open", l.local_addr()?)?;
        let guard = crate::lan_open::proxy_guard(&paths.data)?;
        tracing::info!(
            "LAN-open takes only connections through the sign-in proxy (X-Dine-Proxy-Secret), from private addresses"
        );
        tokio::spawn(crate::lan_open::serve(d.clone(), l, origins, guard));
    }
    // The fleet relay's host runs the public connect callback, a process of
    // its own (`connect_callback`): dined empties its inbox.
    // The relay's access check: on the port systemd holds for it
    // (`dine-relay-access.socket`), else, as before that socket existed, on
    // one dined binds itself, which another local user could take while
    // dined restarts.
    let relay_listener = match passed.relay_access()? {
        Some(l) => {
            crate::relay_access::listen_addr(&l.local_addr()?.to_string())?;
            l.set_nonblocking(true)?;
            Some(tokio::net::TcpListener::from_std(l)?)
        }
        None => match relay_access {
            Some(addr) => {
                tracing::warn!(
                    "answering the relay's access checks on {addr}, a port dined binds itself: another local user could take it while dined restarts. Run `dine relay enable` again so systemd holds it"
                );
                // Taken by something else: the relay then lets nobody on
                // (or whoever answers there decides), but dined itself and
                // every sandbox go on.
                match tokio::net::TcpListener::bind(addr).await {
                    Ok(l) => Some(l),
                    Err(e) => {
                        tracing::error!(
                            "cannot answer the relay's access checks on {addr} ({e}): something else holds the port. Run `dine relay enable` again so systemd holds it"
                        );
                        None
                    }
                }
            }
            None => None,
        },
    };
    if relay_listener.is_some() || std::env::var_os("DINE_CONNECT_CALLBACK_PORT").is_some() {
        let d = d.clone();
        tokio::spawn(async move {
            if let Err(e) = d.serve_connect_callback().await {
                tracing::warn!("not serving the connect callback: {e:#}");
            }
        });
    }
    if let Some(l) = relay_listener {
        let addr = l.local_addr()?;
        let fleet = d.clone();
        let data = paths.data.clone();
        let admits: crate::relay_access::Admits = Arc::new(move |k| {
            let f = fleet.fleet.lock().unwrap();
            f.is_member(k)
                || (!f.is_revoked(k) && crate::relay_access::owner_admitted(&data, k, now_ms()))
        });
        let gate = Arc::new(crate::relay_access::Gate::new(admits, &paths.data));
        tokio::spawn(crate::relay_access::drop_departed(
            gate.clone(),
            std::time::Duration::from_secs(2),
            crate::relay_host::restart_relay,
        ));
        tracing::info!(
            "answering relay access checks on http://{addr}{}",
            crate::relay_access::PATH
        );
        tokio::spawn(crate::relay_access::serve(l, gate));
    }

    let listener = match passed.api()? {
        Some(l) => {
            l.set_nonblocking(true)?;
            UnixListener::from_std(l)?
        }
        None => bind(&paths)?,
    };
    tracing::info!(
        "dined {} listening on {}",
        d.identity.public(),
        paths.socket.display()
    );
    if migrated.stamped > 0 {
        let n = migrated.stamped;
        let text = format!(
            "dine now records who made each grant of a credential to a sandbox. {n} grant{} made before that {} kept exactly as {}, marked as made before records. Nothing was removed.",
            if n == 1 { "" } else { "s" },
            if n == 1 { "was" } else { "were" },
            if n == 1 { "it was" } else { "they were" },
        );
        let notice = d.notice_now(
            format!("migration:2:{}", d.identity.public()),
            dine_proto::notify::EventKind::NeedsInput,
            "Grants now record who made them".into(),
            text,
            format!("/h/{}", d.identity.public()),
        );
        d.notice(notice, crate::notify::Audience::Owners);
    }
    d.note_down_vms().await;
    let ids: Vec<WorkspaceId> = d.workspaces.lock().unwrap().keys().cloned().collect();
    for id in ids {
        tokio::spawn(d.clone().reconcile(id));
    }
    tokio::spawn(d.clone().checkpoint_loop());
    tokio::spawn(d.clone().watchdog_loop());
    tokio::spawn(d.clone().messages_loop());
    tokio::spawn(d.clone().orchestrator_loop());
    tokio::spawn(d.clone().idle_loop());
    tokio::spawn(d.clone().reclaim_loop());
    tokio::spawn(d.clone().rollout_loop());
    tokio::spawn(d.clone().transcript_backfill());
    {
        let d = d.clone();
        tokio::spawn(async move { d.msb.protect_host_services().await });
    }
    use tokio::signal::unix::{SignalKind, signal};
    let (mut term, mut int) = (
        signal(SignalKind::terminate())?,
        signal(SignalKind::interrupt())?,
    );
    let mut moved = false;
    let mut relay_moved = false;
    loop {
        let conn = tokio::select! {
            c = listener.accept() => match c {
                Ok((c, _)) => c,
                // Out of descriptors, say: dined waits and goes on.
                Err(e) => {
                    crate::accept::after_error("the CLI socket", &e).await;
                    continue;
                }
            },
            _ = term.recv() => break,
            _ = int.recv() => break,
            _ = d.role_moved.notified() => {
                moved = true;
                break;
            }
            _ = d.relay_moved.notified() => {
                relay_moved = true;
                break;
            }
        };
        let d = d.clone();
        tokio::spawn(async move {
            if let Err(e) = d.serve(conn).await {
                tracing::debug!("connection ended: {e}");
            }
        });
    }
    d.drain().await;
    d.device_use_on_stop().await;
    // Every call its proxies made is on the disk before dined goes.
    if let Some(w) = crate::netlog::dined() {
        w.flush();
    }
    // Last, so peers stay connected while work drains.
    d.close_links().await;
    if moved {
        // A failure exit, so systemd's Restart=on-failure starts it again.
        anyhow::bail!("the fleet's control plane moved: restarting in this machine's new role");
    }
    Ok(match relay_moved {
        true => Stopped::RestartInPlace,
        false => Stopped::Exit,
    })
}

/// How long stopping waits for peers to hear that dined is going.
const CLOSE_LINKS: std::time::Duration = std::time::Duration::from_secs(3);

impl Daemon {
    /// Closes every iroh connection, the LAN gateway's too, so devices and
    /// other machines learn at once that this dined is gone and reconnect to
    /// the next one. Without it they wait out QUIC's idle timeout on a dead
    /// link.
    async fn close_links(&self) {
        let close = async {
            let gateway = async {
                if let Some(g) = &self.gateway {
                    g.close().await;
                }
            };
            tokio::join!(self.endpoint.close(), gateway);
        };
        if tokio::time::timeout(CLOSE_LINKS, close).await.is_err() {
            tracing::warn!("peers did not confirm the close within {CLOSE_LINKS:?}");
        }
    }
}

fn bind(paths: &Paths) -> anyhow::Result<UnixListener> {
    let dir = paths.socket.parent().expect("socket path has a parent");
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    // Made under another name and moved into place once it listens and
    // is private, so a client that finds the socket is answered. Before,
    // it appeared at bind, a moment before dined listened (and before its
    // mode was set): a client starting with dined could be refused.
    let name = paths
        .socket
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("dined.sock");
    let made = paths
        .socket
        .with_file_name(format!(".{name}.{}", std::process::id()));
    let _ = std::fs::remove_file(&made);
    let l = UnixListener::bind(&made)?;
    std::fs::set_permissions(&made, std::fs::Permissions::from_mode(0o600))?;
    std::fs::rename(&made, &paths.socket)?;
    Ok(l)
}

/// dine-guest is a static Linux binary copied into every sandbox.
fn find_guest_bin() -> anyhow::Result<PathBuf> {
    if let Some(p) = std::env::var_os("DINE_GUEST") {
        return Ok(p.into());
    }
    // Resolved: on macOS current_exe is the path dined was started by,
    // ~/.local/bin/dine (a link), not the build folder it points into.
    let exe = std::env::current_exe().and_then(std::fs::canonicalize)?;
    let dir = exe.parent().expect("exe has a parent");
    // A sandbox runs Linux for the host's processor, so a checkout's
    // dine-guest is the one built for it.
    let target = match crate::sandbox::Arch::here() {
        crate::sandbox::Arch::X86_64 => "x86_64-unknown-linux-musl",
        crate::sandbox::Arch::Aarch64 => "aarch64-unknown-linux-musl",
    };
    let candidates = [
        dir.join("dine-guest"),
        dir.join(format!("../{target}/release/dine-guest")),
    ];
    candidates.into_iter().find(|p| p.is_file()).ok_or_else(|| {
        anyhow::anyhow!(
            "dine-guest not found next to {}; set DINE_GUEST",
            exe.display()
        )
    })
}

/// Each workspace's last change written to its file, by number.
#[derive(Default)]
struct Saves {
    next: std::sync::atomic::AtomicU64,
    written: Mutex<HashMap<WorkspaceId, Arc<Mutex<Option<u64>>>>>,
}

impl Saves {
    /// The next change's number; taken under the workspace's slot, so
    /// numbers follow the order of its changes.
    fn number(&self) -> u64 {
        self.next.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
    }

    /// Workspace `id`'s last change written. Held while a change to it is
    /// made, written and shown; taken before the lock on every workspace.
    fn slot(&self, id: &WorkspaceId) -> Arc<Mutex<Option<u64>>> {
        self.written
            .lock()
            .unwrap()
            .entry(id.clone())
            .or_default()
            .clone()
    }

    /// A new slot for workspace `id`, made just now: one removed before
    /// under the same id is not held back by its removal.
    fn fresh_slot(&self, id: &WorkspaceId) -> Arc<Mutex<Option<u64>>> {
        let slot = Arc::<Mutex<Option<u64>>>::default();
        self.written
            .lock()
            .unwrap()
            .insert(id.clone(), slot.clone());
        slot
    }
}

impl Daemon {
    /// Stops for a restart without losing work: new creations, starts and
    /// agents are refused, and each operation in progress runs to its next
    /// saved step, for at most `DRAIN`. Sandboxes keep running; the next
    /// dined resumes whatever was left unfinished.
    async fn drain(&self) {
        self.draining
            .store(true, std::sync::atomic::Ordering::SeqCst);
        tracing::info!("stopping: letting work in progress reach a saved step");
        // Sandboxes' calls to their services in parallel with the rest.
        let services = self.drain_services();
        let locks: Vec<_> = self.locks.lock().unwrap().values().cloned().collect();
        let settled = tokio::time::timeout(DRAIN, async {
            let mut held = Vec::new();
            for l in &locks {
                held.push(l.lock().await);
            }
            let _turn = self.schedule_turn.lock().await;
            drop(held);
        });
        let (settled, ()) = tokio::join!(settled, services);
        match settled {
            Ok(()) => tracing::info!("stopped; the next dined resumes any unfinished work"),
            Err(_) => tracing::warn!(
                "work still running after {DRAIN:?}; stopping anyway, the next dined resumes it"
            ),
        }
    }

    fn draining(&self) -> bool {
        self.draining.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Refuses new work while dined is stopping. Long operations call it
    /// between saved steps too, so they stop at the next one.
    fn accepting(&self) -> anyhow::Result<()> {
        if self.draining() {
            anyhow::bail!("dined is restarting; try again in a few seconds");
        }
        Ok(())
    }

    /// Applies `f` to a workspace and persists it. Returns the new value.
    ///
    /// The change is shown (to `get`, the API, every other task) only once
    /// its file is written and synced, so a dined killed at any moment
    /// comes back with every change anyone was shown. Before, a change was
    /// shown first and written after: a dined killed in between forgot a
    /// change a client had seen (a sandbox shown paused came back running).
    ///
    /// The file is written outside the lock on every workspace, under this
    /// workspace's own (`Saves::slot`): a slow disk or one busy sandbox
    /// holds up no other, and changes to one workspace are made, written
    /// and shown one at a time, in order.
    fn update(&self, id: &WorkspaceId, f: impl FnOnce(&mut Workspace)) -> Option<Workspace> {
        let slot = self.saves.slot(id);
        let mut written = slot.lock().unwrap();
        let mut w = self.get(id)?;
        f(&mut w);
        if let Err(e) = self.save_as(&mut written, &w, self.saves.number()) {
            tracing::error!("saving {id}: {e}");
        }
        *self.workspaces.lock().unwrap().get_mut(id)? = w.clone();
        drop(written);
        self.changed();
        Some(w)
    }

    /// Like `update`, for a change decided against every workspace (room
    /// on this machine, a free address): `f` runs under the lock on every
    /// workspace, held until the change is written and shown, so no other
    /// such decision sees the machine without it. An error from `f`
    /// changes nothing.
    fn update_checked<T>(
        &self,
        id: &WorkspaceId,
        f: impl FnOnce(&BTreeMap<WorkspaceId, Workspace>, &mut Workspace) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        let slot = self.saves.slot(id);
        let mut written = slot.lock().unwrap();
        let mut all = self.workspaces.lock().unwrap();
        let mut w = all
            .get(id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("no workspace {id}"))?;
        let t = f(&all, &mut w)?;
        if let Err(e) = self.save_as(&mut written, &w, self.saves.number()) {
            tracing::error!("saving {id}: {e}");
        }
        all.insert(id.clone(), w);
        drop(all);
        drop(written);
        self.changed();
        Ok(t)
    }

    /// Writes `w` as change `n` (`Saves::number`), with its slot
    /// (`Saves::slot`) held as `written`, unless a later change was written
    /// already or the workspace was removed.
    fn save_as(&self, written: &mut Option<u64>, w: &Workspace, n: u64) -> anyhow::Result<()> {
        if written.is_none_or(|last| last < n) {
            self.store.save(w)?;
            *written = Some(n);
        }
        Ok(())
    }

    /// Removes workspace `id`'s file for good: no write still under way
    /// brings it back.
    fn unpersist(&self, id: &WorkspaceId) -> anyhow::Result<()> {
        let slot = self.saves.slot(id);
        let mut written = slot.lock().unwrap();
        *written = Some(u64::MAX);
        self.store.remove(id)
    }

    fn get(&self, id: &WorkspaceId) -> Option<Workspace> {
        self.workspaces.lock().unwrap().get(id).cloned()
    }

    fn require(&self, id: &WorkspaceId) -> anyhow::Result<Workspace> {
        self.get(id)
            .ok_or_else(|| anyhow::anyhow!("no workspace {id}"))
    }

    fn set_state(&self, id: &WorkspaceId, state: SandboxState, detail: Option<String>) {
        let mut was = None;
        let w = self.update(id, |w| {
            was = Some(w.state);
            w.state = state;
            w.detail = detail.map(|d| clip(&d, 2000));
            // A sandbox that failed is no longer paused.
            if state == SandboxState::Failed {
                w.paused = None;
            }
        });
        if let Some(w) = w
            && state == SandboxState::Failed
            && was != Some(SandboxState::Failed)
        {
            self.sandbox_failed(&w, w.detail.as_deref());
        }
    }

    /// Marks sandbox `id` failed over `e`, after keeping the whole story
    /// for its owner (`FailureLog`, `dine logs`): the error, the command
    /// behind it with all it printed, its unit's journal and the end of the
    /// sandbox's own logs. The message shown is never empty.
    async fn fail(&self, id: &WorkspaceId, e: &anyhow::Error) {
        tracing::error!("{id}: {e:#}");
        let name = id.sandbox_name();
        let unit = crate::failure::command(e).and_then(|c| c.unit.clone());
        let backend = match self.get(id) {
            Some(w) => self.backend_of(&w).unwrap_or_else(|_| self.msb.clone()),
            None => self.msb.clone(),
        };
        let context = backend.failure_context(&name, unit.as_deref()).await;
        if let Err(err) = self.failures.record(&name, now_ms(), e, context) {
            tracing::error!("{id}: keeping its failure log: {err}");
        }
        self.set_state(id, SandboxState::Failed, Some(crate::failure::message(e)));
    }

    /// Says what a sandbox is doing without changing its state.
    fn set_detail(&self, id: &WorkspaceId, detail: Option<String>) {
        self.update(id, |w| w.detail = detail.map(|d| clip(&d, 2000)));
    }

    fn lock_for(&self, id: &WorkspaceId) -> Arc<tokio::sync::Mutex<()>> {
        self.locks
            .lock()
            .unwrap()
            .entry(id.clone())
            .or_default()
            .clone()
    }

    fn changed(&self) {
        self.changes.send_modify(|v| *v += 1);
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }

    pub fn infos(&self) -> Vec<WorkspaceInfo> {
        let seen = self.seen();
        let ports = self.ports.lock().unwrap().clone();
        let activity = self.activity.lock().unwrap().clone();
        let pids = self.pids.lock().unwrap().clone();
        let branches = self.branches.lock().unwrap().clone();
        self.workspaces
            .lock()
            .unwrap()
            .values()
            .map(|w| {
                let mut info = w.info(
                    ports.get(&w.id).cloned().unwrap_or_default(),
                    &activity,
                    &pids,
                    branches.get(&w.id).cloned().unwrap_or_default(),
                );
                info.memory = Some(self.sandbox_memory(w));
                info.disk_used_mib = self.sandbox_disk(&w.id);
                info.pausable = seen.check(w, dine_proto::PauseReason::Asked).is_ok();
                info.vitals = self
                    .vitals_now(&w.id)
                    .filter(|_| w.state == SandboxState::Running);
                info
            })
            .collect()
    }

    /// The msb backend with the real values of the secrets this workspace's
    /// policy grants: msb needs them in its environment whenever it may boot
    /// the sandbox.
    /// This machine's settings, with the fleet's Pi models.
    fn machine_settings(&self) -> dine_proto::MachineSettings {
        let p = self.profile();
        dine_proto::MachineSettings {
            pi_models: p.pi_models,
            pi_default_model: p.pi_default_model,
            ..self.machine.lock().unwrap().clone()
        }
    }

    /// Checks, keeps and applies new machine settings. Sandboxes made from
    /// now on get them; running ones keep what they have.
    /// This machine's settings. Pi's models are the fleet's, from the
    /// profile; `MachineSettings` still carries them for older apps.
    async fn set_machine_settings(
        self: &Arc<Self>,
        s: dine_proto::MachineSettings,
        p: &Principal,
    ) -> anyhow::Result<Response> {
        let s = crate::machine::check(s).map_err(anyhow::Error::msg)?;
        let profile = self.profile();
        if (&s.pi_models, &s.pi_default_model) != (&profile.pi_models, &profile.pi_default_model) {
            let change = dine_proto::profile::ProfileChange::SetPi {
                models: s.pi_models.clone(),
                default_model: s.pi_default_model.clone(),
            };
            let r = match self.is_control_plane() {
                true => self.profile_update(change)?,
                false => {
                    self.to_control_plane(Request::ProfileUpdate { change }, p)
                        .await?
                }
            };
            if let Response::Error { message } = r {
                anyhow::bail!(message);
            }
        }
        self.keep_machine_settings(s)?;
        Ok(Response::MachineSettings {
            settings: self.machine_settings(),
        })
    }

    /// Saves this machine's own settings, without Pi's (the fleet's).
    fn keep_machine_settings(&self, s: dine_proto::MachineSettings) -> anyhow::Result<()> {
        let here = dine_proto::MachineSettings {
            pi_models: None,
            pi_default_model: None,
            ..s
        };
        let mut kept = self.machine.lock().unwrap();
        crate::machine::save(&self.machine_path, &here)?;
        *kept = here;
        Ok(())
    }

    /// The backend workspace `w` runs on, without its secrets: this
    /// machine's own, or the Sprites one.
    fn backend_of(&self, w: &Workspace) -> anyhow::Result<Backend> {
        self.backend_at(w.place)
    }

    /// The backend of a sandbox at `place`.
    fn backend_at(&self, place: dine_proto::Place) -> anyhow::Result<Backend> {
        match place {
            dine_proto::Place::Here => Ok(self.msb.clone()),
            dine_proto::Place::Sprite => self.sprite_backend(),
        }
    }

    /// The Sprites backend, with the vault's `fly` token (see
    /// `sprites::token_from` for when there is one). One API client per
    /// token, so its one-create-at-a-time lock covers every create.
    fn sprite_backend(&self) -> anyhow::Result<Backend> {
        let enabled = std::env::var("DINE_SPRITES").as_deref() == Ok("1");
        let token =
            crate::sprites::token_from(enabled, self.is_control_plane(), &self.vault.list()?)?;
        let api = {
            let mut held = self.sprites.lock().unwrap();
            match &*held {
                Some((t, api)) if *t == token => api.clone(),
                _ => {
                    let api = Arc::new(crate::sprites::Sprites::new(
                        crate::sprites::API,
                        token.clone(),
                    )?);
                    *held = Some((token, api.clone()));
                    api
                }
            }
        };
        Ok(Backend::Sprite(
            crate::sprites::backend::SpriteBackend::new(api, std::env::current_exe()?),
        ))
    }

    fn msb_for(&self, w: &Workspace) -> anyhow::Result<Backend> {
        if !w.place.is_here() {
            // A Sprite holds no credential (`policy::sprite_check`) and its
            // traffic never passes this machine's egress proxy.
            return self.backend_of(w);
        }
        let held = self.held_credentials(w)?;
        if self.msb.net_engine() {
            // A gVisor sandbox: its network is dine-net, which holds the
            // values; nothing goes to the backend's environment.
            let plan = crate::gvisor_net::NetPlan::new(
                crate::policy::net_secrets(&w.policy, &held)?,
                &self.net_ca()?,
            );
            return Ok(self.msb.with_net(Arc::new(plan)));
        }
        let (host, guest) = crate::policy::msb_env(&w.policy, &held)?;
        let msb = self.msb.with_secrets(host, guest);
        Ok(match self.net_audit_of(w)? {
            Some(a) => msb.with_audit(&a),
            None => msb,
        })
    }

    /// The CA gVisor sandboxes trust for dine-net: made once, kept sealed
    /// in the data directory, its key handed only to dine-net.
    pub(super) fn net_ca(&self) -> anyhow::Result<crate::gvisor_net::Ca> {
        if let Some(ca) = self.net_ca.get() {
            return Ok(ca.clone());
        }
        let bytes = self
            .sealed
            .read_or_make(&self.data_dir.join("gvisor-net-ca"), || {
                Ok(serde_json::to_vec(&crate::gvisor_net::Ca::make()?)?)
            })?;
        let ca: crate::gvisor_net::Ca = serde_json::from_slice(&bytes)?;
        Ok(self.net_ca.get_or_init(|| ca).clone())
    }

    /// Only the owning uid may use the Unix socket.
    async fn serve(self: Arc<Self>, conn: UnixStream) -> anyhow::Result<()> {
        // The kernel's word on the caller's uid: SO_PEERCRED on Linux,
        // getpeereid on macOS.
        let peer = conn.peer_cred()?.uid();
        if peer != rustix::process::getuid().as_raw() {
            anyhow::bail!("refusing uid {peer}");
        }
        api::serve(self, Principal::Owner, None, conn).await
    }

    /// Requests that end with one reply. Streaming requests go elsewhere.
    pub async fn handle(self: &Arc<Self>, req: Request, p: &Principal) -> anyhow::Result<Response> {
        // Grants, LAN links and push subscriptions remember the device that made
        // them, so revoking it takes them away. The owner and LAN-open mode have
        // no device key: theirs last until they expire or are removed.
        let issuer = match p {
            Principal::Client(k) => Some(*k),
            _ => None,
        };
        // A plug-in credential is checked against the plug-in installed here.
        self.cred_plugin_check(&req)?;
        // The fleet's state is on the control plane: a worker asks it.
        if !self.is_control_plane() && control::for_control_plane(&req) {
            return self.to_control_plane(req, p).await;
        }
        Ok(match req {
            Request::New {
                projects,
                agent,
                credentials,
                files,
                network,
                delegate,
                browser_profiles,
                bare,
                tune,
            } => {
                if let Some(m) = tune.model.as_deref().filter(|m| !m.trim().is_empty()) {
                    self.check_reachable(m.trim()).await?;
                }
                let mut known = self.known_credentials().await?;
                let chrome = self.chrome_choose_all(&browser_profiles, p).await?;
                // The CLI signed in as a device asks as that device, whose
                // credentials (the sole owner's own among them) it may give.
                let signer = match p {
                    Principal::Owner => self.signer(),
                    _ => None,
                };
                let who = signer.as_ref().unwrap_or(p);
                let asked = github_app::Asked::new(
                    &projects,
                    &agent,
                    credentials.as_deref(),
                    bare.is_some(),
                    &tune,
                );
                let github = self.github_for_new(&known, asked, who).await?;
                if !github.add.is_empty() {
                    known = self.known_credentials().await?;
                }
                let (agent, notes) = self.new_workspace(
                    projects,
                    agent,
                    credentials,
                    who,
                    &known,
                    lifecycle::Extras {
                        files,
                        network,
                        delegate,
                        chrome,
                        bare,
                        model: tune.model.filter(|m| !m.trim().is_empty()),
                        instructions: tune.instructions.filter(|i| !i.trim().is_empty()),
                        effort: tune.effort.filter(|e| !e.trim().is_empty()),
                        size: tune.size,
                        resume: tune.resume,
                        sign_in: tune.sign_in,
                        place: tune.place,
                        proof: grants::current_proof(),
                        github,
                        ..Default::default()
                    },
                )?;
                Response::Created { agent, notes }
            }
            Request::Me => self.me(p),
            Request::Avatar => self.avatar(p).await?,
            Request::UserAvatar { email } => self.user_avatar(p, &email).await?,
            Request::List => Response::Workspaces {
                workspaces: self.infos_for(p),
                memory: Some(self.machine_memory()),
                // Folder names of the host's home: for the fleet's owner only.
                disk: self.machine_disk().filter(|_| {
                    !matches!(
                        p,
                        Principal::User { role, .. }
                            if *role != dine_proto::profile::Role::Owner
                    )
                }),
            },
            Request::Stop { workspace } => self.stop(&workspace).await?,
            Request::Pause { workspace } => {
                self.pause(&workspace, dine_proto::PauseReason::Asked)
                    .await?;
                Response::Ok
            }
            Request::Start { workspace } => self.start(&workspace).await?,
            Request::Remove { workspace, force } => self.remove(&workspace, force).await?,
            Request::TranscriptList { query, before } => self.transcript_list(p, query, before)?,
            Request::TranscriptGet { workspace } => self.transcript_get(p, &workspace)?,
            Request::TranscriptRead {
                workspace,
                name,
                offset,
            } => self.transcript_read(p, &workspace, &name, offset)?,
            Request::TranscriptDelete { workspace } => self.transcript_delete(p, &workspace)?,
            Request::CpTranscriptPut {
                workspace,
                meta,
                deleted,
            } => {
                let Principal::Machine(k) = p else {
                    anyhow::bail!("not allowed");
                };
                Response::TranscriptLogs {
                    logs: self.cp_transcript_put(&workspace, &meta.0, deleted, &k.to_string())?,
                }
            }
            r @ Request::CpTranscriptLog { .. } => {
                let Principal::Machine(k) = p else {
                    anyhow::bail!("not allowed");
                };
                self.cp_transcript_log(r, &k.to_string())?
            }
            Request::ResizePlan { workspace, resize } => Response::ResizePlan {
                plan: self.resize_plan(&workspace, &resize).await?,
            },
            Request::Resize { workspace, resize } => Response::ResizePlan {
                plan: self.resize(&workspace, &resize).await?,
            },
            Request::Screen { agent, lines } => self.show(&agent, lines).await?,
            Request::Interrupt { agent } => self.interrupt(&agent).await?,
            Request::RenameAgent { agent, name } => self.rename_agent(&agent, name.as_deref())?,
            Request::RenameGroup { workspace, name } => {
                self.rename_group(&workspace, name.as_deref())?
            }
            Request::StopAgent { agent } => self.stop_agent(&agent).await?,
            Request::RemoveAgent { agent } => self.remove_agent(&agent).await?,
            Request::UpdatePolicy { workspace, change } => {
                self.update_policy_as(p, &workspace, change).await?
            }
            Request::SetModel {
                agent,
                model,
                grant,
            } => self.set_model(p, &agent, &model, grant).await?,
            Request::GrantPreview {
                workspace,
                port,
                key,
                ttl_secs,
            } => self.grant_preview(workspace, port, &key, ttl_secs, issuer, p.email())?,
            Request::Changes { workspace } => self.changes(&workspace).await?,
            Request::Diff {
                workspace,
                project,
                path,
            } => self.diff(&workspace, &project, &path).await?,
            Request::AddClient { key, name, gateway } => {
                self.admit_device(&key, &name, gateway).await?
            }
            Request::WebConfig => self.web_config(),
            Request::LanApp { on } => self.lan_app(on).await?,
            Request::ProfileGet => Response::profile(self.profile_view(p)),
            Request::ProfileUpdate { change } => {
                self.check_identity_owner(&change, p)?;
                self.profile_update_by(change, p)?
            }
            Request::ProfileBlob { sha256, offset } => self.profile_blob(&sha256, offset, p)?,
            Request::ProfileUpload {
                sha256,
                size,
                offset,
                data,
            } => self.profile_upload(&sha256, size, offset, &data)?,
            Request::LanPreview { workspace, port } => {
                let by = match (issuer, p.email()) {
                    (Some(k), _) => Some(crate::lan::Issuer::Device(k)),
                    (None, Some(e)) => Some(crate::lan::Issuer::Person(e)),
                    (None, None) => None,
                };
                self.lan_preview(workspace, port, by).await?
            }
            Request::CreateInvite => self.create_invite().await?,
            Request::PushKey => self.push_key(issuer),
            Request::Prepare => {
                crate::base::ensure(&self.msb, |s| tracing::info!("{s}")).await?;
                Response::Ok
            }
            Request::Browser { workspace, on } => self.browser(&workspace, on).await?,
            Request::ScheduleList => self.schedule_list(p),
            Request::ScheduleSave { schedule } => self.schedule_save(*schedule, p)?,
            Request::ScheduleDelete { id } => self.schedule_delete(&id, p)?,
            Request::SchedulePause { id, paused } => self.schedule_pause(&id, paused, p)?,
            Request::ScheduleRunNow { id } => self.schedule_run_now(&id, p)?,
            Request::Presets => Response::Presets {
                presets: crate::presets::infos(),
            },
            Request::Models => self.models(p).await?,
            Request::ProviderSave { provider } => self.provider_save(p, provider).await?,
            Request::ProviderDelete { id } => self.provider_delete(p, &id).await?,
            Request::ProviderModels { base_url, env } => {
                self.provider_models(p, &base_url, env.as_deref()).await?
            }
            Request::PushSubscribe {
                endpoint,
                p256dh,
                auth,
            } => self.push_subscribe(
                crate::push::Subscription {
                    endpoint,
                    p256dh,
                    auth,
                },
                issuer,
                p,
            )?,
            Request::PushUnsubscribe { endpoint } => self.push_unsubscribe(&endpoint)?,
            Request::Join { token } => self.join(&token).await?,
            Request::Fleet => self.fleet_info(),
            Request::Devices => self.devices(p),
            Request::DevicesUsed { used } => self.devices_used(p, used)?,
            Request::SetRelay { relay } => self.set_relay(relay)?,
            Request::RelayReach { host } => {
                crate::relay_host::check_host(&host)?;
                crate::relay_host::https_answers(&host).await?;
                Response::Ok
            }
            Request::Revoke { id } => self.revoke(&id, p == &Principal::Owner)?,
            Request::RenameMachine { machine, name } => {
                self.rename_machine(&machine, &name, matches!(p, Principal::Machine(_)))
                    .await?
            }
            Request::MachineSettingsGet => Response::MachineSettings {
                settings: self.machine_settings(),
            },
            Request::MachineSettingsSet { settings } => {
                self.set_machine_settings(settings, p).await?
            }
            Request::SetupScriptGet => Response::SetupScript {
                status: self.setup_script_status(),
            },
            Request::SetupScriptSet { script } => self.set_setup_script(script).await?,
            Request::Propose { text, catalog, .. } => {
                self.propose(&text, &catalog, p, |_| {}).await?
            }
            Request::UpdateStatus => self.update_reply(),
            Request::UpdateSet { settings } => self.set_update_settings(settings, p)?,
            Request::UpdatePause { paused } => self.pause_updates(paused, p)?,
            Request::UpdateNow => self.update_now().await,
            Request::CredAdd {
                name,
                env,
                hosts,
                value,
                headers,
            } => {
                self.cred_add(
                    crate::vault::Credential {
                        name,
                        env,
                        hosts,
                        value: value.clone().unwrap_or_default(),
                        headers,
                        grant_by_default: None,
                        ..Default::default()
                    },
                    value.is_none(),
                    p,
                )
                .await?
            }
            Request::CredList => self.cred_list(p)?,
            Request::GithubRepos {
                credential,
                refresh,
                name,
            } => {
                self.github_repos(credential.as_deref(), refresh, name.as_deref(), p)
                    .await?
            }
            Request::GithubFeed { refresh } => Response::GithubFeed {
                accounts: self.github_feeds(refresh, p).await?,
            },
            Request::GithubPull {
                credential,
                repo,
                number,
                seen,
            } => {
                self.github_pull(&credential, &repo, number, seen, p)
                    .await?
            }
            Request::GithubUsage => self.github_usage(p).await?,
            Request::CredRemove { name } => self.cred_remove(&name, p).await?,
            Request::ChromeProfileList => self.chrome_list(p)?,
            Request::ChromeProfileImport { name, archive } => {
                self.chrome_import(p, &name, &archive)?
            }
            Request::ChromeProfileSet {
                profile,
                rename,
                read_only,
            } => self.chrome_set(p, &profile, rename, read_only)?,
            Request::ChromeProfileRemove { profile } => self.chrome_remove(p, &profile)?,
            Request::ChromeProfileSignIn { name, update } => {
                self.chrome_signin(&name, update, p).await?
            }
            Request::ChromeProfileSave { workspace } => {
                self.chrome_signin_save(&workspace, p).await?
            }
            Request::ConnectorList => self.connector_list(p)?,
            Request::ConnectorClientSet {
                provider,
                client,
                label,
                client_id,
                client_secret,
                redirect_uri,
            } => self.connector_client_set(
                &provider,
                client,
                label,
                client_id,
                client_secret,
                redirect_uri,
            )?,
            Request::ConnectorClientRename {
                provider,
                client,
                label,
            } => self.connector_client_rename(&provider, &client, &label)?,
            Request::ConnectorClientRemove { provider, client } => {
                self.connector_client_remove(&provider, client.as_deref())?
            }
            r @ Request::ConnectBegin { .. } => self.connect_begin(r, p).await?,
            Request::GithubAppBegin { redirect_uri, org } => {
                self.github_app_begin(&redirect_uri, org.as_deref(), p)?
            }
            Request::AwsConnectBegin { region, policies } => {
                self.aws_connect_begin(&region, &policies, p)?
            }
            Request::AwsConnectStatus { id } => self.aws_connect_status(&id, p)?,
            Request::AzureAppSet {
                client_id,
                label,
                redirect_uri,
            } => {
                self.azure_app_set(&client_id, label, &redirect_uri, p)
                    .await?
            }
            Request::AzureAppList => self.azure_app_list(p)?,
            Request::AzureSetupBegin {
                permission,
                tenant,
                label,
                redirect_uri,
            } => {
                self.azure_setup_begin(&permission, tenant.as_deref(), label, &redirect_uri, p)
                    .await?
            }
            Request::AzureSetupStatus { id } => self.azure_setup_status(&id, p)?,
            Request::AzureSetupCancel { id } => self.azure_setup_cancel(&id, p)?,
            Request::AzureAppRemove { id } => self.azure_app_remove(&id, p).await?,
            Request::AzureConnectBegin {
                app,
                tenant,
                redirect_uri,
                remove,
            } => self.azure_connect_begin(
                app.as_deref(),
                tenant.as_deref(),
                redirect_uri.as_deref(),
                remove.as_deref(),
                p,
            )?,
            Request::AzureConnectStatus { id } => self.azure_connect_status(&id, p)?,
            Request::AzureConnectFinish {
                id,
                scope,
                role,
                resources,
                label,
                tags,
            } => {
                self.azure_connect_finish(&id, &scope, &role, &resources, label, &tags, p)
                    .await?
            }
            Request::GcpConnectBegin {
                project_id,
                preset,
                roles,
                client,
                redirect_uri,
                tags,
            } => self.gcp_connect_begin(
                &project_id,
                preset.as_deref(),
                &roles,
                client.as_deref(),
                &redirect_uri,
                &tags,
                p,
            )?,
            Request::GcpConnectStatus { id } => self.gcp_connect_status(&id, p)?,
            Request::AwsTemplateSet { url } => self.aws_template_set(&url).await?,
            Request::CpAwsCallback {
                code,
                trust_anchor_arn,
                profile_arn,
                role_arn,
            } => self.aws_callback(&code, &trust_anchor_arn, &profile_arn, &role_arn)?,
            Request::CpCallbackRegister { url, pin } => {
                let from = match p {
                    Principal::Machine(k) => Some(k.to_string()),
                    _ => None,
                };
                self.callback_register(&url, &pin, from)?
            }
            Request::GithubInstalled { installation_id } => {
                self.github_installed(installation_id, p).await?
            }
            Request::TokenConnect {
                provider,
                scope,
                token,
                label,
                tags,
            } => {
                self.token_connect(&provider, &scope, &token, label.as_deref(), &tags, p)
                    .await?
            }
            Request::GithubLimits {
                credential,
                repositories,
                workflows,
                access,
                copy,
            } => {
                self.github_limits(&credential, &repositories, workflows, &access, copy, p)
                    .await?
            }
            Request::ConnectionRename { credential, label } => {
                self.connection_rename(&credential, label, p)?
            }
            Request::ConnectFinish { state, code, error } => {
                self.connect_finish(&state, code, error, p).await?
            }
            Request::ChatgptConnectBegin { reconnect } => {
                self.chatgpt_connect_begin(p, reconnect).await?
            }
            Request::ChatgptConnectFinish { callback } => {
                self.chatgpt_connect_finish(&callback, p).await?
            }
            Request::CredCheck { name } => self.cred_check(&name, p).await?,
            Request::CredDefault { name, on } => self.cred_default(&name, on, p)?,
            Request::CredTags { name, tags } => self.cred_tags(&name, &tags, p)?,
            Request::CredRename { name, label } => self.cred_rename(&name, label, p)?,
            Request::CredSetValue { name, value } => {
                self.cred_set_value(&name, &value.0, p).await?
            }
            Request::SshKeyAdd {
                name,
                label,
                private_key,
                passphrase,
                hosts,
            } => self.ssh_key_add(
                &name,
                &label,
                private_key.as_deref(),
                passphrase.as_deref(),
                &hosts,
                p,
            )?,
            Request::KubeAdd {
                name,
                kubeconfig,
                context,
                namespaces,
                read_only,
                cloud,
            } => self.kube_add(
                access::KubeAdd {
                    name: name.as_deref(),
                    kubeconfig: &kubeconfig,
                    context: context.as_deref(),
                    namespaces: &namespaces,
                    read_only,
                    cloud: cloud.as_deref(),
                },
                p,
            )?,
            r @ Request::DbAdd { .. } => self.db_add(r, p)?,
            r @ Request::CredPluginAdd { .. } => self.cred_plugin_add(r, p)?,
            Request::CredPluginList => self.cred_plugin_list(),
            Request::CredPluginRemove { name } => self.cred_plugin_remove(&name).await?,
            Request::CredPluginInstall {
                dir,
                name,
                port,
                upstreams,
                exec,
            } => {
                let o = crate::cred_plugin::Install {
                    name,
                    port,
                    upstreams,
                    exec: exec.map(std::path::PathBuf::from),
                };
                self.cred_plugin_install(&dir, o).await?
            }
            Request::DbGuard {
                name,
                read_only,
                statement_timeout_ms,
            } => self.db_guard(&name, read_only, statement_timeout_ms, p)?,
            Request::DbTest { name } => self.db_test(&name, p).await?,
            Request::CloudAdd { name, spec, secret } => {
                self.cloud_add(name.as_deref(), &spec, &secret, p)?
            }
            Request::KubeLimits {
                name,
                namespaces,
                read_only,
            } => self.kube_limits(&name, &namespaces, read_only, p)?,
            Request::SshKeyHosts { name, hosts } => self.ssh_key_hosts(&name, &hosts, p)?,
            Request::SshKeyPin {
                name,
                host,
                port,
                keys,
                from,
            } => {
                self.ssh_key_pin_allowed(&name, &host, port, p)?;
                self.vault.pin(&name, &host, port, &keys, from)?;
                Response::Ok
            }
            Request::SshUsesRecord { uses } => self.ssh_uses_record(uses)?,
            Request::SshUseList { key } => self.ssh_use_list(key.as_deref(), p)?,
            Request::SshKeyUnpin { name, host, port } => {
                self.ssh_key_visible(&name, p)?;
                self.vault.unpin(&name, &host, port)?;
                Response::Ok
            }
            Request::AddProject { workspace, source } => {
                self.add_project(&workspace, source).await?
            }
            Request::RemoveProject { workspace, name } => {
                self.remove_project(&workspace, &name).await?
            }
            Request::FileUpload {
                sha256,
                size,
                offset,
                data,
            } => self.file_upload(&sha256, size, offset, &data)?,
            Request::FilePlace { workspace, files } => self.file_place(&workspace, &files).await?,
            Request::SendMessage { agent, text, now } => {
                let from = p.email().unwrap_or_else(|| "owner".into());
                Response::MessageQueued {
                    id: self.queue(&agent, &text, &from, None, now)?,
                }
            }
            Request::VoiceGet => self.voice_get(p)?,
            Request::VoiceSet { settings } => self.voice_set(settings)?,
            Request::VoicePrefsSet { prefs } => self.voice_prefs_set(p, prefs)?,
            r @ (Request::VoiceVoices | Request::VoicePreview { .. } | Request::VoiceCheck) => {
                self.on_speech_machine(r).await?
            }
            Request::AgentAnswer { agent, since_ms } => Response::AgentAnswer {
                text: self.answer_since(&agent, since_ms).await?,
            },
            Request::Messages { agent } => Response::Messages {
                messages: self.agent_messages(&agent)?,
            },
            Request::Recover { workspace } => self.recover(&workspace).await?,
            Request::Checkpoints { workspace } => self.checkpoints(&workspace)?,
            Request::SandboxAudit { workspace } => self.sandbox_audit(&workspace)?,
            Request::NetAudit {
                query,
                summary,
                fleet,
            } => self.net_audit_request(p, query, summary, fleet).await,
            Request::NetAuditPeer {
                query,
                summary,
                viewer,
                proof,
            } => self.net_audit_peer(&query, summary, viewer, proof.as_ref(), p),
            Request::NetVerify => self.net_verify(),
            Request::FailureLog { workspace } => {
                self.require(&workspace)?;
                Response::FailureLog {
                    log: self.failures.get(&workspace.sandbox_name()),
                }
            }
            Request::Vitals {
                workspace,
                from_ms,
                to_ms,
                max_points,
            } => self.vitals(&workspace, from_ms, to_ms, max_points).await?,
            Request::RestoreCheckpoint {
                workspace,
                project,
                checkpoint,
            } => {
                self.restore_checkpoint(&workspace, &project, &checkpoint)
                    .await?
            }
            Request::WorkPack {
                workspace,
                project,
                offset,
                haves,
            } => {
                let haves = haves.map_or(
                    crate::work_pack::Haves::Remotes,
                    crate::work_pack::Haves::Commits,
                );
                self.work_pack(&workspace, project.as_deref(), offset, &haves)
                    .await?
            }
            Request::PackLink {
                machine,
                workspace,
                project,
            } => self.pack_link(p, &machine, &workspace, project)?,
            Request::DeviceLookup { user_code } => self.device_lookup(p, &user_code)?,
            Request::DeviceDecide {
                user_code,
                approve,
                machine,
                credentials,
            } => self.device_decide(p, &user_code, approve, machine, credentials)?,
            Request::PairStart { name } => self.pair_start(p, &name, None)?,
            Request::PairPoll { device_code } => self.pair_poll(&device_code)?,
            Request::PairRedeem { token, name } => self.pair_start(p, &name, Some(&token))?,
            Request::PairLookup { code } => self.pair_lookup(p, &code)?,
            Request::PairDecide { code, approve, key } => {
                self.pair_decide(p, &code, approve, key.as_deref()).await?
            }
            Request::PairInvite => self.pair_invite(p)?,
            Request::PairInviteStatus { token } => self.pair_invite_status(p, &token)?,
            // Streams, answered in `api::serve`.
            Request::WorkPackStream { .. } | Request::FileUploadStream { .. } => {
                anyhow::bail!("this request is answered on a stream of its own")
            }
            Request::FilesArchive { workspace, offset } => {
                self.files_archive(&workspace, offset).await?
            }
            Request::FileBlob { sha256, offset } => self.file_blob(&sha256, offset)?,
            Request::AddAgent { workspace, agent } => {
                self.add_agent(&workspace, agent, p.email()).await?
            }
            Request::SetDelegate {
                workspace,
                delegate,
            } => self.set_delegate(&workspace, delegate).await?,
            Request::FromSandbox { caller, request } => {
                let sender = match p {
                    Principal::Machine(k) => Some(k),
                    _ => None,
                };
                self.from_sandbox(caller, request, sender).await?
            }
            Request::NetDefaultSet { network } => self.net_default_set(network, p)?,
            Request::AgentDefList => self.agent_def_list(p)?,
            Request::ArtifactList => Response::Artifacts {
                artifacts: self.artifacts.list(p, &self.profile().users),
            },
            Request::ArtifactGet { id } => {
                let (artifact, body) = self
                    .artifacts
                    .get(p, &self.profile().users, &id)
                    .map_err(anyhow::Error::msg)?;
                Response::Artifact { artifact, body }
            }
            Request::ArtifactRead {
                id,
                path,
                images,
                offset,
                version,
            } => {
                let users = &self.profile().users;
                let piece = match images {
                    true => self
                        .artifacts
                        .read_image(p, users, &id, path.as_deref(), offset),
                    false => self.artifacts.read(
                        p,
                        users,
                        &id,
                        path.as_deref(),
                        offset,
                        version.as_deref(),
                    ),
                }
                .map_err(anyhow::Error::msg)?;
                Response::ArtifactBytes {
                    data: data_encoding::BASE64.encode(&piece.data),
                    size: piece.size,
                    version: piece.version,
                    media: piece.media,
                }
            }
            Request::ChatStart {
                harness,
                credential,
            } => self.chat_start(p, harness, credential).await?,
            Request::ChatGet { after, wait_ms } => self.chat_get(p, after, wait_ms).await?,
            Request::ChatSend { text } => self.chat_send(p, &text).await?,
            Request::ChatDecide { id, approve } => self.chat_decide(p, id, approve)?,
            Request::ChatOutcome { id, ok, text } => self.chat_outcome(p, id, ok, &text)?,
            Request::CallList => self.call_list(p),
            Request::ApprovalList => self.approval_list(p),
            Request::ApprovalDecide { id, approve } => self.approval_decide(&id, approve, p)?,
            Request::CallDecide { id, approve } => self.call_decide(&id, approve, p)?,
            Request::CallHangUp { id } => self.call_hang_up(&id, p).await?,
            Request::CallLimitsSet { limits } => self.call_limits_set(limits)?,
            Request::CallConnect { key } => self.call_connect(&key, p).await?,
            Request::CallDisconnect => self.call_disconnect()?,
            Request::ArtifactDelete { id } => {
                self.artifacts
                    .delete(p, &self.profile().users, &id)
                    .map_err(anyhow::Error::msg)?;
                Response::Ok
            }
            Request::AgentDefSave { def } => self.agent_def_save(*def, p)?,
            Request::AgentDefRemove { id } => self.agent_def_remove(&id, p)?,
            Request::AgentDefStart { id, prompt, files } => {
                let here = self.identity.public().to_string();
                self.agent_def_start(&id, prompt, files, p, &here).await?
            }
            Request::GrantLedger => self.grant_ledger()?,
            Request::CpGrantImport { grants } => {
                let Principal::Machine(k) = p else {
                    anyhow::bail!("not allowed")
                };
                self.cp_grant_import(&k.to_string(), grants)?
            }
            Request::CpCredentials {
                names,
                workspace,
                proofs,
                removed,
                ask,
                born,
            } => {
                let Principal::Machine(k) = p else {
                    anyhow::bail!("not allowed")
                };
                let asking = crate::daemon::grants::Asking { ask, born };
                self.cp_credentials(&k.to_string(), names, workspace, proofs, removed, asking)
                    .await?
            }
            Request::CpApprovalAsk {
                workspace,
                born,
                action,
                credential,
                agent,
                agent_title,
            } => {
                let Principal::Machine(k) = p else {
                    anyhow::bail!("not allowed")
                };
                let from = crate::approvals::Requester {
                    workspace,
                    born,
                    agent,
                    agent_title,
                    owner: None,
                    machine: Some(k.to_string()),
                };
                self.cp_approval_ask(from, action, credential)?
            }
            Request::CpApprovalGet {
                workspace,
                born,
                id,
            } => {
                let Principal::Machine(k) = p else {
                    anyhow::bail!("not allowed")
                };
                self.cp_approval_get(&k.to_string(), &workspace, born.as_deref(), &id)?
            }
            Request::CpGithubParts { proof } => {
                let Principal::Machine(k) = p else {
                    anyhow::bail!("not allowed")
                };
                self.cp_github_parts(&k.to_string(), &proof).await?
            }
            Request::CpAwsSign { request } => {
                let r: crate::aws_proxy::Relayed = serde_json::from_str(&request.0)?;
                // Only for an account a sandbox of the asking machine holds.
                if let Principal::Machine(k) = p
                    && !self.machine_holds(&k.to_string(), &r.credential)?
                {
                    anyhow::bail!("no sandbox of this machine holds {}", r.credential);
                }
                let a = self.sign_aws(r).await.map_err(anyhow::Error::msg)?;
                Response::AwsSigned {
                    answer: dine_proto::control::Secret(serde_json::to_string(&a)?),
                }
            }
            Request::CpChromeProfileGet {
                profile,
                owner,
                workspace,
                agent,
                started_by,
            } => {
                // Only for a sandbox of the asking machine granted it.
                if let Principal::Machine(k) = p
                    && !self.holds_chrome(&k.to_string(), &workspace, &profile)?
                {
                    anyhow::bail!(
                        "no sandbox {workspace} of this machine was given that Chrome profile"
                    );
                }
                self.cp_chrome_get(&profile, owner, workspace, agent, started_by, p)?
            }
            Request::CpChromeProfilePut {
                profile,
                workspace,
                archive,
                force,
            } => self.cp_chrome_put(&profile, &workspace, archive, force, p)?,
            Request::CredsChanged { names } => {
                let r = self.creds_changed(&names).await?;
                self.refresh_services(&names);
                r
            }
            Request::StateExport => self.state_export(p)?,
            Request::StateBlob { sha256, offset } => self.state_blob(p, &sha256, offset)?,
            Request::StateDrop => self.state_drop()?,
            Request::StateRelease { manifest } => self.state_release(p, &manifest)?,
            Request::StateVerify { manifest } => self.state_verify(p, &manifest)?,
            Request::RunStart {
                run,
                schedule,
                def,
                github,
            } => {
                self.sent_by_control_plane(p)?;
                self.run_start(*run, *schedule, def.map(|d| *d), github)
                    .await?
            }
            Request::RunCheck { run } => {
                self.sent_by_control_plane(p)?;
                self.run_check(*run).await?
            }
            Request::RunCleanup { workspaces } => {
                self.sent_by_control_plane(p)?;
                self.run_cleanup(workspaces).await?
            }
            Request::ConflictList => self.conflict_list()?,
            Request::ConflictDismiss { id } => self.conflict_dismiss(id)?,
            Request::ControlPlaneSet { to } => self.control_plane_set(to.as_deref()).await?,
            Request::ControlPlaneStatus => self.control_plane_status().await?,
            Request::CredAddOauth {
                name,
                env,
                hosts,
                client_id,
                client_secret,
                refresh_token,
                token_url,
            } => {
                self.cred_add_oauth(
                    oauth::OauthAdd {
                        name,
                        env,
                        hosts,
                        client_id,
                        client_secret,
                        refresh_token,
                        token_url,
                    },
                    p,
                )
                .await?
            }
            Request::NotifyGet
            | Request::NotifySet { .. }
            | Request::SmtpSet { .. }
            | Request::SmtpTest
            | Request::Inbox
            | Request::InboxRead { .. }
            | Request::NotifyRelay { .. } => self.handle_notify(req, p).await?,
            Request::Attach { .. }
            | Request::Watch { .. }
            | Request::Tunnel { .. }
            | Request::PreviewHttp
            | Request::VoiceStream { .. }
            | Request::JoinFleet { .. }
            | Request::SyncFleet { .. }
            | Request::ToControlPlane { .. }
            | Request::AsUser { .. } => {
                unreachable!("streaming requests are handled in api::serve")
            }
        })
    }
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The milliseconds in environment variable `var`: tests shorten a wait
/// with it.
pub fn ms_env(var: &str) -> Option<std::time::Duration> {
    std::env::var(var)
        .ok()
        .and_then(|v| v.parse().ok())
        .map(std::time::Duration::from_millis)
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn machine_name() -> String {
    machine_name_from(std::env::var("DINE_NAME").ok(), host_name())
}

/// The kernel's host name: uname's nodename, which Linux and macOS both
/// have (a Mac has no /proc/sys/kernel/hostname).
fn host_name() -> Option<String> {
    rustix::system::uname()
        .nodename()
        .to_str()
        .ok()
        .map(str::to_owned)
}

/// DINE_NAME if set, else the host name without a Mac's ".local", else
/// "machine".
fn machine_name_from(env: Option<String>, host: Option<String>) -> String {
    env.or_else(|| host.map(|h| h.trim().trim_end_matches(".local").to_owned()))
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "machine".into())
}

impl Daemon {
    /// `UpdatePolicy` as `p` asks it: a grant is checked against what `p`
    /// may lend, and on a worker comes with `p`'s proof. `SetModel` grants
    /// a model's credential through here too.
    pub(super) async fn update_policy_as(
        self: &Arc<Self>,
        p: &Principal,
        workspace: &WorkspaceId,
        change: dine_proto::PolicyChange,
    ) -> anyhow::Result<Response> {
        if let dine_proto::PolicyChange::Grant { credential }
        | dine_proto::PolicyChange::GrantAsk { credential } = &change
        {
            let scope = self.scope_of(p);
            if !scope.sees(credential) {
                anyhow::bail!("no credential named {credential}");
            }
            // Refused here, before its proof is kept or the sandbox restarts.
            let w = self.require(workspace)?;
            self.may_lend(w.owner(), credential, &scope.shown(credential))
                .map_err(anyhow::Error::msg)?;
            if matches!(change, dine_proto::PolicyChange::GrantAsk { .. }) {
                self.may_grant_ask_to(w.owner(), credential).await?;
            } else if self
                .known_credentials()
                .await?
                .iter()
                .any(|c| &c.name == credential && c.ask_only())
            {
                // Refused before a proof is kept: its value never travels.
                anyhow::bail!(crate::policy::PolicyError::AskOnly(scope.shown(credential)));
            }
        }
        // On a worker, a new grant comes with its asker's proof.
        if matches!(
            change,
            dine_proto::PolicyChange::Grant { .. } | dine_proto::PolicyChange::GrantAsk { .. }
        ) && !self.is_control_plane()
        {
            let proof =
                grants::current_proof().ok_or_else(|| anyhow::anyhow!(grants::NEEDS_DEVICE))?;
            self.require(workspace)?;
            self.update(workspace, |w| w.proofs.push(proof));
        }
        self.update_policy(workspace, &change, p).await
    }
}

impl Daemon {
    /// Marks this machine's data bound (`state::KeySource::bound_marker`),
    /// once nothing in it is in the older, unbound form.
    fn mark_bound(&self) {
        if self.push.lock().unwrap().has_legacy() {
            return;
        }
        // Builds from before binding refuse bound data from now on: they
        // would rewrite rows without their tags.
        if let Err(e) = crate::state_version::record_bound(&self.data_dir) {
            tracing::warn!("recording that {} is bound: {e}", self.data_dir.display());
        }
        let at = crate::state::KeySource::from_env(&self.data_dir).bound_marker();
        if at.exists() {
            return;
        }
        match crate::fsutil::write_private(&at, b"bound\n") {
            Ok(()) => tracing::info!(
                "marked {} bound: an older copy is refused from now on",
                self.data_dir.display()
            ),
            Err(e) => tracing::warn!("marking the data bound at {}: {e}", at.display()),
        }
    }
}

#[cfg(test)]
mod machine_name_tests {
    use super::machine_name_from;

    #[test]
    fn dine_name_wins_over_the_host_name() {
        assert_eq!(
            machine_name_from(Some("box-1".into()), Some("laptop".into())),
            "box-1"
        );
    }

    #[test]
    fn a_mac_host_name_loses_its_local_suffix() {
        // macOS reports names such as "alices-mbp.local" and has no
        // /proc/sys/kernel/hostname.
        assert_eq!(
            machine_name_from(None, Some("alices-mbp.local\n".into())),
            "alices-mbp"
        );
    }

    #[test]
    fn no_usable_name_is_machine() {
        assert_eq!(machine_name_from(Some("  ".into()), None), "machine");
        assert_eq!(machine_name_from(None, Some(String::new())), "machine");
    }
}
