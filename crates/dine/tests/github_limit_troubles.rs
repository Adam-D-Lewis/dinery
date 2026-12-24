//! A new agent's GitHub access when something is in the way: GitHub gives
//! no token, a connection is being removed, a run may not have what its
//! schedule names. On workers too, and with the CLI's flags.

use crate::common::{self, fake::World};
use crate::control_plane::{MachineLink, cli_key_on_worker, wait_running};
use crate::github_app_daemon::{installed, vault_of};
use crate::github_limit_attacks::*;
use dine_proto::control::GrantProof;
use dine_proto::schedule::{Run, Schedule};
use dine_proto::{AgentId, Request, Response};
use serde_json::json;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

pub(crate) async fn schedules(d: &common::Dine) -> (Vec<Schedule>, Vec<Run>) {
    match d.request(Request::ScheduleList).await {
        Response::Schedules {
            schedules, runs, ..
        } => (schedules, runs),
        r => panic!("{r:?}"),
    }
}

/// Adds a schedule and runs it now. Returns its id.
pub(crate) async fn run_now(d: &common::Dine, args: &[&str]) -> String {
    let mut all = vec!["schedule", "add", "check", "--name", "n"];
    all.extend(args);
    all.extend(["--keep", "all", "--cron", "0 9 * * *"]);
    let o = d.run(&all, "");
    assert!(o.status.success(), "{o:?}");
    let id = schedules(d).await.0.last().unwrap().id.clone();
    let r = d.request(Request::ScheduleRunNow { id: id.clone() }).await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    id
}

pub(crate) async fn first_sandbox(d: &common::Dine) -> dine_proto::WorkspaceInfo {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(w) = d.workspaces().await.into_iter().next() {
            return w;
        }
        assert!(Instant::now() < deadline, "{}", d.log());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// A custom agent that names no credential, run by a schedule on a worker:
/// the worker can claim nothing of GitHub with that run.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_custom_agents_scheduled_run_opens_nothing_it_does_not_name() {
    let (api, _hub) = hub().await;
    let mut f = common::fleet::fleet_env(env(&api), |_| {}, |_| {});
    let whole = installed(&f.cp.d).await;
    default_on(&f.cp.d, &whole).await;
    let def = dine_proto::agents::AgentDef {
        id: "tidy".into(),
        name: "Tidy".into(),
        credentials: vec![],
        repos: vec!["https://github.com/octo-org/web".into()],
        machine: Some(f.keys[1].to_string()),
        builtin: false,
        ..dine_proto::agents::inbox_triage()
    };
    let r =
        f.cp.d
            .request(Request::AgentDefSave { def: Box::new(def) })
            .await;
    assert_eq!(r, Response::Ok);
    // The worker's own dined is gone: whoever holds its key answers.
    f.worker.d.crash();
    let id = run_now(&f.cp.d, &["--custom", "tidy"]).await;
    let deadline = Instant::now() + Duration::from_secs(20);
    let link = MachineLink::worker(&f).await;
    let mut last = String::new();
    while Instant::now() < deadline {
        let run = schedules(&f.cp.d)
            .await
            .1
            .into_iter()
            .find(|r| r.schedule == id);
        if let Some(run) = run {
            let r = link
                .ask(&Request::CpCredentials {
                    names: Some(vec![whole.clone()]),
                    workspace: None,
                    proofs: vec![GrantProof::Run { run: run.id }],
                    removed: false,
                    ask: vec![],
                    born: None,
                })
                .await;
            last = serde_json::to_string(&r).unwrap();
            if last.contains("ghs_") {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    f.worker.d.come_back();
    assert!(
        !last.contains("ghs_"),
        "the worker got the whole connection for a custom agent that names no credential: {last}"
    );
}

/// A schedule on a repository its default connection does not reach runs
/// without GitHub, and so does one that asks for less of it while GitHub
/// gives no tokens: its owner can read that somewhere.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_that_starts_without_github_says_so() {
    let (api, hub) = hub().await;
    let w = World::start_with(env(&api));
    let whole = installed(&w.d).await;
    default_on(&w.d, &whole).await;
    let id = run_now(
        &w.d,
        &[
            "--repo",
            "https://github.com/stranger/tool",
            "--agent",
            "sh",
        ],
    )
    .await;
    let ws = first_sandbox(&w.d).await;
    assert!(ws.policy.credentials.is_empty(), "{ws:?}");
    let run = schedules(&w.d)
        .await
        .1
        .into_iter()
        .find(|r| r.schedule == id)
        .unwrap();
    let said = format!("{run:?} {ws:?}");
    assert!(
        said.contains("Started without") || w.d.log().contains("Started without"),
        "neither the run, its sandbox nor the log says it: {said}"
    );

    hub.fail_from.store(1, Ordering::SeqCst);
    let repo = "https://github.com/octo-org/web";
    let args = ["--repo", repo, "--agent", "sh", "--github", "read"];
    let id = run_now(&w.d, &args).await;
    let deadline = Instant::now() + Duration::from_secs(60);
    let run = loop {
        let run = schedules(&w.d)
            .await
            .1
            .into_iter()
            .find(|r| r.schedule == id);
        if let Some(run) = run.filter(|r| r.agent.is_some() || r.status.finished()) {
            break run;
        }
        assert!(Instant::now() < deadline, "{}", w.d.log());
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let agent = run.agent.clone().unwrap_or_else(|| panic!("{run:?}"));
    assert!(granted(&w.d, &agent).await.is_empty(), "{run:?}");
    let note = run.note.unwrap_or_default();
    assert!(
        note.starts_with("Started without github-octo-org-app"),
        "{note}"
    );
}

/// GitHub is slow to revoke while a connection is removed: an agent on a
/// worker that has nothing to do with GitHub still starts at once.
#[tokio::test]
async fn a_worker_start_without_github_does_not_wait_for_a_connection_being_removed() {
    let (api, hub) = hub().await;
    let f = common::fleet::fleet_env(env(&api), |_| {}, |_| {});
    let whole = installed(&f.cp.d).await;
    f.cp.add_credential();
    let device = common::device::add(&f).await;
    for r in ["octo-org/web", "octo-org/api"] {
        let (a, _) = start(&f.cp.d, new(&[r], Some(&[&whole]))).await;
        wait_running(&f.cp.d, &a).await;
        f.cp.d
            .request(Request::Remove {
                workspace: a.workspace.clone(),
                force: true,
            })
            .await;
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    while !f.cp.d.workspaces().await.is_empty() {
        assert!(Instant::now() < deadline, "{}", f.cp.d.log());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    hub.slow_revoke.store(4000, Ordering::SeqCst);
    let removal = async {
        let t = Instant::now();
        let r =
            f.cp.d
                .request(Request::CredRemove {
                    name: whole.clone(),
                })
                .await;
        assert_eq!(r, Response::Ok);
        t.elapsed()
    };
    let claimed = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let signed = common::device::signed(&device, f.keys[1], &new(&[], Some(&["anthropic"])));
        let t = Instant::now();
        let text = claim(&f, &signed, &["anthropic"]).await;
        assert!(text.contains("placeholder-test-value"), "{text}");
        t.elapsed()
    };
    let (removed, took) = tokio::join!(removal, claimed);
    assert!(
        took < Duration::from_secs(2),
        "it waited {took:?} for its key, while the removal took {removed:?}"
    );
}

/// Removals, installs, limits, starts here and claims by a worker, all at
/// once: all of them are answered, and no part is left without its source
/// or with a live token wider than it.
#[tokio::test]
async fn removals_and_starts_at_once_neither_hang_nor_leave_a_part() {
    let (api, hub) = hub().await;
    let f = common::fleet::fleet_env(env(&api), |_| {}, |_| {});
    let whole = installed(&f.cp.d).await;
    default_on(&f.cp.d, &whole).await;
    let device = common::device::add(&f).await;
    hub.slow_mint.store(20, Ordering::SeqCst);
    hub.slow_revoke.store(20, Ordering::SeqCst);
    let sets: [&[&str]; 3] = [
        &["octo-org/web"],
        &["octo-org/api"],
        &["octo-org/web", "octo-org/api"],
    ];
    let all = async {
        let starts = async {
            for _ in 0..3 {
                let l = sets.iter().map(|s| f.cp.d.request(new(s, None)));
                for r in futures_join(l.collect()).await {
                    if let Response::Created { agent, .. } = r {
                        f.cp.d
                            .request(Request::Remove {
                                workspace: agent.workspace,
                                force: true,
                            })
                            .await;
                    }
                }
            }
        };
        let claims = async {
            for i in 0..9 {
                let signed = common::device::signed(&device, f.keys[1], &new(sets[i % 3], None));
                claim(&f, &signed, &[&whole, PART]).await;
            }
        };
        let owner = async {
            for i in 0..6 {
                limit(&f.cp.d, &whole, &[["web"], ["api"]][i % 2], "full").await;
                f.cp.d
                    .request(Request::CredRemove {
                        name: whole.clone(),
                    })
                    .await;
                tokio::time::sleep(Duration::from_millis(50)).await;
                f.cp.d
                    .request(Request::GithubInstalled {
                        installation_id: 42,
                    })
                    .await;
                default_on(&f.cp.d, &whole).await;
            }
        };
        tokio::join!(starts, claims, owner);
    };
    let done = tokio::time::timeout(Duration::from_secs(90), all).await;
    assert!(done.is_ok(), "something hangs\n{}", f.cp.d.log());
    let r =
        f.cp.d
            .request(Request::CredRemove {
                name: whole.clone(),
            })
            .await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let left = vault_of(&f.cp.d.home).list().unwrap();
    if r == Response::Ok {
        assert!(
            left.is_empty(),
            "{:?}",
            left.iter().map(|c| &c.name).collect::<Vec<_>>()
        );
        assert!(hub.live().is_empty(), "{:?}", hub.live());
    }
}

/// GitHub is down just after a narrowing: an agent that starts then gets no
/// GitHub (and says so), and once GitHub is back the one that ran before
/// gets a working token again.
#[tokio::test]
async fn a_part_without_a_token_is_given_to_nobody_and_recovers() {
    let (api, hub) = hub().await;
    let w = World::start_with(env(&api));
    let whole = installed(&w.d).await;
    default_on(&w.d, &whole).await;
    let (a, _) = start(&w.d, new(&["octo-org/web", "octo-org/api"], None)).await;
    wait_running(&w.d, &a).await;
    let part = granted(&w.d, &a).await.remove(0);
    hub.fail_from
        .store(hub.n.load(Ordering::SeqCst) + 1, Ordering::SeqCst);
    limit(&w.d, &whole, &["web"], "full").await;
    let value = |n: &str| {
        let l = vault_of(&w.d.home).list().unwrap();
        l.into_iter().find(|c| c.name == n).map(|c| c.value)
    };
    assert_eq!(value(&part).as_deref(), Some("no-token"));
    let (b, notes) = start(&w.d, new(&["octo-org/web"], None)).await;
    let got = granted(&w.d, &b).await;
    assert!(got.is_empty(), "{got:?} {notes:?}");
    assert!(
        notes.iter().any(|n| n.starts_with("Started without")),
        "{notes:?}"
    );
    hub.fail_from.store(0, Ordering::SeqCst);
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if value(&part).is_some_and(|v| went(&w.msb, &v) && v != "no-token") {
            break;
        }
        assert!(Instant::now() < deadline, "{}", w.d.log());
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// A run on a worker while GitHub gives no token still gets all else.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_workers_run_keeps_its_other_credentials_when_github_fails() {
    let (api, hub) = hub().await;
    let f = common::fleet::fleet_env(env(&api), |_| {}, |_| {});
    let whole = installed(&f.cp.d).await;
    default_on(&f.cp.d, &whole).await;
    f.cp.add_credential();
    default_on(&f.cp.d, "anthropic").await;
    hub.fail_from.store(1, Ordering::SeqCst);
    let machine = f.keys[1].to_string();
    run_now(
        &f.cp.d,
        &[
            "--repo",
            "https://github.com/octo-org/web",
            "--agent",
            "sh",
            "--machine",
            &machine,
        ],
    )
    .await;
    let ws = first_sandbox(&f.worker.d).await;
    assert_eq!(ws.policy.credentials, ["anthropic"], "{}", f.worker.d.log());
    let deadline = Instant::now() + Duration::from_secs(20);
    while !went(&f.worker.msb, "placeholder-test-value") {
        assert!(Instant::now() < deadline, "{}", f.worker.d.log());
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// The CLI on a worker, signed in as a device: `--github` is limited there
/// and not refused as too old.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_clis_github_flags_work_on_a_worker() {
    let (api, hub) = hub().await;
    let f = common::fleet::fleet_env(env(&api), |_| {}, |_| {});
    installed(&f.cp.d).await;
    cli_key_on_worker(&f).await;
    let o = f.worker.d.run(
        &[
            "new",
            "https://github.com/octo-org/web",
            "--agent",
            "sh",
            "--github",
            "read",
            "--no-attach",
        ],
        "",
    );
    assert!(o.status.success(), "{o:?}\n{}", f.worker.d.log());
    let id: AgentId = String::from_utf8_lossy(&o.stdout).trim().parse().unwrap();
    assert_eq!(
        granted(&f.worker.d, &id).await,
        ["github-octo-org-web-read"]
    );
    wait_running(&f.worker.d, &id).await;
    let sent: Vec<_> = hub
        .live()
        .into_iter()
        .filter(|m| went(&f.worker.msb, &m.token))
        .map(|m| {
            (
                m.body["repositories"].clone(),
                m.body["permissions"]["contents"].clone(),
            )
        })
        .collect();
    assert_eq!(sent, [(json!(["web"]), json!("read"))]);
}

/// Addresses a clone's origin may have, and some made to mislead.
#[test]
fn a_clones_origin_is_read_as_git_reads_it() {
    let of = dine::projects::github_origin;
    let web = Some("octo-org/web".to_owned());
    for u in [
        "git@github.com:octo-org/web.git",
        "git@GitHub.com:/octo-org/web",
        "github.com:octo-org/web",
        "ssh://git@github.com/octo-org/web.git",
        "ssh://git@github.com:22/octo-org/web.git",
        "ssh://git@ssh.github.com:443/octo-org/web.git",
        "https://x-access-token:ghp_x@github.com/octo-org/web",
        "https://github.com/octo-org/web/",
    ] {
        assert_eq!(of(u), web, "{u}");
    }
    for u in [
        "https://github.com@evil.example/octo-org/web",
        "https://github.com:443@evil.example/octo-org/web",
        "https://evil.example/github.com/octo-org/web",
        "https://github.com.evil.example/octo-org/web",
        "https://github.com:8443/octo-org/web",
        "https://github.com\\@evil.example/octo-org/web",
        "ssh://git@github.com:2222/octo-org/web",
        "git@evil.example:github.com/octo-org/web",
        "/srv/git/github.com/octo-org/web",
        "../octo-org/web",
        "http://github.com/octo-org/web",
        "git@github.com:octo-org/web/../../x",
    ] {
        assert_eq!(of(u), None, "{u}");
    }
}
