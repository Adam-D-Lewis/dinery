//! Pausing sandboxes to give their memory back, and starting them again
//! when anything needs them (docs/pause.md). The rules are in
//! `crate::pause`; this keeps what they need to know: the terminals,
//! requests and activity of each sandbox, in memory only.

use super::Daemon;
use super::lifecycle::Resume;
use crate::model::Workspace;
use crate::pause::Facts;
use anyhow::Context;
use dine_proto::schedule::RunStatus;
use dine_proto::{AgentId, AgentStatus, PauseReason, Paused, SandboxState, WorkspaceId};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How long a request waits for a paused sandbox to start again.
const WAKE_WAIT: Duration = Duration::from_secs(180);
/// How long a pause waits for each agent's session to say its status.
const ASK_WAIT: Duration = Duration::from_secs(10);

/// What goes on in one sandbox, besides its record.
#[derive(Default)]
pub(super) struct Presence {
    /// Terminals attached, by agent index.
    attached: BTreeMap<u32, usize>,
    /// Other requests, tunnels and messages to agents in progress.
    busy: usize,
    /// A pause is under way: whatever comes now waits for it to end, then
    /// starts the sandbox again.
    pausing: bool,
    /// Its last activity, in Unix milliseconds. `None`: none since dined
    /// started.
    active_ms: Option<u64>,
    /// Its guest's page cache was dropped in the quiet stretch that began
    /// at this last activity (`reclaim_loop`).
    reclaimed_after: Option<u64>,
    /// Since when the whole sandbox has used almost no CPU, by its usage
    /// readings (`pause::quiet_since`); `None`: it is busy, or unmeasured.
    quiet_ms: Option<u64>,
    /// What its agents left running when their turns ended, as last seen
    /// (`Daemon::note_left`); `None`: not looked at since it started.
    pub(super) left: Option<Result<Vec<String>, String>>,
    /// Its quiet stretch was read back from its vitals since dined started.
    quiet_read: bool,
}

/// Why nothing is known yet of what a sandbox's agents left running.
const NOT_LOOKED_AT: &str =
    "what its agents left running has not been looked at yet; try again in a moment";

pub(super) type Presences = Arc<Mutex<HashMap<WorkspaceId, Presence>>>;

/// A terminal, request or message in progress in a sandbox, which keeps it
/// from being paused until dropped, on every way out.
pub(crate) struct Held {
    map: Presences,
    id: WorkspaceId,
    agent: Option<u32>,
}

impl Drop for Held {
    fn drop(&mut self) {
        let mut m = self.map.lock().unwrap();
        let Some(p) = m.get_mut(&self.id) else {
            return;
        };
        match self.agent {
            Some(i) => {
                if let Some(n) = p.attached.get_mut(&i) {
                    *n = n.saturating_sub(1);
                    if *n == 0 {
                        p.attached.remove(&i);
                    }
                }
                // A terminal closing is activity too.
                p.active_ms = Some(super::now_ms());
            }
            None => p.busy = p.busy.saturating_sub(1),
        }
    }
}

/// Marks a pause under way until dropped.
struct Pausing {
    map: Presences,
    id: WorkspaceId,
}

impl Drop for Pausing {
    fn drop(&mut self) {
        if let Some(p) = self.map.lock().unwrap().get_mut(&self.id) {
            p.pausing = false;
        }
    }
}

/// What the pause rules need besides each sandbox's record, read at once.
pub(super) struct Seen {
    presence: HashMap<WorkspaceId, (Vec<u32>, usize)>,
    runs: HashSet<WorkspaceId>,
    ports: HashMap<WorkspaceId, Vec<u16>>,
    /// Sandboxes quiet for the stray time: what their agents left running
    /// is left over (`pause::left_over`).
    left_over: HashSet<WorkspaceId>,
    /// What each sandbox's agents left running, as last seen.
    left: HashMap<WorkspaceId, Result<Vec<String>, String>>,
}

impl Seen {
    /// What sandbox `id`'s idle agents left running, as last seen; empty
    /// when nothing or not known.
    pub(super) fn left_of(&self, id: &WorkspaceId) -> Vec<String> {
        match self.left.get(id) {
            Some(Ok(work)) => work.clone(),
            _ => Vec::new(),
        }
    }

    /// Ports listening in `w`, besides its Chrome's DevTools port.
    fn serving(&self, w: &Workspace) -> Vec<u16> {
        let chrome = w.browser.then_some(crate::base::CHROME_PORT);
        self.ports
            .get(&w.id)
            .into_iter()
            .flatten()
            .copied()
            .filter(|p| Some(*p) != chrome)
            .collect()
    }

    /// Its agents left work running, as last seen.
    fn has_left_work(&self, id: &WorkspaceId) -> bool {
        matches!(self.left.get(id), Some(Ok(work)) if !work.is_empty())
    }

    pub(super) fn check(&self, w: &Workspace, why: PauseReason) -> Result<(), String> {
        let (attached, busy) = self.presence.get(&w.id).cloned().unwrap_or_default();
        crate::pause::check(
            &Facts {
                workspace: w,
                attached: &attached,
                busy,
                run_in_flight: self.runs.contains(&w.id),
                serving: &self.serving(w),
                left_over: self.left_over.contains(&w.id),
                left: match self.left.get(&w.id) {
                    Some(Ok(work)) => Ok(work),
                    Some(Err(why)) => Err(why),
                    None => Err(NOT_LOOKED_AT),
                },
            },
            why,
        )
    }
}

impl Daemon {
    /// A terminal is attached to `agent` now.
    pub(super) fn attached(&self, agent: &AgentId) -> bool {
        self.presence
            .lock()
            .unwrap()
            .get(&agent.workspace)
            .is_some_and(|p| p.attached.contains_key(&agent.index))
    }

    /// Something happened in sandbox `id`: its idle time starts again.
    pub(super) fn touch(&self, id: &WorkspaceId) {
        if self.get(id).is_none() {
            return;
        }
        let mut m = self.presence.lock().unwrap();
        m.entry(id.clone()).or_default().active_ms = Some(super::now_ms());
    }

    /// When sandbox `id` last had activity (`pause::last_active`): a dined
    /// restart, which every installed update is, does not start its idle
    /// time over.
    pub(super) fn last_active(&self, id: &WorkspaceId) -> u64 {
        let seen = self
            .presence
            .lock()
            .unwrap()
            .get(id)
            .and_then(|p| p.active_ms);
        let agents: Vec<Option<u64>> = self
            .get(id)
            .map(|w| w.agents.iter().map(|a| a.since).collect())
            .unwrap_or_default();
        crate::pause::last_active(seen, agents, self.born_ms)
    }

    /// A pause of `id` is under way.
    pub(super) fn pausing(&self, id: &WorkspaceId) -> bool {
        self.presence
            .lock()
            .unwrap()
            .get(id)
            .is_some_and(|p| p.pausing)
    }

    pub(super) fn forget_presence(&self, id: &WorkspaceId) {
        self.presence.lock().unwrap().remove(id);
    }

    pub(super) fn seen(&self) -> Seen {
        let now = super::now_ms();
        let (presence, left_over, left) = {
            let m = self.presence.lock().unwrap();
            let presence = m
                .iter()
                .map(|(id, p)| (id.clone(), (p.attached.keys().copied().collect(), p.busy)))
                .collect();
            let left_over = m
                .iter()
                .filter(|(_, p)| crate::pause::left_over(p.quiet_ms, now, self.idle_stray))
                .map(|(id, _)| id.clone())
                .collect();
            let left = m
                .iter()
                .filter_map(|(id, p)| Some((id.clone(), p.left.clone()?)))
                .collect();
            (presence, left_over, left)
        };
        let runs = self
            .schedules
            .lock()
            .unwrap()
            .runs
            .iter()
            .filter(|r| matches!(r.status, RunStatus::Queued | RunStatus::Running))
            .filter_map(|r| r.agent.as_ref().map(|a| a.workspace.clone()))
            .collect();
        let ports = self
            .ports
            .lock()
            .unwrap()
            .iter()
            .map(|(id, (ports, _))| (id.clone(), ports.clone()))
            .collect();
        Seen {
            presence,
            runs,
            ports,
            left_over,
            left,
        }
    }

    /// Sandbox `id`'s usage reading of `cpu_milli` at `now_ms` (none when it
    /// is not running): starts, keeps or ends its quiet stretch.
    pub(super) fn note_cpu(
        &self,
        id: &WorkspaceId,
        running: bool,
        cpu_milli: Option<u32>,
        now_ms: u64,
    ) {
        // The quiet stretch so far, read back from its kept vitals once
        // after dined starts, so a restart does not start it over.
        let unread = running
            && cpu_milli.is_some()
            && !self
                .presence
                .lock()
                .unwrap()
                .get(id)
                .is_some_and(|p| p.quiet_read);
        let history = match unread {
            true => self.quiet_history(id, now_ms),
            false => None,
        };
        let mut m = self.presence.lock().unwrap();
        if !running && !m.contains_key(id) {
            return;
        }
        let p = m.entry(id.clone()).or_default();
        if unread {
            p.quiet_read = true;
            p.quiet_ms = p.quiet_ms.or(history);
        }
        p.quiet_ms = match running {
            true => crate::pause::quiet_since(p.quiet_ms, cpu_milli, now_ms),
            false => None,
        };
        // A VM that stopped took what was left in it along.
        if !running {
            p.left = None;
        }
    }

    /// Since when sandbox `id` has been quiet by its kept vitals, looking
    /// back over a little more than the stray time.
    fn quiet_history(&self, id: &WorkspaceId, now_ms: u64) -> Option<u64> {
        let back = self.idle_stray?.as_millis() as u64 + crate::pause::QUIET_GAP_MS;
        let a = self
            .vitals
            .query(
                id,
                Some(now_ms.saturating_sub(back)),
                Some(now_ms),
                Some(5000),
                now_ms,
            )
            .ok()?;
        let readings: Vec<(u64, Option<u32>)> =
            a.samples.iter().map(|v| (v.at_ms, v.cpu_milli)).collect();
        crate::pause::quiet_since_history(&readings, now_ms)
    }

    /// Counts a terminal on `agent` (or another request, with `None`) in
    /// sandbox `id` for as long as the result lives, after starting the
    /// sandbox again if it is paused. One that comes while a pause is under
    /// way waits for it, then starts it again.
    pub(crate) async fn hold(
        self: &Arc<Self>,
        id: &WorkspaceId,
        agent: Option<u32>,
    ) -> anyhow::Result<Held> {
        if self.get(id).is_none() {
            // Counts nothing: the request itself says there is no such sandbox.
            return Ok(Held {
                map: Presences::default(),
                id: id.clone(),
                agent,
            });
        }
        let pausing = {
            let mut m = self.presence.lock().unwrap();
            let p = m.entry(id.clone()).or_default();
            match agent {
                Some(i) => {
                    *p.attached.entry(i).or_default() += 1;
                    p.active_ms = Some(super::now_ms());
                }
                None => p.busy += 1,
            }
            p.pausing
        };
        let held = Held {
            map: self.presence.clone(),
            id: id.clone(),
            agent,
        };
        if pausing {
            drop(self.lock_for(id).lock().await);
        }
        self.wake(id).await?;
        Ok(held)
    }

    /// Starts paused sandbox `id` again and waits until it runs. Wakes that
    /// come together boot it once: each resume takes its lock, and the ones
    /// after the first find it no longer paused. A sandbox the host cannot
    /// back now stays paused, and the error says why.
    pub(super) async fn wake(self: &Arc<Self>, id: &WorkspaceId) -> anyhow::Result<()> {
        if self.get(id).is_none_or(|w| w.paused.is_none()) {
            return Ok(());
        }
        tracing::info!("{id}: starting again after its pause");
        let boot = tokio::spawn(self.clone().resume(id.clone(), Resume::Wake));
        if tokio::time::timeout(WAKE_WAIT, boot).await.is_err() {
            anyhow::bail!(
                "{id} was paused and is still starting after {} seconds; try again in a moment",
                WAKE_WAIT.as_secs()
            );
        }
        let w = self.require(id)?;
        if w.state != SandboxState::Running {
            anyhow::bail!(
                "{id} was paused and could not start again: {}",
                w.detail.as_deref().unwrap_or("no reason given")
            );
        }
        Ok(())
    }

    /// Stops sandbox `id`'s VM to give its memory back, keeping its disk,
    /// once its projects are saved, and marks it paused. Refused, with the
    /// reason, unless the pause rules allow it; checked again under the
    /// sandbox's lock, against what each agent's session says now, and
    /// after the checkpoint, so nothing that began meanwhile is cut off.
    pub(super) async fn pause(
        self: &Arc<Self>,
        id: &WorkspaceId,
        why: PauseReason,
    ) -> anyhow::Result<()> {
        self.accepting()?;
        let lock = self.lock_for(id);
        let _held = lock.lock().await;
        // What its agents left running now, not as of the last watchdog pass.
        if let Some(w) = self.get(id).filter(|w| w.state == SandboxState::Running) {
            self.look_at_left(&w).await;
        }
        let allowed = || -> anyhow::Result<Workspace> {
            let w = self.require(id)?;
            self.seen().check(&w, why).map_err(anyhow::Error::msg)?;
            Ok(w)
        };
        let w = allowed()?;
        // From here, a terminal, request or message for it waits for the
        // pause to end, then starts it again.
        let _pausing = self.begin_pausing(id).map_err(anyhow::Error::msg)?;
        for a in w
            .agents
            .iter()
            .filter(|a| !matches!(a.status, AgentStatus::Exited { .. }))
        {
            let agent = w.agent_id(a);
            let asked = tokio::time::timeout(ASK_WAIT, self.session_status(&agent)).await;
            let now = asked
                .unwrap_or_else(|_| Err(anyhow::anyhow!("its session did not answer")))
                .with_context(|| format!("{id} cannot be paused: asking agent {agent}"))?;
            if now != AgentStatus::Idle {
                anyhow::bail!("{id} cannot be paused: agent {agent} is {}", now.word());
            }
        }
        // A turn can end with work left running (a build, a watcher):
        // stopping the VM would cut it off. Asked before the checkpoint, so
        // a sandbox kept running by its work is not saved every few seconds,
        // and again after it, for work that began meanwhile.
        self.work_may_end(&w).await?;
        self.checkpoint_now(id)
            .await
            .with_context(|| format!("{id} cannot be paused: saving its projects"))?;
        let w = allowed()?;
        let ended = self.work_may_end(&w).await?;
        if !ended.is_empty() {
            tracing::info!(
                "{id}: quiet for {:?}; the pause ends what its agents left running: {}",
                self.idle_stray.unwrap_or_default(),
                ended.join("; ")
            );
        }
        self.stop_monitors(id);
        let stopped = async {
            let msb = self.msb_for(&w)?;
            self.chrome_save(&msb, &w).await;
            if let Err(e) = self.transcript_capture(id, false).await {
                tracing::warn!("transcript of {id} before its pause: {e:#}");
            }
            msb.stop(&id.sandbox_name()).await
        }
        .await;
        if let Err(e) = stopped {
            self.start_monitors(id);
            return Err(e.context(format!("{id} cannot be paused: stopping its VM")));
        }
        // Whatever the watchdog started again meanwhile.
        self.stop_monitors(id);
        let at_ms = super::now_ms();
        self.update(id, |w| {
            w.state = SandboxState::Stopped;
            w.detail = None;
            let ws = w.id.clone();
            for a in &mut w.agents {
                let agent = AgentId {
                    workspace: ws.clone(),
                    index: a.index,
                };
                let of = crate::pause::ended_of(&ended, &agent.to_string());
                a.ended_by_pause.extend(of);
            }
            w.paused = Some(Paused {
                at_ms,
                why,
                ended: ended.clone(),
            });
        });
        tracing::info!("{id}: paused ({why:?}); its disk is kept");
        Ok(())
    }

    /// Whether what runs in `w`'s agents' sessions lets a pause go ahead:
    /// nothing but their programs, or only work they left that is left
    /// over (the sandbox has been quiet for the stray time), for every
    /// pause alike (`pause::check`). The left-over work it ends, if any.
    async fn work_may_end(&self, w: &Workspace) -> anyhow::Result<Vec<String>> {
        let id = &w.id;
        match self.work_state(w, None).await {
            None => Ok(Vec::new()),
            Some(super::busy::Running::Left(work)) if self.seen().left_over.contains(id) => {
                Ok(work)
            }
            Some(running) => anyhow::bail!("{id} cannot be paused: {running}"),
        }
    }

    /// Marks a pause of `id` under way, unless a terminal, request or
    /// message for it began since it was checked.
    fn begin_pausing(&self, id: &WorkspaceId) -> Result<Pausing, String> {
        let mut m = self.presence.lock().unwrap();
        let p = m.entry(id.clone()).or_default();
        if p.busy > 0 || !p.attached.is_empty() {
            return Err(format!(
                "{id} cannot be paused: a terminal or a request to it has just begun"
            ));
        }
        p.pausing = true;
        Ok(Pausing {
            map: self.presence.clone(),
            id: id.clone(),
        })
    }

    /// Pauses every running sandbox with no activity for the idle time
    /// (`DINE_IDLE_PAUSE`).
    pub(super) async fn idle_loop(self: Arc<Self>) {
        let Some(after) = self.idle_pause else {
            tracing::info!("idle sandboxes are never paused (DINE_IDLE_PAUSE)");
            return;
        };
        // Often enough to answer tight memory within a few samples.
        let every = (after / 4).clamp(Duration::from_secs(1), Duration::from_secs(5));
        let after_ms = after.as_millis() as u64;
        loop {
            tokio::time::sleep(every).await;
            if self.draining() {
                continue;
            }
            let now = super::now_ms();
            let seen = self.seen();
            let running: Vec<Workspace> = self
                .workspaces
                .lock()
                .unwrap()
                .values()
                .filter(|w| w.state == SandboxState::Running)
                .cloned()
                .collect();
            for w in running {
                // Not looked at since dined started: looked at now, rather
                // than at the next watchdog pass.
                let seen = match seen.left.contains_key(&w.id) {
                    true => &seen,
                    false => {
                        self.look_at_left(&w).await;
                        &self.seen()
                    }
                };
                let still = now.saturating_sub(self.last_active(&w.id));
                let quiet = still >= after_ms;
                // Its agents' turns ended, and all that runs is what they
                // left, quiet for the stray time: it holds memory for
                // nothing, so it goes now rather than after the idle time.
                let only_left_over = seen.left_over.contains(&w.id)
                    && seen.has_left_work(&w.id)
                    && self
                        .idle_stray
                        .is_some_and(|d| still >= d.as_millis() as u64);
                if !(quiet || only_left_over) || seen.check(&w, PauseReason::Idle).is_err() {
                    continue;
                }
                match self.pause(&w.id, PauseReason::Idle).await {
                    Ok(()) if quiet => tracing::info!("{}: no activity for {after:?}", w.id),
                    Ok(()) => tracing::info!(
                        "{}: its agents idle, only what they left running in it, quiet for {:?}",
                        w.id,
                        self.idle_stray.unwrap_or_default()
                    ),
                    Err(e) => tracing::debug!("{}: not paused: {e:#}", w.id),
                }
            }
        }
    }

    /// Drops the page cache of each running sandbox quiet for
    /// `DINE_IDLE_RECLAIM` (10 minutes by default), or with no agent
    /// working while memory is tight, once per quiet stretch; never while an
    /// agent in it is working or starting. The guest frees those pages and its balloon device reports
    /// them, so the host gets them back while the sandbox keeps running;
    /// nothing in it stops, and files it reads again come from its disk.
    pub(super) async fn reclaim_loop(self: Arc<Self>) {
        let Some(after) = self.idle_reclaim else {
            return;
        };
        // Often enough to answer tight memory within a few samples.
        let every = (after / 4).clamp(Duration::from_secs(1), Duration::from_secs(5));
        let after_ms = after.as_millis() as u64;
        loop {
            tokio::time::sleep(every).await;
            if self.draining() {
                continue;
            }
            let now = super::now_ms();
            let running: Vec<Workspace> = self
                .workspaces
                .lock()
                .unwrap()
                .values()
                .filter(|w| w.state == SandboxState::Running)
                // A Sprite's memory is Fly.io's: nothing to take back here,
                // and looking in would wake it.
                .filter(|w| w.place.is_here())
                // An agent starting is not quiet either: its first status,
                // which may come long after the sandbox runs, is activity.
                .filter(|w| {
                    !w.agents
                        .iter()
                        .any(|a| matches!(a.status, AgentStatus::Working | AgentStatus::Starting))
                })
                .cloned()
                .collect();
            for w in running {
                let active = self.last_active(&w.id);
                let done = self
                    .presence
                    .lock()
                    .unwrap()
                    .get(&w.id)
                    .and_then(|p| p.reclaimed_after);
                // Tight memory takes it back now, whatever the quiet time.
                let tight = self.pressure() >= dine_proto::MemoryPressure::Tight;
                if (now.saturating_sub(active) < after_ms && !tight) || done == Some(active) {
                    continue;
                }
                let Ok(msb) = self.msb_for(&w) else { continue };
                let drop = "sync; echo 1 > /proc/sys/vm/drop_caches; echo 1 > /proc/sys/vm/compact_memory 2>/dev/null; true";
                match msb
                    .exec(
                        &w.id.sandbox_name(),
                        crate::sandbox::As::Root,
                        &["sh", "-c", drop],
                    )
                    .await
                {
                    Ok(_) => {
                        let mut m = self.presence.lock().unwrap();
                        m.entry(w.id.clone()).or_default().reclaimed_after = Some(active);
                    }
                    Err(e) => tracing::debug!("{}: page cache not dropped: {e:#}", w.id),
                }
            }
        }
    }

    /// Why no running sandbox may be paused for `why`, each in turn.
    pub(super) fn why_none_pausable(&self, why: PauseReason) -> String {
        let seen = self.seen();
        let no: Vec<String> = self
            .workspaces
            .lock()
            .unwrap()
            .values()
            .filter(|w| w.state == SandboxState::Running)
            .filter_map(|w| seen.check(w, why).err())
            .collect();
        match no.is_empty() {
            true => "each refused once its pause began (its agents said they were busy, or work runs in it)".into(),
            false => no.join("; "),
        }
    }

    /// Pauses the running sandbox that may be paused for `why` and has gone
    /// longest without activity, whatever the idle time; one serving a port
    /// only when no other can be. Returns it, or `None` when none could be.
    pub(crate) async fn pause_least_recent(
        self: &Arc<Self>,
        why: PauseReason,
    ) -> Option<WorkspaceId> {
        let seen = self.seen();
        let mut order: Vec<(bool, u64, WorkspaceId)> = self
            .workspaces
            .lock()
            .unwrap()
            .values()
            .filter(|w| seen.check(w, why).is_ok())
            .map(|w| (!seen.serving(w).is_empty(), 0, w.id.clone()))
            .collect();
        for o in &mut order {
            o.1 = self.last_active(&o.2);
        }
        order.sort();
        for (_, _, id) in order {
            match self.pause(&id, why).await {
                Ok(()) => return Some(id),
                Err(e) => tracing::debug!("{id}: not paused: {e:#}"),
            }
        }
        None
    }
}
