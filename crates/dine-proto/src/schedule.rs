//! Scheduled work for agents: the pure rules (when a schedule next fires,
//! whether it is due, how copies on different machines merge). dined runs
//! them; time zones come in as a function from a Unix time to the zone's
//! UTC offset, so these rules need no time zone database.

use crate::{AgentId, Harness, WorkspaceId};
use serde::{Deserialize, Serialize};

/// The longest prompt a schedule carries, in bytes.
pub const MAX_PROMPT: usize = 32 * 1024;
/// Runs kept per schedule.
pub const KEEP_RUNS: usize = 30;
/// A run whose agent has not stopped working after this long is given up on.
pub const LONGEST_RUN_MS: u64 = 12 * 3600 * 1000;
/// How long a prompt waits for an idle agent, unless the schedule says.
pub const DEFAULT_IDLE_WAIT_SECS: u64 = 3600;

/// UTC offset in seconds of a zone at a Unix time.
pub type Offset<'a> = &'a dyn Fn(i64) -> i32;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cron {
    minutes: u64,
    hours: u32,
    days: u32,
    months: u16,
    weekdays: u8,
    /// Day of month and day of week were both restricted: either matches.
    either_day: bool,
}

impl Cron {
    pub fn parse(expr: &str) -> Result<Cron, String> {
        let f: Vec<&str> = expr.split_whitespace().collect();
        if f.len() != 5 {
            return Err(format!(
                "a schedule needs 5 fields (minute hour day month weekday), not {}",
                f.len()
            ));
        }
        let minutes = field(f[0], 0, 59, "minute")?;
        let hours = field(f[1], 0, 23, "hour")?;
        let days = field(f[2], 1, 31, "day of month")?;
        let months = field(f[3], 1, 12, "month")?;
        let mut weekdays = field(f[4], 0, 7, "weekday")?;
        // 7 is Sunday too.
        if weekdays & (1 << 7) != 0 {
            weekdays = weekdays & !(1 << 7) | 1;
        }
        Ok(Cron {
            minutes,
            hours: hours as u32,
            days: days as u32,
            months: months as u16,
            weekdays: weekdays as u8,
            either_day: !f[2].starts_with('*') && !f[4].starts_with('*'),
        })
    }

    fn day_matches(&self, days_since_epoch: i64) -> bool {
        let (_, month, day) = civil_from_days(days_since_epoch);
        if self.months & (1 << month) == 0 {
            return false;
        }
        let by_day = self.days & (1 << day) != 0;
        let by_weekday = self.weekdays & (1 << (days_since_epoch + 4).rem_euclid(7)) != 0;
        match self.either_day {
            true => by_day || by_weekday,
            false => by_day && by_weekday,
        }
    }

    /// The first matching minute strictly after `after` (Unix seconds), in
    /// the zone `offset` describes.
    pub fn next_after(&self, after: u64, offset: Offset) -> Option<u64> {
        let after = after as i64;
        let local = after + offset(after) as i64;
        let start = (local.div_euclid(60) + 1) * 60;
        let day0 = start.div_euclid(86_400);
        // Long enough to reach a 29 February from any date.
        for d in 0..366 * 5 {
            let day = day0 + d;
            if !self.day_matches(day) {
                continue;
            }
            let from = if d == 0 {
                (start - day * 86_400) / 60
            } else {
                0
            };
            for hour in (from / 60)..24 {
                if self.hours & (1 << hour) == 0 {
                    continue;
                }
                for minute in 0..60 {
                    if self.minutes & (1 << minute) == 0 || hour * 60 + minute < from {
                        continue;
                    }
                    let utc = local_to_utc(day * 86_400 + hour * 3600 + minute * 60, offset);
                    if utc > after {
                        return Some(utc as u64);
                    }
                }
            }
        }
        None
    }
}

/// The Unix time at which a zone's clock shows `local` (seconds counted as
/// if the zone were UTC). A time the clock skips lands just after the gap.
fn local_to_utc(local: i64, offset: Offset) -> i64 {
    let guess = local - offset(local) as i64;
    local - offset(guess) as i64
}

/// One cron field as a bit set over `lo..=hi`.
fn field(text: &str, lo: u32, hi: u32, what: &str) -> Result<u64, String> {
    let bad = |why: &str| format!("{what} field {text:?}: {why}");
    let mut set = 0u64;
    for part in text.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((r, s)) => (
                r,
                s.parse::<u32>().map_err(|_| bad("step is not a number"))?,
            ),
            None => (part, 1),
        };
        if step == 0 {
            return Err(bad("step must be at least 1"));
        }
        let number = |n: &str| -> Result<u32, String> {
            let v: u32 = n.parse().map_err(|_| bad("not a number"))?;
            match (lo..=hi).contains(&v) {
                true => Ok(v),
                false => Err(bad(&format!("must be {lo} to {hi}"))),
            }
        };
        let (from, to) = match range {
            "*" => (lo, if hi == 7 { 6 } else { hi }),
            r => match r.split_once('-') {
                Some((a, b)) => (number(a)?, number(b)?),
                None => {
                    let v = number(r)?;
                    (v, if part.contains('/') { hi } else { v })
                }
            },
        };
        if from > to {
            return Err(bad("the range runs backwards"));
        }
        let mut v = from;
        while v <= to {
            set |= 1 << v;
            v += step;
        }
    }
    Ok(set)
}

/// Days since 1970-01-01 to (year, month, day). Howard Hinnant's algorithm.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum When {
    /// Once, at a Unix time in seconds.
    At { at: u64 },
    /// A five-field cron expression, in the schedule's time zone.
    Cron { expr: String },
}

/// What each run does: boots a new sandbox, like `dine new`, and starts
/// the agent in it with the prompt. Nothing has to exist beforehand.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename = "new_sandbox")]
pub struct Target {
    /// Git addresses to clone. None: one empty project.
    #[serde(default)]
    pub repos: Vec<String>,
    pub harness: Harness,
    pub prompt: String,
    /// Credentials to grant, as `Request::New` takes them: `None`
    /// grants the machine's defaults.
    #[serde(default)]
    pub credentials: Option<Vec<String>>,
    /// The machine id to boot on; `None`: the fleet machine with the
    /// most free memory when the run starts.
    #[serde(default)]
    pub machine: Option<String>,
    /// CPUs and memory; `None`: the size `dine new` gives.
    #[serde(default)]
    pub size: Option<Size>,
    #[serde(default)]
    pub keep: Keep,
    /// Which hosts each run's sandbox can reach; `None`: the owner's
    /// default when the run starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<crate::Network>,
    /// A custom agent (`agents::AgentDef` id) each run starts with exactly
    /// its settings; then only `prompt` (empty: the definition's) is the
    /// schedule's, and the repositories, agent, credentials, machine, size
    /// and network above are ignored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_def: Option<String>,
    /// Levels of agents the run's agents may start with `dine`, as
    /// `Request::New` takes it: 0 (the default) none.
    #[serde(default)]
    pub delegate: u8,
    /// The Chrome profiles (names) each run gets, each in a Chrome of its
    /// own: the schedule owner's own profiles of those names. Empty: none.
    #[serde(
        default,
        alias = "browser_profile",
        deserialize_with = "crate::browser::one_or_many",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub browser_profiles: Vec<String>,
    /// Each run's sandbox is bare (`crate::bare`), as `Request::New` takes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bare: Option<crate::bare::Bare>,
    /// What each run may do on GitHub, as `Request::New` takes it. Without
    /// it, a GitHub App connection a run gets, by default or by name,
    /// reaches the repositories above and no others.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github: Option<crate::github_access::Ask>,
}

/// A sandbox's CPUs and memory; an unset one keeps `dine new`'s size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Size {
    pub cpus: Option<u32>,
    pub memory_mib: Option<u32>,
}

/// What happens to the sandboxes of finished runs. The run record keeps
/// the run's output either way.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Keep {
    /// Deleted as soon as the run finishes.
    #[default]
    Delete,
    /// The newest `n` finished runs' sandboxes are kept.
    Last {
        n: u32,
    },
    All,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "StoredSchedule")]
pub struct Schedule {
    pub id: String,
    pub name: String,
    /// The machine that starts its runs: the one each run boots on, or
    /// for any machine, the one it was saved on, which picks where.
    pub machine: String,
    pub target: Target,
    pub when: When,
    /// The owner's IANA time zone, for example `Europe/Lisbon`.
    pub tz: String,
    pub paused: bool,
    /// Longest wait for another machine to start a run handed to it.
    pub idle_wait_secs: u64,
    pub created_ms: u64,
    /// Last edit; the newest copy wins when machines compare.
    pub updated_ms: u64,
    /// Removed. Kept so the removal reaches every machine.
    pub deleted: bool,
    pub owner: Option<String>,
    /// A run may start while the last one is still going. Off, a time
    /// that comes while a run is going is skipped.
    #[serde(default)]
    pub overlap: bool,
    /// Files sent with `FileUpload`, written into the run's sandbox before
    /// the prompt is sent; their paths are added to it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<crate::files::Attachment>,
    /// Who else may see and run it, or change it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shared: Vec<crate::share::With>,
    /// Runs others start use its own credentials, not theirs. Only its
    /// owner sets it.
    #[serde(default)]
    pub lend_credentials: bool,
    /// dine may type into its runs' agents on its own: continue a turn an
    /// error or a restart cut short, and ask for finished work to be
    /// pushed. Off unless its owner turns it on: otherwise dine only shows
    /// these on the agent for its owner to send.
    #[serde(default)]
    pub auto_nudge: bool,
}

/// A schedule as any version saved it. Before every schedule booted a new
/// sandbox, one could prompt an existing agent or start one in an existing
/// workspace; those are read only to be migrated.
#[derive(Debug, Clone, Deserialize)]
pub struct StoredSchedule {
    id: String,
    name: String,
    machine: String,
    target: StoredTarget,
    when: When,
    tz: String,
    paused: bool,
    idle_wait_secs: u64,
    created_ms: u64,
    updated_ms: u64,
    deleted: bool,
    owner: Option<String>,
    #[serde(default)]
    overlap: bool,
    /// Recorded for a schedule that worked in an existing workspace.
    #[serde(default)]
    stand_in: Option<StandIn>,
    #[serde(default)]
    files: Vec<crate::files::Attachment>,
    #[serde(default)]
    shared: Vec<crate::share::With>,
    #[serde(default)]
    lend_credentials: bool,
    #[serde(default)]
    auto_nudge: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum StoredTarget {
    // First: a new-agent record would also read as a new sandbox.
    Legacy(Legacy),
    NewSandbox(Box<Target>),
}

/// What an old schedule did in an existing workspace.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Legacy {
    /// Started a new agent in the workspace.
    NewAgent {
        workspace: WorkspaceId,
        harness: Harness,
        prompt: String,
    },
    /// Sent a prompt to the agent once it was idle.
    Agent { agent: AgentId, prompt: String },
}

impl StoredSchedule {
    pub fn is_legacy(&self) -> bool {
        matches!(self.target, StoredTarget::Legacy(_))
    }

    /// The schedule in today's form. One that worked in an existing
    /// workspace boots a new sandbox each run on that workspace's machine,
    /// deleted when the run finishes, with the same prompt. Its repos and
    /// agent come from `live` (the workspace, while this machine has it),
    /// else from what was recorded when it was saved, else none and the
    /// agent it started (Claude Code for a prompted agent). A copy taken
    /// from the live workspace is made newer, so it wins over the copies
    /// other machines migrate from the recording.
    pub fn migrate(self, live: &dyn Fn(&Legacy) -> Option<StandIn>) -> Schedule {
        let mut updated_ms = self.updated_ms;
        let target = match self.target {
            StoredTarget::NewSandbox(t) => *t,
            StoredTarget::Legacy(old) => {
                let found = live(&old);
                if found.is_some() {
                    updated_ms += 1;
                }
                let (own_harness, prompt) = match old {
                    Legacy::NewAgent {
                        harness, prompt, ..
                    } => (Some(harness), prompt),
                    Legacy::Agent { prompt, .. } => (None, prompt),
                };
                let StandIn { repos, harness } =
                    found.or(self.stand_in).unwrap_or_else(|| StandIn {
                        repos: Vec::new(),
                        harness: own_harness.unwrap_or(Harness::Claude),
                    });
                Target {
                    repos,
                    harness,
                    prompt,
                    credentials: None,
                    machine: Some(self.machine.clone()),
                    size: None,
                    keep: Keep::Delete,
                    network: None,
                    agent_def: None,
                    delegate: 0,
                    browser_profiles: vec![],
                    bare: None,
                    github: None,
                }
            }
        };
        Schedule {
            id: self.id,
            name: self.name,
            machine: self.machine,
            target,
            when: self.when,
            tz: self.tz,
            paused: self.paused,
            idle_wait_secs: self.idle_wait_secs,
            created_ms: self.created_ms,
            updated_ms,
            deleted: self.deleted,
            owner: self.owner,
            overlap: self.overlap,
            files: self.files,
            shared: self.shared,
            lend_credentials: self.lend_credentials,
            auto_nudge: self.auto_nudge,
        }
    }
}

/// Read without a workspace to look at: an old schedule takes its recording.
impl From<StoredSchedule> for Schedule {
    fn from(s: StoredSchedule) -> Schedule {
        s.migrate(&|_| None)
    }
}

/// A schedules file as any version saved it.
#[derive(Debug, Clone, Deserialize)]
pub struct StoredSync {
    pub schedules: Vec<StoredSchedule>,
    pub runs: Vec<Run>,
    #[serde(default)]
    pub rooms: std::collections::BTreeMap<String, Room>,
    #[serde(default)]
    pub agents: Vec<crate::agents::AgentDef>,
}

impl StoredSync {
    /// Today's form (see `StoredSchedule::migrate`), and whether any
    /// schedule was migrated.
    pub fn migrate(self, live: &dyn Fn(&Legacy) -> Option<StandIn>) -> (crate::ScheduleSync, bool) {
        let changed = self.schedules.iter().any(StoredSchedule::is_legacy);
        let schedules = self
            .schedules
            .into_iter()
            .map(|s| s.migrate(live))
            .collect();
        let sync = crate::ScheduleSync {
            schedules,
            runs: self.runs,
            rooms: self.rooms,
            agents: self.agents,
        };
        (sync, changed)
    }
}

/// What an old schedule's workspace held, to rebuild it in a new sandbox.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct StandIn {
    /// Git addresses of its projects.
    pub repos: Vec<String>,
    pub harness: Harness,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    /// Waiting for the agent to be idle.
    Queued,
    Running,
    Succeeded,
    Failed,
    /// The agent never became idle within the wait.
    TimedOut,
    /// Not started: the schedule's last run was still going.
    Skipped,
}

impl RunStatus {
    pub fn finished(self) -> bool {
        !matches!(self, RunStatus::Queued | RunStatus::Running)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Run {
    pub id: String,
    pub schedule: String,
    /// The scheduled time, Unix seconds.
    pub due: u64,
    /// Started by hand ("run now"): does not move the schedule on.
    pub manual: bool,
    pub created_ms: u64,
    pub started_ms: Option<u64>,
    pub finished_ms: Option<u64>,
    pub status: RunStatus,
    pub agent: Option<AgentId>,
    pub message: Option<String>,
    /// The agent's final answer, the Markdown it wrote, read from its own
    /// transcript when the run finished (see `run_answer`). Absent for a
    /// harness that keeps no transcript dine reads, and on older runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    /// The end of the agent's terminal when the run finished: kept only
    /// when there is no `answer`, for a harness that keeps no transcript
    /// dine reads (or an agent started before dine read it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    /// Lines the agent's terminal already held when a prompt was sent to it,
    /// so `output` starts at the reply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_from: Option<u32>,
    /// The machine that runs it, when not the schedule's: where a new
    /// sandbox was chosen to boot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    /// How the run differed from what its schedule said: what it started
    /// without and why, or (on runs from before every one booted a new
    /// sandbox) that its schedule's workspace was gone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub updated_ms: u64,
    /// Whose run it is (`Profile::person_key`), when someone started it by
    /// hand; `None`: its schedule's (or definition's) owner, at its time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_by: Option<String>,
}

impl Run {
    /// Why the schedule's own machine gives up on a run it handed to
    /// another machine: that machine never started it within the
    /// schedule's wait, or never finished it within `LONGEST_RUN_MS`
    /// (it went off, or left the fleet).
    pub fn abandoned(&self, s: &Schedule, now_ms: u64) -> Option<String> {
        let elsewhere = self.machine.as_ref().filter(|m| **m != s.machine)?;
        let late = match self.status {
            RunStatus::Queued => now_ms.saturating_sub(self.created_ms) > s.idle_wait_secs * 1000,
            RunStatus::Running => {
                now_ms.saturating_sub(self.started_ms.unwrap_or(self.created_ms)) > LONGEST_RUN_MS
            }
            _ => false,
        };
        late.then(|| format!("machine {elsewhere} did not finish it: it is off or unreachable"))
    }
}

/// The most lines and bytes of a run's output that are kept.
pub const MAX_OUTPUT_LINES: usize = 400;
pub const MAX_OUTPUT_BYTES: usize = 32 * 1024;

/// A run's output from the agent's terminal text: the lines after the first
/// `from`, the end of them when there are too many. `None` when blank.
pub fn run_output(text: &str, from: u32) -> Option<String> {
    let all: Vec<&str> = text.trim_end().lines().collect();
    // A terminal that was redrawn can hold fewer lines than before: show it all.
    let start = match (from as usize) < all.len() {
        true => from as usize,
        false => 0,
    };
    let from_reply = &all[start..];
    let mut lines = &from_reply[from_reply.len().saturating_sub(MAX_OUTPUT_LINES)..];
    let mut out = lines.join("\n");
    while out.len() > MAX_OUTPUT_BYTES && lines.len() > 1 {
        lines = &lines[1..];
        out = lines.join("\n");
    }
    if out.len() > MAX_OUTPUT_BYTES {
        let mut cut = out.len() - MAX_OUTPUT_BYTES;
        while !out.is_char_boundary(cut) {
            cut += 1;
        }
        out = out[cut..].to_owned();
    }
    (!out.trim().is_empty()).then_some(out)
}

/// The most of an answer that is kept: room for any answer a person would
/// read, while every run still syncs to every machine.
pub const MAX_ANSWER_BYTES: usize = 128 * 1024;
/// Ends an answer that was longer than `MAX_ANSWER_BYTES`.
pub const ANSWER_CUT: &str = "\n\n*The answer was longer than 128 KiB; the rest was not kept.*";

/// The agent's answer as kept with its run: trimmed, `None` when blank, and
/// cut at the last line that fits when too long, saying so.
pub fn run_answer(text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    if text.len() <= MAX_ANSWER_BYTES {
        return Some(text.to_owned());
    }
    let mut end = MAX_ANSWER_BYTES - ANSWER_CUT.len();
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let end = text[..end].rfind('\n').unwrap_or(end);
    Some(format!("{}{ANSWER_CUT}", &text[..end]))
}

impl Schedule {
    /// Why the schedule cannot run, if it cannot.
    pub fn check(&self) -> Result<(), String> {
        if self.id.is_empty() || self.machine.is_empty() || self.tz.is_empty() {
            return Err("a schedule needs an id, a machine and a time zone".into());
        }
        if self.name.chars().count() > 80 {
            return Err("a schedule's name has at most 80 characters".into());
        }
        let prompt = &self.target.prompt;
        // A custom agent brings its own default prompt.
        if prompt.trim().is_empty() && self.target.agent_def.is_none() {
            return Err("a schedule needs a prompt".into());
        }
        if prompt.len() > MAX_PROMPT {
            return Err(format!("the prompt is longer than {MAX_PROMPT} bytes"));
        }
        if !(60..=7 * 86_400).contains(&self.idle_wait_secs) {
            return Err("the wait for an idle agent is 1 minute to 7 days".into());
        }
        if let When::Cron { expr } = &self.when {
            Cron::parse(expr)?;
        }
        if let Keep::Last { n } = self.target.keep
            && !(1..=KEEP_RUNS as u32).contains(&n)
        {
            return Err(format!(
                "keep the sandboxes of the last 1 to {KEEP_RUNS} runs, or all, or none"
            ));
        }
        if let Some(g) = &self.target.github {
            g.access.check()?;
            for r in &g.repos {
                crate::github_access::repo(r)?;
            }
        }
        Ok(())
    }

    /// Why a run due now must not start: the last one is still going and
    /// runs of this schedule may not overlap.
    pub fn skip_reason(&self, runs: &[Run]) -> Option<String> {
        if self.overlap {
            return None;
        }
        runs.iter()
            .any(|r| r.schedule == self.id && !r.status.finished())
            .then(|| "skipped: the last run was still going".to_owned())
    }

    /// The next time it fires after its last scheduled run, in Unix seconds.
    /// `None` when it has nothing left (a one-time schedule that ran).
    pub fn next_due(&self, runs: &[Run], offset: Offset) -> Option<u64> {
        if self.paused || self.deleted {
            return None;
        }
        let mut own = runs.iter().filter(|r| r.schedule == self.id && !r.manual);
        match &self.when {
            When::At { at } => own.next().is_none().then_some(*at),
            When::Cron { expr } => {
                let cursor = own.map(|r| r.created_ms).fold(self.created_ms, u64::max) / 1000;
                Cron::parse(expr).ok()?.next_after(cursor, offset)
            }
        }
    }

    /// The time to run now, if one is due: a schedule that missed several
    /// times while the machine was off runs once.
    pub fn due_now(&self, runs: &[Run], now: u64, offset: Offset) -> Option<u64> {
        self.next_due(runs, offset).filter(|due| *due <= now)
    }
}

fn newer<T: Serialize>(theirs: &T, mine: &T, theirs_at: u64, mine_at: u64) -> bool {
    // The same stamp on both: the larger text wins, the same on every machine.
    (theirs_at, serde_json::to_string(theirs).unwrap_or_default())
        > (mine_at, serde_json::to_string(mine).unwrap_or_default())
}

/// Folds `theirs` into `mine`, the newest copy of each schedule winning.
/// Returns whether anything changed.
pub fn merge_schedules(mine: &mut Vec<Schedule>, theirs: &[Schedule]) -> bool {
    let mut changed = false;
    for t in theirs {
        match mine.iter_mut().find(|m| m.id == t.id) {
            Some(m) if newer(t, m, t.updated_ms, m.updated_ms) => {
                *m = t.clone();
                changed = true;
            }
            Some(_) => {}
            None => {
                mine.push(t.clone());
                changed = true;
            }
        }
    }
    changed
}

/// Folds `theirs` into `mine` by run id, the later update winning, and keeps
/// the newest `KEEP_RUNS` of each schedule. Returns whether anything changed.
pub fn merge_runs(mine: &mut Vec<Run>, theirs: &[Run]) -> bool {
    let mut changed = false;
    for t in theirs {
        match mine.iter_mut().find(|m| m.id == t.id) {
            Some(m) if newer(t, m, t.updated_ms, m.updated_ms) => {
                *m = t.clone();
                changed = true;
            }
            Some(_) => {}
            None => {
                mine.push(t.clone());
                changed = true;
            }
        }
    }
    let before = mine.len();
    mine.sort_by(|a, b| {
        (&b.schedule, b.created_ms, &b.id).cmp(&(&a.schedule, a.created_ms, &a.id))
    });
    let mut seen: std::collections::HashMap<String, usize> = Default::default();
    mine.retain(|r| {
        let n = seen.entry(r.schedule.clone()).or_default();
        *n += 1;
        *n <= KEEP_RUNS
    });
    changed || mine.len() != before
}

/// The sandboxes of `s`'s finished runs that its keep rule lets go, newest
/// first. Only sandboxes runs booted count; such a run records the machine
/// it booted on. Runs from before every schedule booted its own sandbox
/// worked in an existing workspace, which is never let go. A run still
/// going keeps its sandbox.
pub fn sandboxes_to_remove(s: &Schedule, runs: &[Run]) -> Vec<WorkspaceId> {
    let mut done: Vec<&Run> = runs
        .iter()
        .filter(|r| r.schedule == s.id && r.status.finished() && r.machine.is_some())
        .collect();
    done.sort_by(|a, b| (b.created_ms, &b.id).cmp(&(a.created_ms, &a.id)));
    let kept = match s.target.keep {
        Keep::Delete => 0,
        Keep::Last { n } => n as usize,
        Keep::All => return Vec::new(),
    };
    done.into_iter()
        .skip(kept)
        .filter_map(|r| r.agent.as_ref().map(|a| a.workspace.clone()))
        .collect()
}

/// What a machine last said about its room for a new sandbox. Machines
/// pass these on with schedules, so the machine that starts a run can pick
/// where it boots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Room {
    /// Memory free right now, in MiB.
    pub free_mib: u32,
    /// The names of the credentials it stores. Empty since every machine
    /// gets credentials from the control plane; kept for older machines.
    pub credentials: Vec<String>,
    /// Its LAN hosts (`MachineSettings::lan_hosts`): what its sandboxes
    /// reach on its home network, which other machines may not.
    #[serde(default)]
    pub lan_hosts: Vec<String>,
    /// The names of the private networks it is on
    /// (`MachineSettings::networks`): a database lives on one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub networks: Vec<String>,
    /// When it said so, Unix milliseconds.
    pub at_ms: u64,
}

/// A report older than this is from a machine that is off or unreachable.
pub const ROOM_FRESH_MS: u64 = 120_000;

/// The machine with the most free memory among those that reported lately,
/// list every host in `home` among their LAN hosts (hosts on a home
/// network the sandbox's credentials need) and are on every network in
/// `networks` (where its databases live). Ties go to the smaller id, the
/// same answer everywhere.
pub fn pick_machine(
    rooms: &std::collections::BTreeMap<String, Room>,
    now_ms: u64,
    home: &[String],
    networks: &[String],
) -> Option<String> {
    rooms
        .iter()
        .filter(|(_, r)| now_ms.saturating_sub(r.at_ms) <= ROOM_FRESH_MS)
        .filter(|(_, r)| {
            home.iter()
                .all(|h| r.lan_hosts.iter().any(|l| l.eq_ignore_ascii_case(h)))
        })
        .filter(|(_, r)| networks.iter().all(|n| r.networks.contains(n)))
        .max_by(|(a, x), (b, y)| x.free_mib.cmp(&y.free_mib).then(b.cmp(a)))
        .map(|(id, _)| id.clone())
}

/// Folds `theirs` into `mine`, the newest report of each machine winning.
pub fn merge_rooms(
    mine: &mut std::collections::BTreeMap<String, Room>,
    theirs: &std::collections::BTreeMap<String, Room>,
) -> bool {
    let mut changed = false;
    for (id, t) in theirs {
        if mine.get(id).is_none_or(|m| t.at_ms > m.at_ms) {
            mine.insert(id.clone(), t.clone());
            changed = true;
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    const UTC: Offset = &|_| 0;
    /// 2026-11-20 (a Friday) 10:00 UTC.
    const FRI_10: u64 = 1_795_168_800;
    const DAY: u64 = 86_400;

    fn cron(s: &str) -> Cron {
        Cron::parse(s).unwrap()
    }

    #[test]
    fn weekdays_at_nine_skip_the_weekend() {
        // Monday 2026-11-23 09:00 UTC.
        assert_eq!(
            cron("0 9 * * 1-5").next_after(FRI_10, UTC),
            Some(FRI_10 + 3 * DAY - 3600)
        );
        // And Tuesday follows Monday.
        assert_eq!(
            cron("0 9 * * 1-5").next_after(FRI_10 + 3 * DAY - 3600, UTC),
            Some(FRI_10 + 4 * DAY - 3600)
        );
    }

    #[test]
    fn strictly_after() {
        assert_eq!(
            cron("0 10 * * *").next_after(FRI_10, UTC),
            Some(FRI_10 + DAY)
        );
    }

    #[test]
    fn steps_lists_and_ranges() {
        assert_eq!(
            cron("*/15 * * * *").next_after(FRI_10, UTC),
            Some(FRI_10 + 900)
        );
        assert_eq!(
            cron("5,50 10 * * *").next_after(FRI_10, UTC),
            Some(FRI_10 + 300)
        );
        assert_eq!(
            cron("0 8-18/5 * * *").next_after(FRI_10, UTC),
            Some(FRI_10 + 3 * 3600)
        );
    }

    #[test]
    fn sunday_is_zero_or_seven() {
        let sun = FRI_10 + 2 * DAY;
        assert_eq!(cron("0 10 * * 0").next_after(FRI_10, UTC), Some(sun));
        assert_eq!(cron("0 10 * * 7").next_after(FRI_10, UTC), Some(sun));
    }

    #[test]
    fn day_of_month_or_weekday_when_both_are_set() {
        // Cron: the 21st OR a Monday. Saturday the 21st comes first.
        assert_eq!(
            cron("0 10 21 * 1").next_after(FRI_10, UTC),
            Some(FRI_10 + DAY)
        );
        assert_eq!(
            cron("0 10 21 * 1").next_after(FRI_10 + DAY, UTC),
            Some(FRI_10 + 3 * DAY)
        );
    }

    #[test]
    fn a_leap_day_is_found_years_ahead() {
        // 2028-02-29 00:00 UTC.
        assert_eq!(
            cron("0 0 29 2 *").next_after(FRI_10, UTC),
            Some(1_835_395_200)
        );
    }

    #[test]
    fn follows_the_zone_and_its_daylight_saving_change() {
        // Lisbon: UTC until 2027-03-28 01:00 UTC, then +1h.
        const SWITCH: u64 = 1_806_195_600;
        let lisbon: Offset = &|t| if t as u64 >= SWITCH { 3600 } else { 0 };
        let c = cron("0 9 * * *");
        // Saturday 2027-03-27 09:00 Lisbon is 09:00 UTC; the next day 09:00 is 08:00 UTC.
        let sat_9 = 1_806_138_000;
        assert_eq!(c.next_after(sat_9 - 1, lisbon), Some(sat_9));
        assert_eq!(c.next_after(sat_9, lisbon), Some(sat_9 + DAY - 3600));
    }

    #[test]
    fn bad_expressions_say_what_is_wrong() {
        for bad in [
            "",
            "* * * *",
            "60 * * * *",
            "* 24 * * *",
            "* * 0 * *",
            "* * * 13 *",
            "* * * * 8",
            "*/0 * * * *",
            "5-1 * * * *",
            "a * * * *",
            "* * * * * *",
        ] {
            assert!(Cron::parse(bad).is_err(), "{bad:?} should not parse");
        }
    }

    #[test]
    fn an_impossible_date_never_fires() {
        assert_eq!(cron("0 0 31 2 *").next_after(FRI_10, UTC), None);
    }

    fn sched(when: When) -> Schedule {
        Schedule {
            id: "s1".into(),
            name: "nightly".into(),
            machine: "m1".into(),
            target: Target {
                repos: vec![],
                harness: Harness::Claude,
                prompt: "run the tests".into(),
                credentials: None,
                machine: None,
                size: None,
                keep: Keep::Delete,
                network: None,
                agent_def: None,
                delegate: 0,
                browser_profiles: vec![],
                bare: None,
                github: None,
            },
            when,
            tz: "UTC".into(),
            paused: false,
            idle_wait_secs: 600,
            created_ms: FRI_10 * 1000,
            updated_ms: FRI_10 * 1000,
            deleted: false,
            owner: None,
            overlap: false,
            files: vec![],
            shared: Vec::new(),
            lend_credentials: false,
            auto_nudge: false,
        }
    }

    fn run(due: u64, created: u64, manual: bool) -> Run {
        Run {
            id: format!("r{due}"),
            schedule: "s1".into(),
            due,
            manual,
            created_ms: created * 1000,
            started_ms: None,
            finished_ms: None,
            status: RunStatus::Succeeded,
            agent: None,
            message: None,
            answer: None,
            output: None,
            output_from: None,
            machine: None,
            note: None,
            updated_ms: created * 1000,
            started_by: None,
        }
    }

    #[test]
    fn the_output_starts_at_the_reply_and_keeps_only_the_end() {
        let text = "old 1\nold 2\nprompt\nreply 1\nreply 2\n";
        assert_eq!(
            run_output(text, 2).as_deref(),
            Some("prompt\nreply 1\nreply 2")
        );
        assert_eq!(run_output(text, 0).as_deref(), Some(text.trim_end()));
        // A terminal that redrew and now has fewer lines still shows what it has.
        assert_eq!(run_output("a\nb", 9).as_deref(), Some("a\nb"));
        assert_eq!(run_output("  \n\n", 0), None);
        let long: String = (1..=1000).map(|i| format!("line {i}\n")).collect();
        let out = run_output(&long, 0).unwrap();
        assert_eq!(out.lines().count(), MAX_OUTPUT_LINES);
        assert!(out.ends_with("line 1000"));
        let wide = "é".repeat(MAX_OUTPUT_BYTES);
        let out = run_output(&wide, 0).unwrap();
        assert!(out.len() <= MAX_OUTPUT_BYTES && out.chars().all(|c| c == 'é'));
    }

    #[test]
    fn an_answer_is_kept_whole_up_to_its_cap_then_cut_at_a_line() {
        assert_eq!(
            run_answer("\n  ## Done\n\n- a\n  "),
            Some("## Done\n\n- a".into())
        );
        assert_eq!(run_answer(" \n "), None);
        let long: String = (1..)
            .map(|i| format!("line {i} é\n"))
            .take(20_000)
            .collect();
        let out = run_answer(&long).unwrap();
        assert!(out.len() <= MAX_ANSWER_BYTES);
        assert!(out.starts_with("line 1 é\nline 2 é\n"));
        assert!(out.ends_with(ANSWER_CUT), "{}", &out[out.len() - 80..]);
        let kept = out.strip_suffix(ANSWER_CUT).unwrap();
        assert!(
            kept.lines()
                .all(|l| l.starts_with("line ") && l.ends_with(" é"))
        );
    }

    #[test]
    fn a_run_saved_before_output_was_kept_still_loads_and_is_saved_the_same() {
        let old = r#"{"id":"r1","schedule":"s1","due":5,"manual":false,"created_ms":1,
            "started_ms":null,"finished_ms":null,"status":"succeeded","agent":null,
            "message":"the agent finished","updated_ms":1}"#;
        let run: Run = serde_json::from_str(old).unwrap();
        assert_eq!((run.output.as_deref(), run.output_from), (None, None));
        let saved = serde_json::to_value(&run).unwrap();
        assert!(saved.get("output").is_none() && saved.get("output_from").is_none());
        let with = Run {
            output: Some("all tests pass".into()),
            ..run
        };
        let back: Run = serde_json::from_str(&serde_json::to_string(&with).unwrap()).unwrap();
        assert_eq!(back.output.as_deref(), Some("all tests pass"));
    }

    #[test]
    fn a_new_sandbox_target_round_trips_and_fills_in_its_defaults() {
        let mut s = sched(When::Cron {
            expr: "0 9 * * *".into(),
        });
        s.target = Target {
            repos: vec!["https://github.com/example/app".into()],
            harness: Harness::Claude,
            prompt: "run the tests".into(),
            credentials: Some(vec!["github".into()]),
            machine: None,
            size: Some(Size {
                cpus: Some(2),
                memory_mib: Some(2048),
            }),
            keep: Keep::Last { n: 3 },
            network: None,
            agent_def: None,
            delegate: 0,
            browser_profiles: vec![],
            bare: None,
            github: None,
        };
        s.overlap = true;
        let back: Schedule = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back, s);
        // The least a client sends: no repos (an empty project), any machine,
        // the default size, and the sandbox deleted when the run finishes.
        let min: Target = serde_json::from_str(
            r#"{"kind":"new_sandbox","harness":{"kind":"claude"},"prompt":"hi"}"#,
        )
        .unwrap();
        let Target {
            repos,
            credentials,
            machine,
            size,
            keep,
            ..
        } = min;
        assert!(repos.is_empty() && credentials.is_none() && machine.is_none() && size.is_none());
        assert_eq!(keep, Keep::Delete);
        // A schedule saved before overlap existed does not overlap.
        let mut old = serde_json::to_value(sched(When::At { at: 1 })).unwrap();
        old.as_object_mut().unwrap().remove("overlap");
        assert!(!serde_json::from_value::<Schedule>(old).unwrap().overlap);
    }

    #[test]
    fn a_time_that_comes_while_a_run_is_going_is_skipped_unless_overlap_is_allowed() {
        let mut s = sched(When::Cron {
            expr: "0 * * * *".into(),
        });
        let mut going = run(FRI_10, FRI_10, false);
        going.status = RunStatus::Running;
        let done = run(FRI_10 - 3600, FRI_10 - 3600, false);
        assert_eq!(s.skip_reason(std::slice::from_ref(&done)), None);
        let why = s.skip_reason(&[done.clone(), going.clone()]).unwrap();
        assert!(why.contains("still going"), "{why}");
        // A queued run counts too: it has not started, but it will.
        going.status = RunStatus::Queued;
        assert!(s.skip_reason(std::slice::from_ref(&going)).is_some());
        // Another schedule's run does not.
        going.schedule = "s2".into();
        assert_eq!(s.skip_reason(std::slice::from_ref(&going)), None);
        going.schedule = "s1".into();
        s.overlap = true;
        assert_eq!(s.skip_reason(&[going]), None);
        // A skipped run is finished, and moves the schedule on like any run.
        assert!(RunStatus::Skipped.finished());
    }

    fn room(free_mib: u32, at_ms: u64, lan_hosts: &[&str]) -> Room {
        Room {
            free_mib,
            credentials: Vec::new(),
            lan_hosts: lan_hosts.iter().map(|c| c.to_string()).collect(),
            networks: Vec::new(),
            at_ms,
        }
    }

    // A run that needs a database goes only to a machine on its network.
    #[test]
    fn a_run_needing_a_network_goes_to_a_machine_on_it() {
        let now = FRI_10 * 1000;
        let on = Room {
            networks: vec!["wg-ops".into()],
            ..room(1024, now, &[])
        };
        let rooms: std::collections::BTreeMap<String, Room> = [
            ("big".to_string(), room(8192, now, &[])),
            ("on".to_string(), on),
        ]
        .into();
        let ops = ["wg-ops".to_string()];
        assert_eq!(pick_machine(&rooms, now, &[], &ops).as_deref(), Some("on"));
        assert_eq!(pick_machine(&rooms, now, &[], &["lab".to_string()]), None);
        assert_eq!(pick_machine(&rooms, now, &[], &[]).as_deref(), Some("big"));
    }

    #[test]
    fn any_machine_means_the_one_with_the_most_free_memory_that_reaches_the_home_hosts() {
        let now = FRI_10 * 1000;
        let wiki = "wiki.home.example";
        let rooms: std::collections::BTreeMap<String, Room> = [
            ("small".to_string(), room(1024, now, &[wiki])),
            ("big".to_string(), room(8192, now - 5_000, &[])),
            (
                "mid".to_string(),
                room(4096, now, &[wiki, "llm.home.example"]),
            ),
            // The most free memory, but it has not reported for a while: off.
            (
                "gone".to_string(),
                room(65536, now - ROOM_FRESH_MS - 1, &[wiki]),
            ),
        ]
        .into();
        assert_eq!(pick_machine(&rooms, now, &[], &[]).as_deref(), Some("big"));
        let home = [wiki.to_string()];
        assert_eq!(
            pick_machine(&rooms, now, &home, &[]).as_deref(),
            Some("mid")
        );
        let nowhere = ["nas.home.example".to_string()];
        assert_eq!(pick_machine(&rooms, now, &nowhere, &[]), None);
        assert_eq!(pick_machine(&Default::default(), now, &[], &[]), None);
    }

    #[test]
    fn the_newest_report_of_a_machines_room_wins() {
        let mut mine = std::collections::BTreeMap::from([("a".to_string(), room(1, 10, &[]))]);
        let theirs = std::collections::BTreeMap::from([
            ("a".to_string(), room(2, 20, &[])),
            ("b".to_string(), room(3, 5, &[])),
        ]);
        assert!(merge_rooms(&mut mine, &theirs));
        assert_eq!(mine["a"].free_mib, 2);
        assert_eq!(mine["b"].free_mib, 3);
        let older = std::collections::BTreeMap::from([("a".to_string(), room(9, 1, &[]))]);
        assert!(!merge_rooms(&mut mine, &older));
        assert_eq!(mine["a"].free_mib, 2);
    }

    fn sandbox_sched(keep: Keep) -> Schedule {
        let mut s = sched(When::Cron {
            expr: "0 9 * * *".into(),
        });
        s.target.keep = keep;
        s
    }

    /// Run `i`, which booted sandbox `wsN` on m1, created at second `i`.
    fn sandbox_run(i: u64, status: RunStatus) -> Run {
        let mut r = run(i, i, false);
        r.status = status;
        r.machine = Some("m1".into());
        r.agent = Some(format!("ws{i:06}").parse().unwrap());
        r
    }

    #[test]
    fn finished_runs_sandboxes_are_removed_by_the_keep_rule_and_going_ones_never() {
        let runs = [
            sandbox_run(1, RunStatus::Succeeded),
            sandbox_run(2, RunStatus::Failed),
            sandbox_run(3, RunStatus::TimedOut),
            sandbox_run(4, RunStatus::Running),
            // Skipped, and a run that failed before its sandbox: nothing to remove.
            run(5, 5, false),
        ];
        let ids = |v: Vec<WorkspaceId>| v.into_iter().map(|w| w.to_string()).collect::<Vec<_>>();
        assert_eq!(
            ids(sandboxes_to_remove(&sandbox_sched(Keep::Delete), &runs)),
            ["ws000003", "ws000002", "ws000001"]
        );
        assert_eq!(
            ids(sandboxes_to_remove(
                &sandbox_sched(Keep::Last { n: 2 }),
                &runs
            )),
            ["ws000001"]
        );
        assert!(sandboxes_to_remove(&sandbox_sched(Keep::All), &runs).is_empty());
        // Another schedule's runs remove nothing.
        let mut other = sandbox_sched(Keep::Delete);
        other.id = "s2".into();
        assert!(sandboxes_to_remove(&other, &runs).is_empty());
    }

    /// A schedule as a version before this one saved it, working in the
    /// existing workspace abcd1234 on m1.
    fn legacy(target: &str, stand_in: Option<&str>) -> StoredSchedule {
        serde_json::from_str(&legacy_json(target, stand_in)).unwrap()
    }

    fn legacy_json(target: &str, stand_in: Option<&str>) -> String {
        let stand_in = stand_in.map_or(String::new(), |r| format!(",\"stand_in\":{r}"));
        format!(
            r#"{{"id":"s1","name":"nightly","machine":"m1","target":{target},
            "when":{{"kind":"cron","expr":"0 9 * * *"}},"tz":"UTC","paused":false,
            "idle_wait_secs":600,"created_ms":5,"updated_ms":7,"deleted":false,
            "owner":"alice@example.com",
            "files":[{{"name":"notes.md","sha256":"ab","size":2}}]{stand_in}}}"#
        )
    }

    const PROMPT_AGENT: &str = r#"{"kind":"agent","agent":"abcd1234.2","prompt":"run the tests"}"#;
    const NEW_AGENT: &str = r#"{"kind":"new_agent","workspace":"abcd1234","harness":{"kind":"codex"},"prompt":"run the tests"}"#;
    const RECORDED: &str =
        r#"{"repos":["https://example.com/alice/app.git"],"harness":{"kind":"preset","id":"pi"}}"#;

    fn none(_: &Legacy) -> Option<StandIn> {
        None
    }

    /// Each run boots a new sandbox on the workspace's machine, deleted after.
    fn sandbox_on_m1(repos: &[&str], harness: Harness) -> Target {
        Target {
            repos: repos.iter().map(|r| r.to_string()).collect(),
            harness,
            prompt: "run the tests".into(),
            credentials: None,
            machine: Some("m1".into()),
            size: None,
            keep: Keep::Delete,
            network: None,
            agent_def: None,
            delegate: 0,
            browser_profiles: vec![],
            bare: None,
            github: None,
        }
    }

    #[test]
    fn a_schedule_that_prompted_an_agent_boots_a_new_sandbox_of_its_workspace_while_it_is_here() {
        let live = |l: &Legacy| {
            let Legacy::Agent { agent, .. } = l else {
                panic!("{l:?}")
            };
            assert_eq!(agent.to_string(), "abcd1234.2");
            Some(StandIn {
                repos: vec!["https://example.com/alice/live.git".into()],
                harness: Harness::Codex,
            })
        };
        let s = legacy(PROMPT_AGENT, Some(RECORDED)).migrate(&live);
        assert_eq!(
            s.target,
            sandbox_on_m1(&["https://example.com/alice/live.git"], Harness::Codex)
        );
        // Everything else is kept, and this copy wins over copies other
        // machines migrated without the workspace.
        assert_eq!(
            (s.machine.as_str(), s.created_ms, s.updated_ms),
            ("m1", 5, 8)
        );
        assert_eq!(s.owner.as_deref(), Some("alice@example.com"));
        assert_eq!(s.files.len(), 1, "its attached files go with it");
        assert_eq!(
            s.when,
            When::Cron {
                expr: "0 9 * * *".into()
            }
        );
    }

    #[test]
    fn a_schedule_that_prompted_an_agent_whose_workspace_is_gone_uses_what_was_recorded() {
        let s = legacy(PROMPT_AGENT, Some(RECORDED)).migrate(&none);
        let pi = Harness::Preset { id: "pi".into() };
        assert_eq!(
            s.target,
            sandbox_on_m1(&["https://example.com/alice/app.git"], pi)
        );
        assert_eq!(s.updated_ms, 7);
        // Nothing recorded: an empty project, with Claude Code.
        let s = legacy(PROMPT_AGENT, None).migrate(&none);
        assert_eq!(s.target, sandbox_on_m1(&[], Harness::Claude));
    }

    #[test]
    fn a_schedule_that_started_an_agent_in_a_workspace_keeps_its_agent_and_takes_the_repos() {
        let live = |l: &Legacy| match l {
            Legacy::NewAgent {
                workspace, harness, ..
            } => {
                assert_eq!(workspace.to_string(), "abcd1234");
                Some(StandIn {
                    repos: vec!["https://example.com/alice/live.git".into()],
                    harness: harness.clone(),
                })
            }
            _ => panic!("{l:?}"),
        };
        let s = legacy(NEW_AGENT, None).migrate(&live);
        assert_eq!(
            s.target,
            sandbox_on_m1(&["https://example.com/alice/live.git"], Harness::Codex)
        );
        let pi = Harness::Preset { id: "pi".into() };
        let s = legacy(NEW_AGENT, Some(RECORDED)).migrate(&none);
        assert_eq!(
            s.target,
            sandbox_on_m1(&["https://example.com/alice/app.git"], pi)
        );
        // Nothing recorded and the workspace gone: an empty project, with its own agent.
        let s = legacy(NEW_AGENT, None).migrate(&none);
        assert_eq!(s.target, sandbox_on_m1(&[], Harness::Codex));
    }

    #[test]
    fn old_schedules_from_another_machine_or_a_file_load_migrated_and_save_in_todays_form() {
        let old = legacy(PROMPT_AGENT, Some(RECORDED));
        assert!(old.is_legacy());
        let migrated = old.migrate(&none);
        // Received in a sync, with no workspace to look at, it reads the recording.
        let text = format!(
            r#"{{"schedules":[{}],"runs":[]}}"#,
            legacy_json(PROMPT_AGENT, Some(RECORDED))
        );
        let sync: crate::ScheduleSync = serde_json::from_str(&text).unwrap();
        assert_eq!(sync.schedules, vec![migrated.clone()]);
        let saved = serde_json::to_value(&migrated).unwrap();
        assert_eq!(saved["target"]["kind"], "new_sandbox");
        assert!(saved.get("stand_in").is_none());
        // Today's form loads as it is, and is not legacy.
        let again: StoredSchedule = serde_json::from_value(saved).unwrap();
        assert!(!again.is_legacy());
        assert_eq!(again.migrate(&none), migrated);
        let (sync, changed) = serde_json::from_str::<StoredSync>(&text)
            .unwrap()
            .migrate(&none);
        assert!(changed);
        assert_eq!(sync.schedules, vec![migrated]);
    }

    #[test]
    fn a_migrated_schedule_never_removes_the_workspace_its_old_runs_worked_in() {
        let s = legacy(PROMPT_AGENT, None).migrate(&none);
        let mut old = run(1, 1, false);
        old.agent = Some("abcd1234.2".parse().unwrap());
        let runs = [old, sandbox_run(2, RunStatus::Succeeded)];
        let ids = |v: Vec<WorkspaceId>| v.into_iter().map(|w| w.to_string()).collect::<Vec<_>>();
        assert_eq!(ids(sandboxes_to_remove(&s, &runs)), ["ws000002"]);
    }

    #[test]
    fn a_run_handed_to_a_machine_that_never_takes_it_is_given_up() {
        let s = sandbox_sched(Keep::Delete);
        let mut r = run(FRI_10, FRI_10, false);
        r.status = RunStatus::Queued;
        r.machine = Some("m2".into());
        let wait = s.idle_wait_secs * 1000;
        assert_eq!(r.abandoned(&s, FRI_10 * 1000 + wait), None);
        let why = r.abandoned(&s, FRI_10 * 1000 + wait + 1).unwrap();
        assert!(why.contains("m2"), "{why}");
        // Started there, it has 12 hours like any run.
        r.status = RunStatus::Running;
        r.started_ms = Some(FRI_10 * 1000);
        assert_eq!(r.abandoned(&s, FRI_10 * 1000 + wait + 1), None);
        assert!(
            r.abandoned(&s, FRI_10 * 1000 + LONGEST_RUN_MS + 1)
                .is_some()
        );
        // Finished runs, and runs of the schedule's own machine, are left alone.
        r.status = RunStatus::Succeeded;
        assert_eq!(r.abandoned(&s, u64::MAX), None);
        r.status = RunStatus::Queued;
        r.machine = Some(s.machine.clone());
        assert_eq!(r.abandoned(&s, u64::MAX), None);
    }

    #[test]
    fn a_new_cron_schedule_waits_for_its_first_time() {
        let s = sched(When::Cron {
            expr: "0 9 * * *".into(),
        });
        assert_eq!(s.next_due(&[], UTC), Some(FRI_10 + DAY - 3600));
        assert_eq!(s.due_now(&[], FRI_10 + 60, UTC), None);
        assert_eq!(
            s.due_now(&[], FRI_10 + DAY - 3600, UTC),
            Some(FRI_10 + DAY - 3600)
        );
    }

    #[test]
    fn several_missed_times_run_once_and_move_on() {
        let s = sched(When::Cron {
            expr: "0 9 * * *".into(),
        });
        // Off for three days: one run, due at the first missed time.
        let now = FRI_10 + 3 * DAY;
        assert_eq!(s.due_now(&[], now, UTC), Some(FRI_10 + DAY - 3600));
        // Once that ran (created now), the next one is tomorrow's.
        let runs = [run(FRI_10 + DAY - 3600, now, false)];
        assert_eq!(s.due_now(&runs, now + 60, UTC), None);
        assert_eq!(s.next_due(&runs, UTC), Some(FRI_10 + 4 * DAY - 3600));
    }

    #[test]
    fn run_now_does_not_move_the_schedule() {
        let s = sched(When::Cron {
            expr: "0 9 * * *".into(),
        });
        let runs = [run(FRI_10 + 60, FRI_10 + 60, true)];
        assert_eq!(s.next_due(&runs, UTC), Some(FRI_10 + DAY - 3600));
    }

    #[test]
    fn a_one_time_schedule_runs_once_even_if_missed() {
        let s = sched(When::At { at: FRI_10 + 100 });
        assert_eq!(s.due_now(&[], FRI_10 + 99, UTC), None);
        assert_eq!(s.due_now(&[], FRI_10 + 5 * DAY, UTC), Some(FRI_10 + 100));
        let runs = [run(FRI_10 + 100, FRI_10 + 5 * DAY, false)];
        assert_eq!(s.due_now(&runs, FRI_10 + 6 * DAY, UTC), None);
        assert_eq!(s.next_due(&runs, UTC), None);
    }

    #[test]
    fn paused_and_deleted_schedules_never_fire() {
        let mut s = sched(When::At { at: FRI_10 + 100 });
        s.paused = true;
        assert_eq!(s.due_now(&[], FRI_10 + 200, UTC), None);
        assert_eq!(s.next_due(&[], UTC), None);
        s.paused = false;
        s.deleted = true;
        assert_eq!(s.due_now(&[], FRI_10 + 200, UTC), None);
    }

    #[test]
    fn check_rejects_what_cannot_run() {
        let ok = sched(When::Cron {
            expr: "0 9 * * *".into(),
        });
        assert_eq!(ok.check(), Ok(()));
        let mut bad = ok.clone();
        bad.when = When::Cron {
            expr: "nope".into(),
        };
        assert!(bad.check().is_err());
        let mut bad = ok.clone();
        bad.target.prompt = "  ".into();
        assert!(bad.check().unwrap_err().contains("prompt"));
        let mut bad = ok.clone();
        bad.target.prompt = "x".repeat(MAX_PROMPT + 1);
        assert!(bad.check().is_err());
        let mut bad = ok;
        bad.name = "n".repeat(200);
        assert!(bad.check().is_err());
        // Runs past the newest KEEP_RUNS are forgotten, so their sandboxes could not be found.
        assert_eq!(sandbox_sched(Keep::Last { n: 3 }).check(), Ok(()));
        for n in [0, KEEP_RUNS as u32 + 1] {
            let why = sandbox_sched(Keep::Last { n }).check().unwrap_err();
            assert!(why.contains("keep"), "{why}");
        }
    }

    #[test]
    fn the_newest_copy_of_a_schedule_wins_in_any_order() {
        let a = sched(When::Cron {
            expr: "0 9 * * *".into(),
        });
        let mut b = a.clone();
        b.updated_ms += 5;
        b.paused = true;
        let mut ab = vec![a.clone()];
        assert!(merge_schedules(&mut ab, &[b.clone()]));
        let mut ba = vec![b.clone()];
        assert!(!merge_schedules(&mut ba, std::slice::from_ref(&a)));
        assert_eq!(ab, ba);
        assert!(ab[0].paused);
        // A removal travels like an edit.
        let mut gone = b.clone();
        gone.updated_ms += 1;
        gone.deleted = true;
        assert!(merge_schedules(&mut ab, &[gone]));
        assert!(ab[0].deleted);
        // A schedule only the other machine knows is added.
        let mut c = a.clone();
        c.id = "s2".into();
        assert!(merge_schedules(&mut ab, &[c]));
        assert_eq!(ab.len(), 2);
    }

    #[test]
    fn runs_merge_by_id_and_keep_the_newest_few() {
        let mut queued = run(1, 1, false);
        queued.status = RunStatus::Running;
        let mut done = queued.clone();
        done.status = RunStatus::Succeeded;
        done.updated_ms += 10;
        let mut mine = vec![queued];
        assert!(merge_runs(&mut mine, &[done.clone()]));
        assert_eq!(mine, vec![done]);
        assert!(!merge_runs(&mut mine, &[run(1, 1, false)]));
        let many: Vec<Run> = (10..10 + KEEP_RUNS as u64 + 5)
            .map(|i| run(i, i, false))
            .collect();
        merge_runs(&mut mine, &many);
        assert_eq!(mine.len(), KEEP_RUNS);
        assert!(mine.iter().all(|r| r.due >= 15));
    }
}
