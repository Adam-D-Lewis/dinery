//! A deploy reaches running sandboxes on its own. dine-guest is copied into
//! a sandbox when it boots, so before, a new one (a fix in the session
//! server) reached a sandbox only when someone stopped and started it.
//! Now a dined that starts with a new dine-guest copies it into every
//! running sandbox and moves each agent's session onto it: an idle agent
//! at once, a working one once it is idle, each in its own conversation,
//! its status unchanged, nothing typed into it, no crash counted.

use crate::common;
use common::fake::{PROMPT, WIDGET, World};
use dine_proto::{AgentId, AgentStatus};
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
async fn a_new_dine_guest_reaches_running_sandboxes_and_their_idle_agents_on_their_own() {
    let guest = shipped();
    let mut w = World::start_with(vec![
        ("DINE_GUEST".into(), guest.display().to_string()),
        ("DINE_GUEST_ROLLOUT_MS".into(), "200".into()),
        ("DINE_SANDBOX_MEMORY".into(), "512M".into()),
        ("DINE_GUEST_QUIET_MS".into(), "0".into()),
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
    let before = (launches_of(&w, &idle).len(), launches_of(&w, &busy).len());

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
    // The fake sandbox writes the session's build and then logs its launch:
    // both, so the launches read below include this one.
    until(
        &w,
        "the idle agent's session on the new build",
        Duration::from_secs(30),
        || {
            std::fs::read_to_string(session(&w, &idle, ".guest")).is_ok_and(|g| g.trim() == new)
                && launches_of(&w, &idle).len() > before.0
        },
    )
    .await;
    let relaunched = launches_of(&w, &idle);
    assert_eq!(relaunched.len(), before.0 + 1, "{relaunched:?}");
    assert!(
        relaunched.last().unwrap().contains("--resume"),
        "not resumed in its conversation: {relaunched:?}"
    );
    let (_, a) = w.d.agent(&idle).await;
    assert_eq!(a.status, AgentStatus::Idle, "its status changed");
    assert_eq!(a.note, None);
    // The working agent is left alone while it works...
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(
        launches_of(&w, &busy).len(),
        before.1,
        "a working agent was cut off"
    );
    let old_session = std::fs::read_to_string(session(&w, &busy, ".guest")).unwrap();
    assert_eq!(old_session.trim(), old);
    // ...and moved once it is idle.
    std::fs::write(session(&w, &busy, ".status"), "idle").unwrap();
    until(
        &w,
        "the busy agent's session on the new build",
        Duration::from_secs(30),
        || std::fs::read_to_string(session(&w, &busy, ".guest")).is_ok_and(|g| g.trim() == new),
    )
    .await;
    let _ = std::fs::remove_file(&guest);
}

/// The case that cut off an AMI build: the agent's turn ended, but it left
/// a build running in the background. It is not idle: its session is not
/// moved while the build runs, nor while a terminal is attached to it, and
/// it is moved once both are over.
#[tokio::test]
async fn an_agent_with_background_work_or_an_attached_terminal_is_not_moved() {
    let guest = shipped();
    let mut w = World::start_with(vec![
        ("DINE_GUEST".into(), guest.display().to_string()),
        ("DINE_GUEST_ROLLOUT_MS".into(), "200".into()),
        ("DINE_SANDBOX_MEMORY".into(), "512M".into()),
        ("DINE_GUEST_QUIET_MS".into(), "0".into()),
    ]);
    w.add_credential();
    let id =
        w.d.new_agent(&[WIDGET, PROMPT, "--agent", "claude", "--cred", "anthropic"]);
    w.wait_running(&id).await;
    let busy = session(&w, &id, ".busy");
    std::fs::write(&busy, "4242 packer build ami.pkr.hcl\n").unwrap();
    let before = launches_of(&w, &id).len();
    std::fs::write(&guest, "#!/bin/sh\n# build 2\n").unwrap();
    let new = sha(&guest);
    w.d.crash_and_restart();
    until(
        &w,
        "the new dine-guest installed",
        Duration::from_secs(30),
        || installed(&w, &id) == new,
    )
    .await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(
        launches_of(&w, &id).len(),
        before,
        "moved while its build ran"
    );

    // The build ends; a terminal is attached: still not moved.
    let term = w.d.client().await.attach(&id, true, 80, 24).await.unwrap();
    std::fs::remove_file(&busy).unwrap();
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(
        launches_of(&w, &id).len(),
        before,
        "moved with a terminal attached"
    );

    drop(term);
    until(
        &w,
        "moved once nothing runs and no one is attached",
        Duration::from_secs(30),
        || {
            std::fs::read_to_string(session(&w, &id, ".guest")).is_ok_and(|g| g.trim() == new)
                && launches_of(&w, &id).len() > before
        },
    )
    .await;
    assert_eq!(launches_of(&w, &id).len(), before + 1);
    let _ = std::fs::remove_file(&guest);
}

/// While an idle agent's session is moved onto a new dine-guest, its
/// program starts again (showing idle, as it was). A message sent then is
/// typed in only once that program says what it does, never while it is
/// still starting and would lose it.
#[tokio::test]
async fn a_message_waits_while_its_agent_is_moved_onto_a_new_dine_guest() {
    let guest = shipped();
    let mut w = World::start_with(vec![
        ("DINE_GUEST".into(), guest.display().to_string()),
        ("DINE_GUEST_ROLLOUT_MS".into(), "200".into()),
        ("DINE_SANDBOX_MEMORY".into(), "512M".into()),
        ("DINE_GUEST_QUIET_MS".into(), "0".into()),
        ("DINE_MESSAGES_MS".into(), "100".into()),
    ]);
    w.add_credential();
    let id =
        w.d.new_agent(&[WIDGET, PROMPT, "--agent", "claude", "--cred", "anthropic"]);
    w.wait_running(&id).await;
    let before = launches_of(&w, &id).len();
    std::fs::write(w.guest(&id).join("launch-status"), "starting").unwrap();
    std::fs::write(&guest, "#!/bin/sh\n# build 2\n").unwrap();
    w.d.crash_and_restart();
    until(&w, "moved", Duration::from_secs(30), || {
        launches_of(&w, &id).len() > before
    })
    .await;
    let out = w.d.cli(&[
        "send",
        &id.to_string(),
        "rebase on main",
        "--now",
        "--no-wait",
    ]);
    assert!(out.status.success(), "{out:?}");
    let typed = || {
        String::from_utf8_lossy(&std::fs::read(session(&w, &id, ".typed")).unwrap_or_default())
            .into_owned()
    };
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(!typed().contains("rebase on main"), "typed while starting");
    std::fs::write(session(&w, &id, ".status"), "idle").unwrap();
    until(&w, "typed once it is up", Duration::from_secs(30), || {
        typed().contains("rebase on main")
    })
    .await;
    let _ = std::fs::remove_file(&guest);
}
