//! A restart of a worker's dined, as a self-update makes it, leaves every
//! running sandbox and agent as it was: the deploy gate (`dine
//! deploy-check`) finds nothing disturbed, no agent is launched again, and
//! no sandbox loses a credential.
//!
//! Before, a worker started with an empty list of people (it keeps the
//! control plane's in memory only) and judged at once which sandboxes held
//! "another person's" credential: a sandbox a device started holding the
//! fleet owner's own (`u-...-claude-work`) looked foreign, so the credential
//! was revoked and the sandbox rebuilt. Every update and every rollback
//! restarted those sandboxes, and their agents came back logged out; the
//! deploy gate saw the reboot and put the old build back.

use crate::common;
use common::Dine;
use common::fake::{PROMPT, WIDGET};
use dine_proto::{AgentId, Request, Response};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

const ALICE: &str = "alice@example.com";
const WORK: &str = "sk-ant-oat01-alices-work-value-77c1";
const FLEET: &str = "sk-ant-oat01-fleet-value-1e2b";

fn cli(d: &Dine, args: &[&str], stdin: &str) -> Output {
    let mut c = Command::new(common::BIN)
        .args(args)
        .env("DINE_HOME", &d.home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    c.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
    c.wait_with_output().unwrap()
}

/// `req` sent to the machine `to` of `d` as `ALICE`, through a sign-in
/// gateway with key `gateway`, as the app signed in does.
async fn as_alice(
    gateway: &iroh::SecretKey,
    d: &Dine,
    to: iroh::PublicKey,
    req: &Request,
) -> Response {
    let body = serde_json::to_vec(req).unwrap();
    let mut raw = (body.len() as u32).to_be_bytes().to_vec();
    raw.extend(body);
    let p = dine::authz::Principal::User {
        email: ALICE.into(),
        role: dine_proto::profile::Role::Owner,
    };
    let out = dine::gateway::vouch(raw, &p, gateway, &to.to_string(), None).unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out[4..]).unwrap();
    common::device::send(gateway, d, to, &v).await
}

fn launches(msb: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(msb.join("events"))
        .unwrap_or_default()
        .lines()
        .filter(|l| l.starts_with("launch ") || l.starts_with("stop ") || l.starts_with("start "))
        .map(str::to_owned)
        .collect()
}

async fn wait_running(d: &Dine, id: &AgentId) {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let (w, a) = d.agent(id).await;
        if w.state == dine_proto::SandboxState::Running && a.status == dine_proto::AgentStatus::Idle
        {
            return;
        }
        assert!(Instant::now() < deadline, "{w:?} {a:?}\n{}", d.log());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn a_worker_restart_leaves_sandboxes_holding_the_fleets_and_a_persons_credentials_alone() {
    let mut f = common::fleet::fleet_env(
        vec![("DINE_SANDBOX_MEMORY".into(), "512M".into())],
        |_| {},
        |_| {},
    );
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
    let add = cli(&f.cp.d, &["cred", "add", "claude"], &format!("{FLEET}\n"));
    assert!(add.status.success(), "{add:?}");
    let gateway = common::device::add_gateway(&f).await;
    let r = as_alice(
        &gateway,
        &f.cp.d,
        f.keys[0],
        &Request::CredAdd {
            name: "claude-work".into(),
            env: "CLAUDE_CODE_OAUTH_TOKEN".into(),
            hosts: vec!["api.anthropic.com".into()],
            value: Some(WORK.into()),
            headers: vec![],
        },
    )
    .await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    let own = format!("{}claude-work", dine::scope::tag(ALICE));
    // The worker serves alice once it has the list of people.
    let until = Instant::now() + Duration::from_secs(30);
    while matches!(
        as_alice(&gateway, &f.worker.d, f.keys[1], &Request::List).await,
        Response::Error { .. }
    ) {
        assert!(Instant::now() < until, "{}", f.worker.d.log());
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let new = |cred: &str| Request::New {
        projects: vec![dine_proto::ProjectSource::Git {
            url: WIDGET.into(),
            branch: None,
        }],
        agent: dine_proto::AgentSpec {
            harness: dine_proto::Harness::Claude,
            prompt: Some(PROMPT.into()),
        },
        credentials: Some(vec![cred.into()]),
        files: vec![],
        network: None,
        delegate: 0,
        browser_profiles: vec![],
        bare: None,
        tune: Default::default(),
    };
    let mut ids = Vec::new();
    for cred in [own.as_str(), "claude"] {
        let signed = common::device::signed(&gateway, f.keys[1], &new(cred));
        let r = as_alice_signed(&gateway, &f, signed).await;
        let Response::Created { agent, .. } = r else {
            panic!("{r:?}\n{}", f.worker.d.log())
        };
        ids.push(agent);
    }
    // One a device started (the CLI signed in as one, the orchestrator's
    // `dine new`): no one person's, holding the fleet's one owner's own.
    let device = common::device::add(&f).await;
    let by_device = common::device::new_agent(
        &device,
        &f.worker.d,
        f.keys[1],
        &[WIDGET, PROMPT, "--agent", "claude", "--cred", &own],
    )
    .await;
    ids.push(by_device.clone());
    for id in &ids {
        wait_running(&f.worker.d, id).await;
    }
    let gate = f.worker.d.home.join("gate.json");
    let saved = cli(
        &f.worker.d,
        &["deploy-check", "save", gate.to_str().unwrap()],
        "",
    );
    assert!(saved.status.success(), "{saved:?}\n{}", f.worker.d.log());
    let before = launches(&f.worker.msb);

    // The control plane answers late, as one across the internet does: the
    // worker comes up before it has the list of people.
    let cp = rustix::process::Pid::from_raw(f.cp.d.pid() as i32).unwrap();
    rustix::process::kill_process(cp, rustix::process::Signal::STOP).unwrap();
    f.worker.d.restart();
    tokio::time::sleep(Duration::from_secs(5)).await;
    rustix::process::kill_process(cp, rustix::process::Signal::CONT).unwrap();
    f.write_peers();
    let compared = cli(
        &f.worker.d,
        &["deploy-check", "compare", gate.to_str().unwrap()],
        "",
    );
    // Whatever the restart starts late shows by now.
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert!(
        compared.status.success(),
        "{}\n{:?}\n{}",
        String::from_utf8_lossy(&compared.stderr),
        launches(&f.worker.msb),
        f.worker.d.log()
    );
    assert_eq!(
        launches(&f.worker.msb),
        before,
        "the restart relaunched or rebooted something\n{}",
        f.worker.d.log()
    );
    // Once the worker has the list of people again, the device's sandbox
    // still holds alice's own: hers to lend while she is the one owner.
    let until = Instant::now() + Duration::from_secs(10);
    while Instant::now() < until {
        let (w, _) = f.worker.d.agent(&by_device).await;
        assert_eq!(
            w.policy.credentials,
            std::slice::from_ref(&own),
            "{}",
            f.worker.d.log()
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert_eq!(launches(&f.worker.msb), before, "{}", f.worker.d.log());
}

/// A New signed by the gateway for alice, sent to the worker as the app does.
async fn as_alice_signed(
    gateway: &iroh::SecretKey,
    f: &common::fleet::Fleet,
    signed: serde_json::Value,
) -> Response {
    let raw = serde_json::to_vec(&signed).unwrap();
    let mut framed = (raw.len() as u32).to_be_bytes().to_vec();
    framed.extend(raw);
    let p = dine::authz::Principal::User {
        email: ALICE.into(),
        role: dine_proto::profile::Role::Owner,
    };
    let out = dine::gateway::vouch(framed, &p, gateway, &f.keys[1].to_string(), None).unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out[4..]).unwrap();
    common::device::send(gateway, &f.worker.d, f.keys[1], &v).await
}
