//! No crash loses an agent's work: the harness killed mid-turn, the VM
//! killed or out of memory, dined killed, the disk lost. In each case the
//! files and the conversation survive and the agent carries on by itself.
//! Against the stand-in `msb` of `common::fake`, whose sessions can crash.

use crate::common;
use common::fake::{PROMPT, WIDGET, World};
use data_encoding::BASE64;
use dine_proto::{AgentId, AgentStatus, Request, Response, SandboxState};
use std::path::PathBuf;
use std::time::{Duration, Instant};

const WORK: &str = "half-done work, not committed\n";
const TURN: &str = "{\"role\":\"user\",\"content\":\"fix the flaky test\"}\n";

/// A running sandbox with uncommitted work in its project and a
/// conversation in the harness's session files.
async fn up() -> (World, AgentId) {
    up_with(Vec::new()).await
}

async fn up_with(env: Vec<(String, String)>) -> (World, AgentId) {
    let mut env = env;
    env.push(("DINE_RECOVERY_BACKOFF_MS".into(), "50".into()));
    let w = World::start_with(env);
    w.add_credential();
    let id =
        w.d.new_agent(&[WIDGET, PROMPT, "--agent", "claude", "--cred", "anthropic"]);
    w.wait_running(&id).await;
    std::fs::write(project(&w, &id).join("work.txt"), WORK).unwrap();
    std::fs::create_dir_all(conversation(&w, &id).parent().unwrap()).unwrap();
    std::fs::write(conversation(&w, &id), TURN).unwrap();
    (w, id)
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

/// The work and the conversation are as they were.
fn assert_intact(w: &World, id: &AgentId) {
    assert_eq!(
        std::fs::read_to_string(project(w, id).join("work.txt"))
            .ok()
            .as_deref(),
        Some(WORK),
        "the files are lost: {:?}",
        w.events()
    );
    assert_eq!(
        std::fs::read_to_string(conversation(w, id)).ok().as_deref(),
        Some(TURN),
        "the conversation is lost"
    );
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

async fn status(w: &World, id: &AgentId) -> AgentStatus {
    w.d.agent(id).await.1.status
}

/// The agent is mid-turn, as dined sees it.
async fn working(w: &World, id: &AgentId) {
    std::fs::write(session(w, id, ".status"), "working").unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while status(w, id).await != AgentStatus::Working {
        assert!(Instant::now() < deadline, "{}", w.d.log());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn typed(w: &World, id: &AgentId) -> String {
    String::from_utf8_lossy(&std::fs::read(session(w, id, ".typed")).unwrap_or_default())
        .into_owned()
}

/// The agent was started again on its session, and is shown cut short
/// with `what` happened, for its owner to ask it to continue: dine types
/// nothing into it on its own.
async fn assert_carried_on(w: &World, id: &AgentId, launches: usize, what: &str) {
    until("not started again", w, || w.launches().len() >= launches).await;
    let l = w.launches();
    assert_eq!(l.len(), launches, "{l:?}");
    assert!(
        l[launches - 1].contains("--resume"),
        "not on its session: {l:?}"
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    let cut = loop {
        if let Some(c) = w.d.agent(id).await.1.cut_short {
            break c;
        }
        assert!(
            Instant::now() < deadline,
            "never shown cut short\n{}",
            w.d.log()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert!(cut.prompt.contains(what), "{cut:?}");
    assert!(
        cut.prompt.contains("Continue where you left off"),
        "{cut:?}"
    );
    assert_eq!(
        nothing_but_hellos(w, id),
        "",
        "dine typed into the agent on its own"
    );
    assert_intact(w, id);
}

/// What dine typed into the agent: nothing but viewers' hellos, or this.
fn nothing_but_hellos(w: &World, id: &AgentId) -> String {
    common::keystrokes(&typed(w, id))
}

#[tokio::test]
async fn a_harness_killed_mid_turn_is_started_again_and_continues() {
    let (w, id) = up().await;
    working(&w, &id).await;
    // kill -9 of the harness: its session reports exit code 137.
    std::fs::write(session(&w, &id, ".exit"), "137").unwrap();
    assert_carried_on(&w, &id, 2, "exited unexpectedly (exit code 137").await;
    assert!(w.events().iter().any(|e| e == &format!("end {id}")));
}

#[tokio::test]
async fn a_killed_vm_is_started_again_and_its_agent_continues() {
    vm_goes_down("stopped", "stopped unexpectedly").await;
}

/// msb shows a VM the host's OOM killer ended as crashed.
#[tokio::test]
async fn a_sandbox_out_of_memory_is_started_again_and_its_agent_continues() {
    vm_goes_down("crashed", "ran out of memory").await;
}

async fn vm_goes_down(how: &str, what: &str) {
    let (w, id) = up().await;
    working(&w, &id).await;
    let vm = w.guest(&id).parent().unwrap().to_path_buf();
    std::fs::write(vm.join("status"), how).unwrap();
    for e in std::fs::read_dir(vm.join("fs/run/sessions"))
        .unwrap()
        .flatten()
    {
        let _ = std::fs::remove_file(e.path());
    }
    assert_carried_on(&w, &id, 2, what).await;
    let start = format!("start {}", id.workspace.sandbox_name());
    assert!(w.events().contains(&start), "{:?}", w.events());
    assert_eq!(w.d.agent(&id).await.0.state, SandboxState::Running);
}

/// dined dies; the VM and the agent in it go on, untouched.
#[tokio::test]
async fn killing_dined_leaves_a_working_agent_alone() {
    let (mut w, id) = up().await;
    working(&w, &id).await;
    w.d.crash_and_restart();
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(w.launches().len(), 1, "started again: {:?}", w.events());
    assert!(!typed(&w, &id).contains("Continue where you left off"));
    assert_eq!(status(&w, &id).await, AgentStatus::Working);
    assert_intact(&w, &id);
}

/// A sandbox whose disk is gone is built again from its last checkpoint:
/// the uncommitted work and the conversation come back.
#[tokio::test]
async fn a_lost_disk_is_rebuilt_from_the_last_checkpoint() {
    let (w, id) = up().await;
    // A turn ends: dine saves the work.
    working(&w, &id).await;
    std::fs::remove_file(session(&w, &id, ".status")).unwrap();
    let store =
        w.d.home
            .join("data/checkpoints")
            .join(id.workspace.to_string());
    until("no checkpoint copied out", &w, || {
        store.join("widget.git").exists() && store.join("home.tar.gz").exists()
    })
    .await;
    working(&w, &id).await;
    std::fs::remove_dir_all(w.guest(&id).parent().unwrap()).unwrap();
    assert_carried_on(&w, &id, 2, "rebuilt it from its last checkpoint").await;
    let origin = std::process::Command::new("git")
        .arg("-C")
        .arg(project(&w, &id))
        .args(["remote", "get-url", "origin"])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&origin.stdout).trim(), WIDGET);
}

/// After a few crashes in a row dine stops and says why; `Recover` brings
/// the agent back.
#[tokio::test]
async fn an_agent_that_keeps_crashing_needs_you_until_recovered() {
    let (w, id) = up().await;
    for n in 2..=4 {
        std::fs::write(session(&w, &id, ".exit"), "1").unwrap();
        until("not restarted", &w, || w.launches().len() >= n).await;
    }
    std::fs::write(session(&w, &id, ".exit"), "1").unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    let note = loop {
        if let Some(n) = w.d.agent(&id).await.1.note {
            break n;
        }
        assert!(Instant::now() < deadline, "{:?}", w.events());
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert!(
        note.contains("crashed 3 times") && note.contains("Recover"),
        "{note}"
    );
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(w.launches().len(), 4, "restarted past the limit");

    let r =
        w.d.request(Request::Recover {
            workspace: id.workspace.clone(),
        })
        .await;
    assert!(matches!(r, Response::Ok), "{r:?}");
    until("not recovered", &w, || w.launches().len() == 5).await;
    assert_eq!(w.d.agent(&id).await.1.note, None);
    assert_intact(&w, &id);
}

/// A checkpoint can be put back, after the current files are saved too.
#[tokio::test]
async fn a_project_is_restored_from_a_checkpoint() {
    let (w, id) = up().await;
    let ws = id.workspace.clone();
    working(&w, &id).await;
    std::fs::remove_file(session(&w, &id, ".status")).unwrap();
    let list = || async {
        match w
            .d
            .request(Request::Checkpoints {
                workspace: ws.clone(),
            })
            .await
        {
            Response::Checkpoints { checkpoints } => checkpoints,
            other => panic!("{other:?}"),
        }
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    let first = loop {
        if let Some(c) = list().await.into_iter().next() {
            break c;
        }
        assert!(Instant::now() < deadline, "{}", w.d.log());
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(
        (first.project.as_str(), first.branch.as_deref()),
        ("widget", Some("main"))
    );
    std::fs::write(project(&w, &id).join("work.txt"), "wrecked\n").unwrap();
    let r =
        w.d.request(Request::RestoreCheckpoint {
            workspace: ws.clone(),
            project: "widget".into(),
            checkpoint: first.id.clone(),
        })
        .await;
    assert!(matches!(r, Response::Ok), "{r:?}");
    assert_eq!(
        std::fs::read_to_string(project(&w, &id).join("work.txt")).unwrap(),
        WORK
    );
    let after = list().await;
    assert!(
        after.len() >= 2 && after[0].at_ms > first.at_ms,
        "the wrecked state was saved first: {after:?}"
    );
}

/// A stopped sandbox's files can still be downloaded.
#[tokio::test]
async fn files_download_while_the_sandbox_is_down() {
    files_download_while_down(Vec::new()).await;
}

/// Also for a person whose git refuses a bare repository that no flag
/// names, which is what dined keeps its copies of the work in.
#[tokio::test]
async fn work_is_saved_where_git_refuses_unnamed_bare_repositories() {
    files_download_while_down(vec![
        ("GIT_CONFIG_COUNT".into(), "1".into()),
        ("GIT_CONFIG_KEY_0".into(), "safe.bareRepository".into()),
        ("GIT_CONFIG_VALUE_0".into(), "explicit".into()),
    ])
    .await;
}

async fn files_download_while_down(env: Vec<(String, String)>) {
    let (w, id) = up_with(env).await;
    working(&w, &id).await;
    std::fs::remove_file(session(&w, &id, ".status")).unwrap();
    let store =
        w.d.home
            .join("data/checkpoints")
            .join(id.workspace.to_string());
    until("no checkpoint", &w, || store.join("widget.git").exists()).await;
    w.d.cli(&["stop", &id.workspace.to_string()]);
    let mut bytes = Vec::new();
    loop {
        let r =
            w.d.request(Request::FilesArchive {
                workspace: id.workspace.clone(),
                offset: bytes.len() as u64,
            })
            .await;
        let Response::ProfileBlob { data, size } = r else {
            panic!("{r:?}")
        };
        bytes.extend(BASE64.decode(data.as_bytes()).unwrap());
        if bytes.len() as u64 >= size {
            break;
        }
    }
    let tar = w.msb.join("files.tar.gz");
    std::fs::write(&tar, &bytes).unwrap();
    let out = w.msb.join("files");
    std::fs::create_dir_all(&out).unwrap();
    let ok = std::process::Command::new("tar")
        .arg("-xzf")
        .arg(&tar)
        .arg("-C")
        .arg(&out)
        .status()
        .unwrap();
    assert!(ok.success());
    assert_eq!(
        std::fs::read_to_string(out.join("widget/work.txt")).unwrap(),
        WORK
    );
}

// The watchdog: agents never stall silently, and dine never shows a dead
// agent as working.

/// A sandbox whose watchdog looks every 150 ms and calls 1.5 s without
/// progress a stall.
async fn watched() -> (World, AgentId) {
    up_with(vec![
        ("DINE_WATCHDOG_MS".into(), "150".into()),
        ("DINE_STALL_MS".into(), "1500".into()),
    ])
    .await
}

/// Its harness's terminal session vanished (the server holding it was
/// killed, say by the OOM killer) without anyone reporting an exit: the
/// production failure where an agent showed working for hours.
#[tokio::test]
async fn an_agent_whose_session_vanishes_is_not_left_working_but_started_again() {
    let (w, id) = watched().await;
    working(&w, &id).await;
    std::fs::remove_file(session(&w, &id, "")).unwrap();
    assert_carried_on(&w, &id, 2, "ended without reporting an exit").await;
    let reap = w.events().iter().position(|e| e == &format!("reap {id}"));
    let relaunch = w.events().iter().rposition(|e| e.starts_with("launch "));
    assert!(
        reap < relaunch && reap.is_some(),
        "what it left running is ended first: {:?}",
        w.events()
    );
}

/// What Claude Code's terminal shows while its tool hangs: only its
/// spinner and timer would move.
const HUNG: &str = "⏺ Bash(sleep 600)\n  ⎿  Running…\n\n✻ Enchanting… (1h 19m · ↓ 100.4k tokens · esc to interrupt)\n> \n";

/// Working by its own account, but its screen and its tool show no
/// progress for the whole stall window: shown as stalled with why, and its
/// owner's bell rings. dine leaves it running and types nothing into it.
#[tokio::test]
async fn a_stalled_agent_shows_as_stalled_and_rings_the_bell_but_is_left_running() {
    let (w, id) = watched().await;
    working(&w, &id).await;
    std::fs::write(session(&w, &id, ".screen"), HUNG).unwrap();
    std::fs::write(
        session(&w, &id, ".busy"),
        "812 bash -c sleep 600\n813 sleep 600\n",
    )
    .unwrap();
    std::fs::write(session(&w, &id, ".cpu"), "5").unwrap();
    until_word(&w, &id, "stalled").await;
    let why = w.d.agent(&id).await.1.stalled_why.unwrap_or_default();
    assert!(
        why.starts_with("no progress for") && why.ends_with("tool `sleep 600` running"),
        "{why}"
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let items = match w.d.request(Request::Inbox).await {
            Response::Inbox { items } => items,
            other => panic!("{other:?}"),
        };
        if items.iter().any(|i| {
            i.notice.kind == dine_proto::notify::EventKind::NeedsInput
                && i.notice.text.starts_with("Stalled: no progress for")
                && i.notice.text.contains(&format!("dine interrupt {id}"))
        }) {
            break;
        }
        assert!(Instant::now() < deadline, "the bell never rang: {items:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_left_alone(&w, &id, AgentStatus::Working, "stalled").await;
    assert!(
        !typed(&w, &id).contains("\"interactive\":true"),
        "dine typed into it: {:?}",
        typed(&w, &id)
    );
    // Its turn ends (someone interrupted it): no longer stalled.
    std::fs::write(session(&w, &id, ".status"), "idle").unwrap();
    until_word(&w, &id, "idle").await;
    assert_eq!(w.d.agent(&id).await.1.stalled_since, None);
}

/// A stalled agent's owner reads why with `dine screen`, and interrupts it
/// with one request: Esc into its terminal, nothing else typed.
#[tokio::test]
async fn the_owner_reads_why_it_stalled_and_interrupts_it_with_esc() {
    let (w, id) = watched().await;
    working(&w, &id).await;
    std::fs::write(session(&w, &id, ".screen"), HUNG).unwrap();
    std::fs::write(session(&w, &id, ".busy"), "813 sleep 600\n").unwrap();
    std::fs::write(session(&w, &id, ".cpu"), "5").unwrap();
    until_word(&w, &id, "stalled").await;
    match w
        .d
        .request(Request::Screen {
            agent: id.clone(),
            lines: 5,
        })
        .await
    {
        Response::Screen {
            stalled: Some(why), ..
        } => {
            assert!(why.ends_with("tool `sleep 600` running"), "{why}")
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        w.d.request(Request::Interrupt { agent: id.clone() }).await,
        Response::Ok
    );
    until("Esc never reached its terminal", &w, || {
        let t = typed(&w, &id);
        t.contains("\"interactive\":true") && t.ends_with('\x1b')
    })
    .await;
    assert!(!typed(&w, &id).contains("\x1b[200~"), "a prompt was typed");
}

/// A message its owner sends with `now` reaches a stalled agent: being
/// stalled holds nothing back that its owner asked for.
#[tokio::test]
async fn a_message_sent_now_reaches_a_stalled_agent() {
    let (w, id) = watched().await;
    working(&w, &id).await;
    std::fs::write(session(&w, &id, ".screen"), HUNG).unwrap();
    std::fs::write(session(&w, &id, ".cpu"), "5").unwrap();
    until_word(&w, &id, "stalled").await;
    let r =
        w.d.request(Request::SendMessage {
            agent: id.clone(),
            text: "are you stuck?".into(),
            now: true,
        })
        .await;
    assert!(matches!(r, Response::MessageQueued { .. }), "{r:?}");
    until("the message was never typed", &w, || {
        typed(&w, &id).contains("are you stuck?")
    })
    .await;
}

/// Its screen does not change, but its tool uses the CPU (a long compile):
/// no stall.
#[tokio::test]
async fn a_quiet_agent_using_the_cpu_is_left_alone() {
    let (w, id) = watched().await;
    working(&w, &id).await;
    std::fs::write(session(&w, &id, ".screen"), HUNG).unwrap();
    for n in 0..30u64 {
        std::fs::write(session(&w, &id, ".cpu"), (n * 1000).to_string()).unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(w.launches().len(), 1, "{:?}", w.events());
    assert_eq!(w.d.agent(&id).await.1.stalled_since, None);
}

/// The kernel killed the harness for want of memory (exit 137): the agent
/// is told so, the page shows it, and under the machine's auto-grow
/// ceiling the sandbox gets more memory before the agent goes on.
#[tokio::test]
async fn an_agent_killed_for_memory_is_told_so_after_its_sandbox_grows() {
    let (w, id) = watched().await;
    // 1 GB to start, so growing to 1.5 GB fits any test machine and the VM's
    // boot maximum, and applies live.
    let resize = dine_proto::Resize {
        cpus: None,
        memory_mib: Some(1024),
        disk_mib: None,
    };
    let r =
        w.d.request(Request::Resize {
            workspace: id.workspace.clone(),
            resize,
        })
        .await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    let settings = dine_proto::MachineSettings {
        memory_grow_max_mib: Some(1536),
        ..Default::default()
    };
    let r = w.d.request(Request::MachineSettingsSet { settings }).await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    working(&w, &id).await;
    std::fs::write(w.guest(&id).join("oom-kills"), "512 100 node\n").unwrap();
    std::fs::write(session(&w, &id, ".exit"), "137").unwrap();
    assert_carried_on(
        &w,
        &id,
        2,
        "killed for running out of memory (exit code 137",
    )
    .await;
    let cut = w.d.agent(&id).await.1.cut_short.unwrap();
    assert!(cut.prompt.contains("from 1 GB to 1.5 GB"), "{cut:?}");
    let (ws, _) = w.d.agent(&id).await;
    let oom = ws.oom.expect("the page shows the kill");
    assert_eq!(
        (oom.process.as_str(), oom.grown_to_mib),
        ("node", Some(1536))
    );
    assert_eq!(ws.policy.memory_mib, 1536);
}

/// A command the agent ran was killed for memory while the agent itself
/// lives on: the sandbox's page shows the kill, and dine types nothing into
/// the working agent.
#[tokio::test]
async fn a_working_agent_is_not_typed_into_when_the_kernel_kills_its_command_for_memory() {
    let (w, id) = watched().await;
    working(&w, &id).await;
    std::fs::write(w.guest(&id).join("oom-kills"), "700 4242 rustc\n").unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while w.d.agent(&id).await.0.oom.is_none() {
        assert!(
            Instant::now() < deadline,
            "the kill never shown\n{}",
            w.d.log()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(
        nothing_but_hellos(&w, &id),
        "",
        "dine typed into the agent on its own"
    );
    assert_eq!(w.launches().len(), 1, "it was not restarted");
    assert_eq!(w.d.agent(&id).await.0.oom.unwrap().process, "rustc");
}

/// Past the restart limit the agent needs someone: its note says why, it
/// reads as needing you, and the owner's bell rings with the reason.
#[tokio::test]
async fn past_the_restart_limit_the_bell_says_why_it_needs_you() {
    let (w, id) = up().await;
    for n in 2..=4 {
        std::fs::write(session(&w, &id, ".exit"), "137").unwrap();
        until("not restarted", &w, || w.launches().len() >= n).await;
    }
    std::fs::write(session(&w, &id, ".exit"), "137").unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    let items = loop {
        let items = match w.d.request(Request::Inbox).await {
            Response::Inbox { items } => items,
            other => panic!("{other:?}"),
        };
        let needs: Vec<_> = items
            .into_iter()
            .filter(|i| i.notice.kind == dine_proto::notify::EventKind::NeedsInput)
            .collect();
        if !needs.is_empty() {
            break needs;
        }
        assert!(
            Instant::now() < deadline,
            "the bell never rang: {}",
            w.d.log()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let text = &items[0].notice.text;
    assert!(
        text.contains("exit code 137") && text.contains("Recover"),
        "{text}"
    );
    let note = w.d.agent(&id).await.1.note.unwrap();
    assert!(note.contains("exit code 137"), "{note}");
}

/// The app's terminal asks for a session that is gone: a clear error, not
/// an empty stream it would retry forever, and the full log is kept.
#[tokio::test]
async fn attaching_to_a_vanished_session_is_an_error_with_a_full_log() {
    let (w, id) = up().await;
    std::fs::remove_file(session(&w, &id, "")).unwrap();
    let err = w.d.client().await.attach(&id, true, 80, 24).await.err();
    let message = err.map(|e| e.to_string()).unwrap_or_default();
    assert!(message.contains("terminal session"), "{message:?}");
    let log = match w
        .d
        .request(Request::FailureLog {
            workspace: id.workspace.clone(),
        })
        .await
    {
        Response::FailureLog { log } => log,
        other => panic!("{other:?}"),
    };
    let log = log.expect("a full log");
    assert!(
        log.contains("dine-guest session attach") || log.contains("health"),
        "{log}"
    );
}

/// dined restarts (a deploy) under an agent whose session server is from an
/// older dine-guest, so the new health probe goes unanswered while the
/// program runs: the agent keeps its program and its status.
#[tokio::test]
async fn a_restart_leaves_an_agent_on_an_older_session_server_running() {
    let (mut w, id) = watched().await;
    working(&w, &id).await;
    std::fs::write(session(&w, &id, ".noprobe"), "").unwrap();
    w.d.crash_and_restart();
    // Many watchdog passes.
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(status(&w, &id).await, AgentStatus::Working, "{}", w.d.log());
    assert_eq!(w.launches().len(), 1, "started again: {:?}", w.events());
    assert!(
        !w.events()
            .iter()
            .any(|e| e == &format!("end {id}") || e == &format!("reap {id}")),
        "{:?}",
        w.events()
    );
    assert_eq!(w.d.agent(&id).await.1.note, None);
    // Its terminal attaches to the same program.
    std::fs::write(session(&w, &id, ".out"), "still the first claude\r\n").unwrap();
    w.d.attach(&id).await.until("still the first claude").await;
}

/// An agent an earlier dined wrongly saved as exited (code -1) and gave up
/// on while its program ran: the next start takes it back as it is, with
/// its real status, no note and the same program.
#[tokio::test]
async fn a_start_takes_back_an_agent_wrongly_saved_as_exited() {
    let (mut w, id) = watched().await;
    working(&w, &id).await;
    std::fs::write(session(&w, &id, ".noprobe"), "").unwrap();
    let exited = serde_json::to_value(AgentStatus::Exited { code: -1 }).unwrap();
    w.d.crash_and_restart_with(|ws| {
        let a = &mut ws["agents"][0];
        a["status"] = exited.clone();
        a["note"] = "It crashed 3 times in 30 minutes, so dine stopped restarting it.".into();
    });
    // Many watchdog passes, and time for any restart to show.
    tokio::time::sleep(Duration::from_secs(4)).await;
    let a = w.d.agent(&id).await.1;
    assert_eq!(a.status, AgentStatus::Working);
    assert_eq!(a.note, None);
    assert_eq!(w.launches().len(), 1, "started again: {:?}", w.events());
    assert!(
        !w.events()
            .iter()
            .any(|e| e == &format!("end {id}") || e == &format!("reap {id}")),
        "{:?}",
        w.events()
    );
}

/// A real session server, attached to by a real dine-guest.
async fn real_session(w: &World, id: &AgentId, guest: &std::path::Path) -> std::process::Child {
    let run = w.guest(id).join("run/dine");
    std::fs::create_dir_all(&run).unwrap();
    let server = std::process::Command::new(guest)
        .env("DINE_RUN", &run)
        .args(["session", "run", &id.to_string(), "--", "sh", "-c"])
        .arg(format!("{} hook working; sleep 600", guest.display()))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let sock = run.join(format!("{id}.sock"));
    until("no real session", w, || sock.exists()).await;
    server
}

/// The watchdog once could not tell a running session from a lost one and
/// gave up on it, while dined's monitor stayed attached: a real server
/// tells that monitor nothing until its status changes. A session that
/// answers neither the probe nor `alive` while its program runs is now
/// unknown, never lost or given up on, and the next pass that finds it
/// answering takes the agent back as it is.
#[tokio::test]
async fn an_agent_whose_running_session_stops_answering_is_never_given_up() {
    session_stops_answering(false).await;
}

/// The same with the sandbox's health check failing: still unknown, and
/// taken back by its session alone.
#[tokio::test]
async fn an_agent_whose_session_and_health_check_stop_answering_is_never_given_up() {
    session_stops_answering(true).await;
}

async fn session_stops_answering(no_health: bool) {
    let guest = common::guest_bin();
    let (mut w, id) = up_with(vec![
        ("DINE_WATCHDOG_MS".into(), "150".into()),
        ("DINE_TEST_GUEST".into(), guest.display().to_string()),
    ])
    .await;
    let mut server = real_session(&w, &id, &guest).await;
    w.d.crash_and_restart();
    let deadline = Instant::now() + Duration::from_secs(20);
    while status(&w, &id).await != AgentStatus::Working {
        assert!(Instant::now() < deadline, "{}", w.d.log());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    std::fs::write(session(&w, &id, ".noprobe"), "").unwrap();
    std::fs::write(session(&w, &id, ".noalive"), "").unwrap();
    until_word(&w, &id, "unknown, checking").await;
    if no_health {
        std::fs::write(w.guest(&id).join("nohealth"), "").unwrap();
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(w.d.agent(&id).await.1.note, None, "given up on");
    std::fs::remove_file(session(&w, &id, ".noalive")).unwrap();
    tokio::time::sleep(Duration::from_secs(3)).await;
    let a = w.d.agent(&id).await.1;
    let _ = server.kill();
    assert_eq!(a.status, AgentStatus::Working, "{}", w.d.log());
    assert_eq!(a.note, None);
    assert_eq!(w.launches().len(), 1, "started again: {:?}", w.events());
}

/// As above, against a real dine-guest session server, which tells a
/// client its status once on attach and then only when it changes: the
/// agent, quiet for hours, is taken back by the status it gets on attach.
#[tokio::test]
async fn a_start_takes_back_an_agent_saved_as_exited_from_a_real_session() {
    let guest = common::guest_bin();
    let (mut w, id) = up_with(vec![
        ("DINE_WATCHDOG_MS".into(), "150".into()),
        ("DINE_TEST_GUEST".into(), guest.display().to_string()),
    ])
    .await;
    let mut server = real_session(&w, &id, &guest).await;
    std::fs::write(session(&w, &id, ".noprobe"), "").unwrap();
    let exited = serde_json::to_value(AgentStatus::Exited { code: -1 }).unwrap();
    w.d.crash_and_restart_with(|ws| {
        let a = &mut ws["agents"][0];
        a["status"] = exited.clone();
        a["note"] = "It crashed 3 times in 30 minutes, so dine stopped restarting it.".into();
    });
    tokio::time::sleep(Duration::from_secs(4)).await;
    let a = w.d.agent(&id).await.1;
    let _ = server.kill();
    assert_eq!(a.status, AgentStatus::Working, "{}", w.d.log());
    assert_eq!(a.note, None);
    assert_eq!(w.launches().len(), 1, "started again: {:?}", w.events());
}

/// What the agent's terminal session runs is listed with its process id,
/// so a restart that kept the program can be told from one that started it
/// again: the same pid across a dined restart, a new one after a crash.
#[tokio::test]
async fn an_agent_lists_its_programs_pid_kept_across_dined_restarts() {
    let (mut w, id) = watched().await;
    working(&w, &id).await;
    let first = pid_other_than(&w, &id, None).await;
    w.d.crash_and_restart();
    assert_eq!(pid_other_than(&w, &id, None).await, first, "{}", w.d.log());
    std::fs::write(session(&w, &id, ".exit"), "137").unwrap();
    assert_carried_on(&w, &id, 2, "exited unexpectedly (exit code 137").await;
    pid_other_than(&w, &id, Some(first)).await;
}

/// The pid listed for the agent once there is one, and not `old`.
async fn pid_other_than(w: &World, id: &AgentId, old: Option<u32>) -> u32 {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(p) = w.d.agent(id).await.1.pid.filter(|p| Some(*p) != old) {
            return p;
        }
        assert!(
            Instant::now() < deadline,
            "no pid but {old:?}\n{}",
            w.d.log()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// A command that never returns in one sandbox (a wedged VM) does not stop
/// the watchdog from looking after the others.
#[tokio::test]
async fn a_wedged_sandbox_does_not_stop_the_watchdog_for_the_others() {
    let (w, a) = up_with(vec![
        ("DINE_WATCHDOG_MS".into(), "150".into()),
        ("DINE_STALL_MS".into(), "1500".into()),
        ("DINE_WATCHDOG_SANDBOX_MS".into(), "1000".into()),
        // Two sandboxes fit on any host.
        ("DINE_SANDBOX_MEMORY".into(), "512M".into()),
        ("DINE_MEMORY_RESERVE".into(), "0M".into()),
    ])
    .await;
    let b =
        w.d.new_agent(&[WIDGET, PROMPT, "--agent", "claude", "--cred", "anthropic"]);
    w.wait_running(&b).await;
    // b's session looks gone to the probe, and asking whether it runs hangs.
    std::fs::write(session(&w, &b, ".hangalive"), "").unwrap();
    std::fs::write(session(&w, &b, ".noprobe"), "").unwrap();
    tokio::time::sleep(Duration::from_secs(1)).await;
    working(&w, &a).await;
    std::fs::write(session(&w, &a, ".screen"), HUNG).unwrap();
    std::fs::write(session(&w, &a, ".cpu"), "5").unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while w.d.agent(&a).await.1.stalled_since.is_none() {
        assert!(
            Instant::now() < deadline,
            "the watchdog stopped: {}",
            w.d.log()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The automatic restarts the saved record counts for the agent's crashes.
fn crashes(w: &World) -> usize {
    let dir = w.d.home.join("data/workspaces");
    std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| {
            serde_json::from_slice::<serde_json::Value>(&std::fs::read(e.path()).unwrap()).unwrap()
        })
        .flat_map(|r| r["agents"].as_array().cloned().unwrap_or_default())
        .map(|a| a["crashes"].as_array().map_or(0, Vec::len))
        .sum()
}

/// Its state as `dine ls` words it.
async fn state_word(w: &World, id: &AgentId) -> String {
    let (ws, a) = w.d.agent(id).await;
    a.state_word(ws.state)
}

/// Asserts for many watchdog passes that the agent stays as it was, its
/// program never ended or started again, and nothing counts a crash.
async fn assert_left_alone(w: &World, id: &AgentId, status: AgentStatus, word: &str) {
    for _ in 0..20 {
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(status_of(w, id).await, status, "{}", w.d.log());
        assert_eq!(state_word(w, id).await, word, "{}", w.d.log());
    }
    assert_eq!(w.launches().len(), 1, "started again: {:?}", w.events());
    assert!(
        !w.events().iter().any(|e| [
            format!("end {id}"),
            format!("reap {id}"),
            format!("kill {id}")
        ]
        .contains(e)),
        "its program was ended: {:?}",
        w.events()
    );
    assert_eq!(crashes(w), 0, "a crash was counted");
    assert_eq!(w.d.agent(id).await.1.note, None);
}

async fn status_of(w: &World, id: &AgentId) -> AgentStatus {
    w.d.agent(id).await.1.status
}

/// msb cannot reach into the sandbox for a while (every exec fails): dined
/// sees nothing of the agent, so it is "unknown, checking", never exited
/// or crashed, and once the sandbox answers again it is the same program
/// with the status it had.
#[tokio::test]
async fn an_agent_dined_cannot_see_is_unknown_never_a_crash() {
    let (w, id) = watched().await;
    working(&w, &id).await;
    let pid = pid_other_than(&w, &id, None).await;
    std::fs::write(w.msb.join("fail-exec"), "").unwrap();
    until_word(&w, &id, "unknown, checking").await;
    assert_left_alone(&w, &id, AgentStatus::Working, "unknown, checking").await;
    std::fs::remove_file(w.msb.join("fail-exec")).unwrap();
    until_word(&w, &id, "working").await;
    assert_eq!(pid_other_than(&w, &id, None).await, pid);
    assert_left_alone(&w, &id, AgentStatus::Working, "working").await;
}

/// Its terminal session's server is gone, but the program it ran still
/// runs: dined cannot reach it, and never kills or starts it again.
#[tokio::test]
async fn an_agent_whose_program_outlives_its_session_server_is_never_restarted() {
    let (w, id) = watched().await;
    working(&w, &id).await;
    std::fs::write(session(&w, &id, ".orphan"), "").unwrap();
    std::fs::remove_file(session(&w, &id, "")).unwrap();
    until_word(&w, &id, "unknown, checking").await;
    assert_left_alone(&w, &id, AgentStatus::Working, "unknown, checking").await;
}

/// A session of which nothing is left, and that never reported an exit,
/// is started again on its conversation, but it was no crash: it never
/// shows exited and counts toward no restart limit.
#[tokio::test]
async fn a_vanished_session_is_resumed_without_counting_a_crash() {
    let (w, id) = watched().await;
    working(&w, &id).await;
    std::fs::remove_file(session(&w, &id, "")).unwrap();
    let deadline = Instant::now() + Duration::from_secs(40);
    while w.launches().len() < 2 {
        assert!(
            !matches!(status_of(&w, &id).await, AgentStatus::Exited { .. }),
            "shown exited with no exit code: {}",
            w.d.log()
        );
        assert!(Instant::now() < deadline, "{:?}\n{}", w.events(), w.d.log());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_carried_on(&w, &id, 2, "ended without reporting an exit").await;
    assert_eq!(crashes(&w), 0, "counted as a crash");
}

async fn until_word(w: &World, id: &AgentId, word: &str) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while state_word(w, id).await != word {
        assert!(
            Instant::now() < deadline,
            "never {word:?}, still {:?}\n{}",
            state_word(w, id).await,
            w.d.log()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// An agent an earlier dined saved as lost (code -1) after its session's
/// server died, while the program it ran went on: it is taken back, never
/// killed or started again, and shows "unknown, checking" since no server
/// can say what it does.
#[tokio::test]
async fn an_agent_saved_as_lost_whose_program_outlives_its_server_is_taken_back() {
    let (mut w, id) = watched().await;
    working(&w, &id).await;
    std::fs::write(session(&w, &id, ".orphan"), "").unwrap();
    std::fs::remove_file(session(&w, &id, "")).unwrap();
    let exited = serde_json::to_value(AgentStatus::Exited { code: -1 }).unwrap();
    w.d.crash_and_restart_with(|ws| {
        let a = &mut ws["agents"][0];
        a["status"] = exited.clone();
        a["note"] = "It crashed 3 times in 30 minutes, so dine stopped restarting it.".into();
    });
    until_word(&w, &id, "unknown, checking").await;
    assert_left_alone(&w, &id, AgentStatus::Idle, "unknown, checking").await;
}

/// ISO-O1: an agent that takes over its session's socket and sends
/// "running" and "exited" as fast as it can neither restarts itself
/// without end, nor rings its owner's bell more than once, nor grows its
/// sandbox's saved state, nor slows dined down.
#[tokio::test]
async fn a_forged_exit_stream_cannot_flood() {
    let (w, id) = up().await;
    std::fs::write(session(&w, &id, ".forge"), "").unwrap();
    tokio::time::sleep(Duration::from_secs(12)).await;
    let needs = match w.d.request(Request::Inbox).await {
        Response::Inbox { items } => items
            .into_iter()
            .filter(|i| i.notice.kind == dine_proto::notify::EventKind::NeedsInput)
            .count(),
        other => panic!("{other:?}"),
    };
    assert!(needs <= 1, "{needs} needs-you notices");
    let launches = w.launches().len();
    assert!(launches <= 4, "started {launches} times");
    let file = format!("{}.json", id.workspace);
    let saved = walk(&w.d.home.join("data"))
        .into_iter()
        .find(|p| p.file_name().is_some_and(|n| n == file.as_str()))
        .expect("the sandbox's saved state");
    let size = std::fs::metadata(&saved).unwrap().len();
    assert!(size < 16 * 1024, "its saved state grew to {size} bytes");
    let started = Instant::now();
    let _ = w.d.agent(&id).await;
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "dined answered in {:?}",
        started.elapsed()
    );
    std::fs::remove_file(session(&w, &id, ".forge")).unwrap();
}

fn walk(dir: &std::path::Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(walk(&p));
        } else {
            out.push(p);
        }
    }
    out
}
