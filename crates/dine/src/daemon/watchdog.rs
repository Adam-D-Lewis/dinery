//! dined's watchdog. Every `EVERY` it checks what must hold for each
//! running sandbox and repairs what it can, reporting the rest on the
//! host's usage page:
//!
//! - its VM runs (`on_vm_down` otherwise), and its monitors (status,
//!   ports, branches) run;
//! - every agent that is not exited has a live terminal session. A session
//!   that vanished without reporting an exit goes through the crash
//!   recovery of `recover`: the harness starts again on its conversation
//!   and is told what happened;
//! - a working agent makes progress (`crate::watchdog::Progress`). One that
//!   made none for the stall window is shown stalled, with why, and its
//!   owner is told; dine never types into it or stops it for that;
//! - an out-of-memory kill in the guest is shown on the agent page, grows
//!   the sandbox under the machine's ceiling, and is told to the agents;
//! - it runs with the secret rules dine generates now (`rules`);
//! - tunnel slots are left.
//!
//! Judgements live in `crate::watchdog`, so they are tested on their own.

use super::lifecycle::{Seen, session_seen};
use super::{Daemon, ms_env};
use crate::sandbox::{As, VmState};
use crate::watchdog::{
    Cause, Progress, STALL_DEFAULT, Verdict, grow, judge, new_kills, stall_reason,
};
use dine_proto::health::{GuestHealth, OomKill};
use dine_proto::{
    AgentId, AgentStatus, OomEvent, Resize, ResizeHow, SandboxState, WatchdogStats, WorkspaceId,
};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

/// How often the watchdog looks.
const EVERY: Duration = Duration::from_secs(15);
/// Secret rules are compared every this many passes.
const RULES_EVERY: u64 = 20;
/// An agent that started this recently may not have a session yet.
const START_GRACE_MS: u64 = 60_000;
/// An exit within this long of an OOM kill is put down to it.
const OOM_RECENT_MS: u64 = 3 * 60_000;
/// A sandbox's working agents hear of OOM kills at most this often.
const OOM_TELL_EVERY_MS: u64 = 10 * 60_000;
/// How long the guest has to answer its health check.
/// The most one sandbox's check may take in a pass.
const SANDBOX_PASS_MAX: Duration = Duration::from_secs(60);
const HEALTH_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Default)]
pub(super) struct Watch {
    /// Each working agent's progress this turn.
    progress: HashMap<AgentId, Progress>,
    /// Agents whose session was gone on the last pass: gone twice in a
    /// row is gone.
    gone: HashSet<AgentId>,
    /// When each sandbox's agents last heard of an OOM kill.
    told_oom: HashMap<WorkspaceId, u64>,
    stats: WatchdogStats,
}

impl Daemon {
    /// dine started an agent again on its own.
    pub(super) fn count_recovery(&self) {
        self.watchdog.lock().unwrap().stats.recoveries += 1;
    }

    pub(super) fn watchdog_stats(&self) -> WatchdogStats {
        self.watchdog.lock().unwrap().stats.clone()
    }

    pub(super) async fn watchdog_loop(self: Arc<Self>) {
        let every = ms_env("DINE_WATCHDOG_MS").unwrap_or(EVERY);
        let mut pass = 0u64;
        loop {
            tokio::time::sleep(every).await;
            if self.draining() {
                continue;
            }
            pass += 1;
            let ids: Vec<WorkspaceId> = self
                .workspaces
                .lock()
                .unwrap()
                .values()
                .filter(|w| w.state == SandboxState::Running)
                .map(|w| w.id.clone())
                .collect();
            let mut problems = Vec::new();
            let mut repairs = 0;
            // A sandbox whose commands never return (a wedged VM) is left
            // for the next pass, so it cannot stop the watch on the others.
            let limit = ms_env("DINE_WATCHDOG_SANDBOX_MS").unwrap_or(SANDBOX_PASS_MAX);
            for id in ids {
                match tokio::time::timeout(limit, self.watch_sandbox(&id, pass)).await {
                    Ok((p, r)) => {
                        problems.extend(p);
                        repairs += r;
                    }
                    Err(_) => {
                        tracing::warn!("{id}: its watchdog check took over {limit:?}; skipped");
                        problems.push(format!("{id}: its check took over {limit:?}"));
                        if let Some(w) = self.get(&id) {
                            self.set_unseen_all(&w, true);
                        }
                    }
                }
            }
            let free = self.tunnel_slots.available_permits();
            if free == 0 {
                problems.push(format!(
                    "all {} tunnel slots are in use: previews and ports wait",
                    super::streams::MAX_TUNNELS
                ));
            }
            let mut g = self.watchdog.lock().unwrap();
            g.stats.passes += 1;
            g.stats.repairs += repairs;
            g.stats.last_pass_ms = super::now_ms();
            g.stats.problems = problems;
        }
    }

    /// The stall window: the machine's setting, 10 minutes unset.
    fn stall_after(&self) -> Duration {
        ms_env("DINE_STALL_MS").unwrap_or_else(|| {
            self.machine_settings()
                .stall_minutes
                .map_or(STALL_DEFAULT, |m| {
                    Duration::from_secs(u64::from(m.max(1)) * 60)
                })
        })
    }

    /// Checks one running sandbox; returns what is wrong and how many
    /// things it set right.
    async fn watch_sandbox(self: &Arc<Self>, id: &WorkspaceId, pass: u64) -> (Vec<String>, u64) {
        let (mut problems, mut repairs) = (Vec::new(), 0);
        // A pause under way stops its monitors and its VM on purpose.
        if self.pausing(id) {
            return (problems, repairs);
        }
        let Some(w) = self.get(id).filter(|w| w.state == SandboxState::Running) else {
            return (problems, repairs);
        };
        // Looking into a Sprite no one uses would keep it awake for good.
        if !w.place.is_here() && !self.sprite_in_use(&w) {
            return (problems, repairs);
        }
        let Ok(msb) = self.msb_for(&w) else {
            return (problems, repairs);
        };
        let name = id.sandbox_name();
        match msb.state(&name).await {
            Ok(VmState::Running) => {}
            Ok(s) => {
                problems.push(format!("{id}: dine had it running, but its VM is {s:?}"));
                repairs += 1;
                self.on_vm_down(id).await;
                return (problems, repairs);
            }
            Err(e) => {
                problems.push(format!("{id}: could not read its VM's state: {e:#}"));
                self.set_unseen_all(&w, true);
                return (problems, repairs);
            }
        }
        let monitored = self
            .monitors
            .lock()
            .unwrap()
            .get(id)
            .is_some_and(|hs| hs.iter().all(|h| !h.is_finished()));
        if !monitored
            && !self.pausing(id)
            && self
                .get(id)
                .is_some_and(|w| w.state == SandboxState::Running)
        {
            problems.push(format!(
                "{id}: its status monitors were not running; started them"
            ));
            repairs += 1;
            self.start_monitors(id);
        }
        // First, so nothing later in the pass can keep it from running.
        let (p, r) = self.take_back_lost(&w).await;
        problems.extend(p);
        repairs += r;
        if pass.is_multiple_of(RULES_EVERY) && w.new_rules_since.is_none() {
            self.check_rules(id).await;
        }
        let watched: Vec<&crate::model::Agent> = w
            .agents
            .iter()
            .filter(|a| !a.stopped && !matches!(a.status, AgentStatus::Exited { .. }))
            .collect();
        let sessions: Vec<String> = watched.iter().map(|a| w.agent_id(a).to_string()).collect();
        let launches = self.launches();
        let h = match self.health_of(&w, &sessions).await {
            Ok(h) => h,
            Err(e) => {
                // Nothing is known of its agents: unknown, checking, never a crash.
                self.note_left(id, Err(format!("what runs in it cannot be seen: {e:#}")));
                problems.push(format!("{id}: its health check failed: {e:#}"));
                self.set_unseen_all(&w, true);
                return (problems, repairs);
            }
        };
        self.note_left(id, super::busy::left_in(&h, &sessions));
        let fresh = self.take_ooms(id, &h);
        if !fresh.is_empty() {
            self.after_oom(id, &fresh, None).await;
        }
        let stall = self.stall_after();
        let now = super::now_ms();
        for a in watched {
            let agent = w.agent_id(a);
            let key = agent.to_string();
            let sh = h.sessions.get(&key).cloned().unwrap_or_default();
            self.note_pid(
                &agent,
                &launches,
                sh.pid.and_then(|p| u32::try_from(p).ok()),
            );
            let working = a.status == AgentStatus::Working;
            // Its screen, only while it works: what it shows is progress.
            let screen = match working {
                true => self.terminal_text(&w, &agent).await,
                false => None,
            };
            let quiet = {
                let mut g = self.watchdog.lock().unwrap();
                match working {
                    true => g.progress.entry(agent.clone()).or_default().observe(
                        now,
                        screen.as_deref(),
                        &sh,
                    ),
                    // A new turn starts its progress afresh.
                    false => {
                        g.progress.remove(&agent);
                        0
                    }
                }
            };
            let starting = a.status == AgentStatus::Starting
                && a.since
                    .is_some_and(|t| now.saturating_sub(t) < START_GRACE_MS);
            let mut verdict = judge(working, &sh, quiet, stall);
            // Health found no server. Only the guest saying nothing of the
            // session is left makes it gone: a server from an older
            // dine-guest drops the probe it does not know but answers, and a
            // program may run on without its server. What cannot be asked is
            // unknown. Neither is a crash, and neither is touched.
            if verdict == Verdict::Gone {
                match session_seen(&msb, &name, &key).await {
                    Seen::Alive => verdict = Verdict::Alive,
                    Seen::Gone => {}
                    seen @ (Seen::Orphaned | Seen::Unknown) => {
                        problems.push(match seen {
                            Seen::Orphaned => format!(
                                "{agent}: its program runs without its terminal session's server; left running"
                            ),
                            _ => format!("{agent}: could not see its session; checking again"),
                        });
                        self.watchdog.lock().unwrap().gone.remove(&agent);
                        self.set_unseen(&agent, true);
                        continue;
                    }
                }
            }
            if verdict != Verdict::Gone {
                self.set_unseen(&agent, false);
            }
            let gone_before = {
                let mut g = self.watchdog.lock().unwrap();
                match verdict == Verdict::Gone && !starting {
                    true => !g.gone.insert(agent.clone()),
                    false => {
                        g.gone.remove(&agent);
                        false
                    }
                }
            };
            match verdict {
                Verdict::Alive => self.set_stalled(&agent, None),
                Verdict::Exited(code) => {
                    problems.push(format!(
                        "{agent}: exited with code {code}, but showed {:?}",
                        a.status
                    ));
                    repairs += 1;
                    self.set_agent_status(&agent, AgentStatus::Exited { code });
                }
                Verdict::Gone if starting || !gone_before => {}
                Verdict::Gone => {
                    problems.push(format!(
                        "{agent}: its terminal session vanished without an exit"
                    ));
                    self.watchdog.lock().unwrap().gone.remove(&agent);
                    let cause = Cause::Gone {
                        oom: self.recent_oom(id),
                    };
                    self.resume_lost(&agent, cause);
                }
                Verdict::Stalled { quiet_ms } => {
                    let why = stall_reason(quiet_ms, &sh);
                    problems.push(format!("{agent}: stalled: {why}"));
                    // Shown and told, never acted on: dine types nothing
                    // into it; its owner may interrupt it.
                    if a.stalled_since.is_none() {
                        self.watchdog.lock().unwrap().stats.stalls += 1;
                        self.agent_needs_you(
                            &w,
                            &agent,
                            &format!(
                                "Stalled: {why}. Interrupt it (sends Esc) from the app or with `dine interrupt {agent}`."
                            ),
                            "stalled",
                        );
                    }
                    self.set_stalled(&agent, Some((now.saturating_sub(quiet_ms), why)));
                }
            }
        }
        self.watch_finish(id, pass).await;
        (problems, repairs)
    }

    /// Agents shown lost (exited with no code) whose session still
    /// answers: taken back with what the session says, their programs
    /// untouched.
    async fn take_back_lost(self: &Arc<Self>, w: &crate::model::Workspace) -> (Vec<String>, u64) {
        let (mut problems, mut repairs) = (Vec::new(), 0);
        let Ok(msb) = self.msb_for(w) else {
            return (problems, repairs);
        };
        let name = w.id.sandbox_name();
        for a in w
            .agents
            .iter()
            .filter(|a| !a.stopped && matches!(a.status, AgentStatus::Exited { code } if code < 0))
        {
            let agent = w.agent_id(a);
            match session_seen(&msb, &name, &agent.to_string()).await {
                Seen::Alive => {}
                // Saved as lost (by an older dined) while its program ran on
                // without its server: it was never lost. Nothing can say what
                // it does, so it shows unknown, and it is never started again.
                Seen::Orphaned => {
                    tracing::info!(
                        "{agent}: shown lost, but its program runs; taken back as unknown"
                    );
                    problems.push(format!(
                        "{agent}: shown lost, but its program runs without its terminal session's server; taken back"
                    ));
                    repairs += 1;
                    self.set_agent_status(&agent, AgentStatus::Idle);
                    self.set_unseen(&agent, true);
                    continue;
                }
                Seen::Gone | Seen::Unknown => continue,
            }
            match self.session_status(&agent).await {
                Ok(status) => {
                    tracing::info!("{agent}: its session runs; taken back as {status:?}");
                    problems.push(format!(
                        "{agent}: shown lost, but its session runs; taken back"
                    ));
                    repairs += 1;
                    self.set_agent_status(&agent, status);
                }
                Err(e) => tracing::warn!(
                    "{agent}: shown lost, its session answers, but its status could not be read: {e:#}"
                ),
            }
        }
        (problems, repairs)
    }

    /// `dine-guest health` for `sessions` of `w`.
    pub(super) async fn health_of(
        &self,
        w: &crate::model::Workspace,
        sessions: &[String],
    ) -> anyhow::Result<GuestHealth> {
        let msb = self.msb_for(w)?;
        let mut argv = vec!["dine-guest", "health"];
        argv.extend(sessions.iter().map(String::as_str));
        let out = msb
            .exec_limited(&w.id.sandbox_name(), As::Agent, &argv, Some(HEALTH_TIMEOUT))
            .await?;
        let mut h: GuestHealth = serde_json::from_str(&out)?;
        for k in &mut h.oom_kills {
            k.name = crate::model::clip(&k.name, 64);
        }
        Ok(h)
    }

    /// Right after dined takes running sandbox `id` back (a restart): asks
    /// each running agent's existing session for its program, so the agent
    /// reports the same program at once, as it did before the restart,
    /// instead of only after a watchdog pass. Nothing is started, ended or
    /// changed; a session that does not answer is left to the watchdog.
    pub(super) async fn reattach_programs(&self, id: &WorkspaceId) {
        let Some(w) = self.get(id) else { return };
        let running: Vec<&crate::model::Agent> = w
            .agents
            .iter()
            .filter(|a| !a.stopped && !matches!(a.status, AgentStatus::Exited { .. }))
            .collect();
        if running.is_empty() {
            return;
        }
        let sessions: Vec<String> = running.iter().map(|a| w.agent_id(a).to_string()).collect();
        let launches = self.launches();
        match self.health_of(&w, &sessions).await {
            Ok(h) => {
                for a in running {
                    let agent = w.agent_id(a);
                    let pid = h.sessions.get(&agent.to_string()).and_then(|s| s.pid);
                    self.note_pid(&agent, &launches, pid.and_then(|p| u32::try_from(p).ok()));
                }
            }
            Err(e) => tracing::info!(
                "{id}: its agents' programs are read on the next watchdog pass: {e:#}"
            ),
        }
    }

    /// `agent`'s program is started again: the pid dined knew is the
    /// program that ended, so none is listed until `note_pid` reads the
    /// new one. Listed, the deploy gate took it for the program that runs
    /// and called a restart that touched nothing one that started another.
    pub(super) fn forget_pid(&self, agent: &AgentId) {
        let mut launches = self.launches.lock().unwrap();
        *launches.entry(agent.clone()).or_default() += 1;
        if self.pids.lock().unwrap().remove(agent).is_some() {
            self.changed();
        }
    }

    /// How many times each agent's program was started, taken before a
    /// read of their pids, for `note_pid`.
    fn launches(&self) -> HashMap<AgentId, u64> {
        self.launches.lock().unwrap().clone()
    }

    /// Keeps the pid the guest reports for `agent`'s program, read after
    /// `launches`. A session that reports none (it ended, or an older
    /// server) keeps the last one seen. A read that began before dined
    /// started the program again is of the program that ended: dropped.
    fn note_pid(&self, agent: &AgentId, launches: &HashMap<AgentId, u64>, pid: Option<u32>) {
        let Some(pid) = pid else { return };
        let now = self.launches.lock().unwrap();
        if now.get(agent) != launches.get(agent) {
            return;
        }
        if self.pids.lock().unwrap().insert(agent.clone(), pid) != Some(pid) {
            self.changed();
        }
    }

    /// Since when `agent` made no progress, and why, while it is stalled.
    fn set_stalled(&self, agent: &AgentId, stall: Option<(u64, String)>) {
        let Some(w) = self.get(&agent.workspace) else {
            return;
        };
        let Some(had) = w
            .agents
            .iter()
            .find(|a| a.index == agent.index)
            .map(|a| a.stalled_since.zip(a.stalled_why.clone()))
        else {
            return;
        };
        // Its start stays as first found; the reason follows the clock.
        let next = stall.map(|(since, why)| (had.as_ref().map_or(since, |h| h.0), why));
        if had == next {
            return;
        }
        self.update(&agent.workspace, |w| {
            if let Some(a) = w.agents.iter_mut().find(|a| a.index == agent.index) {
                a.stalled_since = next.as_ref().map(|n| n.0);
                a.stalled_why = next.map(|n| n.1);
            }
        });
        self.changed();
    }

    /// An agent of which the guest shows nothing left, and no exit: its
    /// program is started again on its conversation and told, as after a
    /// crash, but it was none. It is never shown exited (it has no exit
    /// code) and counts toward no restart limit.
    fn resume_lost(self: &Arc<Self>, agent: &AgentId, cause: Cause) {
        self.set_unseen(agent, true);
        let (d, agent) = (self.clone(), agent.clone());
        tokio::spawn(async move {
            if let Err(e) = d
                .restart_agent(&agent, &cause, super::recover::Why::Lost)
                .await
            {
                tracing::warn!("resuming {agent}, whose session is gone: {e:#}");
            }
        });
    }

    /// Marks each agent of `w` the watchdog watches as seen or not.
    fn set_unseen_all(&self, w: &crate::model::Workspace, unseen: bool) {
        for a in w
            .agents
            .iter()
            .filter(|a| !a.stopped && !matches!(a.status, AgentStatus::Exited { .. }))
        {
            self.set_unseen(&w.agent_id(a), unseen);
        }
    }

    /// Whether dined can see `agent`'s program now.
    pub(super) fn set_unseen(&self, agent: &AgentId, unseen: bool) {
        let Some(w) = self.get(&agent.workspace) else {
            return;
        };
        let Some(had) = w
            .agents
            .iter()
            .find(|a| a.index == agent.index)
            .map(|a| a.unseen_since)
        else {
            return;
        };
        if had.is_some() == unseen {
            return;
        }
        let since = unseen.then(super::now_ms);
        self.update(&agent.workspace, |w| {
            if let Some(a) = w.agents.iter_mut().find(|a| a.index == agent.index) {
                a.unseen_since = since;
            }
        });
        self.changed();
    }

    /// Why `agent` exited with `code`: the exit itself, put down to an OOM
    /// kill just before.
    pub(super) fn exit_cause(&self, agent: &AgentId, code: i32) -> Cause {
        Cause::Exit {
            code,
            oom: (code == 137)
                .then(|| self.recent_oom(&agent.workspace))
                .flatten(),
        }
    }

    /// The process an OOM kill in sandbox `id` took within `OOM_RECENT_MS`.
    fn recent_oom(&self, id: &WorkspaceId) -> Option<String> {
        let o = self.get(id)?.oom?;
        (super::now_ms().saturating_sub(o.at_ms) < OOM_RECENT_MS).then_some(o.process)
    }

    /// The sandbox's memory now, and before an auto-grow after the recent
    /// OOM kill, for what an agent is told.
    pub(super) fn memory_told(&self, id: &WorkspaceId) -> Option<(u32, Option<u32>)> {
        let w = self.get(id)?;
        let before = w
            .oom
            .filter(|o| super::now_ms().saturating_sub(o.at_ms) < OOM_RECENT_MS)
            .and_then(|o| o.grown_to_mib.map(|_| o.memory_mib));
        Some((w.policy.memory_mib, before))
    }

    /// Accounts for the OOM kills in `h` and returns the new ones.
    fn take_ooms(&self, id: &WorkspaceId, h: &GuestHealth) -> Vec<OomKill> {
        let Some(w) = self.get(id) else {
            return Vec::new();
        };
        let mut seen = w.oom_seen.clone().unwrap_or_default();
        let fresh = new_kills(&mut seen, h);
        if fresh.is_empty() && w.oom_seen.as_ref() == Some(&seen) {
            return fresh;
        }
        let at = super::now_ms();
        let event = fresh.last().map(|k| OomEvent {
            at_ms: at,
            process: k.name.clone(),
            memory_mib: w.policy.memory_mib,
            grown_to_mib: None,
        });
        if let Some(k) = fresh.last() {
            tracing::warn!(
                "{id}: the kernel killed {} (pid {}) for want of memory",
                k.name,
                k.pid
            );
        }
        for k in &fresh {
            self.vitals_oom(id, at, &k.name);
        }
        self.update(id, |w| {
            w.oom_seen = Some(seen);
            if event.is_some() {
                w.oom = event;
            }
        });
        self.watchdog.lock().unwrap().stats.oom_kills += fresh.len() as u64;
        self.changed();
        fresh
    }

    /// Looks for OOM kills in sandbox `id` now, as before telling an agent
    /// that exited with 137 why; deals with new ones as the watchdog does.
    pub(super) async fn scan_ooms(self: &Arc<Self>, id: &WorkspaceId, except: Option<u32>) {
        let Some(w) = self.get(id) else { return };
        match self.health_of(&w, &[]).await {
            Ok(h) => {
                let fresh = self.take_ooms(id, &h);
                if !fresh.is_empty() {
                    self.after_oom(id, &fresh, except).await;
                }
            }
            Err(e) => tracing::warn!("{id}: reading its OOM kills: {e:#}"),
        }
    }

    /// New OOM kills in sandbox `id`: grows it under the machine's ceiling,
    /// then tells its working agents (but `except`, which is told on its
    /// restart) what the kernel killed.
    async fn after_oom(self: &Arc<Self>, id: &WorkspaceId, fresh: &[OomKill], except: Option<u32>) {
        let grown = self.auto_grow(id).await;
        let Some(w) = self.get(id) else { return };
        let Some(k) = fresh.last() else { return };
        let now = super::now_ms();
        {
            let mut g = self.watchdog.lock().unwrap();
            if g.told_oom
                .get(id)
                .is_some_and(|t| now.saturating_sub(*t) < OOM_TELL_EVERY_MS)
            {
                return;
            }
            g.told_oom.insert(id.clone(), now);
        }
        let memory = match grown {
            Some((to, from)) => format!(
                " dine grew the sandbox's memory from {} to {}.",
                gb(from),
                gb(to)
            ),
            None => format!(" The sandbox has {} of memory.", gb(w.policy.memory_mib)),
        };
        let said = format!(
            "Note from dine: the kernel killed `{}` (pid {}) in this sandbox for running out of memory, so a command of yours that ended with exit code 137 or was killed ran out of memory.{memory} Use less memory from here, for example fewer parallel build jobs (CARGO_BUILD_JOBS=1, make -j1).",
            k.name, k.pid
        );
        // Shown above its agents' terminals (`Workspace::oom`); typed into
        // them only where the owner turned automatic nudges on.
        if !self.auto_nudges(id) {
            return;
        }
        for a in w.agents.iter().filter(|a| {
            a.status == AgentStatus::Working
                && !a.stopped
                && Some(a.index) != except
                && crate::harness::preset(&a.harness).ok().flatten().is_some()
        }) {
            if let Err(e) = self.type_prompt(&w, &w.agent_id(a), &said).await {
                tracing::warn!("telling {} of an OOM kill: {e:#}", w.agent_id(a));
            }
        }
    }

    /// Doubles the sandbox's memory up to the machine's auto-grow ceiling,
    /// when that applies live. Returns its memory after and before.
    pub(super) async fn auto_grow(self: &Arc<Self>, id: &WorkspaceId) -> Option<(u32, u32)> {
        let max = self.machine_settings().memory_grow_max_mib?;
        let w = self.get(id)?;
        if w.oom.as_ref().is_some_and(|o| o.grown_to_mib.is_some()) {
            return None;
        }
        let from = w.policy.memory_mib;
        let to = grow(from, max)?;
        let r = Resize {
            cpus: None,
            memory_mib: Some(to),
            disk_mib: None,
        };
        let plan = match self.resize_plan(id, &r).await {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!("{id}: planning its auto-grow: {e:#}");
                return None;
            }
        };
        if plan.how != ResizeHow::Live || plan.refused.is_some() {
            tracing::warn!(
                "{id}: not growing it to {to} MB on its own: {}",
                plan.refused
                    .as_deref()
                    .unwrap_or("it would restart the sandbox")
            );
            return None;
        }
        if let Err(e) = self.resize(id, &r).await {
            tracing::warn!("{id}: growing it to {to} MB: {e:#}");
            return None;
        }
        tracing::info!("{id}: grew its memory from {from} to {to} MB after an OOM kill");
        self.update(id, |w| {
            if let Some(o) = &mut w.oom {
                o.grown_to_mib = Some(to);
            }
        });
        self.changed();
        Some((to, from))
    }
}

fn gb(mib: u32) -> String {
    crate::watchdog::gb(mib)
}
