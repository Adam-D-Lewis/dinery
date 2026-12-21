//! The LAN gateway: how a `--lan-open` WebSocket reaches the fleet's other
//! machines. The WebSocket names a machine (`?machine=<id>`); dined checks
//! the stream's first request against LanOpen rights itself, then dials that
//! machine on the client ALPN with its own gateway key and pipes the bytes.
//! The other machine sees an ordinary fleet client, so it needs no update.

use crate::authz::{Principal, authorize};
use crate::fleet::{Fleet, Members};
use crate::wire::write_frame;
use dine_proto::frame::{FrameError, MAX_FRAME};
use dine_proto::profile::Head;
use dine_proto::{MachineInfo, Request, Response};
use iroh::{PublicKey, SecretKey};
use std::path::Path;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// The gateway's secret key, next to the machine's identity in the data dir.
pub const KEY_FILE: &str = "lan-gateway";

/// The error a WebSocket gets once the gateway key was revoked.
pub const REVOKED: &str = "this machine's LAN gateway was removed from the fleet; restart dined with --lan-open to add a new one";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    /// This machine answers, as before forwarding existed.
    Here,
    /// Another machine of the fleet answers, through the gateway.
    Forward(MachineInfo),
}

/// Where a WebSocket's requests go. Anything that is not a machine of the
/// fleet, a device key included, is refused.
pub fn resolve(
    target: Option<PublicKey>,
    me: &PublicKey,
    members: &Members,
) -> Result<Route, String> {
    let Some(k) = target.filter(|k| k != me) else {
        return Ok(Route::Here);
    };
    match members.machines.get(&k) {
        Some((name, relay)) => Ok(Route::Forward(MachineInfo {
            id: k.to_string(),
            name: name.clone(),
            relay: relay.clone(),
        })),
        None => Err(format!("{k} is not a machine of this fleet")),
    }
}

/// Whether a request may be forwarded: exactly LanOpen's rights, and never
/// removing a machine, whatever the other machine would allow a client.
pub fn check(
    p: &Principal,
    req: &Request,
    is_machine: impl Fn(&str) -> bool,
) -> Result<(), String> {
    if !authorize(p, req, crate::daemon::now()) {
        return Err("not allowed".into());
    }
    match req {
        Request::Revoke { id } if is_machine(id) => Err(
            "only the owner can remove a machine: run dine revoke on one of the machines".into(),
        ),
        _ => Ok(()),
    }
}

/// The first frame as it goes to machine `to`: a signed-in person's
/// request is wrapped so that machine applies their role too, not a
/// device's rights. A request that grants credentials is signed with the
/// gateway's key (`crate::grants::sign`), for the person, so the control
/// plane grants only what they asked, whatever that machine says. The
/// wrapper carries `profile_head`, the gateway's profile version.
pub fn vouch(
    raw: Vec<u8>,
    p: &Principal,
    key: &SecretKey,
    to: &str,
    profile_head: Option<Head>,
) -> anyhow::Result<Vec<u8>> {
    let mut request: serde_json::Value = serde_json::from_slice(&raw[4..])?;
    let email = match p {
        Principal::User { email, .. } => Some(email.as_str()),
        _ => None,
    };
    let signed = crate::grants::sign(key, to, email, &mut request);
    if !signed && email.is_none() {
        return Ok(raw);
    }
    let body = match p {
        Principal::User { email, role } => {
            let mut v = serde_json::to_value(Request::AsUser {
                email: email.clone(),
                role: *role,
                request: Box::new(Request::List),
                profile_head,
            })?;
            v["request"] = request;
            serde_json::to_vec(&v)?
        }
        _ => serde_json::to_vec(&request)?,
    };
    let mut out = (body.len() as u32).to_be_bytes().to_vec();
    out.extend(body);
    Ok(out)
}

/// Reads the stream's first frame and decodes it as a request. A request
/// `allow` refuses is answered here and `None` returned; otherwise the
/// frame's exact bytes are returned for forwarding.
pub async fn first_request(
    s: &mut (impl AsyncRead + AsyncWrite + Unpin),
    allow: impl FnOnce(&Request) -> Result<(), String>,
) -> anyhow::Result<Option<Vec<u8>>> {
    let raw = tokio::time::timeout(Duration::from_secs(30), read_raw_frame(s))
        .await
        .map_err(|_| anyhow::anyhow!("timed out waiting for a request"))??;
    let req: Request = match serde_json::from_slice(&raw[4..]) {
        Ok(r) => r,
        // A newer app than this gateway: say so, never drop it.
        Err(e) => {
            let message = format!(
                "this machine runs a dine that does not know that request; update dine ({e})"
            );
            write_frame(s, &Response::Error { message }).await?;
            return Ok(None);
        }
    };
    match allow(&req) {
        Ok(()) => Ok(Some(raw)),
        Err(message) => {
            write_frame(s, &Response::Error { message }).await?;
            Ok(None)
        }
    }
}

/// One frame with its length prefix, unparsed.
pub async fn read_raw_frame(r: &mut (impl AsyncRead + Unpin)) -> anyhow::Result<Vec<u8>> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len).await?;
    let n = u32::from_be_bytes(len) as usize;
    if n > MAX_FRAME {
        return Err(FrameError::TooLarge(n).into());
    }
    let mut raw = vec![0u8; 4 + n];
    raw[..4].copy_from_slice(&len);
    r.read_exact(&mut raw[4..]).await?;
    Ok(raw)
}

/// Hands the other machine's first reply to the app, then copies bytes both
/// ways without looking at them (terminal frames, tunnel bytes, events)
/// until both sides end.
pub async fn relay(
    mut app: impl AsyncRead + AsyncWrite + Unpin,
    mut upstream: impl AsyncRead + AsyncWrite + Unpin,
    reply: Vec<u8>,
) -> anyhow::Result<()> {
    app.write_all(&reply).await?;
    app.flush().await?;
    tokio::io::copy_bidirectional(&mut app, &mut upstream).await?;
    Ok(())
}

/// Loads the gateway key, or makes one (0600) on first use, and admits it to
/// `fleet` as "<name> LAN gateway" unless it already is a client. A key that
/// was revoked can never rejoin, so it is replaced by a new one: revoking
/// stops forwarding until dined next starts with --lan-open. Only the
/// control plane admits a device, so on another machine the key waits for
/// the owner to admit it there (`waiting`).
pub fn prepare_key(
    sealed: &crate::state::Sealed,
    path: &Path,
    fleet: &mut Fleet,
    machine: &SecretKey,
    name: &str,
    now: u64,
) -> anyhow::Result<SecretKey> {
    // Sealed; one another key sealed is made again (and added below).
    let load = || -> anyhow::Result<SecretKey> {
        let hex = sealed.read_or_remake(path, || {
            Ok(data_encoding::HEXLOWER
                .encode(&SecretKey::generate().to_bytes())
                .into_bytes())
        })?;
        Ok(String::from_utf8(hex)?.trim().parse()?)
    };
    let mut key = load()?;
    if fleet.is_revoked(&key.public()) {
        std::fs::remove_file(path)?;
        key = load()?;
        tracing::warn!("the LAN gateway key was revoked; made a new one");
    }
    match fleet.control_plane() == Some(machine.public()) {
        true => {
            admit(fleet, machine, &key.public(), name, now)?;
        }
        false if !fleet.is_gateway(&key.public()) => {
            tracing::warn!("{}", waiting(&key.public(), name));
        }
        false => {}
    }
    Ok(key)
}

/// What the owner does to let the LAN gateway `key` of machine `name` in,
/// on a machine that is not the control plane.
pub fn waiting(key: &PublicKey, name: &str) -> String {
    format!(
        "this machine's LAN gateway {key} is not a sign-in gateway of the fleet yet, so people signed in here reach no other machine and change nothing on the control plane. Only the control plane admits one: there, the owner runs: dine device add {key} --name '{name} LAN gateway' --gateway"
    )
}

/// Adds the gateway key to `fleet` unless it is a client already, and marks
/// it as a sign-in gateway (`me`: the control plane). Returns whether the
/// log changed.
pub fn admit(
    fleet: &mut Fleet,
    machine: &SecretKey,
    key: &PublicKey,
    name: &str,
    now: u64,
) -> anyhow::Result<bool> {
    let mut changed = false;
    if !fleet.is_client(key) {
        fleet.add_client(machine, *key, &format!("{name} LAN gateway"), now)?;
        changed = true;
    }
    if !fleet.is_gateway(key) {
        fleet.mark_gateway(machine, *key)?;
        changed = true;
    }
    Ok(changed)
}
