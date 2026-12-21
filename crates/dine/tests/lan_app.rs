//! The web app on this machine's private network address, for a phone on
//! the same Wi-Fi: the owner's switch, kept across restarts of dined.

use dine::lan_app::LanApp;
use std::net::Ipv4Addr;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn scratch(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("dine-lan-app-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn config() -> dine::lan_app::Config {
    Arc::new(|| {
        let mut m = serde_json::Map::new();
        m.insert(
            "machines".into(),
            serde_json::json!([{ "id": "m-1", "name": "machine-a" }]),
        );
        m
    })
}

async fn get(url: &str, method: &str, path: &str) -> std::io::Result<String> {
    let host = url.trim_start_matches("http://").trim_end_matches('/');
    let mut c = tokio::net::TcpStream::connect(host).await?;
    c.write_all(format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\n\r\n").as_bytes())
        .await?;
    let mut out = String::new();
    c.read_to_string(&mut out).await?;
    Ok(out)
}

#[tokio::test]
async fn serves_the_app_config_with_the_fleets_machines_and_nothing_else() {
    let dir = scratch("serve");
    let app = LanApp::new(&dir, Some(Ipv4Addr::LOCALHOST), 0);
    let url = app.set(true, config()).await.unwrap().expect("a URL");
    assert!(url.starts_with("http://127.0.0.1:"), "{url}");

    let reply = get(&url, "GET", "/config.json").await.unwrap();
    assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
    assert!(reply.contains("content-security-policy: "), "{reply}");
    let body = reply.split("\r\n\r\n").nth(1).unwrap();
    let json: serde_json::Value = serde_json::from_str(body).unwrap();
    assert_eq!(json["machines"][0]["name"], "machine-a");
    // A phone on plain http cannot run the preview service worker: it
    // opens previews through the machine's LAN gate instead.
    assert!(json.get("previewOrigin").is_none(), "{json}");

    assert!(
        get(&url, "GET", "/api/anything")
            .await
            .unwrap()
            .starts_with("HTTP/1.1 404")
    );
    assert!(
        get(&url, "POST", "/config.json")
            .await
            .unwrap()
            .starts_with("HTTP/1.1 405")
    );
}

#[tokio::test]
async fn the_switch_is_kept_across_restarts_and_off_stops_serving() {
    let dir = scratch("switch");
    // Off by default.
    let first = LanApp::new(&dir, Some(Ipv4Addr::LOCALHOST), 0);
    assert_eq!(first.resume(config()).await.unwrap(), None);
    let url = first.set(true, config()).await.unwrap().unwrap();
    assert_eq!(first.url(), Some(url.clone()));
    drop(first);

    // dined starts again: it serves again, without being asked.
    let again = LanApp::new(&dir, Some(Ipv4Addr::LOCALHOST), 0);
    let url = again.resume(config()).await.unwrap().expect("still on");
    assert!(
        get(&url, "GET", "/config.json")
            .await
            .unwrap()
            .starts_with("HTTP/1.1 200")
    );

    assert_eq!(again.set(false, config()).await.unwrap(), None);
    assert_eq!(again.url(), None);
    assert!(
        get(&url, "GET", "/config.json").await.is_err(),
        "still listening"
    );
    let after = LanApp::new(&dir, Some(Ipv4Addr::LOCALHOST), 0);
    assert_eq!(after.resume(config()).await.unwrap(), None);
}

#[tokio::test]
async fn a_machine_without_a_private_address_cannot_turn_it_on() {
    let dir = scratch("none");
    let app = LanApp::new(&dir, None, 0);
    let err = app.set(true, config()).await.unwrap_err();
    assert!(err.to_string().contains("private network address"), "{err}");
    assert_eq!(app.url(), None);
    // Nothing was switched on for a later start either.
    let later = LanApp::new(&dir, Some(Ipv4Addr::LOCALHOST), 0);
    assert_eq!(later.resume(config()).await.unwrap(), None);
}

/// A TCP connection to `to` from the loopback address `from`, as another
/// host on the network would make it.
async fn connect_from(from: &str, to: &str) -> tokio::net::TcpStream {
    let s = tokio::net::TcpSocket::new_v4().unwrap();
    s.bind(format!("{from}:0").parse().unwrap()).unwrap();
    s.connect(to.parse().unwrap()).await.unwrap()
}

/// Whether the server closed `c` within `within`.
async fn closed(c: &mut tokio::net::TcpStream, within: std::time::Duration) -> bool {
    let mut b = [0u8; 64];
    matches!(
        tokio::time::timeout(within, c.read(&mut b)).await,
        Ok(Ok(0) | Err(_))
    )
}

/// NET-2: idle connections from a neighbour hold at most their share of
/// the home-network app, each only until its head is due: everyone else
/// is still served, and the neighbour's extra connections are closed at
/// once, so no number of them takes every file descriptor.
#[tokio::test]
async fn idle_neighbours_cannot_hold_the_home_network_app() {
    let dir = scratch("idle");
    let app = LanApp::new(&dir, Some(Ipv4Addr::LOCALHOST), 0);
    let url = app.set(true, config()).await.unwrap().expect("a URL");
    let addr = url
        .trim_start_matches("http://")
        .trim_end_matches('/')
        .to_owned();
    let mut idle = Vec::new();
    for _ in 0..400 {
        idle.push(connect_from("127.0.0.3", &addr).await);
    }
    let mut shut = 0;
    for c in idle.iter_mut() {
        if closed(c, std::time::Duration::from_millis(20)).await {
            shut += 1;
        }
    }
    assert!(
        shut >= 400 - dine::app::MAX_PER_SOURCE,
        "only {shut} of 400 idle connections from one neighbour were closed"
    );
    // Another host is served meanwhile.
    let mut c = connect_from("127.0.0.2", &addr).await;
    c.write_all(format!("GET /config.json HTTP/1.1\r\nHost: {addr}\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let mut out = String::new();
    c.read_to_string(&mut out).await.unwrap();
    assert!(out.starts_with("HTTP/1.1 200"), "{out}");
    // The ones it kept go once their head is overdue.
    let mut kept: Vec<_> = Vec::new();
    for c in idle.iter_mut() {
        if !closed(c, std::time::Duration::from_millis(1)).await {
            kept.push(c);
        }
    }
    let due = dine::app::HEAD_TIMEOUT + std::time::Duration::from_secs(2);
    for c in kept {
        assert!(
            closed(c, due).await,
            "an idle connection outlived its head's deadline"
        );
    }
}

/// WEB-6: a page whose name was rebound to this machine's address
/// (DNS rebinding) names its own host: it reads nothing, the fleet's
/// machines included.
#[tokio::test]
async fn a_rebound_page_reads_no_config() {
    let dir = scratch("rebind");
    let app = LanApp::new(&dir, Some(Ipv4Addr::LOCALHOST), 0);
    let url = app.set(true, config()).await.unwrap().expect("a URL");
    let host = url.trim_start_matches("http://").trim_end_matches('/');
    let mut c = tokio::net::TcpStream::connect(host).await.unwrap();
    c.write_all(b"GET /config.json HTTP/1.1\r\nHost: rebind.attacker.example:7433\r\n\r\n")
        .await
        .unwrap();
    let mut out = String::new();
    c.read_to_string(&mut out).await.unwrap();
    assert!(out.starts_with("HTTP/1.1 421"), "{out}");
    assert!(!out.contains("machine-a"), "{out}");
}
