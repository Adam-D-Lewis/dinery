//! No crash loses an agent's work.
//!
//! - Checkpoints (see `crate::checkpoint`): every few minutes and at the
//!   end of every turn, each project's files are saved in the sandbox and
//!   copied to the host, with the agents' session files.
//! - An agent whose program crashes is started again on its own session
//!   and told what happened, a few times, then marked as needing someone.
//! - A sandbox whose VM goes down on its own (`poll_ports` notices) is
//!   started again the same way.
//!   One whose disk is gone is built again from its checkpoints.
//! - `Recover` does all of that on request; `RestoreCheckpoint` puts a
//!   project's files back; `FilesArchive` hands out the files even while
//!   the sandbox is down.

use super::Daemon;
use super::lifecycle::{Seen, cut_off, prepare_project, session_seen};
use crate::checkpoint::{self, Saved};
use crate::model::Workspace;
use crate::sandbox::{As, Backend, GUEST_HOME};
use crate::watchdog::Cause;
use data_encoding::BASE64;
use dine_proto::{
    AgentId, AgentStatus, CheckpointInfo, ProjectSource, Response, SandboxState, WorkspaceId,
};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;

/// How often a running sandbox's projects are saved.
const CHECKPOINT_EVERY: Duration = Duration::from_secs(5 * 60);
/// Automatic restarts within this long count toward `MAX_RESTARTS`.
const CRASH_WINDOW_MS: u64 = 30 * 60 * 1000;
/// Automatic restarts before dine stops and asks for someone.
const MAX_RESTARTS: usize = 3;
/// The wait before each automatic restart, in units of `backoff_unit`: a
/// crash that comes back at once gets more time before the next try.
const BACKOFF: [u32; MAX_RESTARTS] = [1, 10, 60];

/// One second, or `DINE_RECOVERY_BACKOFF_MS` (for tests).
fn backoff(tries: usize) -> Duration {
    let unit = std::env::var("DINE_RECOVERY_BACKOFF_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .map_or(Duration::from_secs(1), Duration::from_millis);
    unit * BACKOFF[tries.clamp(1, MAX_RESTARTS) - 1]
}
/// Why an agent's program is started again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Why {
    /// It exited with a code its session reported.
    Exited,
    /// The guest shows nothing left of its session and no exit: no crash.
    Lost,
}

/// The longest one guest step of a checkpoint may take (saving a project,
/// bundling it, packing the session files) before it is killed, so a
/// guest that hangs its own checkpoint (a git filter that never returns,
/// a `.git` that is a FIFO) holds up nothing else. Tests shorten it with
/// `DINE_CHECKPOINT_STEP_MS`.
fn checkpoint_step() -> Duration {
    std::env::var("DINE_CHECKPOINT_STEP_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .map_or(Duration::from_secs(5 * 60), Duration::from_millis)
}

/// The longest a copy out of the guest (a bundle, the session files, a
/// work pack) may take.
const TRANSFER_DEADLINE: Duration = Duration::from_secs(30 * 60);

/// The most a bundle, the session files or a download may take on the host.
const MAX_TRANSFER: u64 = 8 << 30;
/// Download pieces, like profile blobs.
const CHUNK: u64 = 512 * 1024;

impl Daemon {
    /// Saves every running sandbox's projects every `CHECKPOINT_EVERY`.
    pub(super) async fn checkpoint_loop(self: Arc<Self>) {
        loop {
            tokio::time::sleep(CHECKPOINT_EVERY).await;
            let ids: Vec<WorkspaceId> = self.workspaces.lock().unwrap().keys().cloned().collect();
            // Each on its own: one sandbox's slow or hung checkpoint holds
            // up no other's. One still under way is left to finish.
            for id in ids {
                let busy = self
                    .checkpointing
                    .lock()
                    .unwrap()
                    .get(&id)
                    .is_some_and(|t| t.try_lock().is_err());
                if busy {
                    continue;
                }
                let d = self.clone();
                tokio::spawn(async move {
                    if let Err(e) = d.checkpoint_now(&id).await {
                        tracing::warn!("checkpoint of {id}: {e:#}");
                    }
                });
            }
        }
    }

    /// Saves the sandbox's projects now, in it and on the host, and its
    /// agents' session files on the host. Does nothing unless it runs.
    pub(super) async fn checkpoint_now(&self, id: &WorkspaceId) -> anyhow::Result<()> {
        let turn = self
            .checkpointing
            .lock()
            .unwrap()
            .entry(id.clone())
            .or_default()
            .clone();
        let _turn = turn.lock().await;
        let Some(w) = self.get(id).filter(|w| w.state == SandboxState::Running) else {
            return Ok(());
        };
        let msb = self.msb_for(&w)?;
        let name = id.sandbox_name();
        let stamp = format!("{:013}", super::now_ms());
        for p in &w.projects {
            let dir = format!("/workspace/{}", p.name);
            let out = msb
                .exec_limited(
                    &name,
                    As::Agent,
                    &["sh", "-c", checkpoint::SAVE, "sh", &dir, &stamp],
                    Some(checkpoint_step()),
                )
                .await
                .map_err(|e| anyhow::anyhow!("saving {}: {e:#}", p.name))?;
            let reference = match checkpoint::parse_save(&out) {
                Saved::New(_) => format!("{}/{stamp}", checkpoint::REFS),
                // The host may lack it: it was taken before a failed copy
                // (a full disk). A bundle needs its ref, not only the commit.
                Saved::Same { commit, reference }
                    if self
                        .checkpoints
                        .latest(id, &p.name)
                        .is_none_or(|l| l.commit != commit) =>
                {
                    reference
                }
                Saved::Same { .. } | Saved::NotARepository => continue,
            };
            let basis = self
                .checkpoints
                .latest(id, &p.name)
                .map_or("-".to_owned(), |c| c.commit);
            let file = self.checkpoints.scratch(id, &format!("{}-in", p.name))?;
            let argv = [
                "sh",
                "-c",
                checkpoint::BUNDLE,
                "sh",
                &dir,
                &reference,
                &basis,
            ];
            let bundled =
                exec_to_file_within(&msb, &name, &argv, &file, MAX_TRANSFER, checkpoint_step())
                    .await;
            if bundled.is_err() {
                let _ = std::fs::remove_file(&file);
            }
            bundled?;
            let (store, project, f) = (self.checkpoints.clone(), p.name.clone(), file.clone());
            let id2 = id.clone();
            let taken = tokio::task::spawn_blocking(move || store.take(&id2, &project, &f)).await?;
            let _ = std::fs::remove_file(&file);
            taken?;
        }
        let file = self.checkpoints.scratch(id, "home")?;
        let packed = exec_to_file_within(
            &msb,
            &name,
            &["sh", "-c", checkpoint::HOME_STATE, "sh", GUEST_HOME],
            &file,
            MAX_TRANSFER,
            checkpoint_step(),
        )
        .await;
        if packed.is_err() {
            let _ = std::fs::remove_file(&file);
        }
        packed?;
        if std::fs::metadata(&file)?.len() > 0 {
            std::fs::rename(&file, self.checkpoints.home(id))?;
        } else {
            let _ = std::fs::remove_file(&file);
        }
        Ok(())
    }

    /// A turn ended: save what it did.
    pub(super) fn on_turn_end(self: &Arc<Self>, id: &WorkspaceId) {
        self.transcript_soon(id);
        let (d, id) = (self.clone(), id.clone());
        tokio::spawn(async move {
            if let Err(e) = d.checkpoint_now(&id).await {
                tracing::warn!("checkpoint of {id}: {e:#}");
            }
        });
    }

    /// An agent's program exited. A crash of an agent with a session to
    /// resume is restarted on that session, after a backoff, and told why
    /// (`watchdog::Cause`); after `MAX_RESTARTS` in `CRASH_WINDOW_MS` it
    /// needs someone, and its owner's bell says why.
    pub(super) fn on_agent_exit(self: &Arc<Self>, agent: &AgentId, code: i32) {
        let Some(w) = self.get(&agent.workspace) else {
            return;
        };
        let Some(a) = w.agents.iter().find(|a| a.index == agent.index) else {
            return;
        };
        let resumable = crate::harness::preset(&a.harness).ok().flatten().is_some();
        if code == 0 || a.stopped || !resumable || w.state != SandboxState::Running {
            self.exit_cause(agent, code);
            return;
        }
        let now = super::now_ms();
        let recent: Vec<u64> = a
            .crashes
            .iter()
            .copied()
            .filter(|t| now.saturating_sub(*t) < CRASH_WINDOW_MS)
            .chain([now])
            .collect();
        // Only the last few count, so the list never grows.
        let recent = recent[recent.len().saturating_sub(MAX_RESTARTS + 1)..].to_vec();
        let tries = recent.len();
        self.update(&agent.workspace, |w| {
            if let Some(a) = w.agents.iter_mut().find(|a| a.index == agent.index) {
                a.crashes = recent;
                a.stalled_since = None;
            }
        });
        let (d, agent) = (self.clone(), agent.clone());
        tokio::spawn(async move {
            // A kill for memory shows in the kernel's log: read it first, so
            // the agent is told the real reason.
            if code == 137 {
                d.scan_ooms(&agent.workspace, Some(agent.index)).await;
            }
            let cause = d.exit_cause(&agent, code);
            if tries > MAX_RESTARTS {
                let why = format!(
                    "It crashed {MAX_RESTARTS} times in 30 minutes (last: {}), so dine stopped restarting it.",
                    cause.short()
                );
                return d.give_up(&agent, &why, None);
            }
            tokio::time::sleep(backoff(tries)).await;
            if let Err(e) = d.restart_agent(&agent, &cause, Why::Exited).await {
                tracing::warn!("restarting {agent}: {e:#}");
                let why = format!(
                    "It stopped ({}) and dine could not start it again.",
                    cause.short()
                );
                d.give_up(&agent, &why, Some(format!("{e:#}")));
            }
        });
    }

    /// Leaves `agent` for someone: its note says why (and the `error`
    /// behind it, if any), and the bell rings with the reason first.
    fn give_up(&self, agent: &AgentId, why: &str, error: Option<String>) {
        let kept = "Its files and conversation are kept: Recover starts it again.";
        let note = match error {
            Some(e) => format!("{why} {kept} The error: {e}"),
            None => format!("{why} {kept}"),
        };
        // Already left for someone: said once.
        let said = self.get(&agent.workspace).is_some_and(|w| {
            w.agents
                .iter()
                .any(|a| a.index == agent.index && a.note.is_some())
        });
        if said {
            return;
        }
        self.update(&agent.workspace, |w| {
            if let Some(a) = w.agents.iter_mut().find(|a| a.index == agent.index) {
                a.note = Some(note.clone());
            }
        });
        self.changed();
        if let Some(w) = self.get(&agent.workspace) {
            self.agent_needs_you(
                &w,
                agent,
                &format!("{why} Recover starts it again."),
                "gave-up",
            );
        }
    }

    /// Starts a crashed agent again on its session, saving its work first,
    /// and tells it what happened once it waits.
    pub(super) async fn restart_agent(
        self: &Arc<Self>,
        agent: &AgentId,
        cause: &Cause,
        why: Why,
    ) -> anyhow::Result<()> {
        if let Err(e) = self.checkpoint_now(&agent.workspace).await {
            tracing::warn!("checkpoint before restarting {agent}: {e:#}");
        }
        // More memory first, under the machine's ceiling, so the same work
        // does not die the same way.
        if cause.oom() {
            self.auto_grow(&agent.workspace).await;
        }
        let lock = self.lock_for(&agent.workspace);
        let _held = lock.lock().await;
        let w = self.require(&agent.workspace)?;
        let Some(a) = w.agents.iter().find(|a| a.index == agent.index).cloned() else {
            return Ok(());
        };
        // Stopped, removed, or already back meanwhile.
        let exited = matches!(a.status, AgentStatus::Exited { .. });
        let wanted = match why {
            Why::Exited => exited,
            Why::Lost => !exited && a.unseen_since.is_some(),
        };
        if w.state != SandboxState::Running || a.stopped || !wanted {
            return Ok(());
        }
        let msb = self.msb_for(&w)?;
        let (name, session) = (agent.workspace.sandbox_name(), agent.to_string());
        match why {
            Why::Exited => super::lifecycle::clear_session(&msb, &name, &session).await?,
            Why::Lost => match session_seen(&msb, &name, &session).await {
                // Its server is gone: end whatever it left running, so two
                // harnesses never share one conversation.
                Seen::Gone => {
                    msb.exec(
                        &name,
                        As::Agent,
                        &["dine-guest", "session", "reap", &session],
                    )
                    .await?;
                }
                // Back, or running on where dine cannot reach it: never touched.
                Seen::Alive | Seen::Orphaned => return Ok(()),
                Seen::Unknown => {
                    anyhow::bail!(
                        "could not see what is left of its session; not starting it twice"
                    )
                }
            },
        }
        let started = super::now_ms();
        self.start_agent(&msb, &w, &a, a.launched).await?;
        self.update(&agent.workspace, |w| {
            if let Some(a) = w.agents.iter_mut().find(|a| a.index == agent.index) {
                a.started_again(started);
                a.stalled_since = None;
                a.unseen_since = None;
            }
        });
        self.start_monitors(&agent.workspace);
        self.count_recovery();
        let memory = cause
            .oom()
            .then(|| self.memory_told(&agent.workspace))
            .flatten();
        let said = cause.told(memory);
        // A plain command line would run the message as input: only harnesses hear it.
        if crate::harness::preset(&a.harness)?.is_some() {
            tokio::spawn(self.clone().nudge(agent.clone(), started, said));
        }
        Ok(())
    }

    /// The VM of a sandbox dined has running went down on its own (see
    /// `poll_ports`): starts it again, a few times, then waits for someone.
    pub(super) async fn on_vm_down(self: &Arc<Self>, id: &WorkspaceId) {
        // A stop, start, pause or creation under way holds its lock and
        // owns its VM: a stop has the VM down before the sandbox shows
        // stopped. Before, a sandbox its owner was stopping was taken for
        // one that went down on its own, and started again. A VM that
        // truly went down is seen on the next pass.
        let lock = self.lock_for(id);
        let Ok(_held) = lock.try_lock() else {
            return;
        };
        // Seen by `poll_ports` and the watchdog alike: once is enough.
        let Some(w) = self.get(id).filter(|w| w.state == SandboxState::Running) else {
            return;
        };
        // A pause stops it on purpose.
        if self.pausing(id) {
            return;
        }
        tracing::warn!("{id}: its VM stopped on its own");
        self.stop_monitors(id);
        let now = super::now_ms();
        let recent: Vec<u64> = w
            .crashes
            .iter()
            .copied()
            .filter(|t| now.saturating_sub(*t) < CRASH_WINDOW_MS)
            .chain([now])
            .collect();
        // Only the last few count, so the list never grows.
        let recent = recent[recent.len().saturating_sub(MAX_RESTARTS + 1)..].to_vec();
        let tries = recent.len();
        self.update(id, |w| w.crashes = recent);
        if tries > MAX_RESTARTS {
            let why = format!(
                "The sandbox went down {MAX_RESTARTS} times in 30 minutes, so dine stopped starting it. Recover starts it again; its files can be downloaded meanwhile."
            );
            // Failing announces it.
            self.fail(id, &anyhow::anyhow!(why)).await;
            return;
        }
        // Its VM is down: it holds nothing until admission takes its boot.
        self.unadmitted.lock().unwrap().insert(id.clone());
        self.set_state(
            id,
            SandboxState::Restarting,
            Some("the sandbox stopped unexpectedly; starting it again".into()),
        );
        let (d, id) = (self.clone(), id.clone());
        tokio::spawn(async move {
            tokio::time::sleep(backoff(tries)).await;
            d.resume(id, super::lifecycle::Resume::Crash).await;
        });
    }

    /// `Recover`: brings a sandbox back, or the crashed agents in it, and
    /// forgets their crashes.
    pub(super) async fn recover(self: &Arc<Self>, id: &WorkspaceId) -> anyhow::Result<Response> {
        self.accepting()?;
        let w = self.require(id)?;
        self.update(id, |w| {
            w.crashes.clear();
            for a in &mut w.agents {
                a.crashes.clear();
                a.note = None;
            }
        });
        match w.state {
            // A VM that will not boot is left as it is, never replaced:
            // its files stay downloadable from the checkpoints.
            SandboxState::Stopped | SandboxState::Failed => self.start(id).await,
            SandboxState::Running => {
                for a in w.agents.iter().filter(|a| {
                    !a.stopped && matches!(a.status, AgentStatus::Exited { code } if code != 0)
                }) {
                    let (d, agent) = (self.clone(), w.agent_id(a));
                    let AgentStatus::Exited { code } = a.status else {
                        continue;
                    };
                    let cause = Cause::Exit { code, oom: None };
                    tokio::spawn(async move {
                        if let Err(e) = d.restart_agent(&agent, &cause, Why::Exited).await {
                            tracing::warn!("recovering {agent}: {e:#}");
                        }
                    });
                }
                Ok(Response::Ok)
            }
            SandboxState::Creating | SandboxState::Restarting => {
                anyhow::bail!("{id} is already being brought up")
            }
        }
    }

    /// Makes a sandbox whose disk is gone again: a VM from the base with
    /// its secrets, each project from its newest checkpoint (or cloned when
    /// it has none), and the agents' session files. Returns what its agents
    /// are told.
    pub(super) async fn rebuild_from_checkpoints(
        &self,
        msb: &Backend,
        w: &Workspace,
    ) -> anyhow::Result<String> {
        let id = &w.id;
        let name = id.sandbox_name();
        self.set_detail(
            id,
            Some("rebuilding the sandbox from its last checkpoint".into()),
        );
        self.create_vm(msb, w).await?;
        let w = &self.require(&w.id)?;
        let msb = &self.msb_for(w)?;
        self.boot(msb, w, super::lifecycle::Fresh::New).await?;
        let mut oldest: Option<u64> = None;
        for p in &w.projects {
            let path = format!("/workspace/{}", p.name);
            let Some(c) = self.checkpoints.latest(id, &p.name) else {
                prepare_project(msb, &name, p).await?;
                continue;
            };
            oldest = Some(oldest.map_or(c.at_ms, |o| o.min(c.at_ms)));
            let guest = self.bundle_into(msb, id, &p.name, &c.id).await?;
            let origin = match &p.source {
                ProjectSource::Git { url, .. } => url.clone(),
                ProjectSource::Empty { .. } => "-".into(),
            };
            let branch = c.branch.clone().unwrap_or_default();
            msb.exec(
                &name,
                As::Agent,
                &[
                    "sh",
                    "-c",
                    checkpoint::CLONE,
                    "sh",
                    &guest,
                    &path,
                    &c.commit,
                    &branch,
                    &origin,
                ],
            )
            .await?;
            msb.exec(&name, As::Agent, &["rm", "-f", "--", &guest])
                .await?;
        }
        let home = self.checkpoints.home(id);
        if home.exists() {
            exec_from_file(
                msb,
                &name,
                &["sh", "-c", checkpoint::HOME_RESTORE, "sh", GUEST_HOME],
                &home,
            )
            .await?;
        }
        self.update(id, |w| w.unprepared.clear());
        Ok(match oldest {
            Some(t) => format!(
                "Your sandbox's disk was lost and dine rebuilt it from its last checkpoint, taken {} ago. Files changed after that may be missing, so check the work against this conversation. Continue where you left off.",
                ago(super::now_ms().saturating_sub(t))
            ),
            None => cut_off("Your sandbox's disk was lost and dine rebuilt it with fresh clones"),
        })
    }

    /// Copies one of the host's checkpoints into the sandbox as a bundle,
    /// and says where it is there.
    async fn bundle_into(
        &self,
        msb: &Backend,
        id: &WorkspaceId,
        project: &str,
        checkpoint_id: &str,
    ) -> anyhow::Result<String> {
        let host = self.checkpoints.scratch(id, &format!("{project}-out"))?;
        let (store, p, c, f, ws) = (
            self.checkpoints.clone(),
            project.to_owned(),
            checkpoint_id.to_owned(),
            host.clone(),
            id.clone(),
        );
        tokio::task::spawn_blocking(move || store.bundle(&ws, &p, &c, &f)).await??;
        let guest = format!("/workspace/.dine/{project}.bundle");
        let write = [
            "sh",
            "-c",
            r#"mkdir -p "${1%/*}" && cat > "$1""#,
            "sh",
            &guest,
        ];
        let copied = exec_from_file(msb, &id.sandbox_name(), &write, &host).await;
        let _ = std::fs::remove_file(&host);
        copied.map(|()| guest)
    }

    /// `Checkpoints`: the host's checkpoints of the sandbox, newest first.
    pub(super) fn checkpoints(&self, id: &WorkspaceId) -> anyhow::Result<Response> {
        let w = self.require(id)?;
        let mut all: Vec<CheckpointInfo> = w
            .projects
            .iter()
            .flat_map(|p| self.checkpoints.of(id, &p.name))
            .map(|c| CheckpointInfo {
                project: c.project,
                id: c.id,
                at_ms: c.at_ms,
                branch: c.branch,
            })
            .collect();
        all.sort_by_key(|c| std::cmp::Reverse(c.at_ms));
        all.truncate(200);
        Ok(Response::Checkpoints { checkpoints: all })
    }

    /// `RestoreCheckpoint`: saves how the project is now, then puts its
    /// files back as the checkpoint had them.
    pub(super) async fn restore_checkpoint(
        &self,
        id: &WorkspaceId,
        project: &str,
        checkpoint_id: &str,
    ) -> anyhow::Result<Response> {
        self.accepting()?;
        let w = self.require(id)?;
        anyhow::ensure!(w.state == SandboxState::Running, "start the sandbox first");
        anyhow::ensure!(
            w.projects.iter().any(|p| p.name == project),
            "{id} has no project {project}"
        );
        let Some(c) = self
            .checkpoints
            .of(id, project)
            .into_iter()
            .find(|c| c.id == checkpoint_id)
        else {
            anyhow::bail!("{project} has no checkpoint {checkpoint_id}");
        };
        self.checkpoint_now(id).await?;
        let lock = self.lock_for(id);
        let _held = lock.lock().await;
        self.fresh_tokens(&w).await;
        let msb = self.msb_for(&w)?;
        let name = id.sandbox_name();
        let dir = format!("/workspace/{project}");
        let have = msb
            .exec(
                &name,
                As::Agent,
                &[
                    "git",
                    "-C",
                    &dir,
                    "cat-file",
                    "-e",
                    &format!("{}^{{commit}}", c.commit),
                ],
            )
            .await
            .is_ok();
        if !have {
            // A sandbox rebuilt since: bring the checkpoint back in.
            let guest = self.bundle_into(&msb, id, project, &c.id).await?;
            let spec = format!("{0}/{1}:{0}/{1}", checkpoint::REFS, c.id);
            msb.exec(
                &name,
                As::Agent,
                &["git", "-C", &dir, "fetch", "-q", &guest, &spec],
            )
            .await?;
            msb.exec(&name, As::Agent, &["rm", "-f", "--", &guest])
                .await?;
        }
        msb.exec(
            &name,
            As::Agent,
            &["sh", "-c", checkpoint::RESTORE, "sh", &dir, &c.commit],
        )
        .await?;
        Ok(Response::Ok)
    }

    /// `FilesArchive`: the newest checkpoint's files of every project, one
    /// piece at a time. Built at offset 0, after a fresh checkpoint when
    /// the sandbox runs.
    pub(super) async fn files_archive(
        &self,
        id: &WorkspaceId,
        offset: u64,
    ) -> anyhow::Result<Response> {
        let w = self.require(id)?;
        let out = self.checkpoints.download(id);
        if offset == 0 {
            if let Err(e) = self.checkpoint_now(id).await {
                tracing::warn!("checkpoint before a download of {id}: {e:#}");
            }
            let projects: Vec<String> = w.projects.iter().map(|p| p.name.clone()).collect();
            let (store, id2, o) = (self.checkpoints.clone(), id.clone(), out.clone());
            tokio::task::spawn_blocking(move || store.archive(&id2, &projects, &o)).await??;
        }
        let size = std::fs::metadata(&out)?.len();
        anyhow::ensure!(offset <= size, "past the end");
        use std::io::{Read, Seek};
        let mut f = std::fs::File::open(&out)?;
        f.seek(std::io::SeekFrom::Start(offset))?;
        let mut data = Vec::new();
        f.take(CHUNK).read_to_end(&mut data)?;
        Ok(Response::ProfileBlob {
            data: BASE64.encode(&data),
            size,
        })
    }
}

fn ago(ms: u64) -> String {
    match ms / 1000 {
        s if s < 90 => format!("{s} seconds"),
        s if s < 90 * 60 => format!("{} minutes", s / 60),
        s => format!("{} hours", s / 3600),
    }
}

/// Runs a command in the guest and writes its stdout to `path` on the host.
pub(super) async fn exec_to_file_max(
    msb: &Backend,
    sandbox: &str,
    argv: &[&str],
    path: &Path,
    max: u64,
) -> anyhow::Result<()> {
    exec_to_file_within(msb, sandbox, argv, path, max, TRANSFER_DEADLINE).await
}

/// `exec_to_file`, refusing more than `max` bytes and killing the command
/// once it has taken `deadline`: a guest never holds dined up for good.
pub(super) async fn exec_to_file_within(
    msb: &Backend,
    sandbox: &str,
    argv: &[&str],
    path: &Path,
    max: u64,
    deadline: Duration,
) -> anyhow::Result<()> {
    use tokio::io::AsyncReadExt;
    let mut child = msb.exec_stream(sandbox, As::Agent, argv).await?;
    drop(child.stdin.take());
    let mut stdout = child.stdout.take().expect("piped");
    let mut file = tokio::fs::File::create(path).await?;
    let work = async {
        let copied = tokio::io::copy(&mut (&mut stdout).take(max + 1), &mut file).await?;
        file.flush().await?;
        // Past the cap: stop it rather than wait for the rest.
        if copied > max {
            let _ = child.start_kill();
        }
        anyhow::Ok((copied, child.wait().await?))
    };
    let (copied, status) = match tokio::time::timeout(deadline, work).await {
        Ok(r) => r?,
        Err(_) => {
            let _ = child.kill().await;
            anyhow::bail!(
                "{} in {sandbox} took longer than {deadline:?} and was stopped",
                argv.join(" ").chars().take(80).collect::<String>()
            );
        }
    };
    anyhow::ensure!(copied <= max, "{} wrote more than {max} bytes", argv[0]);
    anyhow::ensure!(
        status.success(),
        "{} failed in {sandbox}",
        argv.join(" ").chars().take(80).collect::<String>()
    );
    Ok(())
}

/// Runs a command in the guest with the file at `path` on its stdin.
async fn exec_from_file(
    msb: &Backend,
    sandbox: &str,
    argv: &[&str],
    path: &Path,
) -> anyhow::Result<()> {
    let mut child = msb.exec_stream(sandbox, As::Agent, argv).await?;
    let mut stdin = child.stdin.take().expect("piped");
    let mut file = tokio::fs::File::open(path).await?;
    let work = async {
        tokio::io::copy(&mut file, &mut stdin).await?;
        stdin.shutdown().await?;
        drop(stdin);
        anyhow::Ok(child.wait().await?)
    };
    let status = match tokio::time::timeout(TRANSFER_DEADLINE, work).await {
        Ok(r) => r?,
        Err(_) => {
            let _ = child.kill().await;
            anyhow::bail!("writing into {sandbox} took longer than {TRANSFER_DEADLINE:?}");
        }
    };
    anyhow::ensure!(status.success(), "writing into {sandbox} failed");
    Ok(())
}
