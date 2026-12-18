//! An agent's inbox (`dine send`): which message goes next, and when one
//! counts as read. dined keeps the inbox in the agent's record, so it
//! survives restarts (`daemon::messages` delivers it).

use crate::model::Turns;
use dine_proto::{AgentMessage, AgentStatus};

/// The most undelivered messages an agent may hold.
pub const MAX_PENDING: usize = 50;
/// Delivered messages kept for `dine send` and the app to show.
pub const KEEP_DELIVERED: usize = 20;
/// The longest message, in bytes.
pub const MAX_TEXT: usize = 32 * 1024;
/// A delivered message the agent never took (its turn never started) is
/// no reason to hold the next one for longer than this.
pub const UNREAD_HOLD_MS: u64 = 5 * 60_000;
/// How long an agent must have been ready before a message is typed in:
/// a turn that just ended may still be drawing its input box.
pub const SETTLE_MS: u64 = 1_000;

/// Whether an agent with this status, since `since`, takes a message now.
pub fn ready(status: AgentStatus, since: Option<u64>, now_ms: u64) -> bool {
    matches!(status, AgentStatus::Idle | AgentStatus::NeedsInput)
        && since.is_none_or(|s| now_ms.saturating_sub(s) >= SETTLE_MS)
}

/// `ready`, except that a message only for an idle agent
/// (`AgentMessage::idle_only`), when it is the next to go in, waits while
/// the agent waits for input.
pub fn ready_for(
    inbox: &[AgentMessage],
    status: AgentStatus,
    since: Option<u64>,
    now_ms: u64,
) -> bool {
    // A message sent to go in at once is the next one (`next`).
    let first = inbox
        .iter()
        .find(|m| m.now && m.delivered_ms.is_none())
        .or_else(|| inbox.iter().find(|m| m.delivered_ms.is_none()));
    let held = status == AgentStatus::NeedsInput && first.is_some_and(|m| m.idle_only);
    !held && ready(status, since, now_ms)
}

/// Whether an agent is mid-turn: at work since it was idle or waiting, or
/// on the prompt it was launched with (`Turns::started`). Working straight
/// after its program started otherwise is it drawing itself, which may
/// lose what is typed into it.
pub fn in_turn(status: AgentStatus, since: Option<u64>, turns: &Turns) -> bool {
    status == AgentStatus::Working && since.is_some() && turns.started == since
}

/// Marks the delivered, unread messages read once the agent took them: a
/// turn began after their delivery, or the turn under way then ended.
/// A status alone is no read: a program started again goes from starting
/// to idle without taking what was typed. Returns whether any changed.
pub fn mark_read(inbox: &mut [AgentMessage], turns: &Turns) -> bool {
    let mut changed = false;
    for m in inbox.iter_mut() {
        let (Some(d), None) = (m.delivered_ms, m.read_ms) else {
            continue;
        };
        if let Some(t) = [turns.started, turns.ended]
            .into_iter()
            .flatten()
            .filter(|t| *t > d)
            .min()
        {
            m.read_ms = Some(t);
            changed = true;
        }
    }
    changed
}

/// The id of the message to deliver now, if any: one sent to go in at
/// once (`now`), when the agent is `ready` or `in_turn`, never into a
/// program still starting; else, when the agent is `ready`, the oldest
/// undelivered whose time has come, once no delivered one waits to be
/// read (or it waited `UNREAD_HOLD_MS`).
pub fn next(inbox: &[AgentMessage], now_ms: u64, ready: bool, in_turn: bool) -> Option<u64> {
    if let Some(m) = inbox.iter().find(|m| m.now && m.delivered_ms.is_none()) {
        return (ready || in_turn).then_some(m.id);
    }
    if !ready {
        return None;
    }
    let unread = inbox
        .iter()
        .filter(|m| m.read_ms.is_none())
        .filter_map(|m| m.delivered_ms)
        .max();
    if unread.is_some_and(|d| now_ms.saturating_sub(d) < UNREAD_HOLD_MS) {
        return None;
    }
    inbox
        .iter()
        .find(|m| m.delivered_ms.is_none())
        .filter(|m| m.not_before_ms.is_none_or(|t| t <= now_ms))
        .map(|m| m.id)
}

/// A message an agent has yet to act on: work in progress, so its
/// sandbox is not paused, and resumes after a memory pause.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unfinished {
    /// Not typed in yet.
    Waiting(u64),
    /// Typed in, and no turn ended since (`AgentMessage::answer_due`).
    Unanswered(u64),
}

impl std::fmt::Display for Unfinished {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Unfinished::Waiting(id) => write!(f, "has message {id} waiting"),
            Unfinished::Unanswered(id) => write!(f, "has not answered message {id}"),
        }
    }
}

/// The first message in `inbox` the agent has yet to act on, given when
/// its last turn ended (`Turns::ended`).
pub fn unfinished(inbox: &[AgentMessage], turn_ended: Option<u64>) -> Option<Unfinished> {
    inbox.iter().find_map(|m| match m.delivered_ms {
        None => Some(Unfinished::Waiting(m.id)),
        Some(d) if m.answer_due && turn_ended.is_none_or(|e| e <= d) => {
            Some(Unfinished::Unanswered(m.id))
        }
        Some(_) => None,
    })
}

/// Adds a message; refuses past `MAX_PENDING` undelivered.
pub fn push(
    inbox: &mut Vec<AgentMessage>,
    text: &str,
    from: &str,
    now_ms: u64,
    not_before_ms: Option<u64>,
    now: bool,
) -> Result<u64, String> {
    if text.trim().is_empty() {
        return Err("the message is empty".into());
    }
    if text.len() > MAX_TEXT {
        return Err(format!("the message is longer than {MAX_TEXT} bytes"));
    }
    if inbox.iter().filter(|m| m.delivered_ms.is_none()).count() >= MAX_PENDING {
        return Err(format!(
            "the agent already has {MAX_PENDING} messages waiting"
        ));
    }
    let id = inbox.iter().map(|m| m.id).max().unwrap_or(0) + 1;
    inbox.push(AgentMessage {
        id,
        text: text.to_owned(),
        from: from.to_owned(),
        queued_ms: now_ms,
        not_before_ms,
        delivered_ms: None,
        read_ms: None,
        answer_due: false,
        now,
        idle_only: false,
    });
    trim(inbox);
    Ok(id)
}

/// Drops the oldest delivered messages past `KEEP_DELIVERED`.
pub fn trim(inbox: &mut Vec<AgentMessage>) {
    let delivered = inbox.iter().filter(|m| m.delivered_ms.is_some()).count();
    let mut drop = delivered.saturating_sub(KEEP_DELIVERED);
    inbox.retain(|m| {
        if drop > 0 && m.delivered_ms.is_some() {
            drop -= 1;
            return false;
        }
        true
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inbox(n: usize) -> Vec<AgentMessage> {
        let mut v = Vec::new();
        for i in 0..n {
            push(&mut v, &format!("m{i}"), "dine", 1_000, None, false).unwrap();
        }
        v
    }

    #[test]
    fn the_oldest_due_goes_first_and_the_next_waits_until_it_is_read() {
        let mut v = inbox(2);
        assert_eq!(next(&v, 2_000, true, false), Some(1));
        v[0].delivered_ms = Some(2_000);
        assert_eq!(
            next(&v, 3_000, true, false),
            None,
            "waits for the first to be read"
        );
        assert!(mark_read(&mut v, &turn_started(2_500)));
        assert_eq!(next(&v, 3_000, true, false), Some(2));
    }

    #[test]
    fn an_unread_message_holds_the_next_only_so_long() {
        let mut v = inbox(2);
        v[0].delivered_ms = Some(2_000);
        assert_eq!(next(&v, 2_000 + UNREAD_HOLD_MS, true, false), Some(2));
    }

    fn turn_started(at: u64) -> Turns {
        Turns {
            started: Some(at),
            ..Turns::default()
        }
    }

    #[test]
    fn a_turn_from_before_delivery_is_no_read() {
        let mut v = inbox(1);
        v[0].delivered_ms = Some(2_000);
        assert!(!mark_read(&mut v, &turn_started(1_500)));
        assert!(v[0].read_ms.is_none());
    }

    #[test]
    fn a_program_that_started_again_after_delivery_has_not_read_it() {
        // Starting, then working while it draws itself, then idle: no turn.
        let mut v = inbox(1);
        v[0].delivered_ms = Some(2_000);
        assert!(!mark_read(&mut v, &turn_started(1_000)));
        assert!(!in_turn(
            AgentStatus::Working,
            Some(3_000),
            &turn_started(1_000)
        ));
        assert!(v[0].read_ms.is_none());
    }

    #[test]
    fn a_message_typed_mid_turn_is_read_when_that_turn_ends() {
        let mut v = inbox(1);
        v[0].delivered_ms = Some(2_000);
        let turns = Turns {
            started: Some(1_000),
            ended: Some(4_000),
            ..Turns::default()
        };
        assert!(mark_read(&mut v, &turns));
        assert_eq!(v[0].read_ms, Some(4_000));
    }

    #[test]
    fn a_message_sent_now_waits_for_a_starting_program_but_not_for_a_turn() {
        let mut v = Vec::new();
        push(&mut v, "now", "dine", 1_000, None, true).unwrap();
        assert_eq!(next(&v, 2_000, false, false), None, "still starting");
        assert_eq!(next(&v, 2_000, false, true), Some(1), "mid-turn");
        assert_eq!(next(&v, 2_000, true, false), Some(1), "waiting for input");
        assert!(in_turn(
            AgentStatus::Working,
            Some(3_000),
            &turn_started(3_000)
        ));
    }

    /// An orchestrator's message could answer a permission prompt or a
    /// question; it waits until the agent is idle, and what follows waits
    /// behind it.
    #[test]
    fn an_idle_only_message_is_not_typed_into_an_agent_waiting_for_input() {
        let mut v = inbox(2);
        v[0].idle_only = true;
        assert!(!ready_for(&v, AgentStatus::NeedsInput, Some(0), 5_000));
        assert!(ready_for(&v, AgentStatus::Idle, Some(0), 5_000));
        // Once it went in, the owner's next message may answer.
        v[0].delivered_ms = Some(2_000);
        assert!(ready_for(&v, AgentStatus::NeedsInput, Some(0), 5_000));
        // The owner's answer sent at once goes in first, held behind nothing.
        let mut v = inbox(1);
        v[0].idle_only = true;
        push(&mut v, "1", "owner", 1_000, None, true).unwrap();
        assert!(ready_for(&v, AgentStatus::NeedsInput, Some(0), 5_000));
        assert_eq!(next(&v, 5_000, true, false), Some(2));
        // Without one waiting, waiting for input is ready as before.
        assert!(ready_for(
            &inbox(1),
            AgentStatus::NeedsInput,
            Some(0),
            5_000
        ));
    }

    #[test]
    fn a_later_message_waits_for_its_time() {
        let mut v = Vec::new();
        push(&mut v, "later", "dine", 1_000, Some(10_000), false).unwrap();
        assert_eq!(next(&v, 9_999, true, false), None);
        assert_eq!(next(&v, 10_000, true, false), Some(1));
    }

    #[test]
    fn pending_messages_are_capped_and_delivered_ones_trimmed() {
        let mut v = inbox(MAX_PENDING);
        assert!(push(&mut v, "one more", "dine", 1, None, false).is_err());
        for m in &mut v {
            m.delivered_ms = Some(1);
        }
        push(&mut v, "new", "dine", 1, None, false).unwrap();
        assert_eq!(v.len(), KEEP_DELIVERED + 1);
        assert_eq!(v.last().unwrap().text, "new");
        assert!(push(&mut v, "  ", "dine", 1, None, false).is_err());
    }

    #[test]
    fn only_a_settled_ready_agent_takes_a_message() {
        assert!(ready(AgentStatus::Idle, Some(0), SETTLE_MS));
        assert!(ready(AgentStatus::NeedsInput, None, 0));
        assert!(!ready(AgentStatus::Idle, Some(500), 1_000));
        assert!(!ready(AgentStatus::Working, Some(0), 10_000));
        assert!(!ready(AgentStatus::Starting, Some(0), 10_000));
    }
}
