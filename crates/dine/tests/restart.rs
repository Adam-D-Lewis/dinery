//! dined restarts (every deploy restarts it) while sandboxes are being
//! created and while agents work, against the stand-in `msb` of
//! `common::fake`.

use crate::common;
use common::fake::{PROMPT, WIDGET, World};
use std::path::Path;
use std::time::{Duration, Instant};

#[tokio::test]
async fn a_crash_mid_clone_resumes_the_creation_on_restart() {
    let mut w = World::start();
    w.add_credential();
    let id = w.new_held_at("clone");
    w.d.crash_and_restart();
    w.release("clone");
    w.assert_up(&id).await;
}

/// The VM is up but dined died before it set the VM's secrets: an agent
/// there would have every request refused by the secret proxy.
#[tokio::test]
async fn a_crash_before_the_secrets_are_set_boots_the_vm_again_with_them() {
    let mut w = World::start();
    w.add_credential();
    let id = w.new_held_at("modify");
    w.d.crash_and_restart();
    w.release("modify");
    w.assert_up(&id).await;
}

#[tokio::test]
async fn sigterm_mid_creation_exits_promptly_and_the_next_dined_finishes_it() {
    let mut w = World::start();
    w.add_credential();
    let id = w.new_held_at("clone");
    // The clone finishes a moment after SIGTERM: dined lets it end, saves
    // that, and exits without starting the next step.
    std::thread::spawn({
        let hold = w.msb.join("hold-clone");
        move || {
            std::thread::sleep(Duration::from_millis(300));
            let _ = std::fs::remove_file(hold);
        }
    });
    let took = w.d.restart();
    assert!(took < Duration::from_secs(20), "took {took:?} to exit");
    w.assert_up(&id).await;
}

/// What an older dined left behind when it was killed mid-creation: the
/// next one marked it failed, with both projects recorded and nothing
/// cloned. Starting it again finishes the creation: the agent starts with
/// its original prompt, after the clones, in a VM that has its secrets.
#[tokio::test]
async fn starting_a_sandbox_whose_repos_were_never_cloned_clones_them_first() {
    start_what_an_older_dined_left("clone").await;
}

/// The same, killed before the VM got its secrets: starting it must not
/// run the agent where the secret proxy refuses every request.
#[tokio::test]
async fn starting_a_sandbox_whose_vm_never_got_its_secrets_sets_them_first() {
    start_what_an_older_dined_left("modify").await;
}

async fn start_what_an_older_dined_left(step: &str) {
    let mut w = World::start();
    w.add_credential();
    let id = w.new_held_at(step);
    w.d.crash_and_restart_with(|ws| {
        ws["state"] = "failed".into();
        ws["detail"] =
            "dined stopped while this sandbox was being created. Remove it and try again.".into();
        if let Some(o) = ws.as_object_mut() {
            o.retain(|k, _| {
                matches!(
                    k.as_str(),
                    "id" | "name" | "state" | "detail" | "projects" | "agents" | "policy"
                )
            });
        }
        for a in ws["agents"].as_array_mut().unwrap() {
            a.as_object_mut().unwrap().remove("launched");
        }
    });
    w.release(step);
    w.d.cli(&["start", &id.workspace.to_string()]);
    // Claude's resume starts a new session with the prompt when it has none.
    w.assert_up_as(&id, false).await;
}

/// The VM went down with dined while the agent was mid-turn. The next
/// dined boots it, resumes the agent's session, and once the resumed
/// session waits for input, tells it to carry on, so the turn is not
/// left "Interrupted".
#[tokio::test]
async fn an_agent_cut_off_mid_turn_is_shown_cut_short_after_the_restart_and_not_typed_into() {
    let mut w = World::start();
    w.add_credential();
    let id = w.new_held_at("clone");
    w.release("clone");
    w.assert_up(&id).await;
    let vm = w.guest(&id).parent().unwrap().to_path_buf();
    w.d.crash_and_restart_with(|ws| {
        ws["agents"][0]["status"] = serde_json::json!({"state": "working"});
        // The VM died too: stopped, with no sessions left in it.
        std::fs::write(vm.join("status"), "stopped").unwrap();
        for e in std::fs::read_dir(vm.join("fs/run/sessions"))
            .unwrap()
            .flatten()
        {
            std::fs::remove_file(e.path()).unwrap();
        }
    });
    let typed = w
        .guest(&id)
        .join("run/sessions")
        .join(format!("{id}.typed"));
    let deadline = Instant::now() + Duration::from_secs(30);
    let cut = loop {
        if let Some(c) = w.d.agent(&id).await.1.cut_short {
            break c;
        }
        assert!(
            Instant::now() < deadline,
            "never shown cut short: {:?}\n{}",
            w.events(),
            w.d.log()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert!(
        cut.prompt.contains("Continue where you left off"),
        "{cut:?}"
    );
    let text = String::from_utf8_lossy(&std::fs::read(&typed).unwrap_or_default()).into_owned();
    assert_eq!(
        common::keystrokes(&text),
        "",
        "dine typed into the agent on its own"
    );
    let launches = w.launches();
    assert_eq!(launches.len(), 2, "{launches:?}");
    assert!(launches[1].contains("--resume"), "{launches:?}");
}

/// An agent that was idle when its VM went down is resumed and left alone.
#[tokio::test]
async fn an_idle_agent_is_resumed_without_a_message() {
    let mut w = World::start();
    w.add_credential();
    let id = w.new_held_at("clone");
    w.release("clone");
    w.assert_up(&id).await;
    let vm = w.guest(&id).parent().unwrap().to_path_buf();
    w.d.crash_and_restart_with(|ws| {
        ws["agents"][0]["status"] = serde_json::json!({"state": "idle"});
        std::fs::write(vm.join("status"), "stopped").unwrap();
        for e in std::fs::read_dir(vm.join("fs/run/sessions"))
            .unwrap()
            .flatten()
        {
            std::fs::remove_file(e.path()).unwrap();
        }
    });
    let deadline = Instant::now() + Duration::from_secs(30);
    while w.launches().len() < 2 {
        assert!(Instant::now() < deadline, "{:?}", w.events());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    tokio::time::sleep(Duration::from_secs(3)).await;
    let typed = w
        .guest(&id)
        .join("run/sessions")
        .join(format!("{id}.typed"));
    let text = std::fs::read(&typed).unwrap_or_default();
    assert!(
        !String::from_utf8_lossy(&text).contains("Continue where you left off"),
        "an idle agent was sent a message"
    );
}

/// Under systemd, stopping dined.service kills every process in its
/// cgroup unless the unit says otherwise. dined boots each VM in a scope of
/// its own, so a VM never sits in dined's cgroup, whatever the unit says.
#[tokio::test]
async fn under_systemd_vms_boot_outside_dined_s_cgroup() {
    let bin = std::env::temp_dir().join(format!(
        "dine-fake-systemd-{}-{}",
        std::process::id(),
        common::unique()
    ));
    std::fs::create_dir_all(&bin).unwrap();
    let run = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake-systemd-run.sh");
    std::os::unix::fs::symlink(&run, bin.join("systemd-run")).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let w = World::start_with(vec![
        ("PATH".into(), path),
        (
            "INVOCATION_ID".into(),
            "0123456789abcdef0123456789abcdef".into(),
        ),
    ]);
    w.add_credential();
    let id = w.new_held_at("clone");
    w.release("clone");
    w.assert_up(&id).await;
    let events = w.events();
    for (i, e) in events.iter().enumerate() {
        if e.starts_with("restore ") || e.starts_with("start ") || e.starts_with("modify ") {
            assert!(
                i > 0 && events[i - 1].starts_with("scope "),
                "{e} ran in dined's cgroup: {events:?}"
            );
        }
    }
}

/// Files given to a new sandbox are written into it before its agent
/// starts, even when dined restarted before it got to them.
#[tokio::test]
async fn files_for_a_new_sandbox_are_placed_after_a_restart_mid_creation() {
    use data_encoding::BASE64;
    use dine_proto::{AgentSpec, Harness, ProjectSource, Request, Response, files::Attachment};
    use sha2::{Digest, Sha256};
    let mut w = World::start();
    w.add_credential();
    let body = b"col_a,col_b\n1,2\n";
    let sha256: String = Sha256::digest(body)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let up =
        w.d.request(Request::FileUpload {
            sha256: sha256.clone(),
            size: body.len() as u64,
            offset: 0,
            data: BASE64.encode(body),
        })
        .await;
    assert!(matches!(up, Response::Ok), "{up:?}");
    w.hold("clone");
    let created =
        w.d.request(Request::New {
            bare: None,
            projects: vec![ProjectSource::Git {
                url: WIDGET.into(),
                branch: None,
            }],
            agent: AgentSpec {
                harness: Harness::Claude,
                prompt: Some(PROMPT.into()),
            },
            credentials: Some(vec!["anthropic".into()]),
            files: vec![Attachment {
                name: "data.csv".into(),
                sha256,
                size: body.len() as u64,
            }],
            network: None,
            delegate: 0,
            browser_profiles: vec![],
            tune: Default::default(),
        })
        .await;
    let Response::Created { agent: id, .. } = created else {
        panic!("{created:?}");
    };
    let deadline = Instant::now() + Duration::from_secs(30);
    while !w.msb.join("clone-started").exists() {
        assert!(Instant::now() < deadline, "{}", w.d.log());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    w.d.crash_and_restart();
    w.release("clone");
    w.wait_running(&id).await;
    let events = w.events();
    let file = events.iter().position(|e| e.starts_with("file "));
    let launch = events.iter().position(|e| e.starts_with("launch "));
    assert!(
        file.is_some() && file < launch,
        "the file was not placed before the agent started: {events:?}"
    );
    let path = events[file.unwrap()].trim_start_matches("file ");
    assert_eq!(
        std::fs::read(w.guest(&id).join(path.trim_start_matches('/'))).unwrap(),
        body
    );
    assert!(
        events[launch.unwrap()].contains(path),
        "the prompt names the file: {events:?}"
    );
}

/// What `dine ls` lists: each sandbox's state and detail, and what this
/// machine's live sandboxes hold against what it gives them.
async fn listed(w: &World) -> (Vec<dine_proto::WorkspaceInfo>, dine_proto::MachineMemory) {
    match w.d.request(dine_proto::Request::List).await {
        dine_proto::Response::Workspaces {
            workspaces,
            memory: Some(m),
            ..
        } => (workspaces, m),
        other => panic!("{other:?}"),
    }
}

/// Sandboxes whose VMs went down with dined, more of them than the dined
/// that comes back can hold at their full size (none measured yet): the
/// ones that fit start, the others wait instead of failing, nothing is
/// ever held past the machine's limit, and the waiting ones start as
/// soon as memory frees.
#[tokio::test]
async fn sandboxes_dined_cannot_all_start_after_its_restart_wait_for_memory_instead_of_failing() {
    use dine_proto::SandboxState;
    let mut w = World::start_with(vec![
        ("DINE_SANDBOX_MEMORY".into(), "512M".into()),
        ("DINE_MEMORY_RESERVE".into(), "0M".into()),
        ("DINE_IDLE_PAUSE".into(), "off".into()),
    ]);
    w.add_credential();
    let mut ids = Vec::new();
    for _ in 0..3 {
        let id =
            w.d.new_agent(&[WIDGET, PROMPT, "--agent", "claude", "--cred", "anthropic"]);
        w.wait_running(&id).await;
        ids.push(id);
    }
    // Room for two of the three at their full size (1 GiB each).
    w.d.set_env("DINE_MEMORY_CAP", "2600M");
    let vms: Vec<_> = ids
        .iter()
        .map(|id| {
            w.msb
                .join("vms")
                .join(id.workspace.sandbox_name())
                .join("status")
        })
        .collect();
    w.d.crash_and_restart_after(|_| {
        for v in &vms {
            std::fs::write(v, "stopped").unwrap();
        }
    });
    let state = |ws: &[dine_proto::WorkspaceInfo], id: &dine_proto::AgentId| {
        ws.iter().find(|x| x.id == id.workspace).unwrap().clone()
    };
    // Two start; the third waits. None fails, and what is held never
    // passes what the machine gives.
    let deadline = Instant::now() + Duration::from_secs(40);
    let waiting = loop {
        let (ws, m) = listed(&w).await;
        assert!(m.held_mib <= m.available_mib, "{m:?}\n{ws:#?}");
        for id in &ids {
            let x = state(&ws, id);
            assert_ne!(x.state, SandboxState::Failed, "{x:?}\n{}", w.d.log());
        }
        let running: Vec<_> = ids
            .iter()
            .filter(|id| state(&ws, id).state == SandboxState::Running)
            .collect();
        if running.len() == 2 {
            let rest = ids.iter().find(|id| !running.contains(id)).unwrap();
            let x = state(&ws, rest);
            if x.state == SandboxState::Restarting
                && x.detail
                    .as_deref()
                    .is_some_and(|d| d.contains("waiting for memory"))
            {
                break rest.clone();
            }
        }
        assert!(Instant::now() < deadline, "{ws:#?}\n{}", w.d.log());
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    // Still waiting a while later, not failed.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let (ws, _) = listed(&w).await;
    assert_eq!(
        state(&ws, &waiting).state,
        SandboxState::Restarting,
        "{}",
        w.d.log()
    );
    // Memory frees: the waiting one starts.
    let other = ids.iter().find(|id| **id != waiting).unwrap();
    let r =
        w.d.request(dine_proto::Request::Stop {
            workspace: other.workspace.clone(),
        })
        .await;
    assert_eq!(r, dine_proto::Response::Ok);
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        let (ws, m) = listed(&w).await;
        assert!(m.held_mib <= m.available_mib, "{m:?}");
        if state(&ws, &waiting).state == SandboxState::Running {
            break;
        }
        assert!(Instant::now() < deadline, "{ws:#?}\n{}", w.d.log());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// A schedule's time passed while dined was down, so its run starts as
/// dined does, before dined looks over the sandboxes it already had. That
/// look finds the run's new sandbox still being created: it must not create
/// it a second time, whose boot would copy dine-guest over the copy the
/// agent's session already runs ("Text file busy") and fail the run.
#[tokio::test]
async fn a_missed_schedule_run_at_start_is_created_once() {
    use dine_proto::schedule::{Keep, RunStatus, Schedule, Target, When};
    use dine_proto::{Request, Response, SandboxState};
    // Small sandboxes, so both fit on the machine running the test.
    let mut w = World::start_with(vec![("DINE_SANDBOX_MEMORY".into(), "256M".into())]);
    w.add_credential();
    // A running sandbox, so dined asks msb about VMs before its look.
    let first = w.new_held_at("clone");
    w.release("clone");
    w.assert_up(&first).await;
    let me = w.d.machine().await.id;
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3;
    let s = Schedule {
        id: "s1".into(),
        name: "nightly".into(),
        machine: me,
        target: Target {
            repos: vec![],
            harness: dine_proto::Harness::Claude,
            prompt: PROMPT.into(),
            credentials: Some(vec!["anthropic".into()]),
            machine: None,
            size: None,
            keep: Keep::All,
            network: None,
            agent_def: None,
            delegate: 0,
            browser_profiles: vec![],
            bare: None,
            github: None,
        },
        when: When::At { at },
        tz: "UTC".into(),
        paused: false,
        idle_wait_secs: 600,
        created_ms: 0,
        updated_ms: 0,
        deleted: false,
        owner: None,
        overlap: false,
        files: vec![],
        shared: Vec::new(),
        lend_credentials: false,
        auto_nudge: false,
    };
    let saved =
        w.d.request(Request::ScheduleSave {
            schedule: Box::new(s),
        })
        .await;
    assert_eq!(saved, Response::Ok);
    w.d.crash();
    while std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        <= at
    {
        std::thread::sleep(Duration::from_millis(100));
    }
    // dined's first question to msb waits until the run's sandbox is saved.
    w.hold("ls");
    w.d.come_back();
    let records = w.d.home.join("data/workspaces");
    let deadline = Instant::now() + Duration::from_secs(30);
    while std::fs::read_dir(&records).unwrap().count() < 2 {
        assert!(Instant::now() < deadline, "no run began\n{}", w.d.log());
        std::thread::sleep(Duration::from_millis(20));
    }
    w.release("ls");
    let deadline = Instant::now() + Duration::from_secs(60);
    let agent = loop {
        if let Response::Schedules { runs, .. } = w.d.request(Request::ScheduleList).await
            && let Some(r) = runs.iter().find(|r| r.schedule == "s1")
        {
            assert_ne!(
                r.status,
                RunStatus::Failed,
                "{:?}\n{}",
                r.message,
                w.d.log()
            );
            if let Some(a) = &r.agent {
                break a.clone();
            }
        }
        assert!(
            Instant::now() < deadline,
            "the run never started\n{}",
            w.d.log()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    w.wait_running(&agent).await;
    // A second creation would follow the first at once: none does.
    let settle = Instant::now() + Duration::from_secs(3);
    while Instant::now() < settle {
        let (ws, _) = w.d.agent(&agent).await;
        assert_eq!(
            ws.state,
            SandboxState::Running,
            "{:?}\n{}",
            ws.detail,
            w.d.log()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // Each boot copies dine-guest in: once.
    let into = format!(
        "{}:/usr/local/bin/dine-guest",
        agent.workspace.sandbox_name()
    );
    let calls = std::fs::read_to_string(w.msb.join("calls")).unwrap();
    let boots = calls
        .lines()
        .filter(|c| c.starts_with("cp ") && c.contains(&into))
        .count();
    assert_eq!(boots, 1, "{calls}");
}

/// dined died after a new sandbox's agent started and before it marked the
/// sandbox running: the next dined finishes the creation on the running VM,
/// whose agent's session runs dine-guest. Its boot must not write over that
/// file, which fails ("Text file busy").
#[tokio::test]
async fn a_creation_finished_on_a_running_vm_keeps_its_agent_running() {
    let mut w = World::start();
    w.add_credential();
    let id = w.new_held_at("clone");
    w.release("clone");
    w.assert_up(&id).await;
    w.d.crash_and_restart_with(|ws| {
        ws["state"] = "creating".into();
        ws["detail"] = "creating the sandbox".into();
    });
    w.wait_running(&id).await;
    assert_eq!(w.launches().len(), 1, "{:?}", w.events());
}
