//! Every launch of an agent gets the variables its sandbox was granted,
//! each holding its placeholder: the first start, a start after the agent
//! was stopped, another agent in the running sandbox, the relaunch onto a
//! new dine-guest after dined updates, and the resume after the sandbox
//! stops and starts. Before, dined set them once, in msb's saved config
//! (`msb modify --env`), and launched every agent with none of its own: on
//! a fleet machine every Claude Code agent launched after the first had no
//! `CLAUDE_CODE_OAUTH_TOKEN` and answered "Not logged in".
//!
//! The stand-in msb gives a program exactly the `-e` variables of its
//! `msb exec` (`tests/fake-msb.sh`), so what a launch carries is what the
//! agent gets.

use crate::common;
use common::fake::{PROMPT, WIDGET, World};
use dine_proto::{AgentId, AgentStatus};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// A `claude setup-token` token's shape, fake.
const TOKEN: &str = "sk-ant-oat01-fake-test-token";

/// The variables a sandbox holding the `claude` credential gives an agent,
/// each with msb's placeholder for its own secret (`policy::secret_name`).
fn granted() -> Vec<String> {
    use sha2::Digest;
    ["CLAUDE_CODE_OAUTH_TOKEN", "REST_OF_CLAUDE_CODE_OAUTH_TOKEN"]
        .iter()
        .map(|var| {
            let hash = sha2::Sha256::digest(var.as_bytes());
            let hex: String = hash[..8].iter().map(|b| format!("{b:02x}")).collect();
            format!("{var}=$MSB_DINE_SECRET_{hex}")
        })
        .collect()
}

/// A world holding a second Claude account, `claude-work`.
fn world(env: Vec<(String, String)>) -> World {
    let w = World::start_with(env);
    let out =
        w.d.run(&["cred", "add", "claude-work"], &format!("{TOKEN}\n"));
    assert!(
        out.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&out.stderr),
        w.d.log()
    );
    w
}

fn new_claude(w: &World) -> AgentId {
    w.d.new_agent(&[WIDGET, PROMPT, "--agent", "claude", "--cred", "claude-work"])
}

fn session(w: &World, id: &AgentId, ext: &str) -> PathBuf {
    w.guest(id).join(format!("run/sessions/{id}{ext}"))
}

fn launches_of(w: &World, id: &AgentId) -> usize {
    let want = format!("launch {id} ");
    w.launches().iter().filter(|l| l.starts_with(&want)).count()
}

async fn until(w: &World, what: &str, ok: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !ok() {
        assert!(
            Instant::now() < deadline,
            "never {what}: {:?}\n{}",
            w.events(),
            w.d.log()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The program of `id`'s latest launch got every granted variable.
fn assert_logged_in(w: &World, id: &AgentId, launch: &str) {
    let env = std::fs::read_to_string(session(w, id, ".env")).unwrap_or_default();
    let lines: Vec<&str> = env.lines().collect();
    for want in granted() {
        assert!(
            lines.contains(&want.as_str()),
            "{launch}: the agent's program has no {want}; it got {lines:?}\n{:?}",
            w.events()
        );
    }
}

#[tokio::test]
async fn the_first_launch_gets_the_granted_variables() {
    let w = world(Vec::new());
    let id = new_claude(&w);
    w.wait_running(&id).await;
    until(&w, "launched", || launches_of(&w, &id) == 1).await;
    assert_logged_in(&w, &id, "first launch");
}

#[tokio::test]
async fn an_agent_stopped_then_started_again_is_logged_in() {
    let w = world(Vec::new());
    let id = new_claude(&w);
    w.wait_running(&id).await;
    until(&w, "launched", || launches_of(&w, &id) == 1).await;
    w.d.cli(&["kill", &id.to_string()]);
    let deadline = Instant::now() + Duration::from_secs(20);
    while !matches!(w.d.agent(&id).await.1.status, AgentStatus::Exited { .. }) {
        assert!(Instant::now() < deadline, "{:?}", w.d.agent(&id).await);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // Its sandbox runs on; starting it starts its stopped agent.
    w.d.cli(&["start", &id.workspace.to_string()]);
    until(&w, "started again", || launches_of(&w, &id) == 2).await;
    assert_logged_in(&w, &id, "start after stop");
    let launched = w.launches();
    assert!(
        launched.last().unwrap().contains("--resume"),
        "not resumed in its conversation: {launched:?}"
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let (_, a) = w.d.agent(&id).await;
        if !matches!(a.status, AgentStatus::Exited { .. }) {
            break;
        }
        assert!(Instant::now() < deadline, "still shown stopped: {a:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn another_agent_in_the_running_sandbox_is_logged_in() {
    let w = world(Vec::new());
    let id = new_claude(&w);
    w.wait_running(&id).await;
    let out = w.d.cli(&[
        "agent",
        &id.workspace.to_string(),
        "--agent",
        "claude",
        "--no-attach",
        "a second task",
    ]);
    let second: AgentId = String::from_utf8(out.stdout)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    until(&w, "the second agent launched", || {
        launches_of(&w, &second) == 1
    })
    .await;
    assert_logged_in(&w, &second, "dine agent");
}

#[tokio::test]
async fn an_agent_moved_onto_a_new_dine_guest_after_an_update_is_logged_in() {
    let guest = std::env::temp_dir().join(format!("dine-guest-login-{}", std::process::id()));
    std::fs::write(&guest, "#!/bin/sh\n# build 1\n").unwrap();
    let mut w = world(vec![
        ("DINE_GUEST".into(), guest.display().to_string()),
        ("DINE_GUEST_ROLLOUT_MS".into(), "200".into()),
        ("DINE_GUEST_QUIET_MS".into(), "0".into()),
    ]);
    let id = new_claude(&w);
    w.wait_running(&id).await;
    until(&w, "launched", || launches_of(&w, &id) == 1).await;
    // The update: dined restarts shipping another dine-guest, and moves the
    // idle agent onto it by starting it again in its conversation.
    std::fs::write(&guest, "#!/bin/sh\n# build 2\n").unwrap();
    w.d.crash_and_restart();
    until(&w, "moved onto the new dine-guest", || {
        launches_of(&w, &id) == 2
    })
    .await;
    assert_logged_in(&w, &id, "relaunch after an update");
    let _ = std::fs::remove_file(&guest);
}

#[tokio::test]
async fn agents_resumed_when_their_sandbox_starts_again_are_logged_in() {
    let w = world(Vec::new());
    let id = new_claude(&w);
    w.wait_running(&id).await;
    until(&w, "launched", || launches_of(&w, &id) == 1).await;
    w.d.cli(&["stop", &id.workspace.to_string()]);
    w.d.cli(&["start", &id.workspace.to_string()]);
    until(&w, "resumed", || launches_of(&w, &id) == 2).await;
    assert_logged_in(&w, &id, "resume after the sandbox started again");
}
