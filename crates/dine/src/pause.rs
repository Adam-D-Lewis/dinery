//! When dine may pause a sandbox, and which requests start a paused one
//! again (docs/pause.md). dined (`daemon::pause`) gathers the facts; the
//! rules are here, on their own.

use crate::model::Workspace;
use dine_proto::{AgentStatus, PauseReason, Request, SandboxState, WorkspaceId};
use std::time::Duration;

/// How long a sandbox has no activity before it is paused, unless
/// `DINE_IDLE_PAUSE` says otherwise.
pub const IDLE_DEFAULT: Duration = Duration::from_secs(2 * 60 * 60);

/// How long a sandbox is quiet before its guest's page cache is dropped,
/// unless `DINE_IDLE_RECLAIM` says otherwise.
pub const RECLAIM_DEFAULT: Duration = Duration::from_secs(10 * 60);

/// How long a whole sandbox uses almost no CPU (`QUIET_CPU_MILLI`) before
/// what an idle agent left running in it (a server, a browser, a loop
/// polling CI) counts as left over, unless `DINE_IDLE_STRAY` says
/// otherwise: the idle pause then goes ahead and ends it.
pub const STRAY_DEFAULT: Duration = Duration::from_secs(15 * 60);

/// A sandbox using at most this much CPU, in thousandths of one CPU, is
/// quiet: a tenth of a core. A build or a test run uses far more.
pub const QUIET_CPU_MILLI: u32 = 100;

/// `DINE_IDLE_STRAY`, read as `idle_after` reads `DINE_IDLE_PAUSE`.
pub fn stray_after(v: Option<&str>) -> Result<Option<Duration>, String> {
    setting("DINE_IDLE_STRAY", v, STRAY_DEFAULT)
}

/// Since when a sandbox has been quiet, given the time it was quiet since
/// before (`since`) and a reading of `cpu_milli` at `now_ms`. A busier
/// reading, or none, ends the quiet.
pub fn quiet_since(since: Option<u64>, cpu_milli: Option<u32>, now_ms: u64) -> Option<u64> {
    match cpu_milli {
        Some(c) if c <= QUIET_CPU_MILLI => Some(since.unwrap_or(now_ms)),
        _ => None,
    }
}

/// A gap this long between two readings ends a quiet stretch read back
/// from history (`quiet_since_history`): a dined restart leaves seconds,
/// a stopped VM or dined down for long leaves more.
pub const QUIET_GAP_MS: u64 = 2 * 60 * 1000;

/// Since when a sandbox has been quiet by its kept readings `history`
/// (Unix milliseconds and CPU, oldest first): the start of the run of
/// quiet readings that ends with the newest, with no gap longer than
/// `QUIET_GAP_MS` between them or after it, at `now_ms`. `None` when the
/// newest reading is busy, unmeasured, or too old.
pub fn quiet_since_history(history: &[(u64, Option<u32>)], now_ms: u64) -> Option<u64> {
    let mut since = None;
    let mut next = now_ms;
    for &(at, cpu) in history.iter().rev() {
        if next.saturating_sub(at) > QUIET_GAP_MS || !cpu.is_some_and(|c| c <= QUIET_CPU_MILLI) {
            break;
        }
        since = Some(at);
        next = at;
    }
    since
}

/// When a sandbox last had activity, as dined knows it after a restart:
/// the latest of what it saw since (`seen_ms`) and its agents' last
/// status changes (`agents_since`), which it keeps; dined's start
/// (`born_ms`) only when it knows neither.
pub fn last_active(
    seen_ms: Option<u64>,
    agents_since: impl IntoIterator<Item = Option<u64>>,
    born_ms: u64,
) -> u64 {
    let kept = agents_since.into_iter().flatten().max();
    match (seen_ms, kept) {
        (None, None) => born_ms,
        (a, b) => a.max(b).unwrap_or(born_ms),
    }
}

/// Whether a sandbox quiet since `since` has been quiet for the stray time
/// `stray` at `now_ms` (never when `stray` is off).
pub fn left_over(since: Option<u64>, now_ms: u64, stray: Option<Duration>) -> bool {
    match (since, stray) {
        (Some(s), Some(d)) => now_ms.saturating_sub(s) >= d.as_millis() as u64,
        _ => false,
    }
}

/// `DINE_IDLE_PAUSE`: a duration like `2h`, `90m` or `30s` (a bare number
/// is seconds), or `0` or `off` for never. Unset: two hours.
pub fn idle_after(v: Option<&str>) -> Result<Option<Duration>, String> {
    setting("DINE_IDLE_PAUSE", v, IDLE_DEFAULT)
}

/// The duration setting `name` from its text `v` (see `idle_after`): `None`
/// for `0` or `off`, `default` when unset.
pub fn setting(name: &str, v: Option<&str>, default: Duration) -> Result<Option<Duration>, String> {
    let bad = |v: &str| format!("{name}={v:?}: expected a duration like 2h, 90m or 30s, or off");
    let Some(v) = v.map(str::trim) else {
        return Ok(Some(default));
    };
    if v == "off" {
        return Ok(None);
    }
    let (n, unit) = match v.char_indices().find(|(_, c)| !c.is_ascii_digit()) {
        Some((at, _)) => v.split_at(at),
        None => (v, "s"),
    };
    let secs = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 60 * 60,
        _ => 0,
    };
    let n: u64 = n.parse().map_err(|_| bad(v))?;
    if secs == 0 {
        return Err(bad(v));
    }
    Ok(Some(Duration::from_secs(n * secs)).filter(|d| !d.is_zero()))
}

/// What dined knows of a sandbox besides its record.
pub struct Facts<'a> {
    pub workspace: &'a Workspace,
    /// Its agents with a terminal attached, by index.
    pub attached: &'a [u32],
    /// Requests, tunnels and messages to it in progress.
    pub busy: usize,
    /// A scheduled run works in it.
    pub run_in_flight: bool,
    /// Ports listening in it, besides its Chrome's DevTools port.
    pub serving: &'a [u16],
    /// It has been quiet for the stray time (`left_over`): what its agents
    /// left running, servers included, is left over.
    pub left_over: bool,
    /// What its idle agents left running when their turns ended, as last
    /// seen in their sessions; `Err` with why when that is not known.
    pub left: Result<&'a [String], &'a str>,
}

/// Whether the sandbox may be paused now for `why`; the reason, naming the
/// agent, when not.
pub fn check(f: &Facts, why: PauseReason) -> Result<(), String> {
    let w = f.workspace;
    let no = |reason: String| Err(format!("{} cannot be paused: {reason}", w.id));
    if w.state != SandboxState::Running {
        return no(format!("it is not running ({:?})", w.state));
    }
    // A rebuild cut short, or a Chrome sign-in that ends on its own.
    if w.recovery.is_some() {
        return no("it is being rebuilt".into());
    }
    if w.signin.is_some() {
        return no("it is a Chrome profile sign-in".into());
    }
    // Idle is its normal state: it answers the chat at any time.
    if why == PauseReason::Idle && w.orchestrator {
        return no("it is its owner's orchestrator, kept ready for the chat".into());
    }
    for a in &w.agents {
        let id = w.agent_id(a);
        if matches!(a.status, AgentStatus::Exited { .. }) {
            continue;
        }
        let doing = match a.status {
            _ if a.stalled_since.is_some() => Some("is stalled"),
            AgentStatus::Working => Some("is working"),
            AgentStatus::NeedsInput => Some("is waiting for input"),
            AgentStatus::Starting => Some("is starting"),
            _ if !a.launched => Some("has not started yet"),
            _ => None,
        };
        if let Some(doing) = doing {
            return no(format!("agent {id} {doing}"));
        }
        if let Some(m) = crate::messages::unfinished(&a.inbox, a.turns.ended) {
            return no(format!("agent {id} {m}"));
        }
        if !resumes(a) {
            return no(format!(
                "agent {id} runs a command line, which would start over rather than resume its session"
            ));
        }
        if f.attached.contains(&a.index) {
            return no(format!("a terminal is attached to agent {id}"));
        }
    }
    if f.busy > 0 {
        return no(
            "a request to it, a preview or a message to an agent in it is in progress".into(),
        );
    }
    if f.run_in_flight {
        return no("a scheduled run works in it".into());
    }
    // One rule for every pause, the one a memory refusal offers included:
    // work an agent left running keeps the sandbox until the whole sandbox
    // has been quiet for the stray time, when it is left over.
    match f.left {
        Err(why) => return no(why.to_owned()),
        Ok([first, rest @ ..]) if !f.left_over => {
            let more = match rest.len() {
                0 => String::new(),
                n => format!(" and {n} more"),
            };
            return no(format!(
                "{first}{more}; work left running counts as left over, and a pause ends it, only once the sandbox has used under a tenth of a CPU for the stray time (DINE_IDLE_STRAY)"
            ));
        }
        Ok(_) => {}
    }
    if why == PauseReason::Idle && !f.serving.is_empty() && !f.left_over {
        let ports: Vec<String> = f.serving.iter().map(u16::to_string).collect();
        return no(format!(
            "it serves port {}, and a running server is work",
            ports.join(", ")
        ));
    }
    Ok(())
}

/// What agent `agent` (its id as text) had left running, of `ended`, the
/// work a pause ended ("agent has work running: pid command line"), as
/// "pid command line".
pub fn ended_of(ended: &[String], agent: &str) -> Vec<String> {
    let prefix = format!("{agent} has work running: ");
    ended
        .iter()
        .filter_map(|e| e.strip_prefix(&prefix))
        .map(str::to_owned)
        .collect()
}

/// `text`, a message for an agent, after a note saying what of its work a
/// pause of its sandbox ended (`ended`, as "pid command line"), when any.
pub fn told_of_ended(ended: &[String], text: &str) -> String {
    if ended.is_empty() {
        return text.to_owned();
    }
    format!(
        "[dine: while you were idle, this sandbox was paused to give its memory back, which stopped what you had left running in the background: {}. Start again whatever you still need.]\n\n{text}",
        ended.join("; ")
    )
}

/// The work an agent of `w` was in the middle of: a turn running, or a
/// message it has yet to act on (`messages::unfinished`). A sandbox paused
/// for memory with such work comes back on its own once there is room.
pub fn left_unfinished(w: &Workspace) -> Option<String> {
    w.agents
        .iter()
        .filter(|a| !a.stopped && !matches!(a.status, AgentStatus::Exited { .. }))
        .find_map(|a| {
            let id = w.agent_id(a);
            if a.status == AgentStatus::Working {
                return Some(format!("agent {id} was working"));
            }
            crate::messages::unfinished(&a.inbox, a.turns.ended).map(|m| format!("agent {id} {m}"))
        })
}

/// Whether the agent's program comes back in the same session after its
/// VM boots again: a harness that keeps its conversation does.
pub fn resumes(a: &crate::model::Agent) -> bool {
    matches!(
        crate::harness::preset(&a.harness),
        Ok(Some(p)) if p.resume != crate::presets::Resume::None
    )
}

/// The sandbox a request needs running: a paused one is started again
/// before the request goes on. `None` for requests that work on a stopped
/// sandbox (its failure log, checkpoints, download), and for those that
/// start, stop, pause or remove it themselves.
pub fn wakes(r: &Request) -> Option<&WorkspaceId> {
    use Request::*;
    match r {
        Stop { .. }
        | Start { .. }
        | Remove { .. }
        | Pause { .. }
        | Recover { .. }
        | ResizePlan { .. }
        | FailureLog { .. }
        | Vitals { .. }
        | Checkpoints { .. }
        | SandboxAudit { .. }
        | FilesArchive { .. }
        // Reading a screen is no reason to boot a sandbox, and a paused
        // sandbox's agent has nothing to interrupt.
        | Screen { .. }
        | Interrupt { .. }
        // A name is the record's; the sandbox stays as it is.
        | RenameAgent { .. }
        | RenameGroup { .. } => None,
        r => crate::authz::named_workspace(r),
    }
}
