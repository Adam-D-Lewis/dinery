//! When a sandbox may be paused, and which requests start a paused one
//! again (`dine::pause`).

use dine::model::Workspace;
use dine::pause::{Facts, IDLE_DEFAULT, check, idle_after, wakes};
use dine_proto::{AgentId, PauseReason, Request, WorkspaceId};
use std::time::Duration;

const WS: &str = "abcd1234";

/// A running sandbox with these agents, each `(harness, status)` as JSON.
fn sandbox(agents: &[(serde_json::Value, serde_json::Value)]) -> Workspace {
    let agents: Vec<_> = agents
        .iter()
        .enumerate()
        .map(|(i, (harness, status))| {
            serde_json::json!({
                "index": i, "harness": harness, "prompt": null, "session_id": format!("s{i}"),
                "cwd": "/workspace/widget", "status": status,
            })
        })
        .collect();
    serde_json::from_value(serde_json::json!({
        "id": WS, "name": "widget", "state": "running", "detail": null,
        "projects": [], "agents": agents,
    }))
    .unwrap()
}

fn claude(status: &str) -> (serde_json::Value, serde_json::Value) {
    (
        serde_json::json!({"kind": "claude"}),
        serde_json::json!({ "state": status }),
    )
}

fn facts(w: &Workspace) -> Facts<'_> {
    Facts {
        workspace: w,
        attached: &[],
        busy: 0,
        run_in_flight: false,
        serving: &[],
        left_over: false,
        left: Ok(&[]),
    }
}

#[test]
fn an_idle_running_sandbox_may_be_paused() {
    let w = sandbox(&[claude("idle"), claude("idle")]);
    assert_eq!(check(&facts(&w), PauseReason::Idle), Ok(()));
}

#[test]
fn an_agent_at_work_or_waiting_keeps_its_sandbox_running_and_is_named() {
    for (status, says) in [
        ("working", "is working"),
        ("needs_input", "is waiting for input"),
        ("starting", "is starting"),
    ] {
        let w = sandbox(&[claude("idle"), claude(status)]);
        let why = check(&facts(&w), PauseReason::Asked).unwrap_err();
        assert!(
            why.contains(&format!("agent {WS}.1 {says}")),
            "{status}: {why}"
        );
    }
}

#[test]
fn a_stalled_agent_keeps_its_sandbox_running() {
    let mut w = sandbox(&[claude("idle")]);
    w.agents[0].stalled_since = Some(1);
    let why = check(&facts(&w), PauseReason::Asked).unwrap_err();
    assert!(why.contains(&format!("agent {WS} is stalled")), "{why}");
}

#[test]
fn an_attached_terminal_keeps_its_sandbox_running() {
    let w = sandbox(&[claude("idle"), claude("idle")]);
    let f = Facts {
        attached: &[1],
        ..facts(&w)
    };
    let why = check(&f, PauseReason::Asked).unwrap_err();
    assert!(
        why.contains(&format!("a terminal is attached to agent {WS}.1")),
        "{why}"
    );
}

#[test]
fn a_request_in_progress_or_a_scheduled_run_keeps_it_running() {
    let w = sandbox(&[claude("idle")]);
    let busy = Facts {
        busy: 1,
        ..facts(&w)
    };
    assert!(check(&busy, PauseReason::Idle).is_err());
    let run = Facts {
        run_in_flight: true,
        ..facts(&w)
    };
    let why = check(&run, PauseReason::Idle).unwrap_err();
    assert!(why.contains("scheduled run"), "{why}");
}

#[test]
fn a_command_line_agent_would_start_over_so_its_sandbox_is_not_paused() {
    let shell = (
        serde_json::json!({"kind": "command", "line": "bash -l"}),
        serde_json::json!({"state": "idle"}),
    );
    let w = sandbox(&[claude("idle"), shell]);
    let why = check(&facts(&w), PauseReason::Asked).unwrap_err();
    assert!(why.contains(&format!("agent {WS}.1")), "{why}");
    assert!(why.contains("start over"), "{why}");
}

#[test]
fn an_exited_agent_does_not_matter() {
    let exited = (
        serde_json::json!({"kind": "command", "line": "make test"}),
        serde_json::json!({"state": "exited", "code": 0}),
    );
    let w = sandbox(&[claude("idle"), exited]);
    assert_eq!(check(&facts(&w), PauseReason::Idle), Ok(()));
}

#[test]
fn only_a_running_sandbox_is_paused() {
    let mut w = sandbox(&[claude("idle")]);
    w.state = dine_proto::SandboxState::Stopped;
    assert!(check(&facts(&w), PauseReason::Asked).is_err());
}

#[test]
fn a_listening_server_is_work_for_the_idle_pause_but_not_when_asked() {
    let w = sandbox(&[claude("idle")]);
    let f = Facts {
        serving: &[3000],
        ..facts(&w)
    };
    let why = check(&f, PauseReason::Idle).unwrap_err();
    assert!(why.contains("3000"), "{why}");
    assert_eq!(check(&f, PauseReason::Asked), Ok(()));
}

#[test]
fn the_idle_time_reads_hours_minutes_and_seconds_and_turns_off() {
    assert_eq!(idle_after(None), Ok(Some(IDLE_DEFAULT)));
    assert_eq!(IDLE_DEFAULT, Duration::from_secs(7200));
    assert_eq!(idle_after(Some("2h")), Ok(Some(Duration::from_secs(7200))));
    assert_eq!(idle_after(Some("90m")), Ok(Some(Duration::from_secs(5400))));
    assert_eq!(idle_after(Some("30s")), Ok(Some(Duration::from_secs(30))));
    assert_eq!(idle_after(Some("45")), Ok(Some(Duration::from_secs(45))));
    assert_eq!(idle_after(Some("0")), Ok(None));
    assert_eq!(idle_after(Some("off")), Ok(None));
    assert!(idle_after(Some("soon")).is_err());
    assert!(idle_after(Some("-5m")).is_err());
}

#[test]
fn requests_that_use_a_sandbox_wake_it_and_the_rest_do_not() {
    let ws: WorkspaceId = WS.parse().unwrap();
    let agent = AgentId {
        workspace: ws.clone(),
        index: 0,
    };
    let woken = [
        Request::Attach {
            agent: agent.clone(),
        },
        Request::Tunnel {
            workspace: ws.clone(),
            port: 3000,
        },
        Request::Changes {
            workspace: ws.clone(),
        },
        Request::StopAgent {
            agent: agent.clone(),
        },
    ];
    for r in &woken {
        assert_eq!(wakes(r), Some(&ws), "{r:?}");
    }
    let left = [
        Request::List,
        Request::Stop {
            workspace: ws.clone(),
        },
        Request::Start {
            workspace: ws.clone(),
        },
        Request::Remove {
            workspace: ws.clone(),
            force: false,
        },
        Request::Pause {
            workspace: ws.clone(),
        },
        Request::FailureLog {
            workspace: ws.clone(),
        },
        // Reading its CPU and memory is no reason to boot it.
        Request::Vitals {
            workspace: ws.clone(),
            from_ms: None,
            to_ms: None,
            max_points: None,
        },
        Request::Checkpoints {
            workspace: ws.clone(),
        },
        Request::Recover {
            workspace: ws.clone(),
        },
    ];
    for r in &left {
        assert_eq!(wakes(r), None, "{r:?}");
    }
}

/// One message in an agent's inbox, as JSON.
fn message(id: u64, delivered: Option<u64>, due: bool) -> dine_proto::AgentMessage {
    serde_json::from_value(serde_json::json!({
        "id": id, "text": "fix the flaky test", "from": "owner", "queued_ms": 1,
        "delivered_ms": delivered, "answer_due": due,
    }))
    .unwrap()
}

/// An idle agent is idle only once it has answered: a message queued for
/// it, typed in but not taken, or taken with no turn ended since, is work
/// in progress, and its sandbox is never paused for it, for any reason.
#[test]
fn an_unanswered_message_keeps_its_sandbox_running_and_is_named() {
    for (m, ended, says) in [
        (message(19, None, false), None, "has message 19 waiting"),
        (
            message(19, Some(100), true),
            None,
            "has not answered message 19",
        ),
        (
            message(19, Some(100), true),
            Some(90),
            "has not answered message 19",
        ),
    ] {
        let mut w = sandbox(&[claude("idle"), claude("idle")]);
        w.agents[1].inbox = vec![m];
        w.agents[1].turns.ended = ended;
        for why in [PauseReason::Memory, PauseReason::Idle, PauseReason::Asked] {
            let no = check(&facts(&w), why).unwrap_err();
            assert!(no.contains(&format!("agent {WS}.1 {says}")), "{no}");
        }
    }
}

/// A turn that ended after the message went in answered it; a message an
/// older dined delivered is not waited for.
#[test]
fn an_answered_message_does_not_keep_its_sandbox_running() {
    for (m, ended) in [
        (message(19, Some(100), true), Some(150)),
        (message(19, Some(100), false), None),
    ] {
        let mut w = sandbox(&[claude("idle")]);
        w.agents[0].inbox = vec![m];
        w.agents[0].turns.ended = ended;
        assert_eq!(check(&facts(&w), PauseReason::Memory), Ok(()));
    }
}

// An agent idle for the idle time can leave things running: a server, a
// browser, a loop polling CI. Once the whole sandbox has used almost no CPU
// for the stray time, they are left over: a port no longer keeps it from
// pausing (the pause ends them).
#[test]
fn a_port_left_in_a_sandbox_quiet_for_the_stray_time_no_longer_keeps_it_running() {
    let w = sandbox(&[claude("idle")]);
    let f = Facts {
        serving: &[8000],
        left_over: true,
        ..facts(&w)
    };
    assert_eq!(check(&f, PauseReason::Idle), Ok(()));
    let f = Facts {
        left_over: false,
        ..f
    };
    assert!(
        check(&f, PauseReason::Idle)
            .unwrap_err()
            .contains("serves port 8000")
    );
}

// One rule for every pause, the offer in a memory refusal included: work
// an idle agent left running (a loop watching CI) keeps the sandbox, for an
// asked pause as for the others, until the sandbox has been quiet for the
// stray time; what runs in it, when not looked at yet, keeps it too.
#[test]
fn work_left_running_keeps_a_sandbox_from_any_pause_until_it_is_left_over() {
    let w = sandbox(&[claude("idle")]);
    let work = ["agent abcd1234 has work running: 4242 gh run watch 77".to_owned()];
    let f = Facts {
        left: Ok(&work),
        ..facts(&w)
    };
    for why in [PauseReason::Asked, PauseReason::Memory, PauseReason::Idle] {
        let no = check(&f, why).unwrap_err();
        assert!(no.contains("gh run watch 77"), "{why:?}: {no}");
    }
    let f = Facts {
        left_over: true,
        ..f
    };
    for why in [PauseReason::Asked, PauseReason::Memory, PauseReason::Idle] {
        assert_eq!(check(&f, why), Ok(()), "{why:?}");
    }
    let unseen = Facts {
        left: Err("what runs in it has not been looked at yet"),
        ..facts(&w)
    };
    assert!(
        check(&unseen, PauseReason::Asked)
            .unwrap_err()
            .contains("not been looked at yet")
    );
}

// The quiet clock: a reading at or under a tenth of a CPU starts it (or
// keeps it going), a busier reading or a missing one stops it.
#[test]
fn a_sandbox_is_quiet_from_its_first_reading_under_a_tenth_of_a_cpu() {
    use dine::pause::quiet_since;
    assert_eq!(quiet_since(None, Some(50), 1_000), Some(1_000));
    assert_eq!(quiet_since(Some(1_000), Some(100), 5_000), Some(1_000));
    assert_eq!(quiet_since(Some(1_000), Some(101), 6_000), None);
    assert_eq!(quiet_since(Some(1_000), None, 6_000), None);
}

// What an idle agent left running is left over once the sandbox has been
// quiet for the stray time (`DINE_IDLE_STRAY`, 15 minutes unless set; off:
// never).
#[test]
fn work_is_left_over_after_the_stray_time_of_quiet() {
    use dine::pause::{STRAY_DEFAULT, left_over, stray_after};
    assert_eq!(stray_after(None), Ok(Some(STRAY_DEFAULT)));
    assert_eq!(STRAY_DEFAULT, Duration::from_secs(15 * 60));
    assert_eq!(stray_after(Some("off")), Ok(None));
    let stray = Some(Duration::from_secs(60));
    assert!(left_over(Some(1_000), 61_000, stray));
    assert!(!left_over(Some(1_000), 60_999, stray));
    assert!(!left_over(None, 61_000, stray));
    assert!(!left_over(Some(1_000), 10_000_000, None));
}

// A quiet stretch read back from a sandbox's kept vitals after a dined
// restart: the run of quiet readings that ends now, cut by a busy reading,
// an unmeasured one, or a gap longer than a restart leaves.
#[test]
fn a_quiet_stretch_is_read_back_from_history_up_to_a_busy_reading_or_a_long_gap() {
    use dine::pause::{QUIET_GAP_MS, quiet_since_history};
    let now = 1_000_000_000;
    let quiet = [
        (now - 9000, Some(10)),
        (now - 6000, Some(20)),
        (now - 3000, Some(5)),
    ];
    assert_eq!(quiet_since_history(&quiet, now), Some(now - 9000));
    let busy_then = [
        (now - 9000, Some(900)),
        (now - 6000, Some(20)),
        (now - 3000, Some(5)),
    ];
    assert_eq!(quiet_since_history(&busy_then, now), Some(now - 6000));
    let gap = [(now - QUIET_GAP_MS - 9000, Some(10)), (now - 3000, Some(5))];
    assert_eq!(quiet_since_history(&gap, now), Some(now - 3000));
    assert_eq!(quiet_since_history(&[(now - 3000, None)], now), None);
    assert_eq!(
        quiet_since_history(&[(now - QUIET_GAP_MS - 1, Some(1))], now),
        None
    );
    assert_eq!(quiet_since_history(&[], now), None);
}

// After a restart dined counts a sandbox's idle time from its agents' last
// status change, which it keeps, not from its own start.
#[test]
fn the_last_activity_survives_a_restart_through_the_agents_status_changes() {
    use dine::pause::last_active;
    let born = 5000;
    assert_eq!(last_active(None, [Some(1000), Some(2000)], born), 2000);
    assert_eq!(last_active(Some(7000), [Some(2000)], born), 7000);
    assert_eq!(last_active(None, [None], born), born);
}

/// The orchestrator answers the chat at any time: idle is its normal state,
/// so it is never paused for that. Memory or a person may still pause it.
#[test]
fn an_orchestrator_is_never_paused_for_being_idle() {
    let mut w = sandbox(&[claude("idle")]);
    w.orchestrator = true;
    let why = check(&facts(&w), PauseReason::Idle).unwrap_err();
    assert!(why.contains("orchestrator"), "{why}");
    assert_eq!(check(&facts(&w), PauseReason::Memory), Ok(()));
    assert_eq!(check(&facts(&w), PauseReason::Asked), Ok(()));
}
