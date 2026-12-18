//! What the orchestrator is told about its owner's agents: a turn that
//! ended, a question, a stall, an exit, a failed sandbox, each once.

use dine::orchestrate::{Event, Snapshot, events, note};
use dine_proto::delegate::Delegate;
use dine_proto::{AgentInfo, AgentStatus, Harness, SandboxState};

fn agent(id: &str, status: AgentStatus) -> AgentInfo {
    serde_json::from_value(serde_json::json!({
        "id": id, "harness": Harness::Claude, "prompt": "fix the login form",
        "status": status, "since": 1,
    }))
    .unwrap()
}

fn sandbox(id: &str, state: SandboxState, agents: Vec<AgentInfo>) -> Delegate {
    serde_json::from_value(serde_json::json!({
        "machine": "lab-id", "machine_name": "lab", "id": id, "name": "app",
        "state": state, "detail": null, "projects": ["app"], "agents": agents, "parent": null,
    }))
    .unwrap()
}

const ME: &str = "orch0001";

fn look(list: &[Delegate]) -> Snapshot {
    Snapshot::of(list, &ME.parse().unwrap())
}

#[test]
fn the_first_look_only_records() {
    let now = look(&[sandbox(
        "k3x9ab2q",
        SandboxState::Running,
        vec![agent("k3x9ab2q", AgentStatus::NeedsInput)],
    )]);
    assert!(events(None, &now).is_empty());
}

#[test]
fn a_turn_that_ended_a_question_and_an_exit_are_told_once() {
    let before = look(&[
        sandbox(
            "k3x9ab2q",
            SandboxState::Running,
            vec![agent("k3x9ab2q", AgentStatus::Working)],
        ),
        sandbox(
            "p7m2c8rd",
            SandboxState::Running,
            vec![agent("p7m2c8rd", AgentStatus::Working)],
        ),
        sandbox(
            "q1w2e3r4",
            SandboxState::Running,
            vec![agent("q1w2e3r4", AgentStatus::Idle)],
        ),
    ]);
    let after = look(&[
        sandbox(
            "k3x9ab2q",
            SandboxState::Running,
            vec![agent("k3x9ab2q", AgentStatus::Idle)],
        ),
        sandbox(
            "p7m2c8rd",
            SandboxState::Running,
            vec![agent("p7m2c8rd", AgentStatus::NeedsInput)],
        ),
        sandbox(
            "q1w2e3r4",
            SandboxState::Running,
            vec![agent("q1w2e3r4", AgentStatus::Exited { code: 1 })],
        ),
    ]);
    let got = events(Some(&before), &after);
    let kinds: Vec<(String, Event)> = got
        .iter()
        .map(|(a, e, _)| (a.to_string(), e.clone()))
        .collect();
    assert_eq!(
        kinds,
        vec![
            ("k3x9ab2q".into(), Event::Finished),
            ("p7m2c8rd".into(), Event::NeedsInput),
            ("q1w2e3r4".into(), Event::Exited { code: 1 }),
        ]
    );
    // Nothing changed since: nothing to tell.
    assert!(events(Some(&after), &after).is_empty());
}

#[test]
fn a_stall_and_a_failed_sandbox_are_told() {
    let before = look(&[
        sandbox(
            "k3x9ab2q",
            SandboxState::Running,
            vec![agent("k3x9ab2q", AgentStatus::Working)],
        ),
        sandbox(
            "p7m2c8rd",
            SandboxState::Creating,
            vec![agent("p7m2c8rd", AgentStatus::Starting)],
        ),
    ]);
    let mut stalled = agent("k3x9ab2q", AgentStatus::Working);
    stalled.stalled_since = Some(5);
    stalled.stalled_why = Some("no progress for 12 minutes".into());
    let after = look(&[
        sandbox("k3x9ab2q", SandboxState::Running, vec![stalled]),
        sandbox(
            "p7m2c8rd",
            SandboxState::Failed,
            vec![agent("p7m2c8rd", AgentStatus::Starting)],
        ),
    ]);
    let got: Vec<Event> = events(Some(&before), &after)
        .into_iter()
        .map(|(_, e, _)| e)
        .collect();
    assert_eq!(got, vec![Event::Stalled, Event::Failed]);
}

#[test]
fn the_orchestrator_is_never_told_about_itself_or_new_agents() {
    let before = look(&[sandbox(
        ME,
        SandboxState::Running,
        vec![agent(ME, AgentStatus::Working)],
    )]);
    let after = look(&[
        sandbox(
            ME,
            SandboxState::Running,
            vec![agent(ME, AgentStatus::Idle)],
        ),
        // Started since the last look, already waiting: no turn of it ended.
        sandbox(
            "k3x9ab2q",
            SandboxState::Running,
            vec![agent("k3x9ab2q", AgentStatus::Idle)],
        ),
    ]);
    assert!(events(Some(&before), &after).is_empty());
}

#[test]
fn the_note_names_each_agent_where_it_runs_and_stays_short() {
    let before = look(&[sandbox(
        "k3x9ab2q",
        SandboxState::Running,
        vec![agent("k3x9ab2q", AgentStatus::Working)],
    )]);
    let after = look(&[sandbox(
        "k3x9ab2q",
        SandboxState::Running,
        vec![agent("k3x9ab2q", AgentStatus::Idle)],
    )]);
    let text = note(&events(Some(&before), &after));
    assert!(text.starts_with("[dine] "), "{text}");
    assert!(
        text.contains("k3x9ab2q (app, on lab) finished its turn"),
        "{text}"
    );
    let many: Vec<_> = (0..40)
        .map(|_| {
            (
                "k3x9ab2q".parse().unwrap(),
                Event::Finished,
                "app, on lab".to_owned(),
            )
        })
        .collect();
    let text = note(&many);
    assert!(text.lines().count() <= 22, "{text}");
    assert!(text.contains("and 20 more"), "{text}");
}

/// A whole turn between two looks still ended: idle then, idle now, but
/// idle since a later time.
#[test]
fn a_turn_that_began_and_ended_between_two_looks_is_told() {
    let before = look(&[sandbox(
        "k3x9ab2q",
        SandboxState::Running,
        vec![agent("k3x9ab2q", AgentStatus::Idle)],
    )]);
    let mut later = agent("k3x9ab2q", AgentStatus::Idle);
    later.since = Some(9);
    let after = look(&[sandbox("k3x9ab2q", SandboxState::Running, vec![later])]);
    let got: Vec<Event> = events(Some(&before), &after)
        .into_iter()
        .map(|(_, e, _)| e)
        .collect();
    assert_eq!(got, vec![Event::Finished]);
}
