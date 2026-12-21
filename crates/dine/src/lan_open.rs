//! `dine daemon --lan-open`: a WebSocket port that serves the same request
//! streams as iroh, to anyone who reaches it with an allowed Origin. There is
//! no device key, so it belongs behind an authenticating proxy.
//!
//! Each WebSocket is one request stream: the client's binary messages are the
//! bytes it would write to an iroh stream, and dined's bytes come back as
//! binary messages. Either side closes the WebSocket when the stream ends.
//! `?machine=<id>` sends the stream to another machine of the fleet through
//! the LAN gateway (`crate::gateway`).

use crate::api;
use crate::daemon::Daemon;
use crate::gateway::Route;
use crate::wire::write_frame;
use dine_proto::Response;
use futures_core::Stream as _;
use futures_sink::Sink;
use std::future::poll_fn;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio_websockets::{Limits, Message, ServerBuilder, WebSocketStream};

pub const PORT: u16 = 7435;
/// Open WebSockets at once; more are refused with 503.
const MAX_CONNECTIONS: usize = 64;
/// The HTTP request head of the handshake.
const MAX_HEAD: usize = 8 * 1024;
const HEAD_TIMEOUT: Duration = Duration::from_secs(5);
/// Connections still sending their head, at once and from one address:
/// a WebSocket's slot is taken only once the proxy's secret checked, so
/// silent neighbours hold these only, and at most their share of them.
const MAX_HEADS: usize = 64;
const HEADS_PER_SOURCE: usize = 8;
/// A WebSocket with no message either way for this long is closed, as tunnels are.
const IDLE: Duration = Duration::from_secs(300);
/// How often dined pings, so a browser that is still there is heard from.
const PING_EVERY: Duration = Duration::from_secs(30);
/// How long a browser has to answer dined's Close.
const CLOSE_WAIT: Duration = Duration::from_secs(3);
/// One request frame with its length prefix, the largest message a client needs.
const MAX_MESSAGE: usize = dine_proto::frame::MAX_FRAME + 4;

/// What the sign-in proxy in front of the port proves itself with: the
/// header it adds to every request it passes on.
pub const PROXY_HEADER: &str = "x-dine-proxy-secret";

/// The app's connections since dined started (`stats`), for the deploy gate.
static ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static OPEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static ACCEPTED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static REFUSED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The app's WebSockets on this port since dined started; `None` when
/// LAN-open is off.
pub fn stats() -> Option<dine_proto::update::LanStats> {
    use std::sync::atomic::Ordering::SeqCst;
    ON.load(SeqCst).then(|| dine_proto::update::LanStats {
        open: OPEN.load(SeqCst),
        accepted: ACCEPTED.load(SeqCst),
        refused: REFUSED.load(SeqCst),
    })
}

/// Counts one open connection while it lives.
struct Open;

impl Open {
    fn new() -> Self {
        use std::sync::atomic::Ordering::SeqCst;
        OPEN.fetch_add(1, SeqCst);
        ACCEPTED.fetch_add(1, SeqCst);
        Open
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        OPEN.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// The sign-in proxy's proof: the secret it adds to every request
/// (`X-Dine-Proxy-Secret`), and, when pinned, the addresses it connects
/// from. Required of every connection from the first one: no setting, grace
/// period or trusted network lets one in without it (docs/design/exposure.md).
pub struct ProxyGuard {
    secret: String,
    /// The proxy's own addresses (`lan-proxy-addresses`); `None`: any.
    addresses: Option<Vec<std::net::IpAddr>>,
}

impl ProxyGuard {
    pub fn new(secret: String) -> Self {
        ProxyGuard {
            secret,
            addresses: None,
        }
    }

    /// Takes connections only from these addresses, whatever they carry.
    pub fn from_addresses(mut self, addresses: Vec<std::net::IpAddr>) -> Self {
        self.addresses = Some(addresses);
        self
    }

    /// Whether `peer` may be the proxy: one of its pinned addresses, when
    /// they are pinned. Checked at accept, before a byte is read.
    pub fn may_be_proxy(&self, peer: std::net::IpAddr) -> bool {
        self.addresses
            .as_ref()
            .is_none_or(|a| a.contains(&peer.to_canonical()))
    }

    /// Whether a connection from `peer` carrying `got` is the proxy's.
    pub fn check(&self, peer: std::net::IpAddr, got: Option<&str>) -> bool {
        if !self.may_be_proxy(peer) {
            return false;
        }
        got.is_some_and(|g| {
            !self.secret.is_empty()
                && bool::from(subtle::ConstantTimeEq::ct_eq(
                    g.as_bytes(),
                    self.secret.as_bytes(),
                ))
        })
    }
}

/// Where the sign-in proxy's files are: beside the database key, never in
/// the data directory.
struct ProxyFiles {
    secret: std::path::PathBuf,
    /// The proxy's own addresses, one per line, written by `dine lan-proxy`.
    addresses: std::path::PathBuf,
}

impl ProxyFiles {
    fn new(data: &std::path::Path) -> ProxyFiles {
        let key = crate::state::KeySource::from_env(data).file;
        ProxyFiles {
            secret: key.with_file_name("lan-proxy-secret"),
            addresses: key.with_file_name("lan-proxy-addresses"),
        }
    }

    /// The secret (`DINE_LAN_PROXY_SECRET`, else the file, made the first
    /// time) and where it is, for the owner.
    fn secret(&self) -> anyhow::Result<(String, String)> {
        if let Ok(s) = std::env::var("DINE_LAN_PROXY_SECRET")
            && !s.is_empty()
        {
            return Ok((s, "DINE_LAN_PROXY_SECRET".into()));
        }
        let f = &self.secret;
        let where_ = f.display().to_string();
        if let Ok(s) = std::fs::read_to_string(f)
            && !s.trim().is_empty()
        {
            return Ok((s.trim().to_owned(), where_));
        }
        let mut b = [0u8; 32];
        getrandom::fill(&mut b)?;
        let s = data_encoding::BASE64URL_NOPAD.encode(&b);
        if let Some(dir) = f.parent() {
            std::fs::create_dir_all(dir)?;
        }
        crate::fsutil::write_private(f, s.as_bytes())?;
        tracing::warn!(
            "made the LAN-open proxy secret {where_}: have the sign-in proxy add `X-Dine-Proxy-Secret: <its contents>` to every request (`dine lan-proxy`, docs/users.md)"
        );
        Ok((s, where_))
    }

    /// The pinned addresses; `None` when none were pinned. A line that is
    /// not an address is skipped with a warning, so a broken file admits
    /// fewer, never everyone.
    fn addresses(&self) -> anyhow::Result<Option<Vec<std::net::IpAddr>>> {
        let text = match std::fs::read_to_string(&self.addresses) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let mut list = Vec::new();
        for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
            match line.parse::<std::net::IpAddr>() {
                Ok(a) => list.push(a.to_canonical()),
                Err(_) => tracing::warn!(
                    "{}: {line:?} is not an IP address; skipped",
                    self.addresses.display()
                ),
            }
        }
        Ok(Some(list))
    }
}

/// The sign-in proxy's guard, from its secret and pinned addresses.
pub fn proxy_guard(data: &std::path::Path) -> anyhow::Result<ProxyGuard> {
    for gone in ["DINE_LAN_TRUST_NETWORK", "DINE_LAN_REQUIRE_PROXY"] {
        if std::env::var_os(gone).is_some() {
            tracing::warn!(
                "{gone} is no longer read: LAN-open always requires X-Dine-Proxy-Secret"
            );
        }
    }
    let files = ProxyFiles::new(data);
    let (secret, _) = files.secret()?;
    let mut guard = ProxyGuard::new(secret);
    if let Some(a) = files.addresses()? {
        tracing::info!("LAN-open takes connections only from the sign-in proxy at {a:?}");
        guard = guard.from_addresses(a);
    }
    Ok(guard)
}

/// `dine lan-proxy`: pins the sign-in proxy's `addresses` (none: any
/// address), makes the secret if there is none yet, and returns the Traefik
/// config that sends it. The secret itself is never in the text: Traefik
/// reads it from its environment (`DINE_PROXY_SECRET`).
pub fn setup_proxy(
    data: &std::path::Path,
    addresses: &[std::net::IpAddr],
    host: Option<&str>,
) -> anyhow::Result<String> {
    let files = ProxyFiles::new(data);
    let (_, where_) = files.secret()?;
    if addresses.is_empty() {
        match std::fs::remove_file(&files.addresses) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    } else {
        let text: String = addresses.iter().map(|a| format!("{a}\n")).collect();
        crate::fsutil::write_private(&files.addresses, text.as_bytes())?;
    }
    let host = host
        .map(str::to_owned)
        .or_else(|| {
            let u = reqwest::Url::parse(&std::env::var("DINE_APP_URL").ok()?).ok()?;
            u.host_str().map(str::to_owned)
        })
        .unwrap_or_else(|| "<your app's host>".into());
    let me = crate::lan::detect_addr()
        .map(|a| a.to_string())
        .unwrap_or_else(|| "<this machine>".into());
    let from = if addresses.is_empty() {
        "any address (pin the proxy's: dine lan-proxy --address <proxy ip>)".to_owned()
    } else {
        addresses
            .iter()
            .map(|a| a.to_string())
            .collect::<Vec<_>>()
            .join(", ")
    };
    Ok(format!(
        r#"# dined takes LAN-open connections from: {from}
# Restart dined for that to take effect.
#
# Traefik file-provider config (dynamic configuration, so the template runs).
# Give Traefik's container DINE_PROXY_SECRET = the contents of
#   {where_}
# on this machine, from your secret store; never commit it. Rotate: delete
# that file, restart dined (it makes a new one), update DINE_PROXY_SECRET and
# recreate Traefik's container.
http:
  routers:
    dine-ws:
      rule: 'Host(`{host}`) && PathPrefix(`/ws`)'
      middlewares:
        - authentication   # your sign-in middleware (forwardAuth), first
        - dine-proxy-secret
      service: dine-ws
  middlewares:
    dine-proxy-secret:
      headers:
        customRequestHeaders:
          X-Dine-Proxy-Secret: '{{{{ env "DINE_PROXY_SECRET" }}}}'
  services:
    dine-ws:
      loadBalancer:
        servers:
          - url: http://{me}:{PORT}/
"#
    ))
}

/// The browser origins whose pages may open a WebSocket. A browser lets any
/// website connect to a LAN address, so this is what stops another site
/// from driving the agents.
#[derive(Debug, Clone)]
pub struct Origins(Vec<String>);

impl Origins {
    /// The origin of `app_url` (`DINE_APP_URL`) plus each origin in `extra`
    /// (`DINE_LAN_ORIGINS`, comma separated). Anything that does not parse as
    /// an http(s) origin, `*` included, adds nothing.
    pub fn new(app_url: &str, extra: Option<&str>) -> Origins {
        let list = std::iter::once(app_url)
            .chain(extra.unwrap_or("").split(','))
            .filter_map(|u| reqwest::Url::parse(u.trim()).ok())
            .map(|u| u.origin())
            .filter(|o| o.is_tuple())
            .map(|o| o.ascii_serialization())
            .collect();
        Origins(list)
    }

    /// A missing Origin is refused too: browsers always send one, and other
    /// clients have the Unix socket or iroh.
    pub fn allows(&self, origin: Option<&str>) -> bool {
        origin.is_some_and(|o| self.0.iter().any(|a| a == o))
    }
}

pub async fn serve(d: Arc<Daemon>, listener: TcpListener, origins: Origins, guard: ProxyGuard) {
    ON.store(true, std::sync::atomic::Ordering::SeqCst);
    // Work sent from a terminal that never finished (`handoff_http`) is
    // dropped once no token can use it, now and every 5 minutes.
    let sweeper = d.clone();
    tokio::spawn(async move {
        let mut every = tokio::time::interval(Duration::from_secs(300));
        loop {
            every.tick().await;
            sweeper.sweep_uploads();
        }
    });
    let guard = Arc::new(guard);
    let slots = Arc::new(tokio::sync::Semaphore::new(MAX_CONNECTIONS));
    let heads = crate::accept::Gate::new(MAX_HEADS, HEADS_PER_SOURCE);
    let files = Arc::new(tokio::sync::Semaphore::new(
        crate::artifact_http::MAX_AT_ONCE,
    ));
    let Ok(here) = listener.local_addr() else {
        return;
    };
    loop {
        let (mut tcp, peer) = match listener.accept().await {
            Ok(c) => c,
            Err(e) => {
                crate::accept::after_error("LAN-open", &e).await;
                continue;
            }
        };
        // From the internet: closed before a byte is read, so no header
        // can say otherwise (docs/design/exposure.md).
        if !crate::exposure::answers(here.ip(), peer.ip()) {
            REFUSED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            tracing::debug!("lan-open: closed a connection from {peer}, on the internet");
            continue;
        }
        // Not the pinned proxy: closed before a byte is read.
        if !guard.may_be_proxy(peer.ip()) {
            REFUSED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            continue;
        }
        let Some(head_pass) = heads.admit(peer.ip()) else {
            tokio::spawn(async move {
                let _ = tcp.write_all(&status(503, "Service Unavailable")).await;
            });
            continue;
        };
        let (d, origins, guard, files) = (d.clone(), origins.clone(), guard.clone(), files.clone());
        let slots = slots.clone();
        tokio::spawn(async move {
            let ctx = (head_pass, slots, files);
            if let Err(e) = connection(d, tcp, peer.ip(), &origins, &guard, ctx).await {
                tracing::debug!("lan-open connection ended: {e:#}");
            }
        });
    }
}

async fn connection(
    d: Arc<Daemon>,
    mut tcp: TcpStream,
    peer: std::net::IpAddr,
    origins: &Origins,
    guard: &ProxyGuard,
    (head_pass, slots, files): (
        crate::accept::Pass,
        Arc<tokio::sync::Semaphore>,
        Arc<tokio::sync::Semaphore>,
    ),
) -> anyhow::Result<()> {
    let head = tokio::time::timeout(HEAD_TIMEOUT, read_head(&mut tcp)).await??;
    drop(head_pass);
    // A terminal moving work, with no sign-in (`handoff_http`): its own
    // slots, and only what its one-time code or token allows.
    if let Some(asked) = crate::handoff_http::asked(&head) {
        let Ok(_conn) = d.handoff_conns().try_acquire_owned() else {
            tcp.write_all(&status(503, "Service Unavailable")).await?;
            return Ok(());
        };
        if !guard.check(peer, header(&head, PROXY_HEADER).as_deref()) {
            REFUSED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            tcp.write_all(&status(403, "Forbidden")).await?;
            anyhow::bail!("refused a request that did not come through the sign-in proxy");
        }
        // Through the proxy, as checked above: its X-Real-Ip names the client.
        let proven = true;
        let from = crate::handoff_http::client(&head, peer, proven);
        let Some(_mine) = d.handoff_client_slot(from) else {
            tcp.write_all(&status(429, "Too Many Requests")).await?;
            return Ok(());
        };
        return crate::handoff_http::serve(d, &head, asked, peer, proven, tcp).await;
    }
    if crate::handoff_http::refused_elsewhere(&head) {
        // A document's image is refused as a missing one, as every path
        // out of the document is (`artifact_http`).
        let refusal = match crate::artifact_http::asked(&head) {
            Some(_) => status(404, "Not Found"),
            None => status(403, "Forbidden"),
        };
        tcp.write_all(&refusal).await?;
        anyhow::bail!("refused a request through the route that skips signing in");
    }
    // A document's image, for an <img> on the app's page: a plain GET,
    // which a browser sends with no Origin. Images take slots of their own,
    // so a page of many cannot hold the app's WebSockets back.
    if let Some(asked) = crate::artifact_http::asked(&head) {
        let Ok(_file) = files.try_acquire_owned() else {
            tcp.write_all(&status(503, "Service Unavailable")).await?;
            return Ok(());
        };
        if !guard.check(peer, header(&head, PROXY_HEADER).as_deref()) {
            REFUSED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            tcp.write_all(&status(403, "Forbidden")).await?;
            anyhow::bail!("refused a request that did not come through the sign-in proxy");
        }
        return crate::artifact_http::serve(d, &head, asked, tcp).await;
    }
    if !origins.allows(origin(&head).as_deref()) {
        tcp.write_all(&status(403, "Forbidden")).await?;
        anyhow::bail!("refused a WebSocket from a disallowed origin");
    }
    if !guard.check(peer, header(&head, PROXY_HEADER).as_deref()) {
        REFUSED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        tcp.write_all(&status(403, "Forbidden")).await?;
        anyhow::bail!("refused a WebSocket that did not come through the sign-in proxy");
    }
    // A WebSocket's slot, once it is the proxy's.
    let Ok(_slot) = slots.try_acquire_owned() else {
        tcp.write_all(&status(503, "Service Unavailable")).await?;
        return Ok(());
    };
    // The sign-in proxy in front of this port names the person; see docs/users.md.
    let who = d.lan_principal(
        header(&head, "x-auth-request-email").as_deref(),
        header(&head, "x-auth-request-picture").as_deref(),
    );
    let route = target(&head).and_then(|t| d.lan_route(t));
    let limits = Limits::default().max_payload_len(Some(MAX_MESSAGE));
    let (_, ws) = ServerBuilder::new()
        .limits(limits)
        .accept(Replay { head, inner: tcp })
        .await?;
    let open = Open::new();
    let (ours, theirs) = tokio::io::duplex(64 * 1024);
    spawn_stream(d, who, route, theirs);
    let r = bridge(ws, ours).await;
    drop(open);
    r
}

/// Serves one request stream, here or on the machine it names.
pub(crate) fn spawn_stream(
    d: Arc<Daemon>,
    who: Result<crate::authz::Principal, String>,
    route: Result<Route, String>,
    mut theirs: tokio::io::DuplexStream,
) {
    tokio::spawn(async move {
        let served = match (who, route) {
            (Err(message), _) | (_, Err(message)) => {
                write_frame(&mut theirs, &Response::Error { message }).await
            }
            (Ok(p), Ok(Route::Here)) => api::serve(d, p, None, theirs).await,
            (Ok(p), Ok(Route::Forward(m))) => d.forward(m, p, theirs).await,
        };
        if let Err(e) = served {
            tracing::debug!("stream ended: {e:#}");
        }
    });
}

/// Whether the request came through the sign-in proxy (or may still be
/// taken without it, with the owners warned once).
/// Copies binary messages into the request stream and its output back out,
/// until either side ends or the browser goes silent for `IDLE`. dined pings
/// every `PING_EVERY` and browsers answer by themselves, so a quiet Watch
/// stays open while its page does.
pub async fn bridge<S: AsyncRead + AsyncWrite + Unpin>(
    mut ws: WebSocketStream<S>,
    stream: tokio::io::DuplexStream,
) -> anyhow::Result<()> {
    let (mut r, mut w) = tokio::io::split(stream);
    let mut buf = vec![0u8; 64 * 1024];
    let mut heard = tokio::time::Instant::now();
    let mut ping = tokio::time::interval(PING_EVERY);
    loop {
        tokio::select! {
            msg = poll_fn(|cx| Pin::new(&mut ws).poll_next(cx)) => {
                heard = tokio::time::Instant::now();
                match msg {
                    Some(Ok(m)) if m.is_binary() => w.write_all(&m.into_payload()).await?,
                    // Pings are answered inside tokio-websockets; pongs carry nothing.
                    Some(Ok(m)) if m.is_ping() || m.is_pong() => {}
                    // A close, a text message, or a broken connection ends the stream.
                    _ => break,
                }
            },
            n = r.read(&mut buf) => match n? {
                0 => break,
                n => send(&mut ws, Message::binary(buf[..n].to_vec())).await?,
            },
            _ = ping.tick() => {
                if heard.elapsed() > IDLE {
                    break;
                }
                send(&mut ws, Message::ping(Vec::<u8>::new())).await?;
            }
        }
    }
    // RFC 6455 7.1.1: the server ends the TCP connection only after both
    // Closes. Ending it with the browser's pong or Close still unread makes
    // the kernel send a reset, and a browser that gets one drops the reply
    // it has not read yet. poll_close sends dined's Close, reads up to the
    // browser's, then shuts the connection down.
    let _ = tokio::time::timeout(CLOSE_WAIT, poll_fn(|cx| Pin::new(&mut ws).poll_close(cx))).await;
    Ok(())
}

async fn send<S: AsyncRead + AsyncWrite + Unpin>(
    ws: &mut WebSocketStream<S>,
    m: Message,
) -> anyhow::Result<()> {
    poll_fn(|cx| Pin::new(&mut *ws).poll_ready(cx)).await?;
    Pin::new(&mut *ws).start_send(m)?;
    poll_fn(|cx| Pin::new(&mut *ws).poll_flush(cx)).await?;
    Ok(())
}

/// Reads up to the blank line that ends the HTTP request head. Bytes after
/// it stay in the returned buffer for the WebSocket to read.
pub(crate) async fn read_head(tcp: &mut TcpStream) -> anyhow::Result<Vec<u8>> {
    let mut head = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
        if head.len() > MAX_HEAD {
            anyhow::bail!("request head over {MAX_HEAD} bytes");
        }
        let n = tcp.read(&mut chunk).await?;
        if n == 0 {
            anyhow::bail!("connection closed during the handshake");
        }
        head.extend_from_slice(&chunk[..n]);
    }
    Ok(head)
}

/// The Origin header, when the head has exactly one.
fn origin(head: &[u8]) -> Option<String> {
    header(head, "origin")
}

/// The value of header `wanted`, when the head has exactly one of it.
/// Only the head counts: the bytes after it (a body, the start of a
/// WebSocket's stream) need not be text.
pub(crate) fn header(head: &[u8], wanted: &str) -> Option<String> {
    let end = head.windows(4).position(|w| w == b"\r\n\r\n")?;
    let text = std::str::from_utf8(&head[..end]).ok()?;
    let mut found = text.split("\r\n").skip(1).filter_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case(wanted)
            .then(|| value.trim().to_owned())
    });
    let first = found.next()?;
    found.next().is_none().then_some(first)
}

/// The machine a WebSocket names with `?machine=<id>` on its request line.
/// None (no parameter, or an empty one) means this machine.
pub fn target(head: &[u8]) -> Result<Option<iroh::PublicKey>, String> {
    let line = head.split(|b| *b == b'\r').next().unwrap_or_default();
    let line = std::str::from_utf8(line).map_err(|_| "bad request line".to_owned())?;
    let path = line.split(' ').nth(1).unwrap_or_default();
    let query = path.split_once('?').map(|(_, q)| q).unwrap_or_default();
    let ids: Vec<String> = form_urlencoded::parse(query.as_bytes())
        .filter(|(k, _)| k == "machine")
        .map(|(_, v)| v.into_owned())
        .collect();
    match ids.as_slice() {
        [] => Ok(None),
        [id] if id.is_empty() => Ok(None),
        [id] => id
            .parse()
            .map(Some)
            .map_err(|_| format!("{id:?} is not a machine id")),
        _ => Err("name one machine per WebSocket".into()),
    }
}

pub(crate) fn status(code: u16, reason: &str) -> Vec<u8> {
    format!("HTTP/1.1 {code} {reason}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
        .into_bytes()
}

/// The TCP stream with the request head put back in front, for the
/// WebSocket handshake to read after dined has checked the Origin.
struct Replay {
    head: Vec<u8>,
    inner: TcpStream,
}

impl AsyncRead for Replay {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        if !self.head.is_empty() {
            let n = self.head.len().min(buf.remaining());
            buf.put_slice(&self.head[..n]);
            self.head.drain(..n);
            return std::task::Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for Replay {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod proxy_guard_tests {
    use super::ProxyGuard;

    #[test]
    fn only_the_secret_from_the_proxys_addresses_is_taken() {
        let proxy: std::net::IpAddr = "10.0.0.105".parse().unwrap();
        let other: std::net::IpAddr = "10.0.0.7".parse().unwrap();
        let g = ProxyGuard::new("s3cret".into()).from_addresses(vec![proxy]);
        assert!(!g.check(other, Some("s3cret")));
        assert!(!g.check(proxy, None));
        assert!(!g.check(proxy, Some("s3cre")));
        assert!(g.check(proxy, Some("s3cret")));
        let mapped: std::net::IpAddr = "::ffff:10.0.0.105".parse().unwrap();
        assert!(g.check(mapped, Some("s3cret")));
        let anywhere = ProxyGuard::new("s3cret".into());
        assert!(anywhere.check(other, Some("s3cret")));
        assert!(!anywhere.check(other, None));
        // An empty secret proves nothing.
        assert!(!ProxyGuard::new(String::new()).check(other, Some("")));
    }
}
