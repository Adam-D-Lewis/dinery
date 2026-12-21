//! Previews at `https://<port>-<sandbox>.<domain>/` (`crate::preview_host`):
//! what dined lends the preview server, and the links the app asks for.
//!
//! Set in dined's environment:
//! - `DINE_PREVIEW_DOMAIN` (`preview.example.net`): links to this
//!   machine's sandboxes go to `https://<port>-<sandbox>.<domain>/`.
//! - `DINE_PREVIEW_LISTEN` (`address:port`), on the one machine the HTTPS
//!   proxy reaches: its preview server listens there. Previews of another
//!   machine's sandboxes are passed on to that machine over the fleet
//!   (`Request::PreviewHttp`), so a machine without it opens no port.
//! - `DINE_PREVIEW_PROXY` (addresses, comma separated): with
//!   `DINE_PREVIEW_LISTEN`, the only addresses that may connect.

use super::Daemon;
use super::pause::Held;
use crate::client::Stream;
use crate::gateway::Route;
use crate::lan::Issuer;
use crate::preview_host::{self, Backend, Gate, Guarded, OPEN_PATH, Place, Server, Target};
use crate::wire::write_frame;
use dine_proto::frame::encode;
use dine_proto::{MachineInfo, PreviewPath, Request, Response, WorkspaceId};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use tokio::io::{AsyncRead, AsyncWrite, Join};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::OwnedSemaphorePermit;

/// The preview domain, once set.
pub(super) struct PreviewHost {
    domain: String,
    listen: Option<SocketAddr>,
    proxies: Vec<IpAddr>,
    gate: Arc<Gate>,
    /// The preview server, made once dined runs (`serve_previews`).
    server: OnceLock<Arc<Server<Sandboxes>>>,
    /// Which machine runs each sandbox on another machine whose preview
    /// link this machine's gateway passed on (`learn_preview_machine`).
    machines: Mutex<HashMap<WorkspaceId, String>>,
}

impl PreviewHost {
    /// From `DINE_PREVIEW_DOMAIN`, `DINE_PREVIEW_LISTEN` and
    /// `DINE_PREVIEW_PROXY`; `None` with none of them.
    pub(super) fn from_env(
        domain: Option<&str>,
        listen: Option<&str>,
        proxies: Option<&str>,
    ) -> Result<Option<PreviewHost>, String> {
        let Some(domain) = domain else {
            return match (listen, proxies) {
                (None, None) => Ok(None),
                _ => Err(
                    "DINE_PREVIEW_LISTEN and DINE_PREVIEW_PROXY need DINE_PREVIEW_DOMAIN".into(),
                ),
            };
        };
        let listen = listen
            .map(|l| {
                l.trim().parse().map_err(|_| {
                    format!("DINE_PREVIEW_LISTEN={l:?} is not an address:port like 10.0.2.10:7437")
                })
            })
            .transpose()?;
        if let Some(l) = listen {
            crate::exposure::check_listen("DINE_PREVIEW_LISTEN", l).map_err(|e| e.to_string())?;
        }
        let proxies = match (proxies, listen) {
            (None, _) => Vec::new(),
            (Some(_), None) => return Err("DINE_PREVIEW_PROXY needs DINE_PREVIEW_LISTEN".into()),
            (Some(p), Some(_)) => p
                .split(',')
                .map(|a| {
                    a.trim().parse::<IpAddr>().map_err(|_| {
                        format!("DINE_PREVIEW_PROXY={p:?}: {a:?} is not an IP address")
                    })
                })
                .collect::<Result<_, _>>()?,
        };
        Ok(Some(PreviewHost {
            domain: preview_host::parse_domain(domain)?,
            listen,
            proxies,
            gate: Arc::default(),
            server: OnceLock::new(),
            machines: Mutex::default(),
        }))
    }
}

/// dined as the preview server's way into sandboxes. Weak, so the server
/// dined holds does not keep dined alive.
pub(super) struct Sandboxes(Weak<Daemon>);

/// A stream to another machine of the fleet.
pub(super) trait Duplex: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Duplex for T {}

impl Sandboxes {
    fn daemon(&self) -> Result<Arc<Daemon>, String> {
        self.0
            .upgrade()
            .ok_or_else(|| "dined is stopping".to_owned())
    }
}

impl Backend for Sandboxes {
    type Io = SandboxPort;
    type Relay = Box<dyn Duplex>;

    fn place(&self, w: &WorkspaceId) -> Place {
        let Ok(d) = self.daemon() else {
            return Place::Unknown;
        };
        if d.get(w).is_some() {
            return Place::Here;
        }
        let known = d
            .preview_host
            .as_ref()
            .and_then(|p| p.machines.lock().unwrap().get(w).cloned());
        known.map_or(Place::Unknown, Place::Elsewhere)
    }

    async fn relay(&self, machine: &str) -> Result<Box<dyn Duplex>, String> {
        let d = self.daemon()?;
        d.preview_relay(machine).await.map_err(|e| format!("{e:#}"))
    }

    async fn connect(&self, t: &Target) -> Result<SandboxPort, String> {
        self.daemon()?.sandbox_port(&t.workspace, t.port).await
    }

    fn opened(&self, t: &Target, by: Option<&Issuer>) {
        let who = match by {
            Some(Issuer::Person(email)) => email.clone(),
            Some(Issuer::Device(k)) => format!("device {}", k.fmt_short()),
            None => "this machine's owner".into(),
        };
        let Ok(d) = self.daemon() else { return };
        d.audit_note(
            &t.workspace,
            "preview",
            "open",
            &format!("port {} by {who}", t.port),
        );
    }
}

impl Daemon {
    /// A new connection to `port` in sandbox `ws`, for a preview.
    pub(super) async fn sandbox_port(
        self: &Arc<Self>,
        ws: &WorkspaceId,
        port: u16,
    ) -> Result<SandboxPort, String> {
        // A paused sandbox starts again for it, and is not paused while it is open.
        let held = self.hold(ws, None).await.map_err(|e| format!("{e:#}"))?;
        let (slot, mut child) = self.open_tunnel(ws, port).await?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return Err("the tunnel process has no pipes".into());
        };
        self.touch(ws);
        Ok(Guarded {
            io: tokio::io::join(stdout, stdin),
            guard: (KillOnDrop(child), slot, held),
        })
    }
}

/// One connection to a sandbox port: the tunnel process's pipes, its
/// tunnel slot, and the hold that keeps the sandbox from pausing.
pub(super) type SandboxPort =
    Guarded<Join<ChildStdout, ChildStdin>, (KillOnDrop, OwnedSemaphorePermit, Held)>;

/// The tunnel process ends with its connection.
pub(super) struct KillOnDrop(Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.start_kill();
    }
}

impl Daemon {
    /// Makes the preview server, if a preview domain is set, and listens
    /// for the HTTPS proxy if this is the machine it reaches.
    pub(super) async fn serve_previews(self: &Arc<Self>) -> anyhow::Result<()> {
        let Some(p) = &self.preview_host else {
            return Ok(());
        };
        let backend = Arc::new(Sandboxes(Arc::downgrade(self)));
        let server = p
            .server
            .get_or_init(|| {
                // Where a browser opening a preview's plain address signs in.
                let app = preview_host::parse_app_url(&self.app_url)
                    .inspect_err(|e| {
                        tracing::warn!(
                            "{e}: a preview's plain address opens only from dine's Ports panel"
                        )
                    })
                    .ok();
                Server::new(p.domain.clone(), app, p.gate.clone(), backend)
            })
            .clone();
        let Some(listen) = p.listen else {
            tracing::info!(
                "previews at https://<port>-<sandbox>.{}, through the fleet",
                p.domain
            );
            return Ok(());
        };
        let l = tokio::net::TcpListener::bind(listen).await?;
        tracing::info!(
            "previews at https://<port>-<sandbox>.{} through {listen}{}",
            p.domain,
            match p.proxies.is_empty() {
                true => String::new(),
                false => format!(", from {:?} only", p.proxies),
            }
        );
        tokio::spawn(server.listen(l, p.proxies.clone()));
        Ok(())
    }

    /// `Request::PreviewHttp`: serves this stream as one connection of the
    /// preview server.
    pub async fn preview_http(&self, mut s: impl Stream) -> anyhow::Result<()> {
        let server = self
            .preview_host
            .as_ref()
            .and_then(|p| p.server.get().cloned());
        let Some(server) = server else {
            let message = format!(
                "{} has no preview domain (DINE_PREVIEW_DOMAIN)",
                self.name()
            );
            return write_frame(&mut s, &Response::Error { message }).await;
        };
        write_frame(&mut s, &Response::Ok).await?;
        server.connection(s).await;
        Ok(())
    }

    /// A stream to the preview server of `machine`, through this machine's
    /// LAN gateway, as the app's requests reach it.
    async fn preview_relay(self: &Arc<Self>, machine: &str) -> anyhow::Result<Box<dyn Duplex>> {
        let key = machine
            .parse()
            .map_err(|_| anyhow::anyhow!("{machine} is not a machine id"))?;
        let to = match self.lan_route(Some(key)).map_err(anyhow::Error::msg)? {
            Route::Forward(to) => to,
            Route::Here => anyhow::bail!("{machine} is this machine"),
        };
        let (stream, reply) = self.exchange(&to, &encode(&Request::PreviewHttp)).await?;
        match serde_json::from_slice::<Response>(&reply[4..])? {
            Response::Ok => Ok(Box::new(stream)),
            Response::Error { message } => anyhow::bail!("{}: {message}", to.name),
            other => anyhow::bail!("{} answered {other:?}", to.name),
        }
    }

    /// Remembers which machine runs `workspace` once that machine answered
    /// a preview link request this machine's gateway passed on with a link
    /// under the preview domain: the proxy then sends that preview here.
    pub(super) fn learn_preview_machine(
        &self,
        workspace: WorkspaceId,
        to: &MachineInfo,
        reply: &[u8],
    ) {
        let Some(p) = &self.preview_host else { return };
        let Ok(Response::LanPreview { url }) = serde_json::from_slice::<Response>(&reply[4..])
        else {
            return;
        };
        let Some(t) = url
            .strip_prefix("https://")
            .and_then(|r| r.split('/').next())
            .and_then(|h| preview_host::parse_host(h, &p.domain))
        else {
            return;
        };
        if t.workspace == workspace {
            p.machines.lock().unwrap().insert(workspace, to.id.clone());
        }
    }

    /// A one-time link to `port` at its own address under the preview
    /// domain, or `None` when no preview domain is set.
    pub(super) fn domain_preview(
        &self,
        workspace: &WorkspaceId,
        port: u16,
        issuer: Option<Issuer>,
    ) -> Option<anyhow::Result<Response>> {
        let p = self.preview_host.as_ref()?;
        Some((|| {
            self.running(workspace).map_err(anyhow::Error::msg)?;
            let t = Target {
                workspace: workspace.clone(),
                port,
            };
            let host = preview_host::host_of(&t, &p.domain);
            let token = p.gate.issue(t, issuer).map_err(anyhow::Error::msg)?;
            Ok(Response::LanPreview {
                url: format!("https://{host}{OPEN_PATH}?t={token}"),
            })
        })())
    }

    /// The machine's preview domain, if set.
    pub(super) fn preview_domain(&self) -> Option<String> {
        self.preview_host.as_ref().map(|p| p.domain.clone())
    }

    /// How this machine's previews reach a browser, for the app.
    pub fn preview_path(&self) -> PreviewPath {
        match (&self.preview_host, self.lan_addr) {
            (Some(p), _) => PreviewPath::Domain {
                domain: p.domain.clone(),
            },
            (None, Some(_)) => PreviewPath::Lan,
            (None, None) => PreviewPath::Unavailable,
        }
    }

    /// The preview domain's links and sessions, for revoking them.
    pub(super) fn preview_gate(&self) -> Option<&Gate> {
        self.preview_host.as_ref().map(|p| &*p.gate)
    }
}

#[cfg(test)]
mod tests {
    use super::PreviewHost;

    #[test]
    fn a_preview_domain_with_or_without_a_listener_here() {
        assert!(PreviewHost::from_env(None, None, None).unwrap().is_none());
        let p = PreviewHost::from_env(
            Some("Preview.Example.net"),
            Some("10.0.2.10:7437"),
            Some("192.0.2.1, 2001:db8::1"),
        )
        .unwrap()
        .unwrap();
        assert_eq!(p.domain, "preview.example.net");
        assert_eq!(p.listen.unwrap().to_string(), "10.0.2.10:7437");
        assert_eq!(p.proxies.len(), 2);
        // A machine the proxy does not reach: its previews come through the fleet.
        let p = PreviewHost::from_env(Some("preview.example.net"), None, None)
            .unwrap()
            .unwrap();
        assert!(p.listen.is_none());
        for (d, l, x) in [
            (None, Some("10.0.2.10:7437"), None),
            (None, None, Some("192.0.2.1")),
            (Some("preview.example.net"), None, Some("192.0.2.1")),
            (Some("https://preview.example.net"), None, None),
            (Some("preview.example.net"), Some("7437"), None),
            (
                Some("preview.example.net"),
                Some("10.0.2.10:7437"),
                Some("proxy.example.net"),
            ),
        ] {
            assert!(PreviewHost::from_env(d, l, x).is_err(), "{d:?} {l:?} {x:?}");
        }
    }
}
