//! A credential granted with approval (`dine cred grant --ask`): the
//! sandbox never holds it, not even as a placeholder. Its agent asks with
//! `dine mail send`, the owner sees the email in full and approves or
//! declines it, and only an approved one is sent, by dined, exactly as
//! shown. Against a real dined, a fake msb and a stand-in for Gmail's API.

use crate::common;
use common::fake::World;
use dine_proto::approvals::{Action, State};
use dine_proto::{PolicyChange, Request, Response};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

pub(crate) const TOKEN: &str = "ya29.gmail-send-only-3c9e71";
pub(crate) const SEND: &str = "google-alice-gmail-send";

/// A stand-in for gmail.googleapis.com: a send is answered with a message
/// id. Every request is recorded whole.
pub(crate) async fn fake_gmail() -> (String, Arc<Mutex<Vec<String>>>) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let log = seen.clone();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            let log = log.clone();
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
                let (status, body) = if text.starts_with("POST /gmail/v1/users/me/messages/send ") {
                    (200, r#"{"id":"msg-1f2e","threadId":"thr-1f2e"}"#)
                } else {
                    (404, r#"{"error":{"message":"Not Found"}}"#)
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

/// Alice's Google connection that may only send email, as Connect Google
/// keeps it, with an access token that lasts.
fn connect_send_only(w: &World) {
    connect_send_only_as(w, "alice@example.com")
}

pub(crate) fn connect_send_only_as(w: &World, account: &str) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    dine::vault::Vault::on(common::state_db(&w.d.home))
        .add(dine::vault::Credential {
            name: SEND.into(),
            env: "GOOGLE_WORKSPACE_CLI_TOKEN".into(),
            hosts: vec!["gmail.googleapis.com".into(), "www.googleapis.com".into()],
            headers: vec!["Authorization".into()],
            value: TOKEN.into(),
            oauth: Some(dine::oauth::Refresh {
                token_url: "https://oauth2.example/token".into(),
                client_id: "1234-abc.apps.googleusercontent.com".into(),
                client_secret: "client-secret-for-tests".into(),
                refresh_token: "1//refresh-for-tests".into(),
                scopes: vec!["https://www.googleapis.com/auth/gmail.send".into()],
                expires: now + 10 * 3600,
                ..Default::default()
            }),
            connection: Some(dine::vault::Connection {
                provider: "google".into(),
                account: account.into(),
                ..Default::default()
            }),
            ..Default::default()
        })
        .unwrap();
}

async fn running(w: &World, id: &dine_proto::AgentId) {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let (ws, _) = w.d.agent(id).await;
        if ws.state == dine_proto::SandboxState::Running {
            return;
        }
        assert!(Instant::now() < deadline, "{ws:?}\n{}", w.d.log());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Whether the sandbox's msb was ever handed `value` for a secret.
pub(crate) fn handed(w: &World, value: &str) -> bool {
    use sha2::Digest;
    let sha = data_encoding::HEXLOWER.encode(&sha2::Sha256::digest(value.as_bytes()));
    w.events()
        .iter()
        .any(|l| l.starts_with("secret-value ") && l.ends_with(&sha[..16]))
}

async fn approvals(w: &World) -> Vec<dine_proto::approvals::Approval> {
    match w.d.request(Request::ApprovalList).await {
        Response::Approvals { approvals } => approvals,
        other => panic!("{other:?}\n{}", w.d.log()),
    }
}

pub(crate) fn sends(seen: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
    seen.lock()
        .unwrap()
        .iter()
        .filter(|r| r.starts_with("POST /gmail/v1/users/me/messages/send "))
        .cloned()
        .collect()
}

pub(crate) fn out(o: &std::process::Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

/// The id `dine mail send` printed.
pub(crate) fn asked_id(o: &std::process::Output) -> String {
    out(o)
        .lines()
        .find_map(|l| l.strip_prefix("approval id: "))
        .unwrap_or_else(|| panic!("no id in {}", out(o)))
        .trim()
        .to_owned()
}

#[tokio::test]
async fn an_email_an_agent_asks_to_send_goes_only_once_its_owner_approves_it() {
    let (gmail, seen) = fake_gmail().await;
    let w = World::start_with(vec![
        ("DINE_GMAIL_API".into(), gmail),
        (
            "DINE_TEST_GUEST".into(),
            common::guest_bin().display().to_string(),
        ),
    ]);
    connect_send_only(&w);
    let id = w.d.new_agent(&["--agent", common::SHELL, "hello"]);
    running(&w, &id).await;

    // Before any grant, there is nothing to send with.
    let o = w.inside(
        &id,
        &[
            "mail",
            "send",
            "--to",
            "bob@example.com",
            "--subject",
            "Hi",
            "--no-wait",
            "Hello",
        ],
    );
    assert!(!o.status.success(), "{}", out(&o));
    assert!(out(&o).contains("--ask"), "{}", out(&o));

    // 1. Granted with approval: no restart, and nothing of it reaches the
    //    sandbox, not even a placeholder.
    match w
        .d
        .request(Request::UpdatePolicy {
            workspace: id.workspace.clone(),
            change: PolicyChange::GrantAsk {
                credential: SEND.into(),
            },
        })
        .await
    {
        Response::Ok => {}
        other => panic!("{other:?}\n{}", w.d.log()),
    }
    let (ws, _) = w.d.agent(&id).await;
    assert_eq!(ws.state, dine_proto::SandboxState::Running);
    assert!(!handed(&w, TOKEN), "the token reached the sandbox's msb");
    // While granted with approval, it cannot be removed from under the grant.
    match w.d.request(Request::CredRemove { name: SEND.into() }).await {
        Response::Error { message } => assert!(message.contains("granted"), "{message}"),
        other => panic!("{other:?}"),
    }
    // Only a credential that can send email is granted with approval.
    w.add_credential();
    match w
        .d
        .request(Request::UpdatePolicy {
            workspace: id.workspace.clone(),
            change: PolicyChange::GrantAsk {
                credential: "anthropic".into(),
            },
        })
        .await
    {
        Response::Error { message } => assert!(message.contains("email"), "{message}"),
        other => panic!("{other:?}"),
    }
    assert!(
        !w.events()
            .iter()
            .any(|e| e.contains("GOOGLE_WORKSPACE_CLI_TOKEN")),
        "{:?}",
        w.events()
    );

    // 2. The agent asks. Nothing is sent; the owner's bell rings.
    let body = "Hi Bob,\n\nSee you at 7.\n\nAlice";
    let o = w.inside(
        &id,
        &[
            "mail",
            "send",
            "--to",
            "bob@example.com",
            "--cc",
            "carol@example.com",
            "--subject",
            "Dinner on Friday",
            "--no-wait",
            body,
        ],
    );
    assert!(o.status.success(), "{}\n{}", out(&o), w.d.log());
    let first = asked_id(&o);
    assert!(sends(&seen).is_empty(), "sent before approval");
    let list = approvals(&w).await;
    let a = list.iter().find(|a| a.id == first).expect("listed");
    assert_eq!(a.state, State::AwaitingApproval);
    assert_eq!(a.account, "alice@example.com");
    assert_eq!(a.credential, SEND);
    let Action::MailSend(m) = &a.action else {
        panic!("{a:?}")
    };
    assert_eq!(m.to, ["bob@example.com"]);
    assert_eq!(m.cc, ["carol@example.com"]);
    assert_eq!(m.subject, "Dinner on Friday");
    assert_eq!(m.body, body);
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let Response::Inbox { items } = w.d.request(Request::Inbox).await else {
            panic!()
        };
        if let Some(i) = items
            .iter()
            .find(|i| i.notice.id == format!("approval:{first}:ask"))
        {
            assert_eq!(i.notice.link, format!("/approvals/{first}"));
            assert!(i.notice.text.contains("bob@example.com"), "{:?}", i.notice);
            break;
        }
        assert!(Instant::now() < deadline, "no notice: {items:?}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    // 3. Approved: dined sends exactly what was shown, with the token.
    match w
        .d
        .request(Request::ApprovalDecide {
            id: first.clone(),
            approve: true,
        })
        .await
    {
        Response::Approval { approval } => assert_ne!(approval.state, State::AwaitingApproval),
        other => panic!("{other:?}\n{}", w.d.log()),
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    let done = loop {
        let a = approvals(&w)
            .await
            .into_iter()
            .find(|a| a.id == first)
            .unwrap();
        if a.state.is_final() {
            break a;
        }
        assert!(Instant::now() < deadline, "{a:?}\n{}", w.d.log());
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(done.state, State::Done, "{done:?}");
    assert_eq!(done.result.as_deref(), Some("msg-1f2e"));
    assert_eq!(done.decided_by.as_deref(), Some("owner"));
    let sent = sends(&seen);
    assert_eq!(sent.len(), 1);
    assert!(
        sent[0].to_ascii_lowercase().contains(&format!(
            "authorization: bearer {}",
            TOKEN.to_ascii_lowercase()
        )),
        "{}",
        sent[0]
    );
    let json: serde_json::Value =
        serde_json::from_str(sent[0].split_once("\r\n\r\n").unwrap().1).unwrap();
    let raw = data_encoding::BASE64URL_NOPAD
        .decode(
            json["raw"]
                .as_str()
                .unwrap()
                .trim_end_matches('=')
                .as_bytes(),
        )
        .unwrap();
    let raw = String::from_utf8(raw).unwrap();
    let (head, b64) = raw.split_once("\r\n\r\n").unwrap();
    let headers: Vec<&str> = head.split("\r\n").collect();
    assert!(headers.contains(&"To: bob@example.com"), "{head}");
    assert!(headers.contains(&"Cc: carol@example.com"), "{head}");
    assert!(
        !head.to_ascii_lowercase().contains("bcc"),
        "nothing but what was shown: {head}"
    );
    let subject = headers
        .iter()
        .find_map(|h| h.strip_prefix("Subject: =?UTF-8?B?"))
        .and_then(|s| s.strip_suffix("?="))
        .unwrap();
    assert_eq!(
        data_encoding::BASE64.decode(subject.as_bytes()).unwrap(),
        b"Dinner on Friday"
    );
    let text: String = b64.split("\r\n").collect();
    assert_eq!(
        data_encoding::BASE64.decode(text.as_bytes()).unwrap(),
        body.as_bytes()
    );
    let o = w.inside(&id, &["mail", "show", &first]);
    assert!(out(&o).contains("done"), "{}", out(&o));

    // 4. A second approval does nothing; a declined email is never sent.
    let again =
        w.d.request(Request::ApprovalDecide {
            id: first.clone(),
            approve: true,
        })
        .await;
    assert!(matches!(again, Response::Error { .. }), "{again:?}");
    let o = w.inside(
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
    let second = asked_id(&o);
    match w
        .d
        .request(Request::ApprovalDecide {
            id: second.clone(),
            approve: false,
        })
        .await
    {
        Response::Approval { approval } => assert_eq!(approval.state, State::Declined),
        other => panic!("{other:?}"),
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(sends(&seen).len(), 1, "a declined email was sent");

    // 5. Revoked: the agent can no longer ask, and an approval given
    //    after the revoke sends nothing.
    let o = w.inside(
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
    let third = asked_id(&o);
    match w
        .d
        .request(Request::UpdatePolicy {
            workspace: id.workspace.clone(),
            change: PolicyChange::Revoke {
                credential: SEND.into(),
            },
        })
        .await
    {
        Response::Ok => {}
        other => panic!("{other:?}\n{}", w.d.log()),
    }
    let late =
        w.d.request(Request::ApprovalDecide {
            id: third,
            approve: true,
        })
        .await;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if approvals(&w).await.iter().all(|a| a.state.is_final()) {
            break;
        }
        assert!(Instant::now() < deadline, "{late:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(sends(&seen).len(), 1, "sent after the grant was revoked");
    let o = w.inside(
        &id,
        &[
            "mail",
            "send",
            "--to",
            "bob@example.com",
            "--subject",
            "No",
            "--no-wait",
            "Hi",
        ],
    );
    assert!(!o.status.success(), "{}", out(&o));

    // 6. An email is sent only from the account the owner saw: a
    //    credential replaced under the same name since sends nothing.
    match w
        .d
        .request(Request::UpdatePolicy {
            workspace: id.workspace.clone(),
            change: PolicyChange::GrantAsk {
                credential: SEND.into(),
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
            "mail",
            "send",
            "--to",
            "bob@example.com",
            "--subject",
            "Swap",
            "--no-wait",
            "Hi",
        ],
    );
    let fourth = asked_id(&o);
    connect_send_only_as(&w, "mallory@example.com");
    match w
        .d
        .request(Request::ApprovalDecide {
            id: fourth.clone(),
            approve: true,
        })
        .await
    {
        Response::Approval { .. } => {}
        other => panic!("{other:?}"),
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    let swapped = loop {
        let a = approvals(&w)
            .await
            .into_iter()
            .find(|a| a.id == fourth)
            .unwrap();
        if a.state.is_final() {
            break a;
        }
        assert!(Instant::now() < deadline, "{a:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(swapped.state, State::Failed, "{swapped:?}");
    assert_eq!(sends(&seen).len(), 1, "sent from another account");
}

/// A request is bound to the sandbox that asked, as it was made: one made
/// again under the same id (removed, then a new one that happens to get
/// it) never gets the old request approved.
#[tokio::test]
async fn a_request_is_never_done_for_a_newer_sandbox_of_the_same_id() {
    let (gmail, seen) = fake_gmail().await;
    let mut w = World::start_with(vec![
        ("DINE_GMAIL_API".into(), gmail),
        (
            "DINE_TEST_GUEST".into(),
            common::guest_bin().display().to_string(),
        ),
    ]);
    connect_send_only(&w);
    let id = w.d.new_agent(&["--agent", common::SHELL, "hello"]);
    running(&w, &id).await;
    match w
        .d
        .request(Request::UpdatePolicy {
            workspace: id.workspace.clone(),
            change: PolicyChange::GrantAsk {
                credential: SEND.into(),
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
            "mail",
            "send",
            "--to",
            "bob@example.com",
            "--subject",
            "Old",
            "--no-wait",
            "Hi",
        ],
    );
    let asked = asked_id(&o);
    // The sandbox record is now another sandbox's, under the same id and
    // with the same grant.
    w.d.crash_and_restart_with(|ws| {
        ws["born"] = serde_json::json!("0123456789abcdef");
    });
    match w
        .d
        .request(Request::ApprovalDecide {
            id: asked.clone(),
            approve: true,
        })
        .await
    {
        Response::Approval { .. } | Response::Error { .. } => {}
        other => panic!("{other:?}"),
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    let a = loop {
        let a = approvals(&w)
            .await
            .into_iter()
            .find(|a| a.id == asked)
            .unwrap();
        if a.state != State::AwaitingApproval && a.state != State::Approved {
            break a;
        }
        assert!(Instant::now() < deadline, "{a:?}\n{}", w.d.log());
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_ne!(a.state, State::Done, "{a:?}");
    assert!(sends(&seen).is_empty(), "sent for another sandbox");
}
