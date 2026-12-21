//! The iroh side of dined: identity, relays and the accept loop.

use crate::api;
use crate::authz::Principal;
use crate::daemon::Daemon;
use iroh::endpoint::{Connection, QuicTransportConfig, presets};
use iroh::{Endpoint, RelayMode, RelayUrl, SecretKey};
use std::sync::Arc;

pub const CLIENT_ALPN: &[u8] = b"dine/client/1";
pub const PREVIEW_ALPN: &[u8] = b"dine/preview/1";
pub const JOIN_ALPN: &[u8] = b"dine/join/1";
pub const FLEET_ALPN: &[u8] = b"dine/fleet/1";
/// A device not yet in the fleet asking to join (docs/pairing.md).
pub const PAIR_ALPN: &[u8] = b"dine/pair/1";

/// n0's public relays, written without the trailing dot that iroh's
/// defaults carry: Safari rejects the TLS certificate for the dotted name.
const DEFAULT_RELAYS: &[&str] = &[
    "https://euc1-1.relay.n0.iroh.link",
    "https://use1-1.relay.n0.iroh.link",
    "https://usw1-1.relay.n0.iroh.link",
    "https://aps1-1.relay.n0.iroh.link",
];

/// The relays an endpoint uses: the fleet relay when one is set (then
/// nothing else, so no traffic goes to n0's relays), else `DINE_RELAY`,
/// else n0's public relays.
pub fn relays(fleet: Option<&str>) -> anyhow::Result<Vec<RelayUrl>> {
    relays_from(fleet, std::env::var("DINE_RELAY").ok().as_deref())
}

/// [`relays`] with `DINE_RELAY`'s value given.
pub fn relays_from(fleet: Option<&str>, env: Option<&str>) -> anyhow::Result<Vec<RelayUrl>> {
    match fleet.or(env) {
        Some(r) => Ok(vec![r.parse()?]),
        None => Ok(DEFAULT_RELAYS
            .iter()
            .map(|r| r.parse().expect("valid relay url"))
            .collect()),
    }
}

/// Whether `url` can be the fleet relay: an https URL with a host name
/// (browsers reach relays only over `wss:`), or plain http on a loopback
/// address, for a relay in dev mode on this machine.
pub fn check_fleet_relay(url: &str) -> anyhow::Result<RelayUrl> {
    let parsed: RelayUrl = url
        .parse()
        .map_err(|_| anyhow::anyhow!("{url:?} is not a URL"))?;
    let loopback = matches!(parsed.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"));
    let https = parsed.scheme() == "https" && parsed.host_str().is_some_and(|h| !h.is_empty());
    if !(https || parsed.scheme() == "http" && loopback) {
        anyhow::bail!("a fleet relay is an https:// URL, such as https://relay.example.com");
    }
    Ok(parsed)
}

/// Binds the endpoint without any address lookup service: clients learn
/// the relay URL from `dine web-config`, an invite and the fleet list.
pub async fn bind(key: SecretKey, relays: Vec<RelayUrl>) -> anyhow::Result<Endpoint> {
    let ep = Endpoint::builder(presets::Empty)
        .crypto_provider(dine_tls::provider())
        .secret_key(key)
        .relay_mode(RelayMode::custom(relays))
        .alpns(
            [CLIENT_ALPN, PREVIEW_ALPN, JOIN_ALPN, FLEET_ALPN, PAIR_ALPN]
                .iter()
                .map(|a| a.to_vec())
                .collect(),
        )
        .bind()
        .await?;
    Ok(ep)
}

pub async fn accept_loop(d: Arc<Daemon>, ep: Endpoint) {
    while let Some(incoming) = ep.accept().await {
        let d = d.clone();
        tokio::spawn(async move {
            let conn = match incoming.await {
                Ok(c) => c,
                Err(e) => return tracing::debug!("handshake failed: {e}"),
            };
            if let Err(e) = serve_connection(d, conn).await {
                tracing::debug!("connection ended: {e:#}");
            }
        });
    }
}

/// Devices asking to join that may be connected at once, and how long
/// and how much each may ask: about one request every 5 seconds while
/// its code lasts (`handoff_auth::DEVICE_TTL_MS`), with room to spare.
const MAX_PAIRING_CONNS: usize = 16;
static PAIRING_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(MAX_PAIRING_CONNS);
const PAIRING_FOR: std::time::Duration = std::time::Duration::from_secs(11 * 60);
const PAIRING_STREAMS: usize = 300;
/// A pair connection that asks nothing for this long is closed, so idle
/// connections cannot hold the slots (a device asks every 5 to 15 s).
const PAIRING_IDLE: std::time::Duration = std::time::Duration::from_secs(20);

/// How long a joining machine has to send its one request and get the
/// answer.
const JOIN_DEADLINE: std::time::Duration = std::time::Duration::from_secs(15);

/// Machines joining that may be mid-request at once.
const MAX_NEWCOMERS: usize = 8;
static NEWCOMER_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(MAX_NEWCOMERS);

async fn serve_connection(d: Arc<Daemon>, conn: Connection) -> anyhow::Result<()> {
    let remote = conn.remote_id();
    let principal = match conn.alpn() {
        a if a == CLIENT_ALPN && d.is_client(&remote) => Principal::Client(remote),
        a if a == JOIN_ALPN => Principal::Joining,
        a if a == PAIR_ALPN => Principal::Pairing(remote),
        a if a == FLEET_ALPN && d.is_machine(&remote) => Principal::Machine(remote),
        a if a == PREVIEW_ALPN && !d.grants_for(&remote).is_empty() => {
            Principal::Preview(d.grants_for(&remote))
        }
        _ => {
            conn.close(1u32.into(), b"not a member");
            anyhow::bail!("refused {remote}: not a fleet client");
        }
    };
    // X25519 here means the other end is a build from before the
    // post-quantum change (docs/notes/post-quantum.md). Only members get a
    // line at info: anyone who knows the machine id may join or pair.
    let line = format!(
        "connection from {} ({}): key exchange {}",
        remote.fmt_short(),
        String::from_utf8_lossy(conn.alpn()),
        key_exchange(&conn).map_or("unknown".into(), |g| format!("{g:?}")),
    );
    match principal {
        Principal::Joining | Principal::Pairing(_) => tracing::debug!("{line}"),
        _ => tracing::info!("{line}"),
    }
    if principal == Principal::Joining {
        // Anyone who knows the machine id can get here: one request per
        // connection, and only a few connections at a time.
        let Ok(_slot) = NEWCOMER_SLOTS.try_acquire() else {
            conn.close(3u32.into(), b"busy");
            anyhow::bail!("refused {remote}: too many join connections");
        };
        // One deadline for the whole request, so a stranger holds a slot
        // for seconds, not the minute the steps' own timeouts add up to.
        let asked = async {
            let (send, recv) = conn.accept_bi().await?;
            api::serve(d, principal, Some(remote), tokio::io::join(recv, send)).await
        };
        tokio::time::timeout(JOIN_DEADLINE, asked).await??;
        // Closing now could drop the reply in flight: let the client close first.
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), conn.closed()).await;
        conn.close(0u32.into(), b"done");
        return Ok(());
    }
    if let Principal::Pairing(_) = principal {
        // Anyone who knows the machine id can get here too: few at once,
        // each for a while and a bounded number of requests.
        let Ok(_slot) = PAIRING_SLOTS.try_acquire() else {
            conn.close(3u32.into(), b"busy");
            anyhow::bail!("refused {remote}: too many pairing connections");
        };
        let serve = async {
            for _ in 0..PAIRING_STREAMS {
                let (send, recv) = tokio::time::timeout(PAIRING_IDLE, conn.accept_bi()).await??;
                api::serve(
                    d.clone(),
                    principal.clone(),
                    Some(remote),
                    tokio::io::join(recv, send),
                )
                .await?;
            }
            anyhow::Ok(())
        };
        let _ = tokio::time::timeout(PAIRING_FOR, serve).await;
        conn.close(0u32.into(), b"done");
        return Ok(());
    }
    // Revoking a device, or the device that granted a preview, closes these at once.
    d.track_connection(remote, conn.clone());
    loop {
        let (send, recv) = conn.accept_bi().await?;
        // Each request of a device: when, and how it reached this machine.
        if let Principal::Client(k) = &principal {
            d.device_used(*k, crate::device_use::via(&conn));
        }
        let (d, principal) = (d.clone(), principal.clone());
        tokio::spawn(async move {
            if let Err(e) =
                api::serve(d, principal, Some(remote), tokio::io::join(recv, send)).await
            {
                tracing::debug!("stream ended: {e:#}");
            }
        });
    }
}

/// An endpoint for the client side: no ALPNs to accept.
/// How long a client's connection may go unheard before it counts as dead.
/// iroh sends a keep-alive every 5 s, so a live machine is heard from well
/// within it. A machine killed without closing its connections (out of
/// memory) is noticed after this rather than QUIC's default 30 s, which is
/// how long the LAN gateway would otherwise keep sending browsers' streams
/// down a dead link.
const DEAD_AFTER: std::time::Duration = std::time::Duration::from_secs(10);

pub async fn client_endpoint(key: SecretKey) -> anyhow::Result<Endpoint> {
    client_endpoint_on(key, relays(None)?).await
}

/// A client endpoint on the given relays, such as the fleet relay.
pub async fn client_endpoint_on(key: SecretKey, relays: Vec<RelayUrl>) -> anyhow::Result<Endpoint> {
    let transport = QuicTransportConfig::builder()
        .max_idle_timeout(Some(DEAD_AFTER.try_into()?))
        .build();
    Ok(Endpoint::builder(presets::Empty)
        .crypto_provider(dine_tls::provider())
        .secret_key(key)
        .relay_mode(RelayMode::custom(relays))
        .transport_config(transport)
        .bind()
        .await?)
}

/// The key exchange `conn`'s handshake negotiated: X25519MLKEM768 between
/// two current builds, X25519 with a build from before
/// (docs/notes/post-quantum.md).
pub fn key_exchange(conn: &Connection) -> Option<rustls::NamedGroup> {
    conn.handshake_data()?
        .downcast::<noq_proto::crypto::rustls::HandshakeData>()
        .ok()?
        .negotiated_key_exchange_group
}

pub async fn connect(
    ep: &Endpoint,
    machine: &dine_proto::MachineInfo,
    alpn: &[u8],
) -> anyhow::Result<Connection> {
    connect_via(ep, machine, alpn, None).await
}

/// Dials `machine` through `via`, the fleet relay an endpoint was built
/// on, instead of the relay the machine announced (see [`dial_addr`]).
pub async fn connect_via(
    ep: &Endpoint,
    machine: &dine_proto::MachineInfo,
    alpn: &[u8],
    via: Option<&RelayUrl>,
) -> anyhow::Result<Connection> {
    Ok(ep.connect(dial_addr(machine, via)?, alpn).await?)
}

/// Where `machine` is dialed: through `via` when the dialing endpoint is on
/// a fleet relay, so a machine that still announces an n0 relay is never
/// reached through n0; else through the relay it announced.
pub fn dial_addr(
    machine: &dine_proto::MachineInfo,
    via: Option<&RelayUrl>,
) -> anyhow::Result<iroh::EndpointAddr> {
    let id: iroh::EndpointId = machine.id.parse()?;
    let relay: RelayUrl = match via {
        Some(v) => v.clone(),
        None => machine.relay.parse()?,
    };
    let mut addr = iroh::EndpointAddr::new(id).with_relay_url(relay);
    for ip in direct_addrs(&machine.id) {
        addr = addr.with_ip_addr(ip);
    }
    Ok(addr)
}

/// Direct addresses for machine `id` from `$DINE_PEERS_FILE`, one
/// `<id> <ip:port>` per line: for several dineds on one host with no relay
/// (tests). Unset, none.
fn direct_addrs(id: &str) -> Vec<std::net::SocketAddr> {
    let Some(path) = std::env::var_os("DINE_PEERS_FILE") else {
        return Vec::new();
    };
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_once(' '))
        .filter(|(k, _)| *k == id)
        .filter_map(|(_, a)| a.trim().parse().ok())
        .collect()
}

/// A new request stream on an open connection.
pub async fn open_stream(conn: &Connection) -> anyhow::Result<impl crate::client::Stream + use<>> {
    let (send, recv) = conn.open_bi().await?;
    Ok(tokio::io::join(recv, send))
}
