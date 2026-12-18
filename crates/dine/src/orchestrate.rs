//! What the orchestrator is told about its owner's agents
//! (docs/design/orchestrator.md, the watch loop): each look at every
//! sandbox of its owner is compared with the last one, and what changed
//! that it should act on becomes one note from dine.

use dine_proto::delegate::Delegate;
use dine_proto::{AgentId, AgentStatus, SandboxState, WorkspaceId};
use std::collections::BTreeMap;

/// Lines one note names before it says how many more there are.
const MAX_LINES: usize = 20;

/// Something that happened to an agent since the last look.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// It was working and is idle now, or idle since later: a turn ended.
    Finished,
    /// It waits for input: a question or a permission prompt.
    NeedsInput,
    /// It says it works but has made no progress for a while.
    Stalled,
    Exited {
        code: i32,
    },
    /// Its sandbox failed.
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Seen {
    id: AgentId,
    status: AgentStatus,
    since: Option<u64>,
    stalled: bool,
    failed: bool,
    /// "app, on lab", for the note.
    place: String,
}

/// The owner's agents as one look found them, the orchestrator's own left out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot(BTreeMap<String, Seen>);

impl Snapshot {
    pub fn of(list: &[Delegate], me: &WorkspaceId) -> Snapshot {
        let mut seen = BTreeMap::new();
        for w in list.iter().filter(|w| w.id != *me) {
            for a in &w.agents {
                seen.insert(
                    a.id.to_string(),
                    Seen {
                        id: a.id.clone(),
                        status: a.status,
                        since: a.since,
                        stalled: a.stalled_since.is_some(),
                        failed: w.state == SandboxState::Failed,
                        place: format!("{}, on {}", w.name, w.machine_name),
                    },
                );
            }
        }
        Snapshot(seen)
    }
}

/// What changed from `before` to `now`, for agents seen both times, each
/// with where it runs. Nothing on the first look.
pub fn events(before: Option<&Snapshot>, now: &Snapshot) -> Vec<(AgentId, Event, String)> {
    let Some(before) = before else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (id, n) in &now.0 {
        let Some(b) = before.0.get(id) else { continue };
        let event = if n.failed && !b.failed {
            Some(Event::Failed)
        } else if let (AgentStatus::Exited { code }, false) =
            (n.status, matches!(b.status, AgentStatus::Exited { .. }))
        {
            Some(Event::Exited { code })
        } else if n.status == AgentStatus::NeedsInput && b.status != AgentStatus::NeedsInput {
            Some(Event::NeedsInput)
        } else if n.stalled && !b.stalled {
            Some(Event::Stalled)
        } else if n.status == AgentStatus::Idle
            && (b.status == AgentStatus::Working
                || (b.status == AgentStatus::Idle && n.since != b.since))
        {
            Some(Event::Finished)
        } else {
            None
        };
        if let Some(e) = event {
            out.push((n.id.clone(), e, n.place.clone()));
        }
    }
    out
}

/// One message for the orchestrator naming every event, at most
/// `MAX_LINES` of them.
pub fn note(events: &[(AgentId, Event, String)]) -> String {
    let mut lines = vec![
        "[dine] Since the last look (check with dine show, then act or tell the owner):".to_owned(),
    ];
    for (id, e, place) in events.iter().take(MAX_LINES) {
        let what = match e {
            Event::Finished => "finished its turn".to_owned(),
            Event::NeedsInput => "waits for input".to_owned(),
            Event::Stalled => "is stalled".to_owned(),
            Event::Exited { code } => format!("exited (code {code})"),
            Event::Failed => "its sandbox failed".to_owned(),
        };
        lines.push(format!("- {id} ({place}) {what}"));
    }
    if events.len() > MAX_LINES {
        lines.push(format!("- and {} more", events.len() - MAX_LINES));
    }
    lines.join("\n")
}
