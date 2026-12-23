//! Texts through approval. Vapi, which places calls, sends texts only
//! from inside a call, so texts go through Twilio, connected as a token
//! connector (the account SID and an auth token or API key). It can only
//! be granted with approval: no sandbox ever holds it, not even as a
//! placeholder. An agent's `dine sms` waits for the owner; only an
//! approved text is sent, by dined, from the account's own number.

use crate::approvals_daemon::{asked_id, out};
use crate::common;
use common::fake::World;
use dine_proto::approvals::{Action, State};
use dine_proto::{PolicyChange, Request, Response};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// A made-up account id, written in two parts so it reads as no real one.
const SID: &str = concat!("AC", "0123456789abcdef0123456789abcdef");
const SECRET: &str = "twilio-auth-token-for-tests-5e1f";

/// A stand-in for api.twilio.com: the account, its SMS-capable number and
/// a message's creation, each for the right Basic credentials only.
async fn fake_twilio() -> (String, Arc<Mutex<Vec<String>>>) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let log = seen.clone();
    let basic = format!(
        "authorization: basic {}",
        data_encoding::BASE64.encode(format!("{SID}:{SECRET}").as_bytes())
    )
    .to_ascii_lowercase();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            let (log, basic) = (log.clone(), basic.clone());
            tokio::spawn(async move {
                let mut req = Vec::new();
                let mut buf = vec![0u8; 16384];
                loop {
                    let n = s.read(&mut buf).await.unwrap_or(0);
                    req.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&req).to_string();
                    if let Some((head, rest)) = text.split_once("\r\n\r\n") {
                        let len = head
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length: ")
                                    .map(|v| v.trim().parse::<usize>().unwrap())
                            })
                            .unwrap_or(0);
                        if rest.len() >= len {
                            break;
                        }
                    }
                    if n == 0 {
                        break;
                    }
                }
                let text = String::from_utf8_lossy(&req).to_string();
                log.lock().unwrap().push(text.clone());
                let path = text.split(' ').nth(1).unwrap_or("").to_owned();
                let account = format!("/2010-04-01/Accounts/{SID}");
                let (status, body) = if !text.to_ascii_lowercase().contains(&basic) {
                    (401, r#"{"code":20003,"message":"Authenticate"}"#.to_owned())
                } else if path == format!("{account}.json") {
                    (
                        200,
                        format!(
                            r#"{{"sid":"{SID}","friendly_name":"Example Ltd","status":"active"}}"#
                        ),
                    )
                } else if path.starts_with(&format!("{account}/IncomingPhoneNumbers.json")) {
                    (200, r#"{"incoming_phone_numbers":[{"phone_number":"+15005550006","capabilities":{"sms":true,"voice":true}},{"phone_number":"+15005550009","capabilities":{"sms":false,"voice":true}}]}"#.to_owned())
                } else if path == format!("{account}/Messages.json") {
                    (
                        201,
                        r#"{"sid":"SM0123456789abcdef0123456789abcdef","status":"queued"}"#
                            .to_owned(),
                    )
                } else {
                    (404, r#"{"code":20404,"message":"Not Found"}"#.to_owned())
                };
                let out = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(out.as_bytes()).await;
            });
        }
    });
    (url, seen)
}

fn sent(seen: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
    seen.lock()
        .unwrap()
        .iter()
        .filter(|r| r.starts_with("POST ") && r.contains("/Messages.json "))
        .cloned()
        .collect()
}

#[tokio::test]
async fn a_text_an_agent_asks_for_is_sent_from_the_accounts_number_only_once_approved() {
    let (twilio, seen) = fake_twilio().await;
    let w = World::start_with(vec![
        ("DINE_TWILIO_API".into(), twilio),
        (
            "DINE_TEST_GUEST".into(),
            common::guest_bin().display().to_string(),
        ),
    ]);
    // Credentials Twilio refuses are not kept.
    match w
        .d
        .request(Request::TokenConnect {
            provider: "twilio".into(),
            scope: "send".into(),
            token: format!("{SID}:wrong"),
            label: None,
            tags: vec![],
        })
        .await
    {
        Response::Error { message } => assert!(message.contains("Twilio"), "{message}"),
        other => panic!("{other:?}"),
    }
    let cred = match w
        .d
        .request(Request::TokenConnect {
            provider: "twilio".into(),
            scope: "send".into(),
            token: format!("{SID}:{SECRET}"),
            label: None,
            tags: vec![],
        })
        .await
    {
        Response::Connected { credential } => credential,
        other => panic!("{other:?}\n{}", w.d.log()),
    };
    assert!(
        cred.connection
            .as_ref()
            .unwrap()
            .account
            .contains("Example Ltd"),
        "{cred:?}"
    );

    let id = w.d.new_agent(&["--agent", common::SHELL, "hello"]);
    let deadline = Instant::now() + Duration::from_secs(60);
    while w.d.agent(&id).await.0.state != dine_proto::SandboxState::Running {
        assert!(Instant::now() < deadline, "{}", w.d.log());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // Never a default for new sandboxes, never with a placeholder: only
    // with approval.
    match w
        .d
        .request(Request::CredDefault {
            name: cred.id.clone(),
            on: true,
        })
        .await
    {
        Response::Error { message } => assert!(message.contains("approval"), "{message}"),
        other => panic!("{other:?}"),
    }
    match w
        .d
        .request(Request::UpdatePolicy {
            workspace: id.workspace.clone(),
            change: PolicyChange::Grant {
                credential: cred.id.clone(),
            },
        })
        .await
    {
        Response::Error { message } => assert!(message.contains("--ask"), "{message}"),
        other => panic!("{other:?}"),
    }
    match w
        .d
        .request(Request::UpdatePolicy {
            workspace: id.workspace.clone(),
            change: PolicyChange::GrantAsk {
                credential: cred.id.clone(),
            },
        })
        .await
    {
        Response::Ok => {}
        other => panic!("{other:?}\n{}", w.d.log()),
    }

    let o = w.inside(
        &id,
        &[
            "sms",
            "--to",
            "+44 7700 900123",
            "--no-wait",
            "Running 10 minutes late. Alice",
        ],
    );
    assert!(o.status.success(), "{}\n{}", out(&o), w.d.log());
    let asked = asked_id(&o);
    assert!(sent(&seen).is_empty());
    let Response::Approvals { approvals } = w.d.request(Request::ApprovalList).await else {
        panic!()
    };
    let a = approvals.iter().find(|a| a.id == asked).unwrap();
    let Action::SmsSend(m) = &a.action else {
        panic!("{a:?}")
    };
    assert_eq!(m.to, "+447700900123", "kept in E.164");
    // From the account's number that can send texts, shown before approval.
    assert!(a.account.contains("+15005550006"), "{a:?}");

    match w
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
        let Response::Approvals { approvals } = w.d.request(Request::ApprovalList).await else {
            panic!()
        };
        let a = approvals.into_iter().find(|a| a.id == asked).unwrap();
        if a.state.is_final() {
            break a;
        }
        assert!(Instant::now() < deadline, "{a:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(done.state, State::Done, "{done:?}\n{}", w.d.log());
    let posted = sent(&seen);
    assert_eq!(posted.len(), 1);
    let form: Vec<(String, String)> =
        form_urlencoded::parse(posted[0].split_once("\r\n\r\n").unwrap().1.as_bytes())
            .into_owned()
            .collect();
    assert_eq!(
        form,
        vec![
            ("To".to_owned(), "+447700900123".to_owned()),
            ("From".to_owned(), "+15005550006".to_owned()),
            (
                "Body".to_owned(),
                "Running 10 minutes late. Alice".to_owned()
            ),
        ]
    );

    // A number that is not one is refused before the owner is asked.
    let o = w.inside(&id, &["sms", "--to", "12345", "--no-wait", "hi"]);
    assert!(!o.status.success(), "{}", out(&o));
}
