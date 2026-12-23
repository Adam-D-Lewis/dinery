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
/// A message waiting for its proof (`AgentMessage::proof`) is typed in
/// again once this long passed since its last typing and its agent has
/// been ready this long: a prompt hook reports at once, and an agent that
/// took it works, or tells its hook as it queues it.
pub const RETRY_AFTER_MS: u64 = 5_000;
/// The most times one message is typed in. One never taken after that is
/// left unread, for its sender to see.
pub const MAX_ATTEMPTS: usize = 5;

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
/// to idle without taking what was typed. A message with a proof to wait
/// for is read only by it (`taken`). Returns whether any changed.
pub fn mark_read(inbox: &mut [AgentMessage], turns: &Turns) -> bool {
    let mut changed = false;
    for m in inbox.iter_mut().filter(|m| !m.proof) {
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

/// Reads the message the session's `took` proves the agent submitted:
/// unread, typed in by an attempt `took` names, with the text it has.
/// Returns its id.
pub fn taken(inbox: &mut [AgentMessage], took: &dine_proto::Took, now_ms: u64) -> Option<u64> {
    let m = inbox
        .iter_mut()
        .find(|m| proves(std::slice::from_ref(&**m), took))?;
    m.read_ms = Some(now_ms);
    Some(m.id)
}

/// Whether `took` reads a message in `inbox` (`taken`), looked at only.
pub fn proves(inbox: &[AgentMessage], took: &dine_proto::Took) -> bool {
    inbox.iter().any(|m| {
        m.proof
            && m.read_ms.is_none()
            && m.attempts
                .iter()
                .any(|a| a.hash == took.hash && took.attempts.contains(&a.id))
    })
}

/// The first lines of what typings that never got their Enter may have
/// left in the agent's input box: each unread message's text as typed.
pub fn left_in_box(inbox: &[AgentMessage]) -> Vec<String> {
    inbox
        .iter()
        .filter(|m| m.read_ms.is_none())
        .flat_map(|m| {
            m.attempts.iter().filter(|a| !a.entered).map(|a| {
                let typed = crate::pause::told_of_ended(&a.told, &m.text);
                typed
                    .trim()
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .to_owned()
            })
        })
        .collect()
}

/// Whether the bottom of an agent's screen shows `text` typed in (its
/// start, or a paste the agent folded into a placeholder), with its
/// whitespace, box drawing and control characters left out.
pub fn shows_typed(screen: &str, text: &str) -> bool {
    let keep =
        |c: &char| !c.is_whitespace() && !c.is_control() && !('\u{2500}'..='\u{259f}').contains(c);
    let lines: Vec<&str> = screen.lines().collect();
    let bottom: String = lines[lines.len().saturating_sub(12)..]
        .concat()
        .chars()
        .filter(keep)
        .collect();
    let start: String = text.chars().filter(keep).take(24).collect();
    (!start.is_empty() && bottom.contains(&start)) || bottom.contains("[Pasted")
}

/// Whether an input box's text (`presets::InputBox::Holds`) is `text`
/// pasted, and nothing else: the text itself (whitespace aside), or one
/// paste folded as "[Pasted text #N +M lines]" with M its lines (Cursor)
/// or one fewer (Claude Code).
pub fn holds_only(shown: &str, text: &str) -> bool {
    let keep = |s: &str| -> String {
        s.chars()
            .filter(|c| !c.is_whitespace() && !c.is_control())
            .collect()
    };
    if keep(shown) == keep(text) {
        return true;
    }
    let lines = text.trim_end().lines().count();
    let folded = shown
        .trim()
        .strip_prefix("[Pasted text #")
        .and_then(|r| r.strip_suffix(" lines]"))
        .and_then(|r| r.split_once(" +"))
        .filter(|(n, _)| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
        .and_then(|(_, m)| m.parse::<usize>().ok());
    folded.is_some_and(|m| m == lines || m + 1 == lines)
}

/// Typed in and not taken yet, with tries left (`AgentMessage::proof`).
fn not_taken(m: &AgentMessage) -> bool {
    m.proof && m.read_ms.is_none() && !m.attempts.is_empty() && m.attempts.len() < MAX_ATTEMPTS
}

/// The id of the message to deliver now, if any. First one typed in that
/// the agent did not take, once it has been idle `RETRY_AFTER_MS`
/// (`idle_ms`) and as long since that typing. Then one sent to go in at
/// once (`now`), when the agent is `ready` or `in_turn`, never into a
/// program still starting. Else, when the agent is `ready`, the oldest
/// undelivered whose time has come, once no delivered one waits to be
/// read: one not taken with tries left holds it for good, any other for
/// `UNREAD_HOLD_MS`. While the agent waits on a question (`asks`), what
/// goes in next may be its answer: one not taken holds nothing back then,
/// as its proof may wait on that answer (Claude Code queues a prompt typed
/// mid-turn, and its turn can stop at a question).
pub fn next(
    inbox: &[AgentMessage],
    now_ms: u64,
    ready: bool,
    in_turn: bool,
    idle_ms: u64,
    asks: bool,
) -> Option<u64> {
    let again = inbox.iter().find(|m| {
        not_taken(m)
            && m.attempts
                .last()
                .is_some_and(|a| now_ms.saturating_sub(a.at_ms) >= RETRY_AFTER_MS)
    });
    if let Some(m) = again
        && ready
        && idle_ms >= RETRY_AFTER_MS
    {
        return Some(m.id);
    }
    if let Some(m) = inbox.iter().find(|m| m.now && m.delivered_ms.is_none()) {
        return (ready || in_turn).then_some(m.id);
    }
    if !ready {
        return None;
    }
    let holds = |m: &&AgentMessage| !(asks && m.proof);
    if inbox.iter().filter(holds).any(not_taken) {
        return None;
    }
    let unread = inbox
        .iter()
        .filter(holds)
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
        // Not taken: to be typed in again, unless out of tries (lost, left
        // for its sender to see, and no answer is owed for it).
        Some(_) if m.proof && m.read_ms.is_none() => {
            not_taken(m).then_some(Unfinished::Waiting(m.id))
        }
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
        proof: false,
        attempts: Vec::new(),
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
        assert_eq!(next(&v, 2_000, true, false, 0, false), Some(1));
        v[0].delivered_ms = Some(2_000);
        assert_eq!(
            next(&v, 3_000, true, false, 0, false),
            None,
            "waits for the first to be read"
        );
        assert!(mark_read(&mut v, &turn_started(2_500)));
        assert_eq!(next(&v, 3_000, true, false, 0, false), Some(2));
    }

    #[test]
    fn an_unread_message_holds_the_next_only_so_long() {
        let mut v = inbox(2);
        v[0].delivered_ms = Some(2_000);
        assert_eq!(
            next(&v, 2_000 + UNREAD_HOLD_MS, true, false, 0, false),
            Some(2)
        );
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
        assert_eq!(
            next(&v, 2_000, false, false, 0, false),
            None,
            "still starting"
        );
        assert_eq!(next(&v, 2_000, false, true, 0, false), Some(1), "mid-turn");
        assert_eq!(
            next(&v, 2_000, true, false, 0, false),
            Some(1),
            "waiting for input"
        );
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
        assert_eq!(next(&v, 5_000, true, false, 0, false), Some(2));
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
        assert_eq!(next(&v, 9_999, true, false, 0, false), None);
        assert_eq!(next(&v, 10_000, true, false, 0, false), Some(1));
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

    /// A message typed in through a session that keeps proofs, for an
    /// agent whose prompt hook reports what it took.
    fn typed(v: &mut [AgentMessage], i: usize, attempt: &str, at: u64) {
        v[i].proof = true;
        v[i].delivered_ms = Some(at);
        v[i].attempts.push(dine_proto::Attempt {
            id: attempt.into(),
            hash: dine_proto::prompt_hash(&v[i].text),
            at_ms: at,
            told: vec![],
            entered: true,
            enter_only: false,
        });
    }

    fn took(text: &str, attempts: &[&str]) -> dine_proto::Took {
        dine_proto::Took {
            hash: dine_proto::prompt_hash(text),
            attempts: attempts.iter().map(|a| a.to_string()).collect(),
            by: Some("claude".into()),
        }
    }

    /// The production loss: a redraw after a start looked like a turn and
    /// marked a message read that the agent never had. With a proof to
    /// wait for, no status or turn reads it; only the session telling that
    /// the program submitted that text, after that typing, does.
    #[test]
    fn a_message_with_a_proof_is_read_only_when_the_agent_submitted_it() {
        let mut v = inbox(1);
        typed(&mut v, 0, "a1", 2_000);
        assert!(
            !mark_read(&mut v, &turn_started(3_000)),
            "a turn is no proof"
        );
        assert_eq!(
            taken(&mut v, &took("m0", &[]), 4_000),
            None,
            "from before it"
        );
        assert_eq!(taken(&mut v, &took("other", &["a1"]), 4_000), None);
        assert!(v[0].read_ms.is_none());
        assert_eq!(taken(&mut v, &took("m0", &["a0", "a1"]), 4_000), Some(1));
        assert_eq!(v[0].read_ms, Some(4_000));
        assert_eq!(taken(&mut v, &took("m0", &["a1"]), 5_000), None, "once");
    }

    /// Two messages with the same text: the proof of the first, told again
    /// to a later watcher, never reads the second.
    #[test]
    fn the_proof_of_one_message_never_reads_another_with_the_same_text() {
        let mut v = Vec::new();
        push(&mut v, "continue", "owner", 1_000, None, false).unwrap();
        push(&mut v, "continue", "owner", 1_000, None, false).unwrap();
        typed(&mut v, 0, "a1", 2_000);
        assert_eq!(taken(&mut v, &took("continue", &["a1"]), 2_500), Some(1));
        typed(&mut v, 1, "a2", 3_000);
        assert_eq!(taken(&mut v, &took("continue", &["a1"]), 3_500), None);
        assert_eq!(
            taken(&mut v, &took("continue", &["a1", "a2"]), 4_000),
            Some(2)
        );
    }

    /// Not taken (no proof came): typed in again once the agent has been
    /// ready a while since the last typing, up to `MAX_ATTEMPTS` times; the
    /// next message waits behind it meanwhile.
    #[test]
    fn a_message_not_taken_is_typed_again_once_the_agent_is_ready_a_while() {
        let mut v = inbox(2);
        typed(&mut v, 0, "a1", 2_000);
        let quiet = RETRY_AFTER_MS;
        let at = 2_000 + quiet;
        assert_eq!(
            next(&v, at - 1, true, false, quiet, false),
            None,
            "too soon"
        );
        assert_eq!(
            next(&v, at, true, false, quiet - 1, false),
            None,
            "not ready long"
        );
        assert_eq!(next(&v, at, false, true, quiet, false), None, "at work");
        assert_eq!(
            next(&v, at, true, false, quiet, false),
            Some(1),
            "typed again"
        );
        // Never past its tries, nor once taken; the next one waits behind it
        // until then, longer than an unread message without a proof holds.
        let late = 2_000 + UNREAD_HOLD_MS;
        assert_eq!(next(&v, late, true, false, quiet, false), Some(1));
        for n in 2..=MAX_ATTEMPTS {
            typed(&mut v, 0, &format!("a{n}"), late);
        }
        assert_eq!(
            next(&v, late + quiet, true, false, quiet, false),
            None,
            "gave up, held"
        );
        assert_eq!(
            next(&v, late + UNREAD_HOLD_MS, true, false, quiet, false),
            Some(2),
            "then the next goes"
        );
        let mut v = inbox(2);
        typed(&mut v, 0, "a1", 2_000);
        taken(&mut v, &took("m0", &["a1"]), 2_500);
        assert_eq!(next(&v, at, true, false, quiet, false), Some(2));
    }

    /// One not taken never holds back what must go in now: a message sent
    /// with `now`, or, while the agent waits on a question (its own turn
    /// asked it with the message queued), the owner's answer.
    #[test]
    fn a_message_not_taken_never_holds_back_one_sent_now_or_an_answer() {
        let mut v = inbox(2);
        typed(&mut v, 0, "a1", 2_000);
        push(&mut v, "stop", "owner", 3_000, None, true).unwrap();
        let at = 2_000 + RETRY_AFTER_MS;
        assert_eq!(next(&v, at, false, true, 0, false), Some(3), "mid-turn");
        let mut v = inbox(2);
        typed(&mut v, 0, "a1", 2_000);
        assert_eq!(next(&v, at, true, false, 0, true), Some(2), "its answer");
        assert_eq!(next(&v, at, true, false, 0, false), None, "idle: waits");
    }

    /// Enter goes only when the input box holds this paste and nothing
    /// else: a paste typed before that showed late, or a draft, would go
    /// with it.
    #[test]
    fn the_box_must_hold_only_this_paste_before_enter() {
        let long: String = (0..45).map(|i| format!("line {i}\n")).collect();
        assert!(holds_only("one line text", "one line text"));
        assert!(holds_only("multi\nline\ntext", "multi\nline\ntext\n"));
        assert!(
            holds_only("[Pasted text #1 +44 lines]", &long),
            "Claude Code"
        );
        assert!(holds_only("[Pasted text #3 +45 lines]", &long), "Cursor");
        assert!(!holds_only(
            "[Pasted text #1 +44 lines][Pasted text #2 +44 lines]",
            &long
        ));
        let late = format!("{}[Pasted text #1 +44 lines]", long.trim_end());
        assert!(!holds_only(&late, &long), "the late paste and this one");
        assert!(!holds_only("[Pasted text #1 +3 lines]", &long));
        assert!(!holds_only("half a thoughtone line text", "one line text"));
    }

    #[test]
    fn a_paste_still_in_the_box_shows_at_the_bottom_of_the_screen() {
        let text = "Line 0: look at the widget module\nLine 1: and check it";
        let mut screen = vec!["old conversation"; 30];
        screen.extend(["┃  Line 0: look at the widget", "┃  module", "╹▀▀▀▀▀▀"]);
        assert!(shows_typed(&screen.join("\n"), text));
        let folded = "\n".repeat(20) + "  [Pasted text #1 +45 lines]\n  ? for shortcuts";
        assert!(shows_typed(&folded, text));
        let empty = "\n".repeat(20) + "› Ask Codex to do anything\n  gpt-5 default";
        assert!(!shows_typed(&empty, text));
        // Only its bottom: the conversation above may hold it from before.
        let above = format!("❯ {text}\n{}› Ask Codex to do anything", "\n".repeat(20));
        assert!(!shows_typed(&above, text));
    }

    /// A message not yet taken is work left: its sandbox is not paused,
    /// and one paused for memory comes back for it.
    #[test]
    fn a_message_not_yet_taken_is_unfinished() {
        let mut v = inbox(1);
        typed(&mut v, 0, "a1", 2_000);
        assert_eq!(unfinished(&v, Some(3_000)), Some(Unfinished::Waiting(1)));
        taken(&mut v, &took("m0", &["a1"]), 4_000);
        assert_eq!(unfinished(&v, Some(5_000)), None);
        // Out of tries, it is owed no answer.
        let mut v = inbox(1);
        v[0].answer_due = true;
        for n in 1..=MAX_ATTEMPTS {
            typed(&mut v, 0, &format!("a{n}"), 2_000);
        }
        assert_eq!(unfinished(&v, None), None);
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
