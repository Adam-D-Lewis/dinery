//! A stopped sandbox starts again with its files and its agent's
//! conversation, and a boot that fails leaves the whole story: the command
//! dined ran, how it ended, what it printed, its unit's journal and the
//! sandbox's own logs, in the app (`FailureLog`) and in `dine logs`.
//! Against the stand-in `msb` of `common::fake`, which fails a start the
//! way msb 0.7.15 does.

use crate::common;
use common::fake::{PROMPT, WIDGET, World};
use dine_proto::{AgentId, Request, Response, SandboxState};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn bin(name: &str) -> String {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join(name)
        .display()
        .to_string()
}

/// A dined whose sandboxes boot in units (stand-in `systemd-run` and
/// `journalctl`), with one agent running.
async fn up() -> (World, AgentId) {
    let w = World::start_with(vec![
        ("DINE_SANDBOX_UNITS".into(), "systemd".into()),
        ("DINE_SYSTEMD_RUN".into(), bin("fake-systemd-run.sh")),
        ("DINE_JOURNALCTL".into(), bin("fake-journalctl.sh")),
    ]);
    w.add_credential();
    let id =
        w.d.new_agent(&[WIDGET, PROMPT, "--agent", "claude", "--cred", "anthropic"]);
    w.wait_running(&id).await;
    (w, id)
}

fn vm(w: &World, id: &AgentId) -> PathBuf {
    w.msb.join("vms").join(id.workspace.sandbox_name())
}

async fn until_state(w: &World, id: &AgentId, want: SandboxState) {
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        let (ws, _) = w.d.agent(id).await;
        if ws.state == want {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "never {want:?}: {ws:?}\n{}",
            w.d.log()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn stop(w: &World, id: &AgentId) {
    let r =
        w.d.request(Request::Stop {
            workspace: id.workspace.clone(),
        })
        .await;
    assert_eq!(r, Response::Ok);
    until_state(w, id, SandboxState::Stopped).await;
}

async fn start(w: &World, id: &AgentId) {
    let r =
        w.d.request(Request::Start {
            workspace: id.workspace.clone(),
        })
        .await;
    assert_eq!(r, Response::Ok);
}

#[tokio::test]
async fn a_stopped_sandbox_starts_again_with_its_files_and_its_agent_resumes() {
    let (w, id) = up().await;
    let notes = w.guest(&id).join("workspace/widget/notes.txt");
    std::fs::write(&notes, "work in progress\n").unwrap();
    stop(&w, &id).await;
    // A secret an older dine saved under a variable it no longer sets
    // (as `CLAUDE_CODE_OAUTH_TOKEN_REST` became `REST_OF_...`): msb fails
    // the boot over it unless dined drops it first.
    let saved = vm(&w, &id).join("saved");
    let mut rules = std::fs::read_to_string(&saved).unwrap();
    rules.push_str("S\tCLAUDE_CODE_OAUTH_TOKEN_REST\theaders=*\tapi.anthropic.com\n");
    std::fs::write(&saved, rules).unwrap();

    start(&w, &id).await;
    w.wait_running(&id).await;
    let launches = w.launches();
    assert_eq!(launches.len(), 2, "{:?}", w.events());
    assert!(launches[1].contains("--resume"), "{launches:?}");
    assert_eq!(
        std::fs::read_to_string(&notes).unwrap(),
        "work in progress\n"
    );
    let restores = w
        .events()
        .iter()
        .filter(|e| e.starts_with("restore "))
        .count();
    assert_eq!(
        restores,
        1,
        "started on its own disk, not rebuilt: {:?}",
        w.events()
    );
}

#[tokio::test]
async fn a_start_that_fails_silently_still_says_why_and_keeps_the_whole_log() {
    let (w, id) = up().await;
    stop(&w, &id).await;
    std::fs::write(w.msb.join("fail-start"), "launching the runtime\n").unwrap();
    start(&w, &id).await;
    until_state(&w, &id, SandboxState::Failed).await;

    let (ws, _) = w.d.agent(&id).await;
    let detail = ws.detail.unwrap_or_default();
    assert!(
        detail.contains("msb start") && detail.contains("exit status 1"),
        "a failure that printed nothing still says what failed and how: {detail:?}"
    );

    let name = id.workspace.sandbox_name();
    let Response::FailureLog { log: Some(log) } =
        w.d.request(Request::FailureLog {
            workspace: id.workspace.clone(),
        })
        .await
    else {
        panic!("no failure log\n{}", w.d.log());
    };
    for want in [
        // The exact command: the unit around msb, and msb's own arguments.
        "fake-systemd-run.sh",
        &format!("start {name}"),
        "exit status 1",
        "launching the runtime",
        // The unit's journal and the sandbox's own logs.
        &format!("Started {name}-"),
        "runtime: booted",
        "kernel: Linux booted",
    ] {
        assert!(log.contains(want), "{want:?} missing from:\n{log}");
    }
    assert!(
        !log.contains("placeholder-test-value"),
        "no secret value in the log:\n{log}"
    );

    let out = w.d.cli(&["logs", &id.workspace.to_string()]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(String::from_utf8(out.stdout).unwrap().trim(), log.trim());
}

#[tokio::test]
async fn a_failure_log_is_empty_for_a_sandbox_that_never_failed() {
    let (w, id) = up().await;
    let r =
        w.d.request(Request::FailureLog {
            workspace: id.workspace.clone(),
        })
        .await;
    assert_eq!(r, Response::FailureLog { log: None });
    let out = w.d.cli(&["logs", &id.workspace.to_string()]);
    assert!(out.status.success(), "{out:?}");
    assert!(
        String::from_utf8(out.stdout)
            .unwrap()
            .contains("has not failed"),
    );
}

/// What `dine ls` says the agent is doing.
fn ls_status(w: &World, id: &AgentId) -> String {
    let out = String::from_utf8(w.d.cli(&["ls"]).stdout).unwrap();
    let row = out
        .lines()
        .find(|l| l.starts_with(&id.to_string()))
        .unwrap_or_else(|| panic!("no row for {id}: {out}"));
    row.split_whitespace().nth(1).unwrap().to_owned()
}

async fn until_ls(w: &World, id: &AgentId, want: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while ls_status(w, id) != want {
        assert!(
            Instant::now() < deadline,
            "never {want}, still {}\n{}",
            ls_status(w, id),
            w.d.log()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn an_agent_stopped_mid_turn_shows_stopped_and_resumes_on_start() {
    let (w, id) = up().await;
    let status = w.guest(&id).join(format!("run/sessions/{id}.status"));
    std::fs::write(&status, "working").unwrap();
    until_ls(&w, &id, "working").await;

    stop(&w, &id).await;
    assert_eq!(ls_status(&w, &id), "stopped");

    start(&w, &id).await;
    w.wait_running(&id).await;
    std::fs::write(&status, "idle").unwrap();
    until_ls(&w, &id, "idle").await;
}

/// The failure log of sandbox `id`, as `dine logs` prints it, once it is
/// failed: every failed sandbox has one.
async fn failed_log(w: &World, id: &AgentId) -> String {
    until_state(w, id, SandboxState::Failed).await;
    let out = w.d.cli(&["logs", &id.workspace.to_string()]);
    assert!(out.status.success(), "{out:?}");
    let log = String::from_utf8(out.stdout).unwrap();
    assert!(
        !log.contains("has not failed"),
        "listed failed, with no failure log: {:?}\n{}",
        w.d.agent(id).await.0.detail,
        w.d.log()
    );
    log
}

/// A sandbox whose VM went down with dined, and which the dined that
/// comes back has no room to start, is failed with a failure log saying
/// why.
#[tokio::test]
async fn a_sandbox_dined_cannot_start_after_its_restart_has_a_failure_log() {
    let (mut w, id) = up().await;
    let status = vm(&w, &id).join("status");
    w.d.set_env("DINE_MEMORY_CAP", "64M");
    w.d.crash_and_restart_after(|_| std::fs::write(&status, "stopped").unwrap());
    let log = failed_log(&w, &id).await;
    let (ws, _) = w.d.agent(&id).await;
    let why = ws.detail.unwrap_or_default();
    assert!(
        !why.is_empty() && log.contains(&why),
        "{why:?} not in:\n{log}"
    );
}

/// A sandbox whose VM keeps going down is failed after its last automatic
/// restart, with a failure log saying so and what its VM logged.
#[tokio::test]
async fn a_sandbox_whose_vm_keeps_going_down_has_a_failure_log() {
    let (w, id) = up().await;
    let status = vm(&w, &id).join("status");
    let deadline = Instant::now() + Duration::from_secs(120);
    while w.d.agent(&id).await.0.state != SandboxState::Failed {
        assert!(Instant::now() < deadline, "never failed\n{}", w.d.log());
        let running = std::fs::read_to_string(&status).unwrap_or_default();
        if w.d.agent(&id).await.0.state == SandboxState::Running && running.trim() == "running" {
            std::fs::write(&status, "stopped").unwrap();
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let log = failed_log(&w, &id).await;
    assert!(log.contains("went down"), "{log}");
    assert!(log.contains("runtime: booted"), "its VM's own logs: {log}");
}

/// A sandbox being stopped is not taken for one whose VM went down on its
/// own: msb stops the VM before dined marks the sandbox stopped, and the
/// watchdog, seeing the VM down meanwhile, started it again ("its VM
/// stopped on its own"), so a sandbox its owner stopped came back. Here
/// msb's stop is held with the VM already down, for several watchdog
/// passes.
#[tokio::test]
async fn a_sandbox_being_stopped_is_never_started_again_by_the_watchdog() {
    let w = World::start_with(vec![("DINE_WATCHDOG_MS".into(), "100".into())]);
    w.add_credential();
    let id =
        w.d.new_agent(&[WIDGET, PROMPT, "--agent", "claude", "--cred", "anthropic"]);
    w.wait_running(&id).await;
    w.hold("stop");
    let stopping = w.d.request(Request::Stop {
        workspace: id.workspace.clone(),
    });
    tokio::pin!(stopping);
    let passes = async {
        while !w.msb.join("stop-started").exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // Its VM is down, the stop not yet done.
        std::fs::write(vm(&w, &id).join("status"), "stopped").unwrap();
        let mut c = w.d.client().await;
        let s = c.raw(&Request::Watch { usage: true }).await.unwrap();
        let mut first = None;
        loop {
            let ev: dine_proto::Event = dine::wire::read_frame(&mut *s).await.unwrap();
            if let dine_proto::Event::Usage { usage } = ev
                && let Some(wd) = usage.watchdog
            {
                let at = *first.get_or_insert(wd.passes);
                if wd.passes >= at + 3 {
                    return;
                }
            }
        }
    };
    tokio::select! {
        r = &mut stopping => panic!("stopped while held: {r:?}"),
        () = passes => {}
    }
    w.release("stop");
    assert_eq!(stopping.await, Response::Ok);
    let (ws, _) = w.d.agent(&id).await;
    assert_eq!(ws.state, SandboxState::Stopped, "{}", w.d.log());
    assert!(!w.d.log().contains("stopped on its own"), "{}", w.d.log());
}
