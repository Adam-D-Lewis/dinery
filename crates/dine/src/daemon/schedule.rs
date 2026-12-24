//! Scheduled work for agents. Every machine keeps the whole fleet's
//! schedules and runs (merged when machines sync, the newest copy winning).
//! Each run boots a new sandbox. A schedule is started by the machine it
//! names, or, for any machine, by the machine that saved it, which picks
//! where each run boots; that machine runs it.
//! The rules (when a schedule is due, how copies merge) are in
//! `dine_proto::schedule`.

use super::{Daemon, now, now_ms};
use crate::authz::Principal;
use crate::model::Workspace;
use crate::sandbox::As;
use dine_proto::schedule::{
    LONGEST_RUN_MS, Legacy, Room, Run, RunStatus, Schedule, StandIn, StoredSync, merge_rooms,
    merge_runs, merge_schedules, pick_machine, run_answer, run_output, sandboxes_to_remove,
};
use dine_proto::share::Access;
use dine_proto::term::TermFrame;
use dine_proto::{
    AgentId, AgentSpec, AgentStatus, AttachHello, ProjectSource, Request, Response, SandboxState,
    ScheduleSync, WorkspaceId, profile::Role,
};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;

/// How often the scheduler looks for due and waiting runs.
const TICK: Duration = Duration::from_secs(10);

/// The schedules file, with schedules from before every schedule booted a
/// new sandbox migrated (see `StoredSchedule::migrate`), the repos of
/// their workspaces in `here` taken from them; saved again when any was.
pub(super) fn load(path: &Path, here: &BTreeMap<WorkspaceId, Workspace>) -> ScheduleSync {
    let Some(stored) = std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice::<StoredSync>(&b).ok())
    else {
        return ScheduleSync::default();
    };
    let (sync, migrated) = stored.migrate(&|old| stand_in_of(here, old));
    if migrated {
        tracing::info!("schedules: moved schedules of existing workspaces to new sandboxes");
    }
    sync
}

/// The repos and agent of the workspace an old schedule worked in, when it
/// is in `here`.
fn stand_in_of(here: &BTreeMap<WorkspaceId, Workspace>, old: &Legacy) -> Option<StandIn> {
    let (ws, harness) = match old {
        Legacy::NewAgent {
            workspace, harness, ..
        } => (here.get(workspace)?, harness.clone()),
        Legacy::Agent { agent, .. } => {
            let w = here.get(&agent.workspace)?;
            let a = w.agents.iter().find(|a| a.index == agent.index)?;
            (w, a.harness.clone())
        }
    };
    let repos = ws
        .projects
        .iter()
        .filter_map(|p| match &p.source {
            ProjectSource::Git { url, .. } => Some(url.clone()),
            ProjectSource::Empty { .. } => None,
        })
        .collect();
    Some(StandIn { repos, harness })
}

fn zone(name: &str) -> Option<jiff::tz::TimeZone> {
    jiff::tz::TimeZone::get(name).ok()
}

fn offset_in(tz: &jiff::tz::TimeZone, unix: i64) -> i32 {
    jiff::Timestamp::from_second(unix)
        .map(|t| tz.to_offset(t).seconds())
        .unwrap_or(0)
}

/// The next time of `s` in its own zone.
fn next_of(s: &Schedule, runs: &[Run]) -> Option<u64> {
    let tz = zone(&s.tz)?;
    s.next_due(runs, &|t| offset_in(&tz, t))
}

pub(super) fn random_id() -> String {
    let mut b = [0u8; 6];
    getrandom::fill(&mut b).expect("system randomness");
    data_encoding::HEXLOWER.encode(&b)
}

/// A run that has not started yet.
fn queued(s: &Schedule, due: u64, manual: bool, now_ms: u64) -> Run {
    Run {
        id: random_id(),
        schedule: s.id.clone(),
        due,
        manual,
        created_ms: now_ms,
        started_ms: None,
        finished_ms: None,
        status: RunStatus::Queued,
        agent: None,
        message: None,
        answer: None,
        output: None,
        output_from: None,
        machine: None,
        note: None,
        updated_ms: now_ms,
        started_by: None,
    }
}

/// What a run changes once it has been looked at.
struct Step {
    status: RunStatus,
    agent: Option<AgentId>,
    message: Option<String>,
    /// The agent's final answer at the end of a finished run.
    answer: Option<String>,
    /// The agent's terminal text at the end of a finished run, when it
    /// gave no answer dine could read.
    output: Option<String>,
    /// The machine chosen to run it, which takes it from here.
    machine: Option<String>,
    /// What it started without, and why (`Run::note`).
    note: Option<String>,
}

impl Step {
    fn to(status: RunStatus, message: Option<&str>) -> Step {
        Step {
            status,
            agent: None,
            message: message.map(str::to_owned),
            answer: None,
            output: None,
            machine: None,
            note: None,
        }
    }

    /// Agent `agent` of a run started on `machine`, which said `notes`.
    fn started(agent: AgentId, machine: String, notes: Vec<String>) -> Step {
        Step {
            agent: Some(agent),
            machine: Some(machine),
            note: (!notes.is_empty()).then(|| notes.join(" ")),
            ..Step::to(RunStatus::Running, None)
        }
    }
}

impl Daemon {
    /// What `p` may do with `s`: their own, and what is shared with them.
    fn schedule_access(&self, p: &Principal, s: &Schedule) -> Access {
        self.item_access(p, s.owner.as_deref(), &s.shared)
    }

    /// Who run `r` of `s` starts as: whoever started it by hand, else the
    /// schedule's owner. Refused for a person no longer on the list, or a
    /// viewer now (`may_start_as`).
    pub(super) fn run_principal(&self, r: &Run, s: &Schedule) -> Result<Principal, String> {
        self.may_start_as(r.started_by.as_deref().or(s.owner.as_deref()))
    }

    /// `acting_as`, for something that starts, stops or changes agents:
    /// refused once the person is a viewer, so a demotion stops their
    /// schedules, workflows' runs and sandboxes' requests at once.
    pub(super) fn may_start_as(&self, owner: Option<&str>) -> Result<Principal, String> {
        match self.acting_as(owner)? {
            Principal::User {
                email,
                role: dine_proto::profile::Role::Viewer,
            } => Err(format!(
                "{email} is a viewer now: nothing of theirs starts, stops or changes agents"
            )),
            p => Ok(p),
        }
    }

    /// Who something recorded as `owner`'s acts as when it starts a
    /// sandbox: the person, with the role the list gives them now (refused
    /// when they are not on it), else the owner at the machine.
    pub(super) fn acting_as(&self, owner: Option<&str>) -> Result<Principal, String> {
        match owner {
            None | Some(dine_proto::notify::OWNER) => Ok(Principal::Owner),
            Some(email) => self.listed_person(email),
        }
    }

    pub(super) fn schedule_list(&self, p: &Principal) -> Response {
        let g = self.schedules.lock().unwrap();
        let schedules: Vec<Schedule> = g
            .schedules
            .iter()
            .filter(|s| !s.deleted && self.schedule_access(p, s) != Access::None)
            .cloned()
            .collect();
        let next = schedules
            .iter()
            .map(|s| (s.id.clone(), next_of(s, &g.runs)))
            .collect::<BTreeMap<_, _>>();
        // Each person's runs are their own.
        let runs = g
            .runs
            .iter()
            .filter(|r| {
                schedules
                    .iter()
                    .find(|s| s.id == r.schedule)
                    .is_some_and(|s| self.owns_run(p, r, s.owner.as_deref()))
            })
            .cloned()
            .collect();
        Response::Schedules {
            schedules,
            runs,
            next,
        }
    }

    pub(super) fn schedule_save(&self, mut s: Schedule, p: &Principal) -> anyhow::Result<Response> {
        let me = self.identity.public().to_string();
        let known = self.fleet.lock().unwrap().members().machines;
        let in_fleet = |m: &str| known.keys().any(|k| k.to_string() == m);
        // A custom agent's runs go where its definition says.
        if let Some(id) = s.target.agent_def.clone() {
            let def = self
                .agent_def(&id)
                .filter(|d| self.def_access(p, d) != Access::None)
                .ok_or_else(|| anyhow::anyhow!("no custom agent {id}"))?;
            s.target.machine = def.machine.clone();
        }
        s.machine = match &s.target.machine {
            Some(m) if in_fleet(m) => m.clone(),
            Some(m) => anyhow::bail!("no machine {m} in this fleet"),
            // Any machine: this one picks where each run boots.
            None => me,
        };
        // New files must be here; ones the saved copy already had may be elsewhere.
        let had: Vec<String> = self
            .schedules
            .lock()
            .unwrap()
            .schedules
            .iter()
            .find(|o| o.id == s.id)
            .map(|o| o.files.iter().map(|f| f.sha256.clone()).collect())
            .unwrap_or_default();
        let new: Vec<_> = s
            .files
            .iter()
            .filter(|f| !had.contains(&f.sha256))
            .cloned()
            .collect();
        self.check_files(&new)?;
        anyhow::ensure!(
            s.files.len() <= super::files::MAX_FILES,
            "at most {} files at once",
            super::files::MAX_FILES
        );
        s.check().map_err(anyhow::Error::msg)?;
        if zone(&s.tz).is_none() {
            anyhow::bail!("{:?} is not a time zone name like Europe/Lisbon", s.tz);
        }
        let (now_ms, email) = (now_ms(), p.email());
        s.shared =
            dine_proto::share::check(std::mem::take(&mut s.shared)).map_err(anyhow::Error::msg)?;
        self.schedule_edit(|g| {
            match g.schedules.iter().find(|o| o.id == s.id) {
                Some(old) if old.deleted => anyhow::bail!("schedule {} was deleted", s.id),
                Some(old) => {
                    if self.schedule_access(p, old) != Access::Edit {
                        anyhow::bail!("no schedule {}", s.id);
                    }
                    // Who it is shared with, and what it lends, are its
                    // owner's to set.
                    if !self.owns_item(p, old.owner.as_deref()) {
                        s.shared = old.shared.clone();
                        s.lend_credentials = old.lend_credentials;
                        s.auto_nudge = old.auto_nudge;
                    }
                    s.owner = old.owner.clone();
                    // New times count from now; edits that keep them keep their place.
                    s.created_ms = match old.when == s.when && old.tz == s.tz {
                        true => old.created_ms,
                        false => now_ms,
                    };
                    s.updated_ms = now_ms.max(old.updated_ms + 1);
                }
                None => {
                    s.owner = email;
                    s.created_ms = now_ms;
                    s.updated_ms = now_ms;
                }
            }
            s.deleted = false;
            merge_schedules(&mut g.schedules, std::slice::from_ref(&s));
            Ok(())
        })
    }

    pub(super) fn schedule_delete(&self, id: &str, p: &Principal) -> anyhow::Result<Response> {
        self.schedule_change(id, p, |s| s.deleted = true)
    }

    pub(super) fn schedule_pause(
        &self,
        id: &str,
        paused: bool,
        p: &Principal,
    ) -> anyhow::Result<Response> {
        self.schedule_change(id, p, |s| s.paused = paused)
    }

    fn schedule_change(
        &self,
        id: &str,
        p: &Principal,
        f: impl FnOnce(&mut Schedule),
    ) -> anyhow::Result<Response> {
        let now_ms = now_ms();
        self.schedule_edit(|g| {
            let s = g
                .schedules
                .iter_mut()
                .find(|s| s.id == id && !s.deleted)
                .ok_or_else(|| anyhow::anyhow!("no schedule {id}"))?;
            if self.schedule_access(p, s) != Access::Edit {
                anyhow::bail!("no schedule {id}");
            }
            f(s);
            s.updated_ms = now_ms.max(s.updated_ms + 1);
            Ok(())
        })
    }

    /// Queues one more run now. The machine that owns the schedule starts it.
    pub(super) fn schedule_run_now(&self, id: &str, p: &Principal) -> anyhow::Result<Response> {
        let now_ms = now_ms();
        self.schedule_edit(|g| {
            let s = g
                .schedules
                .iter()
                .find(|s| s.id == id && !s.deleted)
                .filter(|s| self.schedule_access(p, s) != Access::None)
                .ok_or_else(|| anyhow::anyhow!("no schedule {id}"))?;
            if let Some(why) = s.skip_reason(&g.runs) {
                anyhow::bail!("not run: {}", why.trim_start_matches("skipped: "));
            }
            let mut run = queued(s, now_ms / 1000, true, now_ms);
            run.started_by = Some(self.starter(p));
            g.runs.push(run);
            Ok(())
        })
    }

    /// Applies an edit under the lock, saves it, and tells the other machines
    /// and the runner.
    pub(super) fn schedule_edit(
        &self,
        f: impl FnOnce(&mut ScheduleSync) -> anyhow::Result<()>,
    ) -> anyhow::Result<Response> {
        {
            let mut g = self.schedules.lock().unwrap();
            f(&mut g)?;
            merge_runs(&mut g.runs, &[]);
            self.save_schedules(&g)?;
        }
        self.schedules_changed();
        Ok(Response::Ok)
    }

    fn save_schedules(&self, g: &ScheduleSync) -> anyhow::Result<()> {
        let db = self
            .db
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("schedules are kept on the fleet's control plane"))?;
        Ok(db.schedules_save(g)?)
    }

    /// Spreads the change to the other machines now, and wakes the runner.
    fn schedules_changed(&self) {
        self.fleet_changes.send_modify(|n| *n += 1);
        self.schedules_wake.notify_one();
    }

    /// What the fleet sync carries of schedules: only this machine's room
    /// for a new sandbox. The schedules themselves stay on the control plane.
    pub(super) fn schedule_sync(&self) -> ScheduleSync {
        let me = self.identity.public().to_string();
        ScheduleSync {
            rooms: [(me, self.my_room(now_ms()))].into(),
            ..Default::default()
        }
    }

    /// Takes another machine's room into account where runs boot. Anything
    /// else it says of schedules is an old machine's copy: the control
    /// plane imports those once (`control`), never through the sync.
    pub(super) fn merge_schedule_sync(&self, theirs: Option<ScheduleSync>) {
        let Some(theirs) = theirs else { return };
        // Rooms change all the time and wake nothing: they are read when a
        // run starts, and by any machine for where a sandbox can reach its
        // credentials (`fleet_lan`).
        merge_rooms(&mut self.schedules.lock().unwrap().rooms, &theirs.rooms);
    }

    /// Runs what is due, on this machine's schedules, until dined stops. A
    /// time that passed while dined was off runs once on the first tick.
    pub(super) async fn schedule_loop(self: Arc<Self>) {
        loop {
            self.schedule_tick().await;
            let _ = tokio::time::timeout(TICK, self.schedules_wake.notified()).await;
        }
    }

    async fn schedule_tick(self: &Arc<Self>) {
        let _turn = self.schedule_turn.lock().await;
        // Schedules fire on the control plane only, which has workers boot them.
        if self.draining() || !self.is_control_plane() {
            return;
        }
        let me = self.identity.public().to_string();
        let (now_s, now_m) = (now(), now_ms());
        let room = self.my_room(now_m);
        let mut dirty = {
            let mut g = self.schedules.lock().unwrap();
            g.rooms.insert(me.clone(), room);
            let due: Vec<Run> = g
                .schedules
                .iter()
                .filter_map(|s| {
                    let tz = zone(&s.tz)?;
                    let due = s.due_now(&g.runs, now_s, &|t| offset_in(&tz, t))?;
                    let mut run = queued(s, due, false, now_m);
                    if let Some(why) = s.skip_reason(&g.runs) {
                        run.status = RunStatus::Skipped;
                        run.message = Some(why);
                        run.finished_ms = Some(now_m);
                    }
                    Some(run)
                })
                .collect();
            let any = !due.is_empty();
            g.runs.extend(due);
            any
        };
        let (open, defs): (Vec<(Run, Option<Schedule>)>, _) = {
            let g = self.schedules.lock().unwrap();
            let open = g
                .runs
                .iter()
                .filter(|r| !r.status.finished())
                .map(|r| {
                    let s = g.schedules.iter().find(|s| s.id == r.schedule).cloned();
                    (r.clone(), s)
                })
                .collect();
            (open, g.agents.clone())
        };
        let work: Vec<(Run, Schedule)> = open
            .into_iter()
            .filter_map(|(r, s)| {
                // A custom agent's own start is watched like a run.
                let s = match s {
                    Some(s) => s,
                    None => self.def_schedule(&defs, &r)?,
                };
                Some((r, s))
            })
            .collect();
        for (run, s) in work {
            let Some(mut step) = self.advance(&run, &s, now_m).await else {
                continue;
            };
            // A worker's run comes back with its result already.
            if step.status.finished() && run.machine.as_ref().is_none_or(|m| *m == me) {
                self.finished_result(&run, &mut step).await;
            }
            dirty = true;
            self.apply_step(&run, &s, step);
        }
        self.remove_finished_sandboxes().await;
        if dirty {
            let g = self.schedules.lock().unwrap();
            if let Err(e) = self.save_schedules(&g) {
                tracing::error!("saving schedules: {e:#}");
            }
            drop(g);
            self.fleet_changes.send_modify(|n| *n += 1);
        }
    }

    /// Records a step on the run, and tells whoever saved it when it ends.
    fn apply_step(self: &Arc<Self>, run: &Run, s: &Schedule, step: Step) {
        let now_m = now_ms();
        let (started, finished) = (
            run.status == RunStatus::Queued && step.status == RunStatus::Running,
            step.status.finished(),
        );
        {
            let mut g = self.schedules.lock().unwrap();
            if let Some(r) = g.runs.iter_mut().find(|r| r.id == run.id) {
                r.status = step.status;
                r.agent = step.agent.clone().or(r.agent.clone());
                r.message = step.message.clone();
                r.answer = step.answer.clone().or(r.answer.take());
                r.output = step.output.clone().or(r.output.take());
                r.machine = step.machine.clone().or(r.machine.take());
                r.note = step.note.clone().or(r.note.take());
                if started {
                    r.started_ms = Some(now_m);
                }
                if finished {
                    r.finished_ms = Some(now_m);
                }
                r.updated_ms = now_m.max(r.updated_ms + 1);
            }
        }
        if finished {
            let output = step
                .answer
                .as_deref()
                .or(run.answer.as_deref())
                .or(step.output.as_deref())
                .or(run.output.as_deref());
            self.run_ended(s, run, step.status, step.message.as_deref(), output);
        }
    }

    /// What to do next with an unfinished run, if anything.
    async fn advance(self: &Arc<Self>, run: &Run, s: &Schedule, now_m: u64) -> Option<Step> {
        let fail = |status, why: &str| Some(Step::to(status, Some(why)));
        let me = self.identity.public().to_string();
        if let Some(m) = run.machine.as_ref().filter(|m| **m != me) {
            return self.advance_on(m, run, s, now_m).await;
        }
        if s.deleted && run.status == RunStatus::Queued {
            return fail(RunStatus::Failed, "the schedule was deleted");
        }
        if run.status == RunStatus::Running {
            return self.watch(run, now_m);
        }
        self.boot_run(run, s).await
    }

    /// An unfinished run a worker holds: boots it there, or asks how it goes.
    async fn advance_on(&self, m: &str, run: &Run, s: &Schedule, now_m: u64) -> Option<Step> {
        let worker = self.other_machines().into_iter().find(|x| x.id == m);
        let asked = match &worker {
            None => Err::<(), _>(anyhow::anyhow!("machine {m} left the fleet")),
            Some(w) => match run.status {
                RunStatus::Queued => {
                    let def = s
                        .target
                        .agent_def
                        .as_ref()
                        .and_then(|id| self.agent_def(id))
                        .map(Box::new);
                    let github = match self.grant_offer(m, run, s, def.as_deref()).await {
                        Ok(g) => g,
                        Err(e) => {
                            return Some(Step::to(RunStatus::Failed, Some(&format!("{e:#}"))));
                        }
                    };
                    let req = Request::RunStart {
                        run: Box::new(run.clone()),
                        schedule: Box::new(s.clone()),
                        def,
                        github,
                    };
                    match self.ask_peer(w, &req).await {
                        Ok(Response::Created { .. }) if answer_lost() => {
                            Err(anyhow::anyhow!("the answer was lost"))
                        }
                        Ok(Response::Created { agent, notes }) => {
                            return Some(Step::started(agent, m.to_owned(), notes));
                        }
                        // The worker refused it (no room, a bad repository).
                        Ok(Response::Error { message }) => {
                            return Some(Step::to(RunStatus::Failed, Some(&message)));
                        }
                        Ok(other) => Err(anyhow::anyhow!("unexpected reply {other:?}")),
                        Err(e) => Err(e),
                    }
                }
                _ => {
                    let req = Request::RunCheck {
                        run: Box::new(run.clone()),
                    };
                    match self.ask_peer(w, &req).await {
                        Ok(Response::RunReport { report: None }) => return None,
                        Ok(Response::RunReport { report: Some(r) }) => {
                            return Some(Step {
                                answer: r.answer,
                                output: r.output,
                                ..Step::to(r.status, r.message.as_deref())
                            });
                        }
                        Ok(other) => Err(anyhow::anyhow!("unexpected reply {other:?}")),
                        Err(e) => Err(e),
                    }
                }
            },
        };
        let e = asked.err()?;
        let name = worker.map_or_else(|| m.to_owned(), |w| w.name);
        let late = match run.status {
            RunStatus::Queued => now_m.saturating_sub(run.created_ms) > s.idle_wait_secs * 1000,
            _ => now_m.saturating_sub(run.started_ms.unwrap_or(run.created_ms)) > LONGEST_RUN_MS,
        };
        tracing::debug!("run {} on {name}: {e:#}", run.id);
        late.then(|| {
            Step::to(
                RunStatus::TimedOut,
                Some(&format!(
                    "machine {name} did not finish it: it is off or unreachable"
                )),
            )
        })
    }

    /// On a worker: boots a run the control plane picked this machine for.
    pub(super) async fn run_start(
        self: &Arc<Self>,
        run: Run,
        s: Schedule,
        def: Option<dine_proto::agents::AgentDef>,
        github: crate::github_limit::Swap,
    ) -> anyhow::Result<Response> {
        // The control plane sends a person's run once its own list has
        // them: one this machine's list does not have yet (just started,
        // or the person just added) takes the control plane's first.
        if let Some(email) = run.started_by.as_deref().or(s.owner.as_deref())
            && email != dine_proto::notify::OWNER
            && self.listed_person(email).is_err()
        {
            self.pull_cp_people().await;
        }
        // The control plane sends a start again when the answer to the last
        // did not reach it: one this machine began is not begun twice.
        let mut started = self.runs_started.lock().await;
        if let Some(agent) = started
            .get(&run.id)
            .filter(|a| self.get(&a.workspace).is_some())
        {
            return Ok(Response::Created {
                agent: agent.clone(),
                notes: Vec::new(),
            });
        }
        let step = match (&s.target.agent_def, def) {
            (Some(_), Some(def)) => self.boot_def_here(&run, &s, &def).await,
            (Some(id), None) => anyhow::bail!("the custom agent {id} was deleted"),
            (None, _) => self.boot_here(&run, &s, github).await,
        };
        match (step.agent, step.status) {
            (Some(agent), RunStatus::Running) => {
                // Only runs whose sandbox is still here can be sent again.
                started.retain(|_, a| self.get(&a.workspace).is_some());
                started.insert(run.id.clone(), agent.clone());
                Ok(Response::Created {
                    agent,
                    notes: step.note.into_iter().collect(),
                })
            }
            _ => anyhow::bail!(step.message.unwrap_or_else(|| "it did not start".into())),
        }
    }

    /// On a worker: how a run it holds goes, with its result once finished.
    pub(super) async fn run_check(&self, run: Run) -> anyhow::Result<Response> {
        let Some(mut step) = self.watch(&run, now_ms()) else {
            return Ok(Response::RunReport { report: None });
        };
        if step.status.finished() {
            self.finished_result(&run, &mut step).await;
        }
        Ok(Response::RunReport {
            report: Some(dine_proto::control::RunReport {
                status: step.status,
                message: step.message,
                answer: step.answer,
                output: step.output,
            }),
        })
    }

    /// On a worker: removes sandboxes of runs the control plane keeps no more.
    pub(super) async fn run_cleanup(
        &self,
        workspaces: Vec<WorkspaceId>,
    ) -> anyhow::Result<Response> {
        for ws in workspaces.into_iter().filter(|ws| self.get(ws).is_some()) {
            match self.remove(&ws, false).await {
                Ok(_) => tracing::info!("removed {ws}: its scheduled run finished"),
                Err(e) => tracing::warn!("removing {ws} after its scheduled run: {e:#}"),
            }
        }
        Ok(Response::Ok)
    }

    /// A running run: finished once its agent stops working.
    fn watch(&self, run: &Run, now_m: u64) -> Option<Step> {
        let fail = |status, why: &str| Some(Step::to(status, Some(why)));
        let id = run.agent.as_ref()?;
        let Some(w) = self.get(&id.workspace) else {
            return fail(RunStatus::Failed, "its sandbox was removed during the run");
        };
        if w.state == SandboxState::Failed {
            let why = w.detail.as_deref().unwrap_or("unknown");
            return fail(RunStatus::Failed, &format!("the sandbox failed: {why}"));
        }
        let Some(a) = w.agents.iter().find(|a| a.index == id.index) else {
            return fail(RunStatus::Failed, "the agent was removed");
        };
        let began = run.started_ms.unwrap_or(0);
        if now_m.saturating_sub(began) > LONGEST_RUN_MS {
            return fail(RunStatus::TimedOut, "still working after 12 hours");
        }
        if a.since.is_none_or(|t| t <= began) {
            return None;
        }
        match a.status {
            AgentStatus::Idle => fail(RunStatus::Succeeded, "the agent finished"),
            AgentStatus::NeedsInput => fail(RunStatus::Succeeded, "the agent needs input"),
            AgentStatus::Exited { code: 0 } => fail(RunStatus::Succeeded, "the agent exited"),
            AgentStatus::Exited { code } => fail(
                RunStatus::Failed,
                &format!("the agent exited with code {code}"),
            ),
            _ => None,
        }
    }

    /// A queued run: picks the machine it boots on, and boots its new
    /// sandbox when that is this one.
    async fn boot_run(self: &Arc<Self>, run: &Run, s: &Schedule) -> Option<Step> {
        if let Some(id) = &s.target.agent_def {
            return self.boot_def_run(run, s, id).await;
        }
        let me = self.identity.public().to_string();
        let target = match (&run.machine, &s.target.machine) {
            (Some(m), _) | (None, Some(m)) => m.clone(),
            (None, None) => {
                // Every machine gets credentials from the control plane, but
                // only some reach a service on a home network.
                let (home, networks) = match (&s.target.credentials, self.known_credentials().await)
                {
                    (Some(names), Ok(known)) => {
                        let granted: Vec<_> = known
                            .iter()
                            .filter(|c| names.contains(&c.name))
                            .cloned()
                            .collect();
                        (
                            self.home_hosts_of(names, &known),
                            crate::policy::networks_needed(&granted),
                        )
                    }
                    _ => (Vec::new(), Vec::new()),
                };
                let rooms = self.schedules.lock().unwrap().rooms.clone();
                match pick_machine(&rooms, now_ms(), &home, &networks) {
                    Some(m) => m,
                    None if !networks.is_empty() => {
                        let why = format!(
                            "no online machine of the fleet is on network {}, where its database lives",
                            networks.join(" and ")
                        );
                        return Some(Step::to(RunStatus::Failed, Some(&why)));
                    }
                    None if !home.is_empty() => {
                        let why = format!(
                            "no online machine of the fleet reaches {} on its home network",
                            home.join(", ")
                        );
                        return Some(Step::to(RunStatus::Failed, Some(&why)));
                    }
                    None => {
                        let why = "no machine of the fleet is online";
                        return Some(Step::to(RunStatus::Failed, Some(why)));
                    }
                }
            }
        };
        if target != me {
            // Ordered to boot it on the next pass (`advance_on`).
            self.schedules_wake.notify_one();
            return Some(Step {
                machine: Some(target),
                ..Step::to(RunStatus::Queued, None)
            });
        }
        let github = match self.run_principal(run, s) {
            Ok(who) => self.github_of_run(s, &who, false).await,
            Err(e) => Err(anyhow::anyhow!(e)),
        };
        Some(match github {
            Ok(g) => self.boot_here(run, s, g).await,
            Err(e) => Step::to(RunStatus::Failed, Some(&format!("{e:#}"))),
        })
    }

    /// Boots a plain scheduled run's new sandbox on this machine, with
    /// `github` in place of the GitHub connections it would get by default.
    async fn boot_here(
        self: &Arc<Self>,
        run: &Run,
        s: &Schedule,
        github: crate::github_limit::Swap,
    ) -> Step {
        let t = &s.target;
        let (repos, harness, prompt, size) = (&t.repos, &t.harness, &t.prompt, &t.size);
        let me = self.identity.public().to_string();
        let projects = repos
            .iter()
            .map(|url| ProjectSource::Git {
                url: url.clone(),
                branch: None,
            })
            .collect();
        let spec = AgentSpec {
            harness: harness.clone(),
            prompt: Some(prompt.clone()),
        };
        let who = match self.run_principal(run, s) {
            Ok(p) => p,
            Err(e) => return Step::to(RunStatus::Failed, Some(&e)),
        };
        if let Err(e) = self.fetch_files(&s.files).await {
            return Step::to(RunStatus::Failed, Some(&format!("{e:#}")));
        }
        let known = match self.known_credentials().await {
            Ok(k) => k,
            Err(e) => return Step::to(RunStatus::Failed, Some(&format!("{e:#}"))),
        };
        let (credentials, lent) = match self.run_credentials(s, &who, &known) {
            Ok(c) => c,
            Err(e) => return Step::to(RunStatus::Failed, Some(&format!("{e:#}"))),
        };
        let chrome = match self.chrome_choose_all(&t.browser_profiles, &who).await {
            Ok(c) => c,
            Err(e) => return Step::to(RunStatus::Failed, Some(&format!("{e:#}"))),
        };
        let files = s.files.clone();
        match self.new_workspace(
            projects,
            spec,
            credentials,
            &who,
            &known,
            super::lifecycle::Extras {
                size: *size,
                files,
                network: t.network.clone(),
                delegate: t.delegate,
                chrome,
                bare: t.bare,
                lent,
                proof: Some(dine_proto::control::GrantProof::Run {
                    run: run.id.clone(),
                }),
                github,
                ..Default::default()
            },
        ) {
            Ok((agent, notes)) => Step::started(agent, me, notes),
            Err(e) => Step::to(RunStatus::Failed, Some(&format!("{e:#}"))),
        }
    }

    /// The credentials a run of `s` by `who` names, by vault name (none:
    /// the defaults of `who`), and who lends them. Someone it is shared
    /// with runs it with their own, unless its owner lends its own.
    pub(super) fn run_credentials(
        &self,
        s: &Schedule,
        who: &Principal,
        known: &[crate::vault::Credential],
    ) -> anyhow::Result<(Option<Vec<String>>, Option<super::lifecycle::Lent>)> {
        let theirs = !self.owns_item(who, s.owner.as_deref());
        let lender = || super::lifecycle::Lent {
            owner: s.owner.clone(),
        };
        Ok(match (theirs, s.lend_credentials, &s.target.credentials) {
            (true, false, Some(ids)) => {
                let own = self.own_credentials(&s.name, ids, s.owner.as_deref(), who, known)?;
                (Some(own), None)
            }
            (true, true, Some(ids)) => (Some(self.lent(s.owner.as_deref(), ids)?), Some(lender())),
            (true, true, None) => (None, Some(lender())),
            (_, _, c) => (c.clone(), None),
        })
    }

    /// A queued run of a schedule that starts custom agent `id`: on the
    /// definition's machine (or this one when it has none), with exactly
    /// its settings and the schedule's prompt.
    async fn boot_def_run(self: &Arc<Self>, run: &Run, s: &Schedule, id: &str) -> Option<Step> {
        let me = self.identity.public().to_string();
        let Some(def) = self.agent_def(id) else {
            return Some(Step::to(
                RunStatus::Failed,
                Some(&format!("the custom agent {id} was deleted")),
            ));
        };
        let target = run
            .machine
            .clone()
            .or(def.machine.clone())
            .unwrap_or(s.machine.clone());
        if target != me {
            self.schedules_wake.notify_one();
            return Some(Step {
                machine: Some(target),
                ..Step::to(RunStatus::Queued, None)
            });
        }
        Some(self.boot_def_here(run, s, &def).await)
    }

    /// Boots a custom agent's scheduled run on this machine.
    async fn boot_def_here(
        self: &Arc<Self>,
        run: &Run,
        s: &Schedule,
        def: &dine_proto::agents::AgentDef,
    ) -> Step {
        let me = self.identity.public().to_string();
        let who = match self.run_principal(run, s) {
            Ok(p) => p,
            Err(e) => return Step::to(RunStatus::Failed, Some(&e)),
        };
        if let Err(e) = self.fetch_files(&s.files).await {
            return Step::to(RunStatus::Failed, Some(&format!("{e:#}")));
        }
        let prompt = Some(s.target.prompt.as_str());
        let proof = Some(dine_proto::control::GrantProof::Run {
            run: run.id.clone(),
        });
        match self
            .start_def(def, prompt, s.files.clone(), &who, proof)
            .await
        {
            Ok((agent, notes)) => Step::started(agent, me, notes),
            Err(e) => Step::to(RunStatus::Failed, Some(&format!("{e:#}"))),
        }
    }

    /// Who a schedule's runs act as: its owner with the role the fleet's
    /// list gives them, or the machine's owner.
    pub(super) fn owner_principal(&self, owner: Option<&str>) -> Principal {
        match owner {
            None => Principal::Owner,
            Some(email) => Principal::User {
                email: email.to_owned(),
                role: self
                    .profile()
                    .users
                    .get(email)
                    .copied()
                    .unwrap_or(Role::Member),
            },
        }
    }

    /// This machine's room for a new sandbox now.
    fn my_room(&self, now_m: u64) -> Room {
        let free_mib = crate::resize::machine(&self.msb.disk_dir()).memory_free_mib;
        // Every machine gets credentials from the control plane.
        Room {
            free_mib,
            credentials: Vec::new(),
            lan_hosts: self.machine_settings().lan_hosts,
            networks: self
                .machine_settings()
                .networks
                .into_iter()
                .map(|n| n.name)
                .collect(),
            at_ms: now_m,
        }
    }

    /// Every other machine's name and last room report.
    fn fleet_rooms(&self) -> Vec<(String, Room)> {
        let me = self.identity.public().to_string();
        let members = self.fleet.lock().unwrap().members();
        let rooms = self.schedules.lock().unwrap().rooms.clone();
        rooms
            .into_iter()
            .filter(|(id, _)| *id != me)
            .filter_map(|(id, r)| {
                let k: iroh::PublicKey = id.parse().ok()?;
                let (name, _) = members.machines.get(&k)?;
                Some((name.clone(), r))
            })
            .collect()
    }

    /// Every other machine's name and LAN hosts.
    pub(super) fn fleet_lan(&self) -> Vec<(String, Vec<String>)> {
        self.fleet_rooms()
            .into_iter()
            .map(|(n, r)| (n, r.lan_hosts))
            .collect()
    }

    /// Every other machine's name and networks.
    pub(super) fn fleet_networks(&self) -> Vec<(String, Vec<String>)> {
        self.fleet_rooms()
            .into_iter()
            .map(|(n, r)| (n, r.networks))
            .collect()
    }

    /// The hosts on a home network that `credentials` (names) need, as the
    /// fleet's LAN hosts say: only a machine listing them all reaches them.
    pub(super) fn home_hosts_of(
        &self,
        credentials: &[String],
        known: &[crate::vault::Credential],
    ) -> Vec<String> {
        let granted: Vec<_> = known
            .iter()
            .filter(|c| credentials.contains(&c.name))
            .cloned()
            .collect();
        let here = self.machine_settings().lan_hosts;
        let fleet = self.fleet_lan();
        crate::policy::home_hosts(
            &granted,
            fleet
                .iter()
                .map(|(_, l)| l.as_slice())
                .chain([here.as_slice()]),
        )
    }

    /// Removes the sandboxes on this machine that finished runs no longer
    /// keep. Each run's output was saved when it finished.
    async fn remove_finished_sandboxes(&self) {
        let gone: Vec<WorkspaceId> = {
            let g = self.schedules.lock().unwrap();
            g.schedules
                .iter()
                .flat_map(|s| sandboxes_to_remove(s, &g.runs))
                .collect()
        };
        let me = self.identity.public().to_string();
        let mut elsewhere: BTreeMap<String, Vec<WorkspaceId>> = BTreeMap::new();
        // Not with the schedules held: the pause rules read them with the
        // workspaces held.
        let away: Vec<&WorkspaceId> = gone.iter().filter(|ws| self.get(ws).is_none()).collect();
        {
            let g = self.schedules.lock().unwrap();
            for ws in away {
                let on = g
                    .runs
                    .iter()
                    .find(|r| r.agent.as_ref().is_some_and(|a| &a.workspace == ws))
                    .and_then(|r| r.machine.clone())
                    .filter(|m| *m != me);
                if let Some(m) = on {
                    elsewhere.entry(m).or_default().push(ws.clone());
                }
            }
        }
        for ws in gone.into_iter().filter(|ws| self.get(ws).is_some()) {
            match self.remove(&ws, false).await {
                Ok(_) => tracing::info!("removed {ws}: its scheduled run finished"),
                Err(e) => tracing::warn!("removing {ws} after its scheduled run: {e:#}"),
            }
        }
        for (m, workspaces) in elsewhere {
            if let Some(w) = self.other_machines().into_iter().find(|x| x.id == m) {
                let _ = self.ask_peer(&w, &Request::RunCleanup { workspaces }).await;
            }
        }
    }

    /// The plain text of an agent's terminal, if its sandbox answers.
    /// Sandboxes started before this existed have no such command: `None`.
    pub(super) async fn terminal_text(
        &self,
        w: &crate::model::Workspace,
        agent: &AgentId,
    ) -> Option<String> {
        let id = agent.to_string();
        let msb = self.msb_for(w).ok()?;
        msb.exec_limited(
            &w.id.sandbox_name(),
            As::Agent,
            &["dine-guest", "session", "screen", &id],
            Some(Duration::from_secs(10)),
        )
        .await
        .ok()
    }

    /// What a run that just finished produced: its agent's final answer
    /// from the harness's own transcript, or, for a harness that keeps none
    /// dine reads (or when it has no answer), its terminal from the reply on.
    async fn finished_result(&self, run: &Run, step: &mut Step) {
        let Some(agent) = step.agent.as_ref().or(run.agent.as_ref()).cloned() else {
            return;
        };
        let Some(w) = self.get(&agent.workspace) else {
            return;
        };
        step.answer = self.agent_answer(&w, &agent, run).await;
        if step.answer.is_none() {
            let text = self.terminal_text(&w, &agent).await;
            step.output = text.and_then(|t| run_output(&t, run.output_from.unwrap_or(0)));
        }
    }

    /// The agent's answer to the run's prompt, from its harness's own
    /// record. Its prompt came at or after the run started; a minute's
    /// leeway covers the sandbox's clock and an agent that took its prompt
    /// as it launched. `None` from an older sandbox without the command.
    async fn agent_answer(
        &self,
        w: &crate::model::Workspace,
        agent: &AgentId,
        run: &Run,
    ) -> Option<String> {
        let since = run
            .started_ms
            .unwrap_or(run.created_ms)
            .saturating_sub(60_000);
        self.answer_of(w, agent, since).await
    }

    /// The answer an agent ended its last turn with, from its harness's
    /// own record, when that turn's prompt came at or after `since_ms`
    /// (`Request::AgentAnswer`).
    pub(super) async fn answer_since(
        &self,
        agent: &AgentId,
        since_ms: u64,
    ) -> anyhow::Result<Option<String>> {
        let w = self.require(&agent.workspace)?;
        Ok(self.answer_of(&w, agent, since_ms).await)
    }

    async fn answer_of(
        &self,
        w: &crate::model::Workspace,
        agent: &AgentId,
        since_ms: u64,
    ) -> Option<String> {
        let a = w.agents.iter().find(|a| a.index == agent.index)?;
        let source = crate::harness::preset(&a.harness).ok()??.answer?;
        let since = since_ms.to_string();
        let id = agent.to_string();
        let msb = self.msb_for(w).ok()?;
        let text = msb
            .exec_limited(
                &w.id.sandbox_name(),
                As::Agent,
                &[
                    "dine-guest",
                    "session",
                    "answer",
                    &id,
                    source.name(),
                    &a.session_id,
                    &since,
                ],
                Some(Duration::from_secs(10)),
            )
            .await
            .ok()?;
        run_answer(&text)
    }

    /// Types a prompt into an agent's terminal as a paste, then Enter.
    pub(super) async fn type_prompt(
        &self,
        w: &crate::model::Workspace,
        agent: &AgentId,
        prompt: &str,
    ) -> anyhow::Result<()> {
        let text: String = prompt.chars().filter(|c| *c != '\x1b').collect();
        let paste = format!("\x1b[200~{text}\x1b[201~");
        self.press(w, agent, &[paste.as_bytes(), b"\r"]).await
    }

    /// Attaches to `agent`'s terminal as a typist and sends each of `keys`
    /// in turn, half a second apart, as a person at it would.
    pub(super) async fn press(
        &self,
        w: &crate::model::Workspace,
        agent: &AgentId,
        keys: &[&[u8]],
    ) -> anyhow::Result<()> {
        let id = agent.to_string();
        let mut child = self
            .msb_for(w)?
            .exec_stream(
                &w.id.sandbox_name(),
                As::Agent,
                &["dine-guest", "session", "attach", &id],
            )
            .await?;
        let mut stdin = child.stdin.take().expect("piped");
        if let Some(mut out) = child.stdout.take() {
            tokio::spawn(async move {
                let _ = tokio::io::copy(&mut out, &mut tokio::io::sink()).await;
            });
        }
        // Size 0 by 0 leaves the terminal as the people watching it have it.
        let hello = AttachHello {
            interactive: true,
            cols: 0,
            rows: 0,
            activity: false,
            proofs: false,
            from: None,
        };
        let result = async {
            stdin.write_all(&TermFrame::Hello(hello).encode()).await?;
            for k in keys {
                for f in TermFrame::data_frames(k) {
                    stdin.write_all(&f.encode()).await?;
                }
                stdin.flush().await?;
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            anyhow::Ok(())
        }
        .await;
        let _ = child.kill().await;
        result
    }
}

/// Tests only: the worker's answer to a run's start counts as lost, once,
/// while the file `DINE_TEST_LOSE_RUN_START` names exists (it is removed),
/// as when the link to the worker went quiet after the worker began it.
fn answer_lost() -> bool {
    std::env::var_os("DINE_TEST_LOSE_RUN_START")
        .filter(|_| cfg!(debug_assertions))
        .is_some_and(|f| std::fs::remove_file(f).is_ok())
}
