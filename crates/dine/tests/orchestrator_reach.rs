//! What the orchestrator lists, on a real fleet of two dineds (a control
//! plane and a worker): every sandbox its person may see, whoever started
//! it (the CLI on either machine, a device, the app), and never another
//! person's.
//!
//! alice signs in first and so is the fleet's one owner person; bob is a
//! member.

use crate::common;
use common::fleet::{Fleet, fleet_lan_open};
use dine_proto::profile::{ProfileChange, Role};
use dine_proto::{AgentId, AgentSpec, Harness, Request, Response};

const ALICE: &str = "alice@example.com";
const BOB: &str = "bob@example.com";

fn fleet() -> Fleet {
    let guest = common::guest_bin().display().to_string();
    let env = |extra: Vec<(String, String)>| {
        let mut e = vec![
            ("DINE_TEST_GUEST".into(), guest.clone()),
            ("DINE_SANDBOX_MEMORY".into(), "256M".into()),
        ];
        e.extend(extra);
        e
    };
    let f = fleet_lan_open(env(vec![]), env(vec![]));
    f.cp.d.list_owner(ALICE);
    f
}

/// A request from the app of `who`, as the sign-in proxy names them.
async fn as_(f: &Fleet, who: &str, r: Request) -> Response {
    common::ws::request_as(f.cp.d.lan_addr(), who, r).await
}

/// A sandbox `who` starts from the app, on the control plane.
async fn from_app(f: &Fleet, who: &str) -> AgentId {
    let r = as_(
        f,
        who,
        Request::New {
            bare: None,
            projects: vec![],
            agent: AgentSpec {
                harness: Harness::Command {
                    line: common::SHELL.into(),
                },
                prompt: None,
            },
            credentials: Some(vec![]),
            files: vec![],
            network: None,
            delegate: 0,
            browser_profiles: vec![],
            tune: Default::default(),
        },
    )
    .await;
    match r {
        Response::Created { agent, .. } => agent,
        other => panic!("{other:?}\n{}", f.cp.d.log()),
    }
}

/// The sandbox ids `dine ls --json` lists inside `orch`'s sandbox.
fn listed(f: &Fleet, orch: &AgentId) -> Vec<String> {
    let o = f.cp.inside(orch, &["ls", "--json"]);
    assert!(
        o.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&o.stderr),
        f.cp.d.log()
    );
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    v.as_array()
        .unwrap()
        .iter()
        .map(|d| d["id"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn the_orchestrator_lists_every_sandbox_its_person_may_see_on_every_machine() {
    let f = fleet();
    // The first person the proxy names is the owner.
    assert!(matches!(
        as_(&f, ALICE, Request::Me).await,
        Response::Me { .. }
    ));
    let r = as_(
        &f,
        ALICE,
        Request::ProfileUpdate {
            change: ProfileChange::SetUser {
                email: BOB.into(),
                role: Role::Member,
            },
        },
    )
    .await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");

    let cli_here = f.cp.d.new_agent(&["--agent", common::SHELL, "--no-creds"]);
    let cli_there = f
        .worker
        .d
        .new_agent(&["--agent", common::SHELL, "--no-creds"]);
    let device = common::device::new_on_worker(&f, &["--agent", common::SHELL, "--no-creds"]).await;
    let app = from_app(&f, ALICE).await;
    let bobs = from_app(&f, BOB).await;

    let orch = match as_(
        &f,
        ALICE,
        Request::ChatStart {
            harness: Harness::Claude,
            credential: None,
        },
    )
    .await
    {
        Response::Created { agent, .. } => agent,
        other => panic!("{other:?}\n{}", f.cp.d.log()),
    };
    f.cp.wait_running(&orch).await;

    let ls = listed(&f, &orch);
    for (what, id) in [
        ("the CLI on the control plane", &cli_here),
        ("the CLI on the worker", &cli_there),
        ("a device, on the worker", &device),
        ("the app", &app),
    ] {
        assert!(
            ls.contains(&id.workspace.to_string()),
            "the sandbox {what} started is missing from {ls:?}\n--- cp ---\n{}\n--- worker ---\n{}",
            f.cp.d.log(),
            f.worker.d.log()
        );
    }
    assert!(
        !ls.contains(&bobs.workspace.to_string()),
        "bob's sandbox is listed: {ls:?}"
    );
}
