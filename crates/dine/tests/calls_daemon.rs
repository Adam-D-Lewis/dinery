//! A real dined with a stand-in for Vapi: the owner connects a key, a call
//! an agent asked for waits for approval, dials only once approved, and its
//! outcome reaches the owner's bell. No real call is placed.

use dine::wire::{read_frame, write_frame};
use dine_proto::calls::{Ask, Limits, State};
use dine_proto::{Request, Response};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::UnixStream;

const KEY: &str = "vapi-test-key-5f1c2e7a9b";

struct Dined(Child);

impl Drop for Dined {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn home(name: &str) -> PathBuf {
    let home = std::env::temp_dir().join(format!("dine-calls-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    let data = home.join("data");
    std::fs::create_dir_all(&data).unwrap();
    let key = iroh::SecretKey::generate();
    crate::common::plant_identity(&home, &key);
    let fleet = dine::fleet::Fleet::genesis(&key, "lab", "https://relay.example.net", 1);
    std::fs::write(data.join("fleet.json"), serde_json::to_vec(&fleet).unwrap()).unwrap();
    let msb = home.join("msb");
    std::fs::write(&msb, "#!/bin/sh\nexit 1\n").unwrap();
    std::fs::set_permissions(&msb, std::fs::Permissions::from_mode(0o755)).unwrap();
    home
}

fn start(home: &Path, vapi: &str) -> Dined {
    Dined(
        Command::new(env!("CARGO_BIN_EXE_dine"))
            .arg("daemon")
            .env("DINE_HOME", home)
            .env("DINE_GUEST", home.join("no-guest"))
            .env("DINE_BACKEND", "msb")
            .env("DINE_MSB", home.join("msb"))
            .env("MSB_HOME", home)
            .env("DINE_RELAY", "https://relay.example.net")
            .env("DINE_VAPI_API", vapi)
            .spawn()
            .unwrap(),
    )
}

async fn ask(home: &Path, req: &Request) -> Response {
    let sock = home.join("dined.sock");
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut s = loop {
        match UnixStream::connect(&sock).await {
            Ok(s) => break s,
            Err(_) if Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(50)).await
            }
            Err(e) => panic!("dined did not start: {e}"),
        }
    };
    write_frame(&mut s, req).await.unwrap();
    read_frame(&mut s).await.unwrap()
}

/// Answers Vapi's three requests by path for as long as the test runs,
/// keeping each request line and body. The call ends on its third read.
async fn fake_vapi() -> (String, Arc<Mutex<Vec<String>>>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let got = Arc::new(Mutex::new(Vec::new()));
    let seen = got.clone();
    tokio::spawn(async move {
        let mut reads = 0;
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            let mut req = Vec::new();
            let mut buf = [0u8; 16384];
            loop {
                let n = s.read(&mut buf).await.unwrap_or(0);
                req.extend_from_slice(&buf[..n]);
                let t = String::from_utf8_lossy(&req).to_string();
                if let Some((head, rest)) = t.split_once("\r\n\r\n") {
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
            let t = String::from_utf8_lossy(&req).to_string();
            let line = t.lines().next().unwrap_or_default().to_owned();
            let body = if line.starts_with("GET /phone-number ") {
                serde_json::json!([{ "id": "pn-uk", "number": "+442079460000" }])
            } else if line.starts_with("POST /call ") {
                serde_json::json!({ "id": "call-1", "status": "queued" })
            } else {
                reads += 1;
                match reads {
                    1 => serde_json::json!({ "id": "call-1", "status": "ringing" }),
                    2 => serde_json::json!({ "id": "call-1", "status": "in-progress" }),
                    _ => {
                        serde_json::json!({ "id": "call-1", "status": "ended", "endedReason": "assistant-ended-call", "cost": 0.3,
                        "analysis": { "structuredData": { "achieved": true, "summary": "Booked for 2 at 19:30 on Friday.", "payment_requested": false } } })
                    }
                }
            };
            let b = body.to_string();
            let reply = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{b}",
                b.len()
            );
            let _ = s.write_all(reply.as_bytes()).await;
            seen.lock().unwrap().push(t);
        }
    });
    (base, got)
}

/// A call an agent of sandbox `bob00001` asked for, as its machine keeps it.
fn asked(home: &Path) -> String {
    let store = dine::calls::Store::new(home.join("data/calls"));
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    store
        .ask(
            &dine::calls::Requester {
                workspace: "bob00001".parse().unwrap(),
                agent: None,
                agent_title: "Dinner plans".into(),
                owner: None,
            },
            Ask {
                to: "+44 20 7946 0123".into(),
                business: "Example Bistro".into(),
                on_behalf_of: "Bob".into(),
                goal: "Book a table for 2 at 19:30 on Friday.".into(),
                source: None,
            },
            now,
        )
        .unwrap()
        .id
}

async fn calls(home: &Path) -> (Vec<dine_proto::calls::Call>, dine_proto::calls::Settings) {
    match ask(home, &Request::CallList).await {
        Response::Calls {
            calls,
            settings: Some(s),
        } => (calls, s),
        other => panic!("{other:?}"),
    }
}

fn files_containing(dir: &Path, needle: &[u8]) -> Vec<PathBuf> {
    let mut out = vec![];
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(files_containing(&p, needle));
        } else if std::fs::read(&p).is_ok_and(|b| b.windows(needle.len()).any(|w| w == needle)) {
            out.push(p);
        }
    }
    out
}

#[tokio::test]
async fn an_approved_call_dials_with_the_sealed_key_and_its_outcome_reaches_the_bell() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let home = home("approve");
    let (vapi, got) = fake_vapi().await;
    let id = asked(&home);
    let _d = start(&home, &vapi);

    let (list, s) = calls(&home).await;
    assert!(!s.connected);
    assert_eq!(list[0].state, State::AwaitingApproval);
    // Without a key, nothing can be approved.
    let r = ask(
        &home,
        &Request::CallDecide {
            id: id.clone(),
            approve: true,
        },
    )
    .await;
    assert!(
        matches!(&r, Response::Error { message } if message.contains("Settings > Connectors")),
        "{r:?}"
    );

    let r = ask(&home, &Request::CallConnect { key: KEY.into() }).await;
    let Response::Calls {
        settings: Some(s), ..
    } = r
    else {
        panic!("{r:?}")
    };
    assert!(s.connected);
    assert_eq!(s.numbers, ["+442079460000"]);
    // The key is sealed: no file on the machine holds it as it is.
    assert_eq!(
        files_containing(&home, KEY.as_bytes()),
        Vec::<PathBuf>::new()
    );
    // Connecting only listed the numbers: nothing dialled yet.
    assert!(
        got.lock()
            .unwrap()
            .iter()
            .all(|r| !r.starts_with("POST /call"))
    );

    let limits = Limits {
        max_minutes: 2,
        ..Limits::default()
    };
    assert_eq!(
        ask(
            &home,
            &Request::CallLimitsSet {
                limits: limits.clone()
            }
        )
        .await,
        Response::Ok
    );
    let r = ask(
        &home,
        &Request::CallDecide {
            id: id.clone(),
            approve: true,
        },
    )
    .await;
    assert!(
        matches!(&r, Response::Call { call } if call.state == State::Dialing),
        "{r:?}"
    );

    let deadline = Instant::now() + Duration::from_secs(30);
    let ended = loop {
        let (list, _) = calls(&home).await;
        if list[0].state.is_final() {
            break list[0].clone();
        }
        assert!(
            Instant::now() < deadline,
            "the call never ended: {:?}",
            list[0]
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    assert_eq!(ended.state, State::Ended, "{ended:?}");
    assert_eq!(ended.limits, Some(limits));
    assert_eq!(ended.cost_milli_usd, Some(300));
    let reqs = got.lock().unwrap().clone();
    let create = reqs.iter().find(|r| r.starts_with("POST /call ")).unwrap();
    assert!(create.contains("\"maxDurationSeconds\":120"), "{create}");
    assert!(
        create.contains("AI assistant calling on behalf of Bob"),
        "{create}"
    );
    assert!(
        create
            .to_ascii_lowercase()
            .contains(&format!("authorization: bearer {KEY}"))
    );

    // The outcome is in the bell, linked to the call.
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let Response::Inbox { items } = ask(&home, &Request::Inbox).await else {
            panic!()
        };
        if let Some(i) = items
            .iter()
            .find(|i| i.notice.id == format!("call:{id}:ended"))
        {
            assert!(i.notice.text.contains("Booked for 2"), "{:?}", i.notice);
            assert_eq!(i.notice.link, format!("/calls/{id}"));
            break;
        }
        assert!(Instant::now() < deadline, "no notice: {items:?}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    // A second approval does nothing; disconnecting forgets the key.
    let r = ask(&home, &Request::CallDecide { id, approve: true }).await;
    assert!(matches!(r, Response::Error { .. }), "{r:?}");
    assert_eq!(ask(&home, &Request::CallDisconnect).await, Response::Ok);
    assert!(!calls(&home).await.1.connected);
}

#[tokio::test]
async fn a_declined_call_never_reaches_vapi() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let home = home("decline");
    let (vapi, got) = fake_vapi().await;
    let id = asked(&home);
    let _d = start(&home, &vapi);
    assert!(matches!(
        ask(&home, &Request::CallConnect { key: KEY.into() }).await,
        Response::Calls { .. }
    ));
    let r = ask(&home, &Request::CallDecide { id, approve: false }).await;
    assert!(
        matches!(&r, Response::Call { call } if call.state == State::Declined),
        "{r:?}"
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    let reqs = got.lock().unwrap().clone();
    assert!(
        !reqs
            .iter()
            .any(|r| r.starts_with("POST /call") || r.starts_with("GET /call")),
        "{reqs:?}"
    );
}
