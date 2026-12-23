//! dined's schedules against a real dined: what is saved survives a
//! restart, a missed time runs once, each run boots its own sandbox, and
//! schedules saved for an existing workspace become new-sandbox ones.
//! Needs the n0 relays to start dined; run with scripts/e2e.sh.

use crate::common;
use common::Dine;
use dine_proto::schedule::{Keep, Run, RunStatus, Schedule, Target, When};
use dine_proto::{Request, Response};
use std::time::{Duration, Instant};

fn schedule(id: &str, machine: &str, when: When) -> Schedule {
    Schedule {
        id: id.into(),
        name: "nightly".into(),
        machine: machine.into(),
        target: Target {
            repos: vec![],
            harness: dine_proto::Harness::Claude,
            prompt: "run the tests".into(),
            credentials: Some(vec![]),
            machine: None,
            size: None,
            keep: Keep::Delete,
            network: None,
            agent_def: None,
            delegate: 0,
            browser_profiles: vec![],
            bare: None,
            github: None,
        },
        when,
        tz: "Europe/Lisbon".into(),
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
    }
}

async fn list(d: &Dine) -> (Vec<Schedule>, Vec<dine_proto::schedule::Run>) {
    match d.request(Request::ScheduleList).await {
        Response::Schedules {
            schedules, runs, ..
        } => (schedules, runs),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
#[ignore = "starts dined, which needs the relays: run scripts/e2e.sh"]
async fn schedules_persist_pause_and_delete_and_a_missed_time_runs_once_on_start() {
    let mut d = Dine::start();
    let me = d.machine().await.id;
    let cron = When::Cron {
        expr: "0 9 * * 1-5".into(),
    };
    let r = d
        .request(Request::ScheduleSave {
            schedule: Box::new(schedule("s1", &me, cron)),
        })
        .await;
    assert_eq!(r, Response::Ok);
    let (all, _) = list(&d).await;
    assert_eq!(all.len(), 1);
    assert!(all[0].created_ms > 0 && all[0].updated_ms > 0, "{all:?}");

    // Bad ones are refused with the reason.
    let mut bad = schedule(
        "s2",
        &me,
        When::Cron {
            expr: "nope".into(),
        },
    );
    match d
        .request(Request::ScheduleSave {
            schedule: Box::new(bad.clone()),
        })
        .await
    {
        Response::Error { message } => assert!(message.contains("5 fields"), "{message}"),
        other => panic!("{other:?}"),
    }
    bad.when = When::At { at: 1 };
    bad.tz = "Mars/Olympus".into();
    assert!(matches!(
        d.request(Request::ScheduleSave {
            schedule: Box::new(bad),
        })
        .await,
        Response::Error { .. }
    ));

    // Pause and restart: still paused, still there.
    d.request(Request::SchedulePause {
        id: "s1".into(),
        paused: true,
    })
    .await;
    d.crash_and_restart();
    let (all, _) = list(&d).await;
    assert!(all[0].paused);

    // A one-time schedule whose time passed while dined was off runs once on
    // start, in a new empty sandbox.
    let mut s3 = schedule("s3", &me, When::At { at: 1_600_000_000 });
    s3.target.harness = dine_proto::Harness::from_cli("sh -c 'exit 0'");
    d.request(Request::ScheduleSave {
        schedule: Box::new(s3),
    })
    .await;
    d.crash_and_restart();
    let deadline = Instant::now() + Duration::from_secs(30);
    let run = loop {
        let (_, runs) = list(&d).await;
        if let Some(r) = runs
            .iter()
            .find(|r| r.schedule == "s3" && r.status.finished())
        {
            break r.clone();
        }
        assert!(Instant::now() < deadline, "no run: {runs:?}\n{}", d.log());
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    assert_eq!(run.status, RunStatus::Succeeded, "{run:?}\n{}", d.log());
    tokio::time::sleep(Duration::from_secs(12)).await;
    let (_, runs) = list(&d).await;
    assert_eq!(
        runs.iter().filter(|r| r.schedule == "s3").count(),
        1,
        "ran once"
    );

    // Run now queues one more, besides its times.
    d.request(Request::ScheduleRunNow { id: "s3".into() }).await;
    let deadline = Instant::now() + Duration::from_secs(30);
    while list(&d)
        .await
        .1
        .iter()
        .filter(|r| r.schedule == "s3")
        .count()
        < 2
    {
        assert!(Instant::now() < deadline, "no manual run");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    // Delete hides it, and its runs.
    d.request(Request::ScheduleDelete { id: "s3".into() }).await;
    let (all, runs) = list(&d).await;
    assert!(all.iter().all(|s| s.id != "s3"));
    assert!(runs.iter().all(|r| r.schedule != "s3"));
}

fn new_sandbox(id: &str, machine: &str, harness: &str, keep: Keep) -> Schedule {
    let mut s = schedule(id, machine, When::At { at: 1_600_000_000 });
    s.target.harness = dine_proto::Harness::from_cli(harness);
    s.target.keep = keep;
    s
}

async fn finished_run(d: &Dine, schedule: &str, n: usize) -> Run {
    let deadline = Instant::now() + Duration::from_secs(300);
    loop {
        let (_, runs) = list(d).await;
        let done: Vec<&Run> = runs
            .iter()
            .filter(|r| r.schedule == schedule && r.status.finished())
            .collect();
        if done.len() >= n {
            return done
                .iter()
                .max_by_key(|r| r.created_ms)
                .copied()
                .unwrap()
                .clone();
        }
        assert!(Instant::now() < deadline, "no run: {runs:?}\n{}", d.log());
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

#[tokio::test]
#[ignore = "starts dined, which needs the relays: run scripts/e2e.sh"]
async fn a_new_sandbox_run_with_no_machine_that_has_its_credentials_fails_and_says_why() {
    let d = Dine::start();
    let me = d.machine().await.id;
    let mut s = new_sandbox("s1", &me, "claude", Keep::Delete);
    s.target.credentials = Some(vec!["nobody-stores-this".into()]);
    assert_eq!(
        d.request(Request::ScheduleSave {
            schedule: Box::new(s),
        })
        .await,
        Response::Ok
    );
    let run = finished_run(&d, "s1", 1).await;
    assert_eq!(run.status, RunStatus::Failed);
    assert!(
        run.message
            .as_deref()
            .unwrap()
            .contains("nobody-stores-this"),
        "{run:?}"
    );
    assert!(d.workspaces().await.is_empty(), "booted nothing");
}

#[tokio::test]
#[ignore = "boots microVMs: run scripts/e2e.sh"]
async fn each_run_boots_its_own_sandbox_keeps_its_output_and_the_keep_rule_removes_it() {
    let d = Dine::start();
    let me = d.machine().await.id;
    // Deleted when the run finishes; its output stays in the run.
    let echo = "sh -c 'echo scheduled-hello; exit 0'";
    d.request(Request::ScheduleSave {
        schedule: Box::new(new_sandbox("del", &me, echo, Keep::Delete)),
    })
    .await;
    let run = finished_run(&d, "del", 1).await;
    assert_eq!(run.status, RunStatus::Succeeded, "{run:?}\n{}", d.log());
    assert_eq!(
        run.machine.as_deref(),
        Some(me.as_str()),
        "any machine: the only one"
    );
    assert!(
        run.output
            .as_deref()
            .unwrap_or("")
            .contains("scheduled-hello"),
        "{run:?}"
    );
    let ws = run.agent.unwrap().workspace;
    let deadline = Instant::now() + Duration::from_secs(60);
    while d.workspaces().await.iter().any(|w| w.id == ws) {
        assert!(Instant::now() < deadline, "sandbox {ws} not removed");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }

    // Kept: the sandbox stays after the run.
    d.request(Request::ScheduleSave {
        schedule: Box::new(new_sandbox("all", &me, echo, Keep::All)),
    })
    .await;
    let run = finished_run(&d, "all", 1).await;
    assert_eq!(run.status, RunStatus::Succeeded);
    tokio::time::sleep(Duration::from_secs(12)).await;
    let ws = run.agent.unwrap().workspace;
    assert!(d.workspaces().await.iter().any(|w| w.id == ws), "kept");

    // A run that is still going is not overlapped: run now is refused.
    d.request(Request::ScheduleSave {
        schedule: Box::new(new_sandbox("slow", &me, "sh -c 'sleep 600'", Keep::Delete)),
    })
    .await;
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        let (_, runs) = list(&d).await;
        if runs
            .iter()
            .any(|r| r.schedule == "slow" && r.status == RunStatus::Running)
        {
            break;
        }
        assert!(Instant::now() < deadline, "not running: {runs:?}");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    match d
        .request(Request::ScheduleRunNow { id: "slow".into() })
        .await
    {
        Response::Error { message } => assert!(message.contains("still going"), "{message}"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
#[ignore = "boots microVMs and clones from GitHub: run scripts/e2e.sh"]
async fn schedules_saved_for_an_existing_workspace_load_as_new_sandboxes_of_its_repos() {
    let mut d = Dine::start();
    let me = d.machine().await.id;
    let agent = d.new_agent(&[
        "https://github.com/octocat/Hello-World",
        "--agent",
        common::SHELL,
    ]);
    // As a version before this one saved them: one prompted that agent, one
    // started a new agent in its workspace; neither recorded its repos.
    let old = |id: &str, target: String| {
        format!(
            r#"{{"id":"{id}","name":"n","machine":"{me}","target":{target},
            "when":{{"kind":"at","at":4000000000}},"tz":"UTC","paused":false,
            "idle_wait_secs":600,"created_ms":1,"updated_ms":1,"deleted":false,"owner":null}}"#
        )
    };
    let file = format!(
        r#"{{"schedules":[{},{}],"runs":[]}}"#,
        old(
            "prompt",
            format!(r#"{{"kind":"agent","agent":"{agent}","prompt":"list the files"}}"#)
        ),
        old(
            "start",
            format!(
                r#"{{"kind":"new_agent","workspace":"{}","harness":{{"kind":"codex"}},"prompt":"p"}}"#,
                agent.workspace
            )
        ),
    );
    d.crash_and_restart_after(|data| std::fs::write(data.join("schedules.json"), file).unwrap());
    let (all, _) = list(&d).await;
    let target = |id: &str| all.iter().find(|s| s.id == id).unwrap().target.clone();
    let hello = vec!["https://github.com/octocat/Hello-World".to_string()];
    let prompt = target("prompt");
    assert_eq!(prompt.repos, hello);
    assert_eq!(prompt.harness, dine_proto::Harness::from_cli(common::SHELL));
    assert_eq!(prompt.prompt, "list the files");
    assert_eq!(
        (prompt.machine.as_deref(), prompt.keep),
        (Some(me.as_str()), Keep::Delete)
    );
    let start = target("start");
    assert_eq!(start.repos, hello);
    assert_eq!(start.harness, dine_proto::Harness::Codex);
    // Saved in today's form: no old kinds left in the file.
    let saved = std::fs::read_to_string(d.home.join("data/schedules.json")).unwrap();
    assert!(
        !saved.contains(r#""kind":"agent""#) && !saved.contains("new_agent"),
        "{saved}"
    );
    // The workspace is untouched.
    assert!(d.workspaces().await.iter().any(|w| w.id == agent.workspace));
}
