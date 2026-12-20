//! A sandbox made before dine changed its secret rules gets the new ones
//! when it next boots: before the boot of a stopped one, and for one that
//! runs, at the boot after. dine never stops or restarts a running sandbox
//! for rules (crates/dine/tests/restart_invariants.rs): it shows that they
//! wait. Against the stand-in `msb` of `common::fake`, which keeps saved and
//! active rules as msb does.

use crate::common;
use common::fake::{PROMPT, WIDGET, World};
use dine_proto::{AgentId, Request, Response, SandboxState};
use std::path::PathBuf;
use std::time::{Duration, Instant};

async fn up() -> (World, AgentId) {
    let w = World::start_with(Vec::new());
    w.add_credential();
    let id =
        w.d.new_agent(&[WIDGET, PROMPT, "--agent", "claude", "--cred", "anthropic"]);
    w.wait_running(&id).await;
    (w, id)
}

fn vm(w: &World, id: &AgentId) -> PathBuf {
    w.msb.join("vms").join(id.workspace.sandbox_name())
}

/// Gives the VM the rules dine made before placeholders could pass to any
/// host: saved, and the ones it runs with when `running`.
fn make_old(w: &World, id: &AgentId, running: bool) {
    let files: &[&str] = if running {
        &["saved", "active"]
    } else {
        &["saved"]
    };
    for f in files {
        let path = vm(w, id).join(f);
        let rules = std::fs::read_to_string(&path).unwrap();
        assert!(rules.contains("passthrough=*"), "{rules}");
        std::fs::write(&path, rules.replace(",passthrough=*", "")).unwrap();
    }
}

fn active_rules(w: &World, id: &AgentId) -> String {
    std::fs::read_to_string(vm(w, id).join("active")).unwrap()
}

async fn new_rules(w: &World, id: &AgentId) -> bool {
    w.d.agent(id).await.0.new_rules
}

/// The positions of the last modify that sets the new rules and the start
/// after it.
fn applied_then_started(w: &World, id: &AgentId) -> Option<(usize, usize)> {
    let events = w.events();
    let name = id.workspace.sandbox_name();
    let start = events.iter().rposition(|e| e == &format!("start {name}"))?;
    let modify = events[..start]
        .iter()
        .rposition(|e| e.starts_with(&format!("modify {name} ")) && e.contains("passthrough=*"))?;
    Some((modify, start))
}

/// Found running on old rules after dined restarts, with its agent idle:
/// left running, shown waiting, and given the new rules at its next start.
#[tokio::test]
async fn a_running_sandbox_with_old_rules_keeps_running_and_gets_them_at_its_next_start() {
    let (mut w, id) = up().await;
    make_old(&w, &id, true);
    let started = w.events().len();
    w.d.restart();
    w.wait_running(&id).await;
    let deadline = Instant::now() + Duration::from_secs(40);
    while !new_rules(&w, &id).await {
        assert!(Instant::now() < deadline, "never marked: {}", w.d.log());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // Idle the whole time, past many of the watchdog's rule checks.
    tokio::time::sleep(Duration::from_secs(4)).await;
    let (ws, _) = w.d.agent(&id).await;
    assert_eq!(ws.state, SandboxState::Running);
    assert!(ws.new_rules);
    let after = &w.events()[started..];
    assert!(
        !after.iter().any(|e| e.starts_with("start ")
            || e.starts_with("restore ")
            || e.starts_with("launch ")
            || (e.starts_with("modify ") && e.contains("--restart"))),
        "a running sandbox was restarted for its rules: {after:?}"
    );
    assert_eq!(w.launches().len(), 1, "{:?}", w.launches());
    assert!(!active_rules(&w, &id).contains("passthrough=*"));

    // Its next start, its owner's: booted with the new rules.
    for r in [
        Request::Stop {
            workspace: id.workspace.clone(),
        },
        Request::Start {
            workspace: id.workspace.clone(),
        },
    ] {
        let r = w.d.request(r).await;
        assert!(matches!(r, Response::Ok), "{r:?}");
    }
    w.wait_running(&id).await;
    let (modify, start) = applied_then_started(&w, &id).expect("new rules before the boot");
    assert!(modify >= started && start > modify, "{:?}", w.events());
    assert!(active_rules(&w, &id).contains("passthrough=*"));
    until_shown_current(&w, &id).await;
    let log = w.d.log();
    assert!(!log.contains("placeholder-test-value"), "{log}");
}

async fn until_shown_current(w: &World, id: &AgentId) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while new_rules(w, id).await {
        assert!(
            Instant::now() < deadline,
            "still shown waiting: {}",
            w.d.log()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn a_stopped_sandbox_with_old_rules_gets_the_new_ones_before_it_boots() {
    let (w, id) = up().await;
    let r =
        w.d.request(Request::Stop {
            workspace: id.workspace.clone(),
        })
        .await;
    assert!(matches!(r, Response::Ok), "{r:?}");
    make_old(&w, &id, false);
    let before = w.events().len();
    let r =
        w.d.request(Request::Start {
            workspace: id.workspace.clone(),
        })
        .await;
    assert!(matches!(r, Response::Ok), "{r:?}");
    w.wait_running(&id).await;
    let (modify, start) = applied_then_started(&w, &id).expect("new rules before the boot");
    assert!(modify >= before && start > modify, "{:?}", w.events());
    assert!(active_rules(&w, &id).contains("passthrough=*"));
}

#[tokio::test]
async fn a_sandbox_with_the_current_rules_is_not_restarted() {
    let (mut w, id) = up().await;
    let before = w.events().len();
    w.d.restart();
    w.wait_running(&id).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(!new_rules(&w, &id).await);
    let after = &w.events()[before..];
    assert!(
        !after
            .iter()
            .any(|e| e.starts_with("start ") || e.starts_with("modify ")),
        "{after:?}"
    );
}
