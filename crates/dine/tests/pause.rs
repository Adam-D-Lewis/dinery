//! Pausing sandboxes to give their memory back (docs/pause.md), against
//! the stand-in `msb` of `common::fake`: an idle sandbox is paused and its
//! VM stopped, a busy one never is, and anything that needs a paused one
//! starts it again with each agent back in its own conversation, as it was.

use crate::common;
use common::fake::{PROMPT, WIDGET, World};
use dine_proto::{AgentId, AgentStatus, PauseReason, Request, Response, SandboxState};
use std::time::{Duration, Instant};

/// A dined that pauses sandboxes idle for `idle` (`DINE_IDLE_PAUSE`).
fn world(idle: &str) -> World {
    let w = World::start_with(vec![
        ("DINE_IDLE_PAUSE".into(), idle.into()),
        // Several sandboxes fit on any host.
        ("DINE_SANDBOX_MEMORY".into(), "512M".into()),
        ("DINE_MEMORY_RESERVE".into(), "0M".into()),
    ]);
    w.add_credential();
    w
}

/// A sandbox whose Claude Code agent has started and waits for input.
async fn idle_agent(w: &World) -> AgentId {
    let id =
        w.d.new_agent(&[WIDGET, PROMPT, "--agent", "claude", "--cred", "anthropic"]);
    w.d.wait_started(&id).await;
    id
}

fn session(w: &World, id: &AgentId, ext: &str) -> std::path::PathBuf {
    w.guest(id).join(format!("run/sessions/{id}{ext}"))
}

fn vm_status(w: &World, id: &AgentId) -> String {
    let f = w
        .msb
        .join("vms")
        .join(id.workspace.sandbox_name())
        .join("status");
    std::fs::read_to_string(f).unwrap().trim().to_owned()
}

/// How many times the sandbox's VM was booted on its own disk.
fn starts(w: &World, id: &AgentId) -> usize {
    let want = format!("start {}", id.workspace.sandbox_name());
    w.events().iter().filter(|e| **e == want).count()
}

async fn until(w: &World, what: &str, within: Duration, ok: impl AsyncFn() -> bool) {
    let deadline = Instant::now() + within;
    while !ok().await {
        assert!(Instant::now() < deadline, "never {what}\n{}", w.d.log());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn paused(w: &World, id: &AgentId) -> Option<PauseReason> {
    let (ws, _) = w.d.agent(id).await;
    ws.paused
        .filter(|_| ws.state == SandboxState::Stopped)
        .map(|p| p.why)
}

async fn pause(w: &World, id: &AgentId) -> Response {
    w.d.request(Request::Pause {
        workspace: id.workspace.clone(),
    })
    .await
}

/// Stays running for `long`, the idle pause having had several chances.
async fn stays_running(w: &World, id: &AgentId, long: Duration) {
    let deadline = Instant::now() + long;
    while Instant::now() < deadline {
        let (ws, _) = w.d.agent(id).await;
        assert_eq!(ws.state, SandboxState::Running, "{ws:?}\n{}", w.d.log());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(vm_status(w, id), "running");
}

#[tokio::test]
async fn an_idle_sandbox_is_paused_after_the_idle_time_and_its_vm_stopped() {
    let w = world("2s");
    let id = idle_agent(&w).await;
    // Once dined has looked at what its idle agent left running: nothing.
    until(&w, "pausable", Duration::from_secs(10), async || {
        w.d.agent(&id).await.0.pausable
    })
    .await;
    until(
        &w,
        "paused for idling",
        Duration::from_secs(30),
        async || paused(&w, &id).await == Some(PauseReason::Idle),
    )
    .await;
    assert_eq!(vm_status(&w, &id), "stopped");
    // Its projects were saved first.
    assert!(
        w.events().iter().any(|e| e.starts_with("checkpoint ")),
        "{:?}",
        w.events()
    );
    let (ws, a) = w.d.agent(&id).await;
    assert!(!ws.pausable);
    assert_eq!(a.status, AgentStatus::Idle, "its agent stays as it was");
    let ls = String::from_utf8(w.d.cli(&["ls"]).stdout).unwrap();
    let row = ls.lines().find(|l| l.starts_with(&id.to_string())).unwrap();
    assert_eq!(
        row.split_whitespace().take(3).collect::<Vec<_>>(),
        [id.to_string().as_str(), "paused", "paused"],
        "{ls}"
    );
}

#[tokio::test]
async fn a_working_or_waiting_agent_or_an_attached_terminal_is_never_paused() {
    let w = world("1s");
    let working = idle_agent(&w).await;
    std::fs::write(session(&w, &working, ".status"), "working").unwrap();
    let waiting = idle_agent(&w).await;
    std::fs::write(session(&w, &waiting, ".status"), "needs_input").unwrap();
    let watched = idle_agent(&w).await;
    let _term = w.d.attach(&watched).await;
    stays_running(&w, &working, Duration::from_secs(5)).await;
    stays_running(&w, &waiting, Duration::from_secs(1)).await;
    stays_running(&w, &watched, Duration::from_secs(1)).await;
}

#[tokio::test]
async fn a_sandbox_serving_a_port_is_not_paused_for_idling() {
    let w = world("4s");
    let id =
        w.d.new_agent(&[WIDGET, PROMPT, "--agent", "claude", "--cred", "anthropic"]);
    w.wait_running(&id).await;
    std::fs::write(w.guest(&id).join("ports"), "[3000]").unwrap();
    until(&w, "port 3000 seen", Duration::from_secs(20), async || {
        w.d.agent(&id).await.0.ports.contains(&3000)
    })
    .await;
    stays_running(&w, &id, Duration::from_secs(6)).await;
}

#[tokio::test]
async fn dine_pause_refuses_a_working_agent_and_says_why_then_pauses_once_it_is_idle() {
    let w = world("off");
    let id = idle_agent(&w).await;
    std::fs::write(session(&w, &id, ".status"), "working").unwrap();
    until(&w, "working", Duration::from_secs(20), async || {
        w.d.agent(&id).await.1.status == AgentStatus::Working
    })
    .await;
    let out = w.d.run(&["pause", &id.to_string()], "");
    assert!(!out.status.success());
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(err.contains(&format!("agent {id} is working")), "{err}");
    assert_eq!(vm_status(&w, &id), "running");

    std::fs::write(session(&w, &id, ".status"), "idle").unwrap();
    until(&w, "idle", Duration::from_secs(20), async || {
        w.d.agent(&id).await.1.status == AgentStatus::Idle
    })
    .await;
    w.d.cli(&["pause", &id.to_string()]);
    assert_eq!(paused(&w, &id).await, Some(PauseReason::Asked));
    assert_eq!(vm_status(&w, &id), "stopped");
}

#[tokio::test]
async fn a_command_line_agent_keeps_its_sandbox_from_pausing() {
    let w = world("off");
    let id =
        w.d.new_agent(&[WIDGET, PROMPT, "--agent", "claude", "--cred", "anthropic"]);
    w.d.wait_started(&id).await;
    let r =
        w.d.request(Request::AddAgent {
            workspace: id.workspace.clone(),
            agent: dine_proto::AgentSpec {
                harness: dine_proto::Harness::Command {
                    line: "make watch".into(),
                },
                prompt: None,
            },
        })
        .await;
    let Response::Created { agent: cmd, .. } = r else {
        panic!("{r:?}")
    };
    w.d.wait_started(&cmd).await;
    let Response::Error { message } = pause(&w, &id).await else {
        panic!("paused with a command line in it");
    };
    assert!(
        message.contains(&format!("agent {cmd}")) && message.contains("start over"),
        "{message}"
    );
}

#[tokio::test]
async fn attaching_to_a_paused_sandbox_starts_it_and_the_agent_resumes_its_session_as_it_was() {
    let w = world("off");
    let id = idle_agent(&w).await;
    assert_eq!(pause(&w, &id).await, Response::Ok);
    assert_eq!(vm_status(&w, &id), "stopped");
    assert_eq!(w.launches().len(), 1);

    let mut term = w.d.attach(&id).await;
    term.type_str("hello\r").await;
    let (ws, _) = w.d.agent(&id).await;
    assert_eq!(ws.state, SandboxState::Running, "{ws:?}");
    assert_eq!(ws.paused, None);
    assert_eq!(vm_status(&w, &id), "running");
    let launches = w.launches();
    assert_eq!(launches.len(), 2, "{:?}", w.events());
    assert!(
        launches[1].contains("--resume"),
        "its own conversation, not a new one: {launches:?}"
    );
    // Started again, it is starting until its program first says idle.
    until(&w, "idle again", Duration::from_secs(10), async || {
        w.d.agent(&id).await.1.status == AgentStatus::Idle
    })
    .await;
    // Nothing typed into it but what the person typed.
    tokio::time::sleep(Duration::from_secs(2)).await;
    let typed =
        String::from_utf8_lossy(&std::fs::read(session(&w, &id, ".typed")).unwrap()).into_owned();
    assert!(!typed.contains("stopped"), "{typed:?}");
    assert!(typed.contains("hello"), "{typed:?}");
    assert_eq!(w.d.agent(&id).await.1.status, AgentStatus::Idle);
}

#[tokio::test]
async fn two_attaches_at_once_boot_a_paused_sandbox_once() {
    let w = world("off");
    let id = idle_agent(&w).await;
    assert_eq!(pause(&w, &id).await, Response::Ok);
    let before = starts(&w, &id);
    let (a, b) = tokio::join!(w.d.attach(&id), w.d.attach(&id));
    drop((a, b));
    assert_eq!(starts(&w, &id), before + 1, "{:?}", w.events());
    assert_eq!(w.launches().len(), 2, "{:?}", w.events());
}

#[tokio::test]
async fn a_dined_restart_keeps_a_paused_sandbox_paused_and_does_not_boot_it() {
    let mut w = world("off");
    let id = idle_agent(&w).await;
    assert_eq!(pause(&w, &id).await, Response::Ok);
    let (boots, launches) = (starts(&w, &id), w.launches().len());
    w.d.crash_and_restart();
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(paused(&w, &id).await, Some(PauseReason::Asked));
    assert_eq!(vm_status(&w, &id), "stopped");
    assert_eq!(
        (starts(&w, &id), w.launches().len()),
        (boots, launches),
        "{:?}",
        w.events()
    );
    // And still wakes once something needs it.
    let _term = w.d.attach(&id).await;
    assert_eq!(w.d.agent(&id).await.0.state, SandboxState::Running);
}

/// dined restarts on every update it installs, as often as every two
/// minutes on a busy fleet: a restart must not start a sandbox's idle time
/// over, or no sandbox would ever reach it. The idle time counts from its
/// agents' last status change, which dined keeps.
#[tokio::test]
async fn a_dined_restart_does_not_start_the_idle_time_over() {
    let mut w = world("20s");
    let id = idle_agent(&w).await;
    tokio::time::sleep(Duration::from_secs(14)).await;
    w.d.crash_and_restart();
    let back = Instant::now();
    until(
        &w,
        "paused for idling",
        Duration::from_secs(30),
        async || paused(&w, &id).await == Some(PauseReason::Idle),
    )
    .await;
    assert!(
        back.elapsed() < Duration::from_secs(16),
        "the idle time started over at the restart: {:?}",
        back.elapsed()
    );
}

/// The quiet stretch that makes left-over work left over survives a dined
/// restart too: it is read back from the sandbox's kept vitals.
#[tokio::test]
async fn a_dined_restart_does_not_start_the_quiet_time_over() {
    let mut w = World::start_with(vec![
        ("DINE_IDLE_PAUSE".into(), "1h".into()),
        ("DINE_IDLE_STRAY".into(), "24s".into()),
        ("FAKE_MSB_METRICS".into(), "1".into()),
        ("DINE_SANDBOX_MEMORY".into(), "512M".into()),
        ("DINE_MEMORY_RESERVE".into(), "0M".into()),
    ]);
    w.add_credential();
    let id = idle_agent(&w).await;
    std::fs::write(w.guest(&id).parent().unwrap().join("cpu"), "1.0").unwrap();
    std::fs::write(
        session(&w, &id, ".busy"),
        "4242 gh run watch 77 --exit-status\n",
    )
    .unwrap();
    // Quiet for most of the stray time (readings come every 3 seconds).
    tokio::time::sleep(Duration::from_secs(18)).await;
    assert_eq!(paused(&w, &id).await, None, "{}", w.d.log());
    w.d.crash_and_restart();
    let back = Instant::now();
    until(
        &w,
        "paused for left-over work",
        Duration::from_secs(30),
        async || paused(&w, &id).await == Some(PauseReason::Idle),
    )
    .await;
    assert!(
        back.elapsed() < Duration::from_secs(20),
        "the quiet time started over at the restart: {:?}",
        back.elapsed()
    );
}

#[tokio::test]
async fn stop_clears_the_pause_and_the_sandbox_stays_stopped() {
    let w = world("off");
    let id = idle_agent(&w).await;
    assert_eq!(pause(&w, &id).await, Response::Ok);
    let stop =
        w.d.request(Request::Stop {
            workspace: id.workspace.clone(),
        })
        .await;
    assert_eq!(stop, Response::Ok);
    let (ws, _) = w.d.agent(&id).await;
    assert_eq!((ws.state, ws.paused), (SandboxState::Stopped, None));
    // A stopped sandbox is not woken by an attach.
    assert!(w.d.client().await.attach(&id, true, 80, 24).await.is_err());
    assert_eq!(vm_status(&w, &id), "stopped");
}

/// Gives sandbox `id` a working set of `mib` in a cgroup tree standing in
/// for /sys/fs/cgroup, laid out as systemd does (`dine.slice` holds
/// `dine-sandboxes.slice`).
fn uses(root: &std::path::Path, id: &AgentId, mib: u64) {
    let unit = root
        .join("dine.slice")
        .join(dine::units::SLICE)
        .join(format!(
            "{}-1764240000000-0.scope",
            id.workspace.sandbox_name()
        ));
    std::fs::create_dir_all(&unit).unwrap();
    std::fs::write(unit.join("memory.current"), (mib << 20).to_string()).unwrap();
    std::fs::write(unit.join("memory.stat"), "inactive_file 0\n").unwrap();
}

/// What sandboxes really use nears what the host backs: dined pauses the
/// idle sandbox that has gone longest without activity, before anything
/// else, and only as many as it takes.
#[tokio::test]
async fn memory_near_the_cap_pauses_the_least_recently_active_idle_sandbox() {
    let root = std::env::temp_dir().join(format!("dine-cgroup-guard-{}", std::process::id()));
    std::fs::create_dir_all(root.join("dine.slice").join(dine::units::SLICE)).unwrap();
    // The host backs 1600 MiB for sandboxes: two unmeasured 256 MiB ones fit.
    let cap = dine::resize::machine(&std::env::temp_dir()).memory_mib;
    let w = World::start_with(vec![
        ("DINE_IDLE_PAUSE".into(), "off".into()),
        ("DINE_SANDBOX_MEMORY".into(), "256M".into()),
        ("DINE_MEMORY_RESERVE".into(), format!("{}M", cap - 1600)),
        (
            "DINE_CGROUP_ROOT".into(),
            root.to_string_lossy().into_owned(),
        ),
    ]);
    w.add_credential();
    let older = idle_agent(&w).await;
    let newer = idle_agent(&w).await;
    // Together they use more than the host backs.
    uses(&root, &older, 900);
    uses(&root, &newer, 900);
    until(
        &w,
        "the least recently active one paused",
        Duration::from_secs(30),
        async || paused(&w, &older).await == Some(PauseReason::Memory),
    )
    .await;
    assert_eq!(vm_status(&w, &older), "stopped");
    let (_, a) = w.d.agent(&older).await;
    assert_eq!(a.status, AgentStatus::Idle, "its agent stays as it was");
    // One was enough: the other keeps running.
    stays_running(&w, &newer, Duration::from_secs(12)).await;
    let _ = std::fs::remove_dir_all(&root);
}

/// A sandbox quiet for `DINE_IDLE_RECLAIM` drops its guest's page cache,
/// once per quiet stretch, so the freed pages go back to the host long
/// before any pause. An agent still starting is not quiet: on a busy host
/// its first status comes well after the sandbox runs.
#[tokio::test]
async fn a_quiet_sandbox_gives_its_cache_back_once() {
    let w = World::start_with(vec![
        ("DINE_IDLE_PAUSE".into(), "off".into()),
        ("DINE_IDLE_RECLAIM".into(), "1s".into()),
        ("DINE_SANDBOX_MEMORY".into(), "512M".into()),
        ("DINE_MEMORY_RESERVE".into(), "0M".into()),
    ]);
    w.add_credential();
    // Its session's first status is held back: the agent stays starting.
    w.hold("attach");
    let id =
        w.d.new_agent(&[WIDGET, PROMPT, "--agent", "claude", "--cred", "anthropic"]);
    w.wait_held("attach");
    let want = format!("reclaim {}", id.workspace.sandbox_name());
    let reclaims = || w.events().iter().filter(|e| **e == want).count();
    until(&w, "running", Duration::from_secs(20), async || {
        w.d.agent(&id).await.0.state == SandboxState::Running
    })
    .await;
    // Over twice the quiet time, while dined still waits on the status.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let (_, a) = w.d.agent(&id).await;
    assert_eq!(a.status, AgentStatus::Starting);
    assert_eq!(reclaims(), 0, "dropped while its agent was starting");
    w.release("attach");
    w.d.wait_started(&id).await;
    until(&w, "cache dropped", Duration::from_secs(20), async || {
        reclaims() >= 1
    })
    .await;
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(reclaims(), 1, "dropped again with nothing done in between");
    let (ws, a) = w.d.agent(&id).await;
    assert_eq!(ws.state, SandboxState::Running);
    assert_eq!(a.status, AgentStatus::Idle);
}

/// Memory gets tight (tasks begin to stall for it): an idle sandbox gives
/// its page cache back at once, without waiting out `DINE_IDLE_RECLAIM`.
#[tokio::test]
async fn tight_memory_takes_idle_sandboxes_cache_back_at_once() {
    let root = std::env::temp_dir().join(format!("dine-cgroup-tight-{}", std::process::id()));
    std::fs::create_dir_all(root.join("dine.slice").join(dine::units::SLICE)).unwrap();
    let w = World::start_with(vec![
        ("DINE_IDLE_PAUSE".into(), "off".into()),
        ("DINE_IDLE_RECLAIM".into(), "1h".into()),
        ("DINE_SANDBOX_MEMORY".into(), "512M".into()),
        (
            "DINE_CGROUP_ROOT".into(),
            root.to_string_lossy().into_owned(),
        ),
    ]);
    w.add_credential();
    let id = idle_agent(&w).await;
    uses(&root, &id, 100);
    let want = format!("reclaim {}", id.workspace.sandbox_name());
    let reclaims = || w.events().iter().filter(|e| **e == want).count();
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert_eq!(reclaims(), 0, "dropped with room to spare");
    std::fs::write(
        root.join("memory.pressure"),
        "some avg10=30.00 avg60=0.00 avg300=0.00 total=1\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n",
    )
    .unwrap();
    until(&w, "cache dropped", Duration::from_secs(20), async || {
        reclaims() >= 1
    })
    .await;
    let (ws, a) = w.d.agent(&id).await;
    assert_eq!(
        (ws.state, a.status),
        (SandboxState::Running, AgentStatus::Idle)
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// The stress case: seven sandboxes, one of whose agent's memory spikes
/// until the machine thrashes and the kernel kills that VM at its own
/// limit. Nothing outside the spiking sandbox dies: dined answers
/// throughout, the other working agent and the one with a terminal
/// attached keep running untouched, idle sandboxes are paused (each saved
/// first) to make room, no new sandbox boots while it thrashes, and once
/// it eases the spiking sandbox comes back and its agent carries on.
#[tokio::test]
async fn a_memory_spike_in_one_sandbox_takes_down_nothing_else() {
    let root = std::env::temp_dir().join(format!("dine-cgroup-spike-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("dine.slice").join(dine::units::SLICE)).unwrap();
    let psi = |some: f32, full: f32| {
        std::fs::write(
            root.join("memory.pressure"),
            format!("some avg10={some:.2} avg60=0.00 avg300=0.00 total=1\nfull avg10={full:.2} avg60=0.00 avg300=0.00 total=1\n"),
        )
        .unwrap()
    };
    psi(0.0, 0.0);
    let w = World::start_with(vec![
        ("DINE_IDLE_PAUSE".into(), "off".into()),
        ("DINE_SANDBOX_MEMORY".into(), "512M".into()),
        ("DINE_MEMORY_CAP".into(), "16384M".into()),
        ("DINE_MEMORY_RESERVE".into(), "1024M".into()),
        ("DINE_MEMORY_WARMUP".into(), "0s".into()),
        (
            "DINE_CGROUP_ROOT".into(),
            root.to_string_lossy().into_owned(),
        ),
    ]);
    w.add_credential();
    let spiking = idle_agent(&w).await;
    let working = idle_agent(&w).await;
    let watched = idle_agent(&w).await;
    let mut idle = vec![];
    for _ in 0..4 {
        idle.push(idle_agent(&w).await);
    }
    for id in [&spiking, &working] {
        std::fs::write(session(&w, id, ".status"), "working").unwrap();
    }
    let _term = w.d.attach(&watched).await;
    for id in [&spiking, &working, &watched].into_iter().chain(&idle) {
        uses(&root, id, 300);
    }
    until(&w, "agents working", Duration::from_secs(20), async || {
        w.d.agent(&spiking).await.1.status == AgentStatus::Working
            && w.d.agent(&working).await.1.status == AgentStatus::Working
    })
    .await;
    let boots = |id: &AgentId| starts(&w, id);
    let before = (boots(&working), boots(&watched));
    // What must hold all along: dined answers, and the working and watched
    // sandboxes run untouched.
    let untouched = async || {
        for (id, status) in [
            (&working, AgentStatus::Working),
            (&watched, AgentStatus::Idle),
        ] {
            let (ws, a) = w.d.agent(id).await;
            assert_eq!(
                (ws.state, ws.paused.is_some(), a.status),
                (SandboxState::Running, false, status),
                "{id}\n{}",
                w.d.log()
            );
            assert_eq!(vm_status(&w, id), "running", "{id}");
        }
        assert_eq!((boots(&working), boots(&watched)), before, "rebooted");
    };
    // The spike: its working set climbs to its limit and the machine thrashes.
    uses(&root, &spiking, 1000);
    psi(80.0, 45.0);
    until(
        &w,
        "every idle sandbox paused",
        Duration::from_secs(60),
        async || {
            untouched().await;
            let mut all = true;
            for id in &idle {
                all &= paused(&w, id).await == Some(PauseReason::Memory);
            }
            all
        },
    )
    .await;
    // Each was saved before its VM stopped, and its agent is as it was.
    let checkpoints = w
        .events()
        .iter()
        .filter(|e| e.starts_with("checkpoint "))
        .count();
    assert!(checkpoints >= idle.len(), "{:?}", w.events());
    for id in &idle {
        assert_eq!(vm_status(&w, id), "stopped");
        assert_eq!(w.d.agent(id).await.1.status, AgentStatus::Idle);
    }
    // No new sandbox boots while it thrashes.
    let out = w.d.run(
        &[
            "new",
            WIDGET,
            PROMPT,
            "--agent",
            "claude",
            "--cred",
            "anthropic",
        ],
        "",
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success() && err.contains("under memory pressure"),
        "{err}"
    );
    // The kernel kills the spiking VM at its own limit: only it goes down.
    crash_vm(&w, &spiking);
    uses(&root, &spiking, 0);
    for _ in 0..30 {
        untouched().await;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // It eases: the spiking sandbox comes back and its agent carries on.
    psi(0.0, 0.0);
    until(
        &w,
        "the spiking sandbox back",
        Duration::from_secs(60),
        async || {
            untouched().await;
            let (ws, _) = w.d.agent(&spiking).await;
            ws.state == SandboxState::Running && vm_status(&w, &spiking) == "running"
        },
    )
    .await;
    untouched().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// msb shows the VM crashed (the kernel's OOM killer ended it): its
/// sessions are gone with it.
fn crash_vm(w: &World, id: &AgentId) {
    let vm = w.guest(id).parent().unwrap().to_path_buf();
    std::fs::write(vm.join("status"), "crashed").unwrap();
    for e in std::fs::read_dir(vm.join("fs/run/sessions"))
        .unwrap()
        .flatten()
    {
        let _ = std::fs::remove_file(e.path());
    }
}

/// An agent whose turn ended but who left work running (a build in the
/// background) keeps its sandbox running: a pause, asked or for idling,
/// is refused naming the work, and goes ahead once it is done.
#[tokio::test]
async fn background_work_left_by_an_idle_agent_keeps_its_sandbox_from_pausing() {
    let w = world("1s");
    let id = idle_agent(&w).await;
    let busy = session(&w, &id, ".busy");
    std::fs::write(&busy, "4242 packer build ami.pkr.hcl\n").unwrap();
    match pause(&w, &id).await {
        Response::Error { message } => assert!(message.contains("packer build"), "{message}"),
        other => panic!("paused: {other:?}"),
    }
    stays_running(&w, &id, Duration::from_secs(4)).await;
    std::fs::remove_file(&busy).unwrap();
    until(
        &w,
        "paused once the build is done",
        Duration::from_secs(30),
        async || paused(&w, &id).await == Some(PauseReason::Idle),
    )
    .await;
}

/// An agent idle for the idle time that left a server, a browser or a loop
/// polling CI running: while the sandbox uses more than a tenth of a CPU
/// it keeps running; once it has used less for the stray time
/// (`DINE_IDLE_STRAY`), the idle pause goes ahead, ends that work and says
/// what it ended. A pause asked for still refuses, naming the work.
#[tokio::test]
async fn work_left_in_a_quiet_sandbox_no_longer_keeps_it_from_pausing() {
    let w = World::start_with(vec![
        ("DINE_IDLE_PAUSE".into(), "1s".into()),
        ("DINE_IDLE_STRAY".into(), "4s".into()),
        ("FAKE_MSB_METRICS".into(), "1".into()),
        ("DINE_SANDBOX_MEMORY".into(), "512M".into()),
        ("DINE_MEMORY_RESERVE".into(), "0M".into()),
    ]);
    w.add_credential();
    let id = idle_agent(&w).await;
    let cpu = w.guest(&id).parent().unwrap().join("cpu");
    std::fs::write(&cpu, "35.0").unwrap();
    std::fs::write(
        session(&w, &id, ".busy"),
        "4242 python3 -m http.server 8000\n",
    )
    .unwrap();
    std::fs::write(w.guest(&id).join("ports"), "[8000]").unwrap();
    until(&w, "port 8000 seen", Duration::from_secs(20), async || {
        w.d.agent(&id).await.0.ports.contains(&8000)
    })
    .await;
    stays_running(&w, &id, Duration::from_secs(8)).await;
    std::fs::write(&cpu, "2.0").unwrap();
    match pause(&w, &id).await {
        Response::Error { message } => assert!(message.contains("http.server"), "{message}"),
        other => panic!("paused when asked: {other:?}"),
    }
    until(
        &w,
        "paused once quiet for the stray time",
        Duration::from_secs(30),
        async || paused(&w, &id).await == Some(PauseReason::Idle),
    )
    .await;
    assert!(
        w.d.log()
            .contains("the pause ends what its agents left running")
            && w.d.log().contains("python3 -m http.server 8000"),
        "{}",
        w.d.log()
    );
}

/// The memory guard's pick: an agent that took a message and has not
/// answered it (no turn ended since, though its status reads idle) is
/// never paused, even when it has gone longest without activity; a truly
/// idle one is paused instead. With none left to pick it pauses nothing
/// and says why; once the turn ends the agent is idle and may be paused.
#[tokio::test]
async fn memory_pressure_never_pauses_an_agent_that_has_not_answered_its_message() {
    let root = std::env::temp_dir().join(format!("dine-cgroup-answer-{}", std::process::id()));
    std::fs::create_dir_all(root.join("dine.slice").join(dine::units::SLICE)).unwrap();
    let cap = dine::resize::machine(&std::env::temp_dir()).memory_mib;
    let w = World::start_with(vec![
        ("DINE_IDLE_PAUSE".into(), "off".into()),
        ("DINE_MESSAGES_MS".into(), "100".into()),
        ("DINE_SANDBOX_MEMORY".into(), "256M".into()),
        ("DINE_MEMORY_RESERVE".into(), format!("{}M", cap - 1600)),
        (
            "DINE_CGROUP_ROOT".into(),
            root.to_string_lossy().into_owned(),
        ),
    ]);
    w.add_credential();
    let busy = idle_agent(&w).await;
    let idle = idle_agent(&w).await;
    // The owner's message is typed in, and the agent takes it.
    let sent =
        w.d.cli(&["send", &busy.to_string(), "summarise the logs", "--no-wait"]);
    assert!(sent.status.success(), "{sent:?}");
    until(&w, "delivered", Duration::from_secs(30), async || {
        match w
            .d
            .request(Request::Messages {
                agent: busy.clone(),
            })
            .await
        {
            Response::Messages { messages } => messages[0].delivered_ms.is_some(),
            other => panic!("{other:?}"),
        }
    })
    .await;
    for (status, want) in [
        ("needs_input", AgentStatus::NeedsInput),
        ("idle", AgentStatus::Idle),
    ] {
        std::fs::write(session(&w, &busy, ".status"), status).unwrap();
        until(&w, status, Duration::from_secs(30), async || {
            w.d.agent(&busy).await.1.status == want
        })
        .await;
    }
    // The other one was active since, so `busy` is the older.
    drop(w.d.attach(&idle).await);
    uses(&root, &busy, 900);
    uses(&root, &idle, 900);
    until(
        &w,
        "the idle one paused",
        Duration::from_secs(30),
        async || paused(&w, &idle).await == Some(PauseReason::Memory),
    )
    .await;
    assert_eq!(paused(&w, &busy).await, None, "{}", w.d.log());
    // Alone and still short: nothing to pause, and the log says why.
    uses(&root, &busy, 1600);
    until(&w, "told why", Duration::from_secs(30), async || {
        w.d.log()
            .contains(&format!("agent {busy} has not answered message 1"))
    })
    .await;
    assert_eq!(paused(&w, &busy).await, None, "{}", w.d.log());
    // Its turn ends: now it is idle, and paused.
    for status in ["working", "idle"] {
        std::fs::write(session(&w, &busy, ".status"), status).unwrap();
        tokio::time::sleep(Duration::from_millis(1500)).await;
    }
    until(
        &w,
        "paused once it answered",
        Duration::from_secs(30),
        async || paused(&w, &busy).await == Some(PauseReason::Memory),
    )
    .await;
    let _ = std::fs::remove_dir_all(&root);
}

/// Gives agent 0 of paused sandbox `id`'s record, in data directory
/// `data`, a message it took and had not answered when it was paused.
fn unanswered(data: &std::path::Path, id: &AgentId) {
    let f = data
        .join("workspaces")
        .join(format!("{}.json", id.workspace));
    let mut v: serde_json::Value = serde_json::from_slice(&std::fs::read(&f).unwrap()).unwrap();
    v["agents"][0]["inbox"] = serde_json::json!([{
        "id": 19, "text": "summarise the logs", "from": "owner", "queued_ms": 1,
        "delivered_ms": 2, "read_ms": 3, "answer_due": true,
    }]);
    std::fs::write(&f, serde_json::to_vec_pretty(&v).unwrap()).unwrap();
}

/// A sandbox paused for memory while its agent still had a message to
/// answer comes back on its own once pressure is ok and the machine has
/// room for all it may use, oldest pause first, one at a time, and says
/// why; its agent is offered to continue. One paused truly idle stays
/// paused, and nothing flaps between pause and resume.
#[tokio::test]
async fn a_sandbox_paused_for_memory_with_unfinished_work_resumes_once_there_is_room() {
    let root = std::env::temp_dir().join(format!("dine-cgroup-resume-{}", std::process::id()));
    std::fs::create_dir_all(root.join("dine.slice").join(dine::units::SLICE)).unwrap();
    // 4000 MiB for sandboxes; each 256 MiB one may use 768 MiB.
    let mut w = World::start_with(vec![
        ("DINE_IDLE_PAUSE".into(), "off".into()),
        ("DINE_SANDBOX_MEMORY".into(), "256M".into()),
        ("DINE_MEMORY_CAP".into(), "4000M".into()),
        ("DINE_MEMORY_RESERVE".into(), "0M".into()),
        ("DINE_MEMORY_RESUME_CALM".into(), "1s".into()),
        (
            "DINE_CGROUP_ROOT".into(),
            root.to_string_lossy().into_owned(),
        ),
    ]);
    w.add_credential();
    let idle = idle_agent(&w).await;
    let older = idle_agent(&w).await;
    let newer = idle_agent(&w).await;
    let left = idle_agent(&w).await;
    for id in [&idle, &older, &newer, &left] {
        uses(&root, id, 1900);
    }
    for id in [&idle, &older, &newer] {
        until(
            &w,
            "paused for memory",
            Duration::from_secs(60),
            async || paused(&w, id).await == Some(PauseReason::Memory),
        )
        .await;
    }
    assert_eq!(paused(&w, &left).await, None);
    // As one machine was left: two of them were paused with a message unanswered.
    uses(&root, &older, 300);
    uses(&root, &newer, 300);
    uses(&root, &left, 2300);
    // Its program, started again, says starting first.
    std::fs::write(session(&w, &older, ".status"), "starting").unwrap();
    w.d.crash_and_restart_after(|data| {
        unanswered(data, &older);
        unanswered(data, &newer);
    });
    // 2300 + 768 fits under the tight line (3200): the older pause first.
    until(
        &w,
        "the older one resumed",
        Duration::from_secs(60),
        async || w.d.agent(&older).await.0.state == SandboxState::Running,
    )
    .await;
    let log = w.d.log();
    let said = log
        .lines()
        .find(|l| {
            l.contains(&format!(
                "{}: resuming after its memory pause",
                older.workspace
            ))
        })
        .unwrap_or_else(|| panic!("no resume logged\n{log}"));
    assert!(
        said.contains(&format!("agent {older} has not answered message 19")),
        "{said}"
    );
    // It draws itself (working for a moment, then idle): no turn, so the
    // message is still unanswered; it is offered to continue.
    for status in ["working", "idle"] {
        std::fs::write(session(&w, &older, ".status"), status).unwrap();
        tokio::time::sleep(Duration::from_millis(1500)).await;
    }
    until(
        &w,
        "offered to continue",
        Duration::from_secs(30),
        async || w.d.agent(&older).await.1.cut_short.is_some(),
    )
    .await;
    let (ws, a) = w.d.agent(&older).await;
    assert!(!ws.pausable, "{a:?}");
    // 2600 + 768 does not: the newer one waits, and so does the idle one.
    for _ in 0..40 {
        assert_eq!(paused(&w, &newer).await, Some(PauseReason::Memory));
        assert_eq!(paused(&w, &idle).await, Some(PauseReason::Memory));
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    // Room again: the newer one comes back; the idle one stays paused.
    uses(&root, &left, 1000);
    until(
        &w,
        "the newer one resumed",
        Duration::from_secs(60),
        async || w.d.agent(&newer).await.0.state == SandboxState::Running,
    )
    .await;
    for _ in 0..40 {
        assert_eq!(paused(&w, &idle).await, Some(PauseReason::Memory));
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    // Neither flapped: each booted once more, and none was paused again.
    for id in [&older, &newer] {
        assert_eq!(w.d.agent(id).await.0.state, SandboxState::Running);
        let resumes =
            w.d.log()
                .matches(&format!(
                    "{}: resuming after its memory pause",
                    id.workspace
                ))
                .count();
        assert_eq!(resumes, 1, "{}", w.d.log());
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// An agent started again with a message unanswered still owes it after
/// its program draws itself (working for a moment, then idle), even when
/// dined first sees that program at work rather than starting.
#[tokio::test]
async fn a_resumed_agent_that_draws_itself_has_still_not_answered_its_message() {
    let mut w = world("off");
    let id = idle_agent(&w).await;
    let r =
        w.d.request(Request::Stop {
            workspace: id.workspace.clone(),
        })
        .await;
    assert!(matches!(r, Response::Ok), "{r:?}");
    w.d.crash_and_restart_after(|data| unanswered(data, &id));
    std::fs::write(session(&w, &id, ".status"), "working").unwrap();
    let r =
        w.d.request(Request::Start {
            workspace: id.workspace.clone(),
        })
        .await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    until(&w, "running again", Duration::from_secs(60), async || {
        w.d.agent(&id).await.0.state == SandboxState::Running
    })
    .await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    std::fs::write(session(&w, &id, ".status"), "idle").unwrap();
    until(
        &w,
        "offered to continue",
        Duration::from_secs(30),
        async || w.d.agent(&id).await.1.cut_short.is_some(),
    )
    .await;
    let (ws, a) = w.d.agent(&id).await;
    assert!(!ws.pausable, "{a:?}");
}

/// The values of git's credential helper for github.com in sandbox `id`.
fn github_helpers(w: &World, id: &AgentId) -> Vec<String> {
    let cfg = w.guest(id).join("home/dine/.gitconfig");
    let out = std::process::Command::new("git")
        .args(["config", "--file"])
        .arg(&cfg)
        .args(["--get-all", "credential.https://github.com.helper"])
        .output()
        .unwrap();
    String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// A sandbox with a Claude Code agent, granted GitHub with `dine cred
/// grant` (which restarts it), back up with its agent idle.
async fn granted_github() -> (World, AgentId) {
    let w = world("off");
    add_github(&w);
    let id = idle_agent(&w).await;
    let launches = w.launches().len();
    let out =
        w.d.cli(&["cred", "grant", &id.workspace.to_string(), "github"]);
    assert!(out.status.success(), "{out:?}");
    until(
        &w,
        "back after the grant",
        Duration::from_secs(30),
        async || {
            let (ws, a) = w.d.agent(&id).await;
            w.launches().len() > launches
                && ws.state == SandboxState::Running
                && a.status == AgentStatus::Idle
        },
    )
    .await;
    (w, id)
}

/// Stores the GitHub credential (`--cred github`).
fn add_github(w: &World) {
    let mut c = std::process::Command::new(common::BIN)
        .args(["cred", "add", "github", "--preset", "github"])
        .env("DINE_HOME", &w.d.home)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    use std::io::Write;
    c.stdin
        .take()
        .unwrap()
        .write_all(b"placeholder-gh\n")
        .unwrap();
    assert!(c.wait().unwrap().success());
}

/// What `gh auth setup-git` adds to the agent's git config: an empty
/// helper for github.com, then gh's own.
fn gh_setup_git(w: &World, id: &AgentId) {
    use std::io::Write;
    let cfg = w.guest(id).join("home/dine/.gitconfig");
    let mut f = std::fs::OpenOptions::new().append(true).open(&cfg).unwrap();
    f.write_all(b"[credential \"https://github.com\"]\n\thelper = \n\thelper = !/usr/bin/gh auth git-credential\n")
        .unwrap();
}

/// Pauses sandbox `id`, then wakes it with `dine send --now`, which must
/// bring it back running.
async fn pause_and_wake_by_send(w: &World, id: &AgentId) {
    assert_eq!(pause(w, id).await, Response::Ok);
    assert_eq!(vm_status(w, id), "stopped");
    let out = w.d.run(
        &["send", &id.to_string(), "carry on", "--now", "--no-wait"],
        "",
    );
    assert!(out.status.success(), "{out:?}\n{}", w.d.log());
    until(w, "running again", Duration::from_secs(30), async || {
        let (ws, _) = w.d.agent(id).await;
        assert_ne!(ws.state, SandboxState::Failed, "{ws:?}\n{}", w.d.log());
        ws.state == SandboxState::Running && ws.paused.is_none()
    })
    .await;
}

/// A sandbox granted GitHub, whose agent then ran `gh auth setup-git`
/// (which leaves two helpers for github.com), is paused and woken by
/// `dine send --now`: it comes back running, with dine's helper alone.
#[tokio::test]
async fn a_sandbox_granted_github_wakes_from_a_pause_with_one_git_helper() {
    let (w, id) = granted_github().await;
    assert_eq!(github_helpers(&w, &id).len(), 1, "{}", w.d.log());
    gh_setup_git(&w, &id);
    assert_eq!(github_helpers(&w, &id).len(), 3);

    pause_and_wake_by_send(&w, &id).await;
    let helpers = github_helpers(&w, &id);
    assert_eq!(helpers.len(), 1, "{helpers:?}");
    assert!(helpers[0].contains("$GH_TOKEN"), "{helpers:?}");
}

/// Git refusing to set the helper (here a lock file a crashed git left)
/// costs the sandbox its GitHub helper for this start, not the start.
#[tokio::test]
async fn a_git_helper_that_cannot_be_set_does_not_fail_the_wake() {
    let (w, id) = granted_github().await;
    let lock = w.guest(&id).join("home/dine/.gitconfig.lock");
    std::fs::write(&lock, "").unwrap();
    pause_and_wake_by_send(&w, &id).await;
    assert!(
        w.d.log().contains("credential helper for github.com"),
        "{}",
        w.d.log()
    );
}

/// A sandbox created with `--cred github`, whose agent then ran `gh auth
/// setup-git`, has its VM go down with dined (a restart or an update):
/// the dined that comes back starts it again, running, with one helper.
#[tokio::test]
async fn a_sandbox_created_with_github_comes_back_after_dined_restarts_with_its_vm_down() {
    let mut w = world("off");
    add_github(&w);
    let id = w.d.new_agent(&[
        WIDGET,
        PROMPT,
        "--agent",
        "claude",
        "--cred",
        "anthropic",
        "--cred",
        "github",
    ]);
    w.d.wait_started(&id).await;
    assert_eq!(github_helpers(&w, &id).len(), 1, "{}", w.d.log());
    gh_setup_git(&w, &id);
    let status = w
        .msb
        .join("vms")
        .join(id.workspace.sandbox_name())
        .join("status");
    w.d.crash_and_restart_after(|_| std::fs::write(&status, "stopped").unwrap());
    until(&w, "running again", Duration::from_secs(30), async || {
        let (ws, _) = w.d.agent(&id).await;
        assert_ne!(ws.state, SandboxState::Failed, "{ws:?}\n{}", w.d.log());
        ws.state == SandboxState::Running && vm_status(&w, &id) == "running"
    })
    .await;
    let helpers = github_helpers(&w, &id);
    assert_eq!(helpers.len(), 1, "{helpers:?}");
}

/// The messages agent `id` was sent.
async fn messages(w: &World, id: &AgentId) -> Vec<dine_proto::AgentMessage> {
    match w.d.request(Request::Messages { agent: id.clone() }).await {
        Response::Messages { messages } => messages,
        other => panic!("{other:?}"),
    }
}

/// A long message sent with `dine send --now --no-wait` wakes a paused
/// sandbox. Its agent's program starts again and draws itself (working
/// for a moment, which is no turn) before it waits for input: the message
/// is typed in only then, and is read only once the agent's turn starts.
#[tokio::test]
async fn a_message_sent_now_to_a_paused_sandbox_is_typed_once_its_agent_waits_for_input() {
    let w = world("off");
    let id = idle_agent(&w).await;
    assert_eq!(pause(&w, &id).await, Response::Ok);
    std::fs::write(session(&w, &id, ".status"), "starting").unwrap();
    let text = "Review the branch:\n- run the tests\n- fix what fails\n\nThen push it to main.";
    let out =
        w.d.run(&["send", &id.to_string(), text, "--now", "--no-wait"], "");
    assert!(out.status.success(), "{out:?}\n{}", w.d.log());
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("queued"),
        "{out:?}"
    );
    until(&w, "running again", Duration::from_secs(30), async || {
        w.d.agent(&id).await.0.state == SandboxState::Running
    })
    .await;
    let typed = || {
        String::from_utf8_lossy(&std::fs::read(session(&w, &id, ".typed")).unwrap_or_default())
            .into_owned()
    };
    for status in ["starting", "working"] {
        std::fs::write(session(&w, &id, ".status"), status).unwrap();
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert!(
            !typed().contains("Review the branch"),
            "typed while {status}"
        );
        let m = messages(&w, &id).await;
        assert!(
            m[0].delivered_ms.is_none() && m[0].read_ms.is_none(),
            "{m:?}"
        );
    }
    std::fs::write(session(&w, &id, ".status"), "idle").unwrap();
    until(
        &w,
        "typed once it waits",
        Duration::from_secs(30),
        async || typed().contains(text),
    )
    .await;
    until(&w, "delivered", Duration::from_secs(30), async || {
        messages(&w, &id).await[0].delivered_ms.is_some()
    })
    .await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(
        messages(&w, &id).await[0].read_ms,
        None,
        "read before its turn"
    );
    std::fs::write(session(&w, &id, ".status"), "working").unwrap();
    until(
        &w,
        "read once its turn starts",
        Duration::from_secs(30),
        async || messages(&w, &id).await[0].read_ms.is_some(),
    )
    .await;
    assert_eq!(typed().matches(text).count(), 1, "typed more than once");
}

/// The sandboxes a memory refusal offers to pause (`dine pause X Y`).
fn offered(err: &str) -> Vec<String> {
    let Some((_, rest)) = err.split_once("(dine pause ") else {
        return vec![];
    };
    let ids = rest.split(';').next().unwrap_or_default();
    ids.split_whitespace().map(str::to_owned).collect()
}

/// `dine new` refused for memory, and what it said.
fn refused(w: &World) -> String {
    let out = w.d.run(
        &[
            "new",
            WIDGET,
            PROMPT,
            "--agent",
            "claude",
            "--cred",
            "anthropic",
            "--no-attach",
        ],
        "",
    );
    assert!(!out.status.success(), "admitted: {out:?}\n{}", w.d.log());
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(err.contains("cannot back"), "{err}");
    err
}

/// The live case: a machine full, one idle agent clean and one that left a
/// loop watching CI running. A refusal for memory offers to pause only what
/// `dine pause` then pauses: never the one whose left-over work still runs,
/// and that one, once its sandbox has been quiet for the stray time, both
/// in the offer and paused when asked, its left-over work ended and named.
#[tokio::test]
async fn a_memory_refusal_offers_to_pause_only_sandboxes_dine_pause_takes() {
    let w = World::start_with(vec![
        ("DINE_IDLE_PAUSE".into(), "off".into()),
        ("DINE_IDLE_STRAY".into(), "4s".into()),
        ("DINE_WATCHDOG_MS".into(), "500".into()),
        ("FAKE_MSB_METRICS".into(), "1".into()),
        ("DINE_SANDBOX_MEMORY".into(), "512M".into()),
        // Two unmeasured sandboxes of 512 MB, with their VMs' own, fill it.
        ("DINE_MEMORY_CAP".into(), "2048M".into()),
        ("DINE_MEMORY_RESERVE".into(), "0M".into()),
    ]);
    w.add_credential();
    let clean = idle_agent(&w).await;
    let watching = idle_agent(&w).await;
    let cpu = w.guest(&watching).parent().unwrap().join("cpu");
    std::fs::write(&cpu, "35.0").unwrap();
    std::fs::write(
        session(&w, &watching, ".busy"),
        "4242 gh run watch 77 --exit-status\n",
    )
    .unwrap();
    let (clean_ws, watching_ws) = (clean.workspace.to_string(), watching.workspace.to_string());
    until(
        &w,
        "the clean one offered",
        Duration::from_secs(30),
        async || offered(&refused(&w)).contains(&clean_ws),
    )
    .await;
    // Let the watchdog see the left-over loop, then ask again.
    tokio::time::sleep(Duration::from_secs(2)).await;
    let err = refused(&w);
    assert!(!offered(&err).contains(&watching_ws), "{err}");
    match pause(&w, &watching).await {
        Response::Error { message } => assert!(message.contains("gh run watch"), "{message}"),
        other => panic!("paused while its sandbox is busy: {other:?}"),
    }
    // Quiet now: once quiet for the stray time, offered and paused.
    std::fs::write(&cpu, "2.0").unwrap();
    until(
        &w,
        "the quiet one offered",
        Duration::from_secs(30),
        async || offered(&refused(&w)).contains(&watching_ws),
    )
    .await;
    assert_eq!(pause(&w, &watching).await, Response::Ok, "{}", w.d.log());
    assert_eq!(paused(&w, &watching).await, Some(PauseReason::Asked));
    assert!(
        w.d.log().contains("gh run watch 77"),
        "the ended work is named\n{}",
        w.d.log()
    );
}

/// The live case: an agent's turn ended and it left a loop watching CI
/// running, which keeps the sandbox's memory for good. Once the sandbox has
/// been quiet for the stray time it is paused, long before the idle time,
/// the pause records what it stopped, and the agent hears of it with the
/// next message it gets, so it can start again what it still needs.
#[tokio::test]
async fn an_idle_agent_with_only_left_over_work_gives_its_memory_back_and_is_told() {
    let w = World::start_with(vec![
        ("DINE_IDLE_PAUSE".into(), "1h".into()),
        ("DINE_IDLE_STRAY".into(), "3s".into()),
        ("DINE_WATCHDOG_MS".into(), "500".into()),
        ("FAKE_MSB_METRICS".into(), "1".into()),
        ("DINE_SANDBOX_MEMORY".into(), "512M".into()),
        ("DINE_MEMORY_RESERVE".into(), "0M".into()),
    ]);
    w.add_credential();
    let id = idle_agent(&w).await;
    std::fs::write(w.guest(&id).parent().unwrap().join("cpu"), "1.0").unwrap();
    let busy = session(&w, &id, ".busy");
    std::fs::write(&busy, "4242 gh run watch 77 --exit-status\n").unwrap();
    until(
        &w,
        "paused well before the idle time",
        Duration::from_secs(30),
        async || paused(&w, &id).await == Some(PauseReason::Idle),
    )
    .await;
    let (ws, _) = w.d.agent(&id).await;
    let ended = ws.paused.unwrap().ended;
    assert!(
        ended.iter().any(|e| e.contains("gh run watch 77")),
        "{ended:?}"
    );
    // The VM's processes are gone with it.
    let _ = std::fs::remove_file(&busy);
    let out =
        w.d.run(&["send", &id.to_string(), "what next?", "--no-wait"], "");
    assert!(out.status.success(), "{out:?}\n{}", w.d.log());
    let typed = || {
        String::from_utf8_lossy(&std::fs::read(session(&w, &id, ".typed")).unwrap_or_default())
            .into_owned()
    };
    until(
        &w,
        "the message typed",
        Duration::from_secs(30),
        async || typed().contains("what next?"),
    )
    .await;
    let t = typed();
    assert!(
        t.contains("gh run watch 77") && t.find("gh run watch") < t.find("what next?"),
        "told before the message: {t:?}"
    );
    // Told once.
    w.d.run(&["send", &id.to_string(), "and then?", "--no-wait"], "");
    // The agent answers the first: a turn, then idle again.
    std::fs::write(session(&w, &id, ".status"), "working").unwrap();
    until(&w, "working", Duration::from_secs(30), async || {
        w.d.agent(&id).await.1.status == AgentStatus::Working
    })
    .await;
    std::fs::write(session(&w, &id, ".status"), "idle").unwrap();
    until(
        &w,
        "the next one typed",
        Duration::from_secs(30),
        async || typed().contains("and then?"),
    )
    .await;
    assert_eq!(typed().matches("gh run watch 77").count(), 1, "{}", typed());
}

// ISO-F1: a sandbox that hangs its own checkpoint (here its project's
// `.git/HEAD` is a FIFO, so git blocks reading it) holds up nothing: the
// checkpoint is stopped at its deadline and the pause that needed it
// fails, and the idle pause still pauses every other sandbox.
#[tokio::test]
async fn checkpoint_of_a_hanging_guest_times_out() {
    let w = World::start_with(vec![
        ("DINE_IDLE_PAUSE".into(), "2s".into()),
        ("DINE_SANDBOX_MEMORY".into(), "512M".into()),
        ("DINE_MEMORY_RESERVE".into(), "0M".into()),
        ("DINE_CHECKPOINT_STEP_MS".into(), "1500".into()),
    ]);
    w.add_credential();
    let hung = idle_agent(&w).await;
    let project = w.guest(&hung).join("workspace/widget");
    std::fs::remove_file(project.join(".git/HEAD")).unwrap();
    let made = std::process::Command::new("mkfifo")
        .arg(project.join(".git/HEAD"))
        .status()
        .unwrap();
    assert!(made.success());
    let started = Instant::now();
    let r = tokio::time::timeout(Duration::from_secs(30), pause(&w, &hung))
        .await
        .expect("the pause waited on the hung checkpoint for good");
    assert!(
        matches!(&r, Response::Error { message } if message.contains("saving its projects")),
        "{r:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(20));
    // Another sandbox is paused for idleness all the same.
    let other = idle_agent(&w).await;
    until(
        &w,
        "paused the other sandbox",
        Duration::from_secs(40),
        async || paused(&w, &other).await == Some(PauseReason::Idle),
    )
    .await;
    // The stand-in guest's git still waits on the FIFO: HEAD is put back
    // for any later save, and a writer that closes at once ends each git
    // still waiting, so the test leaves no process behind.
    let fifo = project.join(".git/HEAD.fifo");
    std::fs::rename(project.join(".git/HEAD"), &fifo).unwrap();
    std::fs::write(project.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    for _ in 0..20 {
        let mut o = std::fs::OpenOptions::new();
        o.write(true);
        use std::os::unix::fs::OpenOptionsExt;
        o.custom_flags(libc::O_NONBLOCK);
        let _ = o.open(&fifo);
        std::thread::sleep(Duration::from_millis(50));
    }
}
