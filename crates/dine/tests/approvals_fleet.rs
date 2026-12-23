//! A credential granted with approval to a sandbox on a worker: the worker
//! never holds it. The sandbox's request goes to the control plane, which
//! keeps it, checks the grant ledger, and sends what the owner approves
//! there. A worker cannot ask for a sandbox the ledger gives no such grant.

use crate::approvals_daemon::{
    SEND, TOKEN, asked_id, connect_send_only_as, fake_gmail, handed, out, sends,
};
use crate::common;
use common::fleet::{Fleet, fleet_env};
use dine_proto::approvals::{Action, Mail, State};
use dine_proto::{PolicyChange, Request, Response};
use std::time::{Duration, Instant};

/// A request to the control plane with the worker's own key.
async fn as_worker(f: &Fleet, req: &Request) -> Response {
    let key = common::machine_key(&f.worker.d.home);
    let ep = dine::net::client_endpoint(key).await.unwrap();
    let mut addr = iroh::EndpointAddr::new(f.keys[0]);
    for p in common::udp_ports(f.cp.d.pid()) {
        addr = addr.with_ip_addr(([127, 0, 0, 1], p).into());
    }
    let conn = ep.connect(addr, dine::net::FLEET_ALPN).await.unwrap();
    let s = dine::net::open_stream(&conn).await.unwrap();
    dine::client::Client::from_stream(s)
        .request(req)
        .await
        .unwrap()
}

async fn running(d: &common::Dine, id: &dine_proto::AgentId) {
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let (ws, _) = d.agent(id).await;
        if ws.state == dine_proto::SandboxState::Running {
            return;
        }
        assert!(Instant::now() < deadline, "{ws:?}\n{}", d.log());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn listed(d: &common::Dine) -> Vec<dine_proto::approvals::Approval> {
    match d.request(Request::ApprovalList).await {
        Response::Approvals { approvals } => approvals,
        other => panic!("{other:?}\n{}", d.log()),
    }
}

#[tokio::test]
async fn a_sandbox_on_a_worker_asks_and_the_control_plane_sends_once_approved() {
    let (gmail, seen) = fake_gmail().await;
    let f = fleet_env(
        vec![
            ("DINE_GMAIL_API".into(), gmail),
            (
                "DINE_TEST_GUEST".into(),
                common::guest_bin().display().to_string(),
            ),
        ],
        |_| {},
        |_| {},
    );
    connect_send_only_as(&f.cp, "alice@example.com");
    let device = common::device::add(&f).await;
    let id = common::device::new_agent(
        &device,
        &f.worker.d,
        f.keys[1],
        &["--agent", common::SHELL, "--no-creds", "hello"],
    )
    .await;
    running(&f.worker.d, &id).await;

    // Granted with approval by the owner's device, through the worker.
    let grant = Request::UpdatePolicy {
        workspace: id.workspace.clone(),
        change: PolicyChange::GrantAsk {
            credential: SEND.into(),
        },
    };
    match common::device::send(
        &device,
        &f.worker.d,
        f.keys[1],
        &common::device::signed(&device, f.keys[1], &grant),
    )
    .await
    {
        Response::Ok => {}
        other => panic!("{other:?}\n--- worker ---\n{}", f.worker.d.log()),
    }
    assert!(!handed(&f.worker, TOKEN), "the worker's msb got the token");

    // The agent asks; the control plane keeps the request.
    let o = f.worker.inside(
        &id,
        &[
            "mail",
            "send",
            "--to",
            "bob@example.com",
            "--subject",
            "From a worker",
            "--no-wait",
            "Hello Bob",
        ],
    );
    assert!(o.status.success(), "{}\n{}", out(&o), f.worker.d.log());
    let asked = asked_id(&o);
    let on_cp = listed(&f.cp.d).await;
    let a = on_cp
        .iter()
        .find(|a| a.id == asked)
        .expect("kept on the control plane");
    assert_eq!(a.workspace, id.workspace);
    assert_eq!(a.state, State::AwaitingApproval);
    assert!(sends(&seen).is_empty());

    // Approved there, sent from there.
    match f
        .cp
        .d
        .request(Request::ApprovalDecide {
            id: asked.clone(),
            approve: true,
        })
        .await
    {
        Response::Approval { .. } => {}
        other => panic!("{other:?}"),
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    let done = loop {
        let a = listed(&f.cp.d)
            .await
            .into_iter()
            .find(|a| a.id == asked)
            .unwrap();
        if a.state.is_final() {
            break a;
        }
        assert!(Instant::now() < deadline, "{a:?}\n{}", f.cp.d.log());
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(done.state, State::Done, "{done:?}\n{}", f.cp.d.log());
    let sent = sends(&seen);
    assert_eq!(sent.len(), 1);
    assert!(
        sent[0].contains(TOKEN),
        "sent with the control plane's token"
    );
    let o = f.worker.inside(&id, &["mail", "show", &asked]);
    assert!(out(&o).contains("done"), "{}", out(&o));

    // A worker cannot ask for a sandbox the ledger gives no such grant,
    // nor read another sandbox's request.
    let forged = Request::CpApprovalAsk {
        workspace: "w0000000".parse().unwrap(),
        born: None,
        action: Action::MailSend(Mail {
            to: vec!["mallory@example.com".into()],
            cc: vec![],
            subject: "x".into(),
            body: "x".into(),
        }),
        credential: Some(SEND.into()),
        agent: None,
        agent_title: "x".into(),
    };
    assert!(matches!(
        as_worker(&f, &forged).await,
        Response::Error { .. }
    ));
    let peek = Request::CpApprovalGet {
        workspace: "w0000000".parse().unwrap(),
        born: None,
        id: asked.clone(),
    };
    assert!(matches!(as_worker(&f, &peek).await, Response::Error { .. }));

    // Revoked: the worker's sandbox can no longer ask, and the ledger no
    // longer gives it the grant, whatever the worker says.
    let born: String = {
        let path = f
            .worker
            .d
            .home
            .join(format!("data/workspaces/{}.json", id.workspace));
        let w: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        w["born"].as_str().expect("a new sandbox's mark").to_owned()
    };
    let revoke = Request::UpdatePolicy {
        workspace: id.workspace.clone(),
        change: PolicyChange::Revoke {
            credential: SEND.into(),
        },
    };
    match common::device::send(
        &device,
        &f.worker.d,
        f.keys[1],
        &common::device::signed(&device, f.keys[1], &revoke),
    )
    .await
    {
        Response::Ok => {}
        other => panic!("{other:?}\n{}", f.worker.d.log()),
    }
    let o = f.worker.inside(
        &id,
        &[
            "mail",
            "send",
            "--to",
            "bob@example.com",
            "--subject",
            "Again",
            "--no-wait",
            "Hi",
        ],
    );
    assert!(!o.status.success(), "{}", out(&o));
    let after = Request::CpApprovalAsk {
        workspace: id.workspace.clone(),
        born: Some(born),
        action: Action::MailSend(Mail {
            to: vec!["bob@example.com".into()],
            cc: vec![],
            subject: "x".into(),
            body: "x".into(),
        }),
        credential: Some(SEND.into()),
        agent: None,
        agent_title: "x".into(),
    };
    assert!(
        matches!(as_worker(&f, &after).await, Response::Error { .. }),
        "the ledger kept the revoked grant"
    );
}

/// A request of a worker's sandbox that is then removed is never done.
#[tokio::test]
async fn a_request_of_a_removed_worker_sandbox_is_never_done() {
    let (gmail, seen) = fake_gmail().await;
    let f = fleet_env(
        vec![
            ("DINE_GMAIL_API".into(), gmail),
            (
                "DINE_TEST_GUEST".into(),
                common::guest_bin().display().to_string(),
            ),
        ],
        |_| {},
        |_| {},
    );
    connect_send_only_as(&f.cp, "alice@example.com");
    let device = common::device::add(&f).await;
    let id = common::device::new_agent(
        &device,
        &f.worker.d,
        f.keys[1],
        &["--agent", common::SHELL, "--no-creds", "hello"],
    )
    .await;
    running(&f.worker.d, &id).await;
    let grant = Request::UpdatePolicy {
        workspace: id.workspace.clone(),
        change: PolicyChange::GrantAsk {
            credential: SEND.into(),
        },
    };
    match common::device::send(
        &device,
        &f.worker.d,
        f.keys[1],
        &common::device::signed(&device, f.keys[1], &grant),
    )
    .await
    {
        Response::Ok => {}
        other => panic!("{other:?}\n{}", f.worker.d.log()),
    }
    let o = f.worker.inside(
        &id,
        &[
            "mail",
            "send",
            "--to",
            "bob@example.com",
            "--subject",
            "Late",
            "--no-wait",
            "Hi",
        ],
    );
    let asked = asked_id(&o);
    let remove = Request::Remove {
        workspace: id.workspace.clone(),
        force: true,
    };
    let r = common::device::send(
        &device,
        &f.worker.d,
        f.keys[1],
        &common::device::signed(&device, f.keys[1], &remove),
    )
    .await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    // The control plane hears of it, then the owner approves.
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let r = f.cp.d.request(Request::GrantLedger).await;
        if !format!("{r:?}").contains(id.workspace.as_str()) || Instant::now() > deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let _ =
        f.cp.d
            .request(Request::ApprovalDecide {
                id: asked.clone(),
                approve: true,
            })
            .await;
    let deadline = Instant::now() + Duration::from_secs(10);
    let a = loop {
        let a = listed(&f.cp.d)
            .await
            .into_iter()
            .find(|a| a.id == asked)
            .unwrap();
        if a.state.is_final() {
            break a;
        }
        assert!(Instant::now() < deadline, "{a:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_ne!(a.state, State::Done, "{a:?}");
    assert!(sends(&seen).is_empty(), "sent for a removed sandbox");
}
