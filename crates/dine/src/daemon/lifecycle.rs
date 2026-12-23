//! Creating, starting, stopping, removing and rebuilding sandboxes. Each of
//! these holds the workspace's lock, so they never interleave.

use super::{Daemon, now};
use crate::base;
use crate::harness::{self, launch_argv_with, resume_argv_with};
use crate::model::{Agent, Project, Workspace, random_uuid, random_workspace_id};
use crate::policy::{apply, secret_args};
use crate::presets::{self, Place, Preset};
use crate::projects::{project_name, valid_branch, valid_name};
use crate::sandbox::{As, Backend, VmState};
use dine_proto::{
    AgentId, AgentSpec, AgentStatus, PolicyChange, ProjectSource, Response, SandboxState,
    WorkspaceId,
};
use std::sync::Arc;

/// How an older dined described a sandbox it found mid-creation.
pub(super) const CUT_SHORT: &str = "dined stopped while this sandbox was being created";

/// What a resumed agent whose turn was cut off is told, after `why`
/// (what happened, as a sentence start).
pub(super) fn cut_off(why: &str) -> String {
    format!(
        "{why}, which cut off your last turn. Your files and this conversation are intact. Continue where you left off."
    )
}
/// The first sentence (or clause before ", which") of `text`.
fn first_sentence(text: &str) -> &str {
    let end = [text.find(", which"), text.find(". ")]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(text.len());
    &text[..end]
}

/// How long dined waits for a resumed agent to wait for input.
const NUDGE_WAIT: std::time::Duration = std::time::Duration::from_secs(180);
/// How often a sandbox waiting for memory (`wait_for_memory`) tries again.
const MEMORY_RETRY: std::time::Duration = std::time::Duration::from_secs(5);

/// Admission's refusal of a sandbox that fits this machine on its own:
/// what others hold, or memory pressure, keeps it out for now.
#[derive(Debug)]
pub(super) struct NoRoomNow(String);

impl std::fmt::Display for NoRoomNow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NoRoomNow {}

/// Longest prompt dined accepts, so workspace lists stay small.
const MAX_PROMPT: usize = 32 * 1024;

/// How a sandbox came to be running when `boot` sets it up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Fresh {
    /// Started again on its own disk, already set up once.
    No,
    /// Just restored from a snapshot of its own disk.
    Restored,
    /// Just restored from the base: a new sandbox.
    New,
}

/// The disk a new microVM sandbox gets. Disks are sparse, so this costs
/// only what the sandbox writes.
pub const NEW_DISK_MIB: u32 = 20 * 1024;

/// What some new workspaces have besides their projects and agent.
#[derive(Default)]
pub(super) struct Extras {
    /// CPUs and memory other than `dine new` gives.
    pub size: Option<dine_proto::schedule::Size>,
    /// The sandbox whose agent started this one, and what it holds.
    pub child: Option<ChildOf>,
    /// Its agents read untrusted input (a workflow that says so).
    pub untrusted: bool,
    /// Uploaded files written in before the agent starts.
    pub files: Vec<dine_proto::files::Attachment>,
    /// Which hosts it can reach; `None`: the starter's default.
    pub network: Option<dine_proto::Network>,
    /// The model the agent starts on (a custom agent's).
    pub model: Option<String>,
    /// Added to the agent's system prompt (a custom agent's).
    pub instructions: Option<String>,
    /// How hard the agent thinks (`harness::EFFORTS`).
    pub effort: Option<String>,
    /// Its agents may not start others (a custom agent that may not).
    pub no_delegate: bool,
    /// Levels of agents its agents may start with `dine`: 0, none.
    pub delegate: u8,
    /// The Chrome profiles its Chromes start with, one Chrome each.
    pub chrome: Vec<crate::model::ChromeUse>,
    /// A Chrome profile sign-in.
    pub signin: Option<crate::model::SignIn>,
    /// A bare sandbox: none of the owner's profile, strict defaults.
    pub bare: Option<dine_proto::bare::Bare>,
    /// The chosen credentials are lent by the owner of the workflow or
    /// schedule that starts it: the starter need not hold them.
    pub lent: Option<Lent>,
    /// On a worker: why the sandbox may hold what it is granted.
    pub proof: Option<dine_proto::control::GrantProof>,
    /// Work from another computer to start on.
    pub resume: Option<dine_proto::Resume>,
    /// With chosen credentials: the agent's model sign-in too
    /// (`StartTune::sign_in`).
    pub sign_in: bool,
    /// Here, or on a Fly.io Sprite.
    pub place: dine_proto::Place,
    /// Its owner's orchestrator (`Request::ChatStart`).
    pub orchestrator: bool,
    /// The GitHub connections it gets in place of others
    /// (`github_for_new`).
    pub github: crate::github_limit::Swap,
}

/// A sandbox an agent starts: its parent, and what the parent holds, which
/// bounds what it gets (`delegate::child_policy`).
#[derive(Debug, Clone)]
pub struct ChildOf {
    pub parent: dine_proto::delegate::Parent,
    pub limits: dine_proto::delegate::Limits,
}

/// Who lends a new sandbox its chosen credentials: the owner of the saved
/// schedule or workflow that starts it (none: saved with no person).
#[derive(Debug, Clone)]
pub struct Lent {
    pub owner: Option<String>,
}

/// A new Sprite's memory unless the asker chose one, and the most it may
/// ask: a Sprite bills for what it uses while awake (docs/design/sprites.md).
const SPRITE_MEMORY_MIB: u32 = 4096;
const SPRITE_MEMORY_MAX_MIB: u32 = 8192;

impl Daemon {
    /// Where `policy`'s granted credentials go, for its boot flags (see
    /// `policy::Reach`).
    pub(super) fn credential_hosts(&self, w: &Workspace) -> anyhow::Result<Vec<String>> {
        let mut hosts = crate::policy::credential_hosts(&w.policy, &self.held_credentials(w)?);
        // A Pi agent on one of the machine's own models reaches its server.
        let pi_models = self.machine_settings().pi_models;
        for m in w.agents.iter().filter_map(|a| a.model.as_deref()) {
            // It becomes an msb rule, so only a plain name or address.
            if let Some(h) = crate::machine::pi_model_host(pi_models.as_deref(), m)
                && (crate::policy::valid_domain(&h) || h.parse::<std::net::IpAddr>().is_ok())
                && !hosts.contains(&h)
            {
                hosts.push(h);
            }
        }
        Ok(hosts)
    }

    pub(super) fn new_workspace(
        self: &Arc<Self>,
        sources: Vec<ProjectSource>,
        spec: AgentSpec,
        credentials: Option<Vec<String>>,
        who: &crate::authz::Principal,
        known: &[crate::vault::Credential],
        extras: Extras,
    ) -> anyhow::Result<(AgentId, Vec<String>)> {
        self.accepting()?;
        let Extras {
            size,
            child,
            untrusted,
            files,
            network,
            model,
            instructions,
            effort,
            no_delegate,
            delegate,
            chrome,
            signin,
            bare,
            lent,
            proof,
            resume,
            sign_in,
            place,
            orchestrator,
            github,
        } = extras;
        let parent = child.as_ref().map(|c| c.parent.clone());
        let reads_untrusted = untrusted || child.as_ref().is_some_and(|c| c.limits.untrusted);
        // The backend it will run on: a Sprite only when Sprites are on
        // here, and never for an agent's own child (each Sprite made uses
        // up the Fly token's allowance for good).
        if !place.is_here() {
            anyhow::ensure!(
                parent.is_none(),
                "an agent cannot start another agent on a Sprite; only you can, with dine new --on fly"
            );
        }
        let backend = match place {
            dine_proto::Place::Here => self.msb.clone(),
            dine_proto::Place::Sprite => self.sprite_backend()?,
        };
        // A bare sandbox starts strict: what is not chosen is not given.
        if bare.is_some() && (delegate > 0 || parent.is_some()) {
            anyhow::bail!(dine_proto::bare::NO_DELEGATE);
        }
        let credentials = match bare {
            Some(_) => Some(credentials.unwrap_or_default()),
            None => credentials,
        };
        let network = match bare {
            Some(_) => Some(network.unwrap_or_else(dine_proto::Network::none)),
            None => network,
        };
        let no_delegate = no_delegate || bare.is_some();
        crate::delegate::check_level(parent.as_ref().map_or(0, |p| p.depth), delegate)
            .map_err(anyhow::Error::msg)?;
        let started_by = who.email();
        let scope = self.scope_of(who);
        if let Some(r) = &resume {
            anyhow::ensure!(
                matches!(sources.as_slice(), [ProjectSource::Empty { .. }]),
                "work from another computer goes into one new, empty project"
            );
            self.check_files(std::slice::from_ref(&r.pack))?;
            anyhow::ensure!(
                r.session
                    .as_deref()
                    .is_none_or(crate::work_pack::session_id),
                "a Claude Code session id is a UUID"
            );
            anyhow::ensure!(
                r.session.is_none() || spec.harness == dine_proto::Harness::Claude,
                "only Claude Code resumes a conversation"
            );
        }
        // The uploads folder of a new sandbox is empty, so the paths are known now.
        self.check_files(&files)?;
        let names: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
        let paths = dine_proto::files::upload_paths(&names, super::now_ms());
        let mut spec = spec;
        spec.prompt = dine_proto::files::with_files(spec.prompt.as_deref(), &paths);
        if spec.prompt.as_ref().is_some_and(|p| p.len() > MAX_PROMPT) {
            anyhow::bail!("the prompt is longer than {MAX_PROMPT} bytes");
        }
        // An unknown or unready preset fails now, not in the background.
        let tune = harness::Tune {
            model: model.as_deref(),
            instructions: instructions.as_deref(),
            effort: effort.as_deref(),
        };
        harness::check(&spec.harness, spec.prompt.as_deref(), &tune)?;
        let sources = if sources.is_empty() {
            vec![ProjectSource::Empty {
                name: "work".into(),
            }]
        } else {
            sources
        };
        let mut projects: Vec<Project> = Vec::new();
        for source in sources {
            projects.push(new_project(&projects, source)?);
        }
        let mut policy = dine_proto::Policy::default();
        if backend.kind() == crate::sandbox::Kind::Msb {
            policy.disk_mib = Some(NEW_DISK_MIB);
        }
        // A signed-in person's agents get that person's credentials, never
        // anyone else's.
        let mut notes = Vec::new();
        // A worker's own socket proves nothing to the control plane: what
        // it starts there holds no credential, and asks for none by name.
        let unproved = !self.is_control_plane() && proof.is_none();
        if unproved && (credentials.as_ref().is_some_and(|c| !c.is_empty()) || !chrome.is_empty()) {
            anyhow::bail!(super::grants::NEEDS_DEVICE);
        }
        let mine: Vec<_> = known
            .iter()
            .filter(|c| scope.sees(&c.name))
            .cloned()
            .collect();
        let sign_ins = spec
            .harness
            .preset_id()
            .and_then(crate::presets::find)
            .map(crate::presets::sign_ins)
            .unwrap_or_default();
        let mut credentials = match credentials {
            Some(chosen) => {
                let mut chosen = github.apply(chosen);
                if let Some(c) = chosen.iter().find(|c| lent.is_none() && !scope.sees(c)) {
                    anyhow::bail!("no credential named {c}");
                }
                // As the defaults give it: a gVisor sandbox holds none.
                if sign_in && backend.kind() == crate::sandbox::Kind::Msb {
                    for c in crate::policy::sign_in_credentials(&mine, &sign_ins) {
                        if !chosen.contains(&c) {
                            chosen.push(c);
                        }
                    }
                }
                chosen
            }
            None => {
                let on: Vec<_> = mine
                    .iter()
                    .filter(|c| !github.drop.contains(&c.name))
                    .cloned()
                    .collect();
                let d = backend.default_credentials(&on, &sign_ins);
                notes = d.notes;
                github.apply(d.granted)
            }
        };
        notes.extend(github.notes);
        if let Some(c) = &child {
            credentials = crate::github_limit::hand_down(&mine, &c.limits.credentials, credentials);
        }
        // An agent's child holds no more than the agent.
        let limits = child
            .as_ref()
            .map(|c| crate::delegate::child_policy(&c.limits, std::mem::take(&mut credentials)));
        if let Some(l) = &limits {
            credentials = l.credentials.clone();
        }
        let network = match &limits {
            Some(l) => Some(l.network.clone()),
            None => network,
        };
        // A model of a provider the catalogue knows: a harness that runs
        // it, and the provider's credential, chosen or the only one held.
        if let Some(m) = model.as_deref() {
            let cat = crate::models::catalogue(self.machine_settings().pi_models.as_deref(), &[]);
            if let Some(p) = crate::models::find(&cat, m) {
                if let Some(h) = spec.harness.preset_id() {
                    crate::models::check_harness(p, h, m)?;
                }
                if let Some(c) = crate::models::credential_for(p, m, &credentials, &mine)? {
                    // An agent's own child gets the defaults only; anything
                    // more takes the owner's yes (docs/design/orchestrator.md).
                    anyhow::ensure!(
                        parent.is_none(),
                        "{m} needs credential {c}, which an agent started from a sandbox does not get on its own: ask the owner to start it (dine ask)"
                    );
                    notes.push(format!("{m} uses credential {c}."));
                    credentials.push(c);
                }
            }
        }
        if unproved && !credentials.is_empty() {
            notes.push(format!(
                "Started without your default credentials ({}): {}.",
                credentials.join(", "),
                super::grants::NEEDS_DEVICE
            ));
            credentials.clear();
        }
        // A credential on a home network works only from a machine on it.
        let granted: Vec<_> = known
            .iter()
            .filter(|c| credentials.contains(&c.name))
            .cloned()
            .collect();
        let here = self.machine_settings().lan_hosts;
        if let Some(why) = crate::policy::unreachable(&granted, &here, &self.fleet_lan()) {
            anyhow::bail!(why);
        }
        // A database lives on a machine network: only a machine on it reaches it.
        let on: Vec<String> = self
            .machine_settings()
            .networks
            .into_iter()
            .map(|n| n.name)
            .collect();
        if let Some(why) = crate::policy::off_network(&granted, &on, &self.fleet_networks()) {
            anyhow::bail!(why);
        }
        let mut granted = std::collections::BTreeMap::new();
        for c in credentials {
            granted.insert(c.clone(), self.grant_record(who, lent.as_ref(), &c));
            policy = apply(&policy, &PolicyChange::Grant { credential: c })?;
        }
        let chosen = network.is_some();
        let network = network.unwrap_or_else(|| self.profile().network_for(started_by.as_deref()));
        let mut network = network;
        // agy posts usage logs here whatever its data-use choice, and works without it.
        if spec.harness.preset_id() == Some("antigravity")
            && !network.allowlist
            && !network
                .deny
                .iter()
                .any(|h| h == crate::antigravity::TELEMETRY_HOST)
        {
            network.deny.push(crate::antigravity::TELEMETRY_HOST.into());
        }
        for c in &chrome {
            let blocked = dine_proto::browser::blocked_sites(&c.sites, &network);
            if !blocked.is_empty() {
                notes.push(format!(
                    "The Chrome profile {} is signed in to {}, which this sandbox's network does not let it reach. Allow them to use those sign-ins.",
                    c.name,
                    blocked.join(", ")
                ));
            }
        }
        policy = apply(&policy, &PolicyChange::NetSet { network })?;
        // Fail now, not in the background, if a credential is missing or two
        // clash, or if this machine's backend cannot enforce the policy.
        crate::policy::require_held(&policy.credentials, known)?;
        secret_args(&policy, known)?;
        backend.check_credentials(&policy, known)?;
        if let Err(e) = backend.check(&policy) {
            if chosen || policy.network == Default::default() {
                return Err(e.into());
            }
            anyhow::bail!(
                "{e}. The network came from your default for new agents; change it in Settings > Agent defaults or with `dine net default`, or choose Open for this agent"
            );
        }
        // The machine's size for new sandboxes, else its share for builds;
        // `DINE_SANDBOX_MEMORY` overrides the memory.
        let room = crate::resize::machine(&self.msb.disk_dir());
        let most = crate::admission::Budget::of_host(&self.msb.disk_dir()).most_for_one();
        let set = self.machine_settings();
        let (cpus, memory_mib) = crate::resize::default_size(
            most,
            room.cpus,
            room.memory_mib,
            (set.sandbox_cpus, set.sandbox_memory_mib),
        );
        policy = apply(
            &policy,
            &PolicyChange::Resources {
                cpus: Some(cpus),
                memory_mib: Some(memory_mib),
            },
        )?;
        if let Ok(m) = std::env::var("DINE_SANDBOX_MEMORY") {
            let mib = m
                .strip_suffix('M')
                .and_then(|n| n.parse().ok())
                .ok_or_else(|| anyhow::anyhow!("DINE_SANDBOX_MEMORY takes a size like 512M"))?;
            policy = apply(
                &policy,
                &PolicyChange::Resources {
                    cpus: None,
                    memory_mib: Some(mib),
                },
            )?;
        }
        if let Some(size) = size {
            policy = apply(
                &policy,
                &PolicyChange::Resources {
                    cpus: size.cpus,
                    memory_mib: size.memory_mib,
                },
            )?;
        }
        if !place.is_here() {
            // This machine's room says nothing of a Sprite's.
            let memory_mib = size.and_then(|s| s.memory_mib).unwrap_or(SPRITE_MEMORY_MIB);
            anyhow::ensure!(
                memory_mib <= SPRITE_MEMORY_MAX_MIB,
                "a Sprite has at most {} GiB of memory in dine",
                SPRITE_MEMORY_MAX_MIB / 1024
            );
            policy = apply(
                &policy,
                &PolicyChange::Resources {
                    cpus: Some(crate::sprites::backend::CPUS),
                    memory_mib: Some(memory_mib),
                },
            )?;
        }
        if let Some(l) = &limits {
            policy.cpus = crate::delegate::at_most(policy.cpus, l.cpus);
            policy.memory_mib = crate::delegate::at_most(policy.memory_mib, l.memory_mib);
        }
        let id = random_workspace_id();
        // A resumed conversation gets the prompt as a message, once it is up.
        let resumed = resume.as_ref().and_then(|r| r.session.clone());
        let mut inbox = Vec::new();
        let prompt = match (&resumed, spec.prompt) {
            (Some(_), Some(text)) => {
                crate::messages::push(
                    &mut inbox,
                    &text,
                    started_by.as_deref().unwrap_or("owner"),
                    super::now_ms(),
                    None,
                    false,
                )
                .map_err(anyhow::Error::msg)?;
                None
            }
            (_, prompt) => prompt,
        };
        let agent = Agent {
            index: 0,
            harness: spec.harness,
            prompt,
            name: None,
            session_id: resumed.unwrap_or_else(random_uuid),
            cwd: agent_cwd(&projects),
            status: AgentStatus::Starting,
            since: Some(super::now_ms()),
            stopped: false,
            started_by,
            launched: false,
            crashes: vec![],
            note: None,
            stalled_since: None,
            stalled_why: None,
            unseen_since: None,
            model,
            instructions,
            effort,
            inbox,
            ended_by_pause: Vec::new(),
            prompt_hook_seen: false,
            proof_config: 0,
            turns: Default::default(),
        };
        let unprepared = projects_names(&projects);
        let w = Workspace {
            id: id.clone(),
            group: None,
            name: match &signin {
                Some(s) => format!("Sign-in: {}", s.name),
                None => projects[0].name.clone(),
            },
            state: SandboxState::Creating,
            detail: Some("creating the sandbox".into()),
            projects,
            agents: vec![agent],
            policy,
            place,
            pending_policy: false,
            recovery: None,
            browser: !chrome.is_empty() || signin.is_some(),
            chrome,
            signin,
            parent,
            owner: None,
            net_addr: None,
            next_agent: 1,
            fresh_vm: true,
            unprepared,
            unplaced: files.into_iter().zip(paths).collect(),
            unresumed: resume,
            crashes: vec![],
            no_delegate,
            new_rules_since: None,
            new_rules_wait: None,
            delegate,
            orchestrator,
            bare,
            reads_untrusted,
            oom: None,
            oom_seen: None,
            leftover: None,
            paused: None,
            proofs: proof.into_iter().collect(),
            grant_notices: Vec::new(),
            granted,
            born: Some(born()),
        };
        let agent_id = w.agent_id(&w.agents[0]);
        {
            // Checked and counted under one lock, so two new sandboxes never
            // both take the last room.
            let disk = self.machine_disk();
            // Its slot before the lock on every workspace, as `update` takes them.
            let slot = self.saves.fresh_slot(&id);
            let mut written = slot.lock().unwrap();
            let mut all = self.workspaces.lock().unwrap();
            // A Sprite takes neither from this machine.
            if w.place.is_here() {
                self.admit(&all, &id, w.policy.memory_mib)?;
                self.admit_disk(disk.as_ref(), &all)?;
            }
            self.save_as(&mut written, &w, self.saves.number())?;
            all.insert(id.clone(), w);
        }
        self.changed();
        self.spawn_create(id);
        Ok((agent_id, notes))
    }

    /// Runs the creation steps a workspace has not finished yet, unless a
    /// creation of it already runs: a missed schedule's run makes its
    /// sandbox as dined starts, while the start-up pass finds it Creating.
    fn spawn_create(self: &Arc<Self>, id: WorkspaceId) {
        // Checked and recorded under one lock, so two callers never both start one.
        let mut creating = self.creating.lock().unwrap();
        if creating.get(&id).is_some_and(|t| !t.is_finished()) {
            return;
        }
        let task = tokio::spawn(self.clone().create(id.clone()));
        creating.insert(id, task.abort_handle());
    }

    async fn create(self: Arc<Self>, id: WorkspaceId) {
        let lock = self.lock_for(&id);
        let _held = lock.lock().await;
        // Asked for while it was Creating, it may be made (or have failed)
        // by the time the lock is free: a second creation would boot it
        // again under its running agents.
        if self
            .get(&id)
            .is_some_and(|w| w.state == SandboxState::Creating)
        {
            match self.try_create(&id).await {
                Ok(()) => {}
                // Still Creating: the next dined picks it up where it stopped.
                Err(e) if self.draining() => {
                    tracing::info!("creating {id} paused for the restart: {e:#}")
                }
                Err(e) => self.fail(&id, &e).await,
            }
        }
        self.creating.lock().unwrap().remove(&id);
    }

    /// Every step is saved once done, so after a restart this runs again
    /// and does only what is left: a VM that never finished its first boot
    /// is made again from the base, an unfinished clone is cloned again,
    /// and an agent that never launched launches with its prompt.
    async fn try_create(self: &Arc<Self>, id: &WorkspaceId) -> anyhow::Result<()> {
        let progress = |s: &str| self.set_state(id, SandboxState::Creating, Some(s.to_owned()));
        let w = self.require(id)?;
        base::ensure(&self.backend_of(&w)?, progress).await?;
        self.accepting()?;
        let w = self.require(id)?;
        self.fresh_tokens(&w).await;
        // From the control plane, into memory, before any msb call.
        self.hold_credentials(&w).await?;
        let w = self.require(id)?;
        let msb = self.msb_for(&w)?;
        let name = id.sandbox_name();
        progress("booting the sandbox");
        let vm = msb.state(&name).await?;
        if w.fresh_vm || vm == VmState::Missing {
            if vm != VmState::Missing {
                msb.remove(&name).await?;
            }
            // A new disk holds none of the projects and no agent session.
            let w = self
                .update(id, |w| {
                    w.fresh_vm = true;
                    w.unprepared = projects_names(&w.projects);
                    for a in &mut w.agents {
                        a.launched = false;
                    }
                })
                .ok_or_else(|| anyhow::anyhow!("no workspace {id}"))?;
            self.create_vm(&msb, &w).await?;
            // Its address at the egress proxy is in the record now: every
            // msb call from here on carries what msb needs for it.
            let w = self.require(id)?;
            let msb = self.msb_for(&w)?;
            if let Err(e) = self.boot(&msb, &w, Fresh::New).await {
                // A sandbox is always made: when DNS through the egress
                // proxy does not work here, the audit is turned off on this
                // machine and the sandbox made again without it.
                if w.net_addr.is_none() || !self.net_audit_broken() {
                    return Err(e);
                }
                tracing::error!("{id}: made again without the network audit: {e:#}");
                msb.remove(&name).await?;
                let w = self.require(id)?;
                self.create_vm(&msb, &w).await?;
                let w = self.require(id)?;
                let msb = self.msb_for(&w)?;
                self.boot(&msb, &w, Fresh::New).await?;
            }
            self.update(id, |w| w.fresh_vm = false);
        } else {
            if vm == VmState::Running {
                // An older dined may have booted it in its own unit.
                if let Err(e) = msb.adopt(&name, w.policy.memory_mib).await {
                    tracing::error!(
                        "{id}: its VM stays in dined's unit until it next boots: {e:#}"
                    );
                }
            } else {
                self.start_vm(&msb, &w).await?;
            }
            self.boot(&msb, &w, Fresh::No).await?;
        }
        // The files go in after the projects and before the agent, which
        // is told where they are.
        self.prepare_projects(&msb, id).await?;
        self.place_unplaced(&msb, id, progress).await?;
        self.apply_resume(&msb, id).await?;
        let why = cut_off("dine restarted while it was setting up your sandbox");
        self.resume_agents(&msb, id, Some(&why)).await?;
        self.set_state(id, SandboxState::Running, None);
        self.start_monitors(id);
        Ok(())
    }

    /// What the sandbox was given and how to use it, as skills: every
    /// credential in one, with its Chrome profiles, and each token
    /// connection in its own. A grant change reboots the sandbox, so they
    /// are always current, and a connection no longer granted takes its
    /// skill with it.
    async fn write_skills(
        &self,
        msb: &Backend,
        w: &Workspace,
        vault: &[crate::vault::Credential],
    ) -> anyhow::Result<()> {
        let name = w.id.sandbox_name();
        let described =
            crate::connect::described_endpoints(&self.oauth_http, &w.policy.credentials, vault)
                .await;
        let mut skills = crate::connect::agent_skills(&w.policy.credentials, vault, &described);
        super::chrome::add_browser_section(&mut skills, &w.chrome);
        // Every service's skill, with those of connections whose service
        // the machine no longer defines, so a sandbox keeps none it lost.
        let mut ids: Vec<String> = dine_proto::connectors::token_providers()
            .into_iter()
            .map(|p| p.id.clone())
            .collect();
        for k in vault.iter().filter_map(|c| c.connection.as_ref()) {
            let slug = !k.provider.is_empty()
                && k.provider
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
            if k.token_scope.is_some() && slug && !ids.contains(&k.provider) {
                ids.push(k.provider.clone());
            }
        }
        let names = ids
            .into_iter()
            .map(|id| format!("dine-{id}"))
            // dine-ssh: where SSH keys were described before dine-connectors.
            .chain(["dine-connectors".to_string(), "dine-ssh".to_string()]);
        for skill in names {
            let body = skills
                .iter()
                .find(|(n, _)| *n == skill)
                .map_or("", |(_, b)| b);
            msb.exec_input(
                &name,
                As::Agent,
                &["sh", "-c", SKILL_WRITE, "sh", "/home/dine", &skill],
                body.as_bytes(),
            )
            .await?;
        }
        Ok(())
    }

    /// What every boot of a sandbox needs after the VM is up: secrets,
    /// a current dine-guest, `/run/dine`, the agent profile and credential helpers.
    pub(super) async fn boot(
        &self,
        msb: &Backend,
        w: &Workspace,
        fresh: Fresh,
    ) -> anyhow::Result<()> {
        let name = w.id.sandbox_name();
        let vault = self.hold_credentials(w).await?;
        // A Google Antigravity connection's account shares no data with
        // Google: said again at every start, in case it was turned on
        // elsewhere (agy's own question is never shown in a sandbox).
        for c in vault.iter().filter(|c| {
            w.policy.credentials.contains(&c.name)
                && c.connection
                    .as_ref()
                    .is_some_and(|x| x.provider == "antigravity")
        }) {
            let (http, token, name) = (self.oauth_http.clone(), c.value.clone(), c.name.clone());
            tokio::spawn(async move {
                if let Err(e) = crate::antigravity::refuse_data_use(
                    &http,
                    &crate::antigravity::cloud_code(),
                    &token,
                )
                .await
                {
                    tracing::warn!("telling Google that {name} shares no Antigravity data: {e:#}");
                }
            });
        }
        // A new sandbox starts on the base's disk; a restored one keeps its own size.
        let grow = match fresh {
            Fresh::New => w.policy.disk_mib.filter(|d| *d > base::DISK_MIB),
            Fresh::Restored | Fresh::No => None,
        };
        if fresh != Fresh::No {
            // Every rule, and the removal of any the disk came with that
            // dine no longer gives.
            let secrets = match self.rules_to_save(msb, w).await? {
                Some(args) => args,
                None => secret_args(&w.policy, &vault)?.0,
            };
            msb.after_restore(
                &name,
                w.policy.memory_mib,
                &secrets,
                self.boot_max(msb, &w.policy),
                grow,
            )
            .await?;
            self.rules_current(&w.id);
        }
        // Renamed into place: a VM booted again while running (a creation a
        // restart cut short) runs the old copy.
        self.install_guest(msb, &name).await?;
        // `dine` in the sandbox is dine-guest under another name (see uplink).
        msb.exec(&name, As::Root, &["sh", "-c", "ln -sf dine-guest /usr/local/bin/dine && mkdir -p /run/dine && chown dine:dine /run/dine"]).await?;
        self.guest_dns(msb, w).await?;
        self.gvisor_net_audit(msb, w).await?;
        self.trust_net_ca(msb, w).await?;
        self.apply_profile(msb, &name).await?;
        // How to delegate with `dine`, as a skill, only where it is allowed.
        self.write_guide(msb, w).await?;
        self.write_skills(msb, w, &vault).await?;
        // `ssh` is dine-guest while the sandbox has SSH keys, so dined makes
        // each login (`daemon::ssh`); the sandbox never holds a key.
        let shim = match self.ssh_keys_of(&w.id).is_empty() {
            true => "[ ! -L /usr/local/bin/ssh ] || rm -f /usr/local/bin/ssh",
            false => "ln -sf dine-guest /usr/local/bin/ssh",
        };
        msb.exec(&name, As::Root, &["sh", "-c", shim]).await?;
        // Each agent's config: hooks, MCP for the sandbox's Chrome, first-run
        // screens done. Claude Code also finds every project trusted.
        let machine = self.machine_settings();
        let facts = sandbox_facts(w, &vault);
        for p in presets_in(w) {
            write_files(msb, &name, p, &machine, w.bare.is_some(), &facts).await?;
        }
        trust_projects(msb, &name, w.projects.iter().map(|p| p.name.as_str())).await?;
        // The clusters it holds, through dined's proxy (`services`).
        self.write_kubeconfig(msb, w, &vault).await?;
        self.write_aws_config(msb, w, &vault).await?;
        self.write_gcloud_configs(msb, w, &vault).await?;
        // The databases it holds, through dined's proxy: their URLs.
        self.write_db_env(msb, w, &vault).await?;
        // The credentials plug-ins serve it: their URLs, with placeholders.
        self.write_plugin_env(msb, w, &vault).await?;
        // The APIs dine's guard stands in for, through it.
        self.write_guard_files(msb, w, &vault).await?;
        for c in vault
            .iter()
            .filter(|c| w.policy.credentials.contains(&c.name))
        {
            if c.hosts.iter().any(|h| h == "github.com") {
                // Git asks this helper, which answers with the placeholder; the
                // proxy on the host swaps in the real token for github.com only.
                let helper = format!(
                    "!f() {{ echo username=x-access-token; echo \"password=${}\"; }}; f",
                    c.env
                );
                // --replace-all: helpers set in the sandbox since (`gh auth
                // setup-git` adds two) give way to this one, on every start.
                // Git refusing costs the sandbox this helper, not its start.
                if let Err(e) = msb
                    .exec(
                        &name,
                        As::Agent,
                        &[
                            "git",
                            "config",
                            "--global",
                            "--replace-all",
                            "credential.https://github.com.helper",
                            &helper,
                        ],
                    )
                    .await
                {
                    tracing::warn!("{name}: setting git's credential helper for github.com: {e:#}");
                }
            }
            // A CLI that reads its key only from its own login gets the placeholder there.
            let login = presets::CREDENTIALS
                .iter()
                .find(|k| k.env == c.env)
                .and_then(|k| k.login);
            if let Some(login) = login {
                msb.exec(&name, As::Agent, &["sh", "-c", login]).await?;
            }
        }
        Ok(())
    }

    /// Writes every agent config file dine owns into running sandbox `w`
    /// (settings, onboarding, trust, hooks, MCP), as each start does.
    pub(super) async fn write_agent_configs(&self, w: &Workspace) -> anyhow::Result<()> {
        let msb = self.msb_for(w)?;
        let facts = sandbox_facts(w, &self.held_credentials(w)?);
        let machine = self.machine_settings();
        for p in presets_in(w) {
            write_files(
                &msb,
                &w.id.sandbox_name(),
                p,
                &machine,
                w.bare.is_some(),
                &facts,
            )
            .await?;
        }
        Ok(())
    }

    pub(super) async fn start_agent(
        &self,
        msb: &Backend,
        w: &Workspace,
        a: &Agent,
        resume: bool,
    ) -> anyhow::Result<()> {
        let id = w.agent_id(a).to_string();
        let command = if resume {
            resume_argv_with(&a.harness, &a.session_id, a.prompt.as_deref(), &a.tune())?
        } else {
            launch_argv_with(&a.harness, a.prompt.as_deref(), &a.session_id, &a.tune())?
        };
        if let Some(p) = harness::preset(&a.harness)? {
            self.install(msb, w, p).await?;
            let facts = sandbox_facts(w, &self.held_credentials(w)?);
            write_files(
                msb,
                &w.id.sandbox_name(),
                p,
                &self.machine_settings(),
                w.bare.is_some(),
                &facts,
            )
            .await?;
            if p.id == "pi" {
                merge_pi_models(msb, w).await?;
            }
        }
        // An agent whose hooks say when it works: its session is hooks-only
        // from the start, so the program drawing itself, or echoing what
        // dined types, is no turn. Before, a frame said so once dined's
        // watcher had attached, and what came first read as one. A
        // dine-guest from before it ignores the variable.
        let hooks = harness::preset(&a.harness)?
            .is_some_and(|p| p.status == dine_proto::StatusMethod::Hooks);
        let mut argv: Vec<String> = Vec::new();
        if hooks {
            argv.extend([
                "env".to_owned(),
                format!("{}=1", dine_proto::term::HOOKS_ONLY_ENV),
            ]);
        }
        argv.extend(
            ["dine-guest", "session", "run", &id, "--"]
                .iter()
                .map(|s| s.to_string()),
        );
        argv.extend(command);
        self.forget_pid(&w.agent_id(a));
        msb.exec_detached(&w.id.sandbox_name(), As::Agent, &a.cwd, &argv)
            .await?;
        // Started with this build's files, so its proof hooks are loaded.
        self.update(&w.id, |w| {
            if let Some(b) = w.agents.iter_mut().find(|b| b.index == a.index) {
                b.proof_config = crate::presets::PROOF_CONFIG;
            }
        });
        Ok(())
    }

    /// Brings a workspace back after dined starts.
    pub(super) async fn reconcile(self: Arc<Self>, id: WorkspaceId) {
        let Some(w) = self.get(&id) else { return };
        let after = self.clone();
        match w.state {
            SandboxState::Creating => self.spawn_create(id.clone()),
            SandboxState::Running | SandboxState::Restarting => {
                let state = async { self.backend_of(&w)?.state(&id.sandbox_name()).await };
                match state.await {
                    Ok(VmState::Running) => self.adopt_running(&w).await,
                    Ok(_) => self.resume(id.clone(), Resume::Reconcile).await,
                    Err(e) => tracing::error!("checking {id}: {e:#}"),
                }
            }
            SandboxState::Stopped | SandboxState::Failed => self.repair_rules(id.clone()).await,
        }
        after.tell_doubtful_grants(&id);
    }

    /// Refuses a sandbox `id` of `memory_mib` that the host cannot back
    /// next to the other live sandboxes in `all`.
    pub(super) fn admit(
        &self,
        all: &std::collections::BTreeMap<WorkspaceId, Workspace>,
        id: &WorkspaceId,
        memory_mib: u32,
    ) -> anyhow::Result<()> {
        // A Sprite's memory is Fly.io's, not this machine's.
        if all.get(id).is_some_and(|w| !w.place.is_here()) {
            return Ok(());
        }
        if let Some(why) =
            crate::resize::over_guest_max(crate::sandbox::Host::here(), &self.name(), memory_mib)
        {
            anyhow::bail!("{why} Choose less memory.");
        }
        let budget = crate::admission::Budget::of_host(&self.msb.disk_dir());
        let holders = self.holders(all, id);
        if self.pressure() == dine_proto::MemoryPressure::High {
            let used: u32 = holders.iter().filter_map(|h| h.used_mib).sum();
            return Err(NoRoomNow(format!(
                "{} is under memory pressure (its sandboxes use {} of the {} it gives them, or tasks wait for memory): no sandbox boots until it eases, which dine works on by pausing idle sandboxes. Try again in a minute, or stop a sandbox.",
                self.name(),
                crate::resize::size(used),
                crate::resize::size(budget.available_mib())
            ))
            .into());
        }
        budget
            .admit(&self.name(), &holders, memory_mib)
            .map_err(|why| match budget.admit(&self.name(), &[], memory_mib) {
                Ok(()) => NoRoomNow(why).into(),
                Err(_) => anyhow::Error::msg(why),
            })
    }

    /// Whether sandbox `w` holds this machine's memory now: it runs here
    /// (not on a Sprite), it is live, and its VM runs or admission took its
    /// boot.
    pub(super) fn holds(&self, w: &Workspace) -> bool {
        w.place.is_here()
            && crate::admission::holds_memory(w.state)
            && !self.unadmitted.lock().unwrap().contains(&w.id)
    }

    /// Before dined starts any sandbox again: each one it had live whose VM
    /// is down holds nothing until admission takes its boot, so the first
    /// to boot are never refused over memory the rest only would hold.
    pub(super) async fn note_down_vms(&self) {
        let live: Vec<Workspace> = self
            .workspaces
            .lock()
            .unwrap()
            .values()
            .filter(|w| matches!(w.state, SandboxState::Running | SandboxState::Restarting))
            .cloned()
            .collect();
        for w in live {
            let Ok(msb) = self.msb_for(&w) else { continue };
            // A VM whose state is not known counts as it did.
            if matches!(msb.state(&w.id.sandbox_name()).await, Ok(s) if s != VmState::Running) {
                self.unadmitted.lock().unwrap().insert(w.id.clone());
            }
        }
    }

    /// Sandbox `id`, which must come back, waits for memory instead of
    /// failing: shown restarting, holding nothing, and tried again until
    /// admission takes it.
    fn wait_for_memory(self: &Arc<Self>, id: &WorkspaceId, why: Resume, detail: String) {
        self.unadmitted.lock().unwrap().insert(id.clone());
        self.set_state(id, SandboxState::Restarting, Some(detail));
        self.resume_later(id.clone(), why, MEMORY_RETRY);
    }

    /// Marks sandbox `id` Restarting, saying `detail`, if the host can back
    /// it. The check and the mark happen under one lock, so two sandboxes
    /// starting at once never both take the last room.
    fn admit_boot(&self, id: &WorkspaceId, detail: &str) -> anyhow::Result<()> {
        self.update_checked(id, |all, w| {
            self.admit(all, id, w.policy.memory_mib)?;
            self.unadmitted.lock().unwrap().remove(id);
            w.state = SandboxState::Restarting;
            w.detail = Some(detail.to_owned());
            Ok(())
        })
    }

    /// Takes over a sandbox whose VM kept running while dined was gone. Its
    /// agents never noticed dined leave, so nothing in it is booted,
    /// restarted or resumed: dined moves the VM into a unit of its own if
    /// an older dined left it in its own, and watches it again. The one
    /// exception is a rebuild cut short after the VM was restored from its
    /// snapshot (`recovery`): no agent runs in that VM yet, and the rebuild
    /// is finished so the snapshot is never used again over newer work.
    async fn adopt_running(self: Arc<Self>, w: &Workspace) {
        let id = &w.id;
        self.unadmitted.lock().unwrap().remove(id);
        match self
            .msb
            .adopt(&id.sandbox_name(), w.policy.memory_mib)
            .await
        {
            Ok(true) => tracing::info!("{id}: moved its running VM into a unit of its own"),
            Ok(false) => {}
            Err(e) => {
                tracing::error!("{id}: its VM stays in dined's unit until it next boots: {e:#}")
            }
        }
        if w.recovery.is_some() {
            return self.resume(id.clone(), Resume::Reconcile).await;
        }
        if let Err(e) = self.finish_unlaunched(id).await {
            return self.fail(id, &e).await;
        }
        if self
            .get(id)
            .is_some_and(|w| w.state != SandboxState::Running)
        {
            self.set_state(id, SandboxState::Running, None);
        }
        // A policy change whose rebuild a dined restart cut short before the
        // VM stopped: the VM still runs with the old policy (a revoked
        // credential, a host no longer blocked), so apply it now, as asked.
        if self.get(id).is_some_and(|w| w.pending_policy) {
            tracing::info!("{id}: applying the settings a dined restart cut short");
            return self.clone().rebuild(id.clone()).await;
        }
        self.start_monitors(id);
        self.reattach_programs(id).await;
        self.check_rules(id).await;
    }

    /// In a running VM, prepares projects never prepared and launches
    /// agents never launched (dined stopped between saving them and
    /// starting them). Agents that ran are left as they are, never resumed.
    async fn finish_unlaunched(self: &Arc<Self>, id: &WorkspaceId) -> anyhow::Result<()> {
        let lock = self.lock_for(id);
        let _held = lock.lock().await;
        let w = self.require(id)?;
        let waiting = |a: &Agent| !a.launched && !matches!(a.status, AgentStatus::Exited { .. });
        if w.unprepared.is_empty() && !w.agents.iter().any(waiting) {
            return Ok(());
        }
        let msb = self.msb_for(&w)?;
        self.prepare_projects(&msb, id).await?;
        let w = self.require(id)?;
        for a in w.agents.iter().filter(|a| waiting(a)) {
            self.start_agent(&msb, &w, a, false).await?;
            self.update(id, |w| {
                if let Some(b) = w.agents.iter_mut().find(|b| b.index == a.index) {
                    b.note_launch(false);
                }
            });
        }
        Ok(())
    }

    /// `Start`, and `Recover` of a stopped or failed sandbox: answered once
    /// dined shows it starting (or being created), under its lock, so what
    /// a client reads right after is never the state it had before.
    /// `Start` of a running sandbox starts its stopped agents again.
    pub(super) async fn start(self: &Arc<Self>, id: &WorkspaceId) -> anyhow::Result<Response> {
        self.accepting()?;
        if self.require(id)?.state == SandboxState::Running {
            return self.start_stopped_agents(id).await;
        }
        let startable = |w: &Workspace| match w.state {
            SandboxState::Stopped | SandboxState::Failed => Ok(()),
            s => Err(anyhow::anyhow!(
                "{id} is {s:?}; only a stopped or failed sandbox, or a running one with a stopped agent, can be started"
            )),
        };
        // Refused at once, without waiting for what holds it now.
        startable(&self.require(id)?)?;
        let held = self.lock_for(id).lock_owned().await;
        let w = self.require(id)?;
        startable(&w)?;
        // Refused now when it cannot fit, and checked again as it boots.
        self.admit(&self.workspaces.lock().unwrap(), id, w.policy.memory_mib)?;
        if let Some(w) = self.begin_boot(id, Resume::Start)? {
            tokio::spawn(self.clone().bring_up(w, Resume::Start, held));
        }
        Ok(Response::Ok)
    }

    /// Starts each agent of running sandbox `id` that was stopped
    /// (`StopAgent`) again, in its own conversation. Refused when none was.
    async fn start_stopped_agents(self: &Arc<Self>, id: &WorkspaceId) -> anyhow::Result<Response> {
        let lock = self.lock_for(id);
        let _held = lock.lock().await;
        let (w, msb) = self.running_locked(id).await?;
        let stopped: Vec<Agent> = w.agents.iter().filter(|a| a.stopped).cloned().collect();
        anyhow::ensure!(
            !stopped.is_empty(),
            "{id} is running and none of its agents is stopped; nothing to start"
        );
        let name = id.sandbox_name();
        for a in &stopped {
            clear_session(&msb, &name, &w.agent_id(a).to_string()).await?;
            let started = super::now_ms();
            self.start_agent(&msb, &w, a, a.launched).await?;
            self.update(id, |w| {
                if let Some(b) = w.agents.iter_mut().find(|b| b.index == a.index) {
                    b.stopped = false;
                    b.started_again(started);
                }
            });
        }
        self.start_monitors(id);
        Ok(Response::Ok)
    }

    /// Puts `agent` on `model` and starts it again on its own session, so
    /// it keeps its conversation (`Request::SetModel`). A sandbox that is
    /// not running keeps the model for its next start.
    pub(super) async fn relaunch_on_model(
        self: &Arc<Self>,
        agent: &dine_proto::AgentId,
        model: &str,
    ) -> anyhow::Result<()> {
        let id = &agent.workspace;
        let lock = self.lock_for(id);
        let _held = lock.lock().await;
        self.require(id)?
            .agents
            .iter()
            .find(|a| a.index == agent.index)
            .ok_or_else(|| anyhow::anyhow!("{id} has no agent {agent}"))?;
        self.update(id, |w| {
            if let Some(a) = w.agents.iter_mut().find(|a| a.index == agent.index) {
                a.model = Some(model.to_owned());
            }
        });
        let w = self.require(id)?;
        if w.state != SandboxState::Running {
            return Ok(());
        }
        let msb = self.msb_for(&w)?;
        let a = w
            .agents
            .iter()
            .find(|a| a.index == agent.index)
            .cloned()
            .expect("found above");
        if !a.stopped && !matches!(a.status, AgentStatus::Exited { .. }) {
            self.end_agent(&msb, agent).await?;
        }
        clear_session(&msb, &id.sandbox_name(), &agent.to_string()).await?;
        let started = super::now_ms();
        self.start_agent(&msb, &w, &a, a.launched).await?;
        self.update(id, |w| {
            if let Some(b) = w.agents.iter_mut().find(|b| b.index == a.index) {
                b.stopped = false;
                b.started_again(started);
            }
        });
        self.start_monitors(id);
        Ok(())
    }

    /// Starts a sandbox and resumes each agent's last session. Rebuilds it
    /// first when its policy changed while it was stopped, or when a rebuild
    /// was cut short.
    /// `resume` after `wait`.
    fn resume_later(self: &Arc<Self>, id: WorkspaceId, why: Resume, wait: std::time::Duration) {
        let d = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(wait).await;
            d.resume(id, why).await;
        });
    }

    pub(super) async fn resume(self: Arc<Self>, id: WorkspaceId, why: Resume) {
        let held = self.lock_for(&id).lock_owned().await;
        match self.begin_boot(&id, why) {
            Ok(Some(w)) => self.bring_up(w, why, held).await,
            Ok(None) => {}
            Err(e) => {
                tracing::warn!("{id}: not started: {e:#}");
                let Some(w) = self.get(&id) else { return };
                match why {
                    // Still paused: it starts on the next thing that needs it.
                    Resume::Start | Resume::Wake | Resume::Unfinished => {
                        self.set_state(&id, w.state, Some(format!("{e:#}")))
                    }
                    Resume::Reconcile | Resume::Crash => self.fail(&id, &e).await,
                }
            }
        }
    }

    /// Under the sandbox's lock, the first step of `resume`: the sandbox to
    /// boot, now shown starting; `None` when it is not to be booted now
    /// (not in a state to, created again instead, or waiting for memory to
    /// ease); an error when it may not boot.
    fn begin_boot(
        self: &Arc<Self>,
        id: &WorkspaceId,
        why: Resume,
    ) -> anyhow::Result<Option<Workspace>> {
        let Some(w) = self.get(id) else {
            return Ok(None);
        };
        // Checked again under the lock: a second Start, or one that raced a
        // create, must not launch a second copy of every agent.
        let ok = match why {
            Resume::Start => matches!(w.state, SandboxState::Stopped | SandboxState::Failed),
            // Once: the wakes after the first find it running.
            Resume::Wake | Resume::Unfinished => {
                w.state == SandboxState::Stopped && w.paused.is_some()
            }
            Resume::Reconcile | Resume::Crash => {
                matches!(w.state, SandboxState::Running | SandboxState::Restarting)
            }
        };
        if !ok {
            return Ok(None);
        }
        // Its creation never finished: finish it.
        if w.fresh_vm {
            self.set_state(
                id,
                SandboxState::Creating,
                Some("creating the sandbox".into()),
            );
            self.spawn_create(id.clone());
            return Ok(None);
        }
        // Under memory pressure a sandbox that must come back (it crashed,
        // or dined found it down) waits for it to ease instead of failing.
        let comes_back = matches!(why, Resume::Crash | Resume::Reconcile);
        if comes_back && self.pressure() == dine_proto::MemoryPressure::High {
            self.wait_for_memory(
                id,
                why,
                "waiting for this machine's memory pressure to ease before starting it again"
                    .into(),
            );
            return Ok(None);
        }
        let detail = match why {
            Resume::Crash => "the sandbox stopped unexpectedly; starting it again",
            _ => "starting the sandbox",
        };
        match self.admit_boot(id, detail) {
            Ok(()) => Ok(Some(w)),
            Err(e) if comes_back && e.is::<NoRoomNow>() => {
                let detail = format!("waiting for memory to start it again: {e:#}");
                self.wait_for_memory(id, why, detail);
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    /// The rest of `resume`, holding the sandbox's lock until it is up or
    /// has failed.
    async fn bring_up(
        self: Arc<Self>,
        w: Workspace,
        why: Resume,
        _held: tokio::sync::OwnedMutexGuard<()>,
    ) {
        let id = w.id.clone();
        let result = async {
            self.fresh_tokens(&w).await;
            // Every msb call on it needs its credentials. A sandbox found
            // running after a restart keeps running without them for now.
            if let Err(e) = self.hold_credentials(&w).await {
                match why {
                    Resume::Reconcile => tracing::warn!("{id}: {e:#}"),
                    _ => return Err(e),
                }
            }
            // Holding may have dropped grants whose credential is gone.
            let w = self.require(&id)?;
            let msb = self.msb_for(&w)?;
            // A policy saved under another backend may ask for more than this one can do.
            msb.check(&w.policy)?;
            let name = id.sandbox_name();
            let vm = msb.state(&name).await?;
            let mut said = why.said().map(cut_off);
            // Writable mounts turned into git repositories since the sandbox
            // last booted are made read-only before any boot (never a failed
            // boot); the owner is told below. A VM left running keeps the
            // mounts it booted with, so they are only checked.
            let mut degraded =
                if vm == VmState::Running && !w.pending_policy && w.recovery.is_none() {
                    boot_mounts(&w.policy)?;
                    Vec::new()
                } else {
                    self.degrade_git_mounts(&id)?
                };
            let w = self.require(&id)?;
            if vm == VmState::Missing && w.recovery.is_none() {
                // Its disk is gone: the checkpoints are all that is left.
                said = Some(self.rebuild_from_checkpoints(&msb, &w).await?);
            } else if w.pending_policy || w.recovery.is_some() || vm == VmState::Missing {
                degraded.extend(self.rebuild_vm(&msb, &w).await?);
            } else {
                if vm != VmState::Running {
                    self.start_vm(&msb, &w).await?;
                }
                self.boot(&msb, &w, Fresh::No).await?;
            }
            if let Some(note) = degraded_note(&degraded) {
                tracing::warn!("{id}: {note}");
                said = Some(match said {
                    Some(s) => format!("{s}\n\n{note}"),
                    None => note,
                });
            }
            self.resume_agents(&msb, &id, said.as_deref()).await
        }
        .await;
        self.finish(&id, result).await;
    }

    /// Starts each agent that should run and does not, after its projects.
    /// One whose session ended mid-turn is told `said` once it waits. With
    /// no `said`, nothing is typed into any.
    pub(super) async fn resume_agents(
        self: &Arc<Self>,
        msb: &Backend,
        id: &WorkspaceId,
        said: Option<&str>,
    ) -> anyhow::Result<()> {
        // An agent never starts in a sandbox whose projects are missing.
        self.prepare_projects(msb, id).await?;
        self.accepting()?;
        let w = self.require(id)?;
        let name = id.sandbox_name();
        // Chrome first, on its profile, so an agent finds it signed in.
        if w.browser && !session_alive(msb, &name, "chrome").await {
            self.chrome_up(msb, &w).await?;
        }
        for a in w
            .agents
            .iter()
            .filter(|a| !matches!(a.status, AgentStatus::Exited { .. }))
        {
            let session = w.agent_id(a).to_string();
            match session_seen(msb, &name, &session).await {
                Seen::Alive => continue,
                // Its program runs on: a second one would share its conversation.
                Seen::Orphaned => {
                    tracing::warn!(
                        "{session}: its program runs without its session server; left as it is"
                    );
                    continue;
                }
                Seen::Unknown => {
                    anyhow::bail!(
                        "could not see whether {session} still runs; not starting it twice"
                    )
                }
                Seen::Gone => {}
            }
            self.set_detail(id, Some("starting the agent".into()));
            let started = super::now_ms();
            self.start_agent(msb, &w, a, a.launched).await?;
            // Its session ended mid-turn, or before it answered a message:
            // the resumed one waits, so tell it to go on.
            let told = a.status == AgentStatus::Working
                || matches!(
                    crate::messages::unfinished(&a.inbox, a.turns.ended),
                    Some(crate::messages::Unfinished::Unanswered(_))
                );
            if let Some(said) = said
                && a.launched
                && told
                && harness::preset(&a.harness)?.is_some()
            {
                tokio::spawn(self.clone().nudge(w.agent_id(a), started, said.to_owned()));
            }
            // Its program starts again: whatever it does first is no turn,
            // even when dined never sees it say starting.
            self.update(id, |w| {
                if let Some(b) = w.agents.iter_mut().find(|b| b.index == a.index) {
                    b.started_again(started);
                }
            });
        }
        Ok(())
    }

    /// Once a resumed agent's session waits for input (for at most
    /// `NUDGE_WAIT`), offers it `said` (`offer_continue`): shown as cut
    /// short for its owner to send, never typed on dine's own.
    pub(super) async fn nudge(self: Arc<Self>, agent: AgentId, after_ms: u64, said: String) {
        let deadline = tokio::time::Instant::now() + NUDGE_WAIT;
        while tokio::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            let Some(w) = self.get(&agent.workspace) else {
                return;
            };
            let Some(a) = w.agents.iter().find(|a| a.index == agent.index) else {
                return;
            };
            let waiting = matches!(a.status, AgentStatus::Idle | AgentStatus::NeedsInput)
                && a.since.is_some_and(|t| t >= after_ms);
            if matches!(a.status, AgentStatus::Exited { .. }) || a.stopped {
                return;
            }
            if w.state == SandboxState::Running && waiting {
                self.offer_continue(&agent, first_sentence(&said), &said, None);
                return;
            }
        }
        tracing::warn!("{agent} never waited for input after its resume; not shown as cut short");
    }

    /// Clones (or initializes) each project whose clone never completed,
    /// or whose folder is missing or empty, before any agent starts in it.
    /// A folder with anything in it is the agent's work and is kept.
    async fn prepare_projects(&self, msb: &Backend, id: &WorkspaceId) -> anyhow::Result<()> {
        let w = self.require(id)?;
        let name = id.sandbox_name();
        for p in &w.projects {
            let path = format!("/workspace/{}", p.name);
            let unfinished = w.unprepared.contains(&p.name);
            if !unfinished && project_present(msb, &name, &p.name).await? {
                continue;
            }
            self.accepting()?;
            self.set_detail(id, Some(format!("preparing {}", p.name)));
            if !unfinished {
                self.update(id, |w| w.unprepared.push(p.name.clone()));
            }
            msb.exec(&name, As::Agent, &["rm", "-rf", "--", &path])
                .await?;
            prepare_project(msb, &name, p).await?;
            self.update(id, |w| w.unprepared.retain(|n| n != &p.name));
        }
        Ok(())
    }

    pub(super) async fn finish(self: &Arc<Self>, id: &WorkspaceId, result: anyhow::Result<()>) {
        match result {
            Ok(()) => {
                self.update(id, |w| {
                    w.state = SandboxState::Running;
                    w.detail = None;
                    w.paused = None;
                });
                self.touch(id);
                self.start_monitors(id);
            }
            // Left Restarting: the next dined resumes it.
            Err(e) if self.draining() => tracing::info!("{id}: paused for the restart: {e:#}"),
            Err(e) => self.fail(id, &e).await,
        }
    }

    pub(super) async fn stop(&self, id: &WorkspaceId) -> anyhow::Result<Response> {
        let lock = self.lock_for(id);
        let _held = lock.lock().await;
        let w = self.require(id)?;
        if w.state == SandboxState::Creating {
            anyhow::bail!("{id} is still being created");
        }
        // Its VM is stopped already; it just stops being paused.
        if w.paused.is_some() {
            self.update(id, |w| w.paused = None);
            return Ok(Response::Ok);
        }
        self.stop_monitors(id);
        let msb = self.msb_for(&w)?;
        if w.state == SandboxState::Running {
            self.chrome_save(&msb, &w).await;
            if let Err(e) = self.transcript_capture(id, false).await {
                tracing::warn!("transcript of {id} before it stops: {e:#}");
            }
        }
        msb.stop(&id.sandbox_name()).await?;
        self.set_state(id, SandboxState::Stopped, None);
        Ok(Response::Ok)
    }

    /// Deletes a sandbox once its transcript is stored a last time; with
    /// `force`, even when that fails.
    pub(super) async fn remove(&self, id: &WorkspaceId, force: bool) -> anyhow::Result<Response> {
        self.require(id)?;
        // Cancel a creation in progress; its lock guard drops with it.
        if let Some(task) = self.creating.lock().unwrap().remove(id) {
            task.abort();
        }
        let lock = self.lock_for(id);
        let _held = lock.lock().await;
        let last = match force {
            true => self.transcript_capture_forced(id).await,
            false => self.transcript_capture(id, true).await,
        };
        if let Err(e) = last {
            if !force {
                anyhow::bail!(
                    "{id} was not deleted: its transcript could not be stored ({e:#}). \
                     `dine rm --force {id}` deletes it without a last capture"
                );
            }
            tracing::warn!("deleting {id} without a last transcript capture: {e:#}");
            self.transcript_mark_deleted(id).await;
        }
        let w = self.require(id)?;
        self.stop_monitors(id);
        let msb = self.msb_for(&w).unwrap_or_else(|_| self.msb.clone());
        if w.state == SandboxState::Running {
            self.chrome_save(&msb, &w).await;
        }
        if msb.state(&id.sandbox_name()).await? != VmState::Missing {
            msb.remove(&id.sandbox_name()).await?;
        }
        if let Some(snap) = &w.recovery {
            let _ = msb.remove_snapshot(snap).await;
        }
        self.unpersist(id)?;
        self.checkpoints.remove(id);
        self.failures.remove(&id.sandbox_name());
        self.workspaces.lock().unwrap().remove(id);
        self.vitals_remove(id);
        self.ports.lock().unwrap().remove(id);
        self.activity
            .lock()
            .unwrap()
            .retain(|a, _| &a.workspace != id);
        self.close_lan(id);
        self.profile_writes
            .lock()
            .unwrap()
            .remove(&id.sandbox_name());
        self.locks.lock().unwrap().remove(id);
        self.forget_presence(id);
        self.changed();
        self.grants_close(id).await;
        self.transcript_forget(id);
        Ok(Response::Ok)
    }

    /// Ends one agent's program; the sandbox must be running.
    pub(super) async fn stop_agent(&self, agent: &dine_proto::AgentId) -> anyhow::Result<Response> {
        let id = &agent.workspace;
        let lock = self.lock_for(id);
        let _held = lock.lock().await;
        let (w, msb) = self.running_locked(id).await?;
        let Some(a) = w.agents.iter().find(|a| a.index == agent.index) else {
            anyhow::bail!("{id} has no agent {agent}");
        };
        if !matches!(a.status, AgentStatus::Exited { .. }) {
            self.end_agent(&msb, agent).await?;
        }
        Ok(Response::Ok)
    }

    /// Kills a live agent's program, with its sandbox's lock held. It is
    /// marked stopped first, so its exit sends no notification and a restart
    /// leaves it stopped.
    async fn end_agent(&self, msb: &Backend, agent: &dine_proto::AgentId) -> anyhow::Result<()> {
        let id = &agent.workspace;
        let mark = |stopped: bool| {
            self.update(id, |w| {
                if let Some(a) = w.agents.iter_mut().find(|a| a.index == agent.index) {
                    a.stopped = stopped;
                }
            })
        };
        mark(true);
        let killed = msb
            .exec(
                &id.sandbox_name(),
                As::Agent,
                &["dine-guest", "session", "kill", &agent.to_string()],
            )
            .await;
        if let Err(e) = killed {
            // Still running: it is not stopped, and its exit should notify.
            mark(false);
            anyhow::bail!("{agent} did not stop: {e:#}");
        }
        Ok(())
    }

    /// Ends one agent if it runs and forgets it; the sandbox and its other
    /// agents stay. The last agent is refused: delete the sandbox instead.
    pub(super) async fn remove_agent(
        &self,
        agent: &dine_proto::AgentId,
    ) -> anyhow::Result<Response> {
        let id = &agent.workspace;
        let lock = self.lock_for(id);
        let _held = lock.lock().await;
        let w = self.require(id)?;
        // Checked on a copy first, so a refused removal kills nothing.
        let a = w.clone().remove_agent(agent.index)?;
        if w.state == SandboxState::Running && !matches!(a.status, AgentStatus::Exited { .. }) {
            self.end_agent(&self.msb_for(&w)?, agent).await?;
        }
        self.update(id, |w| {
            let _ = w.remove_agent(agent.index);
        });
        self.activity.lock().unwrap().remove(agent);
        Ok(Response::Ok)
    }

    async fn running_locked(&self, id: &WorkspaceId) -> anyhow::Result<(Workspace, Backend)> {
        let w = self.require(id)?;
        if w.state != SandboxState::Running {
            anyhow::bail!("{id} is {:?}; start it first", w.state);
        }
        let msb = self.msb_for(&w)?;
        Ok((w, msb))
    }

    pub(super) async fn add_project(
        &self,
        id: &WorkspaceId,
        source: ProjectSource,
    ) -> anyhow::Result<Response> {
        let lock = self.lock_for(id);
        let _held = lock.lock().await;
        let (w, msb) = self.running_locked(id).await?;
        let p = new_project(&w.projects, source)?;
        prepare_project(&msb, &id.sandbox_name(), &p).await?;
        trust_projects(&msb, &id.sandbox_name(), [p.name.as_str()]).await?;
        self.update(id, |w| w.projects.push(p));
        Ok(Response::Ok)
    }

    pub(super) async fn remove_project(
        &self,
        id: &WorkspaceId,
        name: &str,
    ) -> anyhow::Result<Response> {
        let lock = self.lock_for(id);
        let _held = lock.lock().await;
        let (w, msb) = self.running_locked(id).await?;
        let path = format!("/workspace/{name}");
        if !w.projects.iter().any(|p| p.name == name) {
            anyhow::bail!("{id} has no project {name}");
        }
        if let Some(a) = w
            .agents
            .iter()
            .find(|a| a.cwd == path && !matches!(a.status, AgentStatus::Exited { .. }))
        {
            anyhow::bail!("agent {} works in {path}; stop it first", w.agent_id(a));
        }
        msb.exec(&id.sandbox_name(), As::Agent, &["rm", "-rf", "--", &path])
            .await?;
        self.update(id, |w| w.projects.retain(|p| p.name != name));
        Ok(Response::Ok)
    }

    /// Puts `w`'s Chrome profiles in and starts its Chromes. A removed
    /// profile is gone from the record then, and from the skill.
    async fn chrome_up(self: &Arc<Self>, msb: &Backend, w: &Workspace) -> anyhow::Result<()> {
        self.chrome_load(msb, w).await?;
        // The cookie proxies are served before any Chrome asks for them.
        self.ensure_services(&w.id);
        let now = self.require(&w.id)?;
        if now.chrome.len() != w.chrome.len() {
            self.write_skills(msb, &now, &self.held_credentials(&now)?)
                .await?;
        }
        start_chrome(msb, &now, &self.chrome_flags(&now.id)).await
    }

    /// Starts or stops the sandbox's Chrome. The agent drives it through
    /// Playwright MCP; clients watch and click through a DevTools tunnel.
    pub(super) async fn browser(
        self: &Arc<Self>,
        id: &WorkspaceId,
        on: bool,
    ) -> anyhow::Result<Response> {
        let lock = self.lock_for(id);
        let _held = lock.lock().await;
        let (w, msb) = self.running_locked(id).await?;
        if on && !w.browser {
            self.chrome_up(&msb, &w).await?;
        } else if !on && !w.chrome.is_empty() {
            // Closes Chrome and keeps what it signed in to.
            self.chrome_save(&msb, &w).await;
        } else if !on && w.browser {
            msb.exec(
                &id.sandbox_name(),
                As::Agent,
                &["pkill", "-f", "--", CHROME_PROFILE],
            )
            .await
            .ok();
        }
        self.update(id, |w| w.browser = on);
        Ok(Response::Ok)
    }

    /// Starts one more agent next to the running ones, which keep running.
    pub(super) async fn add_agent(
        self: &Arc<Self>,
        id: &WorkspaceId,
        spec: AgentSpec,
        started_by: Option<String>,
    ) -> anyhow::Result<Response> {
        if spec.prompt.as_ref().is_some_and(|p| p.len() > MAX_PROMPT) {
            anyhow::bail!("the prompt is longer than {MAX_PROMPT} bytes");
        }
        harness::check(&spec.harness, spec.prompt.as_deref(), &Default::default())?;
        self.accepting()?;
        let lock = self.lock_for(id);
        let _held = lock.lock().await;
        let (w, msb) = self.running_locked(id).await?;
        let agent = Agent {
            index: w.next_agent_index(),
            harness: spec.harness,
            prompt: spec.prompt,
            name: None,
            session_id: random_uuid(),
            cwd: agent_cwd(&w.projects),
            status: AgentStatus::Starting,
            since: Some(super::now_ms()),
            stopped: false,
            started_by,
            launched: false,
            crashes: vec![],
            note: None,
            stalled_since: None,
            stalled_why: None,
            unseen_since: None,
            model: None,
            instructions: None,
            effort: None,
            inbox: Vec::new(),
            ended_by_pause: Vec::new(),
            prompt_hook_seen: false,
            proof_config: 0,
            turns: Default::default(),
        };
        let agent_id = w.agent_id(&agent);
        // Saved first, so a restart before it launches launches it then.
        self.update(id, |w| w.agents.push(agent.clone()));
        if let Err(e) = self.start_agent(&msb, &w, &agent, false).await {
            self.update(id, |w| w.agents.retain(|a| a.index != agent.index));
            return Err(e);
        }
        self.update(id, |w| {
            if let Some(a) = w.agents.iter_mut().find(|a| a.index == agent.index) {
                a.note_launch(false);
            }
        });
        self.start_monitors(id);
        Ok(Response::Created {
            agent: agent_id,
            notes: Vec::new(),
        })
    }

    /// Validates and saves a policy change, then rebuilds a running sandbox
    /// with it. A stopped sandbox picks it up on its next start.
    /// Changes sandbox `id`'s policy as `who` asks. A grant is recorded as
    /// theirs; a revoke ends the grant and its record.
    pub(super) async fn update_policy(
        self: &Arc<Self>,
        id: &WorkspaceId,
        change: &PolicyChange,
        who: &crate::authz::Principal,
    ) -> anyhow::Result<Response> {
        // Older clients change resources this way: live where it can be.
        if let PolicyChange::Resources { cpus, memory_mib } = *change {
            let r = dine_proto::Resize {
                cpus,
                memory_mib,
                disk_mib: None,
            };
            return self.resize(id, &r).await.map(|_| Response::Ok);
        }
        // Read, change and save under the lock, so two changes never race and
        // a start in progress sees either the old policy or the new one.
        let lock = self.lock_for(id);
        let held = lock.lock().await;
        let w = self.require(id)?;
        if w.state == SandboxState::Creating {
            anyhow::bail!("{id} is still being created; change it once it runs");
        }
        let policy = apply(&w.policy, change)?;
        let granted = self
            .hold_credentials(&Workspace {
                policy: policy.clone(),
                ..w.clone()
            })
            .await?;
        if let PolicyChange::Grant { credential } = change {
            crate::policy::require_held(std::slice::from_ref(credential), &granted)?;
        }
        // On a worker, the control plane's ledger must have taken it.
        if let PolicyChange::GrantAsk { credential } = change
            && !self.is_control_plane()
            && !self
                .held_ask
                .lock()
                .unwrap()
                .get(id)
                .is_some_and(|a| a.contains(credential))
        {
            anyhow::bail!(
                "the control plane did not grant {credential} with approval to {id}; ask again from the app or a device of the fleet"
            );
        }
        secret_args(&policy, &granted)?;
        self.msb.check_credentials(&policy, &granted)?;
        self.msb.check(&policy)?;
        // Every mount is checked as a boot would check it, so a change that
        // could not boot is refused here. Only the mount this change adds or
        // alters gets the stricter "mount it read-only" refusal: a
        // pre-existing mount an agent has since turned into a git
        // repository is degraded at boot rather than fail an unrelated
        // change.
        boot_mounts(&policy)?;
        if let PolicyChange::Mount {
            host,
            guest,
            read_only,
        } = change
        {
            check_new_mount(host, *read_only)?;
            check_overlap(&policy, guest)?;
        }
        if policy == w.policy {
            return Ok(Response::Ok);
        }
        // Granted with approval: nothing of it is in the VM, so nothing
        // restarts for it.
        let in_vm = |p: &dine_proto::Policy| dine_proto::Policy {
            ask: Vec::new(),
            ..p.clone()
        };
        if in_vm(&policy) == in_vm(&w.policy) {
            let record = match change {
                PolicyChange::GrantAsk { credential } => {
                    Some((credential.clone(), self.grant_record(who, None, credential)))
                }
                _ => None,
            };
            self.update(id, |w| {
                w.policy.ask = policy.ask.clone();
                match (change, record) {
                    (_, Some((c, r))) => {
                        w.granted.insert(c, r);
                    }
                    (PolicyChange::Revoke { credential }, None) => {
                        w.granted.remove(credential);
                    }
                    _ => {}
                }
            });
            return Ok(Response::Ok);
        }
        let stopped = w.state == SandboxState::Stopped;
        let record = match change {
            PolicyChange::Grant { credential } => Some(self.grant_record(who, None, credential)),
            _ => None,
        };
        self.update(id, |w| {
            w.policy = policy;
            w.pending_policy = true;
            match (change, record) {
                (PolicyChange::Grant { credential }, Some(r)) => {
                    w.granted.insert(credential.clone(), r);
                }
                (PolicyChange::Revoke { credential }, _) => {
                    w.granted.remove(credential);
                }
                _ => {}
            }
        });
        drop(held);
        if !stopped {
            tokio::spawn(self.clone().rebuild(id.clone()));
        }
        Ok(Response::Ok)
    }

    pub(super) async fn rebuild(self: Arc<Self>, id: WorkspaceId) {
        let lock = self.lock_for(&id);
        let _held = lock.lock().await;
        let Some(w) = self.get(&id) else { return };
        // Stopped or rebuilt meanwhile: the next start applies the policy.
        if !w.pending_policy || !matches!(w.state, SandboxState::Running | SandboxState::Failed) {
            return;
        }
        self.set_state(
            &id,
            SandboxState::Restarting,
            Some("applying the new settings".into()),
        );
        self.stop_monitors(&id);
        let result = async {
            self.fresh_tokens(&w).await;
            let msb = self.msb_for(&w)?;
            let degraded = self.rebuild_vm(&msb, &w).await?;
            let mut why = cut_off("Your sandbox restarted to apply new settings");
            if let Some(note) = degraded_note(&degraded) {
                tracing::warn!("{id}: {note}");
                why = format!("{why}\n\n{note}");
            }
            self.resume_agents(&msb, &id, Some(&why)).await
        }
        .await;
        self.finish(&id, result).await;
    }

    /// Makes read-only, in `id`'s saved policy, every writable mount that
    /// now holds a git repository, and returns their host folders. It is
    /// saved, so the app shows it and no later boot makes the folder
    /// writable again unasked, and it sets `pending_policy`: msb boots a
    /// stopped VM with the mounts it was made with, so only a rebuild
    /// changes them, even if dined stops before that rebuild.
    fn degrade_git_mounts(&self, id: &WorkspaceId) -> anyhow::Result<Vec<String>> {
        let degraded = boot_mounts(&self.require(id)?.policy)?;
        if !degraded.is_empty() {
            self.update(id, |w| {
                for m in &mut w.policy.mounts {
                    if degraded.contains(&m.host) {
                        m.read_only = true;
                    }
                }
                w.pending_policy = true;
            });
        }
        Ok(degraded)
    }

    /// Recreates the VM from its own disk with the current policy: network
    /// rules, mounts, resources and secrets are fixed when a VM boots. On
    /// msb the disk snapshot is recorded first, so a crash at any step can
    /// resume. gVisor boots the same disk again and needs no snapshot.
    async fn rebuild_vm(&self, msb: &Backend, w: &Workspace) -> anyhow::Result<Vec<String>> {
        let name = w.id.sandbox_name();
        // A writable mount that now holds a git repository is made read-only
        // rather than failing the boot; the caller tells the owner.
        let degraded = self.degrade_git_mounts(&w.id)?;
        let w = &self.require(&w.id)?;
        if w.recovery.is_none() && msb.rebuild_in_place(&name, &w.policy).await? {
            self.boot(msb, w, Fresh::Restored).await?;
            self.update(&w.id, |w| w.pending_policy = false);
            return Ok(degraded);
        }
        let snapshot = match &w.recovery {
            Some(s) => {
                // Never remove the VM unless its disk is safe in the snapshot.
                if !msb.snapshot_exists(s).await? {
                    anyhow::bail!(
                        "the snapshot {s} that should hold this sandbox's disk is missing; the sandbox was left untouched"
                    );
                }
                s.clone()
            }
            None => {
                let (group, member) = (format!("{name}-s{}", now()), "disk");
                let reference = format!("{group}:{member}");
                if msb.state(&name).await? == VmState::Running {
                    msb.stop(&name).await?;
                }
                msb.snapshot(&name, &group, member).await?;
                self.update(&w.id, |w| w.recovery = Some(reference.clone()));
                reference
            }
        };
        if msb.state(&name).await? != VmState::Missing {
            msb.remove(&name).await?;
        }
        msb.restore(
            &snapshot,
            &name,
            &w.policy,
            self.credential_hosts(w)?,
            &self.machine_settings().lan_hosts,
            self.net_audit(w)?,
        )
        .await?;
        let w = &self.require(&w.id)?;
        let msb = &self.msb_for(w)?;
        self.boot(msb, w, Fresh::Restored).await?;
        // Forget the snapshot before deleting it: a crash in between leaves
        // an extra snapshot, never a record pointing at a missing one.
        self.update(&w.id, |w| {
            w.recovery = None;
            w.pending_policy = false;
        });
        if let Err(e) = msb.remove_snapshot(&snapshot).await {
            tracing::warn!("removing snapshot {snapshot}: {e:#}");
        }
        Ok(degraded)
    }
}

impl Daemon {
    /// Installs a preset inside the sandbox, once per version, when its
    /// marker is missing there: an on-demand one, or a baked archive in a
    /// sandbox made from a base older than it. It runs in the guest, as root
    /// there; nothing is installed on the host.
    async fn install(&self, msb: &Backend, w: &Workspace, p: &Preset) -> anyhow::Result<()> {
        if !p.install.in_sandbox() {
            return Ok(());
        }
        let package = p.install.package();
        let name = w.id.sandbox_name();
        let marker = presets::marker(p);
        if msb
            .exec(&name, As::Root, &["test", "-f", &marker])
            .await
            .is_ok()
        {
            return Ok(());
        }
        let before = self.get(&w.id).and_then(|w| w.detail);
        self.set_detail(
            &w.id,
            Some(format!("Installing {} {}", p.name, package.version)),
        );
        let script = presets::install_script(p, crate::sandbox::Arch::here()).ok_or_else(|| {
            anyhow::anyhow!("{} has no build for this machine's processor", p.name)
        })?;
        let installed = msb.exec(&name, As::Root, &["sh", "-c", &script]).await;
        self.set_detail(&w.id, before);
        installed
            .map(drop)
            .map_err(|e| e.context(format!("installing {} {}", p.name, package.version)))
    }
}

/// The presets whose config a sandbox gets on boot: the baked ones, which
/// any command line may run, and those of its agents.
fn presets_in(w: &Workspace) -> Vec<&'static Preset> {
    let mut out: Vec<&'static Preset> = presets::baked(crate::sandbox::Arch::here()).collect();
    for a in &w.agents {
        if let Ok(Some(p)) = harness::preset(&a.harness)
            && !out.iter().any(|q| q.id == p.id)
        {
            out.push(p);
        }
    }
    out
}

/// Writes a preset's config files. A file the agent may change is written
/// only when missing; one under /etc is root's and is replaced every time.
/// A preset's config files, those made from the machine's settings
/// (`MachineSettings`) included; one that the settings leave out is not
/// written.
/// What `w`'s config files depend on: the variables of the credentials it
/// holds (from `held`), and `/workspace` and each project's folder.
fn sandbox_facts(w: &Workspace, held: &[crate::vault::Credential]) -> presets::Sandbox {
    presets::Sandbox {
        envs: held
            .iter()
            .filter(|c| w.policy.credentials.contains(&c.name))
            .map(|c| c.env.clone())
            .collect(),
        workspaces: std::iter::once("/workspace".to_owned())
            .chain(w.projects.iter().map(|p| format!("/workspace/{}", p.name)))
            .collect(),
    }
}

/// A preset's config files. A bare sandbox's are the agent's own defaults
/// plus dine's status hooks: no MCP server, none of the fleet's Pi models.
async fn write_files(
    msb: &Backend,
    sandbox: &str,
    p: &Preset,
    machine: &dine_proto::MachineSettings,
    bare: bool,
    facts: &presets::Sandbox,
) -> anyhow::Result<()> {
    let bare_machine;
    let machine = match bare {
        true => {
            bare_machine = dine_proto::MachineSettings {
                pi_models: None,
                pi_default_model: None,
                ..machine.clone()
            };
            &bare_machine
        }
        false => machine,
    };
    for f in p.files {
        let Some(contents) = f.contents.render_for(machine, facts) else {
            continue;
        };
        let contents: std::borrow::Cow<str> = match bare {
            true => match presets::bare_contents(f.path, &contents) {
                Some(c) => c.into(),
                None => continue,
            },
            false => contents,
        };
        let (who, path) = match f.place {
            Place::Home => (As::Agent, "f=\"$HOME/$1\""),
            Place::Etc => (As::Root, "f=\"$1\""),
        };
        let write = "mkdir -p \"${f%/*}\" && cat > \"$f\"";
        let script = if f.replace {
            format!("{path}; {write}")
        } else {
            format!("{path}; [ -e \"$f\" ] && exec cat >/dev/null; {write}")
        };
        msb.exec_input(
            sandbox,
            who,
            &["sh", "-c", &script, "sh", f.path],
            contents.as_bytes(),
        )
        .await?;
    }
    Ok(())
}

/// The most of a sandbox's Pi models.json dined reads.
const MAX_PI_MODELS: usize = 256 * 1024;

/// Adds to the sandbox's Pi models.json the providers its Pi agents' models
/// need (`models::pi_models_merge`), keeping everything already there.
async fn merge_pi_models(msb: &Backend, w: &Workspace) -> anyhow::Result<()> {
    let models: Vec<&str> = w
        .agents
        .iter()
        .filter(|a| a.harness.preset_id() == Some("pi"))
        .filter_map(|a| a.model.as_deref())
        .collect();
    if models.is_empty() {
        return Ok(());
    }
    let name = w.id.sandbox_name();
    // The sandbox owns the file: only a regular file, only so much of it,
    // and not for long, so a pipe or a huge file there holds nothing up.
    let path = ".pi/agent/models.json";
    let read = r#"f="$HOME/$1"; [ ! -f "$f" ] || head -c 262145 "$f""#;
    let now = msb
        .exec_limited(
            &name,
            As::Agent,
            &["sh", "-c", read, "sh", path],
            Some(std::time::Duration::from_secs(10)),
        )
        .await?;
    if now.len() > MAX_PI_MODELS {
        tracing::warn!("{name}: its Pi models.json is over 256 KiB; left as it is");
        return Ok(());
    }
    let now = Some(now.as_str()).filter(|t| !t.trim().is_empty());
    if let Some(new) = crate::models::pi_models_merge(now, &models) {
        // A new file of its own, so nothing the sandbox put there is written into.
        let write = r#"f="$HOME/$1"; mkdir -p "${f%/*}" && t=$(mktemp "${f%/*}/.models.XXXXXX") && cat > "$t" && mv "$t" "$f""#;
        msb.exec_input(
            &name,
            As::Agent,
            &["sh", "-c", write, "sh", path],
            new.as_bytes(),
        )
        .await?;
    }
    Ok(())
}

/// Writes stdin as skill `$2` into `$1` (the agent's home) for Claude Code,
/// Codex and Pi, or removes the skill when stdin is empty.
const SKILL_WRITE: &str = r#"body=$(cat); for d in .claude/skills .codex/skills .agents/skills; do f="$1/$d/$2"; rm -rf "$f"; [ -z "$body" ] || { mkdir -p "$f" && printf '%s\n' "$body" > "$f/SKILL.md"; } || exit 1; done"#;

use super::chrome::{CHROME_DIR as CHROME_PROFILE, Slot};

/// Chrome on Linux ignores the system CA store, so msb's TLS interception
/// CA (present once the sandbox holds a credential) is handed to it as a
/// managed policy. Without it every HTTPS page is a certificate error.
const CHROME_TRUST_MSB_CA: &str = r#"ca=/usr/local/share/ca-certificates/microsandbox-ca.crt
policy=/etc/chromium/policies/managed/dine-ca.json
if [ -f "$ca" ]; then
  mkdir -p "${policy%/*}"
  printf '{"CACertificates":["%s"]}' "$(grep -v -- ----- "$ca" | tr -d '\n')" > "$policy"
else
  rm -f "$policy"
fi"#;

/// Chrome in the guest, headless, with DevTools on the guest's loopback:
/// one per Chrome profile, each in its own directory on its own port
/// (`Slot`), or one with none. `--no-sandbox` because the microVM is the
/// sandbox and the agent user cannot create the namespaces Chrome's own
/// sandbox needs.
/// `flags` are each slot's own (its cookie proxy), by slot.
async fn start_chrome(msb: &Backend, w: &Workspace, flags: &[Vec<String>]) -> anyhow::Result<()> {
    msb.exec(
        &w.id.sandbox_name(),
        As::Root,
        &["sh", "-c", CHROME_TRUST_MSB_CA],
    )
    .await?;
    for (n, slot) in Slot::all(w).enumerate() {
        start_one_chrome(msb, w, &slot, flags.get(n).map_or(&[][..], Vec::as_slice)).await?;
    }
    Ok(())
}

async fn start_one_chrome(
    msb: &Backend,
    w: &Workspace,
    slot: &Slot,
    flags: &[String],
) -> anyhow::Result<()> {
    if session_alive(msb, &w.id.sandbox_name(), &slot.session).await {
        return Ok(());
    }
    let port = format!("--remote-debugging-port={}", slot.port);
    let profile = format!("--user-data-dir={}", slot.dir);
    let argv: Vec<String> = [
        "dine-guest",
        "session",
        "run",
        &slot.session,
        "--",
        "chromium",
        "--headless=new",
        "--no-sandbox",
        "--disable-gpu",
        "--disable-dev-shm-usage",
        "--no-first-run",
        // Cookies sealed with one fixed key, so a Chrome profile opens in
        // every sandbox (`crate::chrome_profile`).
        "--password-store=basic",
        "--remote-debugging-address=127.0.0.1",
        &port,
        &profile,
        "--window-size=1280,800",
    ]
    .iter()
    .map(|s| s.to_string())
    .chain(flags.iter().cloned())
    .chain(["about:blank".to_owned()])
    .collect();
    msb.exec_detached(&w.id.sandbox_name(), As::Agent, "/workspace", &argv)
        .await?;
    Ok(())
}

/// Every folder an agent can start in: each project, and /workspace itself,
/// where an agent starts when there are several projects or none.
fn trusted_dirs<'a>(names: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut dirs = vec!["/workspace".to_owned()];
    dirs.extend(names.into_iter().map(|n| format!("/workspace/{n}")));
    dirs
}

/// Marks those folders trusted in Claude Code's config, so it never
/// waits at its trust dialog.
async fn trust_projects<'a>(
    msb: &Backend,
    sandbox: &str,
    names: impl IntoIterator<Item = &'a str>,
) -> anyhow::Result<()> {
    let mut argv = vec!["dine-guest".to_owned(), "claude-trust".to_owned()];
    argv.extend(trusted_dirs(names));
    let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
    msb.exec(sandbox, As::Agent, &argv).await.map(drop)
}

/// Clones or initializes a project inside the guest, as the agent user, so
/// git runs in the sandbox with the sandbox's placeholder credentials.
pub(super) async fn prepare_project(
    msb: &Backend,
    sandbox: &str,
    p: &Project,
) -> anyhow::Result<()> {
    let path = format!("/workspace/{}", p.name);
    match &p.source {
        ProjectSource::Git { url, branch } => {
            let argv = crate::projects::clone_argv(url, branch.as_deref(), &path);
            let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
            msb.exec(sandbox, As::Agent, &argv).await?
        }
        ProjectSource::Empty { .. } => {
            msb.exec(sandbox, As::Agent, &["git", "init", "-q", &path])
                .await?
        }
    };
    Ok(())
}

fn new_project(existing: &[Project], source: ProjectSource) -> anyhow::Result<Project> {
    let name = match &source {
        ProjectSource::Git { url, branch } => {
            if let Some(b) = branch.as_deref().filter(|b| !valid_branch(b)) {
                anyhow::bail!("{b:?} is not a branch name git accepts");
            }
            project_name(url)?
        }
        ProjectSource::Empty { name } if valid_name(name) => name.clone(),
        ProjectSource::Empty { name } => anyhow::bail!("{name:?} is not a valid project name"),
    };
    if existing.iter().any(|p| p.name == name) {
        anyhow::bail!("a project named {name} already exists");
    }
    Ok(Project { name, source })
}

fn projects_names(projects: &[Project]) -> Vec<String> {
    projects.iter().map(|p| p.name.clone()).collect()
}

/// The project's folder exists and holds anything. Searched from
/// /workspace, which always exists, so a missing folder is an empty answer
/// and only a sandbox that cannot answer is an error.
async fn project_present(msb: &Backend, sandbox: &str, project: &str) -> anyhow::Result<bool> {
    let inside = format!("/workspace/{project}/*");
    let found = msb
        .exec(
            sandbox,
            As::Agent,
            &[
                "find",
                "/workspace",
                "-mindepth",
                "2",
                "-maxdepth",
                "2",
                "-path",
                &inside,
                "-print",
                "-quit",
            ],
        )
        .await?;
    Ok(!found.trim().is_empty())
}

/// One project: the agent starts inside it. Several: in /workspace, with all of them.
fn agent_cwd(projects: &[Project]) -> String {
    match projects {
        [one] => format!("/workspace/{}", one.name),
        _ => "/workspace".into(),
    }
}

/// What the guest shows of a terminal session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Seen {
    /// Its server answers: its program runs (or exited and says so).
    Alive,
    /// Its server is gone, but processes it started still run: the program
    /// lives on where nobody can attach. Never killed or started again.
    Orphaned,
    /// Nothing of it is left in the guest.
    Gone,
    /// The guest could not be asked (msb failed, timed out). Says nothing
    /// about the program, so nothing is done to it.
    Unknown,
}

/// Asks the guest what is left of `session`. Only the guest's own answer
/// counts: a failed or garbled exec is `Unknown`, never `Gone`.
pub(super) async fn session_seen(msb: &Backend, sandbox: &str, session: &str) -> Seen {
    const PROBE: &str = r#"# dine: session seen
if dine-guest session alive "$1"; then echo alive; exit 0; fi
for e in /proc/[0-9]*/environ; do
	[ "$e" = "/proc/$$/environ" ] && continue
	if tr '\0' '\n' <"$e" 2>/dev/null | grep -qx "DINE_SESSION=$1"; then echo orphaned; exit 0; fi
done
echo gone"#;
    let out = msb
        .exec_limited(
            sandbox,
            As::Agent,
            &["sh", "-c", PROBE, "sh", session],
            Some(std::time::Duration::from_secs(15)),
        )
        .await;
    match out.as_deref().map(str::trim) {
        Ok("alive") => Seen::Alive,
        Ok("orphaned") => Seen::Orphaned,
        Ok("gone") => Seen::Gone,
        Ok(other) => {
            tracing::warn!("{sandbox}: asking for session {session} printed {other:?}");
            Seen::Unknown
        }
        Err(e) => {
            tracing::warn!("{sandbox}: could not ask for session {session}: {e:#}");
            Seen::Unknown
        }
    }
}

/// A session that still answers is still running: starting it again would
/// hide the original where nobody can attach to it.
pub(super) async fn session_alive(msb: &Backend, sandbox: &str, session: &str) -> bool {
    session_seen(msb, sandbox, session).await == Seen::Alive
}

/// Frees an exited agent's `session` for a new launch: its server, which
/// serves the exit until ended, is ended; whatever a gone server left
/// running is ended, so two harnesses never share one conversation.
pub(super) async fn clear_session(
    msb: &Backend,
    sandbox: &str,
    session: &str,
) -> anyhow::Result<()> {
    let step = match session_seen(msb, sandbox, session).await {
        Seen::Alive => "end",
        Seen::Gone | Seen::Orphaned => "reap",
        Seen::Unknown => {
            anyhow::bail!("could not see what is left of its session; not starting it twice")
        }
    };
    msb.exec(
        sandbox,
        As::Agent,
        &["dine-guest", "session", step, session],
    )
    .await?;
    Ok(())
}

/// Why a resume was asked for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Resume {
    /// `Start`: only from Stopped or Failed.
    Start,
    /// dined restarted and the workspace should be running.
    Reconcile,
    /// Its VM went down on its own while dined ran.
    Crash,
    /// Something needs a paused sandbox (see `pause`). Only from paused,
    /// and nothing is typed into its agents: none was working.
    Wake,
    /// Paused for memory with work left (`pause::left_unfinished`), back
    /// once there is room. Only from paused; an agent cut off is offered
    /// to continue.
    Unfinished,
}

impl Resume {
    /// What happened, for the agents it cut off.
    fn said(self) -> Option<&'static str> {
        Some(match self {
            Resume::Start => "Your sandbox was stopped and started again",
            Resume::Reconcile => "Your sandbox went down with dine and was started again",
            Resume::Crash => {
                "Your sandbox stopped unexpectedly (it crashed or ran out of memory) and dine started it again"
            }
            Resume::Unfinished => {
                "Your sandbox was paused to free this machine's memory and dine started it again"
            }
            Resume::Wake => return None,
        })
    }
}

/// Why a writable mount of a git-holding folder is refused, and how to fix
/// it. Shown when a person adds such a mount; on a boot it is only logged,
/// because the mount is degraded to read-only rather than refused.
fn git_mount_reason(host: &str) -> String {
    format!(
        "{host} holds a git repository (or more than a million files and folders, too many to be sure it holds none); mount it read-only, or clone it inside the sandbox with `dine project add`. \
         An agent with write access could add git hooks or config that run on this machine the next time you use git there."
    )
}

/// Checks a mount a person is adding or changing (the `UpdatePolicy` path):
/// its host must exist, be a real directory and not dine's own state, and a
/// writable one must not already hold a git repository. Only this mount is
/// checked, never the sandbox's others: a pre-existing mount an agent has
/// since turned into a git repository must not block an unrelated change
/// (revoking a credential, a network rule), and the boot-time check
/// ([`boot_mounts`]) degrades such a mount instead of failing.
fn check_new_mount(host: &str, read_only: bool) -> anyhow::Result<()> {
    check_host_path(host)?;
    if !read_only && holds_git(std::path::Path::new(host)) {
        anyhow::bail!("{}", git_mount_reason(host));
    }
    Ok(())
}

/// Refuses the mount at `guest` in `p` when its host folder is, holds or
/// sits inside another mount's and either of the two is writable: the
/// read-only one would be writable through the other, and through the outer
/// one the agent could delete or replace the inner folder so that no boot
/// could mount it again.
fn check_overlap(p: &dine_proto::Policy, guest: &str) -> anyhow::Result<()> {
    let guest = guest.trim_end_matches('/');
    let Some(new) = p.mounts.iter().find(|m| m.guest == guest) else {
        return Ok(());
    };
    let host = std::path::Path::new(&new.host);
    for m in p.mounts.iter().filter(|m| m.guest != guest) {
        let other = std::path::Path::new(&m.host);
        if (host.starts_with(other) || other.starts_with(host)) && !(new.read_only && m.read_only) {
            anyhow::bail!(
                "{} overlaps {}, mounted at {}; a writable mount may not overlap another mount. Unmount one, or mount both read-only.",
                new.host,
                m.host,
                m.guest
            );
        }
    }
    Ok(())
}

/// Every mount checked again before a boot, because the agent may have
/// replaced a mounted path with a symlink since it was added. Returns the
/// hosts of the writable mounts that now hold a git repository, which
/// [`Daemon::degrade_git_mounts`] makes read-only rather than refuse, so an
/// agent that runs `git init` in a mount cannot leave the sandbox unable to
/// boot, stop or take any other change (its revoke, its restart) ever
/// again. Mounting
/// dine's own state is still refused outright: it can only happen through a
/// deliberate symlink swap, and booting with it mounted is never safe.
fn boot_mounts(p: &dine_proto::Policy) -> anyhow::Result<Vec<String>> {
    boot_mounts_with(
        p,
        std::env::var("DINE_WRITABLE_MOUNTS").as_deref() == Ok("1"),
    )
}

/// [`boot_mounts`], with whether this machine allows writable mounts
/// (`DINE_WRITABLE_MOUNTS=1`) given rather than read from the environment.
fn boot_mounts_with(p: &dine_proto::Policy, writable_allowed: bool) -> anyhow::Result<Vec<String>> {
    let mut degraded = Vec::new();
    for m in &p.mounts {
        check_host_path(&m.host)?;
        // Anything the agent writes there, the owner's own tools may act
        // on: a `.git` it makes runs commands from its config the next
        // time git runs anywhere under the folder, even from a shell
        // prompt. So it is the owner's choice for the machine, not a
        // default.
        if !m.read_only && !writable_allowed {
            anyhow::bail!(
                "{} would be mounted writable, and an agent that can write to a folder of yours can leave files your own tools run (a .git whose config runs a command the next time git runs there, even from your shell prompt). \
                 Mount it read-only (--ro), or let this machine's sandboxes write to host folders by starting dined with DINE_WRITABLE_MOUNTS=1.",
                m.host
            );
        }
        if !m.read_only && holds_git(std::path::Path::new(&m.host)) {
            degraded.push(m.host.clone());
        }
    }
    Ok(degraded)
}

/// A sentence for the owner when a boot degraded writable mounts to
/// read-only, or `None` when it degraded none. Added to the message a
/// resumed agent shows its owner, and logged.
fn degraded_note(degraded: &[String]) -> Option<String> {
    let (list, verb) = match degraded {
        [] => return None,
        [one] => (one.clone(), "holds"),
        many => (many.join(", "), "hold"),
    };
    Some(format!(
        "dine mounted {list} read-only because it now {verb} a git repository (or too many files to be sure it does not): an agent with write \
         access could plant git hooks or config that run on this machine. To make it writable \
         again, remove the repository and mount the folder again without --ro."
    ))
}

/// Whether `dir` may hold a git repository, at any depth: a `.git` entry
/// (a working tree's directory, a submodule's or worktree's gitfile, or a
/// link), or a `HEAD` beside `objects`, `refs` or `commondir` (a bare
/// repository, or one whose objects and refs git finds elsewhere through
/// `commondir`). Nothing is followed through a symbolic link. A tree with
/// more entries than it reads counts as holding one: an agent could pad a
/// folder to push a repository past any limit, so the scan fails closed.
fn holds_git(dir: &std::path::Path) -> bool {
    /// Entries (files and folders) the whole scan may read.
    const BUDGET: usize = 1_000_000;
    holds_git_within(dir, BUDGET)
}

/// [`holds_git`], reading at most `budget` entries.
fn holds_git_within(dir: &std::path::Path, mut budget: usize) -> bool {
    let has = |d: &std::path::Path, name: &str| std::fs::symlink_metadata(d.join(name)).is_ok();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(d) = dirs.pop() {
        if has(&d, ".git")
            || (has(&d, "HEAD") && ["objects", "refs", "commondir"].iter().any(|n| has(&d, n)))
        {
            return true;
        }
        let Ok(entries) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in entries.flatten() {
            if budget == 0 {
                return true;
            }
            budget -= 1;
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                dirs.push(e.path());
            }
        }
    }
    false
}

/// A host directory to mount must exist and must not hold dine's own state.
fn check_host_path(host: &str) -> anyhow::Result<()> {
    let real =
        std::fs::canonicalize(host).map_err(|e| anyhow::anyhow!("cannot mount {host}: {e}"))?;
    if !real.is_dir() {
        anyhow::bail!("{host} is not a directory");
    }
    if real.to_str() != Some(host) {
        anyhow::bail!("use the real path {} instead of {host}", real.display());
    }
    let state = crate::paths::Paths::from_env().data;
    let state = std::fs::canonicalize(&state).unwrap_or(state);
    if real.starts_with(&state) || state.starts_with(&real) {
        anyhow::bail!("{host} holds or contains dine's own state, which a sandbox must never see");
    }
    let real_or = |p: std::path::PathBuf| std::fs::canonicalize(&p).unwrap_or(p);
    let key = crate::state::KeySource::from_env(&state);
    let mut own: Vec<std::path::PathBuf> = vec![state.clone()];
    own.extend(key.file.parent().map(|d| real_or(d.to_path_buf())));
    own.extend(key.credentials_dir.map(real_or));
    own.push(real_or(crate::sandbox::Backend::msb_home()));
    own.push(real_or(crate::gvisor::store_dir()));
    let home =
        std::env::var_os("HOME").map_or_else(|| "/nonexistent".into(), std::path::PathBuf::from);
    let mut protected = crate::policy::Protected::for_home(&real_or(home.clone()), &own);
    // As given too, should the home be reached through a link.
    protected
        .secrets
        .extend(crate::policy::Protected::for_home(&home, &[]).secrets);
    if let Some(why) = crate::policy::host_mount_refusal(&real, &protected) {
        anyhow::bail!(why);
    }
    Ok(())
}

/// A new sandbox's `Workspace::born`.
fn born() -> String {
    let mut b = [0u8; 8];
    getrandom::fill(&mut b).expect("the OS has randomness");
    data_encoding::HEXLOWER.encode(&b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(name: &str) -> Project {
        Project {
            name: name.into(),
            source: ProjectSource::Git {
                url: format!("https://github.com/a/{name}"),
                branch: None,
            },
        }
    }

    /// Claude Code asks "do you trust this folder?" for any folder it starts
    /// in that is not marked trusted. With several projects (or none) the
    /// agent starts in /workspace itself, not in a project.
    #[test]
    fn every_folder_an_agent_starts_in_is_trusted() {
        let empty = ProjectSource::Empty { name: "n".into() };
        let sets = [
            vec![],
            vec![git("x")],
            vec![git("x"), git("y")],
            vec![Project {
                name: "n".into(),
                source: empty,
            }],
        ];
        for projects in sets {
            let trusted = trusted_dirs(projects.iter().map(|p| p.name.as_str()));
            let cwd = agent_cwd(&projects);
            assert!(
                trusted.contains(&cwd),
                "{cwd} not trusted for {} projects: {trusted:?}",
                projects.len()
            );
            for p in &projects {
                assert!(trusted.contains(&format!("/workspace/{}", p.name)));
            }
        }
    }

    /// A fresh, empty scratch directory, unique per call and process.
    fn scratch(tag: &str) -> std::path::PathBuf {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("dine-lc-{}-{tag}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn real(p: &std::path::Path) -> String {
        std::fs::canonicalize(p)
            .unwrap()
            .to_string_lossy()
            .into_owned()
    }

    /// `holds_git` catches a working tree (`.git` directory), a submodule or
    /// linked worktree (`.git` gitfile), a bare repository (`HEAD`,
    /// `objects`, `refs`), and a repository several levels down.
    #[test]
    fn holds_git_spots_working_trees_bare_repos_and_gitfiles() {
        let base = scratch("git");

        let plain = base.join("plain");
        std::fs::create_dir_all(plain.join("src/inner")).unwrap();
        assert!(!holds_git(&plain), "a plain folder holds no repository");

        let worktree = base.join("worktree");
        std::fs::create_dir_all(worktree.join(".git")).unwrap();
        assert!(holds_git(&worktree), "a .git directory is a working tree");

        let submodule = base.join("submodule");
        std::fs::create_dir_all(&submodule).unwrap();
        std::fs::write(submodule.join(".git"), "gitdir: ../.git/modules/x\n").unwrap();
        assert!(
            holds_git(&submodule),
            "a .git gitfile is still a repository"
        );

        let bare = base.join("bare.git");
        std::fs::create_dir_all(bare.join("objects")).unwrap();
        std::fs::create_dir_all(bare.join("refs")).unwrap();
        std::fs::write(bare.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        assert!(holds_git(&bare), "HEAD, objects and refs make a bare repo");

        let deep = base.join("deep");
        std::fs::create_dir_all(deep.join("a/b/c/repo/.git")).unwrap();
        assert!(holds_git(&deep), "a repository a few levels down is found");

        let _ = std::fs::remove_dir_all(&base);
    }

    /// An agent that wants a repository kept from `holds_git` cannot hide it
    /// deeper down, among more folders than the scan reads, or as a
    /// repository whose objects and refs live elsewhere (`commondir`, which
    /// git follows). A folder too big to look through whole counts as one
    /// that may hold a repository.
    #[test]
    fn holds_git_cannot_be_hidden_by_depth_breadth_or_commondir() {
        let base = scratch("hide");

        let deep = base.join("deep");
        std::fs::create_dir_all(deep.join("a/b/c/d/e/f/.git")).unwrap();
        assert!(holds_git(&deep), "a repository six levels down");

        let wide = base.join("wide");
        for i in 0..3000 {
            std::fs::create_dir_all(wide.join(format!("d{i:04}"))).unwrap();
        }
        std::fs::create_dir_all(wide.join("zzzz/.git")).unwrap();
        assert!(holds_git(&wide), "a repository beside 3000 folders");

        let common = base.join("common");
        std::fs::create_dir_all(common.join("x")).unwrap();
        std::fs::create_dir_all(common.join("y/objects")).unwrap();
        std::fs::create_dir_all(common.join("y/refs")).unwrap();
        std::fs::write(common.join("x/HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(common.join("x/commondir"), "../y\n").unwrap();
        assert!(holds_git(&common.join("x")), "HEAD and a commondir");

        let big = base.join("big");
        for i in 0..10 {
            std::fs::create_dir_all(big.join(format!("d{i}"))).unwrap();
        }
        assert!(!holds_git_within(&big, 100), "read whole: no repository");
        assert!(holds_git_within(&big, 5), "too big to read whole");

        let _ = std::fs::remove_dir_all(&base);
    }

    /// A boot degrades a writable mount that now holds a git repository to
    /// read-only instead of refusing it, and names it for the owner; a
    /// read-only mount and a plain folder are untouched.
    #[test]
    fn boot_mounts_degrade_a_writable_git_mount_to_read_only() {
        use dine_proto::{Mount, Policy};
        let base = scratch("boot");
        let repo = base.join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let plain = base.join("plain");
        std::fs::create_dir_all(&plain).unwrap();

        let mount = |dir: &std::path::Path, guest: &str, read_only| Mount {
            host: real(dir),
            guest: guest.into(),
            read_only,
        };
        let policy = Policy {
            mounts: vec![
                mount(&repo, "/mnt/repo", false),
                mount(&repo, "/mnt/repo-ro", true),
                mount(&plain, "/mnt/plain", false),
            ],
            ..Default::default()
        };

        let degraded = boot_mounts_with(&policy, true).unwrap();
        assert_eq!(degraded, vec![real(&repo)], "only the writable git mount");
        assert!(degraded_note(&degraded).is_some());

        // The same mount is refused outright when a person adds it.
        assert!(check_new_mount(&real(&repo), false).is_err());
        assert!(check_new_mount(&real(&repo), true).is_ok());
        assert!(check_new_mount(&real(&plain), false).is_ok());

        let _ = std::fs::remove_dir_all(&base);
    }
}
