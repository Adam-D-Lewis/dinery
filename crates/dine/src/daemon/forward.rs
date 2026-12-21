//! LAN-open WebSockets that name another machine of the fleet: the first
//! request is checked here, then the stream is piped to that machine over
//! the client ALPN with the gateway key. See `crate::gateway`.

use super::Daemon;
use crate::authz::Principal;
use crate::client::Stream;
use crate::gateway::{self, Route};
use crate::net;
use crate::wire::write_frame;
use dine_proto::{MachineInfo, Response};
use iroh::endpoint::{Connection, ConnectionError};
use iroh::{Endpoint, PublicKey, SecretKey};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::AsyncWriteExt;

/// The gateway's key, its own endpoint, and one connection per machine,
/// reused by every WebSocket to that machine.
pub(super) struct Gateway {
    key: SecretKey,
    endpoint: Endpoint,
    /// The fleet relay the endpoint was built on (`net::dial_addr`).
    via: Option<iroh::RelayUrl>,
    conns: Mutex<HashMap<PublicKey, Arc<tokio::sync::Mutex<Option<Connection>>>>>,
}

impl Gateway {
    pub(super) async fn new(
        key: SecretKey,
        relays: Vec<iroh::RelayUrl>,
        via: Option<iroh::RelayUrl>,
    ) -> anyhow::Result<Gateway> {
        Ok(Gateway {
            endpoint: net::client_endpoint_on(key.clone(), relays).await?,
            via,
            key,
            conns: Mutex::default(),
        })
    }

    pub(super) async fn close(&self) {
        self.endpoint.close().await;
    }

    pub(super) fn public(&self) -> PublicKey {
        self.key.public()
    }

    /// The key, to sign what a person signed in here asks the control
    /// plane for.
    pub(super) fn key(&self) -> &SecretKey {
        &self.key
    }

    fn slot(&self, k: &PublicKey) -> Arc<tokio::sync::Mutex<Option<Connection>>> {
        self.conns.lock().unwrap().entry(*k).or_default().clone()
    }
}

/// How long dialing another machine may take.
const CONNECT: Duration = Duration::from_secs(15);

impl Daemon {
    /// Where a WebSocket naming `target` goes.
    pub fn lan_route(&self, target: Option<PublicKey>) -> Result<Route, String> {
        let members = self.fleet.lock().unwrap().members();
        gateway::resolve(target, &self.identity.public(), &members)
    }

    /// Serves one WebSocket stream on machine `to`.
    pub async fn forward(
        self: Arc<Self>,
        to: MachineInfo,
        p: Principal,
        mut s: impl Stream,
    ) -> anyhow::Result<()> {
        let is_machine = |id: &str| id.parse().is_ok_and(|k| self.is_machine(&k));
        let Some(first) =
            gateway::first_request(&mut s, |r| gateway::check(&p, r, is_machine)).await?
        else {
            return Ok(());
        };
        let Some(g) = &self.gateway else {
            anyhow::bail!("LAN-open mode is off");
        };
        let asked = serde_json::from_slice::<dine_proto::Request>(&first[4..]).ok();
        let first = gateway::vouch(first, &p, &g.key, &to.id, self.profile_head_to_share())?;
        match self.exchange(&to, &first).await {
            Ok((upstream, reply)) => {
                if let Some(dine_proto::Request::LanPreview { workspace, .. }) = asked {
                    self.learn_preview_machine(workspace, &to, &reply);
                }
                gateway::relay(s, upstream, reply).await
            }
            Err(e) => {
                let message = format!("{e:#}");
                write_frame(&mut s, &Response::Error { message }).await
            }
        }
    }

    /// Sends the first request to `to` and reads its reply. A machine that
    /// has not heard of the gateway yet closes the connection with code 1
    /// before reading anything, so the request is sent again once, after
    /// pushing our fleet log to it.
    pub(super) async fn exchange(
        self: &Arc<Self>,
        to: &MachineInfo,
        first: &[u8],
    ) -> anyhow::Result<(impl Stream + use<>, Vec<u8>)> {
        let Some(g) = &self.gateway else {
            anyhow::bail!("LAN-open mode is off");
        };
        let key: PublicKey = to.id.parse()?;
        let mut retried = false;
        loop {
            // Also true after a refusal, once the push below brought back
            // a revocation made on the other machine.
            if !self.is_client(&g.public()) {
                anyhow::bail!(gateway::REVOKED);
            }
            let (conn, reused) = self.gateway_conn(g, &key, to).await?;
            let e = match ask(&conn, first).await {
                Ok(done) => return Ok(done),
                Err(e) => e,
            };
            let refused = refused(&conn);
            // A reused connection can have died since its last stream, for
            // example when the other machine restarted.
            let stale = reused && conn.close_reason().is_some();
            match (retried, refused, stale) {
                (false, true, _) => {
                    if let Err(e) = self.push_fleet(to).await {
                        tracing::debug!("fleet sync with {}: {e:#}", to.name);
                    }
                }
                (false, false, true) => {}
                (_, true, _) => anyhow::bail!(
                    "{} does not accept this machine's LAN gateway yet; try again in a moment",
                    to.name
                ),
                _ => anyhow::bail!("cannot reach {}: {e:#}", to.name),
            }
            retried = true;
        }
    }

    /// The open connection to `to`, or a new one. Revoking the gateway
    /// closes them like any device's.
    async fn gateway_conn(
        &self,
        g: &Gateway,
        key: &PublicKey,
        to: &MachineInfo,
    ) -> anyhow::Result<(Connection, bool)> {
        let slot = g.slot(key);
        let mut held = slot.lock().await;
        if let Some(c) = held.as_ref().filter(|c| c.close_reason().is_none()) {
            return Ok((c.clone(), true));
        }
        let conn = tokio::time::timeout(
            CONNECT,
            net::connect_via(&g.endpoint, to, net::CLIENT_ALPN, g.via.as_ref()),
        )
        .await
        .map_err(|_| anyhow::anyhow!("{} did not answer", to.name))??;
        self.track_connection(g.public(), conn.clone());
        *held = Some(conn.clone());
        Ok((conn, false))
    }
}

async fn ask(conn: &Connection, first: &[u8]) -> anyhow::Result<(impl Stream + use<>, Vec<u8>)> {
    let (mut send, mut recv) = conn.open_bi().await?;
    send.write_all(first).await?;
    send.flush().await?;
    let reply = gateway::read_raw_frame(&mut recv).await?;
    Ok((tokio::io::join(recv, send), reply))
}

/// The other machine closed with "not a member": it does not know the key.
fn refused(conn: &Connection) -> bool {
    matches!(conn.close_reason(), Some(ConnectionError::ApplicationClosed(c)) if c.error_code == 1u32.into())
}
