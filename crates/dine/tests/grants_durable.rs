//! A grant is a person's decision and stays until someone revokes it or
//! removes the sandbox (docs/design/grants.md). dined restarting, a
//! worker starting before the list of people reaches it, the control plane
//! moving to the other machine and back into service, and a change to the
//! rules of who may lend what (a second owner joining) leave every grant
//! as it was. Before, each of those could take the owner's own credentials
//! back from their sandboxes, and the agents came back "Not logged in".

use crate::common;
use common::Dine;
use common::fake::PROMPT;
use common::fleet::{Fleet, fleet_with};
use dine_proto::{AgentId, Request, Response};
use std::time::{Duration, Instant};

const ALICE: &str = "alice@example.com";
const BOB: &str = "bob@example.com";
const WORK: &str = "alices-own-claude-value-5e21";

async fn as_person(
    gateway: &iroh::SecretKey,
    d: &Dine,
    to: iroh::PublicKey,
    email: &str,
    req: &Request,
) -> Response {
    let body = serde_json::to_vec(req).unwrap();
    let mut raw = (body.len() as u32).to_be_bytes().to_vec();
    raw.extend(body);
    let p = dine::authz::Principal::User {
        email: email.into(),
        role: dine_proto::profile::Role::Owner,
    };
    let out = dine::gateway::vouch(raw, &p, gateway, &to.to_string(), None).unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out[4..]).unwrap();
    common::device::send(gateway, d, to, &v).await
}

async fn wait_running(d: &Dine, id: &AgentId) {
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let (w, _) = d.agent(id).await;
        if w.state == dine_proto::SandboxState::Running {
            return;
        }
        assert!(Instant::now() < deadline, "{w:?}\n{}", d.log());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Holds for a few seconds that sandbox `agent` on `d` still names
/// exactly `creds`: whatever a start or sync would take back shows by then.
async fn keeps(d: &Dine, agent: &AgentId, creds: &[String], step: &str, logs: impl Fn() -> String) {
    let until = Instant::now() + Duration::from_secs(8);
    while Instant::now() < until {
        let (w, _) = d.agent(agent).await;
        assert_eq!(w.policy.credentials, creds, "after {step}\n{}", logs());
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

fn logs(f: &Fleet) -> String {
    format!(
        "--- worker ---\n{}\n--- control plane ---\n{}",
        f.worker.d.log(),
        f.cp.d.log()
    )
}

#[tokio::test]
async fn a_grant_of_the_owners_own_credential_survives_restarts_handovers_and_rule_changes() {
    let mut f = fleet_with(|_| {}, |_| {});
    let r =
        f.cp.d
            .request(Request::ProfileUpdate {
                change: dine_proto::profile::ProfileChange::SetUser {
                    email: ALICE.into(),
                    role: dine_proto::profile::Role::Owner,
                },
            })
            .await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    let device = common::device::add(&f).await;
    let until = Instant::now() + Duration::from_secs(30);
    while matches!(
        as_person(&device, &f.worker.d, f.keys[1], ALICE, &Request::List).await,
        Response::Error { .. }
    ) {
        assert!(Instant::now() < until, "{}", f.worker.d.log());
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let r = as_person(
        &device,
        &f.cp.d,
        f.keys[0],
        ALICE,
        &Request::CredAdd {
            name: "claude-work".into(),
            env: "ANTHROPIC_API_KEY".into(),
            hosts: vec!["api.anthropic.com".into()],
            value: Some(WORK.into()),
            headers: vec![],
        },
    )
    .await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    let own = format!("{}claude-work", dine::scope::tag(ALICE));
    // A sandbox a device started (the CLI, the orchestrator) with the
    // fleet's one owner's own credential, as on the machine that lost it.
    let agent =
        common::device::new_agent(&device, &f.worker.d, f.keys[1], &["--cred", &own, PROMPT]).await;
    wait_running(&f.worker.d, &agent).await;
    let held = vec![own.clone()];
    keeps(&f.worker.d, &agent, &held, "the start", || logs(&f)).await;

    // The worker restarts while the control plane answers late: it has no
    // list of people until it does.
    let cp = rustix::process::Pid::from_raw(f.cp.d.pid() as i32).unwrap();
    rustix::process::kill_process(cp, rustix::process::Signal::STOP).unwrap();
    f.worker.d.restart();
    keeps(&f.worker.d, &agent, &held, "a worker restart", || logs(&f)).await;
    rustix::process::kill_process(cp, rustix::process::Signal::CONT).unwrap();
    f.write_peers();
    keeps(
        &f.worker.d,
        &agent,
        &held,
        "the people list arriving",
        || logs(&f),
    )
    .await;

    // The control plane restarts.
    f.cp.d.restart();
    f.write_peers();
    keeps(
        &f.worker.d,
        &agent,
        &held,
        "a control plane restart",
        || logs(&f),
    )
    .await;

    // The worker becomes the control plane, and the control plane a worker.
    assert_eq!(
        f.worker.d.request(Request::ControlPlaneSet).await,
        Response::Ok
    );
    assert!(
        f.worker.d.wait_exit(Duration::from_secs(30)),
        "{}",
        logs(&f)
    );
    f.worker.d.come_back();
    f.write_peers();
    assert!(f.cp.d.wait_exit(Duration::from_secs(60)), "{}", logs(&f));
    f.cp.d.come_back();
    f.write_peers();
    keeps(&f.worker.d, &agent, &held, "the handover", || logs(&f)).await;
    f.worker.d.restart();
    f.cp.d.restart();
    f.write_peers();
    keeps(
        &f.worker.d,
        &agent,
        &held,
        "both restarting in their new roles",
        || logs(&f),
    )
    .await;

    // A second owner: devices no longer act for alice, so she could not
    // lend it now. What she lent stays lent.
    let r = f
        .worker
        .d
        .request(Request::ProfileUpdate {
            change: dine_proto::profile::ProfileChange::SetUser {
                email: BOB.into(),
                role: dine_proto::profile::Role::Owner,
            },
        })
        .await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    keeps(&f.worker.d, &agent, &held, "a second owner joining", || {
        logs(&f)
    })
    .await;
    f.worker.d.restart();
    f.write_peers();
    keeps(
        &f.worker.d,
        &agent,
        &held,
        "a restart under the new rules",
        || logs(&f),
    )
    .await;

    // The one way it goes: alice revokes it, once the restarted machine
    // serves her again.
    let until = Instant::now() + Duration::from_secs(30);
    while matches!(
        as_person(&device, &f.worker.d, f.keys[1], ALICE, &Request::List).await,
        Response::Error { .. }
    ) {
        assert!(Instant::now() < until, "{}", logs(&f));
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let r = as_person(
        &device,
        &f.worker.d,
        f.keys[1],
        ALICE,
        &Request::UpdatePolicy {
            workspace: agent.workspace.clone(),
            change: dine_proto::PolicyChange::Revoke {
                credential: own.clone(),
            },
        },
    )
    .await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}\n{}", logs(&f));
    keeps(&f.worker.d, &agent, &[], "the revoke", || logs(&f)).await;
}
