//! A real dined, with a stand-in `msb` that lists one running sandbox and
//! streams metrics for it, pushes resource use to watchers that ask, and
//! only to them.

use dine::model::Workspace;
use dine::store::Store;
use dine::wire::{read_frame, write_frame};
use dine_proto::{Event, Policy, Request, Response, SandboxState};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};
use tokio::net::UnixStream;

const RUNNING: &str = "aaaa0001";
const STOPPED: &str = "bbbb0002";

struct Dined(Child, PathBuf);

impl Drop for Dined {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        let _ = std::fs::remove_dir_all(&self.1);
    }
}

fn workspace(id: &str, state: SandboxState, memory_mib: u32) -> Workspace {
    Workspace {
        bare: None,
        reads_untrusted: false,
        id: id.parse().unwrap(),
        name: id.into(),
        state,
        detail: None,
        projects: vec![],
        agents: vec![],
        policy: Policy {
            cpus: 2,
            memory_mib,
            disk_mib: Some(20 * 1024),
            ..Policy::default()
        },
        place: Default::default(),
        pending_policy: false,
        recovery: None,
        browser: false,
        chrome: vec![],
        signin: None,
        parent: None,
        owner: None,
        net_addr: None,
        next_agent: 0,
        fresh_vm: false,
        unprepared: vec![],
        unplaced: vec![],
        unresumed: None,
        no_delegate: false,
        new_rules_since: None,
        new_rules_wait: None,
        delegate: 0,
        orchestrator: false,
        oom: None,
        oom_seen: None,
        leftover: None,
        paused: None,
        proofs: vec![],
        grant_notices: vec![],
        granted: Default::default(),
        crashes: vec![],
    }
}

/// msb as dined calls it: `ls` lists the running sandbox, `metrics
/// --follow` reports it using 700 MiB and 1.375 cores, the rest fails.
fn stand_in_msb(dir: &Path) -> PathBuf {
    let line = format!(
        r#"{{"name":"dine-{RUNNING}","state":"running","cpus":2,"timestamp":"2026-11-24T10:00:00+00:00","cpu_percent":137.5,"vcpu_time_ns":1,"memory_bytes":734003200,"memory_available_bytes":null,"memory_host_resident_bytes":null,"memory_limit_bytes":4294967296,"disk_read_bytes":0,"disk_write_bytes":0,"net_rx_bytes":0,"net_tx_bytes":0,"upper_used_bytes":null,"upper_free_bytes":null,"upper_host_allocated_bytes":null,"uptime_secs":1.0}}"#
    );
    let script = format!(
        "#!/bin/sh\ncase \"$1\" in\n  ls) echo '[{{\"name\":\"dine-{RUNNING}\",\"status\":\"running\"}}]' ;;\n  metrics) while :; do echo '{line}'; sleep 1; done ;;\n  *) exit 1 ;;\nesac\n"
    );
    let p = dir.join("msb");
    std::fs::write(&p, script).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p
}

fn start() -> (Dined, PathBuf) {
    let home = prepare();
    let sock = home.join("dined.sock");
    (Dined(launch(&home), home), sock)
}

/// A dined's home with its two sandboxes, not yet started.
fn prepare() -> PathBuf {
    // One home per dined: the tests in this file run side by side.
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let home = std::env::temp_dir().join(format!("dine-usage-watch-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    let data = home.join("data");
    std::fs::create_dir_all(&data).unwrap();
    // Its identity and fleet are written first, so it never waits for a relay.
    let key = iroh::SecretKey::generate();
    let hex: String = key.to_bytes().iter().map(|b| format!("{b:02x}")).collect();
    std::fs::write(data.join("identity"), hex).unwrap();
    let fleet = dine::fleet::Fleet::genesis(&key, "m", "https://relay.example.net", 1);
    std::fs::write(data.join("fleet.json"), serde_json::to_vec(&fleet).unwrap()).unwrap();
    let store = Store::open(data.join("workspaces")).unwrap();
    store
        .save(&workspace(RUNNING, SandboxState::Running, 4096))
        .unwrap();
    store
        .save(&workspace(STOPPED, SandboxState::Stopped, 8192))
        .unwrap();
    home
}

fn launch(home: &Path) -> Child {
    Command::new(env!("CARGO_BIN_EXE_dine"))
        .arg("daemon")
        .env("DINE_HOME", home)
        .env("DINE_GUEST", home.join("no-guest"))
        .env("DINE_BACKEND", "msb")
        .env("DINE_MSB", stand_in_msb(home))
        .env("MSB_HOME", home)
        .env("DINE_RELAY", "https://relay.example.net")
        .spawn()
        .unwrap()
}

async fn connect(sock: &Path) -> UnixStream {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match UnixStream::connect(sock).await {
            Ok(s) => break s,
            Err(_) if Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(50)).await
            }
            Err(e) => panic!("dined did not start: {e}"),
        }
    }
}

async fn request(sock: &Path, r: Request) -> Response {
    let mut s = connect(sock).await;
    write_frame(&mut s, &r).await.unwrap();
    read_frame(&mut s).await.unwrap()
}

async fn watch(sock: &Path, usage: bool) -> UnixStream {
    let mut s = connect(sock).await;
    write_frame(&mut s, &Request::Watch { usage })
        .await
        .unwrap();
    let r: Response = read_frame(&mut s).await.unwrap();
    assert_eq!(r, Response::Ok);
    s
}

#[tokio::test]
async fn a_watcher_that_asks_gets_the_machines_use_and_each_sandboxs() {
    let (_d, sock) = start();
    let mut plain = watch(&sock, false).await;
    let mut s = watch(&sock, true).await;
    let deadline = Instant::now() + Duration::from_secs(20);
    let usage = loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let ev: Event = tokio::time::timeout(left, read_frame(&mut s))
            .await
            .expect("no usage with the sandbox's sample arrived")
            .unwrap();
        if let Event::Usage { usage } = ev
            && usage.sandboxes.first().and_then(|s| s.memory_mib).is_some()
        {
            break usage;
        }
    };
    let ids: Vec<_> = usage
        .sandboxes
        .iter()
        .map(|s| s.workspace.to_string())
        .collect();
    assert_eq!(ids, [RUNNING, STOPPED], "the busy one first");
    let busy = &usage.sandboxes[0];
    assert_eq!((busy.memory_mib, busy.cpu_milli), (Some(700), Some(1375)));
    assert_eq!(busy.memory_limit_mib, Some(4096), "the guest's size now");
    assert_eq!(busy.size.memory_mib, 4096);
    assert_eq!(usage.sandboxes[1].memory_mib, None);
    // Only the running sandbox holds memory (its size and its VM's own
    // 512 MB); both have disks.
    assert_eq!(usage.memory.committed_mib, 4096 + 512);
    assert_eq!(usage.disk.committed_mib, 40 * 1024);
    assert!(usage.memory.host_total_mib > 0 && usage.cpu.cores > 0);
    assert!(usage.disk.total_mib > 0, "statvfs of MSB_HOME");

    // The plain watcher saw only workspace lists all along.
    let quiet = tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let ev: Event = read_frame(&mut plain).await.unwrap();
            assert!(
                matches!(ev, Event::Workspaces { .. }),
                "a plain watcher got {ev:?}"
            );
        }
    })
    .await;
    assert!(quiet.is_err(), "the plain watch stream kept going");
}

#[tokio::test]
async fn every_watch_starts_by_naming_the_build_dined_runs() {
    let (_d, sock) = start();
    // A connect, then a reconnect: each new watch says it again.
    for _ in 0..2 {
        let mut s = watch(&sock, false).await;
        let ev: Event = tokio::time::timeout(Duration::from_secs(10), read_frame(&mut s))
            .await
            .expect("a first event")
            .unwrap();
        let Event::Workspaces { build, .. } = ev else {
            panic!("the first event is the workspace list, got {ev:?}");
        };
        let build = build.expect("the first event names the build");
        assert_eq!(build.web, dine::app::web_bundle());
        assert_eq!(build.build, dine::update::this_build());
    }
}

#[tokio::test]
async fn with_nobody_watching_a_running_sandboxs_vitals_still_fill() {
    let (_d, sock) = start();
    let running: dine_proto::WorkspaceId = RUNNING.parse().unwrap();
    let ask = |workspace: &str| Request::Vitals {
        workspace: workspace.parse().unwrap(),
        from_ms: None,
        to_ms: None,
        max_points: None,
    };
    // No watcher at all: dined samples anyway.
    let deadline = Instant::now() + Duration::from_secs(20);
    let (every_ms, samples) = loop {
        match request(&sock, ask(RUNNING)).await {
            Response::Vitals {
                workspace,
                every_ms,
                samples,
                ooms,
                ..
            } if samples.len() >= 2 => {
                assert_eq!(workspace, running);
                assert!(ooms.is_empty(), "{ooms:?}");
                break (every_ms, samples);
            }
            Response::Vitals { .. } => {}
            r => panic!("not vitals: {r:?}"),
        }
        assert!(
            Instant::now() < deadline,
            "no readings with nobody watching"
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    assert_eq!(every_ms, 3000);
    assert!(
        samples.windows(2).all(|p| p[0].at_ms < p[1].at_ms),
        "oldest first"
    );
    let v = samples.last().unwrap();
    assert_eq!(
        (v.memory_mib, v.memory_limit_mib, v.cpu_milli),
        (Some(700), Some(4096), Some(1380)),
        "kept to a hundredth of a core"
    );
    // A stopped sandbox has none.
    match request(&sock, ask(STOPPED)).await {
        Response::Vitals { samples, .. } => assert!(samples.is_empty(), "{samples:?}"),
        r => panic!("not vitals: {r:?}"),
    }
    // The list carries each running sandbox's latest.
    let Response::Workspaces { workspaces, .. } = request(&sock, Request::List).await else {
        panic!("not a list");
    };
    let of = |id: &str| {
        workspaces
            .iter()
            .find(|w| w.id.to_string() == id)
            .unwrap()
            .vitals
    };
    assert_eq!(of(RUNNING).and_then(|v| v.memory_mib), Some(700));
    assert_eq!(of(STOPPED), None);
    // `dine ls` shows them: used of limit, and cores.
    let ls = Command::new(env!("CARGO_BIN_EXE_dine"))
        .arg("ls")
        .env("DINE_HOME", sock.parent().unwrap())
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&ls.stdout);
    assert!(out.contains("MEM") && out.contains("CPU"), "{out}");
    let row = out.lines().find(|l| l.starts_with(RUNNING)).expect(&out);
    assert!(row.contains("700M/4G") && row.contains("1.38"), "{row}");
    // And `dine api` asks for the window as the app does.
    let api = Command::new(env!("CARGO_BIN_EXE_dine"))
        .args([
            "api",
            &format!(r#"{{"op":"vitals","workspace":"{RUNNING}"}}"#),
        ])
        .env("DINE_HOME", sock.parent().unwrap())
        .output()
        .unwrap();
    let reply: serde_json::Value = serde_json::from_slice(&api.stdout)
        .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&api.stderr)));
    assert_eq!(reply["result"], "vitals", "{reply}");
    assert_eq!(reply["samples"][0]["memory_limit_mib"], 4096, "{reply}");
}

fn vitals(workspace: &str, from_ms: Option<u64>, max_points: Option<u32>) -> Request {
    Request::Vitals {
        workspace: workspace.parse().unwrap(),
        from_ms,
        to_ms: None,
        max_points,
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

#[tokio::test]
async fn vitals_outlive_a_restart_come_back_by_the_minute_and_go_with_the_sandbox() {
    use dine::vitals_file::{FULL, Full, MINUTES, append};
    let home = prepare();
    let vitals_dir = |id: &str| home.join("data/vitals").join(id);
    // Two days ago the running sandbox spent an hour at 1000 MiB and a
    // tenth of a core, but for one reading of 6000 MiB and 3 cores.
    let now_s = (now_ms() / 1000) as u32;
    let start = now_s - 2 * 24 * 3600;
    let start = start - start % 60;
    let old: Vec<Full> = (0..1200)
        .map(|i| Full {
            at_s: start + i * 3,
            memory_mib: Some(if i == 600 { 6000 } else { 1000 }),
            cpu_centi: Some(if i == 600 { 300 } else { 10 }),
        })
        .collect();
    std::fs::create_dir_all(vitals_dir(RUNNING)).unwrap();
    append(&vitals_dir(RUNNING).join(FULL), &old).unwrap();
    std::fs::create_dir_all(vitals_dir(STOPPED)).unwrap();
    append(&vitals_dir(STOPPED).join(FULL), &old[..10]).unwrap();
    let sock = home.join("dined.sock");
    let mut d = Dined(launch(&home), home.clone());

    // At start dined folds readings older than a day into minutes.
    let deadline = Instant::now() + Duration::from_secs(20);
    while !vitals_dir(RUNNING).join(MINUTES).exists() {
        assert!(Instant::now() < deadline, "no compaction at start");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let from = u64::from(start) * 1000;
    let Response::Vitals {
        step_ms,
        samples,
        kept_from_ms,
        ..
    } = request(&sock, vitals(RUNNING, Some(from), Some(1000))).await
    else {
        panic!("not vitals");
    };
    assert!(step_ms >= 60_000, "minutes: {step_ms}");
    assert_eq!(kept_from_ms, Some(from));
    let spike = samples
        .iter()
        .find(|p| p.memory_max_mib == Some(6000))
        .expect("the spike's minute keeps its peak");
    assert_eq!(spike.cpu_max_milli, Some(3000));
    assert!(
        spike.memory_mib.unwrap() < 6000,
        "and its average: {spike:?}"
    );

    // New readings, then a restart: they are still there, and the sandbox
    // started once.
    let deadline = Instant::now() + Duration::from_secs(20);
    let before = loop {
        if let Response::Vitals { samples, .. } = request(&sock, vitals(RUNNING, None, None)).await
            && samples.len() >= 2
        {
            break samples;
        }
        assert!(Instant::now() < deadline, "no readings");
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    let _ = d.0.kill();
    let _ = d.0.wait();
    d.0 = launch(&home);
    let Response::Vitals {
        samples, events, ..
    } = request(&sock, vitals(RUNNING, Some(from), Some(5000))).await
    else {
        panic!("not vitals");
    };
    let last = before.last().unwrap().at_ms;
    assert!(
        samples
            .iter()
            .any(|p| p.at_ms <= last && p.at_ms + 60_000 > last),
        "readings from before the restart"
    );
    let starts = events
        .iter()
        .filter(|e| e.kind == dine_proto::VitalsEventKind::Start)
        .count();
    assert_eq!(starts, 1, "{events:?}");

    // `dine ls --range` and `dine vitals` show the peak.
    let dine = |args: &[&str]| {
        let o = Command::new(env!("CARGO_BIN_EXE_dine"))
            .args(args)
            .env("DINE_HOME", &home)
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stdout).into_owned()
    };
    let ls = dine(&["ls", "--range", "all"]);
    assert!(ls.contains("PEAK") && ls.contains("AVG CPU"), "{ls}");
    let row = ls.lines().find(|l| l.starts_with(RUNNING)).expect(&ls);
    assert!(row.contains("5.9G"), "6000 MiB at its peak: {row}");
    let shown = dine(&["vitals", RUNNING, "--range", "all"]);
    assert!(shown.contains("PEAK") && shown.contains("Start"), "{shown}");
    let json = dine(&["--json", "vitals", RUNNING, "--range", "7d"]);
    let reply: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert!(reply["step_ms"].as_u64().unwrap() >= 60_000, "{reply}");

    // Removing a sandbox deletes its history.
    assert!(vitals_dir(STOPPED).exists());
    let r = request(
        &sock,
        Request::Remove {
            workspace: STOPPED.parse().unwrap(),
            force: false,
        },
    )
    .await;
    assert_eq!(r, Response::Ok);
    assert!(!vitals_dir(STOPPED).exists());
}

/// msb as a live resize finds it: the VM runs with room to grow, its guest
/// reports 3 GB free, and msb keeps reporting the 4 GB it booted with
/// whatever dine sets (as a deployed msb did after `dine set --memory`).
fn stand_in_msb_that_resizes(dir: &Path) -> PathBuf {
    let line = format!(
        r#"{{"name":"dine-{RUNNING}","state":"running","cpus":2,"timestamp":"2026-11-24T10:00:00+00:00","cpu_percent":50.0,"vcpu_time_ns":1,"memory_bytes":1073741824,"memory_available_bytes":3221225472,"memory_host_resident_bytes":null,"memory_limit_bytes":4294967296,"disk_read_bytes":0,"disk_write_bytes":0,"net_rx_bytes":0,"net_tx_bytes":0,"upper_used_bytes":null,"upper_free_bytes":null,"upper_host_allocated_bytes":null,"uptime_secs":1.0}}"#
    );
    let inspect = r#"{"status":"Running","active_config":{"resources":{"max_cpus":8,"max_memory_mib":16384}}}"#;
    let script = format!(
        "#!/bin/sh\ncase \"$1\" in\n  ls) echo '[{{\"name\":\"dine-{RUNNING}\",\"status\":\"running\"}}]' ;;\n  metrics) while :; do echo '{line}'; sleep 1; done ;;\n  inspect) echo '{inspect}' ;;\n  exec) printf 'MemTotal: 4194304 kB\\nMemAvailable: 3145728 kB\\n' ;;\n  modify) echo '{{\"applied\": true}}' ;;\n  *) exit 1 ;;\nesac\n"
    );
    let p = dir.join("msb");
    std::fs::write(&p, script).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p
}

/// A live resize changes the limit everything shows at the next reading:
/// the list (`dine ls`, the app's strip), the history (the dialog) and its
/// resize event; what the sandbox uses is measured against the new size.
#[tokio::test]
async fn a_live_resize_moves_the_limit_at_once_even_when_msb_reports_the_old_one() {
    let home = prepare();
    let sock = home.join("dined.sock");
    let child = Command::new(env!("CARGO_BIN_EXE_dine"))
        .arg("daemon")
        .env("DINE_HOME", &home)
        .env("DINE_GUEST", home.join("no-guest"))
        .env("DINE_BACKEND", "msb")
        .env("DINE_MSB", stand_in_msb_that_resizes(&home))
        .env("MSB_HOME", &home)
        .env("DINE_RELAY", "https://relay.example.net")
        .spawn()
        .unwrap();
    let _d = Dined(child, home.clone());
    let latest = |sock: PathBuf| async move {
        let Response::Workspaces { workspaces, .. } = request(&sock, Request::List).await else {
            panic!("not a list");
        };
        workspaces
            .into_iter()
            .find(|w| w.id.to_string() == RUNNING)
            .unwrap()
            .vitals
    };
    let until = |want: (Option<u32>, Option<u32>)| {
        let sock = sock.clone();
        async move {
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                let v = latest(sock.clone()).await;
                let got = v.map(|v| (v.memory_mib, v.memory_limit_mib));
                if got == Some(want) {
                    return;
                }
                assert!(Instant::now() < deadline, "wanted {want:?}, still {got:?}");
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
        }
    };
    // 4 GB, 3 GB of it free.
    until((Some(1024), Some(4096))).await;
    let resized = request(
        &sock,
        Request::Resize {
            workspace: RUNNING.parse().unwrap(),
            resize: dine_proto::Resize {
                cpus: None,
                memory_mib: Some(4096 + 512),
                disk_mib: None,
            },
        },
    )
    .await;
    assert!(
        matches!(&resized, Response::ResizePlan { plan } if plan.how == dine_proto::ResizeHow::Live),
        "{resized:?}"
    );
    // msb still says 4 GB; the next reading says 4.5 GB, 3 GB of it free.
    let resized_at = now_ms();
    until((Some(1536), Some(4608))).await;
    let ls = Command::new(env!("CARGO_BIN_EXE_dine"))
        .arg("ls")
        .env("DINE_HOME", &home)
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&ls.stdout);
    let row = out.lines().find(|l| l.starts_with(RUNNING)).expect(&out);
    assert!(row.contains("1.5G/4.5G"), "{row}");
    let Response::Vitals {
        samples, events, ..
    } = request(&sock, vitals(RUNNING, None, None)).await
    else {
        panic!("not vitals");
    };
    assert_eq!(samples.last().unwrap().memory_limit_mib, Some(4608));
    assert!(
        events
            .iter()
            .any(|e| e.kind == dine_proto::VitalsEventKind::Resize
                && e.memory_limit_mib == Some(4608)
                && e.at_ms + 1000 >= resized_at),
        "{events:?}"
    );
}

/// msb as on a Mac: the running sandbox's VM holds 1.5 GB of the host's
/// memory (`memory_host_resident_bytes`), its guest says it uses 700 MB.
fn stand_in_msb_on_a_mac(dir: &Path) -> PathBuf {
    let line = format!(
        r#"{{"name":"dine-{RUNNING}","state":"running","cpus":2,"timestamp":"2026-11-24T10:00:00+00:00","cpu_percent":1.0,"vcpu_time_ns":1,"memory_bytes":734003200,"memory_available_bytes":null,"memory_host_resident_bytes":1610612736,"memory_limit_bytes":4294967296,"disk_read_bytes":0,"disk_write_bytes":0,"net_rx_bytes":0,"net_tx_bytes":0,"upper_used_bytes":null,"upper_free_bytes":null,"upper_host_allocated_bytes":null,"uptime_secs":1.0}}"#
    );
    let script = format!(
        "#!/bin/sh\ncase \"$1\" in\n  ls) echo '[{{\"name\":\"dine-{RUNNING}\",\"status\":\"running\"}}]' ;;\n  metrics) while :; do echo '{line}'; sleep 1; done ;;\n  *) exit 1 ;;\nesac\n"
    );
    let p = dir.join("msb");
    std::fs::write(&p, script).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p
}

/// A host with no cgroups (macOS) measures each sandbox from msb's own
/// reading of what its VM holds, as Linux does from the sandbox's cgroup:
/// `dine ls` says what sandboxes use, not 0 MB, and admission counts a
/// measured sandbox at its use plus headroom, not its full size.
#[tokio::test]
async fn a_host_without_cgroups_measures_sandboxes_from_msb() {
    let home = prepare();
    let sock = home.join("dined.sock");
    let no_cgroups = home.join("no-cgroups");
    std::fs::create_dir_all(&no_cgroups).unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_dine"))
        .arg("daemon")
        .env("DINE_HOME", &home)
        .env("DINE_GUEST", home.join("no-guest"))
        .env("DINE_BACKEND", "msb")
        .env("DINE_MSB", stand_in_msb_on_a_mac(&home))
        .env("MSB_HOME", &home)
        .env("DINE_RELAY", "https://relay.example.net")
        .env("DINE_CGROUP_ROOT", &no_cgroups)
        .env("DINE_MEMORY_WARMUP", "0s")
        .spawn()
        .unwrap();
    let _d = Dined(child, home.clone());
    let deadline = Instant::now() + Duration::from_secs(20);
    let m = loop {
        let Response::Workspaces { memory, .. } = request(&sock, Request::List).await else {
            panic!("not a list");
        };
        let m = memory.expect("this machine's memory");
        if m.used_mib > 0 {
            break m;
        }
        assert!(Instant::now() < deadline, "never measured: {m:?}");
        tokio::time::sleep(Duration::from_millis(300)).await;
    };
    assert_eq!(m.used_mib, 1536, "what the VM holds of the host");
    assert_eq!(m.held_mib, dine::memory::reserved(4096 + 512, Some(1536)));
    assert!(m.held_mib < 4096 + 512, "{m:?}");
}
