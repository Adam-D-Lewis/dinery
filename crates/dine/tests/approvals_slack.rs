//! Slack through approval: the owner connects a Slack token (a bot's
//! `xoxb-` or a person's `xoxp-`), grants it with approval, and an agent's
//! `dine slack post` waits for the owner; only an approved message is
//! posted, by dined, as plain text exactly as shown.

use crate::approvals_daemon::{asked_id, out};
use crate::common;
use common::fake::World;
use dine_proto::approvals::{Action, State};
use dine_proto::{PolicyChange, Request, Response};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const BOT: &str = "xoxb-1234-5678-slacktokenfortests";

/// A stand-in for slack.com's Web API: auth.test names the team and the
/// bot; chat.postMessage answers with the message's time stamp.
async fn fake_slack() -> (String, Arc<Mutex<Vec<String>>>) {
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
                let authed = text
                    .to_ascii_lowercase()
                    .contains(&format!("authorization: bearer {BOT}"));
                let body = match (text.split(' ').nth(1).unwrap_or(""), authed) {
                    (_, false) => r#"{"ok":false,"error":"invalid_auth"}"#,
                    ("/api/auth.test", true) => {
                        r#"{"ok":true,"url":"https://example.slack.com/","team":"Example","user":"dine-bot","team_id":"T0123","user_id":"U0456","bot_id":"B0789"}"#
                    }
                    ("/api/chat.postMessage", true) => {
                        r#"{"ok":true,"channel":"C0ABC","ts":"1798000000.000100"}"#
                    }
                    _ => r#"{"ok":false,"error":"unknown_method"}"#,
                };
                let out = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(out.as_bytes()).await;
            });
        }
    });
    (url, seen)
}

fn posts(seen: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
    seen.lock()
        .unwrap()
        .iter()
        .filter(|r| r.starts_with("POST /api/chat.postMessage "))
        .cloned()
        .collect()
}

#[tokio::test]
async fn a_slack_message_an_agent_asks_for_is_posted_only_once_approved() {
    let (slack, seen) = fake_slack().await;
    let w = World::start_with(vec![
        ("DINE_SLACK_API".into(), slack),
        (
            "DINE_TEST_GUEST".into(),
            common::guest_bin().display().to_string(),
        ),
    ]);
    // A token Slack refuses is not kept.
    match w
        .d
        .request(Request::TokenConnect {
            provider: "slack".into(),
            scope: "token".into(),
            token: "xoxb-not-a-real-one".into(),
            label: None,
            tags: vec![],
        })
        .await
    {
        Response::Error { message } => assert!(message.contains("Slack"), "{message}"),
        other => panic!("{other:?}"),
    }
    let cred = match w
        .d
        .request(Request::TokenConnect {
            provider: "slack".into(),
            scope: "token".into(),
            token: BOT.into(),
            label: None,
            tags: vec![],
        })
        .await
    {
        Response::Connected { credential } => credential,
        other => panic!("{other:?}\n{}", w.d.log()),
    };
    let conn = cred.connection.as_ref().unwrap();
    assert!(conn.account.contains("Example"), "{conn:?}");
    assert!(conn.account.contains("dine-bot"), "{conn:?}");

    let id = w.d.new_agent(&["--agent", common::SHELL, "hello"]);
    let deadline = Instant::now() + Duration::from_secs(60);
    while w.d.agent(&id).await.0.state != dine_proto::SandboxState::Running {
        assert!(Instant::now() < deadline, "{}", w.d.log());
        tokio::time::sleep(Duration::from_millis(100)).await;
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

    // Asked: nothing posted yet. Slack's markup is shown as written.
    let text = "Deploy of <https://example.com|v2> is done.\nAll green.";
    let o = w.inside(
        &id,
        &["slack", "post", "--channel", "#releases", "--no-wait", text],
    );
    assert!(o.status.success(), "{}\n{}", out(&o), w.d.log());
    let asked = asked_id(&o);
    assert!(posts(&seen).is_empty());
    let Response::Approvals { approvals } = w.d.request(Request::ApprovalList).await else {
        panic!()
    };
    let a = approvals.iter().find(|a| a.id == asked).unwrap();
    let Action::SlackPost(m) = &a.action else {
        panic!("{a:?}")
    };
    assert_eq!(m.channel, "#releases");
    assert_eq!(m.text, text);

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
    let sent = posts(&seen);
    assert_eq!(sent.len(), 1);
    let body: serde_json::Value =
        serde_json::from_str(sent[0].split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(body["channel"], "#releases");
    // Slack reads <...> as links and mentions even with markup off: what
    // the owner saw is sent with &, < and > escaped, so it shows as written.
    assert_eq!(
        body["text"],
        "Deploy of &lt;https://example.com|v2&gt; is done.\nAll green."
    );
    // Shown as written: no markup, no previews, no mentions made of names.
    assert_eq!(body["mrkdwn"], false);
    assert_eq!(body["unfurl_links"], false);
    assert_eq!(body["unfurl_media"], false);
    assert_eq!(body["link_names"], false);
    assert_eq!(body["parse"], "none");

    // A channel that is not a name or an id is refused before the owner is asked.
    let o = w.inside(
        &id,
        &["slack", "post", "--channel", "#a b", "--no-wait", "hi"],
    );
    assert!(!o.status.success(), "{}", out(&o));
}
