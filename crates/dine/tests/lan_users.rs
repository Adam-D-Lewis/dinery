//! Who may sign in through the LAN-open WebSocket when the saved profile,
//! which lists the people and their roles, cannot be read.

use crate::common;
use common::fake::World;
use dine::state::{Db, Key, KeySource};

fn db(home: &std::path::Path) -> Db {
    let key = Key::load(&KeySource {
        credentials_dir: None,
        file: home.join("db.key"),
        data_dir: home.join("data"),
    })
    .unwrap();
    Db::open(&home.join("data/state.db"), key).unwrap()
}

/// A profile that cannot be read lets nobody in: before, it counted as an
/// empty list, so the next person the proxy named became the owner, and
/// with no name given anyone got a device's rights.
#[tokio::test]
async fn an_unreadable_profile_lets_nobody_in_and_is_not_overwritten() {
    let mut w = World::start_activated();
    w.d.signal(rustix::process::Signal::TERM);
    let broken = serde_json::json!({ "users": 5 });
    db(&w.d.home).doc_put("profile", &broken).unwrap();
    w.d.come_back();
    // Wait for dined to answer on its socket.
    let _ = w.d.request(dine_proto::Request::Fleet).await;

    for who in [Some("mallory@example.com"), None] {
        match common::ws::request_with(w.d.lan_addr(), who, dine_proto::Request::Fleet).await {
            dine_proto::Response::Error { message } => {
                assert!(message.contains("cannot be read"), "{message}")
            }
            other => panic!("{who:?} got in: {other:?}\n{}", w.d.log()),
        }
    }
    let kept: serde_json::Value = db(&w.d.home).doc_get("profile").unwrap().unwrap();
    assert_eq!(kept, broken, "the profile was written over");
}

/// NET-1 (fixed by requiring the proxy's secret on every connection): a
/// host on the network that names itself in the proxy's header, without
/// the proxy's secret, gets 403 on the WebSocket and on a document image,
/// and nobody is listed.
#[tokio::test]
async fn a_lan_host_without_the_proxy_secret_cannot_name_itself_owner() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let w = World::start_activated();
    let _ = w.d.request(dine_proto::Request::Fleet).await;
    let heads = [
        format!(
            "GET /ws HTTP/1.1\r\nHost: dine\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nOrigin: {}\r\nX-Auth-Request-Email: mallory@example.com\r\n\r\n",
            common::ws::ORIGIN
        ),
        "GET /artifacts/0123456789abcdef/x.png HTTP/1.1\r\nHost: dine\r\nX-Auth-Request-Email: mallory@example.com\r\n\r\n".to_owned(),
    ];
    for head in heads {
        let mut c = tokio::net::TcpStream::connect(w.d.lan_addr())
            .await
            .unwrap();
        c.write_all(head.as_bytes()).await.unwrap();
        let mut out = vec![0u8; 64];
        let n = c.read(&mut out).await.unwrap();
        let out = String::from_utf8_lossy(&out[..n]);
        assert!(
            out.starts_with("HTTP/1.1 403") || out.starts_with("HTTP/1.1 404"),
            "{head}\n{out}"
        );
    }
    let dine_proto::Response::Profile { profile, .. } =
        w.d.request(dine_proto::Request::ProfileGet).await
    else {
        panic!()
    };
    assert!(profile.users.is_empty(), "{:?}", profile.users);
}
