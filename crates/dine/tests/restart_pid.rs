//! After a dined restart, an agent whose program kept running reports that
//! same program (its pid) at once: dined attaches to its existing session
//! when it takes the running sandbox back, instead of waiting for a
//! watchdog pass, which skips a sandbox for as long as anything else holds
//! it (a pause attempt, a failed health check). Before, an idle agent
//! could show no program after a restart, and the deploy gate reported it
//! disturbed ("no longer reports its program") although it ran on.

use crate::common;
use common::fake::{PROMPT, WIDGET, World};
use dine_proto::{AgentId, AgentStatus, SandboxState};
use std::time::{Duration, Instant};

async fn pid_of(w: &World, id: &AgentId) -> Option<u32> {
    let (ws, a) = w.d.agent(id).await;
    (ws.state == SandboxState::Running)
        .then_some(a.pid)
        .flatten()
}

#[tokio::test]
async fn an_idle_agent_reports_its_running_program_right_after_a_dined_restart() {
    // A watchdog pass every 10 minutes: only taking the sandbox back can
    // learn the pid within the test.
    let mut w = World::start_with(vec![("DINE_WATCHDOG_MS".into(), "600000".into())]);
    w.add_credential();
    let id =
        w.d.new_agent(&[WIDGET, PROMPT, "--agent", "claude", "--cred", "anthropic"]);
    // Idle, as dined saw it before the restart: not still starting.
    w.d.wait_started(&id).await;
    let session = w.guest(&id).join(format!("run/sessions/{id}.pid"));
    std::fs::write(&session, "751").unwrap();
    let launches = w.launches().len();

    w.d.crash_and_restart();
    let deadline = Instant::now() + Duration::from_secs(10);
    let pid = loop {
        if let Some(p) = pid_of(&w, &id).await {
            break p;
        }
        assert!(
            Instant::now() < deadline,
            "no program listed after the restart: {:?}\n{}",
            w.d.agent(&id).await,
            w.d.log()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(pid, 751, "another program");
    let (_, a) = w.d.agent(&id).await;
    assert_eq!(a.status, AgentStatus::Idle, "its status changed");
    assert_eq!(w.launches().len(), launches, "it was started again");
}

/// An agent whose program dined started again (stopped and started, as
/// after a crash or a model switch) reports no program until dined has
/// read the new one, never the one that ended. The deploy gate notes each
/// agent's program before a self-update restarts dined: with the ended
/// program's pid there, a restart that touched nothing read as one that
/// started another program ("runs another program: pid X, now Y"), and
/// the update was put back.
#[tokio::test]
async fn an_agent_started_again_never_shows_the_deploy_gate_its_ended_program() {
    use dine::update::gate;
    use dine_proto::{Request, Response};
    let mut w = World::start_with(vec![("DINE_WATCHDOG_MS".into(), "600000".into())]);
    w.add_credential();
    let id =
        w.d.new_agent(&[WIDGET, PROMPT, "--agent", "claude", "--cred", "anthropic"]);
    w.wait_running(&id).await;
    // dined reads its program when it takes the running sandbox back after
    // a restart, which a self-update makes as systemd does (SIGTERM).
    w.d.restart();
    let deadline = Instant::now() + Duration::from_secs(10);
    let first = loop {
        if let Some(p) = pid_of(&w, &id).await {
            break p;
        }
        assert!(Instant::now() < deadline, "no pid\n{}", w.d.log());
        tokio::time::sleep(Duration::from_millis(100)).await;
    };

    let r = w.d.request(Request::StopAgent { agent: id.clone() }).await;
    assert!(matches!(r, Response::Ok), "{r:?}");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !matches!(w.d.agent(&id).await.1.status, AgentStatus::Exited { .. }) {
        assert!(Instant::now() < deadline, "never stopped\n{}", w.d.log());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let r =
        w.d.request(Request::Start {
            workspace: id.workspace.clone(),
        })
        .await;
    assert!(matches!(r, Response::Ok), "{r:?}");
    let session = w.guest(&id).join(format!("run/sessions/{id}.pid"));
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let now: Option<u32> = std::fs::read_to_string(&session)
            .ok()
            .and_then(|p| p.trim().parse().ok());
        if now.is_some_and(|p| p != first) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "not started again\n{}",
            w.d.log()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_ne!(
        pid_of(&w, &id).await,
        Some(first),
        "it shows its ended program"
    );

    // A self-update's gate around a restart of dined that touches nothing.
    let socket = w.d.home.join("dined.sock");
    let before = gate::take(&socket, Duration::from_secs(1)).await.unwrap();
    w.d.restart();
    let r = gate::compare(&socket, &before, gate::PID_WAIT).await;
    assert_eq!(r, Ok(()), "{}", w.d.log());
}

/// A look at an agent's program that began before dined started the program
/// again (a watchdog pass, in flight while the agent was stopped and
/// started) answers with the program that ended: dined never lists that
/// pid as the agent's, or the deploy gate would take it for the program
/// that runs.
#[tokio::test]
async fn a_pid_read_before_the_agent_started_again_is_never_listed() {
    use dine_proto::{Request, Response};
    let w = World::start_with(vec![("DINE_WATCHDOG_MS".into(), "2000".into())]);
    w.add_credential();
    let id =
        w.d.new_agent(&[WIDGET, PROMPT, "--agent", "claude", "--cred", "anthropic"]);
    w.wait_running(&id).await;
    let deadline = Instant::now() + Duration::from_secs(20);
    let first = loop {
        if let Some(p) = pid_of(&w, &id).await {
            break p;
        }
        assert!(Instant::now() < deadline, "no pid\n{}", w.d.log());
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    // A watchdog pass has read `first` and has not answered yet.
    w.hold("health");
    w.wait_held("health");

    let r = w.d.request(Request::StopAgent { agent: id.clone() }).await;
    assert!(matches!(r, Response::Ok), "{r:?}");
    let r =
        w.d.request(Request::Start {
            workspace: id.workspace.clone(),
        })
        .await;
    assert!(matches!(r, Response::Ok), "{r:?}");
    let session = w.guest(&id).join(format!("run/sessions/{id}.pid"));
    let deadline = Instant::now() + Duration::from_secs(20);
    while std::fs::read_to_string(&session)
        .ok()
        .and_then(|p| p.trim().parse::<u32>().ok())
        .is_none_or(|p| p == first)
    {
        assert!(
            Instant::now() < deadline,
            "not started again\n{}",
            w.d.log()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    w.release("health");
    let until = Instant::now() + Duration::from_millis(1500);
    while Instant::now() < until {
        assert_ne!(
            pid_of(&w, &id).await,
            Some(first),
            "it lists the ended program"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}
