//! The orchestrator (docs/design/orchestrator.md): one sandbox per owner on
//! the control plane, whose agent runs the owner's other agents, and the
//! chat the owner talks to it in. The chat is kept here, beside it
//! (`crate::chat`); the agent speaks with `dine say` and asks with
//! `dine ask`, through its sandbox's uplink (`daemon::delegate`).

use super::Daemon;
use crate::authz::Principal;
use crate::chat::Log;
use crate::model::Workspace;
use dine_proto::chat::{MAX_WAIT_MS, Orchestrator, Proposal, Speaker};
use dine_proto::delegate::Caller;
use dine_proto::{AgentSpec, Harness, ProjectSource, Response, SandboxState, WorkspaceId};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// What the orchestrator's agent is first told: its skill says the rest,
/// and every harness can read a file.
const FIRST_PROMPT: &str = "You are your owner's dine orchestrator: you run their other agents for them, and they talk to you only through the dine chat. Read ~/.agents/skills/dine-orchestrate/SKILL.md now and follow it for the whole session. Then greet them in one short sentence with `dine say`, and wait for their messages.";

/// Its size: it runs one agent and short `dine` commands.
const CPUS: u32 = 1;
const MEMORY_MIB: u32 = 2048;

/// How often the watch loop looks at the owner's sandboxes, and how often
/// it checks for an answer left in the terminal.
const LOOK_EVERY: Duration = Duration::from_secs(20);
const TICK: Duration = Duration::from_secs(5);

/// What the watch loop keeps per orchestrator, in memory.
#[derive(Default)]
struct Watch {
    last: Option<crate::orchestrate::Snapshot>,
    /// Events not told yet: one note waits at a time.
    pending: Vec<(dine_proto::AgentId, crate::orchestrate::Event, String)>,
    /// The note queued last, until it is typed in.
    queued: Option<u64>,
    /// The owner's message whose answer was last looked for.
    answered: Option<u64>,
}

/// The chats kept on this machine, one per orchestrator sandbox.
pub(super) struct Chats {
    dir: PathBuf,
    logs: Mutex<HashMap<WorkspaceId, Log>>,
    /// Bumped on every change, for long polls (`ChatGet`).
    changed: tokio::sync::watch::Sender<u64>,
    /// Held while one is started, so an owner never gets two.
    starting: Mutex<()>,
    watches: Mutex<HashMap<WorkspaceId, Watch>>,
}

impl Chats {
    pub(super) fn new(dir: PathBuf) -> Chats {
        Chats {
            dir,
            logs: Mutex::default(),
            changed: tokio::sync::watch::channel(0).0,
            starting: Mutex::default(),
            watches: Mutex::default(),
        }
    }

    fn path(&self, id: &WorkspaceId) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }

    /// Runs `f` on sandbox `id`'s chat, then keeps what it changed.
    fn with<T>(&self, id: &WorkspaceId, f: impl FnOnce(&mut Log) -> T) -> anyhow::Result<T> {
        let mut logs = self.logs.lock().unwrap();
        if !logs.contains_key(id) {
            logs.insert(id.clone(), Log::load(&self.path(id))?);
        }
        let log = logs.get_mut(id).expect("inserted");
        let before = log.rev();
        let out = f(log);
        if log.rev() != before {
            log.save(&self.path(id))?;
            self.changed.send_modify(|n| *n += 1);
        }
        Ok(out)
    }
}

/// The owner a principal's orchestrator belongs to: the signed-in person,
/// or nobody's (the fleet owner's) for the owner at the machine and devices.
fn owner_of(p: &Principal) -> Option<String> {
    p.email()
        .map(|e| dine_proto::profile::normalize_email(&e).unwrap_or(e))
}

/// One line for the orchestrator about a proposal.
fn describe(p: &Proposal) -> String {
    match p {
        Proposal::Remove { workspace } => format!("delete sandbox {workspace}"),
        Proposal::Grant {
            workspace,
            credential,
        } => format!("give sandbox {workspace} the credential {credential}"),
        Proposal::New { credentials, .. } => format!(
            "start an agent with the credentials {}",
            match credentials.is_empty() {
                true => "none".to_owned(),
                false => credentials.join(", "),
            }
        ),
        Proposal::Answer { agent, .. } => format!("type your answer into {agent}"),
        Proposal::Send { agent, .. } => format!("type your message into {agent}"),
    }
}

impl Daemon {
    /// The asker's orchestrator sandbox on this machine.
    fn orchestrator_of(&self, p: &Principal) -> Option<Workspace> {
        let owner = owner_of(p);
        self.workspaces
            .lock()
            .unwrap()
            .values()
            .find(|w| {
                w.orchestrator
                    && w.owner().map(|o| {
                        dine_proto::profile::normalize_email(o).unwrap_or_else(|_| o.to_owned())
                    }) == owner
            })
            .cloned()
    }

    fn orchestrator_info(&self, w: &Workspace) -> Option<Orchestrator> {
        let a = w.agents.first()?;
        let agent = w.agent_id(a);
        let activity = self.activity.lock().unwrap().get(&agent).cloned();
        Some(Orchestrator {
            agent,
            harness: a.harness.clone(),
            state: w.state,
            status: a.status,
            activity,
            credentials: w.policy.credentials.clone(),
        })
    }

    /// `ChatStart`: the asker's orchestrator, on this machine, the control
    /// plane, with the model sign-in the owner picked (`credential`) and no
    /// other credential.
    pub(super) async fn chat_start(
        self: &Arc<Self>,
        p: &Principal,
        harness: Harness,
        credential: Option<String>,
    ) -> anyhow::Result<Response> {
        anyhow::ensure!(
            self.is_control_plane(),
            "the orchestrator runs on the control plane: start it there"
        );
        anyhow::ensure!(
            harness.preset_id().is_some() || matches!(harness, Harness::Claude | Harness::Codex),
            "the orchestrator runs an agent preset (claude, codex, pi, ...), not a command line"
        );
        let known = self.known_credentials().await?;
        let credentials = sign_in_of(&harness, credential.as_deref(), &known, &self.scope_of(p))?;
        let _one = self.chats.starting.lock().unwrap();
        if let Some(w) = self.orchestrator_of(p) {
            anyhow::bail!("you already have an orchestrator: sandbox {}", w.id);
        }
        let (agent, notes) = self.new_workspace(
            vec![ProjectSource::Empty {
                name: "orchestrator".into(),
            }],
            AgentSpec {
                harness,
                prompt: Some(FIRST_PROMPT.into()),
            },
            Some(credentials),
            p,
            &known,
            super::lifecycle::Extras {
                // Exactly the account picked: never one chosen for the owner.
                sign_in: false,
                size: Some(dine_proto::schedule::Size {
                    cpus: Some(CPUS),
                    memory_mib: Some(MEMORY_MIB),
                }),
                // Its children may start none of their own.
                delegate: 1,
                orchestrator: true,
                ..Default::default()
            },
        )?;
        self.chats
            .with(&agent.workspace, |l| {
                l.post(
                    Speaker::Dine,
                    "Your orchestrator is starting.",
                    super::now_ms(),
                )
            })?
            .map_err(anyhow::Error::msg)?;
        tracing::info!("{}: orchestrator started", agent.workspace);
        Ok(Response::Created { agent, notes })
    }

    /// `ChatGet`: what changed after `after`, waiting up to `wait_ms` for
    /// something new: a message, a proposal's change, or the orchestrator's
    /// status or activity line.
    pub(super) async fn chat_get(
        &self,
        p: &Principal,
        after: u64,
        wait_ms: Option<u32>,
    ) -> anyhow::Result<Response> {
        let wait = Duration::from_millis(wait_ms.unwrap_or(0).min(MAX_WAIT_MS).into());
        let deadline = tokio::time::Instant::now() + wait;
        let mut changed = self.chats.changed.subscribe();
        let mut first: Option<Option<Orchestrator>> = None;
        loop {
            let w = self.orchestrator_of(p);
            let orchestrator = w.as_ref().and_then(|w| self.orchestrator_info(w));
            let (items, rev) = match &w {
                Some(w) => self.chats.with(&w.id, |l| {
                    // A client that remembers a newer chat (another one, since
                    // removed) gets all of this one.
                    let after = if after > l.rev() { 0 } else { after };
                    (l.since(after), l.rev())
                })?,
                None => (Vec::new(), 0),
            };
            let moved = first.as_ref().is_some_and(|f| *f != orchestrator);
            if !items.is_empty() || moved || tokio::time::Instant::now() >= deadline {
                return Ok(Response::Chat {
                    items,
                    rev,
                    orchestrator,
                });
            }
            first.get_or_insert(orchestrator);
            // Its status and activity line change without a chat change:
            // looked at again every second.
            let next = (tokio::time::Instant::now() + Duration::from_secs(1)).min(deadline);
            let _ = tokio::time::timeout_at(next, changed.changed()).await;
        }
    }

    /// `ChatSend`: the owner's message, queued for the orchestrator; its
    /// sandbox starts if it is not running.
    pub(super) async fn chat_send(
        self: &Arc<Self>,
        p: &Principal,
        text: &str,
    ) -> anyhow::Result<Response> {
        let w = self
            .orchestrator_of(p)
            .ok_or_else(|| anyhow::anyhow!("you have no orchestrator yet: start one first"))?;
        let a = w
            .agents
            .first()
            .ok_or_else(|| anyhow::anyhow!("the orchestrator has no agent"))?;
        let agent = w.agent_id(a);
        if a.stopped {
            anyhow::bail!(
                "your orchestrator's agent was stopped: start it again from its sandbox in the app"
            );
        }
        let from = p.email().unwrap_or_else(|| "owner".into());
        // Never typed into a prompt of its own: the owner answers that in its sandbox.
        self.queue_from(&agent, text, &from, true)?;
        self.chats
            .with(&w.id, |l| l.post(Speaker::Owner, text, super::now_ms()))?
            .map_err(anyhow::Error::msg)?;
        // Paused or stopped: started again in the background, and the
        // message goes in once it runs.
        if w.state != SandboxState::Running && w.state != SandboxState::Creating {
            let (d, id) = (self.clone(), w.id.clone());
            tokio::spawn(async move {
                let woke = match w.paused.is_some() {
                    true => d.wake(&id).await,
                    false => d.start(&id).await.map(drop),
                };
                if let Err(e) = woke {
                    tracing::warn!("{id}: starting the orchestrator for a message: {e:#}");
                    let _ = d.chats.with(&id, |l| {
                        l.post(
                            Speaker::Dine,
                            &format!("Your orchestrator could not start: {e:#}"),
                            super::now_ms(),
                        )
                    });
                }
            });
        }
        Ok(Response::Ok)
    }

    /// `ChatDecide`: the owner's answer to a proposal. An approval hands the
    /// proposal to the owner's app once, to send; the orchestrator hears of
    /// a decline now and of an approval with its outcome.
    pub(super) fn chat_decide(
        &self,
        p: &Principal,
        id: u64,
        approve: bool,
    ) -> anyhow::Result<Response> {
        let w = self
            .orchestrator_of(p)
            .ok_or_else(|| anyhow::anyhow!("you have no orchestrator"))?;
        let now = super::now_ms();
        let (decided, proposal) = self.chats.with(&w.id, |l| {
            let item = l.since(0).into_iter().find(|i| i.id == id);
            (l.decide(id, approve, now), item.and_then(|i| i.proposal))
        })?;
        let decided = decided.map_err(anyhow::Error::msg)?;
        if !approve && let Some(p) = &proposal {
            self.tell_orchestrator(
                &w,
                &format!(
                    "[dine] The owner declined your proposal {id} ({}). Do not do it another way.",
                    describe(p)
                ),
            );
        }
        Ok(Response::ChatProposal { proposal: decided })
    }

    /// `ChatOutcome`: what the owner's app got for an approved proposal.
    pub(super) fn chat_outcome(
        &self,
        p: &Principal,
        id: u64,
        ok: bool,
        text: &str,
    ) -> anyhow::Result<Response> {
        let w = self
            .orchestrator_of(p)
            .ok_or_else(|| anyhow::anyhow!("you have no orchestrator"))?;
        let now = super::now_ms();
        let (done, proposal) = self.chats.with(&w.id, |l| {
            let item = l.since(0).into_iter().find(|i| i.id == id);
            (l.outcome(id, ok, text, now), item.and_then(|i| i.proposal))
        })?;
        done.map_err(anyhow::Error::msg)?;
        if let Some(p) = &proposal {
            let how = match ok {
                true => "it was done".to_owned(),
                false => format!("it failed: {text}"),
            };
            self.tell_orchestrator(
                &w,
                &format!(
                    "[dine] The owner approved your proposal {id} ({}), and {how}",
                    describe(p)
                ),
            );
        }
        Ok(Response::Ok)
    }

    /// The watch loop (docs/design/orchestrator.md): tells each
    /// orchestrator here what changed among its owner's agents, and posts a
    /// turn's answer it left in its terminal instead of `dine say`.
    pub(super) async fn orchestrator_loop(self: Arc<Self>) {
        let looks = (LOOK_EVERY.as_millis() / TICK.as_millis()).max(1) as u64;
        let mut tick: u64 = 0;
        loop {
            tokio::time::sleep(TICK).await;
            tick += 1;
            if self.draining() {
                continue;
            }
            let here: Vec<Workspace> = self
                .workspaces
                .lock()
                .unwrap()
                .values()
                .filter(|w| w.orchestrator)
                .cloned()
                .collect();
            self.chats
                .watches
                .lock()
                .unwrap()
                .retain(|id, _| here.iter().any(|w| w.id == *id));
            for w in here {
                if tick.is_multiple_of(looks) {
                    self.look_for(&w).await;
                }
                self.tell_events(&w).await;
                self.answer_left(&w).await;
            }
        }
    }

    /// One look at every sandbox of `w`'s owner, kept with what changed.
    async fn look_for(self: &Arc<Self>, w: &Workspace) {
        let Some(caller) = self.caller_of(&w.id) else {
            return;
        };
        let list = self.fleet_delegates(&caller).await;
        let now = crate::orchestrate::Snapshot::of(&list, &w.id);
        let mut watches = self.chats.watches.lock().unwrap();
        let watch = watches.entry(w.id.clone()).or_default();
        let found = crate::orchestrate::events(watch.last.as_ref(), &now);
        watch.pending.extend(found);
        watch.last = Some(now);
    }

    /// Queues the waiting events as one note, once the last note went in;
    /// starts a paused orchestrator so it hears them.
    async fn tell_events(self: &Arc<Self>, w: &Workspace) {
        let Some(a) = w.agents.first() else { return };
        if a.stopped || matches!(a.status, dine_proto::AgentStatus::Exited { .. }) {
            return;
        }
        let agent = w.agent_id(a);
        let note = {
            let mut watches = self.chats.watches.lock().unwrap();
            let Some(watch) = watches.get_mut(&w.id) else {
                return;
            };
            let waiting = watch.queued.is_some_and(|id| {
                a.inbox
                    .iter()
                    .any(|m| m.id == id && m.delivered_ms.is_none())
            });
            if waiting || watch.pending.is_empty() {
                return;
            }
            let note = crate::orchestrate::note(&watch.pending);
            match self.queue_from(&agent, &note, "dine", true) {
                Ok(id) => {
                    watch.queued = Some(id);
                    watch.pending.clear();
                }
                Err(e) => {
                    tracing::debug!("{}: telling the orchestrator: {e:#}", w.id);
                    return;
                }
            }
            note
        };
        tracing::debug!(
            "{}: told the orchestrator {} lines",
            w.id,
            note.lines().count()
        );
        if w.paused.is_some()
            && let Err(e) = self.wake(&w.id).await
        {
            tracing::warn!("{}: starting the orchestrator for its events: {e:#}", w.id);
        }
    }

    /// When the orchestrator's turn ended without a `dine say` after the
    /// owner's last message, posts the answer its harness recorded, once.
    async fn answer_left(&self, w: &Workspace) {
        let Some(a) = w.agents.first() else { return };
        if a.status != dine_proto::AgentStatus::Idle {
            return;
        }
        let Ok(Some(owner)) = self.chats.with(&w.id, |l| match l.answer_due() {
            true => l
                .since(0)
                .into_iter()
                .rev()
                .find(|i| i.from == Speaker::Owner),
            false => None,
        }) else {
            return;
        };
        // Its message went in, and a turn ended after it.
        let took = a.inbox.iter().any(|m| {
            m.text == owner.text
                && m.delivered_ms.is_some()
                && a.turns
                    .ended
                    .is_some_and(|e| m.delivered_ms.is_some_and(|d| e > d))
        });
        if !took {
            return;
        }
        {
            let mut watches = self.chats.watches.lock().unwrap();
            let watch = watches.entry(w.id.clone()).or_default();
            if watch.answered == Some(owner.id) {
                return;
            }
            watch.answered = Some(owner.id);
        }
        let since = owner.at_ms.saturating_sub(60_000);
        let text = match self.answer_since(&w.agent_id(a), since).await {
            Ok(Some(t)) if !t.trim().is_empty() => t,
            _ => return,
        };
        let _ = self.chats.with(&w.id, |l| {
            l.post(Speaker::Orchestrator, &text, super::now_ms())
        });
    }

    /// Queues a note from dine for the orchestrator's agent.
    fn tell_orchestrator(&self, w: &Workspace, text: &str) {
        let Some(a) = w.agents.first() else { return };
        if let Err(e) = self.queue_from(&w.agent_id(a), text, "dine", true) {
            tracing::warn!("{}: telling the orchestrator: {e:#}", w.id);
        }
    }

    /// The orchestrator sandbox `caller` names, here.
    fn caller_chat(&self, caller: &Caller) -> anyhow::Result<Workspace> {
        self.get(&caller.workspace)
            .filter(|w| w.orchestrator)
            .ok_or_else(|| anyhow::anyhow!("only an orchestrator has a chat"))
    }

    /// `dine say`: the orchestrator's message in its chat.
    pub(super) fn chat_say(&self, caller: &Caller, text: &str) -> anyhow::Result<Response> {
        let w = self.caller_chat(caller)?;
        self.chats
            .with(&w.id, |l| {
                l.post(Speaker::Orchestrator, text, super::now_ms())
            })?
            .map_err(anyhow::Error::msg)?;
        Ok(Response::Ok)
    }

    /// `dine ask`: a proposal in the chat, for the owner to approve.
    /// The sandbox it names must be one the orchestrator reaches (its
    /// owner's, never another orchestrator); an answer goes only to an agent
    /// that waits for input, with its screen as dine reads it.
    pub(super) async fn chat_ask(
        self: &Arc<Self>,
        caller: &Caller,
        mut proposal: Proposal,
        why: &str,
    ) -> anyhow::Result<Response> {
        let w = self.caller_chat(caller)?;
        if let Some(ws) = proposal.workspace()
            && *ws != w.id
            && !self
                .fleet_delegates(caller)
                .await
                .iter()
                .any(|d| d.id == *ws)
        {
            anyhow::bail!("no sandbox {ws} of your owner");
        }
        if let Proposal::Answer { agent, screen, .. } = &mut proposal {
            let show = dine_proto::delegate::SandboxRequest::Show {
                agent: agent.clone(),
                lines: 30,
            };
            match Box::pin(self.sandbox_request(caller, show, true)).await? {
                Response::Screen { status, text, .. } => {
                    anyhow::ensure!(
                        status == dine_proto::AgentStatus::NeedsInput,
                        "{agent} does not wait for input now: send it a message with dine send instead"
                    );
                    *screen = text;
                }
                other => anyhow::bail!("unexpected reply {other:?}"),
            }
        }
        if let Proposal::Send {
            agent, credentials, ..
        } = &mut proposal
        {
            *credentials = self.powers_of(caller, agent).await?;
        }
        let id = self
            .chats
            .with(&w.id, |l| l.propose(proposal, why, &w.id, super::now_ms()))?
            .map_err(anyhow::Error::msg)?;
        Ok(Response::ChatAsked { id })
    }
}

impl Daemon {
    /// What the sandbox of `agent` holds beyond a model sign-in, read where
    /// it runs: here, or from that machine's own list.
    async fn powers_of(
        self: &Arc<Self>,
        caller: &Caller,
        agent: &dine_proto::AgentId,
    ) -> anyhow::Result<Vec<String>> {
        if let Some(w) = self.get(&agent.workspace) {
            return self.powers(&w);
        }
        let found = self
            .fleet_delegates(caller)
            .await
            .into_iter()
            .find(|d| d.id == agent.workspace)
            .ok_or_else(|| anyhow::anyhow!("no sandbox {} of your owner", agent.workspace))?;
        // Another machine lists every credential by name; the owner sees
        // them all, a model sign-in included.
        Ok(found.credentials)
    }
}

/// The credentials an orchestrator running `harness` starts with: the
/// account `picked`, which must be one of the asker's and sign that agent
/// in to its model; nothing when none was picked.
fn sign_in_of(
    harness: &Harness,
    picked: Option<&str>,
    known: &[crate::vault::Credential],
    scope: &crate::scope::Scope,
) -> anyhow::Result<Vec<String>> {
    let Some(name) = picked else {
        return Ok(Vec::new());
    };
    let c = known
        .iter()
        .find(|c| c.name == name && scope.sees(&c.name))
        .ok_or_else(|| anyhow::anyhow!("no credential named {name}"))?;
    let envs: Vec<&str> = harness
        .preset_id()
        .and_then(crate::presets::find)
        .map(crate::presets::sign_ins)
        .unwrap_or_default()
        .into_iter()
        .filter_map(crate::presets::credential)
        .map(|k| k.env)
        .collect();
    anyhow::ensure!(
        envs.contains(&c.env.as_str()),
        "{name} does not sign this agent in to its model: pick one of its own accounts"
    );
    anyhow::ensure!(
        !c.connection
            .as_ref()
            .is_some_and(crate::vault::Connection::reaches_chatgpt_apps),
        "{name} reaches more than the model (the apps connected to the ChatGPT account): pick a connection made without --apps"
    );
    Ok(vec![c.name.clone()])
}
