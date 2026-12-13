//! SSH logins for sandboxes, made here (`ssh_broker`). dined holds one
//! pipe into each running sandbox granted an SSH key (`dine-guest
//! ssh-relay`); each `ssh` there sends its arguments and input up it, and
//! gets only the remote command's output and exit code back. The grant is
//! checked when a login starts; taking a key away rebuilds the sandbox,
//! which ends this pipe and with it every login.

use super::Daemon;
use crate::authz::Principal;
use crate::sandbox::As;
use crate::ssh_broker::{Broker, Invocation, route};
use crate::vault::Credential;
use dine_proto::WorkspaceId;
use dine_proto::frame::FrameDecoder;
use dine_proto::ssh::{SshDown, SshUp, SshUse};
use dine_proto::{Request, Response};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

/// Logins one sandbox may have open at once.
const MAX_LOGINS: usize = 16;
/// The signature log, a control plane document.
const USES_DOC: &str = "ssh_uses";
const MAX_USES: usize = 5000;
const LIST_USES: usize = 500;

enum Input {
    Data(Vec<u8>),
    Eof,
    Close,
}

struct KillOnDrop(tokio::process::Child);
impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.start_kill();
    }
}

fn b64(b: &[u8]) -> String {
    data_encoding::BASE64.encode(b)
}

impl Daemon {
    /// The SSH key credentials sandbox `id` holds now.
    pub(super) fn ssh_keys_of(&self, id: &WorkspaceId) -> Vec<Credential> {
        let Some(w) = self.get(id) else {
            return Vec::new();
        };
        self.held_credentials(&w)
            .unwrap_or_default()
            .into_iter()
            .filter(|c| c.ssh.is_some() && w.policy.credentials.contains(&c.name))
            .collect()
    }

    /// Holds the SSH relay into a running sandbox that has SSH keys.
    pub(super) fn ensure_ssh_relay(self: &Arc<Self>, id: &WorkspaceId) {
        if self.ssh_keys_of(id).is_empty() {
            self.stop_ssh_relay(id);
            return;
        }
        let mut map = self.ssh_relays.lock().unwrap();
        if map.get(id).is_some_and(|t| !t.is_finished()) {
            return;
        }
        map.insert(id.clone(), tokio::spawn(self.clone().ssh_relay(id.clone())));
    }

    pub(super) fn stop_ssh_relay(&self, id: &WorkspaceId) {
        if let Some(t) = self.ssh_relays.lock().unwrap().remove(id) {
            t.abort();
        }
    }

    async fn ssh_relay(self: Arc<Self>, id: WorkspaceId) {
        while self.running(&id).is_ok() && !self.ssh_keys_of(&id).is_empty() {
            if let Err(e) = self.ssh_relay_once(&id).await {
                tracing::debug!("ssh relay into {id}: {e:#}");
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }

    async fn ssh_relay_once(self: &Arc<Self>, id: &WorkspaceId) -> anyhow::Result<()> {
        let w = self.running(id).map_err(anyhow::Error::msg)?;
        let mut child = KillOnDrop(
            self.msb_for(&w)?
                .exec_stream(&id.sandbox_name(), As::Agent, &["dine-guest", "ssh-relay"])
                .await?,
        );
        let mut stdin = child.0.stdin.take().expect("piped");
        let mut stdout = child.0.stdout.take().expect("piped");
        let (down, mut rx) = mpsc::channel::<SshDown>(64);
        let writer = tokio::spawn(async move {
            while let Some(d) = rx.recv().await {
                let f = dine_proto::frame::encode(&d);
                if stdin.write_all(&f).await.is_err() || stdin.flush().await.is_err() {
                    break;
                }
            }
        });
        let _writer = Abort(writer);
        let mut logins: HashMap<u32, mpsc::Sender<Input>> = HashMap::new();
        let mut tasks: Vec<Abort> = Vec::new();
        let mut dec = FrameDecoder::default();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = stdout.read(&mut buf).await?;
            if n == 0 {
                return Ok(());
            }
            dec.push(&buf[..n]);
            // The guest controls these bytes: a bad frame ends the pipe.
            while let Some(up) = dec.next_frame::<SshUp>()? {
                let conn = up.conn();
                match up {
                    SshUp::Open { args, .. } => {
                        logins.retain(|_, tx| !tx.is_closed());
                        if logins.len() >= MAX_LOGINS || logins.contains_key(&conn) {
                            let msg =
                                format!("ssh: this sandbox has {MAX_LOGINS} logins open already\n");
                            let _ = down
                                .send(SshDown::Stderr {
                                    conn,
                                    data: b64(msg.as_bytes()),
                                })
                                .await;
                            let _ = down.send(SshDown::Exit { conn, code: 255 }).await;
                            continue;
                        }
                        let (tx, rx) = mpsc::channel(64);
                        logins.insert(conn, tx);
                        let (d, ws, down) = (self.clone(), id.clone(), down.clone());
                        tasks.push(Abort(tokio::spawn(async move {
                            let code = match d.ssh_login(&ws, conn, args, rx, &down).await {
                                Ok(code) => code,
                                Err(e) => {
                                    let msg = format!("ssh: {e:#}\n");
                                    let _ = down
                                        .send(SshDown::Stderr {
                                            conn,
                                            data: b64(msg.as_bytes()),
                                        })
                                        .await;
                                    255
                                }
                            };
                            let _ = down.send(SshDown::Exit { conn, code }).await;
                        })));
                    }
                    SshUp::Stdin { data, .. } => {
                        if let Some(tx) = logins.get(&conn) {
                            let bytes = data_encoding::BASE64
                                .decode(data.as_bytes())
                                .unwrap_or_default();
                            let _ = tx.send(Input::Data(bytes)).await;
                        }
                    }
                    SshUp::Eof { .. } => {
                        if let Some(tx) = logins.get(&conn) {
                            let _ = tx.send(Input::Eof).await;
                        }
                    }
                    SshUp::Close { .. } => {
                        if let Some(tx) = logins.remove(&conn) {
                            let _ = tx.send(Input::Close).await;
                        }
                    }
                }
            }
        }
    }

    /// One login: routed to a granted key, its host's keys pinned on first
    /// use from this machine, then made and relayed. Returns its exit code.
    async fn ssh_login(
        self: &Arc<Self>,
        ws: &WorkspaceId,
        conn: u32,
        args: Vec<String>,
        mut input: mpsc::Receiver<Input>,
        down: &mpsc::Sender<SshDown>,
    ) -> anyhow::Result<i32> {
        let inv = Invocation::parse(&args).map_err(anyhow::Error::msg)?;
        let target = route(&inv, &self.ssh_keys_of(ws)).map_err(anyhow::Error::msg)?;
        let mut cred = self.ssh_key_held(ws, &target.credential)?;
        let pinned = |c: &Credential| {
            c.ssh.as_ref().is_some_and(|k| {
                k.known_hosts
                    .iter()
                    .any(|h| h.host == target.host && h.port == target.port)
            })
        };
        if !pinned(&cred) {
            let keys = crate::ssh_broker::scan(&target.host, target.port)
                .await
                .map_err(anyhow::Error::msg)?;
            let (name, host, port, from) = (
                cred.name.clone(),
                target.host.clone(),
                target.port,
                Some(self.name()),
            );
            // Another login may have pinned it meanwhile: the pinned key then
            // decides, as strict host key checking below does.
            if self.is_control_plane() {
                if let Err(e) = self.vault.pin(&name, &host, port, &keys, from) {
                    tracing::warn!("pinning {host}:{port} for {name}: {e}");
                }
            } else {
                let pin = dine_proto::Request::SshKeyPin {
                    name,
                    host,
                    port,
                    keys,
                    from,
                };
                if let Err(e) = self.ask_cp_ok(&pin).await {
                    tracing::warn!("pinning a host key on the control plane: {e:#}");
                }
            }
            if let Some(w) = self.get(ws) {
                self.hold_credentials(&w).await?;
            }
            cred = self.ssh_key_held(ws, &target.credential)?;
            tracing::info!(workspace = %ws, key = cred.name, host = target.host, port = target.port, "ssh host key pinned on first use");
        }
        let broker = Broker::new(self.data_dir.join("ssh"));
        let begun = std::time::Instant::now();
        let mut login = broker.start(&target, &cred, &inv).await?;
        let mut stdin = (!inv.no_stdin).then(|| login.stdin.take()).flatten();
        let _ = login.stdin.take();
        let out = pump(login.stdout.take(), conn, false, down.clone());
        let err = pump(login.stderr.take(), conn, true, down.clone());
        loop {
            tokio::select! {
                i = input.recv() => match i {
                    Some(Input::Data(b)) => {
                        if let Some(s) = stdin.as_mut()
                            && s.write_all(&b).await.is_err()
                        {
                            stdin = None;
                        }
                    }
                    Some(Input::Eof) => stdin = None,
                    Some(Input::Close) | None => {
                        login.kill();
                        break;
                    }
                },
                _ = login.exit() => break,
            }
        }
        drop(stdin);
        let _ = out.await;
        let _ = err.await;
        let ended = login.wait().await?;
        // The login dined made, in the network audit log too.
        let owner = self
            .get(ws)
            .and_then(|w| w.owner().map(str::to_owned))
            .unwrap_or_else(|| "owner".into());
        super::netaudit::log_ssh(
            ws,
            &owner,
            &target.host,
            target.port,
            &cred.name,
            begun.elapsed().as_millis() as u64,
            &ended.uses,
        );
        self.record_ssh_uses(ws, &ended.uses).await;
        Ok(ended.code)
    }

    /// Logs each signature asked for, and keeps it on the control plane.
    async fn record_ssh_uses(&self, ws: &WorkspaceId, uses: &[crate::ssh_agent::Use]) {
        let at_ms = super::now_ms();
        let machine = self.name();
        let uses: Vec<SshUse> = uses
            .iter()
            .map(|u| {
                match &u.refused {
                    None => tracing::info!(workspace = %ws, key = u.credential, host = ?u.host, port = ?u.port, user = ?u.user, "ssh signature made"),
                    Some(why) => tracing::warn!(workspace = %ws, key = u.credential, host = ?u.host, "ssh signature refused: {why}"),
                }
                SshUse {
                    at_ms,
                    key: u.credential.clone(),
                    workspace: ws.to_string(),
                    machine: machine.clone(),
                    user: u.user.clone(),
                    host: u.host.clone(),
                    port: u.port,
                    refused: u.refused.clone(),
                }
            })
            .collect();
        if uses.is_empty() {
            return;
        }
        let kept = match self.is_control_plane() {
            true => self.ssh_uses_record(uses).map(drop),
            false => self
                .ask_cp_ok(&Request::SshUsesRecord { uses })
                .await
                .map(drop),
        };
        if let Err(e) = kept {
            tracing::warn!("keeping {ws}'s SSH signatures on the control plane: {e:#}");
        }
    }

    /// On the control plane: adds `uses` to the signature log, which keeps
    /// the latest `MAX_USES` and moves with the control plane's documents.
    pub(super) fn ssh_uses_record(&self, uses: Vec<SshUse>) -> anyhow::Result<Response> {
        let db = self
            .db
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("only the control plane keeps SSH signatures"))?;
        let _one = self.ssh_log.lock().unwrap();
        let mut all: Vec<SshUse> = db.doc_get(USES_DOC)?.unwrap_or_default();
        all.extend(uses.into_iter().take(MAX_USES));
        let over = all.len().saturating_sub(MAX_USES);
        all.drain(..over);
        db.doc_put(USES_DOC, &all)?;
        Ok(Response::Ok)
    }

    /// The latest signatures `p` may see, newest first.
    pub(super) fn ssh_use_list(
        &self,
        key: Option<&str>,
        p: &Principal,
    ) -> anyhow::Result<Response> {
        let db = self
            .db
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("only the control plane keeps SSH signatures"))?;
        let scope = self.scope_of(p);
        let all: Vec<SshUse> = db.doc_get(USES_DOC)?.unwrap_or_default();
        let uses = all
            .into_iter()
            .rev()
            .filter(|u| scope.sees(&u.key) && key.is_none_or(|k| k == u.key))
            .take(LIST_USES)
            .collect();
        Ok(Response::SshUses { uses })
    }

    fn ssh_key_held(&self, ws: &WorkspaceId, name: &str) -> anyhow::Result<Credential> {
        self.ssh_keys_of(ws)
            .into_iter()
            .find(|c| c.name == name)
            .ok_or_else(|| anyhow::anyhow!("{name} is no longer granted to this sandbox"))
    }
}

/// Sends what `r` gives as the login's stdout or stderr, until it ends.
fn pump<R: tokio::io::AsyncRead + Unpin + Send + 'static>(
    r: Option<R>,
    conn: u32,
    err: bool,
    down: mpsc::Sender<SshDown>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let Some(mut r) = r else { return };
        let mut buf = vec![0u8; 32 * 1024];
        while let Ok(n) = r.read(&mut buf).await {
            if n == 0 {
                break;
            }
            let data = b64(&buf[..n]);
            let f = match err {
                false => SshDown::Stdout { conn, data },
                true => SshDown::Stderr { conn, data },
            };
            if down.send(f).await.is_err() {
                break;
            }
        }
    })
}

struct Abort(tokio::task::JoinHandle<()>);
impl Drop for Abort {
    fn drop(&mut self) {
        self.0.abort();
    }
}
