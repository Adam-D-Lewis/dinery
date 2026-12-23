//! Agents inside a sandbox start and talk to other dine agents with the
//! `dine` command there. dined holds one pipe open into each running
//! sandbox (`dine-guest uplink`); what comes up it is a `SandboxRequest`,
//! and the pipe it came up names the sandbox that asks. The sandbox holds
//! no key or token, and nothing it sends can name a request outside
//! `SandboxRequest`. Requests about sandboxes on other machines go there as
//! `FromSandbox`, which only a machine of the fleet may send.

use super::{Daemon, now_ms};
use crate::client::Client;
use crate::delegate::{
    admit, child_of, is_child, is_live, may_reach_as, may_run, may_send, trusted_from,
};
use crate::model::clip;
use crate::net;
use crate::sandbox::As;
use dine_proto::delegate::{Caller, Delegate, Down, MAX_SHOW_BYTES, Parent, SandboxRequest, Up};
use dine_proto::frame::FrameDecoder;
use dine_proto::{AgentId, AgentSpec, MachineInfo, ProjectSource, Request, Response, WorkspaceId};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Requests one sandbox may have in flight; more are answered "busy".
const MAX_IN_FLIGHT: usize = 8;
/// How long another machine may take to answer.
const MACHINE_TIMEOUT: Duration = Duration::from_secs(20);
/// The most terminal lines `Show` returns.
const MAX_SHOW_LINES: u32 = 2000;
/// The longest follow-up prompt.
const MAX_SEND: usize = 32 * 1024;

/// Kills the guest process when the uplink task ends or is aborted.
struct KillOnDrop(tokio::process::Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.start_kill();
    }
}

impl Daemon {
    /// Starts holding the uplink into a running sandbox, unless it is held.
    pub(super) fn ensure_uplink(self: &Arc<Self>, id: &WorkspaceId) {
        let mut map = self.uplinks.lock().unwrap();
        if map.get(id).is_some_and(|t| !t.is_finished()) {
            return;
        }
        map.insert(id.clone(), tokio::spawn(self.clone().uplink(id.clone())));
    }

    pub(super) fn stop_uplink(&self, id: &WorkspaceId) {
        if let Some(t) = self.uplinks.lock().unwrap().remove(id) {
            t.abort();
        }
        self.delegations.lock().unwrap().remove(id);
    }

    /// Keeps the uplink into a running sandbox open while it runs, so its
    /// agents can use `dine`.
    async fn uplink(self: Arc<Self>, id: WorkspaceId) {
        while self.running(&id).is_ok() {
            if let Err(e) = self.uplink_once(&id).await {
                tracing::debug!("uplink into {id}: {e:#}");
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }

    async fn uplink_once(self: &Arc<Self>, id: &WorkspaceId) -> anyhow::Result<()> {
        let w = self.running(id).map_err(anyhow::Error::msg)?;
        let mut child = KillOnDrop(
            self.msb_for(&w)?
                .exec_stream(&id.sandbox_name(), As::Agent, &["dine-guest", "uplink"])
                .await?,
        );
        let mut stdin = child.0.stdin.take().expect("piped");
        let mut stdout = child.0.stdout.take().expect("piped");
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Down>(MAX_IN_FLIGHT * 2);
        let writer = tokio::spawn(async move {
            while let Some(d) = rx.recv().await {
                let frame = dine_proto::frame::encode(&d);
                if stdin.write_all(&frame).await.is_err() || stdin.flush().await.is_err() {
                    break;
                }
            }
        });
        let _writer = AbortOnDrop(writer);
        let slots = Arc::new(tokio::sync::Semaphore::new(MAX_IN_FLIGHT));
        let mut dec = FrameDecoder::default();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = stdout.read(&mut buf).await?;
            if n == 0 {
                return Ok(());
            }
            dec.push(&buf[..n]);
            // The guest controls these bytes: a bad frame ends this pipe.
            while let Some(up) = dec.next_frame::<Up>()? {
                let Ok(slot) = slots.clone().try_acquire_owned() else {
                    let response = Response::Error {
                        message: format!(
                            "this sandbox has {MAX_IN_FLIGHT} dine requests in flight; try again"
                        ),
                    };
                    tx.send(Down {
                        id: up.id,
                        response,
                    })
                    .await?;
                    continue;
                };
                let (d, tx, ws) = (self.clone(), tx.clone(), id.clone());
                tokio::spawn(async move {
                    let response = match d.caller_of(&ws) {
                        Some(caller) => d.sandbox_request(&caller, up.request, true).await,
                        None => Err(anyhow::anyhow!("this sandbox is being removed")),
                    }
                    .unwrap_or_else(|e| Response::Error {
                        message: format!("{e:#}"),
                    });
                    let _ = tx
                        .send(Down {
                            id: up.id,
                            response,
                        })
                        .await;
                    drop(slot);
                });
            }
        }
    }

    /// Who the sandbox `id` on this machine is, as other machines are told.
    pub(super) fn caller_of(&self, id: &WorkspaceId) -> Option<Caller> {
        let w = self.get(id)?;
        Some(Caller {
            machine: self.identity.public().to_string(),
            workspace: w.id.clone(),
            depth: w.parent.as_ref().map_or(0, |p| p.depth),
            owner: w.owner().map(str::to_owned),
            delegate: if w.may_delegate() { w.delegate } else { 0 },
            orchestrator: w.orchestrator,
            limits: dine_proto::delegate::Limits {
                credentials: w.policy.credentials.clone(),
                network: w.policy.network.clone(),
                cpus: w.policy.cpus,
                memory_mib: w.policy.memory_mib,
                untrusted: w.untrusted(),
            },
        })
    }

    /// Answers a sandbox's request. `origin` is true on the sandbox's own
    /// machine, which may ask the others; a request that came from another
    /// machine is answered from this machine alone.
    pub(super) async fn sandbox_request(
        self: &Arc<Self>,
        caller: &Caller,
        req: SandboxRequest,
        origin: bool,
    ) -> anyhow::Result<Response> {
        // Checked on every request against the current setting, here and
        // on every other machine, so turning it off takes effect at once.
        admit(caller, &req).map_err(anyhow::Error::msg)?;
        if crate::delegate::changes(&req) {
            self.may_change(caller)?;
        }
        // A request about one sandbox goes where that sandbox runs.
        let target = match &req {
            SandboxRequest::AddAgent { workspace, .. } => Some(workspace.clone()),
            SandboxRequest::Show { agent, .. }
            | SandboxRequest::Send { agent, .. }
            | SandboxRequest::StopAgent { agent }
            | SandboxRequest::SetModel { agent, .. }
            | SandboxRequest::Interrupt { agent } => Some(agent.workspace.clone()),
            SandboxRequest::Pause { workspace }
            | SandboxRequest::Stop { workspace }
            | SandboxRequest::Start { workspace } => Some(workspace.clone()),
            SandboxRequest::Say { .. }
            | SandboxRequest::Ask { .. }
            | SandboxRequest::New { .. }
            | SandboxRequest::Models
            | SandboxRequest::List
            | SandboxRequest::Notify { .. }
            | SandboxRequest::ArtifactPublish { .. }
            | SandboxRequest::ArtifactBegin { .. }
            | SandboxRequest::ArtifactPiece { .. }
            | SandboxRequest::ArtifactFinish { .. }
            | SandboxRequest::ArtifactList
            | SandboxRequest::Call { .. }
            | SandboxRequest::CallGet { .. }
            | SandboxRequest::CallList
            | SandboxRequest::MailSend { .. }
            | SandboxRequest::ApprovalAsk { .. }
            | SandboxRequest::ApprovalGet { .. } => None,
        };
        // A custom agent that may not start agents is refused here, on the
        // machine its sandbox runs on, before anything is asked elsewhere.
        if origin
            && matches!(
                req,
                SandboxRequest::New { .. } | SandboxRequest::AddAgent { .. }
            )
            && self.get(&caller.workspace).is_some_and(|w| w.no_delegate)
        {
            anyhow::bail!(
                "this agent may not start other agents: its custom agent definition does not allow it"
            );
        }
        if let SandboxRequest::New { agent, .. } | SandboxRequest::AddAgent { agent, .. } = &req {
            may_run(caller, &agent.harness).map_err(anyhow::Error::msg)?;
        }
        if let Some(ws) = &target
            && !self.reachable_here(caller, ws)?
        {
            return self.elsewhere(caller, ws, req, origin).await;
        }
        if caller.orchestrator
            && let Some(w) = target.as_ref().and_then(|ws| self.get(ws))
        {
            self.orchestrator_may(caller, &w, &req)?;
        }
        // An orchestrator stops, pauses or starts any sandbox but its own.
        if let (Some(ws), true) = (&target, caller.orchestrator)
            && *ws == caller.workspace
            && matches!(
                req,
                SandboxRequest::Pause { .. }
                    | SandboxRequest::Stop { .. }
                    | SandboxRequest::Start { .. }
                    | SandboxRequest::StopAgent { .. }
            )
        {
            anyhow::bail!("that is your own sandbox: only the owner stops or pauses it");
        }
        // A paused sandbox starts again for it, and is not paused meanwhile;
        // not for a request that pauses, stops or starts it.
        let wakes = !matches!(
            req,
            SandboxRequest::Pause { .. }
                | SandboxRequest::Stop { .. }
                | SandboxRequest::Start { .. }
        );
        let _held = match &target {
            Some(ws) if wakes => Some(self.hold(ws, None).await?),
            _ => None,
        };
        match req {
            SandboxRequest::New {
                projects,
                agent,
                machine,
                from,
                model,
            } => {
                if !origin {
                    // The caller's machine counted its children; the depth
                    // is checked again here all the same.
                    child_of(caller, 0).map_err(anyhow::Error::msg)?;
                    return self.new_child(caller, projects, agent, from, model).await;
                }
                self.new_child_anywhere(caller, projects, agent, machine, from, model)
                    .await
            }
            SandboxRequest::Models => {
                let who = self
                    .acting_as(caller.owner.as_deref())
                    .map_err(anyhow::Error::msg)?;
                self.models(&who).await
            }
            SandboxRequest::SetModel { agent, model } => {
                let who = self
                    .acting_as(caller.owner.as_deref())
                    .map_err(anyhow::Error::msg)?;
                self.set_model(&who, &agent, &model, None).await
            }
            SandboxRequest::List => {
                let delegates = match origin {
                    true => self.fleet_delegates(caller).await,
                    false => self.local_delegates(caller),
                };
                Ok(Response::Delegates { delegates })
            }
            SandboxRequest::AddAgent { workspace, agent } => {
                self.add_agent(&workspace, agent, caller.owner.clone())
                    .await
            }
            SandboxRequest::Show { agent, lines } => self.show(&agent, lines).await,
            SandboxRequest::Send { agent, text } => self.send_text(caller, &agent, &text),
            SandboxRequest::Pause { workspace } => {
                self.pause(&workspace, dine_proto::PauseReason::Asked)
                    .await?;
                Ok(Response::Ok)
            }
            SandboxRequest::Stop { workspace } => self.stop(&workspace).await,
            SandboxRequest::Start { workspace } => {
                // A stopped child counts again once it runs.
                if origin && caller.orchestrator {
                    let child = |d: &Delegate| is_child(caller, d.parent.as_ref());
                    let all = self.fleet_delegates(caller).await;
                    if all.iter().any(|d| d.id == workspace && child(d)) {
                        let live = all.iter().filter(|d| child(d) && is_live(d.state)).count();
                        child_of(caller, live).map_err(anyhow::Error::msg)?;
                    }
                }
                self.start(&workspace).await
            }
            SandboxRequest::StopAgent { agent } => self.stop_agent(&agent).await,
            SandboxRequest::Interrupt { agent } => self.interrupt(&agent).await,
            // The chat is kept where the orchestrator runs.
            SandboxRequest::Say { .. } | SandboxRequest::Ask { .. } if !origin => {
                anyhow::bail!("the chat is kept on the orchestrator's own machine")
            }
            SandboxRequest::Say { text } => self.chat_say(caller, &text),
            SandboxRequest::Ask { proposal, why } => self.chat_ask(caller, proposal, &why).await,
            SandboxRequest::Notify {
                title,
                text,
                email,
                push,
                from,
            } => {
                // Only the sandbox's own machine hears it, from the pipe.
                if !origin {
                    anyhow::bail!("a message is sent from the sandbox's own machine");
                }
                let asked = crate::notify::message::Asked { email, push };
                self.agent_message(caller, title, text, asked, from).await
            }
            // Kept where the sandbox runs: another machine never takes one.
            SandboxRequest::ArtifactPublish { .. }
            | SandboxRequest::ArtifactBegin { .. }
            | SandboxRequest::ArtifactPiece { .. }
            | SandboxRequest::ArtifactFinish { .. }
            | SandboxRequest::ArtifactList
                if !origin =>
            {
                anyhow::bail!("a document is published from the sandbox's own machine")
            }
            SandboxRequest::ArtifactPublish {
                file,
                content,
                title,
                from,
            } => {
                let p = crate::artifacts::Publish {
                    file,
                    content,
                    title,
                };
                self.artifact_publish(caller, p, from)
            }
            SandboxRequest::ArtifactBegin {
                file,
                size,
                title,
                from,
                files,
            } => {
                let b = crate::artifacts::Begin {
                    file,
                    size,
                    title,
                    files,
                };
                self.artifact_begin(caller, b, from)
            }
            SandboxRequest::ArtifactPiece {
                upload,
                part,
                offset,
                data,
            } => self.artifact_piece(caller, &upload, part, offset, &data),
            SandboxRequest::ArtifactFinish { upload } => self.artifact_finish(caller, &upload),
            SandboxRequest::ArtifactList => Ok(self.sandbox_artifacts(caller)),
            // Kept, and dialled, where the sandbox runs.
            SandboxRequest::Call { .. }
            | SandboxRequest::CallGet { .. }
            | SandboxRequest::CallList
                if !origin =>
            {
                anyhow::bail!("a call is asked for from the sandbox's own machine")
            }
            SandboxRequest::Call { ask, from } => self.call_ask(caller, ask, from),
            SandboxRequest::CallGet { id } => self.sandbox_call(caller, &id),
            SandboxRequest::CallList => Ok(self.sandbox_calls(caller)),
            // Kept, and done, where the sandbox runs.
            SandboxRequest::MailSend { .. }
            | SandboxRequest::ApprovalAsk { .. }
            | SandboxRequest::ApprovalGet { .. }
                if !origin =>
            {
                anyhow::bail!("an email is asked for from the sandbox's own machine")
            }
            SandboxRequest::MailSend {
                mail,
                credential,
                from,
            } => self.mail_ask(caller, mail, credential, from).await,
            SandboxRequest::ApprovalAsk {
                action,
                credential,
                from,
            } => self.sandbox_ask(caller, action, credential, from).await,
            SandboxRequest::ApprovalGet { id } => self.sandbox_approval(caller, &id).await,
        }
    }

    /// Whether the person whose sandbox `caller` is may still start, stop
    /// or change anything: not once they are a viewer, or removed.
    fn may_change(&self, caller: &Caller) -> anyhow::Result<()> {
        self.may_start_as(caller.owner.as_deref())
            .map(drop)
            .map_err(anyhow::Error::msg)
    }

    /// Whether `ws` is on this machine (an error when it is, but the caller
    /// may not reach it).
    fn reachable_here(&self, caller: &Caller, ws: &WorkspaceId) -> anyhow::Result<bool> {
        let me = self.identity.public().to_string();
        let Some(w) = self.get(ws) else {
            return Ok(false);
        };
        match self.sandbox_reaches(caller, &me, &w) {
            true => Ok(true),
            // The same answer as for a sandbox that does not exist.
            false => anyhow::bail!("no agent {ws} that this sandbox started"),
        }
    }

    /// What an orchestrator may not do to sandbox `w` here, which it
    /// reaches (`delegate::orchestrator_may`).
    fn orchestrator_may(
        &self,
        caller: &Caller,
        w: &crate::model::Workspace,
        req: &SandboxRequest,
    ) -> anyhow::Result<()> {
        let reached = crate::delegate::Reached {
            mine: is_child(caller, w.parent.as_ref()),
            sprite: !w.place.is_here(),
            powers: self.powers(w)?,
        };
        crate::delegate::orchestrator_may(req, &reached).map_err(anyhow::Error::msg)
    }

    /// What sandbox `w` holds beyond a model sign-in, by name: credentials,
    /// Chrome profiles and folders of the host.
    pub(super) fn powers(&self, w: &crate::model::Workspace) -> anyhow::Result<Vec<String>> {
        let mut powers = crate::policy::powers(&w.policy.credentials, &self.held_credentials(w)?);
        powers.extend(
            w.chrome
                .iter()
                .map(|c| format!("the Chrome profile {}", c.name)),
        );
        powers.extend(
            w.policy
                .mounts
                .iter()
                .map(|m| format!("the host folder {}", m.host)),
        );
        Ok(powers)
    }

    /// Whether `caller` may reach sandbox `w` here: its children, or for
    /// an orchestrator, its owner's sandboxes, never another orchestrator.
    fn sandbox_reaches(&self, caller: &Caller, me: &str, w: &crate::model::Workspace) -> bool {
        let itself = w.id == caller.workspace && me == caller.machine;
        if w.orchestrator && !itself {
            return false;
        }
        // What an untrusted sandbox prints may be anyone's orders: the
        // orchestrator, which reaches every sandbox, never reads it.
        if caller.orchestrator && w.untrusted() && !itself {
            return false;
        }
        let users = self.profile().users;
        may_reach_as(caller, me, &w.id, w.parent.as_ref(), w.owner(), &users)
    }

    /// Passes a request about a sandbox on another machine to that machine.
    async fn elsewhere(
        self: &Arc<Self>,
        caller: &Caller,
        ws: &WorkspaceId,
        req: SandboxRequest,
        origin: bool,
    ) -> anyhow::Result<Response> {
        let missing = || anyhow::anyhow!("no agent {ws} that this sandbox started");
        if !origin {
            return Err(missing());
        }
        let found = self
            .fleet_delegates(caller)
            .await
            .into_iter()
            .find(|d| d.id == *ws)
            .ok_or_else(missing)?;
        let m = self.find_machine(&found.machine)?;
        self.ask_machine(&m, caller, req).await
    }

    /// A child sandbox on `machine`, or on the machine with the most free
    /// memory, once the depth and the number of live children allow it.
    async fn new_child_anywhere(
        self: &Arc<Self>,
        caller: &Caller,
        projects: Vec<ProjectSource>,
        agent: AgentSpec,
        machine: Option<String>,
        from: Option<String>,
        model: Option<String>,
    ) -> anyhow::Result<Response> {
        child_of(caller, 0).map_err(anyhow::Error::msg)?;
        // One new child at a time per sandbox, so two at once cannot both
        // squeeze under the limit.
        let turn = self
            .delegations
            .lock()
            .unwrap()
            .entry(caller.workspace.clone())
            .or_default()
            .clone();
        let _turn = turn.lock().await;
        let live = self
            .fleet_delegates(caller)
            .await
            .iter()
            // Its own children: an orchestrator lists others' too.
            .filter(|d| is_child(caller, d.parent.as_ref()) && is_live(d.state))
            .count();
        child_of(caller, live).map_err(anyhow::Error::msg)?;
        let me = self.identity.public().to_string();
        let target = match machine {
            Some(m) => self.find_machine(&m)?,
            None => self.roomiest_machine(),
        };
        if target.id == me {
            return self.new_child(caller, projects, agent, from, model).await;
        }
        let req = SandboxRequest::New {
            projects,
            agent,
            machine: None,
            from,
            model,
        };
        self.ask_machine(&target, caller, req).await
    }

    /// The fleet machine with the most free memory by the last reports,
    /// this one when none is fresh.
    fn roomiest_machine(&self) -> MachineInfo {
        let members = self.fleet.lock().unwrap().members();
        let rooms: std::collections::BTreeMap<_, _> = self
            .schedules
            .lock()
            .unwrap()
            .rooms
            .iter()
            .filter(|(id, _)| {
                id.parse::<iroh::PublicKey>()
                    .is_ok_and(|k| members.machines.contains_key(&k))
            })
            .map(|(id, r)| (id.clone(), r.clone()))
            .collect();
        dine_proto::schedule::pick_machine(&rooms, now_ms(), &[], &[])
            .and_then(|id| self.find_machine(&id).ok())
            .unwrap_or_else(|| self.machine_info())
    }

    /// Starts a child sandbox on this machine: the machine's default
    /// credentials that its parent holds too, the parent's network, no
    /// bigger than the parent (`delegate::child_policy`).
    async fn new_child(
        self: &Arc<Self>,
        caller: &Caller,
        projects: Vec<ProjectSource>,
        agent: AgentSpec,
        from: Option<String>,
        model: Option<String>,
    ) -> anyhow::Result<Response> {
        let child = child_of(caller, 0).map_err(anyhow::Error::msg)?;
        if let Some(m) = model.as_deref().filter(|m| !m.trim().is_empty()) {
            self.check_reachable(m.trim()).await?;
        }
        // The asking agent, when the sandbox says which and it is its own.
        let by = from
            .and_then(|f| f.parse::<AgentId>().ok())
            .filter(|a| a.workspace == caller.workspace)
            .unwrap_or(AgentId {
                workspace: caller.workspace.clone(),
                index: 0,
            });
        let parent = Parent {
            machine: caller.machine.clone(),
            agent: by,
            depth: child.depth,
        };
        let who = self
            .acting_as(caller.owner.as_deref())
            .map_err(anyhow::Error::msg)?;
        let known = self.known_credentials().await?;
        let (agent, notes) = self.new_workspace(
            projects,
            agent,
            None,
            &who,
            &known,
            super::lifecycle::Extras {
                child: Some(super::lifecycle::ChildOf {
                    parent,
                    limits: caller.limits.clone(),
                }),
                // Only what the parent's owner allowed below the parent.
                delegate: child.delegate,
                proof: Some(dine_proto::control::GrantProof::Delegated {
                    parent: caller.workspace.clone(),
                }),
                model: model.filter(|m| !m.trim().is_empty()),
                ..Default::default()
            },
        )?;
        tracing::info!("{} started {agent}", caller.workspace);
        Ok(Response::Created { agent, notes })
    }

    /// The caller itself, if it runs here, and its children on this machine.
    fn local_delegates(&self, caller: &Caller) -> Vec<Delegate> {
        let me = self.identity.public().to_string();
        let name = self.name();
        let parents: std::collections::HashMap<WorkspaceId, Option<Parent>> = self
            .workspaces
            .lock()
            .unwrap()
            .values()
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .filter(|w| self.sandbox_reaches(caller, &me, w))
            .map(|w| (w.id.clone(), w.parent.clone()))
            .collect();
        let seen = caller.orchestrator.then(|| self.seen());
        self.infos()
            .into_iter()
            .filter_map(|w| {
                let parent = parents.get(&w.id)?.clone();
                // The caller is no child of itself, whatever started it.
                let parent = parent.filter(|_| w.id != caller.workspace || me != caller.machine);
                // What an orchestrator needs to tell idle from unused.
                let left = seen.as_ref().map(|s| s.left_of(&w.id)).unwrap_or_default();
                let (paused, vitals, credentials) = match caller.orchestrator {
                    true => (w.paused, w.vitals, w.policy.credentials),
                    false => (None, None, Vec::new()),
                };
                Some(Delegate {
                    machine: me.clone(),
                    machine_name: name.clone(),
                    id: w.id,
                    name: w.name,
                    state: w.state,
                    detail: w.detail,
                    projects: w.projects,
                    agents: w.agents,
                    parent,
                    paused,
                    vitals,
                    left,
                    credentials,
                })
            })
            .collect()
    }

    /// The caller and its children on every machine that answers.
    pub(super) async fn fleet_delegates(self: &Arc<Self>, caller: &Caller) -> Vec<Delegate> {
        let mut all = self.local_delegates(caller);
        let me = self.identity.public();
        let others: Vec<MachineInfo> = self
            .fleet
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
            .collect();
        let mut asks = tokio::task::JoinSet::new();
        for m in others {
            let (d, caller) = (self.clone(), caller.clone());
            asks.spawn(async move {
                match d.ask_machine(&m, &caller, SandboxRequest::List).await {
                    Ok(Response::Delegates { delegates }) => delegates
                        .into_iter()
                        // Each machine speaks only for its own sandboxes.
                        .filter(|d| d.machine == m.id)
                        .collect(),
                    Ok(_) => Vec::new(),
                    Err(e) => {
                        tracing::debug!("listing children on {}: {e:#}", m.name);
                        Vec::new()
                    }
                }
            });
        }
        while let Some(found) = asks.join_next().await {
            all.extend(found.unwrap_or_default());
        }
        all
    }

    /// Sends a sandbox's request to another machine of the fleet.
    async fn ask_machine(
        &self,
        m: &MachineInfo,
        caller: &Caller,
        request: SandboxRequest,
    ) -> anyhow::Result<Response> {
        let req = Request::FromSandbox {
            caller: caller.clone(),
            request,
        };
        let asked = async {
            let conn = self.dial(m, net::FLEET_ALPN).await?;
            let resp = Client::from_stream(net::open_stream(&conn).await?)
                .request(&req)
                .await;
            conn.close(0u32.into(), b"done");
            resp
        };
        let resp = tokio::time::timeout(MACHINE_TIMEOUT, asked)
            .await
            .map_err(|_| anyhow::anyhow!("{} did not answer in time", m.name))?
            .map_err(|e| {
                anyhow::anyhow!(
                    "{} did not answer ({e:#}): it is offline, or its dine is too old for delegation",
                    m.name
                )
            })?;
        match resp {
            Response::Error { message } => anyhow::bail!(message),
            other => Ok(other),
        }
    }

    /// The other side of `ask_machine`: a request another machine sent for
    /// one of its sandboxes.
    pub(super) async fn from_sandbox(
        self: &Arc<Self>,
        caller: Caller,
        request: SandboxRequest,
        sender: Option<&iroh::PublicKey>,
    ) -> anyhow::Result<Response> {
        // A machine speaks only for sandboxes that run on it.
        if sender.map(|k| k.to_string()).as_deref() != Some(caller.machine.as_str()) {
            anyhow::bail!("a machine speaks only for its own sandboxes");
        }
        let cp = self.control_plane().map(|m| m.id);
        trusted_from(&caller, cp.as_deref()).map_err(anyhow::Error::msg)?;
        let caller = self.caller_as_recorded(caller)?;
        self.sandbox_request(&caller, request, false).await
    }

    /// On the control plane, another machine's sandbox `caller` as the
    /// grant ledger records it: whose it is and how many levels of agents
    /// it may start come from the ledger row the control plane made when
    /// the sandbox was granted, never from the machine's word. A sandbox
    /// the ledger does not know asks nothing here, so a compromised worker
    /// cannot start a sandbox with another person's credentials.
    fn caller_as_recorded(&self, mut caller: Caller) -> anyhow::Result<Caller> {
        if !self.is_control_plane() || caller.machine == self.identity.public().to_string() {
            return Ok(caller);
        }
        let row = self
            .grant_row(&caller.machine, &caller.workspace)?
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "the control plane knows of no sandbox {} on that machine that may start agents",
                    caller.workspace
                )
            })?;
        caller.owner = row.person;
        caller.delegate = row.delegate;
        // Its children hold no credential it does not hold itself.
        caller
            .limits
            .credentials
            .retain(|c| row.credentials.contains(c));
        Ok(caller)
    }

    /// The owner allows or forbids a sandbox's agents to start agents. It
    /// applies to the next request; on a running sandbox the guide comes or
    /// goes at once.
    pub(super) async fn set_delegate(
        self: &Arc<Self>,
        id: &WorkspaceId,
        level: u8,
    ) -> anyhow::Result<Response> {
        let w = self.require(id)?;
        if w.bare.is_some() && level > 0 {
            anyhow::bail!(dine_proto::bare::NO_DELEGATE);
        }
        crate::delegate::check_level(w.parent.as_ref().map_or(0, |p| p.depth), level)
            .map_err(anyhow::Error::msg)?;
        self.update(id, |w| w.delegate = level)
            .ok_or_else(|| anyhow::anyhow!("no workspace {id}"))?;
        if let Ok(w) = self.running(id) {
            let msb = self.msb_for(&w)?;
            self.write_guide(&msb, &w).await?;
        }
        Ok(Response::Ok)
    }

    /// The guides, as skills: the delegation guide where the owner allowed
    /// delegation (removed where they did not), the previews guide always.
    pub(super) async fn write_guide(
        &self,
        msb: &crate::sandbox::Backend,
        w: &crate::model::Workspace,
    ) -> anyhow::Result<()> {
        let mut argv = vec!["dine-guest", "guide"];
        // The previews guide names this sandbox's address under the
        // machine's preview domain, when it has one.
        let domain = self.preview_domain();
        let sandbox = w.id.as_str();
        if let Some(d) = &domain {
            argv.extend(["--sandbox", sandbox, "--preview-domain", d]);
        }
        if !w.may_delegate() {
            argv.push("--no-delegate");
        }
        if w.orchestrator {
            argv.push("--orchestrator");
        }
        // A bare sandbox tells its owner nothing unless that was granted.
        if w.bare.is_some_and(|b| !b.notify) {
            argv.push("--no-notify");
        }
        msb.exec(&w.id.sandbox_name(), As::Agent, &argv)
            .await
            .map(drop)
    }

    /// An agent's status and the last `lines` lines of its terminal.
    pub(super) async fn show(&self, agent: &AgentId, lines: u32) -> anyhow::Result<Response> {
        let w = self.require(&agent.workspace)?;
        let a = w
            .agents
            .iter()
            .find(|a| a.index == agent.index)
            .ok_or_else(|| anyhow::anyhow!("no agent {agent}"))?;
        let status = a.status;
        let stalled = a.stalled_since.and(a.stalled_why.clone());
        let text = match self.running(&agent.workspace) {
            Ok(w) => self.terminal_text(&w, agent).await.unwrap_or_default(),
            Err(_) => String::new(),
        };
        Ok(Response::Screen {
            status,
            text: tail(&text, lines.clamp(1, MAX_SHOW_LINES), MAX_SHOW_BYTES),
            stalled,
        })
    }

    /// Esc into `agent`'s terminal, on its owner's request: what they would
    /// press to stop a hung tool. Nothing else is typed.
    pub(super) async fn interrupt(&self, agent: &AgentId) -> anyhow::Result<Response> {
        let w = self.running(&agent.workspace).map_err(anyhow::Error::msg)?;
        let a = w
            .agents
            .iter()
            .find(|a| a.index == agent.index)
            .ok_or_else(|| anyhow::anyhow!("no agent {agent}"))?;
        if a.stopped || matches!(a.status, dine_proto::AgentStatus::Exited { .. }) {
            anyhow::bail!("{agent} has exited: there is nothing to interrupt");
        }
        tracing::info!("{agent}: interrupted (Esc) on request");
        self.press(&w, agent, &[b"\x1b"]).await?;
        Ok(Response::Ok)
    }

    /// Queues a follow-up prompt for an agent (`daemon::messages`): it is
    /// typed in once the agent is ready, also after a dined restart.
    fn send_text(&self, caller: &Caller, agent: &AgentId, text: &str) -> anyhow::Result<Response> {
        let from = match caller.orchestrator {
            true => format!("orchestrator in {}", caller.workspace),
            false => format!("agent in {}", caller.workspace),
        };
        if text.len() > MAX_SEND {
            anyhow::bail!("the text is longer than {MAX_SEND} bytes");
        }
        let w = self.require(&agent.workspace)?;
        let a = w
            .agents
            .iter()
            .find(|a| a.index == agent.index)
            .ok_or_else(|| anyhow::anyhow!("no agent {agent}"))?;
        if a.stopped || matches!(a.status, dine_proto::AgentStatus::Exited { .. }) {
            anyhow::bail!("{agent} has exited; start another with dine agent");
        }
        may_send(caller, a.status, &a.harness).map_err(anyhow::Error::msg)?;
        // An orchestrator's message goes in only while the agent is idle.
        self.queue_from(agent, text, &from, caller.orchestrator)?;
        Ok(Response::Ok)
    }
}

/// The last `lines` lines of `text`, at most `max` bytes of them.
fn tail(text: &str, lines: u32, max: usize) -> String {
    let all: Vec<&str> = text.trim_end().lines().collect();
    let start = all.len().saturating_sub(lines as usize);
    let joined = all[start..].join("\n");
    if joined.len() <= max {
        return joined;
    }
    let mut cut = joined.len() - max;
    while !joined.is_char_boundary(cut) {
        cut += 1;
    }
    clip(&joined[cut..], max)
}

/// Aborts a task when dropped.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}
