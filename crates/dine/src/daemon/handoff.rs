//! The LAN-open gateway's part in moving work between a sandbox and a
//! computer that has no dine (docs/work-handoff.md): it hands out the
//! one-time codes (`crate::handoff_auth`) and redeems them for the plain
//! HTTP endpoints (`crate::handoff_http`), always as the person the code
//! was made for, through the same request streams the app uses, so the
//! machine that holds the sandbox applies that person's rights itself.

use super::Daemon;
use crate::authz::Principal;
use crate::gateway::Route;
use crate::handoff_auth::{self, Approval, Ask, Codes, Grant, Limiter, Link, Poll, Started, Who};
use crate::lan_open::spawn_stream;
use crate::wire::{read_frame, write_frame};
use crate::work_pack;
use dine_proto::files::Attachment;
use dine_proto::{
    AgentId, AgentSpec, Harness, ProjectSource, Request, Response, Resume, SandboxState,
    WorkspaceId, WorkspaceInfo,
};
use sha2::{Digest, Sha256};
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};

/// How long a terminal waits for the sandbox it started, and how often it
/// is looked at meanwhile.
const FOLLOW_FOR: std::time::Duration = std::time::Duration::from_secs(30 * 60);
const FOLLOW_EVERY: std::time::Duration = std::time::Duration::from_millis(500);

/// An agent a terminal started (`handoff_finish`), to follow until its
/// sandbox runs (`follow_start`).
pub(crate) struct Starting {
    pub(crate) url: String,
    agent: AgentId,
    p: Principal,
    route: Route,
}

/// What the gateway keeps for it. Only used in LAN-open mode.
pub(crate) struct Handoff {
    pub(super) codes: Mutex<Codes>,
    /// Terminals starting a sign-in: 10 a minute each, 60 in all.
    starts: Mutex<Limiter>,
    /// Requests that name no live code or token: 20 a minute each, 200 in
    /// all, after which every such request is refused for the minute.
    misses: Mutex<Limiter>,
    /// Lookups and decisions naming no waiting terminal, per person: 10 a
    /// minute each, so nobody can try user codes until one fits.
    guesses: Mutex<Limiter<String>>,
    /// Devices asking to join (docs/pairing.md), from any key: 30 a minute in all.
    pub(super) pair_starts: Mutex<Limiter<()>>,
    /// Pair requests naming no live device code or invite: 20 a minute in all.
    pub(super) pair_misses: Mutex<Limiter<()>>,
    /// Requests that move bytes (a pack, an upload piece, starting the agent).
    pub(crate) busy: Arc<tokio::sync::Semaphore>,
    /// Every request on these paths at once, slow ones included.
    pub(crate) conns: Arc<tokio::sync::Semaphore>,
    /// Of those, per client.
    pub(crate) per_client: handoff_auth::PerClient,
}

impl Default for Handoff {
    fn default() -> Self {
        Handoff {
            codes: Mutex::default(),
            starts: Mutex::new(Limiter::new(10, 60, 60_000)),
            misses: Mutex::new(Limiter::new(20, 200, 60_000)),
            guesses: Mutex::new(Limiter::new(10, 100, 60_000)),
            pair_starts: Mutex::new(Limiter::new(30, 30, 60_000)),
            pair_misses: Mutex::new(Limiter::new(20, 20, 60_000)),
            busy: Arc::new(tokio::sync::Semaphore::new(4)),
            conns: Arc::new(tokio::sync::Semaphore::new(32)),
            per_client: handoff_auth::PerClient::new(6),
        }
    }
}

/// The most one upload may take on the gateway's disk.
pub const MAX_UPLOAD: u64 = 2 << 30;
/// The most all uploads waiting to be used may take there together.
pub const MAX_UPLOADS: u64 = 4 << 30;

/// Who a code acts for: the signed-in person, or with nobody listed,
/// whoever reaches the app. Other principals never come through the proxy.
fn who(p: &Principal) -> anyhow::Result<Who> {
    match p {
        Principal::User { email, .. } => Ok(Who::Person(email.clone())),
        Principal::LanOpen => Ok(Who::Anyone),
        _ => anyhow::bail!("this works only in the app opened through the sign-in proxy"),
    }
}

fn who_text(w: &Who) -> &str {
    match w {
        Who::Person(e) => e,
        Who::Anyone => "the app",
    }
}

impl Daemon {
    /// Slots for the requests that move work (a pack, an upload piece,
    /// starting the agent): more at once are answered 503.
    pub(crate) fn handoff_slots(&self) -> Arc<tokio::sync::Semaphore> {
        self.handoff.busy.clone()
    }

    /// Slots for every request on these paths, slow ones included: more at
    /// once are answered 503 and never reach the rest of dined.
    pub(crate) fn handoff_conns(&self) -> Arc<tokio::sync::Semaphore> {
        self.handoff.conns.clone()
    }

    /// A place for one more request from `from`, while it has fewer than 6.
    pub(crate) fn handoff_client_slot(&self, from: IpAddr) -> Option<handoff_auth::Held> {
        self.handoff.per_client.take(from)
    }

    fn handoff_on(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.gateway.is_some(),
            "this works only in the app opened through the sign-in proxy (LAN-open)"
        );
        Ok(())
    }

    /// What a link handed to a person starts with (`app::link_base`): one
    /// their device opens, not this machine's loopback address, when it can.
    pub(crate) fn link_base(&self) -> String {
        crate::app::link_base(self.app_url_given.as_deref(), self.lan_app.url().as_deref())
    }

    /// The app's origin (`DINE_APP_URL`'s), which every address handed out
    /// names: never the request's own Host.
    pub(crate) fn app_origin(&self) -> String {
        reqwest::Url::parse(&self.app_url)
            .map(|u| u.origin().ascii_serialization())
            .unwrap_or_else(|_| self.app_url.trim_end_matches('/').to_owned())
    }

    /// The machine `id` names, when it is one of the fleet.
    fn fleet_machine(&self, id: &str) -> anyhow::Result<Route> {
        let key = id
            .parse()
            .map_err(|_| anyhow::anyhow!("{id:?} is not a machine id"))?;
        self.lan_route(Some(key)).map_err(anyhow::Error::msg)
    }

    /// The rights `who` has now: a person removed since is refused.
    fn principal_for(self: &Arc<Self>, w: &Who) -> anyhow::Result<Principal> {
        match w {
            Who::Person(e) => self.listed_person(e),
            Who::Anyone => self.lan_principal(None, None),
        }
        .map_err(anyhow::Error::msg)
    }

    /// `PackLink`.
    pub(super) fn pack_link(
        &self,
        p: &Principal,
        machine: &str,
        workspace: &WorkspaceId,
        project: Option<String>,
    ) -> anyhow::Result<Response> {
        self.handoff_on()?;
        let w = who(p)?;
        self.fleet_machine(machine)?;
        let link = Link {
            who: w,
            machine: machine.to_owned(),
            workspace: workspace.to_string(),
            project,
        };
        let code = self
            .handoff
            .codes
            .lock()
            .unwrap()
            .link(link, super::now_ms())
            .map_err(anyhow::Error::msg)?;
        Ok(Response::PackLink {
            url: format!("{}/handoff/{code}", self.app_origin()),
            expires_secs: handoff_auth::LINK_TTL_MS / 1000,
        })
    }

    /// Counts a lookup or decision of `p`'s that named no waiting
    /// terminal; refuses once there were too many this minute.
    pub(super) fn guessed(&self, w: &Who) -> anyhow::Result<()> {
        let ok = self
            .handoff
            .guesses
            .lock()
            .unwrap()
            .allow(who_text(w).to_owned(), super::now_ms());
        anyhow::ensure!(ok, "too many codes that were not waiting: wait a minute");
        Ok(())
    }

    /// `DeviceLookup`.
    pub(super) fn device_lookup(&self, p: &Principal, user_code: &str) -> anyhow::Result<Response> {
        self.handoff_on()?;
        let asker = who(p)?;
        let found = self
            .handoff
            .codes
            .lock()
            .unwrap()
            .waiting(user_code, super::now_ms());
        let Some(w) = found else {
            self.guessed(&asker)?;
            anyhow::bail!(
                "no terminal is waiting with {user_code}: it may have expired or been decided"
            );
        };
        Ok(Response::DeviceRequest {
            user_code: w.user_code,
            folder: w.ask.folder,
            branch: w.ask.branch,
            prompt: w.ask.prompt,
            github: w.ask.github,
            from: w.from.to_string(),
            age_secs: w.age_ms / 1000,
            expires_secs: w.expires_in_ms / 1000,
        })
    }

    /// `DeviceDecide`.
    pub(super) fn device_decide(
        &self,
        p: &Principal,
        user_code: &str,
        approve: bool,
        machine: Option<String>,
        credentials: bool,
    ) -> anyhow::Result<Response> {
        self.handoff_on()?;
        let w = who(p)?;
        let decision = match approve {
            true => {
                let machine = machine.unwrap_or_else(|| self.identity.public().to_string());
                self.fleet_machine(&machine)?;
                Some(Approval {
                    who: w.clone(),
                    machine,
                    credentials,
                })
            }
            false => None,
        };
        let decided =
            self.handoff
                .codes
                .lock()
                .unwrap()
                .decide(user_code, decision, super::now_ms());
        if let Err(e) = decided {
            self.guessed(&w)?;
            anyhow::bail!(e);
        }
        tracing::info!(
            "handoff: {} {} a terminal",
            who_text(&w),
            if approve { "approved" } else { "denied" }
        );
        Ok(Response::Ok)
    }

    /// Who approved a terminal where, as the terminal shows it before it
    /// sends anything: "alice@example.com on box" (no comma: the script
    /// reads it out of the JSON with sed).
    pub(crate) fn approver_text(&self, a: &Approval) -> String {
        let machine = match a.machine.parse().ok().map(|k| self.lan_route(Some(k))) {
            Some(Ok(Route::Forward(m))) => m.name,
            _ => self.name(),
        };
        format!("{} on {machine}", who_text(&a.who))
    }

    /// Counts a request that named no live code from `from`: false once
    /// there have been too many.
    pub(crate) fn handoff_miss(&self, from: IpAddr) -> bool {
        self.handoff
            .misses
            .lock()
            .unwrap()
            .allow(from, super::now_ms())
    }

    pub(crate) fn link_alive(&self, code: &str) -> bool {
        self.handoff
            .codes
            .lock()
            .unwrap()
            .link_alive(code, super::now_ms())
    }

    /// Uses pack code `code` up and starts the pack's stream from the
    /// sandbox's machine, as the person it was made for: its size, the
    /// stream (the bytes come next), and a file name. None for no live code.
    pub(crate) async fn redeem_link(
        self: &Arc<Self>,
        code: &str,
        haves: Vec<String>,
        from: IpAddr,
    ) -> anyhow::Result<Option<(u64, DuplexStream, String)>> {
        let Some(link) = self
            .handoff
            .codes
            .lock()
            .unwrap()
            .take_link(code, super::now_ms())
        else {
            return Ok(None);
        };
        let p = self.principal_for(&link.who)?;
        let route = self.fleet_machine(&link.machine)?;
        let workspace: WorkspaceId = link.workspace.parse()?;
        tracing::info!(
            "handoff: {} of {} fetched for {} from {from}",
            link.project.as_deref().unwrap_or("the project"),
            link.workspace,
            who_text(&link.who)
        );
        let (mut ours, theirs) = tokio::io::duplex(256 * 1024);
        spawn_stream(self.clone(), Ok(p), Ok(route), theirs);
        let req = Request::WorkPackStream {
            workspace,
            project: link.project.clone(),
            haves,
            no_session: false,
        };
        write_frame(&mut ours, &req).await?;
        match read_frame(&mut ours).await? {
            Response::PackStream { size } => {
                let name = match &link.project {
                    Some(p) => format!("dine-resume-{}-{p}.sh", link.workspace),
                    None => format!("dine-resume-{}.sh", link.workspace),
                };
                Ok(Some((size, ours, name)))
            }
            Response::Error { message } => anyhow::bail!(message),
            other => anyhow::bail!("unexpected reply {other:?}"),
        }
    }

    /// A terminal starts signing in (`POST /handoff/device`).
    pub(crate) fn device_start(&self, ask: &Ask, from: IpAddr) -> anyhow::Result<Started> {
        let now = super::now_ms();
        anyhow::ensure!(
            self.handoff.starts.lock().unwrap().allow(from, now),
            "too many sign-ins from here: wait a minute"
        );
        let s = self
            .handoff
            .codes
            .lock()
            .unwrap()
            .start(ask, from, now)
            .map_err(anyhow::Error::msg)?;
        tracing::info!(
            "handoff: a terminal at {from} asks to bring {:?} ({})",
            ask.folder,
            ask.branch
        );
        Ok(s)
    }

    pub(crate) fn device_poll(&self, device_code: &str) -> Poll {
        self.handoff
            .codes
            .lock()
            .unwrap()
            .poll(device_code, super::now_ms())
    }

    pub(crate) fn upload_grant(&self, token: &str) -> Option<Grant> {
        self.handoff
            .codes
            .lock()
            .unwrap()
            .grant(token, super::now_ms())
    }

    /// Where the upload of access token `token` is kept until it is used:
    /// named by the token's hash, in a folder only dined may enter.
    pub(crate) fn upload_file(&self, token: &str) -> anyhow::Result<PathBuf> {
        use std::os::unix::fs::DirBuilderExt;
        let dir = self.data_dir.join("handoff");
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)?;
        let name = data_encoding::HEXLOWER.encode(&Sha256::digest(token.as_bytes()));
        Ok(dir.join(format!("{name}.upload")))
    }

    /// Drops uploads no token can use any more (older than a token lasts:
    /// a terminal that stopped half way, a dined that restarted), and says
    /// how much the rest take.
    pub(crate) fn sweep_uploads(&self) -> u64 {
        let Ok(entries) = std::fs::read_dir(self.data_dir.join("handoff")) else {
            return 0;
        };
        let ttl = std::time::Duration::from_millis(handoff_auth::TOKEN_TTL_MS);
        let mut kept = 0;
        for e in entries.flatten() {
            let Ok(meta) = e.metadata() else { continue };
            let old = meta
                .modified()
                .ok()
                .and_then(|m| m.elapsed().ok())
                .is_none_or(|age| age > ttl);
            match (old, meta.is_dir()) {
                (true, true) => drop(std::fs::remove_dir_all(e.path())),
                (true, false) => drop(std::fs::remove_file(e.path())),
                (false, _) => kept += meta.len(),
            }
        }
        kept
    }

    /// `POST /handoff/finish`: turns the upload of `token` into a pack,
    /// hands it to the machine the person approved, and starts the agent
    /// there as them. The token is used up. The agent's id and address.
    pub(crate) async fn handoff_finish(self: &Arc<Self>, token: &str) -> anyhow::Result<Starting> {
        // Spent first: a second finish, or an upload piece, finds no token.
        let grant = self
            .handoff
            .codes
            .lock()
            .unwrap()
            .spend(token, super::now_ms())
            .ok_or_else(|| anyhow::anyhow!("not signed in, or the sign-in expired"))?;
        let upload = self.upload_file(token)?;
        let parts = upload.with_extension("d");
        let made = self.make_handoff_pack(&upload, &parts).await;
        let _ = std::fs::remove_file(&upload);
        let started = match made {
            Ok((pack, project, session)) => {
                self.start_handoff(&grant, &pack, project, session).await
            }
            Err(e) => Err(e),
        };
        let _ = std::fs::remove_dir_all(&parts);
        let agent = started?;
        tracing::info!(
            "handoff: {:?} from {} started agent {agent} on {} for {}",
            grant.ask.folder,
            grant.from,
            grant.approval.machine,
            who_text(&grant.approval.who)
        );
        let url = format!("{}/a/{}/{agent}", self.app_origin(), grant.approval.machine);
        Ok(Starting {
            url,
            agent,
            p: self.principal_for(&grant.approval.who)?,
            route: self.fleet_machine(&grant.approval.machine)?,
        })
    }

    /// Follows the sandbox of an agent a terminal started, as the person
    /// who approved it: each step it reports as it starts and brings the
    /// work in, then `ok <url>` once it runs, or `error` lines saying why
    /// it did not. Ends early when `tx` is gone (the terminal left).
    pub(crate) async fn follow_start(
        self: &Arc<Self>,
        s: Starting,
        tx: tokio::sync::mpsc::Sender<String>,
    ) {
        let deadline = tokio::time::Instant::now() + FOLLOW_FOR;
        let mut said = String::new();
        let mut trouble: Option<String>;
        let end = loop {
            match self.workspace_as(&s).await {
                Ok(Some(w)) => {
                    trouble = None;
                    let detail = w.detail.as_deref().unwrap_or("");
                    let step = match w.state {
                        SandboxState::Running => break Ok(()),
                        SandboxState::Failed => break Err(detail.to_owned()),
                        SandboxState::Stopped => {
                            break Err("the sandbox stopped before the agent started".into());
                        }
                        SandboxState::Creating | SandboxState::Restarting if detail.is_empty() => {
                            "starting the sandbox"
                        }
                        SandboxState::Creating | SandboxState::Restarting => detail,
                    };
                    let step = handoff_auth::clip(step, 300, false);
                    if step != said {
                        if tx.send(step.clone()).await.is_err() {
                            return;
                        }
                        said = step;
                    }
                }
                Ok(None) => break Err("the sandbox was removed before the agent started".into()),
                // Kept, not final: the machine may be out of reach a moment.
                Err(e) => trouble = Some(format!("{e:#}")),
            }
            if tokio::time::Instant::now() >= deadline {
                break Err(format!(
                    "the sandbox had not started after {} minutes{}: see {}",
                    FOLLOW_FOR.as_secs() / 60,
                    trouble.map(|t| format!(" ({t})")).unwrap_or_default(),
                    s.url
                ));
            }
            tokio::time::sleep(FOLLOW_EVERY).await;
        };
        match end {
            Ok(()) => {
                let _ = tx.send(format!("ok {}", s.url)).await;
            }
            Err(why) => {
                let why = handoff_auth::clip(&why, 4000, true);
                let why = if why.trim().is_empty() {
                    "the sandbox failed".to_owned()
                } else {
                    why
                };
                for l in why.lines().filter(|l| !l.trim().is_empty()) {
                    if tx.send(format!("error {l}")).await.is_err() {
                        return;
                    }
                }
            }
        }
    }

    /// The started agent's sandbox as its machine shows it to the person.
    async fn workspace_as(self: &Arc<Self>, s: &Starting) -> anyhow::Result<Option<WorkspaceInfo>> {
        match self.ask_as(&s.p, &s.route, &Request::List).await? {
            Response::Workspaces { workspaces, .. } => {
                Ok(workspaces.into_iter().find(|w| w.id == s.agent.workspace))
            }
            other => anyhow::bail!("unexpected reply {other:?}"),
        }
    }

    /// One request to `route` as `p`, and its answer; an error answer is
    /// an error.
    async fn ask_as(
        self: &Arc<Self>,
        p: &Principal,
        route: &Route,
        req: &Request,
    ) -> anyhow::Result<Response> {
        let (mut ours, theirs) = tokio::io::duplex(64 * 1024);
        spawn_stream(self.clone(), Ok(p.clone()), Ok(route.clone()), theirs);
        write_frame(&mut ours, req).await?;
        match read_frame(&mut ours).await? {
            Response::Error { message } => anyhow::bail!(message),
            r => Ok(r),
        }
    }

    /// The pack a person's upload makes, in `parts`: its sessions scrubbed
    /// here as `dine handoff` scrubs them (the computer masked its own
    /// environment's values already). The pack's path, the project's
    /// name, and the session.
    async fn make_handoff_pack(
        &self,
        upload: &std::path::Path,
        parts: &std::path::Path,
    ) -> anyhow::Result<(PathBuf, String, Option<String>)> {
        let (upload, parts) = (upload.to_owned(), parts.to_owned());
        tokio::task::spawn_blocking(move || {
            let _ = std::fs::remove_dir_all(&parts);
            let u = work_pack::read_upload(&upload, &parts)?;
            let sessions = u
                .sessions
                .into_iter()
                .map(|(path, body)| {
                    let body = work_pack::session_file(&path, &body, &u.folder, &[]);
                    (path, body)
                })
                .collect();
            let out = parts.join("resume.sh");
            work_pack::Pack {
                label: "handoff".into(),
                project: u.project.clone(),
                origin: u.origin,
                bundle: u.bundle,
                sessions,
            }
            .write(&out)?;
            Ok((out, u.project, u.session))
        })
        .await?
    }

    /// Sends `pack` to the approved machine and starts the agent there.
    async fn start_handoff(
        self: &Arc<Self>,
        grant: &Grant,
        pack: &std::path::Path,
        project: String,
        session: Option<String>,
    ) -> anyhow::Result<AgentId> {
        let p = self.principal_for(&grant.approval.who)?;
        let route = self.fleet_machine(&grant.approval.machine)?;
        let (sha256, size) = {
            let pack = pack.to_owned();
            tokio::task::spawn_blocking(move || -> anyhow::Result<(String, u64)> {
                use std::io::Read;
                let mut f = std::fs::File::open(&pack)?;
                let mut h = Sha256::new();
                let (mut buf, mut size) = (vec![0u8; 1 << 20], 0u64);
                loop {
                    match f.read(&mut buf)? {
                        0 => break,
                        n => {
                            h.update(&buf[..n]);
                            size += n as u64;
                        }
                    }
                }
                Ok((data_encoding::HEXLOWER.encode(&h.finalize()), size))
            })
            .await??
        };
        // The pack, in one go.
        let (mut ours, theirs) = tokio::io::duplex(256 * 1024);
        spawn_stream(self.clone(), Ok(p.clone()), Ok(route.clone()), theirs);
        let req = Request::FileUploadStream {
            sha256: sha256.clone(),
            size,
        };
        write_frame(&mut ours, &req).await?;
        expect_ok(read_frame(&mut ours).await?)?;
        let mut f = tokio::fs::File::open(pack).await?;
        tokio::io::copy(&mut (&mut f).take(size), &mut ours).await?;
        ours.flush().await?;
        expect_ok(read_frame(&mut ours).await?)?;
        drop(ours);
        let req = Request::New {
            projects: vec![ProjectSource::Empty { name: project }],
            agent: AgentSpec {
                harness: Harness::Claude,
                prompt: grant.ask.prompt.clone(),
            },
            // The person's default credentials only when they ticked it;
            // its model sign-in always, or the agent cannot work.
            credentials: (!grant.approval.credentials).then(Vec::new),
            files: Vec::new(),
            network: None,
            delegate: 0,
            browser_profiles: Vec::new(),
            bare: None,
            tune: dine_proto::StartTune {
                resume: Some(Resume {
                    pack: Attachment {
                        name: "resume.sh".into(),
                        sha256,
                        size,
                    },
                    session,
                    from: Some(format!(
                        "a computer at {} ({}), approved by {} through {}",
                        grant.from,
                        grant.ask.folder,
                        who_text(&grant.approval.who),
                        self.name()
                    )),
                    // As approved, whatever the upload says.
                    github: grant.ask.github.clone(),
                }),
                sign_in: !grant.approval.credentials,
                ..Default::default()
            },
        };
        match self.ask_as(&p, &route, &req).await? {
            Response::Created { agent, .. } => Ok(agent),
            other => anyhow::bail!("unexpected reply {other:?}"),
        }
    }
}

fn expect_ok(r: Response) -> anyhow::Result<()> {
    match r {
        Response::Ok => Ok(()),
        Response::Error { message } => anyhow::bail!(message),
        other => anyhow::bail!("unexpected reply {other:?}"),
    }
}
