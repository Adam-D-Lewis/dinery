//! The chaos suite, CI half: faults injected into a real dined driving the
//! stand-in `msb` of `common::fake` (no KVM needed), each one followed by
//! checks of what a user must be able to count on (`common::chaos`): the
//! files and the conversation intact, agents running or resumed by
//! themselves, a status that tells the truth, no 403 from the secret rules.
//! Each is a failure seen in production, or the same fault at another
//! moment. `scripts/chaos/run.sh` runs these and prints the report;
//! `e2e_chaos.rs` is the half that needs real VMs.

use crate::common;
use common::chaos::{Invariant, Scenario};
use common::fake::{PACK, PROMPT, WIDGET, World};
use dine_proto::{AgentId, AgentStatus, PolicyChange, Request, Response, SandboxState};
use std::path::PathBuf;
use std::time::{Duration, Instant};

const WORK: &str = "half-done work, not committed\n";
const TURN: &str = "{\"role\":\"user\",\"content\":\"fix the flaky test\"}\n";

/// A running sandbox with uncommitted work in its project and a
/// conversation in its harness's session files.
async fn up(env: Vec<(String, String)>) -> (World, AgentId) {
    let mut env = env;
    env.push(("DINE_RECOVERY_BACKOFF_MS".into(), "50".into()));
    let w = World::start_with(env);
    w.add_credential();
    let id =
        w.d.new_agent(&[WIDGET, PROMPT, "--agent", "claude", "--cred", "anthropic"]);
    w.wait_running(&id).await;
    seed(&w, &id);
    (w, id)
}

fn seed(w: &World, id: &AgentId) {
    std::fs::write(project(w, id).join("work.txt"), WORK).unwrap();
    std::fs::create_dir_all(conversation(w, id).parent().unwrap()).unwrap();
    std::fs::write(conversation(w, id), TURN).unwrap();
}

fn project(w: &World, id: &AgentId) -> PathBuf {
    w.guest(id).join("workspace/widget")
}

fn conversation(w: &World, id: &AgentId) -> PathBuf {
    w.guest(id)
        .join("home/dine/.claude/projects/-workspace-widget/s.jsonl")
}

fn session(w: &World, id: &AgentId, ext: &str) -> PathBuf {
    w.guest(id).join(format!("run/sessions/{id}{ext}"))
}

fn vm(w: &World, id: &AgentId) -> PathBuf {
    w.msb.join("vms").join(id.workspace.sandbox_name())
}

fn typed(w: &World, id: &AgentId) -> String {
    String::from_utf8_lossy(&std::fs::read(session(w, id, ".typed")).unwrap_or_default())
        .into_owned()
}

/// Sets what the agent's session reports (working, idle or needs_input)
/// and waits until dined sees it.
async fn set_status(w: &World, id: &AgentId, s: &str) {
    std::fs::write(session(w, id, ".status"), s).unwrap();
    let want = match s {
        "working" => AgentStatus::Working,
        "needs_input" => AgentStatus::NeedsInput,
        _ => AgentStatus::Idle,
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    while w.d.agent(id).await.1.status != want {
        assert!(Instant::now() < deadline, "never {s}: {}", w.d.log());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn until(what: &str, w: &World, mut ok: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(40);
    while !ok() {
        assert!(
            Instant::now() < deadline,
            "{what}: {:?}\n{}",
            w.events(),
            w.d.log()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// msb shows the VM crashed (the host's OOM killer ended it): its
/// sessions are gone with it.
fn crash_vm(w: &World, id: &AgentId) {
    std::fs::write(vm(w, id).join("status"), "crashed").unwrap();
    for e in std::fs::read_dir(vm(w, id).join("fs/run/sessions"))
        .unwrap()
        .flatten()
    {
        let _ = std::fs::remove_file(e.path());
    }
}

/// kill -9 of dined once held `step` is under way, then dined again. The
/// step sees dined gone and ends unfinished before it is released.
async fn crash_during_held(w: &mut World, step: &str) {
    w.wait_held(step);
    w.d.crash();
    tokio::time::sleep(Duration::from_millis(500)).await;
    w.release(step);
    w.d.come_back();
}

// The invariants, as seen from the host's side of the stand-in VM.

fn files_intact(sc: &mut Scenario, w: &World, id: &AgentId) {
    sc.checking(Invariant::FilesIntact);
    assert_eq!(
        std::fs::read_to_string(project(w, id).join("work.txt"))
            .ok()
            .as_deref(),
        Some(WORK),
        "the files are lost: {:?}",
        w.events()
    );
    assert!(w.cloned(id, "widget"), "the project is gone");
}

fn conversation_intact(sc: &mut Scenario, w: &World, id: &AgentId) {
    sc.checking(Invariant::ConversationIntact);
    assert_eq!(
        std::fs::read_to_string(conversation(w, id)).ok().as_deref(),
        Some(TURN),
        "the conversation is lost"
    );
}

/// Never started again, never told anything: it went on undisturbed.
fn kept_running(sc: &mut Scenario, w: &World, id: &AgentId, launches: usize) {
    sc.checking(Invariant::KeepsRunning);
    assert_eq!(
        w.launches().len(),
        launches,
        "started again: {:?}",
        w.events()
    );
    assert!(session(w, id, "").exists(), "its session is gone");
    assert!(
        !typed(w, id).contains("Continue where you left off"),
        "interrupted: {}",
        typed(w, id)
    );
}

/// Started again on its own conversation (the `launches`th launch), and
/// shown cut short for its owner to ask it to carry on.
async fn resumed(sc: &mut Scenario, w: &World, id: &AgentId, launches: usize) {
    sc.checking(Invariant::Resumes);
    until("not started again", w, || w.launches().len() >= launches).await;
    let l = w.launches();
    assert_eq!(l.len(), launches, "started more than once: {l:?}");
    assert!(
        l[launches - 1].contains("--resume"),
        "not on its own conversation: {l:?}"
    );
    // Shown cut short for its owner to ask it to carry on; nothing typed.
    let deadline = Instant::now() + Duration::from_secs(30);
    while w.d.agent(id).await.1.cut_short.is_none() {
        assert!(
            Instant::now() < deadline,
            "never shown cut short\n{}",
            w.d.log()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(
        common::keystrokes(&typed(w, id)),
        "",
        "dine typed into the agent on its own"
    );
}

/// The sandbox runs and dined says so, with no failure message, and the
/// agent's status is what its session reports, within a few seconds.
async fn status_truthful(sc: &mut Scenario, w: &World, id: &AgentId) {
    sc.checking(Invariant::StatusTruthful);
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let (ws, a) = w.d.agent(id).await;
        let vm_up =
            std::fs::read_to_string(vm(w, id).join("status")).is_ok_and(|s| s.trim() == "running");
        let want = match std::fs::read_to_string(session(w, id, ".status")).as_deref() {
            Ok("working") => AgentStatus::Working,
            Ok("needs_input") => AgentStatus::NeedsInput,
            _ => AgentStatus::Idle,
        };
        if ws.state == SandboxState::Running && vm_up && a.status == want && a.note.is_none() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "dined says {:?} ({:?}), agent {:?} (note {:?}); the VM is {}, the agent {want:?}\n{}",
            ws.state,
            ws.detail,
            a.status,
            a.note,
            if vm_up { "running" } else { "down" },
            w.d.log()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Every secret the VM runs with lets its placeholder through to any
/// host, and each credential granted is there.
fn no_403(sc: &mut Scenario, w: &World, id: &AgentId, granted: bool) {
    sc.checking(Invariant::No403);
    let active = std::fs::read_to_string(vm(w, id).join("active")).unwrap_or_default();
    let secrets: Vec<&str> = active.lines().filter(|l| l.starts_with("S\t")).collect();
    for s in &secrets {
        assert!(s.contains("passthrough=*"), "refuses its placeholder: {s}");
    }
    assert_eq!(
        !secrets.is_empty(),
        granted,
        "the VM runs with the wrong secrets: {active}"
    );
    assert_eq!(
        active.contains("ANTHROPIC_API_KEY"),
        granted,
        "the VM runs with the wrong variables: {active}"
    );
}

/// All of them, for an agent that went on undisturbed.
async fn undisturbed(sc: &mut Scenario, w: &World, id: &AgentId, launches: usize) {
    files_intact(sc, w, id);
    conversation_intact(sc, w, id);
    kept_running(sc, w, id, launches);
    status_truthful(sc, w, id).await;
    no_403(sc, w, id, true);
    assert_secrets_never_logged(w);
}

/// All of them, for an agent the fault stopped.
async fn came_back(sc: &mut Scenario, w: &World, id: &AgentId, launches: usize) {
    resumed(sc, w, id, launches).await;
    files_intact(sc, w, id);
    conversation_intact(sc, w, id);
    status_truthful(sc, w, id).await;
    no_403(sc, w, id, true);
    assert_secrets_never_logged(w);
}

fn assert_secrets_never_logged(w: &World) {
    assert!(
        !w.d.log().contains("placeholder-test-value"),
        "a credential's value is in dined's log"
    );
}

#[tokio::test]
async fn dined_killed_again_and_again_mid_turn() {
    let mut sc = Scenario::new(
        "dined killed again and again mid-turn",
        "kill -9 of dined five times while the agent works (an OOM kill or crash loop of dined)",
    );
    let (mut w, id) = up(Vec::new()).await;
    set_status(&w, &id, "working").await;
    for _ in 0..5 {
        w.d.crash_and_restart();
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    undisturbed(&mut sc, &w, &id, 1).await;
}

#[tokio::test]
async fn dined_deployed_mid_turn() {
    let mut sc = Scenario::new(
        "dined deployed mid-turn",
        "SIGTERM and restart of dined (a deploy) three times while the agent works",
    );
    let (mut w, id) = up(Vec::new()).await;
    set_status(&w, &id, "working").await;
    for _ in 0..3 {
        w.d.restart();
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    undisturbed(&mut sc, &w, &id, 1).await;
}

/// kill -9 of dined at `step` of a creation; the next dined finishes it.
async fn killed_during_creation(sc: &mut Scenario, step: &str) {
    let mut w = World::start();
    w.add_credential();
    let id = w.new_held_at(step);
    crash_during_held(&mut w, step).await;
    sc.checking(Invariant::StatusTruthful);
    w.assert_up(&id).await;
    assert!(w.cloned(&id, "widget") && w.cloned(&id, "widget-pack"));
    seed(&w, &id);
    undisturbed(sc, &w, &id, 1).await;
}

#[tokio::test]
async fn dined_killed_while_cloning_a_new_sandbox() {
    let mut sc = Scenario::new(
        "dined killed while cloning a new sandbox",
        "kill -9 of dined during a new sandbox's git clone",
    );
    killed_during_creation(&mut sc, "clone").await;
}

#[tokio::test]
async fn dined_killed_while_giving_a_new_sandbox_its_secrets() {
    let mut sc = Scenario::new(
        "dined killed while giving a new sandbox its secrets",
        "kill -9 of dined during a new sandbox's msb modify (secrets and restart)",
    );
    killed_during_creation(&mut sc, "modify").await;
}

#[tokio::test]
async fn the_harness_is_oom_killed_while_dined_is_down() {
    let mut sc = Scenario::new(
        "harness OOM-killed while dined is down",
        "dined killed, then the agent's harness exits 137 before dined is back",
    );
    let (mut w, id) = up(Vec::new()).await;
    set_status(&w, &id, "working").await;
    w.d.crash();
    std::fs::write(session(&w, &id, ".exit"), "137").unwrap();
    w.d.come_back();
    until("the dead session never ended", &w, || {
        w.events().iter().any(|e| e == &format!("end {id}"))
    })
    .await;
    // The resumed harness waits for input; the turn it was told to finish
    // makes it work.
    came_back(&mut sc, &w, &id, 2).await;
}

#[tokio::test]
async fn the_sandbox_runs_out_of_memory_while_dined_is_down() {
    let mut sc = Scenario::new(
        "sandbox out of memory while dined is down",
        "dined killed, then the VM is OOM-killed (msb shows it crashed) before dined is back",
    );
    let (mut w, id) = up(Vec::new()).await;
    set_status(&w, &id, "working").await;
    w.d.crash();
    crash_vm(&w, &id);
    w.d.come_back();
    came_back(&mut sc, &w, &id, 2).await;
}

#[tokio::test]
async fn dined_killed_while_it_brings_a_crashed_sandbox_back() {
    let mut sc = Scenario::new(
        "dined killed while it brings a crashed sandbox back",
        "the VM crashes, and dined is killed during the msb start that brings it back",
    );
    let (mut w, id) = up(Vec::new()).await;
    set_status(&w, &id, "working").await;
    w.hold("start");
    crash_vm(&w, &id);
    crash_during_held(&mut w, "start").await;
    came_back(&mut sc, &w, &id, 2).await;
}

#[tokio::test]
async fn a_stopped_sandbox_starts_after_dined_restarts() {
    let mut sc = Scenario::new(
        "a stopped sandbox starts after dined restarts",
        "stop, kill -9 of dined, start; then a start that fails printing nothing",
    );
    let (mut w, id) = up(Vec::new()).await;
    w.d.cli(&["stop", &id.workspace.to_string()]);
    w.d.crash_and_restart();
    w.d.cli(&["start", &id.workspace.to_string()]);
    came_back_idle(&mut sc, &w, &id, 2).await;

    // A start that fails says how, never nothing.
    w.d.cli(&["stop", &id.workspace.to_string()]);
    std::fs::write(w.msb.join("fail-start"), "").unwrap();
    let r =
        w.d.request(Request::Start {
            workspace: id.workspace.clone(),
        })
        .await;
    assert!(matches!(r, Response::Ok), "{r:?}");
    sc.checking(Invariant::StatusTruthful);
    let deadline = Instant::now() + Duration::from_secs(20);
    let detail = loop {
        let (ws, _) = w.d.agent(&id).await;
        if ws.state == SandboxState::Failed {
            break ws.detail.unwrap_or_default();
        }
        assert!(Instant::now() < deadline, "{ws:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert!(
        detail.contains("exit status 1") && detail.len() > "msb start failed:".len() + 5,
        "a failure that says nothing: {detail:?}"
    );
    std::fs::remove_file(w.msb.join("fail-start")).unwrap();
    let r =
        w.d.request(Request::Recover {
            workspace: id.workspace.clone(),
        })
        .await;
    assert!(matches!(r, Response::Ok), "{r:?}");
    w.wait_running(&id).await;
    files_intact(&mut sc, &w, &id);
    conversation_intact(&mut sc, &w, &id);
}

/// `Recover` answers OK once the sandbox is starting, never while dined
/// still shows it failed: a stop of the failed sandbox holds it, so the
/// recover waits for that stop to end.
#[tokio::test]
async fn a_recover_answers_once_the_sandbox_is_starting() {
    let (w, id) = up(Vec::new()).await;
    let workspace = id.workspace.clone();
    w.d.cli(&["stop", &workspace.to_string()]);
    std::fs::write(w.msb.join("fail-start"), "").unwrap();
    let r =
        w.d.request(Request::Start {
            workspace: workspace.clone(),
        })
        .await;
    assert!(matches!(r, Response::Ok), "{r:?}");
    let deadline = Instant::now() + Duration::from_secs(20);
    while w.d.agent(&id).await.0.state != SandboxState::Failed {
        assert!(Instant::now() < deadline, "never failed\n{}", w.d.log());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    std::fs::remove_file(w.msb.join("fail-start")).unwrap();
    w.hold("stop");
    let stop = w.d.request(Request::Stop {
        workspace: workspace.clone(),
    });
    tokio::pin!(stop);
    tokio::select! {
        r = &mut stop => panic!("the stop ended while held: {r:?}"),
        _ = async {
            while !w.msb.join("stop-started").exists() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        } => {}
    }
    let recover = w.d.request(Request::Recover {
        workspace: workspace.clone(),
    });
    tokio::pin!(recover);
    // The stop is let go after a while, whether or not the recover answered.
    let r = tokio::select! {
        r = &mut recover => r,
        _ = tokio::time::sleep(Duration::from_secs(2)) => {
            w.release("stop");
            recover.await
        }
    };
    assert!(matches!(r, Response::Ok), "{r:?}");
    let (ws, _) = w.d.agent(&id).await;
    assert!(
        matches!(ws.state, SandboxState::Restarting | SandboxState::Running),
        "recovered, yet {:?} ({:?})",
        ws.state,
        ws.detail
    );
    w.release("stop");
    assert!(matches!(stop.await, Response::Ok));
    w.wait_running(&id).await;
}

/// Started again on its conversation after a stop: an idle agent is not
/// told to continue, since it was not cut off mid-turn.
async fn came_back_idle(sc: &mut Scenario, w: &World, id: &AgentId, launches: usize) {
    sc.checking(Invariant::Resumes);
    until("not started again", w, || w.launches().len() >= launches).await;
    let l = w.launches();
    assert_eq!(l.len(), launches, "{l:?}");
    assert!(l[launches - 1].contains("--resume"), "{l:?}");
    files_intact(sc, w, id);
    conversation_intact(sc, w, id);
    status_truthful(sc, w, id).await;
    no_403(sc, w, id, true);
}

#[tokio::test]
async fn secret_rules_rotate_while_dined_is_down() {
    let mut sc = Scenario::new(
        "secret rules rotate while dined is down",
        "the VM runs with old rules that refuse placeholders (403) and its agent waits for input; dined restarts, later its owner stops and starts it",
    );
    let (mut w, id) = up(Vec::new()).await;
    set_status(&w, &id, "needs_input").await;
    let launches = w.launches().len();
    w.d.crash();
    for f in ["saved", "active"] {
        let p = vm(&w, &id).join(f);
        let rules = std::fs::read_to_string(&p).unwrap();
        std::fs::write(&p, rules.replace(",passthrough=*", "")).unwrap();
    }
    w.d.come_back();
    // A restart of dined never restarts the sandbox: the new rules wait.
    let deadline = Instant::now() + Duration::from_secs(20);
    while !w.d.agent(&id).await.0.new_rules {
        assert!(
            Instant::now() < deadline,
            "never shown waiting: {}",
            w.d.log()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    kept_running(&mut sc, &w, &id, launches);
    files_intact(&mut sc, &w, &id);
    conversation_intact(&mut sc, &w, &id);
    status_truthful(&mut sc, &w, &id).await;
    // Its next start, its owner's, takes them.
    w.stop_and_start(&id).await;
    no_403(&mut sc, &w, &id, true);
    sc.checking(Invariant::StatusTruthful);
    let deadline = Instant::now() + Duration::from_secs(20);
    while w.d.agent(&id).await.0.new_rules {
        assert!(Instant::now() < deadline, "still says new rules wait");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_secrets_never_logged(&w);
}

async fn update_policy(w: &World, id: &AgentId, change: PolicyChange) {
    let r =
        w.d.request(Request::UpdatePolicy {
            workspace: id.workspace.clone(),
            change,
        })
        .await;
    assert!(matches!(r, Response::Ok), "{r:?}");
}

#[tokio::test]
async fn a_credential_revoked_and_granted_again_across_a_dined_crash() {
    let mut sc = Scenario::new(
        "credential revoked, dined killed mid-apply, granted again",
        "revoke a running sandbox's credential, kill -9 of dined while the VM is being stopped to apply it, then grant it again",
    );
    let (mut w, id) = up(Vec::new()).await;
    set_status(&w, &id, "idle").await;
    w.hold("stop");
    update_policy(
        &w,
        &id,
        PolicyChange::Revoke {
            credential: "anthropic".into(),
        },
    )
    .await;
    crash_during_held(&mut w, "stop").await;
    sc.checking(Invariant::No403);
    // The revoked credential must be gone from the VM, not only from the record.
    until("the revoked credential is still in the VM", &w, || {
        let active = std::fs::read_to_string(vm(&w, &id).join("active")).unwrap_or_default();
        !active.contains("ANTHROPIC_API_KEY")
    })
    .await;
    w.wait_running(&id).await;
    no_403(&mut sc, &w, &id, false);
    files_intact(&mut sc, &w, &id);
    conversation_intact(&mut sc, &w, &id);
    status_truthful(&mut sc, &w, &id).await;

    let launches = w.launches().len();
    update_policy(
        &w,
        &id,
        PolicyChange::Grant {
            credential: "anthropic".into(),
        },
    )
    .await;
    until("the granted credential never reached the VM", &w, || {
        std::fs::read_to_string(vm(&w, &id).join("active"))
            .unwrap_or_default()
            .contains("ANTHROPIC_API_KEY")
    })
    .await;
    until("the agent did not come back", &w, || {
        w.launches().len() > launches
    })
    .await;
    files_intact(&mut sc, &w, &id);
    conversation_intact(&mut sc, &w, &id);
    status_truthful(&mut sc, &w, &id).await;
    no_403(&mut sc, &w, &id, true);
    assert_secrets_never_logged(&w);
}

#[tokio::test]
async fn the_host_disk_fills_up_under_a_working_agent() {
    let mut sc = Scenario::new(
        "the host's disk fills up",
        "dined's checkpoint store and workspace records cannot be written while an agent ends a turn",
    );
    if rustix::process::geteuid().is_root() {
        sc.skip("runs as root, which writes to read-only directories");
        return;
    }
    let (mut w, id) = up(Vec::new()).await;
    let data = w.d.home.join("data");
    let store = data.join("checkpoints");
    std::fs::create_dir_all(&store).unwrap();
    let read_only = |p: &std::path::Path, ro: bool| {
        use std::os::unix::fs::PermissionsExt;
        let mode = if ro { 0o555 } else { 0o755 };
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    set_status(&w, &id, "working").await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    read_only(&store, true);
    read_only(&data.join("workspaces"), true);
    // A turn ends: dine tries to save the work and its new status.
    set_status(&w, &id, "idle").await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    sc.checking(Invariant::KeepsRunning);
    assert!(
        w.d.client().await.request(&Request::List).await.is_ok(),
        "dined stopped answering: {}",
        w.d.log()
    );
    undisturbed(&mut sc, &w, &id, 1).await;

    // Room again: the next turn's checkpoint is copied out, and a restart
    // of dined finds the sandbox as it is.
    read_only(&store, false);
    read_only(&data.join("workspaces"), false);
    set_status(&w, &id, "working").await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    set_status(&w, &id, "idle").await;
    let copy = store.join(id.workspace.to_string()).join("widget.git");
    sc.checking(Invariant::FilesIntact);
    until("no checkpoint after the disk had room again", &w, || {
        copy.exists()
    })
    .await;
    w.d.crash_and_restart();
    tokio::time::sleep(Duration::from_secs(2)).await;
    undisturbed(&mut sc, &w, &id, 1).await;
}

#[tokio::test]
async fn many_agents_at_once_near_the_memory_cap() {
    let mut sc = Scenario::new(
        "many agents at once near the memory cap",
        "eight sandboxes asked for at once on a host that can back three, then kill -9 of dined",
    );
    // Room for exactly three sandboxes of 512 MiB (each holds 1 GiB with
    // the VM's own), whatever this host's memory.
    let cap = dine::resize::machine(&std::env::temp_dir()).memory_mib;
    let fits = 3;
    let cost = dine::admission::Budget::cost(512);
    let reserve = cap.saturating_sub(fits * cost + cost / 2);
    if reserve == 0 {
        sc.skip(format!("this host has only {cap} MiB"));
        return;
    }
    let mut w = World::start_with(vec![
        ("DINE_SANDBOX_MEMORY".into(), "512M".into()),
        ("DINE_MEMORY_RESERVE".into(), format!("{reserve}M")),
    ]);
    w.add_credential();
    let home = w.d.home.clone();
    let asks: Vec<_> = (0..8)
        .map(|_| {
            let home = home.clone();
            std::thread::spawn(move || {
                std::process::Command::new(common::BIN)
                    .args(["new", WIDGET, PACK, PROMPT, "--agent", "claude"])
                    .args(["--cred", "anthropic", "--no-attach"])
                    .env("DINE_HOME", &home)
                    .stdin(std::process::Stdio::null())
                    .output()
                    .unwrap()
            })
        })
        .collect();
    let outs: Vec<_> = asks.into_iter().map(|t| t.join().unwrap()).collect();
    let started = outs.iter().filter(|o| o.status.success()).count();
    sc.checking(Invariant::StatusTruthful);
    for o in outs.iter().filter(|o| !o.status.success()) {
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(
            err.contains("cannot back"),
            "refused without saying why: {err}"
        );
    }
    assert_eq!(started, fits as usize, "{outs:?}\n{}", w.d.log());
    let ids: Vec<AgentId> = outs
        .iter()
        .filter(|o| o.status.success())
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .last()
                .unwrap()
                .trim()
                .parse()
                .unwrap()
        })
        .collect();
    for id in &ids {
        w.wait_running(id).await;
        seed(&w, id);
        set_status(&w, id, "working").await;
    }
    // Nothing refused is left behind as a sandbox.
    assert_eq!(w.d.workspaces().await.len(), fits as usize);
    w.d.crash_and_restart();
    tokio::time::sleep(Duration::from_secs(2)).await;
    for id in &ids {
        files_intact(&mut sc, &w, id);
        conversation_intact(&mut sc, &w, id);
        sc.checking(Invariant::KeepsRunning);
        assert!(session(&w, id, "").exists());
        status_truthful(&mut sc, &w, id).await;
        no_403(&mut sc, &w, id, true);
    }
    sc.checking(Invariant::KeepsRunning);
    assert_eq!(w.launches().len(), fits as usize, "{:?}", w.events());
}

#[tokio::test]
async fn dined_killed_by_its_own_oom_while_agents_work() {
    let mut sc = Scenario::new(
        "dined OOM-killed",
        "SIGKILL of dined as the OOM killer sends it, with no restart for a while, then systemd starts it",
    );
    let (mut w, id) = up(Vec::new()).await;
    set_status(&w, &id, "working").await;
    w.d.crash();
    // Down for a while: the agent goes on and ends its turn alone.
    tokio::time::sleep(Duration::from_secs(2)).await;
    std::fs::write(session(&w, &id, ".status"), "idle").unwrap();
    w.d.come_back();
    tokio::time::sleep(Duration::from_secs(2)).await;
    undisturbed(&mut sc, &w, &id, 1).await;
}

#[tokio::test]
async fn a_network_rule_changed_across_a_dined_crash() {
    let mut sc = Scenario::new(
        "network rule changed, dined killed mid-apply",
        "block a host for a running sandbox, kill -9 of dined while the VM is being stopped to apply it",
    );
    let (mut w, id) = up(Vec::new()).await;
    set_status(&w, &id, "idle").await;
    let log = w.msb.join("calls");
    let calls = || std::fs::read_to_string(&log).unwrap_or_default();
    let before = calls().lines().count();
    w.hold("stop");
    update_policy(
        &w,
        &id,
        PolicyChange::NetDeny {
            host: "blocked.example.org".into(),
        },
    )
    .await;
    crash_during_held(&mut w, "stop").await;
    // What the record says is what the VM runs with: the block is applied.
    sc.checking(Invariant::StatusTruthful);
    until("the VM never got the new network rule", &w, || {
        calls()
            .lines()
            .skip(before)
            .any(|l| l.starts_with("restore ") && l.contains("blocked.example.org"))
    })
    .await;
    w.wait_running(&id).await;
    files_intact(&mut sc, &w, &id);
    conversation_intact(&mut sc, &w, &id);
    status_truthful(&mut sc, &w, &id).await;
    no_403(&mut sc, &w, &id, true);
}

/// What dined shows is already saved, so a client never learns of a change
/// that a dined killed a moment later forgets. The test holds a save of
/// the sandbox's file mid-write (the temporary file `fsutil::write_private`
/// writes is made a pipe whose buffer is full) and asks dined meanwhile.
/// Before, a change was shown first and written after: a sandbox shown
/// paused for memory came back running after dined was killed in between.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn dined_shows_a_change_only_once_it_is_saved() {
    let (mut w, id) = up(Vec::new()).await;
    let ws = id.workspace.clone();
    let tmp = w.d.home.join(format!("data/workspaces/.{ws}.json.tmp"));
    let held = full_pipe(&tmp);
    let stop = w.d.request(Request::Stop {
        workspace: ws.clone(),
    });
    let saving = async {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !opened_by(w.d.pid(), &tmp) {
            assert!(Instant::now() < deadline, "never saved\n{}", w.d.log());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::select! {
        r = stop => panic!("stopped with its save held: {r:?}"),
        () = saving => {}
    }
    let shown = w.d.agent(&id).await.0.state;
    let saved: serde_json::Value = serde_json::from_slice(
        &std::fs::read(w.d.home.join(format!("data/workspaces/{ws}.json"))).unwrap(),
    )
    .unwrap();
    assert_eq!(
        serde_json::to_value(shown).unwrap(),
        saved["state"],
        "shown before it was saved"
    );
    w.d.crash_and_restart_after(|_| std::fs::remove_file(&tmp).unwrap());
    drop(held);
    w.wait_running(&id).await;
}

/// A pipe at `path` that nobody reads, its buffer full: a write to it
/// waits for as long as the returned end stays open.
#[cfg(target_os = "linux")]
fn full_pipe(path: &std::path::Path) -> std::fs::File {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    // Made once no save is under way: one in flight holds that path until
    // it renames it into place, a moment later. Before, the test failed if
    // a save happened to be under way ("mkfifo: File exists").
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match rustix::fs::mknodat(
            rustix::fs::CWD,
            path,
            rustix::fs::FileType::Fifo,
            rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
            0,
        ) {
            Ok(()) => break,
            Err(rustix::io::Errno::EXIST) => {
                assert!(Instant::now() < deadline, "a save never ended");
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(e) => panic!("{e}"),
        }
    }
    // Read and write: opening it waits for no other end.
    let mut f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .unwrap();
    loop {
        match f.write(&[0]) {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return f,
            Err(e) => panic!("{e}"),
        }
    }
}

/// Whether process `pid` has `path` open.
#[cfg(target_os = "linux")]
fn opened_by(pid: u32, path: &std::path::Path) -> bool {
    std::fs::read_dir(format!("/proc/{pid}/fd"))
        .into_iter()
        .flatten()
        .flatten()
        .any(|fd| std::fs::read_link(fd.path()).is_ok_and(|p| p == path))
}

/// A command dined was starting in a sandbox when it died never boots
/// that sandbox's VM once it went down: msb boots a stopped VM to run a
/// command in it, and dined's children outlive it (its unit has
/// `KillMode=process`). The stand-in msb holds the commands before its
/// own look at the VM, even with dined gone; dined is killed, the VM goes
/// down, and they go on. Before, they booted it, outside its unit and
/// past admission, and the restarted dined took it for one that ran on.
#[tokio::test]
async fn a_command_started_as_dined_died_never_boots_the_vm_after_it_went_down() {
    let (mut w, id) = up(Vec::new()).await;
    let hold = w.msb.join("hold-exec");
    let held = w.msb.join("held-exec");
    std::fs::write(&hold, "").unwrap();
    until("no command held", &w, || {
        std::fs::read_dir(&held).is_ok_and(|mut d| d.next().is_some())
    })
    .await;
    let status = vm(&w, &id).join("status");
    w.d.crash_and_restart_after(|_| {
        std::fs::write(&status, "stopped").unwrap();
        std::fs::remove_file(&hold).unwrap();
        // Each command that was held has ended, one way or another.
        for f in std::fs::read_dir(&held).unwrap().flatten() {
            let pid = f.file_name().to_string_lossy().into_owned();
            let deadline = Instant::now() + Duration::from_secs(30);
            while std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| {
                s.rsplit(')')
                    .next()
                    .is_some_and(|r| !r.trim_start().starts_with('Z'))
            }) {
                assert!(Instant::now() < deadline, "command {pid} never ended");
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    });
    let boots: Vec<String> = w
        .events()
        .into_iter()
        .filter(|e| e.starts_with("exec-boot"))
        .collect();
    assert!(boots.is_empty(), "booted by a command: {boots:?}");
}
