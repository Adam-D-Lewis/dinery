//! A real iroh-relay, the build dine pins, that asks dined who may use it,
//! in dev mode on loopback (`common::relay`), in every CI run.
use crate::common;
use common::fake::World;
use dine::client::Client;
use dine::net::{self, CLIENT_ALPN, PAIR_ALPN};
use dine_proto::{Request, Response};
use iroh::{RelayUrl, SecretKey};
use std::time::{Duration, Instant};

/// Two relays that ask the same access check (the fleet starts on `old`
/// and `dine relay set` moves it to `new`), and one whose access check
/// nothing answers, as when dined is down.
struct Relays {
    access: String,
    old: common::relay::Relay,
    new: common::relay::Relay,
    closed: common::relay::Relay,
}

fn relays() -> Relays {
    let access = format!("127.0.0.1:{}", common::relay::free_port());
    Relays {
        old: common::relay::Relay::start(&access),
        new: common::relay::Relay::start(&access),
        closed: common::relay::Relay::start(&format!("127.0.0.1:{}", common::relay::free_port())),
        access,
    }
}

/// Whether `key` gets onto the relay: the relay asks dined first.
async fn reaches_relay(key: SecretKey, relay: &RelayUrl) -> bool {
    let ep = net::client_endpoint_on(key, vec![relay.clone()])
        .await
        .unwrap();
    let online = tokio::time::timeout(Duration::from_secs(10), ep.online())
        .await
        .is_ok();
    ep.close().await;
    online
}

#[tokio::test]
async fn devices_get_onto_the_fleets_own_relay_and_revoked_ones_do_not() {
    let r = relays();
    let relay: RelayUrl = r.old.url.clone();
    let w = World::start_with(vec![
        ("DINE_RELAY".into(), relay.to_string()),
        ("DINE_RELAY_ACCESS".into(), r.access.clone()),
    ]);

    // The machine itself is a member: it gets onto the relay and says so.
    let deadline = Instant::now() + Duration::from_secs(30);
    let machine = loop {
        let m = w.d.machine().await;
        if m.relay == relay.to_string() {
            break m;
        }
        assert!(Instant::now() < deadline, "{m:?}\n{}", w.d.log());
        tokio::time::sleep(Duration::from_millis(200)).await;
    };

    // A device added on the machine reaches it through the relay.
    let phone = SecretKey::generate();
    w.d.add_device(&phone, "phone");
    let ep = net::client_endpoint_on(phone.clone(), vec![relay.clone()])
        .await
        .unwrap();
    let conn = tokio::time::timeout(
        Duration::from_secs(20),
        net::connect(&ep, &machine, CLIENT_ALPN),
    )
    .await
    .expect("connect timed out")
    .unwrap();
    // Through the relay, the device's link to the machine is post-quantum
    // (docs/notes/post-quantum.md), and dined says so.
    assert_eq!(
        net::key_exchange(&conn),
        Some(rustls::NamedGroup::X25519MLKEM768)
    );
    let said = format!(
        "connection from {} (dine/client/1): key exchange X25519MLKEM768",
        phone.public().fmt_short()
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while !w.d.log().contains(&said) {
        assert!(Instant::now() < deadline, "no {said:?} in\n{}", w.d.log());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let listed = Client::from_stream(net::open_stream(&conn).await.unwrap())
        .request(&Request::List)
        .await
        .unwrap();
    assert!(matches!(listed, Response::Workspaces { .. }), "{listed:?}");
    ep.close().await;

    // Once revoked, the device's next connection to the relay is refused.
    assert!(reaches_relay(phone.clone(), &relay).await);
    w.d.cli(&["revoke", &phone.public().to_string()]);
    assert!(!reaches_relay(phone, &relay).await);
}

/// A relay that cannot reach dined's access check fails closed: a device
/// of the fleet, let onto the fleet's relay, is refused by one whose check
/// nothing answers.
#[tokio::test]
async fn a_relay_that_cannot_reach_its_access_check_lets_nobody_in() {
    let r = relays();
    let relay: RelayUrl = r.old.url.clone();
    let closed: RelayUrl = r.closed.url.clone();
    let w = World::start_with(vec![
        ("DINE_RELAY".into(), relay.to_string()),
        ("DINE_RELAY_ACCESS".into(), r.access.clone()),
    ]);
    let _ = w.d.machine().await;
    let phone = SecretKey::generate();
    w.d.add_device(&phone, "phone");
    assert!(reaches_relay(phone.clone(), &relay).await, "{}", w.d.log());
    // The closed relay is up and answering, so a refusal is its doing.
    let status = http_status(&closed).await;
    assert!(
        status.starts_with("HTTP/1.1 "),
        "{closed} answers {status:?}"
    );
    assert!(!reaches_relay(phone, &closed).await);
}

/// The status line `relay` answers a plain `GET /` with.
async fn http_status(relay: &RelayUrl) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let addr = (relay.host_str().unwrap(), relay.port().unwrap());
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    s.write_all(b"GET / HTTP/1.1\r\nHost: relay\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut buf = vec![0u8; 64];
    let n = tokio::time::timeout(Duration::from_secs(5), s.read(&mut buf))
        .await
        .unwrap()
        .unwrap();
    String::from_utf8_lossy(&buf[..n])
        .lines()
        .next()
        .unwrap_or("")
        .to_owned()
}

/// A new phone or browser, on the relay only as browsers are, with a key
/// the fleet has never seen and the owner let onto the relay by name
/// (`dine relay admit`): its pair request reaches dined, which answers
/// with the code to show, within 3 seconds; approved, it is a device of
/// the fleet on the same relay (docs/pairing.md).
#[tokio::test]
async fn a_device_not_in_the_fleet_gets_a_code_through_the_fleets_own_relay() {
    let r = relays();
    let relay: RelayUrl = r.old.url.clone();
    let w = World::start_with(vec![
        ("DINE_RELAY".into(), relay.to_string()),
        ("DINE_RELAY_ACCESS".into(), r.access.clone()),
    ]);
    let deadline = Instant::now() + Duration::from_secs(30);
    let machine = loop {
        let m = w.d.machine().await;
        if m.relay == relay.to_string() {
            break m;
        }
        assert!(Instant::now() < deadline, "{m:?}\n{}", w.d.log());
        tokio::time::sleep(Duration::from_millis(200)).await;
    };

    let phone = SecretKey::generate();
    w.d.cli(&["relay", "admit", &phone.public().to_string()]);
    let started = Instant::now();
    let ep = net::client_endpoint_on(phone.clone(), vec![relay.clone()])
        .await
        .unwrap();
    let asked = async {
        let conn = net::connect(&ep, &machine, PAIR_ALPN).await?;
        let r = Client::from_stream(net::open_stream(&conn).await?)
            .request(&Request::PairStart {
                name: "iPhone app".into(),
            })
            .await?;
        anyhow::Ok((conn, r))
    };
    let (pair, r) = tokio::time::timeout(Duration::from_secs(3), asked)
        .await
        .unwrap_or_else(|_| panic!("no code within 3 s\n{}", w.d.log()))
        .unwrap();
    let Response::PairStarted {
        device_code,
        user_code,
        ..
    } = r
    else {
        panic!("{r:?}")
    };
    assert!(started.elapsed() < Duration::from_secs(3));

    // Someone signed in approves the code; the device, still on the relay,
    // hears so and then uses the fleet like any device.
    let r =
        w.d.request(Request::PairDecide {
            code: user_code,
            approve: true,
            key: None,
        })
        .await;
    assert!(matches!(r, Response::Ok), "{r:?}");
    let polled = Client::from_stream(net::open_stream(&pair).await.unwrap())
        .request(&Request::PairPoll { device_code })
        .await
        .unwrap();
    assert!(
        matches!(&polled, Response::PairStatus { status } if status == "admitted"),
        "{polled:?}"
    );
    let conn = tokio::time::timeout(
        Duration::from_secs(10),
        net::connect(&ep, &machine, CLIENT_ALPN),
    )
    .await
    .expect("connect timed out")
    .unwrap();
    let listed = Client::from_stream(net::open_stream(&conn).await.unwrap())
        .request(&Request::List)
        .await
        .unwrap();
    assert!(matches!(listed, Response::Workspaces { .. }), "{listed:?}");
    ep.close().await;
}

#[tokio::test]
async fn dine_relay_set_moves_a_machine_onto_the_fleet_relay() {
    let r = relays();
    let old: RelayUrl = r.old.url.clone();
    let new: RelayUrl = r.new.url.clone();
    // The access check answers for both relays, which share one port.
    let w = World::start_with(vec![
        ("DINE_RELAY".into(), old.to_string()),
        ("DINE_RELAY_ACCESS".into(), r.access.clone()),
    ]);
    announced(&w, &old).await;

    let out = w.d.cli(&["relay", "set", new.as_str()]);
    assert!(out.status.success());
    let machine = announced(&w, &new).await;

    // A device that knows only the new relay reaches the machine there.
    let phone = SecretKey::generate();
    w.d.add_device(&phone, "phone");
    let ep = net::client_endpoint_on(phone, vec![new.clone()])
        .await
        .unwrap();
    let conn = tokio::time::timeout(
        Duration::from_secs(20),
        net::connect(&ep, &machine, CLIENT_ALPN),
    )
    .await
    .expect("connect timed out")
    .unwrap();
    let fleet = Client::from_stream(net::open_stream(&conn).await.unwrap())
        .request(&Request::Fleet)
        .await
        .unwrap();
    match fleet {
        Response::Fleet { relay, .. } => assert_eq!(relay, Some(new.to_string())),
        other => panic!("{other:?}"),
    }
    ep.close().await;

    // Nothing stays connected to the old relay: iroh drops a relay that is
    // no longer home after a minute without traffic.
    let old_port = old.port().unwrap();
    let deadline = Instant::now() + Duration::from_secs(120);
    while connections_to(old_port) > 0 {
        assert!(
            Instant::now() < deadline,
            "still connected to the old relay\n{}",
            w.d.log()
        );
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    assert!(connections_to(new.port().unwrap()) > 0, "on the new relay");
}

/// Established TCP connections to `port` on this host, from /proc/net.
fn connections_to(port: u16) -> usize {
    let port = format!(":{port:04X}");
    ["/proc/net/tcp", "/proc/net/tcp6"]
        .iter()
        .filter_map(|f| std::fs::read_to_string(f).ok())
        .flat_map(|t| t.lines().skip(1).map(str::to_owned).collect::<Vec<_>>())
        .filter(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            f.len() > 3 && f[2].ends_with(&port) && f[3] == "01"
        })
        .count()
}

#[tokio::test]
async fn a_connection_busy_through_the_move_leaves_dined_nothing_on_the_old_relay() {
    let r = relays();
    let old: RelayUrl = r.old.url.clone();
    let new: RelayUrl = r.new.url.clone();
    let w = World::start_with(vec![
        ("DINE_RELAY".into(), old.to_string()),
        ("DINE_RELAY_ACCESS".into(), r.access.clone()),
    ]);
    let machine = announced(&w, &old).await;

    // A device (or another machine's cached control-plane link) keeps one
    // connection busy from before the move until after it.
    let phone = SecretKey::generate();
    w.d.add_device(&phone, "phone");
    let ep = net::client_endpoint_on(phone, vec![old.clone()])
        .await
        .unwrap();
    let conn = net::connect(&ep, &machine, CLIENT_ALPN).await.unwrap();
    let busy = tokio::spawn(async move {
        loop {
            let Ok(s) = net::open_stream(&conn).await else {
                return;
            };
            let _ = Client::from_stream(s).request(&Request::List).await;
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    });

    assert!(w.d.cli(&["relay", "set", new.as_str()]).status.success());
    announced(&w, &new).await;

    let old_port = old.port().unwrap();
    let deadline = Instant::now() + Duration::from_secs(100);
    while sockets_of(w.d.pid(), old_port) > 0 {
        assert!(
            Instant::now() < deadline,
            "dined still holds a connection to the old relay\n{}",
            w.d.log()
        );
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    busy.abort();
    ep.close().await;
}

/// This machine once it announces `relay`. Moving onto another relay
/// restarts dined in place (daemon/relay.rs), so for a moment it does not
/// answer: the wait goes on through that.
async fn announced(w: &World, relay: &RelayUrl) -> dine_proto::MachineInfo {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let m = w.d.try_machine().await;
        if let Some(m) = &m
            && m.relay == relay.to_string()
        {
            return m.clone();
        }
        assert!(Instant::now() < deadline, "{m:?}\n{}", w.d.log());
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Established TCP connections to `port` that process `pid` holds.
fn sockets_of(pid: u32, port: u16) -> usize {
    let inodes: std::collections::HashSet<String> = std::fs::read_dir(format!("/proc/{pid}/fd"))
        .map(|d| {
            d.filter_map(|e| std::fs::read_link(e.ok()?.path()).ok())
                .filter_map(|l| {
                    let l = l.to_string_lossy().into_owned();
                    Some(l.strip_prefix("socket:[")?.strip_suffix(']')?.to_owned())
                })
                .collect()
        })
        .unwrap_or_default();
    let port = format!(":{port:04X}");
    ["/proc/net/tcp", "/proc/net/tcp6"]
        .iter()
        .filter_map(|f| std::fs::read_to_string(f).ok())
        .flat_map(|t| t.lines().skip(1).map(str::to_owned).collect::<Vec<_>>())
        .filter(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            f.len() > 9 && f[2].ends_with(&port) && f[3] == "01" && inodes.contains(f[9])
        })
        .count()
}
