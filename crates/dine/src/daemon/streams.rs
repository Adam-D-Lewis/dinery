//! Long-lived streams into sandboxes: terminals, port tunnels, agent status
//! monitors and port polling. All of them run a command in the guest
//! through `msb exec --stream` and pump bytes with `pipe`.

use super::Daemon;
use super::activity::Feed;
use crate::client::Stream;
use crate::lan::LanGate;
use crate::sandbox::{As, VmState};
use crate::wire::write_frame;
use dine_proto::term::{TermDecoder, TermFrame};
use dine_proto::{AgentId, AgentStatus, AttachHello, Response, SandboxState, WorkspaceId};
use iroh::PublicKey;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::process::Child;
use tokio::sync::OwnedSemaphorePermit;
use tokio::task::AbortHandle;

/// An agent's activity line reaches clients at most this often.
const ACTIVITY_EVERY: Duration = Duration::from_secs(2);
/// A tunnel with no bytes either way for this long is closed.
const TUNNEL_IDLE: Duration = Duration::from_secs(300);
/// Tunnels open at once across all sandboxes. Each one is an msb process.
pub(super) const MAX_TUNNELS: usize = 256;

pub(super) struct LanListener {
    gate: Arc<LanGate>,
    addr: SocketAddr,
    task: AbortHandle,
}

/// How a pipe treats the client closing its sending side.
#[derive(Clone, Copy)]
enum ClientEof {
    /// Terminals: the client went away, so stop.
    Ends,
    /// Tunnels: the request is complete; keep relaying the reply.
    HalfCloses,
}

/// Copies bytes between a client stream and a guest process until either
/// side ends, or until `idle` passes without traffic. `up` sees each piece
/// the client sends.
async fn pipe(
    conn: impl Stream,
    mut child: Child,
    eof: ClientEof,
    idle: Option<Duration>,
    mut up_seen: impl FnMut(&[u8]),
) {
    let mut stdin = child.stdin.take().expect("piped");
    let mut stdout = child.stdout.take().expect("piped");
    let (mut r, mut w) = tokio::io::split(conn);
    let (mut up, mut down) = (vec![0u8; 32 * 1024], vec![0u8; 64 * 1024]);
    let mut client_open = true;
    loop {
        let timer = async {
            match idle {
                Some(d) => tokio::time::sleep(d).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            n = r.read(&mut up), if client_open => match n {
                Ok(n) if n > 0 => {
                    up_seen(&up[..n]);
                    if stdin.write_all(&up[..n]).await.is_err() {
                        break;
                    }
                }
                // A clean end of input: the request is complete.
                Ok(_) => match eof {
                    ClientEof::Ends => break,
                    ClientEof::HalfCloses => {
                        client_open = false;
                        let _ = stdin.shutdown().await;
                    }
                },
                // A reset: the client abandoned the stream.
                Err(_) => break,
            },
            n = stdout.read(&mut down) => match n {
                Ok(n) if n > 0 => {
                    if w.write_all(&down[..n]).await.is_err() {
                        break;
                    }
                }
                _ => break,
            },
            _ = timer => break,
        }
    }
    let _ = w.shutdown().await;
    let _ = child.kill().await;
}

/// The preset `agent` runs, if any.
fn preset_of(
    w: &crate::model::Workspace,
    agent: &AgentId,
) -> Option<&'static crate::presets::Preset> {
    w.agents
        .iter()
        .find(|a| a.index == agent.index)
        .and_then(|a| a.harness.preset_id())
        .and_then(crate::presets::find)
}

impl Daemon {
    pub(super) fn running(&self, id: &WorkspaceId) -> Result<crate::model::Workspace, String> {
        match self.get(id) {
            None => Err(format!("no workspace {id}")),
            Some(w) if w.state != SandboxState::Running => {
                Err(format!("{id} is not running ({:?})", w.state))
            }
            Some(w) => Ok(w),
        }
    }

    /// Pipes a client to an agent's terminal inside the sandbox.
    pub async fn attach(&self, mut conn: impl Stream, agent: AgentId) -> anyhow::Result<()> {
        let ready = self.running(&agent.workspace).and_then(|w| {
            match w.agents.iter().any(|a| a.index == agent.index) {
                true => Ok(w),
                false => Err(format!("no agent {agent}")),
            }
        });
        let w = match ready {
            Ok(w) => w,
            Err(message) => return write_frame(&mut conn, &Response::Error { message }).await,
        };
        let id = agent.to_string();
        let msb = self.msb_for(&w)?;
        let name = w.id.sandbox_name();
        // A session that is gone would open as an empty stream that ends at
        // once, and a terminal would retry it forever: say so instead.
        if !super::lifecycle::session_alive(&msb, &name, &id).await {
            let message = self.attach_failed(&w, &agent).await;
            return write_frame(&mut conn, &Response::Error { message }).await;
        }
        let child = msb
            .exec_stream(&name, As::Agent, &["dine-guest", "session", "attach", &id])
            .await?;
        write_frame(&mut conn, &Response::Ok).await?;
        // Keystrokes (data frames, not the hello or resizes) hold back
        // self-update while someone types (`crate::update::pace`).
        let mut frames = TermDecoder::default();
        pipe(conn, child, ClientEof::Ends, None, |b| {
            frames.push(b);
            let mut typed = false;
            while let Ok(Some(f)) = frames.next_frame() {
                typed |= matches!(f, TermFrame::Data(_));
            }
            if typed {
                self.note_input();
                self.touch(&agent.workspace);
            }
        })
        .await;
        Ok(())
    }

    /// The agent's terminal session does not answer: keeps the full story
    /// as the sandbox's failure log and says what dine does about it.
    async fn attach_failed(&self, w: &crate::model::Workspace, agent: &AgentId) -> String {
        let a = w.agents.iter().find(|a| a.index == agent.index);
        let (status, stopped) = a.map_or((None, false), |a| (Some(a.status), a.stopped));
        let ended = matches!(status, Some(AgentStatus::Exited { .. })) || stopped;
        let message = match ended {
            true => format!("Agent {agent} has no terminal session: its program is not running."),
            false => format!(
                "Agent {agent}'s terminal session is not running in the sandbox, though dine showed it {status:?}. dine's watchdog starts it again on its conversation; Retry once it is back."
            ),
        };
        let health = match self.health_of(w, &[agent.to_string()]).await {
            Ok(h) => serde_json::to_string(&h).unwrap_or_default(),
            Err(e) => format!("{e:#}"),
        };
        let e = anyhow::anyhow!(
            "{message}\n`dine-guest session alive {agent}` failed in the sandbox.\n`dine-guest health {agent}` said: {}",
            crate::model::clip(&health, 4000)
        );
        let name = w.id.sandbox_name();
        let context = self.msb.failure_context(&name, None).await;
        if let Err(err) = self.failures.record(&name, super::now_ms(), &e, context) {
            tracing::error!("{}: keeping the attach failure log: {err}", w.id);
        }
        format!("{message} Show full log says more.")
    }

    /// Pipes raw bytes between a client and a TCP port inside the sandbox.
    /// dined never parses them: the guest controls what comes back.
    pub async fn tunnel(
        &self,
        mut conn: impl Stream,
        workspace: WorkspaceId,
        port: u16,
    ) -> anyhow::Result<()> {
        let (_slot, child) = match self.open_tunnel(&workspace, port).await {
            Ok(t) => t,
            Err(message) => return write_frame(&mut conn, &Response::Error { message }).await,
        };
        write_frame(&mut conn, &Response::Ok).await?;
        pipe(
            conn,
            child,
            ClientEof::HalfCloses,
            Some(TUNNEL_IDLE),
            |_| {},
        )
        .await;
        Ok(())
    }

    /// A process in the guest connected to `port`, holding one tunnel slot.
    pub(super) async fn open_tunnel(
        &self,
        workspace: &WorkspaceId,
        port: u16,
    ) -> Result<(OwnedSemaphorePermit, Child), String> {
        let w = self.running(workspace)?;
        let Ok(slot) = self.tunnel_slots.clone().try_acquire_owned() else {
            return Err(format!(
                "more than {MAX_TUNNELS} tunnels are open; close some previews"
            ));
        };
        let port = port.to_string();
        let msb = self.msb_for(&w).map_err(|e| format!("{e:#}"))?;
        let child = msb
            .exec_stream(
                &workspace.sandbox_name(),
                As::Agent,
                &["dine-guest", "connect", &port],
            )
            .await
            .map_err(|e| e.to_string())?;
        Ok((slot, child))
    }

    /// A one-time link to `port` on this machine's private address. The
    /// listener for each sandbox port starts on first use and lives until
    /// the workspace is removed.
    pub(super) async fn lan_preview(
        self: &Arc<Self>,
        workspace: WorkspaceId,
        port: u16,
        issuer: Option<crate::lan::Issuer>,
    ) -> anyhow::Result<Response> {
        if let Some(link) = self.domain_preview(&workspace, port, issuer.clone()) {
            return link;
        }
        self.running(&workspace).map_err(anyhow::Error::msg)?;
        let Some(ip) = self.lan_addr else {
            anyhow::bail!(
                "{} has no private network address, so phones cannot reach it directly; previews need a preview domain (see docs/previews.md)",
                self.name()
            );
        };
        let key = (workspace.clone(), port);
        let found = self
            .lan
            .lock()
            .unwrap()
            .get(&key)
            .map(|l| (l.gate.clone(), l.addr));
        let (gate, addr) = match found {
            Some(found) => found,
            None => {
                let listener = TcpListener::bind((ip, 0)).await?;
                let addr = listener.local_addr()?;
                let gate = Arc::new(LanGate::new(addr.to_string()));
                let task =
                    tokio::spawn(self.clone().serve_lan(listener, gate.clone(), key.clone()));
                let mut lan = self.lan.lock().unwrap();
                let l = lan.entry(key).or_insert_with(|| LanListener {
                    gate,
                    addr,
                    task: task.abort_handle(),
                });
                // Another request won the race: keep its listener.
                if l.addr != addr {
                    task.abort();
                }
                (l.gate.clone(), l.addr)
            }
        };
        let token = gate.issue(issuer);
        Ok(Response::LanPreview {
            url: format!("http://{addr}/__dine/lan?t={token}"),
        })
    }

    async fn serve_lan(
        self: Arc<Self>,
        listener: TcpListener,
        gate: Arc<LanGate>,
        (workspace, port): (WorkspaceId, u16),
    ) {
        let Ok(here) = listener.local_addr() else {
            return;
        };
        loop {
            let (tcp, from) = match listener.accept().await {
                Ok(c) => c,
                Err(e) => {
                    crate::accept::after_error("a LAN preview", &e).await;
                    continue;
                }
            };
            // Never the internet, even routed to this private address.
            if !crate::exposure::answers(here.ip(), from.ip()) {
                continue;
            }
            let (d, workspace) = (self.clone(), workspace.clone());
            let connect = move || {
                let (d, workspace) = (d.clone(), workspace.clone());
                async move { d.sandbox_port(&workspace, port).await }
            };
            tokio::spawn(gate.clone().serve(tcp, connect));
        }
    }

    /// Stops the LAN preview listeners of a removed workspace.
    pub(super) fn close_lan(&self, id: &WorkspaceId) {
        if let Some(g) = self.preview_gate() {
            g.forget(id);
        }
        self.lan.lock().unwrap().retain(|(w, _), l| {
            let keep = w != id;
            if !keep {
                l.task.abort();
            }
            keep
        });
    }

    /// Ends LAN preview sessions opened by devices no longer in the fleet.
    pub(super) fn prune_lan(&self, allowed: impl Fn(&PublicKey) -> bool) {
        if let Some(g) = self.preview_gate() {
            g.keep_issuers(|i, _| match i {
                crate::lan::Issuer::Device(k) => allowed(k),
                crate::lan::Issuer::Person(_) => true,
            });
        }
        for l in self.lan.lock().unwrap().values() {
            l.gate.keep_issuers(|i| match i {
                crate::lan::Issuer::Device(k) => allowed(k),
                crate::lan::Issuer::Person(_) => true,
            });
        }
    }

    /// Ends LAN preview links and sessions made by people who may no
    /// longer see their sandbox (`may_preview`).
    pub(super) fn prune_lan_people(&self) {
        if let Some(g) = self.preview_gate() {
            g.keep_issuers(|i, workspace| match i {
                crate::lan::Issuer::Device(_) => true,
                crate::lan::Issuer::Person(e) => self.may_preview(e, workspace),
            });
        }
        for ((workspace, _), l) in self.lan.lock().unwrap().iter() {
            l.gate.keep_issuers(|i| match i {
                crate::lan::Issuer::Device(_) => true,
                crate::lan::Issuer::Person(e) => self.may_preview(e, workspace),
            });
        }
    }

    pub(super) fn start_monitors(self: &Arc<Self>, id: &WorkspaceId) {
        let Some(w) = self.get(id) else { return };
        let mut handles: Vec<AbortHandle> = w
            .agents
            .iter()
            .map(|a| tokio::spawn(self.clone().monitor(w.agent_id(a))).abort_handle())
            .collect();
        handles.push(tokio::spawn(self.clone().poll_ports(id.clone())).abort_handle());
        handles.push(tokio::spawn(self.clone().poll_branches(id.clone())).abort_handle());
        if !w.place.is_here() {
            handles.push(tokio::spawn(self.clone().sprite_watchdog(id.clone())).abort_handle());
        }
        self.ensure_uplink(id);
        self.ensure_ssh_relay(id);
        self.ensure_services(id);
        if let Some(old) = self.monitors.lock().unwrap().insert(id.clone(), handles) {
            old.iter().for_each(AbortHandle::abort);
        }
    }

    pub(super) fn stop_monitors(&self, id: &WorkspaceId) {
        self.stop_uplink(id);
        self.stop_ssh_relay(id);
        self.stop_services(id);
        if let Some(old) = self.monitors.lock().unwrap().remove(id) {
            old.iter().for_each(AbortHandle::abort);
        }
    }

    /// Watches one agent's status and activity line for as long as its
    /// sandbox runs. The activity feed outlives reconnects, so a guest that
    /// drops the stream cannot skip its interval.
    async fn monitor(self: Arc<Self>, agent: AgentId) {
        let mut feed = Feed::new(ACTIVITY_EVERY);
        // On a Sprite: when the watch last let go (`sprite_may_sleep`).
        let mut detached_ms: Option<u64> = None;
        while let Ok(w) = self.running(&agent.workspace) {
            if detached_ms.is_some_and(|t| self.sprite_may_sleep(&agent, t)) {
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
            if let Err(e) = self.watch_once(&agent, &mut feed).await {
                tracing::debug!("watching {agent}: {e:#}");
            }
            detached_ms = (!w.place.is_here()).then(super::now_ms);
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }

    async fn watch_once(self: &Arc<Self>, agent: &AgentId, feed: &mut Feed) -> anyhow::Result<()> {
        let w = self.running(&agent.workspace).map_err(anyhow::Error::msg)?;
        let id = agent.to_string();
        let mut child = self
            .msb_for(&w)?
            .exec_stream(
                &w.id.sandbox_name(),
                As::Agent,
                &["dine-guest", "session", "attach", &id],
            )
            .await?;
        let mut stdin = child.stdin.take().expect("piped");
        let mut stdout = child.stdout.take().expect("piped");
        // Proofs too: which prompts the program submitted (`on_took`).
        let hello = AttachHello {
            interactive: false,
            cols: 0,
            rows: 0,
            activity: true,
            proofs: true,
            from: None,
        };
        stdin.write_all(&TermFrame::Hello(hello).encode()).await?;
        let mut dec = TermDecoder::default();
        let mut buf = [0u8; 4096];
        loop {
            let due = async {
                match feed.due() {
                    Some(t) => tokio::time::sleep_until(t.into()).await,
                    None => std::future::pending().await,
                }
            };
            let n = tokio::select! {
                n = stdout.read(&mut buf) => n?,
                _ = due => {
                    if let Some(line) = feed.flush(Instant::now()) {
                        self.set_activity(agent, line);
                    }
                    continue;
                }
            };
            if n == 0 {
                return Ok(());
            }
            dec.push(&buf[..n]);
            while let Some(f) = dec.next_frame()? {
                let status = match f {
                    TermFrame::Status(s) => s,
                    TermFrame::Exit(code) => AgentStatus::Exited { code },
                    TermFrame::Activity(raw) => {
                        if let Some(line) = feed.offer(&raw, Instant::now()) {
                            self.set_activity(agent, line);
                        }
                        continue;
                    }
                    TermFrame::Took(t) => {
                        self.on_took(agent, &t);
                        continue;
                    }
                    // A session that keeps proofs takes `HooksOnly`: an
                    // agent whose hooks report its status works only when
                    // one says so, never on its output alone.
                    // And `PromptLog`: an agent with no prompt hook whose
                    // own file of the prompts it takes is its proof.
                    TermFrame::Proofs(level) if level >= dine_proto::term::PROOFS_LEVEL => {
                        let p = preset_of(&w, agent);
                        if p.is_some_and(|p| p.status == dine_proto::StatusMethod::Hooks) {
                            stdin.write_all(&TermFrame::HooksOnly.encode()).await?;
                        }
                        if let Some(kind) = p.and_then(|p| p.prompt_log()) {
                            stdin
                                .write_all(&TermFrame::PromptLog(kind.into()).encode())
                                .await?;
                        }
                        continue;
                    }
                    _ => continue,
                };
                self.set_agent_status(agent, status);
                // A Sprite sleeps once nothing holds it open: the watch lets
                // go when the turn is over and no one looks on.
                if !w.place.is_here() && !super::sprites::in_turn(status) && !self.attached(agent) {
                    let _ = child.kill().await;
                    return Ok(());
                }
            }
        }
    }

    /// What `agent`'s session says now, from one attach of its own: a
    /// session server tells a client its status on attach, then only
    /// changes, so a monitor attached all along may never hear it again.
    pub(super) async fn session_status(&self, agent: &AgentId) -> anyhow::Result<AgentStatus> {
        let w = self.running(&agent.workspace).map_err(anyhow::Error::msg)?;
        let mut child = self
            .msb_for(&w)?
            .exec_stream(
                &w.id.sandbox_name(),
                As::Agent,
                &["dine-guest", "session", "attach", &agent.to_string()],
            )
            .await?;
        let read = async {
            let mut stdin = child.stdin.take().expect("piped");
            let mut stdout = child.stdout.take().expect("piped");
            let hello = AttachHello {
                interactive: false,
                cols: 0,
                rows: 0,
                activity: false,
                proofs: false,
                from: None,
            };
            stdin.write_all(&TermFrame::Hello(hello).encode()).await?;
            let (mut dec, mut buf, mut status) = (TermDecoder::default(), [0u8; 4096], None);
            let mut first = None;
            loop {
                while let Some(f) = dec.next_frame()? {
                    match f {
                        TermFrame::Exit(code) => return Ok(AgentStatus::Exited { code }),
                        TermFrame::Status(s) => status = Some(s),
                        _ => {}
                    }
                }
                // An exit follows the status at once, in the same reply. The
                // wait counts from the first status, so a session that keeps
                // sending output or status still gets an answer.
                let until = match (status, first) {
                    (Some(_), Some(at)) => at + Duration::from_millis(300),
                    (Some(_), None) => {
                        let at = tokio::time::Instant::now();
                        first = Some(at);
                        at + Duration::from_millis(300)
                    }
                    (None, _) => tokio::time::Instant::now() + Duration::from_secs(5),
                };
                let n = match tokio::time::timeout_at(until, stdout.read(&mut buf)).await {
                    Ok(n) => n?,
                    Err(_) => 0,
                };
                if n == 0 {
                    return status.ok_or_else(|| anyhow::anyhow!("its session sent no status"));
                }
                dec.push(&buf[..n]);
            }
        };
        let status = read.await;
        let _ = child.kill().await;
        status
    }

    fn set_activity(&self, agent: &AgentId, line: String) {
        self.activity.lock().unwrap().insert(agent.clone(), line);
        self.touch(&agent.workspace);
        self.changed();
    }

    pub(super) fn set_agent_status(self: &Arc<Self>, agent: &AgentId, status: AgentStatus) {
        // Its session said it: dined sees its program again.
        self.set_unseen(agent, false);
        let Some(w) = self.get(&agent.workspace) else {
            return;
        };
        let Some((old, stopped)) = w
            .agents
            .iter()
            .find(|a| a.index == agent.index)
            .map(|a| (a.status, a.stopped))
        else {
            return;
        };
        if old == status {
            return;
        }
        let exited = matches!(status, AgentStatus::Exited { .. });
        // Its session says the program runs, though dine had it exited:
        // taken back as it is, and no longer waiting for someone.
        let back = !exited && matches!(old, AgentStatus::Exited { .. });
        // Every change is limited, an exit or a return from one too: the
        // guest can forge its session's frames, and each exit may restart
        // the agent and ring its owner's bell. Exits and returns have a
        // tighter limit of their own; a real exit past it is still seen by
        // the watchdog's look at the session.
        let now = std::time::Instant::now();
        let key = agent.to_string();
        if !self.status_limit.lock().unwrap().allow(&key, now)
            || ((exited || back) && !self.exit_limit.lock().unwrap().allow(&key, now))
        {
            return;
        }
        let since = super::now_ms();
        self.update(&agent.workspace, |w| {
            if let Some(a) = w.agents.iter_mut().find(|a| a.index == agent.index) {
                // A turn: working from idle or waiting, until idle or waiting
                // again. Working straight after a start is one only on the
                // prompt it was launched with; else it is drawing itself.
                let (was, rest) = (a.status, |s| {
                    matches!(s, AgentStatus::Idle | AgentStatus::NeedsInput)
                });
                let on_prompt = was == AgentStatus::Starting && a.turns.prompted;
                if (rest(was) || on_prompt) && status == AgentStatus::Working {
                    a.turns.started = Some(since);
                }
                if was == AgentStatus::Working && rest(status) && a.turns.started == a.since {
                    a.turns.ended = Some(since);
                }
                a.status = status;
                a.since = Some(since);
                // At work again: no longer cut short.
                if status == AgentStatus::Working {
                    a.turns.cut_short = None;
                }
                if back {
                    a.note = None;
                }
            }
        });
        self.touch(&agent.workspace);
        // An agent someone stopped needs no one's attention.
        if !stopped {
            self.maybe_notify(&w, agent, old, status, since);
        }
        if old == AgentStatus::Working && !exited {
            self.on_turn_end(&agent.workspace);
        }
        // What it left running decides whether its sandbox may be paused:
        // looked at now, not at the next watchdog pass.
        if status == AgentStatus::Idle {
            let d = self.clone();
            let id = agent.workspace.clone();
            tokio::spawn(async move {
                if let Some(w) = d.get(&id).filter(|w| w.state == SandboxState::Running) {
                    d.look_at_left(&w).await;
                }
            });
        }
        if let AgentStatus::Exited { code } = status {
            self.on_agent_exit(agent, code);
        }
        self.learn_on_status(&w, status);
    }

    /// Reads each project's checked-out branch every few seconds while the
    /// sandbox runs, and tells clients when one changes.
    async fn poll_branches(self: Arc<Self>, id: WorkspaceId) {
        while let Ok(w) = self.running(&id) {
            if !w.place.is_here() && !self.sprite_in_use(&w) {
                tokio::time::sleep(Duration::from_secs(4)).await;
                continue;
            }
            let Ok(msb) = self.msb_for(&w) else { return };
            let found = msb
                .exec_limited(
                    &id.sandbox_name(),
                    As::Agent,
                    &["dine-guest", "git", "branches"],
                    Some(Duration::from_secs(10)),
                )
                .await;
            if let Ok(out) = found {
                let b = crate::model::branches_from_guest(&out);
                let changed =
                    self.branches.lock().unwrap().insert(id.clone(), b.clone()) != Some(b);
                if changed {
                    self.changed();
                }
            }
            tokio::time::sleep(Duration::from_secs(4)).await;
        }
    }

    /// Lists listening ports every two seconds while the sandbox runs. The
    /// output comes from the guest, so it is parsed as untrusted JSON. If
    /// the VM stopped underneath dined, the workspace is marked stopped.
    async fn poll_ports(self: Arc<Self>, id: WorkspaceId) {
        while let Ok(w) = self.running(&id) {
            if !w.place.is_here() && !self.sprite_in_use(&w) {
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
            let Ok(msb) = self.msb_for(&w) else { return };
            let found = msb
                .exec_limited(
                    &id.sandbox_name(),
                    As::Agent,
                    &["dine-guest", "ports"],
                    Some(Duration::from_secs(10)),
                )
                .await;
            match found {
                Ok(out) => {
                    let ports = crate::model::ports_from_guest(&out);
                    let changed =
                        self.ports.lock().unwrap().insert(id.clone(), ports.clone()) != Some(ports);
                    if changed {
                        self.changed();
                    }
                }
                Err(_)
                    if msb
                        .state(&id.sandbox_name())
                        .await
                        .is_ok_and(|s| s != VmState::Running) =>
                {
                    self.on_vm_down(&id).await;
                    return;
                }
                Err(_) => {}
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }
}
