//! `dine lan-proxy`: pins the sign-in proxy's address and prints the reverse-proxy
//! config, and dined then takes LAN-open connections from that address only.

use std::process::{Child, Command};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const ORIGIN: &str = "http://127.0.0.1:8080";

/// The dined, and the LAN-open port held for it until it is gone.
struct Dined(
    Child,
    #[allow(dead_code)] std::sync::MutexGuard<'static, ()>,
);

impl Drop for Dined {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn dine(home: &std::path::Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_dine"));
    c.env("DINE_HOME", home)
        .env("DINE_GUEST", home.join("no-guest"))
        .env("DINE_LAN_ORIGINS", ORIGIN)
        .env("DINE_RELAY", "https://relay.example.net")
        .env_remove("DINE_LAN_PROXY_SECRET")
        .env_remove("DINE_LAN_TRUST_NETWORK")
        .env_remove("DINE_LAN_REQUIRE_PROXY");
    c
}

fn start(home: &std::path::Path) -> Dined {
    let port = crate::common::lan_port();
    Dined(
        dine(home).args(["daemon", "--lan-open"]).spawn().unwrap(),
        port,
    )
}

/// The status line of a WebSocket handshake carrying `secret`.
async fn handshake(secret: &str) -> String {
    let mut tcp = loop {
        match TcpStream::connect(("127.0.0.1", dine::lan_open::PORT)).await {
            Ok(c) => break c,
            Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
        }
    };
    let req = format!(
        "GET /ws HTTP/1.1\r\nHost: dine\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nOrigin: {ORIGIN}\r\nX-Dine-Proxy-Secret: {secret}\r\n\r\n"
    );
    // A connection closed before it is read may refuse the write or reset.
    if tcp.write_all(req.as_bytes()).await.is_err() {
        return String::new();
    }
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n") {
        let mut b = [0u8; 1];
        match tcp.read(&mut b).await {
            Ok(0) | Err(_) => break,
            Ok(_) => head.push(b[0]),
        }
    }
    String::from_utf8(head).unwrap()
}

#[tokio::test]
async fn the_printed_config_and_a_pinned_proxy_address() {
    let home = std::env::temp_dir().join(format!("dine-lan-proxy-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    let data = home.join("data");
    std::fs::create_dir_all(&data).unwrap();
    let key = iroh::SecretKey::generate();
    crate::common::plant_identity(&home, &key);
    let fleet = dine::fleet::Fleet::genesis(&key, "m", "https://relay.example.net", 1);
    std::fs::write(data.join("fleet.json"), serde_json::to_vec(&fleet).unwrap()).unwrap();

    let out = dine(&home)
        .args(["lan-proxy", "--address", "10.9.9.9"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let printed = String::from_utf8(out.stdout).unwrap();
    let secret = std::fs::read_to_string(home.join("lan-proxy-secret")).unwrap();
    assert!(!secret.trim().is_empty());
    assert!(
        !printed.contains(secret.trim()),
        "the secret is never printed: {printed}"
    );
    for want in [
        r#"X-Dine-Proxy-Secret: '{{ env "DINE_PROXY_SECRET" }}'"#,
        "PathPrefix(`/ws`)",
        ":7435",
        &home.join("lan-proxy-secret").display().to_string(),
    ] {
        assert!(printed.contains(want), "{want:?} missing from:\n{printed}");
    }

    if !loopback_works().await {
        eprintln!("skipped the dined half: this host intercepts loopback TCP");
        return;
    }
    // From 127.0.0.1, which is not the proxy: the right secret is not
    // enough, and the connection is closed before a byte is read.
    let dined = start(&home);
    let head = handshake(secret.trim()).await;
    assert!(head.is_empty(), "not the proxy's address: {head}");
    drop(dined);

    // Pinned to this address instead, the same connection is taken.
    let out = dine(&home)
        .args(["lan-proxy", "--address", "127.0.0.1"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let dined = start(&home);
    let head = handshake(secret.trim()).await;
    assert!(
        head.starts_with("HTTP/1.1 101"),
        "the proxy's address: {head}"
    );
    drop(dined);
    let _ = std::fs::remove_dir_all(&home);
}

/// Some sandboxed hosts complete loopback connects without delivering them.
async fn loopback_works() -> bool {
    let Ok(l) = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await else {
        return false;
    };
    let addr = l.local_addr().unwrap();
    let accept = tokio::spawn(async move { l.accept().await.is_ok() });
    let _c = tokio::net::TcpStream::connect(addr).await;
    matches!(
        tokio::time::timeout(Duration::from_secs(1), accept).await,
        Ok(Ok(true))
    )
}
