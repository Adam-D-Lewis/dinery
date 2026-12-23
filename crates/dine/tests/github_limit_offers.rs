//! What a worker may claim for a schedule's run is just what the run is
//! started with; and what is left of a connection while it is removed.

use crate::common;
use crate::control_plane::{as_worker, wait_running};
use crate::github_app_daemon::{installed, vault_of};
use crate::github_limit_attacks::*;
use crate::github_limit_troubles::{first_sandbox, run_now, schedules};
use dine_proto::agents::AgentDef;
use dine_proto::control::GrantProof;
use dine_proto::{Harness, Request, Response};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

fn def(id: &str, machine: &str) -> AgentDef {
    AgentDef {
        id: id.into(),
        name: id.into(),
        credentials: vec![],
        machine: Some(machine.into()),
        builtin: false,
        setup: None,
        ..dine_proto::agents::inbox_triage()
    }
}

async fn until_went(f: &common::fleet::Fleet, value: &str) {
    let ws = first_sandbox(&f.worker.d).await;
    let deadline = Instant::now() + Duration::from_secs(20);
    while !went(&f.worker.msb, value) {
        assert!(
            Instant::now() < deadline,
            "the sandbox was to hold {:?} and never got the value\n{}\n--- control plane ---\n{}",
            ws.policy.credentials,
            f.worker.d.log(),
            f.cp.d.log()
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// A custom agent on a provider's model gets that provider's key, here and
/// when a schedule runs it on a worker.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_custom_agents_run_on_a_worker_gets_its_models_key() {
    let (api, _hub) = hub().await;
    let f = common::fleet::fleet_env(env(&api), |_| {}, |_| {});
    f.cp.add_credential();
    default_on(&f.cp.d, "anthropic").await;
    let d = AgentDef {
        harness: Harness::Preset { id: "pi".into() },
        model: Some("anthropic/claude-sonnet-4-5".into()),
        ..def("tidy", &f.keys[1].to_string())
    };
    let harness = d.harness.clone();
    let r =
        f.cp.d
            .request(Request::AgentDefSave { def: Box::new(d) })
            .await;
    assert_eq!(r, Response::Ok);
    // As the app saves it: with the custom agent's own harness.
    let o = f.cp.d.run(
        &[
            "schedule",
            "add",
            "--custom",
            "tidy",
            "--cron",
            "0 9 * * *",
            "--keep",
            "all",
        ],
        "",
    );
    assert!(o.status.success(), "{o:?}");
    let mut s = schedules(&f.cp.d).await.0.remove(0);
    s.target.harness = harness;
    let id = s.id.clone();
    let r =
        f.cp.d
            .request(Request::ScheduleSave {
                schedule: Box::new(s),
            })
            .await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    f.cp.d.request(Request::ScheduleRunNow { id }).await;
    until_went(&f, "placeholder-test-value").await;
}

/// A custom agent shared with someone who runs it by a schedule of their
/// own, with their own credential of the same name, on a worker.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shared_custom_agents_run_on_a_worker_gets_the_runners_own_key() {
    use dine_proto::profile::{ProfileChange, Role};
    const ANN: &str = "ann@example.com";
    const CAROL: &str = "carol@example.com";
    let (api, _hub) = hub().await;
    let f = common::fleet::fleet_lan_open(env(&api), env(&api));
    f.cp.d.list_owner(ANN);
    let lan = |who: &'static str, r: Request| common::ws::request_as(f.cp.d.lan_addr(), who, r);
    let ok = |r: Response| assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    ok(lan(
        ANN,
        Request::ProfileUpdate {
            change: ProfileChange::SetUser {
                email: CAROL.into(),
                role: Role::Member,
            },
        },
    )
    .await);
    for (who, value) in [(ANN, "ann-own-model-key"), (CAROL, "carol-own-model-key")] {
        ok(lan(
            who,
            Request::CredAdd {
                name: "model".into(),
                env: "ANTHROPIC_API_KEY".into(),
                hosts: vec!["api.anthropic.com".into()],
                value: Some(value.into()),
                headers: vec!["x-api-key".into()],
            },
        )
        .await);
    }
    // On for her new agents, as most are.
    let name = format!("{}model", dine::scope::tag(CAROL));
    ok(lan(CAROL, Request::CredDefault { name, on: true }).await);
    let d = AgentDef {
        harness: Harness::Command { line: "sh".into() },
        model: None,
        credentials: vec![format!("{}model", dine::scope::tag(ANN))],
        shared: vec![dine_proto::share::With {
            who: CAROL.into(),
            edit: false,
        }],
        ..def("digest", &f.keys[1].to_string())
    };
    ok(lan(ANN, Request::AgentDefSave { def: Box::new(d) }).await);
    // Carol's schedule of it, made from one of the CLI's.
    let o = f.cp.d.run(
        &[
            "schedule",
            "add",
            "check",
            "--agent",
            "sh",
            "--no-creds",
            "--cron",
            "0 9 * * *",
            "--keep",
            "all",
        ],
        "",
    );
    assert!(o.status.success(), "{o:?}");
    let mut s = schedules(&f.cp.d).await.0.remove(0);
    s.id = "carols01".into();
    s.owner = None;
    s.target.agent_def = Some("digest".into());
    s.target.credentials = None;
    s.target.harness = Harness::Command { line: "sh".into() };
    let id = s.id.clone();
    // The custom agent, and so the schedule, belong to the worker: the
    // control plane may learn of each a moment after it is saved.
    let soon = async |r: &dyn Fn() -> Request| {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            match lan(CAROL, r()).await {
                Response::Error { message } if Instant::now() < deadline => {
                    tracing::debug!("trying again: {message}");
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
                r => return ok(r),
            }
        }
    };
    soon(&|| Request::ScheduleSave {
        schedule: Box::new(s.clone()),
    })
    .await;
    soon(&|| Request::ScheduleRunNow { id: id.clone() }).await;
    until_went(&f, "carol-own-model-key").await;
    assert!(!went(&f.worker.msb, "ann-own-model-key"));
}

/// The custom agent of a queued run is deleted before the worker took it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_of_a_deleted_custom_agent_offers_a_worker_nothing() {
    let (api, _hub) = hub().await;
    let mut f = common::fleet::fleet_env(env(&api), |_| {}, |_| {});
    let whole = installed(&f.cp.d).await;
    default_on(&f.cp.d, &whole).await;
    let d = def("tidy", &f.keys[1].to_string());
    let r =
        f.cp.d
            .request(Request::AgentDefSave { def: Box::new(d) })
            .await;
    assert_eq!(r, Response::Ok);
    f.worker.d.crash();
    let id = run_now(&f.cp.d, &["--custom", "tidy"]).await;
    let of = || async {
        let all = schedules(&f.cp.d).await.1;
        all.into_iter().find(|r| r.schedule == id).unwrap()
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    while of().await.machine.is_none() {
        assert!(Instant::now() < deadline, "{:?}", of().await);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let r =
        f.cp.d
            .request(Request::AgentDefRemove { id: "tidy".into() })
            .await;
    assert_eq!(r, Response::Ok);
    let run = of().await;
    let mut got = String::new();
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline && !got.contains("ghs_") {
        let r = as_worker(
            &f,
            &Request::CpCredentials {
                names: Some(vec![whole.clone()]),
                workspace: None,
                proofs: vec![GrantProof::Run {
                    run: run.id.clone(),
                }],
                removed: false,
                ask: vec![],
                born: None,
            },
        )
        .await;
        got = serde_json::to_string(&r).unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    let after = of().await;
    f.worker.d.come_back();
    assert!(
        !got.contains("ghs_"),
        "claimed the whole connection; the run: {after:?}"
    );
}

/// In the time GitHub takes to revoke a removed connection's tokens: nothing
/// of it is given to who starts or claims, one installed again works at once
/// and keeps working, and the old tokens go though the asker left.
#[tokio::test]
async fn a_removed_connection_is_gone_at_once_and_a_new_one_is_left_alone() {
    let (api, hub) = hub().await;
    let f = common::fleet::fleet_env(env(&api), |_| {}, |_| {});
    let whole = installed(&f.cp.d).await;
    default_on(&f.cp.d, &whole).await;
    let device = common::device::add(&f).await;
    for r in ["octo-org/web", "octo-org/api"] {
        let (a, _) = start(&f.cp.d, new(&[r], None)).await;
        wait_running(&f.cp.d, &a).await;
        let deadline = Instant::now() + Duration::from_secs(30);
        while !f.cp.d.workspaces().await.is_empty() {
            assert!(Instant::now() < deadline, "{}", f.cp.d.log());
            f.cp.d
                .request(Request::Remove {
                    workspace: a.workspace.clone(),
                    force: true,
                })
                .await;
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    let old = hub.live();
    assert_eq!(old.len(), 3);
    hub.slow_revoke.store(1500, Ordering::SeqCst);
    // Whoever asked hangs up.
    let ask = f.cp.d.request(Request::CredRemove {
        name: whole.clone(),
    });
    let left = tokio::time::timeout(Duration::from_millis(400), ask).await;
    assert!(left.is_err(), "{left:?}");
    assert!(vault_of(&f.cp.d.home).list().unwrap().is_empty());
    let signed = common::device::signed(&device, f.keys[1], &new(&["octo-org/web"], None));
    let text = claim(&f, &signed, &[&whole, PART]).await;
    assert!(!text.contains("ghs_"), "{text}");
    let (a, _) = start(&f.cp.d, new(&["octo-org/web"], None)).await;
    assert!(granted(&f.cp.d, &a).await.is_empty());
    let r =
        f.cp.d
            .request(Request::GithubInstalled {
                installation_id: 42,
            })
            .await;
    assert!(matches!(r, Response::Connected { .. }), "{r:?}");
    default_on(&f.cp.d, &whole).await;
    let (b, notes) = start(&f.cp.d, new(&["octo-org/web"], None)).await;
    assert_eq!(granted(&f.cp.d, &b).await, [PART], "{notes:?}");
    tokio::time::sleep(Duration::from_secs(6)).await;
    let live: Vec<String> = hub.live().into_iter().map(|m| m.token).collect();
    assert!(!old.iter().any(|o| live.contains(&o.token)), "{live:?}");
    let now = vault_of(&f.cp.d.home).list().unwrap();
    assert_eq!(now.len(), 2);
    assert!(now.iter().all(|c| live.contains(&c.value)), "{live:?}");
}

/// Someone runs, on a worker, a schedule whose owner lends one connection:
/// the worker can claim the part of it for the run, and nothing else of
/// either person's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lent_schedules_run_opens_only_what_is_lent() {
    use dine_proto::profile::{ProfileChange, Role};
    const ANN: &str = "ann@example.com";
    const CAROL: &str = "carol@example.com";
    let (api, _hub) = hub().await;
    let mut f = common::fleet::fleet_lan_open(env(&api), env(&api));
    let shared = installed(&f.cp.d).await;
    f.cp.d.list_owner(ANN);
    let addr = f.cp.d.lan_addr();
    let lan = |who: &'static str, r: Request| common::ws::request_as(addr, who, r);
    let ok = |r: Response| assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    let change = ProfileChange::SetUser {
        email: CAROL.into(),
        role: Role::Member,
    };
    ok(lan(ANN, Request::ProfileUpdate { change }).await);
    let hers = match lan(
        ANN,
        Request::GithubInstalled {
            installation_id: 42,
        },
    )
    .await
    {
        Response::Connected { credential } => credential.id.clone(),
        r => panic!("{r:?}"),
    };
    let mut names = vec![shared, hers.clone()];
    for who in [ANN, CAROL] {
        ok(lan(
            who,
            Request::CredAdd {
                name: "model".into(),
                env: "ANTHROPIC_API_KEY".into(),
                hosts: vec!["api.anthropic.com".into()],
                value: Some(format!("key-of-{who}")),
                headers: vec!["x-api-key".into()],
            },
        )
        .await);
        let name = format!("{}model", dine::scope::tag(who));
        ok(lan(
            who,
            Request::CredDefault {
                name: name.clone(),
                on: true,
            },
        )
        .await);
        names.push(name);
    }
    let part = format!("{}{PART}", dine::scope::tag(ANN));
    names.push(part.clone());
    let machine = f.keys[1].to_string();
    let o = f.cp.d.run(
        &[
            "schedule",
            "add",
            "check",
            "--agent",
            "sh",
            "--no-creds",
            "--cron",
            "0 9 * * *",
            "--repo",
            "https://github.com/octo-org/web",
            "--machine",
            &machine,
        ],
        "",
    );
    assert!(o.status.success(), "{o:?}");
    let mut s = schedules(&f.cp.d).await.0.remove(0);
    s.id = "anns0001".into();
    s.owner = None;
    s.target.credentials = Some(vec![hers.clone()]);
    s.shared = vec![dine_proto::share::With {
        who: CAROL.into(),
        edit: false,
    }];
    s.lend_credentials = true;
    let id = s.id.clone();
    ok(lan(
        ANN,
        Request::ScheduleSave {
            schedule: Box::new(s),
        },
    )
    .await);
    f.worker.d.crash();
    ok(lan(CAROL, Request::ScheduleRunNow { id: id.clone() }).await);
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut got = String::new();
    while Instant::now() < deadline && !got.contains("value") {
        let all = lan(CAROL, Request::ScheduleList).await;
        let Response::Schedules { runs, .. } = all else {
            panic!("{all:?}")
        };
        if let Some(run) = runs.into_iter().find(|r| r.schedule == id) {
            let r = as_worker(
                &f,
                &Request::CpCredentials {
                    names: Some(names.clone()),
                    workspace: None,
                    proofs: vec![GrantProof::Run { run: run.id }],
                    removed: false,
                    ask: vec![],
                    born: None,
                },
            )
            .await;
            got = serde_json::to_string(&r).unwrap();
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    f.worker.d.come_back();
    assert_eq!(got.matches("ghs_").count(), 1, "{got}\n{}", f.cp.d.log());
    assert!(got.contains(&part) && !got.contains("key-of-"), "{got}");
}
