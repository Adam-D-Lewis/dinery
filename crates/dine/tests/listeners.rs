//! dined's listeners under load nobody signed in can make: idle
//! connections, running out of file descriptors, a port taken by someone
//! else (security review NET-3, NET-6, NET-8, NET-9).

use crate::common;
use common::fake::World;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// A TCP connection to `to` from the loopback address `from`, as another
/// host on the network would make it.
async fn connect_from(from: &str, to: std::net::SocketAddr) -> tokio::net::TcpStream {
    let s = tokio::net::TcpSocket::new_v4().unwrap();
    s.bind(format!("{from}:0").parse().unwrap()).unwrap();
    s.connect(to).await.unwrap()
}

/// Whether the other end closed `c` within `within`.
async fn closed(c: &mut tokio::net::TcpStream, within: Duration) -> bool {
    let mut b = [0u8; 64];
    matches!(
        tokio::time::timeout(within, c.read(&mut b)).await,
        Ok(Ok(0) | Err(_))
    )
}

/// The CPU time a process used, in clock ticks.
fn cpu_ticks(pid: u32) -> u64 {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let rest = stat.rsplit_once(')').unwrap().1;
    let f: Vec<&str> = rest.split_whitespace().collect();
    f[11].parse::<u64>().unwrap() + f[12].parse::<u64>().unwrap()
}

/// NET-3: dined out of file descriptors neither exits nor spins: it
/// waits, and answers again once connections close.
#[tokio::test]
async fn daemon_survives_running_out_of_descriptors() {
    let mut w = World::start();
    let d = &mut w.d;
    let pid = d.pid();
    let limit = std::process::Command::new("prlimit")
        .args(["--pid", &pid.to_string(), "--nofile=128:128"])
        .status()
        .expect("prlimit (util-linux)");
    assert!(limit.success());
    let sock = d.home.join("dined.sock");
    let mut held = Vec::new();
    for _ in 0..300 {
        match tokio::net::UnixStream::connect(&sock).await {
            Ok(c) => held.push(c),
            Err(_) => break,
        }
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    let before = cpu_ticks(pid);
    tokio::time::sleep(Duration::from_secs(3)).await;
    let used = cpu_ticks(pid) - before;
    assert!(
        !d.wait_exit(Duration::from_millis(10)),
        "dined exited when it ran out of descriptors\n{}",
        d.log()
    );
    // 100 ticks a second: a spinning loop uses about 300 in 3 s.
    assert!(
        used < 60,
        "dined used {used} ticks in 3 s while out of descriptors"
    );
    drop(held);
    let until = Instant::now() + Duration::from_secs(20);
    loop {
        let r = async { d.client().await.request(&dine_proto::Request::List).await };
        if let Ok(Ok(dine_proto::Response::Workspaces { .. })) =
            tokio::time::timeout(Duration::from_secs(5), r).await
        {
            break;
        }
        assert!(
            Instant::now() < until,
            "dined never answered again\n{}",
            d.log()
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// NET-6: the relay's access-check port, bound by dined itself on a host
/// set up before systemd held it, taken by something else: dined runs on.
#[tokio::test]
async fn dined_runs_when_the_relay_access_port_is_taken() {
    let squatter = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = squatter.local_addr().unwrap().to_string();
    let mut w = World::start_with(vec![("DINE_RELAY_ACCESS".into(), addr)]);
    let d = &mut w.d;
    assert!(
        !d.wait_exit(Duration::from_secs(3)),
        "dined exited on a taken relay access port\n{}",
        d.log()
    );
    assert!(matches!(
        d.request(dine_proto::Request::List).await,
        dine_proto::Response::Workspaces { .. }
    ));
    drop(squatter);
}

/// The WebSocket handshake the sign-in proxy sends, with its secret.
fn proxy_handshake() -> String {
    format!(
        "GET /ws HTTP/1.1\r\nHost: dine\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nOrigin: {}\r\nX-Dine-Proxy-Secret: {}\r\n\r\n",
        common::ws::ORIGIN,
        common::LAN_PROXY_SECRET
    )
}

/// NET-8: silent neighbours on the LAN-open port hold at most their share
/// of the connections still sending a head, never a WebSocket's slot: the
/// sign-in proxy still gets in.
#[tokio::test]
async fn silent_neighbours_do_not_starve_the_proxy() {
    let w = World::start_activated();
    let _ = w.d.request(dine_proto::Request::Fleet).await;
    let addr = w.d.lan_addr();
    let mut silent = Vec::new();
    for _ in 0..200 {
        silent.push(connect_from("127.0.0.3", addr).await);
    }
    let mut c = connect_from("127.0.0.2", addr).await;
    c.write_all(proxy_handshake().as_bytes()).await.unwrap();
    let mut head = vec![0u8; 256];
    let n = tokio::time::timeout(Duration::from_secs(5), c.read(&mut head))
        .await
        .expect("the proxy got no answer")
        .unwrap();
    let head = String::from_utf8_lossy(&head[..n]);
    assert!(head.starts_with("HTTP/1.1 101"), "{head}");
    drop(silent);
}

/// NET-9: idle connections to the public connect callback from one
/// address (an IPv6 /64 counts as one) are closed past their share before
/// any TLS handshake, so a flood leaves room for a stack's report.
#[tokio::test]
async fn a_flood_of_idle_connections_leaves_room_for_a_stack() {
    let dir = std::env::temp_dir().join(format!("dine-callback-flood-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let tls = dine::connect_callback::CallbackTls::load_or_make(
        &common::sealed_in(&dir.join("tls")),
        &dir.join("tls"),
        "localhost",
    )
    .unwrap();
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(dine::connect_callback::serve(
        l,
        tls,
        Default::default(),
        std::sync::Arc::new(|_| Box::pin(async { Ok(()) })),
    ));
    let mut idle = Vec::new();
    for _ in 0..100 {
        idle.push(connect_from("127.0.0.3", addr).await);
    }
    let mut shut = 0;
    for c in idle.iter_mut() {
        if closed(c, Duration::from_millis(20)).await {
            shut += 1;
        }
    }
    assert!(
        shut >= 80,
        "only {shut} of 100 idle connections from one address were closed"
    );
    // Another address still gets a TLS handshake started at once.
    let mut c = connect_from("127.0.0.2", addr).await;
    assert!(!closed(&mut c, Duration::from_millis(300)).await);
    let _ = std::fs::remove_dir_all(&dir);
}
