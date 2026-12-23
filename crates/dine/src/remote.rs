//! `dine --on MACHINE`: every request of this CLI goes to another machine
//! of the fleet over iroh, the way the app reaches it: as the CLI's own
//! device (`crate::device_key`), so that machine checks it as it checks the
//! app (a current device of the fleet, the request allowed for a device)
//! and requests that grant are signed for it. Without a device key nothing
//! is sent.

use crate::client::Stream;
use crate::paths::Paths;
use dine_proto::{MachineInfo, Request, Response};
use iroh::endpoint::Connection;
use std::sync::OnceLock;

pub struct Remote {
    endpoint: iroh::Endpoint,
    /// From this machine's own fleet log, never from the machine itself.
    pub machine: MachineInfo,
    /// The control plane's id, from the same log.
    pub control_plane: Option<String>,
    via: Option<iroh::RelayUrl>,
    conn: tokio::sync::Mutex<Option<Connection>>,
}

static REMOTE: OnceLock<Remote> = OnceLock::new();

/// Set when the target was `fly`: a new sandbox goes to a Sprite.
static PLACE: OnceLock<dine_proto::Place> = OnceLock::new();

/// Where `dine new` puts its sandbox: on a Sprite after `--on fly`.
pub fn place() -> dine_proto::Place {
    PLACE.get().copied().unwrap_or_default()
}

/// The machine `target` names (an id or a name) and where a new sandbox
/// goes there. `fly`, when no machine is called that, is the control
/// plane, which runs the fleet's Fly.io Sprites (docs/design/sprites.md).
pub fn resolve(
    target: &str,
    machines: &[MachineInfo],
    control_plane: Option<&str>,
) -> anyhow::Result<(MachineInfo, dine_proto::Place)> {
    let named = |t: &str| {
        machines
            .iter()
            .find(|m| m.id == t)
            .or_else(|| machines.iter().find(|m| m.name == t))
            .cloned()
    };
    if let Some(m) = named(target) {
        return Ok((m, dine_proto::Place::Here));
    }
    if target == "fly" {
        let m = control_plane.and_then(named).ok_or_else(|| {
            anyhow::anyhow!("Sprites are run by the fleet's control plane, and this machine does not know which it is (see dine fleet)")
        })?;
        return Ok((m, dine_proto::Place::Sprite));
    }
    anyhow::bail!("no machine {target} in this fleet (see dine fleet)")
}

/// The machine requests go to, when `aim` chose one.
pub fn get() -> Option<&'static Remote> {
    REMOTE.get()
}

/// Sends every later request to `target` (a machine's name or id, as
/// `dine fleet` lists them). This machine itself needs no aiming.
pub async fn aim(paths: &Paths, target: &str) -> anyhow::Result<()> {
    let (machines, relay, control_plane) = match crate::client::Client::connect(&paths.socket)
        .await?
        .request(&Request::Fleet)
        .await?
    {
        Response::Fleet {
            machines,
            relay,
            control_plane,
            ..
        } => (machines, relay, control_plane),
        Response::Error { message } => anyhow::bail!(message),
        other => anyhow::bail!("unexpected reply {other:?}"),
    };
    let here = machines.first().map(|m| m.id.clone());
    let (machine, place) = resolve(target, &machines, control_plane.as_deref())?;
    let _ = PLACE.set(place);
    if Some(&machine.id) == here.as_ref() {
        return Ok(());
    }
    let key = crate::device_key::load(paths)?.ok_or_else(|| {
        anyhow::anyhow!(
            "reaching {} needs this CLI signed in as a device: run dine device key",
            machine.name
        )
    })?;
    let via = relay
        .as_deref()
        .map(crate::net::check_fleet_relay)
        .transpose()?;
    let endpoint =
        crate::net::client_endpoint_on(key, crate::net::relays(relay.as_deref())?).await?;
    let r = Remote {
        endpoint,
        machine,
        control_plane,
        via,
        conn: tokio::sync::Mutex::new(None),
    };
    REMOTE
        .set(r)
        .map_err(|_| anyhow::anyhow!("already aimed at a machine"))
}

impl Remote {
    /// Why the machine closed this device's connection, when it refused
    /// the device: dined closes a device's connections with code 2
    /// ("revoked") when it leaves the fleet, and one that is not a member
    /// with code 1 (`net`). A request under way when that came failed with
    /// the bare close ("connection lost: closed by peer: revoked"), not
    /// the refusal a later request is told.
    pub(crate) async fn refusal(&self) -> Option<String> {
        use iroh::endpoint::ConnectionError;
        let conn = self.conn.lock().await;
        let ConnectionError::ApplicationClosed(c) = conn.as_ref()?.close_reason()? else {
            return None;
        };
        let name = &self.machine.name;
        if c.error_code == 2u32.into() {
            Some(format!("{name}: this device was removed from the fleet"))
        } else if c.error_code == 1u32.into() {
            Some(format!("{name}: this device is not a member of the fleet"))
        } else {
            None
        }
    }
}

/// Ends the connection, so the machine is told at once.
pub async fn close() {
    if let Some(r) = REMOTE.get() {
        if let Some(c) = r.conn.lock().await.take() {
            c.close(0u32.into(), b"done");
        }
        r.endpoint.close().await;
    }
}

impl Remote {
    /// A new request stream to the machine, on one connection kept open.
    pub(crate) async fn stream(&self) -> anyhow::Result<Box<dyn Stream>> {
        let mut conn = self.conn.lock().await;
        if let Some(c) = conn.as_ref()
            && let Ok(s) = crate::net::open_stream(c).await
        {
            return Ok(Box::new(s));
        }
        let c = tokio::time::timeout(
            std::time::Duration::from_secs(20),
            crate::net::connect_via(
                &self.endpoint,
                &self.machine,
                crate::net::CLIENT_ALPN,
                self.via.as_ref(),
            ),
        )
        .await
        .map_err(|_| anyhow::anyhow!("{} did not answer within 20 s", self.machine.name))?
        .map_err(|e| anyhow::anyhow!("cannot reach {}: {e:#}", self.machine.name))?;
        let s = crate::net::open_stream(&c).await?;
        *conn = Some(c);
        Ok(Box::new(s))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dine_proto::Place;

    fn m(id: &str, name: &str) -> MachineInfo {
        MachineInfo {
            id: id.into(),
            name: name.into(),
            relay: String::new(),
        }
    }

    #[test]
    fn fly_names_the_control_plane_with_its_sprites_unless_a_machine_is_called_fly() {
        let fleet = vec![m("a1", "laptop"), m("b2", "server")];
        let (machine, place) = resolve("fly", &fleet, Some("b2")).unwrap();
        assert_eq!((machine.id.as_str(), place), ("b2", Place::Sprite));
        let (machine, place) = resolve("laptop", &fleet, Some("b2")).unwrap();
        assert_eq!((machine.id.as_str(), place), ("a1", Place::Here));
        let named_fly = vec![m("a1", "laptop"), m("c3", "fly")];
        let (machine, place) = resolve("fly", &named_fly, Some("a1")).unwrap();
        assert_eq!((machine.id.as_str(), place), ("c3", Place::Here));
        let e = resolve("fly", &fleet, None).unwrap_err().to_string();
        assert!(e.contains("control plane"), "{e}");
        assert!(resolve("nowhere", &fleet, Some("b2")).is_err());
    }
}
