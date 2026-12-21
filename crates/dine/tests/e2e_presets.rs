//! Agent presets against real sandboxes: status from output alone, the
//! preset list, and on-demand installs that happen inside the guest.

use crate::common;
use common::{Dine, SHELL};
use dine::presets::{self, Install, PRESETS};
use dine_proto::{AgentSpec, AgentStatus, Harness, Request, Response};
use std::time::{Duration, Instant};

#[tokio::test]
#[ignore = "boots real sandboxes: run scripts/e2e.sh"]
async fn a_command_agent_is_working_while_it_prints_and_idle_once_quiet() {
    let d = Dine::start();
    let agent = d.new_agent(&[
        "--agent",
        "sh -c 'for i in 1 2 3 4 5 6 7 8; do echo tick $i; sleep 0.5; done; exec sleep 600'",
    ]);
    let mut seen = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(180);
    while !seen.contains(&AgentStatus::Idle) {
        assert!(Instant::now() < deadline, "statuses: {seen:?}\n{}", d.log());
        let (_, a) = d.agent(&agent).await;
        if seen.last() != Some(&a.status) {
            seen.push(a.status);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let working = seen.iter().position(|s| *s == AgentStatus::Working);
    let idle = seen.iter().position(|s| *s == AgentStatus::Idle);
    assert!(
        working.is_some() && working < idle,
        "working while it prints, then idle: {seen:?}"
    );
    assert!(
        !seen.contains(&AgentStatus::NeedsInput),
        "needs input is never guessed: {seen:?}"
    );
}

#[tokio::test]
#[ignore = "boots real sandboxes: run scripts/e2e.sh"]
async fn presets_lists_every_preset_and_any_command() {
    let d = Dine::start();
    let Response::Presets { presets } = d.request(Request::Presets).await else {
        panic!("no presets reply\n{}", d.log());
    };
    let mut got: Vec<&str> = presets.iter().map(|p| p.id.as_str()).collect();
    let mut want: Vec<&str> = PRESETS.iter().map(|p| p.id).chain(["command"]).collect();
    got.sort();
    want.sort();
    assert_eq!(got, want);
    let ls = d.cli(&["presets"]);
    let text = String::from_utf8_lossy(&ls.stdout);
    for p in PRESETS {
        assert!(text.contains(p.id), "dine presets lists {}: {text}", p.id);
    }
}

/// Pi's checks were all clean. Starting a Pi agent installs it inside the
/// sandbox, as root there, and the program runs.
#[tokio::test]
#[ignore = "boots real sandboxes: run scripts/e2e.sh"]
async fn a_clean_on_demand_preset_installs_inside_the_sandbox_and_runs() {
    let d = Dine::start();
    let shell = d.new_agent(&["--agent", SHELL, "--no-creds"]);
    d.wait_started(&shell).await;
    let add = Request::AddAgent {
        workspace: shell.workspace.clone(),
        agent: AgentSpec {
            harness: Harness::Preset { id: "pi".into() },
            prompt: None,
        },
    };
    let reply = d.request(add).await;
    assert!(
        matches!(reply, Response::Created { .. }),
        "{reply:?}\n{}",
        d.log()
    );
    let mut t = d.attach(&shell).await;
    t.until("ready").await;
    let out = t
        .run("command -v pi; pi --version; ls /opt/dine-presets; cat ~/.pi/agent/mcp.json")
        .await;
    assert!(out.contains("/usr/local/bin/pi"), "{out}");
    assert!(out.contains("1.5.2"), "pi --version: {out}");
    assert!(out.contains("pi-1.5.2.installed"), "{out}");
    assert!(out.contains("http://127.0.0.1:9222"), "{out}");
}

/// Runs every on-demand preset's install script the way dined does, each
/// in a fresh sandbox (together they outgrow one sandbox's disk), then the
/// program's `--version` as the agent user. Prints a line per preset.
#[tokio::test]
#[ignore = "boots real sandboxes: run scripts/e2e.sh"]
async fn every_on_demand_preset_installs_and_runs() {
    let d = Dine::start();
    let mut failed = Vec::new();
    for p in PRESETS {
        let Install::OnDemand { package, .. } = &p.install else {
            continue;
        };
        let shell = d.new_agent(&["--agent", SHELL, "--no-creds"]);
        d.wait_started(&shell).await;
        let sandbox = shell.workspace.sandbox_name();
        let exec = |script: &str| {
            std::process::Command::new("msb")
                .args(["exec", &sandbox, "--", "sh", "-c", script])
                .output()
                .unwrap()
        };
        let started = Instant::now();
        let Some(script) = presets::install_script(p, dine::sandbox::Arch::here()) else {
            continue;
        };
        let install = exec(&script);
        let version = exec(&format!(
            "su dine -c '{} --version' 2>&1 | tail -3; df -h / | tail -1",
            package.bin
        ));
        let out = String::from_utf8_lossy(&version.stdout).replace('\n', " | ");
        println!(
            "{}: install {} in {}s; --version exit {}: {out}",
            p.id,
            install.status,
            started.elapsed().as_secs(),
            version.status
        );
        if !install.status.success() || !out.contains(package.version.split('-').next().unwrap()) {
            println!("  stderr: {}", String::from_utf8_lossy(&install.stderr));
            failed.push(p.id);
        }
        let removed = d
            .request(Request::Remove {
                workspace: shell.workspace.clone(),
                force: false,
            })
            .await;
        assert_eq!(removed, Response::Ok);
    }
    assert!(failed.is_empty(), "failed: {failed:?}");
}
