//! Through a real iroh-relay, the one dine pins, asking a real dined who
//! may use it (docs/design/exposure.md#the-relay). Devices here reach
//! others only through the relay, never directly, as a browser does.
use crate::common;
use common::fake::World;
use common::relay::{Relay, dial, endpoint, free_port, on_relay};
use dine::net::CLIENT_ALPN;
use dine_proto::{Request, Response};
use iroh::SecretKey;
use std::time::{Duration, Instant};

/// An ALPN two test endpoints talk on, to see whether the relay carries
/// their packets at all.
const ECHO: &[u8] = b"test/echo/1";

struct Fleet {
    w: World,
    relay: Relay,
    machine: dine_proto::MachineInfo,
}

/// A dined on its own relay, answering that relay's access checks, able
/// to restart it (`systemctl --user restart dine-relay.service`).
async fn fleet_on_relay() -> Fleet {
    let access = format!("127.0.0.1:{}", free_port());
    let relay = Relay::start(&access);
    let w = World::start_with(vec![
        ("DINE_RELAY".into(), relay.url.to_string()),
        ("DINE_RELAY_ACCESS".into(), access),
        (
            "DINE_SYSTEMCTL".into(),
            relay.systemctl().display().to_string(),
        ),
    ]);
    let deadline = Instant::now() + Duration::from_secs(30);
    let machine = loop {
        let m = w.d.machine().await;
        if m.relay == relay.url.to_string() {
            break m;
        }
        assert!(Instant::now() < deadline, "{m:?}\n{}", w.d.log());
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    Fleet { w, relay, machine }
}

/// Answers every stream on `ep`'s echo ALPN with what it was sent.
fn serve_echo(ep: iroh::Endpoint) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(inc) = ep.accept().await {
            tokio::spawn(async move {
                let Ok(conn) = inc.await else { return };
                while let Ok((mut send, mut recv)) = conn.accept_bi().await {
                    let Ok(b) = recv.read_to_end(1 << 20).await else {
                        return;
                    };
                    let _ = send.write_all(&b).await;
                    let _ = send.finish();
                }
            });
        }
    })
}

/// Whether `from` reaches `to`'s echo through the relay.
async fn echoes(from: &iroh::Endpoint, to: iroh::EndpointId, relay: &iroh::RelayUrl) -> bool {
    let r = async {
        let conn = dial(from, to, relay, ECHO).await?;
        let (mut send, mut recv) = conn.open_bi().await?;
        send.write_all(b"ping").await?;
        send.finish()?;
        let got = tokio::time::timeout(Duration::from_secs(5), recv.read_to_end(64)).await??;
        anyhow::Ok(got == b"ping")
    };
    matches!(
        tokio::time::timeout(Duration::from_secs(15), r).await,
        Ok(Ok(true))
    )
}

/// The relay is not open: keys the fleet does not know get nowhere, not
/// even to each other, however many come.
#[tokio::test]
async fn strangers_cannot_use_the_fleets_relay_even_between_themselves() {
    let f = fleet_on_relay().await;
    {
        let a = endpoint(SecretKey::generate(), &f.relay.url, &[ECHO]).await;
        let b = endpoint(SecretKey::generate(), &f.relay.url, &[ECHO]).await;
        assert!(!on_relay(&a).await, "a stranger got onto the relay");
        let _echo = serve_echo(b.clone());
        assert!(
            !echoes(&a, b.id(), &f.relay.url).await,
            "two strangers talk through the fleet's relay"
        );
        // Nor can a stranger reach dined through it.
        let c = dial(&a, f.machine.id.parse().unwrap(), &f.relay.url, CLIENT_ALPN).await;
        assert!(c.is_err(), "a stranger reached dined");
    }
}

/// A device of the fleet talks through the relay; once revoked, the link
/// it already had on the relay is dropped too, not only its next one.
#[tokio::test]
async fn a_revoked_device_is_dropped_from_the_relay_at_once() {
    let f = fleet_on_relay().await;
    let (phone, tablet) = (SecretKey::generate(), SecretKey::generate());
    f.w.d.add_device(&phone, "phone");
    f.w.d.add_device(&tablet, "tablet");
    let p = endpoint(phone.clone(), &f.relay.url, &[ECHO]).await;
    let t = endpoint(tablet.clone(), &f.relay.url, &[ECHO]).await;
    assert!(on_relay(&p).await && on_relay(&t).await, "{}", f.w.d.log());
    let _echo = serve_echo(t.clone());
    assert!(
        echoes(&p, t.id(), &f.relay.url).await,
        "members talk through it"
    );
    // dined itself, through the relay only.
    let conn = dial(&p, f.machine.id.parse().unwrap(), &f.relay.url, CLIENT_ALPN)
        .await
        .unwrap();
    let r = dine::client::Client::from_stream(dine::net::open_stream(&conn).await.unwrap())
        .request(&Request::List)
        .await
        .unwrap();
    assert!(matches!(r, Response::Workspaces { .. }), "{r:?}");

    f.w.d.cli(&["revoke", &phone.public().to_string()]);
    let deadline = Instant::now() + Duration::from_secs(30);
    while echoes(&p, t.id(), &f.relay.url).await {
        assert!(
            Instant::now() < deadline,
            "the revoked phone still uses the relay\n{}",
            f.w.d.log()
        );
    }
    // The tablet, still a member, is back on the relay.
    assert!(on_relay(&t).await);
}

/// What a relay operator sees and can do: a proxy in front of the relay
/// that records every WebSocket message both ways, unmasked, exactly as
/// the relay process reads them, and that can change the device's
/// messages or replay its whole connection.
mod operator {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

    #[derive(Default)]
    pub struct Seen {
        /// Every message's payload, as the relay reads it.
        pub payloads: Mutex<Vec<Vec<u8>>>,
        /// Each connection's bytes from the device, as sent.
        pub raw: Mutex<Vec<Vec<u8>>>,
        /// While set, the last byte of every larger message from the
        /// device is flipped on its way to the relay.
        pub tamper: AtomicBool,
    }

    impl Seen {
        pub fn contains(&self, needle: &[u8]) -> bool {
            self.payloads
                .lock()
                .unwrap()
                .iter()
                .any(|p| p.windows(needle.len()).any(|w| w == needle))
        }
    }

    /// A proxy on a port of its own in front of the relay on `relay_port`.
    pub async fn proxy(relay_port: u16) -> (u16, Arc<Seen>) {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let seen = Arc::new(Seen::default());
        let s = seen.clone();
        tokio::spawn(async move {
            while let Ok((dev, _)) = l.accept().await {
                let Ok(relay) = tokio::net::TcpStream::connect(("127.0.0.1", relay_port)).await
                else {
                    continue;
                };
                let (dr, dw) = dev.into_split();
                let (rr, rw) = relay.into_split();
                let idx = {
                    let mut raw = s.raw.lock().unwrap();
                    raw.push(Vec::new());
                    raw.len() - 1
                };
                tokio::spawn(pipe(dr, rw, s.clone(), Some(idx)));
                tokio::spawn(pipe(rr, dw, s.clone(), None));
            }
        });
        (port, seen)
    }

    /// Copies one direction: the HTTP head as is, then WebSocket frames,
    /// each payload recorded unmasked. `from_device` is the index of the
    /// connection's raw record when this is the device's side.
    async fn pipe(
        mut r: impl AsyncRead + Unpin,
        mut w: impl AsyncWrite + Unpin,
        seen: Arc<Seen>,
        from_device: Option<usize>,
    ) -> std::io::Result<()> {
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            let b = r.read_u8().await?;
            head.push(b);
        }
        w.write_all(&head).await?;
        if let Some(i) = from_device {
            seen.raw.lock().unwrap()[i].extend_from_slice(&head);
        }
        loop {
            let mut h = [0u8; 2];
            r.read_exact(&mut h).await?;
            let mut frame = h.to_vec();
            let masked = h[1] & 0x80 != 0;
            let len = match h[1] & 0x7f {
                126 => {
                    let n = r.read_u16().await?;
                    frame.extend_from_slice(&n.to_be_bytes());
                    n as usize
                }
                127 => {
                    let n = r.read_u64().await?;
                    frame.extend_from_slice(&n.to_be_bytes());
                    n as usize
                }
                n => n as usize,
            };
            let mut key = [0u8; 4];
            if masked {
                r.read_exact(&mut key).await?;
                frame.extend_from_slice(&key);
            }
            let mut payload = vec![0u8; len];
            r.read_exact(&mut payload).await?;
            let mut plain: Vec<u8> = payload
                .iter()
                .enumerate()
                .map(|(i, b)| if masked { b ^ key[i % 4] } else { *b })
                .collect();
            if let Some(i) = from_device {
                let mut raw = seen.raw.lock().unwrap();
                raw[i].extend_from_slice(&frame);
                raw[i].extend_from_slice(&payload);
            }
            seen.payloads.lock().unwrap().push(plain.clone());
            if from_device.is_some() && seen.tamper.load(SeqCst) && plain.len() > 60 {
                *plain.last_mut().unwrap() ^= 0x01;
            }
            let out: Vec<u8> = plain
                .iter()
                .enumerate()
                .map(|(i, b)| if masked { b ^ key[i % 4] } else { *b })
                .collect();
            w.write_all(&frame).await?;
            w.write_all(&out).await?;
        }
    }
}

/// The relay forwards what it cannot read or change: a device's request
/// and dined's answer never appear in what the relay reads; a changed
/// packet is dropped, never delivered changed, and once the change stops
/// the same request is answered rightly.
#[tokio::test]
async fn the_relay_cannot_read_or_alter_what_a_device_and_dined_say() {
    let f = fleet_on_relay().await;
    let (port, seen) = operator::proxy(f.relay.port).await;
    let via: iroh::RelayUrl = format!("http://127.0.0.1:{port}").parse().unwrap();
    let phone = SecretKey::generate();
    f.w.d.add_device(&phone, "phone");
    let ep = endpoint(phone, &via, &[]).await;
    let conn = dial(&ep, f.machine.id.parse().unwrap(), &via, CLIENT_ALPN)
        .await
        .unwrap();
    let ask = |r: Request| {
        let conn = conn.clone();
        async move {
            dine::client::Client::from_stream(dine::net::open_stream(&conn).await?)
                .request(&r)
                .await
        }
    };
    const MARKER: &str = "operator-must-not-read-this-7f3a";
    let r = ask(Request::AddClient {
        key: SecretKey::generate().public().to_string(),
        name: MARKER.into(),
        gateway: false,
    })
    .await
    .unwrap();
    assert!(
        matches!(&r, Response::Error { message } if message == "not allowed"),
        "{r:?}"
    );
    let r = ask(Request::Fleet).await.unwrap();
    let Response::Fleet { machines, .. } = r else {
        panic!("{r:?}")
    };
    assert!(
        !seen.payloads.lock().unwrap().is_empty(),
        "nothing went through the relay"
    );
    for plain in [
        MARKER.as_bytes(),
        b"not allowed",
        machines[0].name.as_bytes(),
        b"add_client",
    ] {
        assert!(
            !seen.contains(plain),
            "the relay read {:?}",
            String::from_utf8_lossy(plain)
        );
    }

    seen.tamper.store(true, std::sync::atomic::Ordering::SeqCst);
    let pending = tokio::spawn(ask(Request::Fleet));
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert!(!pending.is_finished(), "a changed packet was delivered");
    seen.tamper
        .store(false, std::sync::atomic::Ordering::SeqCst);
    let r = tokio::time::timeout(Duration::from_secs(30), pending)
        .await
        .expect("never answered once the change stopped")
        .unwrap()
        .unwrap();
    assert!(
        matches!(&r, Response::Fleet { machines: m, .. } if m[0].id == f.machine.id),
        "{r:?}"
    );
}

/// A relay operator who recorded a device's whole connection and plays it
/// back gets nowhere: the relay asks every connection to sign a fresh
/// challenge, so the old signature fails, and dined sees no new
/// connection from the device.
#[tokio::test]
async fn a_replayed_connection_is_refused() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let f = fleet_on_relay().await;
    let (port, seen) = operator::proxy(f.relay.port).await;
    let via: iroh::RelayUrl = format!("http://127.0.0.1:{port}").parse().unwrap();
    let phone = SecretKey::generate();
    f.w.d.add_device(&phone, "phone");
    let ep = endpoint(phone.clone(), &via, &[]).await;
    let conn = dial(&ep, f.machine.id.parse().unwrap(), &via, CLIENT_ALPN)
        .await
        .unwrap();
    let r = dine::client::Client::from_stream(dine::net::open_stream(&conn).await.unwrap())
        .request(&Request::List)
        .await
        .unwrap();
    assert!(matches!(r, Response::Workspaces { .. }), "{r:?}");
    ep.close().await;
    let recorded = seen.raw.lock().unwrap()[0].clone();
    let line = format!("connection from {}", phone.public().fmt_short());
    let before = f.w.d.log().matches(&line).count();
    assert!(before > 0, "{}", f.w.d.log());

    let mut replay = tokio::net::TcpStream::connect(("127.0.0.1", f.relay.port))
        .await
        .unwrap();
    let _ = replay.write_all(&recorded).await;
    // The relay closes it rather than taking the old signature.
    let mut sink = Vec::new();
    let closed = tokio::time::timeout(Duration::from_secs(15), replay.read_to_end(&mut sink)).await;
    assert!(
        closed.is_ok(),
        "the relay kept the replayed connection open"
    );
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(
        f.w.d.log().matches(&line).count(),
        before,
        "dined took a replayed connection"
    );
}

/// The roles people have hold through the relay as on the machine: a
/// device passing on a signed-in person's request (as another machine's
/// web app gateway does) gets that person's role from this machine's
/// list, whatever role the request claims.
#[tokio::test]
async fn roles_hold_over_the_relay_whatever_a_request_claims() {
    use dine_proto::profile::{ProfileChange, Role};
    let f = fleet_on_relay().await;
    let (alice, bob, carol) = ("alice@example.com", "bob@example.com", "carol@example.com");
    for (who, role) in [(alice, "owner"), (bob, "member"), (carol, "viewer")] {
        f.w.d.cli(&["user", "add", who, "--role", role]);
    }
    let gw = SecretKey::generate();
    f.w.d.cli(&[
        "device",
        "add",
        &gw.public().to_string(),
        "--name",
        "gateway",
        "--gateway",
    ]);
    let ep = endpoint(gw, &f.relay.url, &[]).await;
    let conn = dial(
        &ep,
        f.machine.id.parse().unwrap(),
        &f.relay.url,
        CLIENT_ALPN,
    )
    .await
    .unwrap();
    let as_ = |email: &str, request: Request| {
        let conn = conn.clone();
        let req = Request::AsUser {
            email: email.into(),
            // Every request claims the owner's role: only the list counts.
            role: Role::Owner,
            request: Box::new(request),
            profile_head: None,
        };
        async move {
            dine::client::Client::from_stream(dine::net::open_stream(&conn).await.unwrap())
                .request(&req)
                .await
                .unwrap()
        }
    };
    let refused = |r: &Response| matches!(r, Response::Error { .. });
    let me = as_(carol, Request::Me).await;
    assert!(
        matches!(
            me,
            Response::Me {
                role: Role::Viewer,
                ..
            }
        ),
        "{me:?}"
    );
    let files = || Request::ProfileUpdate {
        change: ProfileChange::PutFiles {
            files: [(".claude/CLAUDE.md".to_owned(), "rules".to_owned())].into(),
        },
    };
    assert!(
        refused(&as_(carol, files()).await),
        "a viewer changed files"
    );
    let r = as_(bob, files()).await;
    assert!(!refused(&r), "a member's own files: {r:?}");
    let rename = || Request::RenameMachine {
        machine: f.machine.id.clone(),
        name: "renamed".into(),
    };
    assert!(
        refused(&as_(carol, rename()).await),
        "a viewer renamed the machine"
    );
    assert!(
        refused(&as_(bob, rename()).await),
        "a member renamed the machine"
    );
    let r = as_(alice, rename()).await;
    assert!(!refused(&r), "the owner: {r:?}");
    let r = as_("mallory@example.com", Request::List).await;
    assert!(refused(&r), "someone not listed: {r:?}");
}

/// A live check of a deployed relay from outside, by hand:
/// `DINE_LIVE_RELAY=https://relay.example.com cargo test -p dine --test it relay_live::a_live_relay -- --ignored`.
/// A fresh key, which no fleet has, must not get on.
#[tokio::test]
#[ignore = "checks a deployed relay: set DINE_LIVE_RELAY"]
async fn a_live_relay_refuses_a_stranger() {
    let url: iroh::RelayUrl = std::env::var("DINE_LIVE_RELAY")
        .expect("DINE_LIVE_RELAY")
        .parse()
        .unwrap();
    // First, that this network reaches the relay with its real
    // certificate: a refusal behind a TLS-intercepting proxy proves nothing.
    let host = url.host_str().unwrap();
    dine::relay_host::https_answers(host)
        .await
        .unwrap_or_else(|e| {
            panic!("cannot reach {host} with a valid certificate from here: {e:#}")
        });
    let ep = endpoint(SecretKey::generate(), &url, &[]).await;
    assert!(!on_relay(&ep).await, "a stranger got onto {url}");
}
