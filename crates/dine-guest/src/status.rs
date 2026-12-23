use dine_proto::AgentStatus;
use std::time::{Duration, Instant};

/// A terminal quiet this long means the agent is idle.
pub const QUIET: Duration = Duration::from_secs(3);

/// Status from terminal output alone, for agents with no hooks: working
/// while output arrived within `QUIET`, idle after. It never claims the
/// agent needs input: a quiet terminal cannot tell waiting from done.
#[derive(Default)]
pub struct Activity {
    last_output: Option<Instant>,
}

impl Activity {
    pub fn on_output(&mut self, now: Instant) {
        self.last_output = Some(now);
    }

    /// `None` until the terminal shows any output.
    pub fn status(&self, now: Instant) -> Option<AgentStatus> {
        self.last_output.map(|t| {
            if now.duration_since(t) < QUIET {
                AgentStatus::Working
            } else {
                AgentStatus::Idle
            }
        })
    }
}

/// Derives an agent's status from its output and its hooks. Once any hook
/// reports, hooks decide; until then, output activity does.
#[derive(Default)]
pub struct StatusTracker {
    hook: Option<AgentStatus>,
    activity: Activity,
    /// When a turn of an agent without hooks ended waiting for the person.
    waiting_since: Option<Instant>,
    exit: Option<i32>,
    /// Its hooks say when it works (`hooks_only`).
    hooks_only: bool,
    /// Its terminal has been quiet `QUIET` at least once.
    settled: bool,
}

impl StatusTracker {
    pub fn on_output(&mut self, now: Instant) {
        if self.activity.status(now) == Some(AgentStatus::Idle) {
            self.settled = true;
        }
        self.activity.on_output(now);
        // Output well after the turn ended: the person typed, or a new
        // turn began. The turn's own closing redraw comes sooner.
        if self.waiting_since.is_some_and(|t| now >= t + QUIET) {
            self.waiting_since = None;
        }
    }

    pub fn on_hook(&mut self, status: AgentStatus) {
        // Only the process exit itself may end the session.
        if !matches!(status, AgentStatus::Exited { .. }) {
            self.hook = Some(status);
        }
    }

    /// How a turn ended (`turn_end::status`). For an agent whose hooks
    /// report, one more report. For one whose output alone shows it working
    /// (Codex), waiting for the person holds until output comes later than
    /// the turn's own closing output; idle and working change nothing, as
    /// its output already says those.
    pub fn on_turn_end(&mut self, status: AgentStatus, now: Instant) {
        if self.hook.is_some() {
            self.on_hook(status);
        } else if status == AgentStatus::NeedsInput {
            self.waiting_since = Some(now);
        }
    }

    /// Its hooks say when it works: until the first one, its output says
    /// only that it is starting, then, once quiet, idle, never working. A
    /// program started again draws itself, and echoes what is typed into
    /// it, before any hook: no turn.
    pub fn hooks_only(&mut self) {
        self.hooks_only = true;
    }

    pub fn on_exit(&mut self, code: i32) {
        self.exit = Some(code);
    }

    pub fn current(&self, now: Instant) -> AgentStatus {
        if let Some(code) = self.exit {
            return AgentStatus::Exited { code };
        }
        if self.hook.is_none() && self.waiting_since.is_some() {
            return AgentStatus::NeedsInput;
        }
        if self.hook.is_none() && self.hooks_only {
            let quiet = self.settled || self.activity.status(now) == Some(AgentStatus::Idle);
            return match quiet {
                true => AgentStatus::Idle,
                false => AgentStatus::Starting,
            };
        }
        self.hook
            .or_else(|| self.activity.status(now))
            .unwrap_or(AgentStatus::Starting)
    }
}
