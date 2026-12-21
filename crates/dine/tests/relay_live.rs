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
