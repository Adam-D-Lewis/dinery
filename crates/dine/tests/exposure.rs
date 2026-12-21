//! Nothing of dine answers the internet (docs/design/exposure.md). Real
//! dineds and real sockets; the tests that need an address on the internet
//! run in a network of their own (`common::netns`), where one is put on
//! the loopback interface beside private ones.
use crate::common;
use common::fake::World;
use iroh::SecretKey;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// The machine's own address on the internet, in these tests' networks.
const PUBLIC_HERE: &str = "203.0.113.1";
/// Someone on the internet.
const STRANGERS: &[&str] = &["198.51.100.7", "100.64.1.1", "2001:db8::7"];
/// Neighbours: RFC 1918, RFC 4193, link-local and loopback.
const NEIGHBOURS: &[&str] = &[
    "10.20.30.40",
    "172.16.5.5",
    "192.168.7.7",
    "169.254.9.9",
    "127.0.0.1",
    "fd00::7",
    "::1",
];

fn addrs() -> Vec<&'static str> {
    let mut a = vec![PUBLIC_HERE];
    a.extend(
        STRANGERS
            .iter()
            .chain(NEIGHBOURS)
            .filter(|a| !matches!(**a, "127.0.0.1" | "::1")),
    );
    a
}

/// Headers a stranger adds to pass for a neighbour.
const SPOOFED: &str = "X-Forwarded-For: 10.0.0.1\r\nX-Real-Ip: 127.0.0.1\r\nForwarded: for=10.0.0.1\r\nX-Forwarded-Host: 127.0.0.1\r\n";

/// Connects from `from` to `to`, sends `head`, and returns what came back
/// before the connection ended (empty: closed unanswered).
async fn exchange(from: &str, to: SocketAddr, head: &str) -> String {
    let from: IpAddr = from.parse().unwrap();
    let sock = match from {
        IpAddr::V4(_) => tokio::net::TcpSocket::new_v4(),
        IpAddr::V6(_) => tokio::net::TcpSocket::new_v6(),
    }
    .unwrap();
    sock.bind(SocketAddr::new(from, 0)).unwrap();
    let to = match (from, to.ip()) {
        (IpAddr::V6(_), IpAddr::V4(v4)) if !v4.is_unspecified() => {
            SocketAddr::new(v4.to_ipv6_mapped().into(), to.port())
        }
        (IpAddr::V4(_), ip) if ip.is_unspecified() => {
            SocketAddr::new(PUBLIC_HERE.parse().unwrap(), to.port())
        }
        (IpAddr::V6(_), ip) if ip.is_unspecified() => SocketAddr::new(from, to.port()),
        _ => to,
    };
    let mut tcp = sock
        .connect(to)
        .await
        .unwrap_or_else(|e| panic!("{from} -> {to}: {e}"));
    let _ = tcp.write_all(head.as_bytes()).await;
    let mut got = Vec::new();
    let mut buf = [0u8; 1024];
    let _ = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match tcp.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    got.extend_from_slice(&buf[..n]);
                    if got.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
            }
        }
    })
    .await;
    String::from_utf8_lossy(&got).into_owned()
}

fn upgrade(extra: &str) -> String {
    format!(
        "GET /ws HTTP/1.1\r\nHost: dine\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nOrigin: {}\r\nX-Dine-Proxy-Secret: {}\r\n{extra}\r\n",
        common::ws::ORIGIN,
        common::LAN_PROXY_SECRET
    )
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
}

/// LAN-open serves its WebSocket to neighbours only: a connection from an
/// address that routes on the internet is closed before a byte of it is
/// read, whatever headers say it came from elsewhere. The port is bound on
/// every address (`ListenStream=[::]:7435`), the machine's public one too.
#[test]
fn lan_open_takes_only_private_sources() {
    if !common::netns::enter("exposure::lan_open_takes_only_private_sources", &addrs()) {
        return;
    }
    let w = World::start_activated_at("[::]:0".parse().unwrap(), Vec::new());
    let at = w.d.lan_addr();
    runtime().block_on(async {
        // dined serves once it is up: a neighbour waits for it.
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            let got = exchange("10.20.30.40", at, &upgrade("")).await;
            if got.starts_with("HTTP/1.1 101") {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "{got:?}\n{}",
                w.d.log()
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        for from in NEIGHBOURS {
            let got = exchange(from, at, &upgrade("")).await;
            assert!(
                got.starts_with("HTTP/1.1 101"),
                "neighbour {from}: {got:?}\n{}",
                w.d.log()
            );
        }
        for from in STRANGERS {
            for extra in ["", SPOOFED] {
                let got = exchange(from, at, &upgrade(extra)).await;
                assert_eq!(got, "", "stranger {from} with {extra:?} got an answer");
            }
        }
    });
}

/// A LAN-open port bound to a public address is refused at start: dined
/// stops and says why.
#[test]
fn lan_open_refuses_to_start_on_a_public_address() {
    if !common::netns::enter(
        "exposure::lan_open_refuses_to_start_on_a_public_address",
        &addrs(),
    ) {
        return;
    }
    let mut w = World::start_activated_at(format!("{PUBLIC_HERE}:0").parse().unwrap(), Vec::new());
    let status = w.d.wait_exit_status(Duration::from_secs(20));
    assert!(
        status.is_some_and(|s| !s.success()),
        "dined serves LAN-open on {PUBLIC_HERE}\n{}",
        w.d.log()
    );
    assert!(w.d.log().contains("public address"), "{}", w.d.log());
}

/// Runs `dine daemon` with `env` on a fresh home and returns its output
/// once it stopped, failing if it keeps running.
fn refused_start(env: &[(&str, String)]) -> String {
    let home = common::TempDir::new("dine-exposure");
    common::fake::offline_fleet(&home);
    let msb = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake-msb.sh");
    let mut child = std::process::Command::new(common::BIN)
        .arg("daemon")
        .env("DINE_HOME", &*home)
        .env("DINE_GUEST", &msb)
        .env("DINE_BACKEND", "msb")
        .env("DINE_MSB", &msb)
        .env("FAKE_MSB", home.join("msb"))
        .env("MSB_HOME", home.join("msb"))
        .env_remove("INVOCATION_ID")
        .envs(env.iter().map(|(k, v)| (k, v)))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while child.try_wait().unwrap().is_none() {
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            panic!("dined started");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let out = child.wait_with_output().unwrap();
    assert!(!out.status.success());
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// The preview server listens on a public address for no one: dined
/// refuses to start with one.
#[test]
fn previews_refuse_to_listen_on_a_public_address() {
    if !common::netns::enter(
        "exposure::previews_refuse_to_listen_on_a_public_address",
        &addrs(),
    ) {
        return;
    }
    let said = refused_start(&[
        ("DINE_PREVIEW_DOMAIN", "preview.example.com".into()),
        ("DINE_PREVIEW_LISTEN", format!("{PUBLIC_HERE}:7437")),
    ]);
    assert!(said.contains("public address"), "{said}");
}

/// The preview server, bound on every address, answers neighbours (the
/// HTTPS proxy in front of it) and closes on strangers unanswered.
#[test]
fn previews_take_only_private_sources() {
    if !common::netns::enter("exposure::previews_take_only_private_sources", &addrs()) {
        return;
    }
    let w = World::start_with(vec![
        ("DINE_PREVIEW_DOMAIN".into(), "preview.example.com".into()),
        ("DINE_PREVIEW_LISTEN".into(), "[::]:7437".into()),
    ]);
    let at: SocketAddr = "[::]:7437".parse().unwrap();
    let head = "GET / HTTP/1.1\r\nHost: 8080-x.preview.example.com\r\nConnection: close\r\n\r\n";
    runtime().block_on(async {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            if exchange("10.20.30.40", at, head)
                .await
                .starts_with("HTTP/1.1 ")
            {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "{}", w.d.log());
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        for from in NEIGHBOURS {
            let got = exchange(from, at, head).await;
            assert!(got.starts_with("HTTP/1.1 "), "neighbour {from}: {got:?}");
        }
        for from in STRANGERS {
            let got = exchange(
                from,
                at,
                &head.replace("\r\n\r\n", &format!("\r\n{SPOOFED}\r\n")),
            )
            .await;
            assert_eq!(got, "", "stranger {from} got an answer");
        }
    });
}

/// The web app for the home network (`dine lan-app on`) answers
/// neighbours only, even on its private address.
#[test]
fn the_lan_app_takes_only_private_sources() {
    if !common::netns::enter("exposure::the_lan_app_takes_only_private_sources", &addrs()) {
        return;
    }
    let dir = common::TempDir::new("dine-exposure-lan-app");
    let ip: std::net::Ipv4Addr = "10.20.30.40".parse().unwrap();
    let app = dine::lan_app::LanApp::new(&dir, Some(ip), 0);
    let config: dine::lan_app::Config = std::sync::Arc::new(dine::app::FleetConfig::default);
    runtime().block_on(async {
        let url = app.set(true, config).await.unwrap().unwrap();
        let at: SocketAddr = url
            .trim_start_matches("http://")
            .trim_end_matches('/')
            .parse()
            .unwrap();
        // As a browser names it: by its address.
        let head = &format!("GET /config.json HTTP/1.1\r\nHost: {at}\r\nConnection: close\r\n\r\n");
        for from in NEIGHBOURS
            .iter()
            .filter(|a| a.parse::<IpAddr>().unwrap().is_ipv4())
        {
            let got = exchange(from, at, head).await;
            assert!(got.starts_with("HTTP/1.1 200"), "neighbour {from}: {got:?}");
        }
        for from in STRANGERS
            .iter()
            .filter(|a| a.parse::<IpAddr>().unwrap().is_ipv4())
        {
            let got = exchange(from, at, head).await;
            assert_eq!(got, "", "stranger {from} got an answer");
        }
    });
}

/// The TCP ports process `pid` listens on, with their addresses.
fn tcp_listeners(pid: u32) -> Vec<SocketAddr> {
    let inodes: Vec<String> = std::fs::read_dir(format!("/proc/{pid}/fd"))
        .unwrap()
        .flatten()
        .filter_map(|e| std::fs::read_link(e.path()).ok())
        .filter_map(|l| {
            let l = l.to_string_lossy().into_owned();
            Some(l.strip_prefix("socket:[")?.strip_suffix(']')?.to_owned())
        })
        .collect();
    let mut out = Vec::new();
    for (table, v6) in [("tcp", false), ("tcp6", true)] {
        let t = std::fs::read_to_string(format!("/proc/{pid}/net/{table}")).unwrap_or_default();
        for line in t.lines().skip(1) {
            let f: Vec<&str> = line.split_whitespace().collect();
            // State 0A: LISTEN.
            if f.len() > 9 && f[3] == "0A" && inodes.iter().any(|i| i == f[9]) {
                out.push(proc_addr(f[1], v6));
            }
        }
    }
    out
}

/// An address as /proc/net/tcp writes it: hex words in host byte order.
fn proc_addr(s: &str, v6: bool) -> SocketAddr {
    let (ip, port) = s.split_once(':').unwrap();
    let port = u16::from_str_radix(port, 16).unwrap();
    let bytes: Vec<u8> = (0..ip.len() / 8)
        .flat_map(|i| {
            u32::from_str_radix(&ip[i * 8..i * 8 + 8], 16)
                .unwrap()
                .to_le_bytes()
        })
        .collect();
    let ip: IpAddr = match v6 {
        false => <[u8; 4]>::try_from(bytes).unwrap().into(),
        true => <[u8; 16]>::try_from(bytes).unwrap().into(),
    };
    SocketAddr::new(ip, port)
}

/// By default dined opens no TCP port but on loopback. Its one socket on
/// other addresses is iroh's UDP, which answers only keys of the fleet: a
/// stranger dialing it straight is refused, a device of the fleet is not.
#[tokio::test]
async fn by_default_dined_listens_on_loopback_only_and_iroh_refuses_strangers() {
    let w = World::start();
    let machine = w.d.machine().await;
    let listeners = tcp_listeners(w.d.pid());
    for a in &listeners {
        assert!(a.ip().is_loopback(), "dined listens on {a}: {listeners:?}");
    }
    let udp = common::udp_ports(w.d.pid());
    assert!(!udp.is_empty() && udp.len() <= 2, "{udp:?}");

    let phone = SecretKey::generate();
    w.d.add_device(&phone, "phone");
    let direct = |key: SecretKey| {
        let (machine, udp) = (machine.clone(), udp.clone());
        async move {
            request_direct(
                key,
                &machine,
                &udp,
                dine::net::CLIENT_ALPN,
                dine_proto::Request::List,
            )
            .await
        }
    };
    let member = direct(phone).await;
    assert!(
        matches!(member, Ok(Ok(dine_proto::Response::Workspaces { .. }))),
        "the fleet's own device: {member:?}\n{}",
        w.d.log()
    );
    // On every channel that needs a fleet key; join and pair take any key
    // by design (one invite, or a code a person approves).
    for alpn in [
        dine::net::CLIENT_ALPN,
        dine::net::FLEET_ALPN,
        dine::net::PREVIEW_ALPN,
    ] {
        let stranger = request_direct(
            SecretKey::generate(),
            &machine,
            &udp,
            alpn,
            dine_proto::Request::List,
        )
        .await;
        assert!(
            !matches!(stranger, Ok(Ok(_))),
            "a stranger got an answer on {}: {stranger:?}",
            String::from_utf8_lossy(alpn)
        );
    }
}

/// No header makes anyone the owner: with nobody listed, the person the
/// sign-in proxy names is refused until the owner at the machine lists
/// them (`dine user add`).
#[tokio::test]
async fn the_first_owner_is_named_at_the_machine_never_by_a_header() {
    use dine_proto::profile::Role;
    use dine_proto::{Request, Response};
    let w = World::start_activated();
    let alice = "alice@example.com";
    let r = common::ws::request_as(w.d.lan_addr(), alice, Request::Me).await;
    assert!(
        matches!(r, Response::Error { .. }),
        "named by a header: {r:?}"
    );
    let out = w.d.cli(&["user", "add", alice, "--role", "owner"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let r = common::ws::request_as(w.d.lan_addr(), alice, Request::Me).await;
    assert!(
        matches!(&r, Response::Me { email: Some(e), role: Role::Owner } if e == alice),
        "{r:?}"
    );
}

/// Sends `req` on its own connection, as `key`, straight to the UDP ports
/// `udp` of `machine` on this host: no relay in between.
async fn request_direct(
    key: SecretKey,
    machine: &dine_proto::MachineInfo,
    udp: &[u16],
    alpn: &[u8],
    req: dine_proto::Request,
) -> Result<anyhow::Result<dine_proto::Response>, tokio::time::error::Elapsed> {
    let ep = dine::net::client_endpoint_on(
        key,
        vec!["https://relay.example.invalid./".parse().unwrap()],
    )
    .await
    .unwrap();
    let id: iroh::EndpointId = machine.id.parse().unwrap();
    let mut addr = iroh::EndpointAddr::new(id);
    for p in udp {
        addr = addr.with_ip_addr(SocketAddr::new([127, 0, 0, 1].into(), *p));
    }
    let r = tokio::time::timeout(Duration::from_secs(20), async {
        let conn = ep.connect(addr, alpn).await?;
        let s = dine::net::open_stream(&conn).await?;
        let r = dine::client::Client::from_stream(s).request(&req).await;
        conn.close(0u32.into(), b"done");
        r
    })
    .await;
    ep.close().await;
    r
}
