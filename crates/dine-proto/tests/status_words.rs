//! What `dine ls` and `dine wait` print for an agent: dine's view, not only
//! the harness's last word.

use dine_proto::{AgentInfo, AgentStatus, Harness, SandboxState};

const UP: SandboxState = SandboxState::Running;

fn agent(status: AgentStatus) -> AgentInfo {
    AgentInfo {
        id: "ab12cd34".parse().unwrap(),
        harness: Harness::Claude,
        prompt: None,
        name: None,
        status,
        activity: None,
        since: None,
        stopped: false,
        started_by: None,
        note: None,
        stalled_since: None,
        stalled_why: None,
        pid: None,
        unseen_since: None,
        unpushed: None,
        unpushed_at: None,
        cut_short: None,
        model: None,
    }
}

#[test]
fn an_agent_reads_as_dine_sees_it() {
    assert_eq!(agent(AgentStatus::Working).state_word(UP), "working");
    assert_eq!(agent(AgentStatus::NeedsInput).state_word(UP), "needs input");
    assert_eq!(
        agent(AgentStatus::Exited { code: 2 }).state_word(UP),
        "exited (code 2)"
    );
    let stalled = AgentInfo {
        stalled_since: Some(1),
        ..agent(AgentStatus::Working)
    };
    assert_eq!(stalled.state_word(UP), "stalled");
    assert_eq!(
        agent(AgentStatus::Exited { code: -1 }).state_word(UP),
        "lost"
    );
    let given_up = AgentInfo {
        note: Some("It crashed 3 times".into()),
        ..agent(AgentStatus::Exited { code: 137 })
    };
    assert_eq!(given_up.state_word(UP), "needs you (exited, code 137)");
    let stopped = AgentInfo {
        stopped: true,
        ..agent(AgentStatus::Exited { code: 143 })
    };
    assert_eq!(stopped.state_word(UP), "stopped");
}

#[test]
fn a_stopped_or_failed_sandbox_has_no_working_idle_or_waiting_agent() {
    for s in [
        AgentStatus::Working,
        AgentStatus::Idle,
        AgentStatus::NeedsInput,
        AgentStatus::Starting,
    ] {
        assert_eq!(agent(s).state_word(SandboxState::Stopped), "stopped");
        assert_eq!(agent(s).state_word(SandboxState::Failed), "failed");
    }
    let stalled = AgentInfo {
        stalled_since: Some(1),
        ..agent(AgentStatus::Working)
    };
    assert_eq!(stalled.state_word(SandboxState::Stopped), "stopped");
    // An exit is final: it says so whatever the sandbox does now.
    assert_eq!(
        agent(AgentStatus::Exited { code: 0 }).state_word(SandboxState::Stopped),
        "exited (code 0)"
    );
}

#[test]
fn dine_screen_says_why_an_agent_is_stalled() {
    let why = "no progress for 12 minutes; tool `sleep 600` running";
    assert_eq!(
        dine_proto::screen_status(AgentStatus::Working, Some(why)),
        format!("stalled: {why}")
    );
    assert_eq!(
        dine_proto::screen_status(AgentStatus::Working, None),
        "working"
    );
}
