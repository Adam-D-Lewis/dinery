//! A deploy reaches running sandboxes on its own. dine-guest is copied into
//! a sandbox when it boots, and a dined that starts with a new one copies
//! it into every running sandbox. No agent's program is ended or started
//! again for it: each session keeps its build until its program next
//! starts, and then runs the new one.

use crate::common;
use common::fake::{PROMPT, WIDGET, World};
use dine_proto::{AgentId, AgentStatus, Request, Response};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn sha(p: &Path) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(std::fs::read(p).unwrap())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A dine-guest of its own for dined to ship, so a test can upgrade it.
fn shipped() -> PathBuf {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let p = std::env::temp_dir().join(format!(
        "dine-guest-shipped-{}-{}",
        std::process::id(),
        N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::write(&p, "#!/bin/sh\n# build 1\n").unwrap();
    p
}

fn session(w: &World, id: &AgentId, ext: &str) -> PathBuf {
    w.guest(id).join(format!("run/sessions/{id}{ext}"))
}

fn installed(w: &World, id: &AgentId) -> String {
    sha(&w.guest(id).join("usr/local/bin/dine-guest"))
}

async fn until(w: &World, what: &str, within: Duration, ok: impl Fn() -> bool) {
    let deadline = Instant::now() + within;
    while !ok() {
        assert!(
            Instant::now() < deadline,
            "never {what}: {:?}\n{}",
            w.events(),
            w.d.log()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn launches_of(w: &World, id: &AgentId) -> Vec<String> {
    let want = format!("launch {id} ");
    w.launches()
        .into_iter()
        .filter(|l| l.starts_with(&want))
        .collect()
}

#[tokio::test]
async fn a_new_dine_guest_reaches_running_sandboxes_and_no_program_is_started_again() {
    let guest = shipped();
    let mut w = World::start_with(vec![
        ("DINE_GUEST".into(), guest.display().to_string()),
        ("DINE_GUEST_ROLLOUT_MS".into(), "200".into()),
        ("DINE_SANDBOX_MEMORY".into(), "512M".into()),
    ]);
    w.add_credential();
    let idle =
        w.d.new_agent(&[WIDGET, PROMPT, "--agent", "claude", "--cred", "anthropic"]);
    let busy =
        w.d.new_agent(&[WIDGET, PROMPT, "--agent", "claude", "--cred", "anthropic"]);
    w.wait_running(&idle).await;
    w.wait_running(&busy).await;
    let old = sha(&guest);
    assert_eq!(installed(&w, &idle), old);
    // `busy` is mid-turn when the upgrade lands.
    std::fs::write(session(&w, &busy, ".status"), "working").unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while w.d.agent(&busy).await.1.status != AgentStatus::Working {
        assert!(Instant::now() < deadline, "{:?}", w.d.agent(&busy).await);
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let before = (launches_of(&w, &idle), launches_of(&w, &busy));

    // The upgrade: dined restarts shipping another dine-guest.
    std::fs::write(&guest, "#!/bin/sh\n# build 2\n").unwrap();
    let new = sha(&guest);
    w.d.crash_and_restart();
    until(
        &w,
        "the new dine-guest installed",
        Duration::from_secs(30),
        || installed(&w, &idle) == new && installed(&w, &busy) == new,
    )
    .await;
    // Idle and working, through many rollout passes: no program is
    // started again, and each session keeps the build it started with.
    std::fs::write(session(&w, &busy, ".status"), "idle").unwrap();
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(
        (launches_of(&w, &idle), launches_of(&w, &busy)),
        before,
        "a program was started again for the new dine-guest"
    );
    for id in [&idle, &busy] {
        let kept = std::fs::read_to_string(session(&w, id, ".guest")).unwrap();
        assert_eq!(kept.trim(), old);
        let (_, a) = w.d.agent(id).await;
        assert_eq!(a.status, AgentStatus::Idle);
        assert_eq!(a.note, None);
    }

    // Its program's next start, its owner's, runs on the new build.
    for r in [
        Request::StopAgent {
            agent: idle.clone(),
        },
        Request::Start {
            workspace: idle.workspace.clone(),
        },
    ] {
        let r = w.d.request(r).await;
        assert!(matches!(r, Response::Ok), "{r:?}");
    }
    until(
        &w,
        "the restarted agent's session on the new build",
        Duration::from_secs(30),
        || std::fs::read_to_string(session(&w, &idle, ".guest")).is_ok_and(|g| g.trim() == new),
    )
    .await;
    let _ = std::fs::remove_file(&guest);
}
