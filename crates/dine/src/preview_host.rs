//! Previews at their own HTTPS address, `https://<port>-<sandbox>.<domain>/`,
//! behind a reverse proxy that ends TLS with a wildcard certificate for
//! `*.<domain>`. Each sandbox port is its own
//! origin, so one preview never shares cookies or storage with another,
//! and `<domain>` is a registrable domain of its own, so no cookie of the
//! app's domain ever reaches a preview.
//!
//! Getting in: the app asks dined for a one-time link (`issue`), opening it
//! sets an HttpOnly `__Host-` cookie for that one host (`redeem`), and every
//! request after must carry that cookie (`session`). The proxy in front
//! reuses its connections to dined for different browsers, so the cookie
//! is checked on every request, never once per connection, and taken off
//! before the request reaches the sandbox.

use crate::lan::Issuer;
use dine_proto::WorkspaceId;
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt, Empty, Full};
use hyper::body::{Bytes, Incoming};
use hyper::client::conn::http1::SendRequest;
use hyper::header::{self, HeaderMap, HeaderValue};
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use std::collections::HashMap;
use std::convert::Infallible;
use std::future::Future;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::io::ReadBuf;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;

/// How long a link from the app stays usable.
const LINK_TTL: Duration = Duration::from_secs(120);
/// How long a browser stays let in after opening a link.
const SESSION_TTL: Duration = Duration::from_secs(12 * 3600);
/// Links one device or person may ask for in `MINT_WINDOW`.
const MINTS_PER_WINDOW: usize = 30;
const MINT_WINDOW: Duration = Duration::from_secs(60);

/// The path of a one-time link: `/__dine/open?t=<token>`.
pub const OPEN_PATH: &str = "/__dine/open";
/// `__Host-`: the browser keeps it only for this exact host, over HTTPS,
/// and refuses it from a page that names a `Domain`, so no preview can set
/// or replace it for another.
pub const COOKIE: &str = "__Host-dine_preview";

/// The web app's page that signs a browser in to a preview (`sign_in`):
/// `<app>/preview-auth?host=<preview host>&path=<path>`.
pub const SIGN_IN_PATH: &str = "/preview-auth";
/// Marks a refusal of a page load for want of a session, so the machine
/// the proxy reaches can send the browser to sign in when the machine
/// running the sandbox knows no web app. Taken off when it passes through
/// that machine; a machine serving the browser itself, with no web app,
/// leaves it on its refusal page, where it says nothing more.
const SIGN_IN_MARK: &str = "x-dine-sign-in";

/// The web app's address from `DINE_APP_URL`, as the base `SIGN_IN_PATH` is
/// added to (`https://dine.example.com`, or with the path the app is served
/// under). Only HTTPS: previews are HTTPS pages on another machine than
/// the app's, so a plain `http` app address (the default
/// `http://127.0.0.1:7433/` of `dine app`) is no place to sign in.
pub fn parse_app_url(s: &str) -> Result<String, String> {
    let bad = |why: &str| format!("DINE_APP_URL={s:?} {why}");
    let u = reqwest::Url::parse(s.trim()).map_err(|_| bad("is not a URL"))?;
    if u.scheme() != "https" {
        return Err(bad("is not an HTTPS address"));
    }
    if !u.username().is_empty()
        || u.password().is_some()
        || u.query().is_some()
        || u.fragment().is_some()
    {
        return Err(bad(
            "must be a plain address like https://dine.example.com/",
        ));
    }
    let host = u.host_str().ok_or_else(|| bad("names no host"))?;
    let port = u.port().map(|p| format!(":{p}")).unwrap_or_default();
    Ok(format!(
        "https://{host}{port}{}",
        u.path().trim_end_matches('/')
    ))
}

/// Whether a request is the browser loading a page in a tab (typed, a
/// bookmark, a link followed): the only kind sent to sign in. A frame,
/// a script or an API call without a session is refused.
pub fn is_page_load(method: &hyper::Method, headers: &HeaderMap) -> bool {
    let get = |n: &str| headers.get(n).and_then(|v| v.to_str().ok());
    matches!(*method, hyper::Method::GET | hyper::Method::HEAD)
        && get("sec-fetch-mode") == Some("navigate")
        && get("sec-fetch-dest") == Some("document")
}

/// Where a link goes after setting the cookie: `next` when it is a path on
/// this host (not another host's `//host/`, nor dine's own `/__dine/`),
/// else `/`.
pub fn next_path(next: Option<&str>) -> &str {
    let ok = |p: &str| {
        p.len() <= 4096
            && p.starts_with('/')
            && !p.starts_with("//")
            && !p.starts_with("/__dine/")
            && p.bytes().all(|b| b.is_ascii_graphic() && b != b'\\')
            && p.parse::<hyper::http::uri::PathAndQuery>().is_ok()
    };
    next.filter(|p| ok(p)).unwrap_or("/")
}

/// One sandbox port.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Target {
    pub workspace: WorkspaceId,
    pub port: u16,
}

/// Checks `DINE_PREVIEW_DOMAIN`: a lowercase DNS name of two labels or more.
pub fn parse_domain(s: &str) -> Result<String, String> {
    let d = s.trim().to_ascii_lowercase();
    let label_ok = |l: &str| {
        (1..=63).contains(&l.len())
            && l.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            && !l.starts_with('-')
            && !l.ends_with('-')
    };
    let labels: Vec<&str> = d.split('.').collect();
    let ok = d.len() <= 253
        && labels.len() >= 2
        && labels.iter().all(|l| label_ok(l))
        && labels
            .last()
            .is_some_and(|tld| !tld.bytes().all(|b| b.is_ascii_digit()));
    match ok {
        true => Ok(d),
        false => Err(format!(
            "DINE_PREVIEW_DOMAIN={s:?} is not a DNS name like preview.example.net"
        )),
    }
}

/// The preview's host name: `3000-k3x9ab2q.example.net`.
pub fn host_of(t: &Target, domain: &str) -> String {
    format!("{}-{}.{domain}", t.port, t.workspace.as_str())
}

/// The sandbox port a request's `Host` names, if it is a preview host of
/// `domain`. Anything else, another domain or a deeper name included, is
/// `None`.
pub fn parse_host(host: &str, domain: &str) -> Option<Target> {
    let host = host.to_ascii_lowercase();
    let host = host.strip_suffix(":443").unwrap_or(&host);
    let label = host.strip_suffix(domain)?.strip_suffix('.')?;
    let (port, workspace) = label.split_once('-')?;
    let digits = !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit());
    if !digits || port.starts_with('0') {
        return None;
    }
    Some(Target {
        port: port.parse().ok()?,
        workspace: workspace.parse().ok()?,
    })
}

struct Grant {
    target: Target,
    expires: Instant,
    issuer: Option<Issuer>,
}

/// One-time links and the sessions they became, each bound to one port.
pub struct Gate {
    links: Mutex<HashMap<String, Grant>>,
    sessions: Mutex<HashMap<String, Grant>>,
    mints: Mutex<HashMap<Option<Issuer>, Vec<Instant>>>,
    /// Bumped when sessions are ended, so open WebSockets check theirs.
    ended: tokio::sync::watch::Sender<u64>,
    link_ttl: Duration,
    session_ttl: Duration,
}

impl Default for Gate {
    fn default() -> Self {
        Self::with_ttls(LINK_TTL, SESSION_TTL)
    }
}

impl Gate {
    pub fn with_ttls(link_ttl: Duration, session_ttl: Duration) -> Self {
        Gate {
            links: Mutex::default(),
            sessions: Mutex::default(),
            mints: Mutex::default(),
            ended: tokio::sync::watch::channel(0).0,
            link_ttl,
            session_ttl,
        }
    }

    /// A new one-time token for `target`, or why not: too many asked lately.
    pub fn issue(&self, target: Target, issuer: Option<Issuer>) -> Result<String, String> {
        let now = Instant::now();
        let mut mints = self.mints.lock().unwrap();
        mints.retain(|_, at| {
            at.retain(|t| now.duration_since(*t) < MINT_WINDOW);
            !at.is_empty()
        });
        let recent = mints.entry(issuer.clone()).or_default();
        if recent.len() >= MINTS_PER_WINDOW {
            return Err("too many preview links in the last minute; try again shortly".into());
        }
        recent.push(now);
        drop(mints);
        let token = crate::lan::random_hex(32);
        let mut links = self.links.lock().unwrap();
        links.retain(|_, g| g.expires > now);
        let grant = Grant {
            target,
            expires: now + self.link_ttl,
            issuer,
        };
        links.insert(token.clone(), grant);
        Ok(token)
    }

    /// Spends a link on `target`'s host: a new session token and who made
    /// the link. A link opened on another host is spent and refused.
    pub fn redeem(&self, token: &str, target: &Target) -> Option<(String, Option<Issuer>)> {
        let now = Instant::now();
        let link = self.links.lock().unwrap().remove(token)?;
        if link.expires <= now || &link.target != target {
            return None;
        }
        let session = crate::lan::random_hex(32);
        let mut sessions = self.sessions.lock().unwrap();
        sessions.retain(|_, g| g.expires > now);
        let grant = Grant {
            target: link.target,
            expires: now + self.session_ttl,
            issuer: link.issuer.clone(),
        };
        sessions.insert(session.clone(), grant);
        Some((session, link.issuer))
    }

    /// Ends the links and sessions made by devices or people that
    /// `allowed` rejects for the sandbox they open.
    pub fn keep_issuers(&self, allowed: impl Fn(&Issuer, &WorkspaceId) -> bool) {
        let keep = |g: &Grant| {
            g.issuer
                .as_ref()
                .is_none_or(|i| allowed(i, &g.target.workspace))
        };
        self.links.lock().unwrap().retain(|_, g| keep(g));
        self.sessions.lock().unwrap().retain(|_, g| keep(g));
        self.ended.send_modify(|n| *n += 1);
    }

    /// Ends every link and session of a removed sandbox.
    pub fn forget(&self, workspace: &WorkspaceId) {
        let other = |g: &Grant| &g.target.workspace != workspace;
        self.links.lock().unwrap().retain(|_, g| other(g));
        self.sessions.lock().unwrap().retain(|_, g| other(g));
        self.ended.send_modify(|n| *n += 1);
    }

    /// The session of a request with these headers, if it may reach `target`.
    pub fn session(&self, headers: &HeaderMap, target: &Target) -> Option<String> {
        let now = Instant::now();
        let sessions = self.sessions.lock().unwrap();
        cookie_pairs(headers)
            .filter(|(name, _)| *name == COOKIE.as_bytes())
            .filter_map(|(_, v)| std::str::from_utf8(v).ok())
            .find(|v| {
                sessions
                    .get(*v)
                    .is_some_and(|g| &g.target == target && g.expires > now)
            })
            .map(str::to_owned)
    }

    /// Whether `session` still lets its browser in.
    pub fn live(&self, session: &str) -> bool {
        let now = Instant::now();
        let sessions = self.sessions.lock().unwrap();
        sessions.get(session).is_some_and(|g| g.expires > now)
    }

    /// Changes each time sessions are ended.
    pub fn changes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.ended.subscribe()
    }

    pub fn session_ttl(&self) -> Duration {
        self.session_ttl
    }
}

/// Makes a browser's request fit to pass to the sandbox: dine's cookie and
/// whatever the proxy in front added are taken off, and the sandbox sees
/// itself asked as `localhost:<port>`, as when its agent asks it, so dev
/// servers that check the `Host` (Vite) or `Origin` (Next.js) answer.
pub fn to_sandbox(headers: &mut HeaderMap, public_host: &str, port: u16) {
    let names: Vec<_> = headers.keys().cloned().collect();
    for n in names {
        let s = n.as_str();
        let proxys = ["x-forwarded-", "x-dine-", "x-auth-request-"]
            .iter()
            .any(|p| s.starts_with(p))
            || matches!(
                s,
                "forwarded" | "x-real-ip" | "proxy-authorization" | "proxy-connection"
            );
        if proxys {
            headers.remove(&n);
        }
    }
    let kept: Vec<Vec<u8>> = cookie_pairs(headers)
        .filter(|(name, _)| *name != COOKIE.as_bytes())
        .map(|(n, v)| [n, b"=", v].concat())
        .collect();
    headers.remove(header::COOKIE);
    if !kept.is_empty()
        && let Ok(v) = HeaderValue::from_bytes(&kept.join(&b"; "[..]))
    {
        headers.insert(header::COOKIE, v);
    }
    let local = format!("localhost:{port}");
    let ours = format!("https://{public_host}");
    if headers.get(header::ORIGIN).is_some_and(|o| *o == ours) {
        let o = HeaderValue::from_str(&format!("http://{local}")).expect("ASCII");
        headers.insert(header::ORIGIN, o);
    }
    headers.insert(header::HOST, HeaderValue::from_str(&local).expect("ASCII"));
}

/// Makes the sandbox's answer fit for the browser: it may not set or clear
/// dine's cookie, may not set a cookie for the whole preview domain (every
/// other preview would get it), and its redirects to `localhost:<port>`
/// point back at the preview's address.
pub fn to_browser(headers: &mut HeaderMap, public_host: &str, port: u16) {
    let dines: Vec<_> = headers
        .keys()
        .filter(|n| n.as_str().starts_with("x-dine-"))
        .cloned()
        .collect();
    for n in dines {
        headers.remove(&n);
    }
    let domain = |p: &&str| {
        let name = p.split_once('=').map_or(*p, |(n, _)| n);
        name.trim().eq_ignore_ascii_case("domain")
    };
    let cookies: Vec<HeaderValue> = headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| {
            let s = v.to_str().ok()?;
            let name = s.split_once('=').map_or(s, |(n, _)| n).trim();
            if name.eq_ignore_ascii_case(COOKIE) {
                return None;
            }
            let parts: Vec<&str> = s.split(';').map(str::trim).collect();
            if !parts.iter().any(domain) {
                return Some(v.clone());
            }
            let kept: Vec<&str> = parts.into_iter().filter(|p| !domain(p)).collect();
            HeaderValue::from_str(&kept.join("; ")).ok()
        })
        .collect();
    headers.remove(header::SET_COOKIE);
    for v in cookies {
        headers.append(header::SET_COOKIE, v);
    }
    let moved = headers.get(header::LOCATION).and_then(|l| {
        let l = l.to_str().ok()?;
        let rest = ["localhost", "127.0.0.1"]
            .iter()
            .find_map(|h| l.strip_prefix(&format!("http://{h}:{port}")))?;
        let here = rest.is_empty() || rest.starts_with(['/', '?', '#']);
        here.then(|| HeaderValue::from_str(&format!("https://{public_host}{rest}")).ok())?
    });
    if let Some(l) = moved {
        headers.insert(header::LOCATION, l);
    }
}

/// Where a sandbox runs, as the machine the proxy reaches knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// On this machine.
    Here,
    /// On another machine of the fleet, by its id: its previews are
    /// checked and served there, and this machine only passes them on.
    Elsewhere(String),
    /// Nowhere this machine has heard of.
    Unknown,
}

/// What the preview server needs of dined.
pub trait Backend: Send + Sync + 'static {
    type Io: AsyncRead + AsyncWrite + Unpin + Send + 'static;
    type Relay: AsyncRead + AsyncWrite + Unpin + Send + 'static;
    /// Where sandbox `w` runs.
    fn place(&self, w: &WorkspaceId) -> Place;
    /// A new connection to the sandbox port.
    fn connect(&self, t: &Target) -> impl Future<Output = Result<Self::Io, String>> + Send;
    /// A new stream to the preview server of `machine`
    /// (`Server::connection` there).
    fn relay(&self, machine: &str) -> impl Future<Output = Result<Self::Relay, String>> + Send;
    /// A link was opened: for the sandbox's audit log.
    fn opened(&self, t: &Target, by: Option<&Issuer>);
}

/// The preview server of one machine.
pub struct Server<B> {
    ctx: Ctx<B>,
    connections: Arc<Semaphore>,
}

impl<B: Backend> Server<B> {
    /// `app`: the web app's address (`parse_app_url`), where a browser
    /// without a session signs in, if this machine knows it.
    pub fn new(domain: String, app: Option<String>, gate: Arc<Gate>, backend: Arc<B>) -> Arc<Self> {
        Arc::new(Server {
            ctx: Ctx {
                domain,
                app,
                gate,
                backend,
                sandbox_slots: Arc::new(Semaphore::new(MAX_SANDBOX_CONNECTIONS)),
                per_sandbox: Mutex::default(),
            },
            connections: Arc::new(Semaphore::new(MAX_CONNECTIONS)),
        })
    }

    /// Serves the HTTPS proxy's connections on `listener` until dined
    /// stops. A connection from the internet is closed unanswered
    /// (`crate::exposure`), and with `proxies` named, one from any other
    /// address too.
    pub async fn listen(self: Arc<Self>, listener: TcpListener, proxies: Vec<IpAddr>) {
        let Ok(here) = listener.local_addr() else {
            return;
        };
        loop {
            let (tcp, from) = match listener.accept().await {
                Ok(c) => c,
                Err(e) => {
                    crate::accept::after_error("the preview server", &e).await;
                    continue;
                }
            };
            if !crate::exposure::answers(here.ip(), from.ip()) {
                tracing::debug!("a preview connection from {from}, on the internet: closed");
                continue;
            }
            if !proxies.is_empty() && !proxies.contains(&from.ip().to_canonical()) {
                tracing::debug!("a preview connection from {from}, not the proxy: closed");
                continue;
            }
            tokio::spawn(self.clone().connection(tcp));
        }
    }

    /// Serves one connection: from the proxy, or from the machine the proxy
    /// reaches, passing on previews of this machine's sandboxes. Either
    /// carries requests of any browser; only the sandbox connections are
    /// kept, per port.
    pub async fn connection(
        self: Arc<Self>,
        io: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
    ) {
        let Ok(_slot) = self.connections.clone().try_acquire_owned() else {
            return;
        };
        let pool: Pool = Arc::default();
        let me = self.clone();
        let svc = hyper::service::service_fn(move |req| {
            let (me, pool) = (me.clone(), pool.clone());
            async move { Ok::<_, Infallible>(me.ctx.answer(req, &pool).await) }
        });
        let _ = hyper::server::conn::http1::Builder::new()
            .timer(TokioTimer::new())
            .header_read_timeout(HEAD_TIMEOUT)
            .serve_connection(TokioIo::new(io), svc)
            .with_upgrades()
            .await;
    }
}

pub(crate) type Out = UnsyncBoxBody<Bytes, Box<dyn std::error::Error + Send + Sync>>;
type Pool = Arc<Mutex<HashMap<Upstream, SendRequest<Incoming>>>>;

/// Where a connection's requests go on: a sandbox port here, or another
/// machine's preview server.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Upstream {
    Port(Target),
    Machine(String),
}

/// Connections to dined at once; more are dropped.
const MAX_CONNECTIONS: usize = 512;
/// How long a connection from the proxy may wait for its next request
/// head. Longer than a proxy that drops idle connections after 90 s keeps
/// one, so dined never closes one the proxy is about to reuse.
const HEAD_TIMEOUT: Duration = Duration::from_secs(120);
/// How often an open WebSocket checks that its session still lets it in.
pub(crate) const RECHECK: Duration = Duration::from_secs(60);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// Hop-by-hop headers, never passed on (RFC 9110, section 7.6.1).
pub(crate) const HOP: &[&str] = &[
    "connection",
    "keep-alive",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

struct Ctx<B> {
    domain: String,
    app: Option<String>,
    gate: Arc<Gate>,
    backend: Arc<B>,
    sandbox_slots: Arc<Semaphore>,
    per_sandbox: Mutex<HashMap<WorkspaceId, Arc<Semaphore>>>,
}

impl<B: Backend> Ctx<B> {
    async fn answer(&self, req: Request<Incoming>, pool: &Pool) -> Response<Out> {
        let host = req
            .headers()
            .get(header::HOST)
            .and_then(|h| h.to_str().ok())
            .unwrap_or_default();
        let Some(t) = parse_host(host, &self.domain) else {
            return page(StatusCode::NOT_FOUND, "This is not a dine preview address.");
        };
        let back = || {
            let path = req.uri().path_and_query().map_or("/", |p| p.as_str());
            (host_of(&t, &self.domain), path.to_owned())
        };
        match self.backend.place(&t.workspace) {
            Place::Here => {}
            // That machine checks the link and the cookie itself.
            Place::Elsewhere(m) => {
                let back = is_page_load(req.method(), req.headers()).then(back);
                let r = match self.pass_on(req, &t, m, pool).await {
                    Ok(r) => r,
                    Err(r) => *r,
                };
                return self.or_sign_in_here(r, back);
            }
            // The app asks the machine that runs it, which this machine
            // then learns.
            Place::Unknown => return self.sign_in(&req, back()),
        }
        if req.uri().path() == OPEN_PATH {
            return self.open(&req, &t);
        }
        let Some(session) = self.gate.session(req.headers(), &t) else {
            return self.sign_in(&req, back());
        };
        if !from_its_sandbox(req.method(), req.headers(), &t, &self.domain) {
            return page(
                StatusCode::FORBIDDEN,
                "A page of another sandbox asked for this preview.",
            );
        }
        let public = host_of(&t, &self.domain);
        match self.forward(req, &t, &public, pool, session).await {
            Ok(r) => r,
            Err(r) => *r,
        }
    }

    /// No session: a page load goes to the web app to sign in
    /// (`<app>/preview-auth`) and comes back to `back`'s host and path;
    /// anything else is refused.
    fn sign_in(&self, req: &Request<Incoming>, back: (String, String)) -> Response<Out> {
        if !is_page_load(req.method(), req.headers()) {
            return page(
                StatusCode::UNAUTHORIZED,
                "Open this preview from dine: tap its port under the agent.",
            );
        }
        match &self.app {
            Some(app) => to_sign_in(app, back),
            None => {
                let mut r = page(
                    StatusCode::UNAUTHORIZED,
                    "This preview opens for you once you sign in to the dine web app, and this machine does not know the web app's HTTPS address. Set DINE_APP_URL=https://&lt;your web app&gt;/ in dined's environment (rerun install.sh with it), or open the preview from dine: tap its port under the agent.",
                );
                r.headers_mut()
                    .insert(SIGN_IN_MARK, HeaderValue::from_static("1"));
                r
            }
        }
    }

    /// The other machine's answer, unless it is a refusal to sign in that
    /// this machine can turn into the way to sign in.
    /// `back` is `None` unless the request was a page load: only a page
    /// load refused for want of a session (401) is sent to sign in, so a
    /// mark a sandbox put on its own answer, passed on by an older machine,
    /// changes nothing.
    fn or_sign_in_here(
        &self,
        mut r: Response<Out>,
        back: Option<(String, String)>,
    ) -> Response<Out> {
        let marked = r.headers_mut().remove(SIGN_IN_MARK).is_some();
        match (&self.app, back) {
            (Some(app), Some(back)) if marked && r.status() == StatusCode::UNAUTHORIZED => {
                to_sign_in(app, back)
            }
            _ => r,
        }
    }

    /// A one-time link: becomes a session cookie for this host, then the
    /// page asked for (`next`).
    fn open(&self, req: &Request<Incoming>, t: &Target) -> Response<Out> {
        let query: Vec<_> =
            form_urlencoded::parse(req.uri().query().unwrap_or("").as_bytes()).collect();
        let param = |name: &str| {
            query
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.as_ref())
        };
        let token = param("t").unwrap_or_default().to_owned();
        let next = next_path(param("next")).to_owned();
        let Some((session, by)) = self.gate.redeem(&token, t) else {
            return page(
                StatusCode::FORBIDDEN,
                "This preview link has expired or was already used. Open the preview again from dine.",
            );
        };
        self.backend.opened(t, by.as_ref());
        let cookie = format!(
            "{COOKIE}={session}; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age={}",
            self.gate.session_ttl().as_secs()
        );
        let mut r = page(StatusCode::SEE_OTHER, "Opening the preview.");
        let h = r.headers_mut();
        h.insert(
            header::LOCATION,
            HeaderValue::from_str(&next).expect("checked by next_path"),
        );
        h.insert(
            header::SET_COOKIE,
            HeaderValue::from_str(&cookie).expect("hex"),
        );
        r
    }

    async fn forward(
        &self,
        mut req: Request<Incoming>,
        t: &Target,
        public: &str,
        pool: &Pool,
        session: String,
    ) -> Result<Response<Out>, Box<Response<Out>>> {
        let gone = |e: String| unanswered(t, e);
        let websocket = is_websocket(req.headers());
        let browser_side = websocket.then(|| hyper::upgrade::on(&mut req));
        let h = req.headers_mut();
        for n in HOP {
            h.remove(*n);
        }
        if websocket {
            h.insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
            h.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
        }
        to_sandbox(h, public, t.port);
        let path = req.uri().path_and_query().map_or("/", |p| p.as_str());
        *req.uri_mut() = path.parse().map_err(|e| gone(format!("{e}")))?;

        // A WebSocket takes its connection for good, so it gets its own.
        let pooled = (!websocket)
            .then(|| pool.lock().unwrap().remove(&Upstream::Port(t.clone())))
            .flatten();
        // A kept connection the sandbox has closed is replaced.
        let mut send = match pooled {
            Some(mut s) => match s.ready().await {
                Ok(()) => s,
                Err(_) => self.connect(t).await?,
            },
            None => self.connect(t).await?,
        };
        send.ready().await.map_err(|e| gone(e.to_string()))?;
        let answer = send.send_request(req);
        if !websocket {
            pool.lock().unwrap().insert(Upstream::Port(t.clone()), send);
        }
        let mut resp = answer.await.map_err(|e| gone(e.to_string()))?;
        let sandbox_side = (resp.status() == StatusCode::SWITCHING_PROTOCOLS)
            .then(|| hyper::upgrade::on(&mut resp));
        let (mut parts, body) = resp.into_parts();
        for n in HOP {
            parts.headers.remove(*n);
        }
        to_browser(&mut parts.headers, public, t.port);
        if let (Some(theirs), Some(ours)) = (sandbox_side, browser_side) {
            let h = &mut parts.headers;
            h.insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
            h.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
            // Ends with its session: revoked, its sandbox removed, or expired.
            let gate = self.gate.clone();
            let mut ended = gate.changes();
            let revoked = async move {
                loop {
                    tokio::select! {
                        r = ended.changed() => if r.is_err() || !gate.live(&session) { return },
                        _ = tokio::time::sleep(RECHECK) => if !gate.live(&session) { return },
                    }
                }
            };
            tokio::spawn(splice(theirs, ours, revoked));
            return Ok(Response::from_parts(parts, empty()));
        }
        Ok(Response::from_parts(
            parts,
            body.map_err(Into::into).boxed_unsync(),
        ))
    }

    /// Passes a request for a sandbox on machine `m` to that machine's
    /// preview server as it came, Host and cookie included: dine's cookie
    /// is checked and taken off there. A WebSocket gets a stream of its own.
    async fn pass_on(
        &self,
        mut req: Request<Incoming>,
        t: &Target,
        m: String,
        pool: &Pool,
    ) -> Result<Response<Out>, Box<Response<Out>>> {
        let gone = |e: String| {
            Box::new(page(
                StatusCode::BAD_GATEWAY,
                &format!(
                    "The machine running sandbox {} did not answer: {e}",
                    t.workspace.as_str()
                ),
            ))
        };
        let websocket = is_websocket(req.headers());
        let browser_side = websocket.then(|| hyper::upgrade::on(&mut req));
        let key = Upstream::Machine(m.clone());
        let pooled = (!websocket)
            .then(|| pool.lock().unwrap().remove(&key))
            .flatten();
        let mut send = match pooled {
            Some(mut s) => match s.ready().await {
                Ok(()) => s,
                Err(_) => handshake(self.backend.relay(&m)).await.map_err(gone)?,
            },
            None => handshake(self.backend.relay(&m)).await.map_err(gone)?,
        };
        send.ready().await.map_err(|e| gone(e.to_string()))?;
        let answer = send.send_request(req);
        if !websocket {
            pool.lock().unwrap().insert(key, send);
        }
        let mut resp = answer.await.map_err(|e| gone(e.to_string()))?;
        if resp.status() == StatusCode::SWITCHING_PROTOCOLS
            && let Some(ours) = browser_side
        {
            let theirs = hyper::upgrade::on(&mut resp);
            // That machine ends it when the session ends.
            tokio::spawn(splice(theirs, ours, std::future::pending()));
            let (parts, _) = resp.into_parts();
            return Ok(Response::from_parts(parts, empty()));
        }
        let (parts, body) = resp.into_parts();
        Ok(Response::from_parts(
            parts,
            body.map_err(Into::into).boxed_unsync(),
        ))
    }

    /// A new connection into the sandbox port, if the sandbox and the
    /// previews have connections to spare.
    async fn connect(&self, t: &Target) -> Result<SendRequest<Incoming>, Box<Response<Out>>> {
        let busy = || {
            Box::new(page(
                StatusCode::SERVICE_UNAVAILABLE,
                "This sandbox's previews have too many connections open. Close some pages and try again.",
            ))
        };
        let mine = self
            .per_sandbox
            .lock()
            .unwrap()
            .entry(t.workspace.clone())
            .or_insert_with(|| Arc::new(Semaphore::new(MAX_PER_SANDBOX)))
            .clone();
        let permits = (
            mine.try_acquire_owned().map_err(|_| busy())?,
            self.sandbox_slots
                .clone()
                .try_acquire_owned()
                .map_err(|_| busy())?,
        );
        let io = async {
            let io = self.backend.connect(t).await?;
            Ok(Guarded { io, guard: permits })
        };
        handshake(io).await.map_err(|e| unanswered(t, e))
    }
}

pub(crate) fn is_websocket(h: &HeaderMap) -> bool {
    h.get(header::UPGRADE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("websocket"))
}

/// An HTTP/1 client on the connection `io` makes.
pub(crate) async fn handshake<Io: AsyncRead + AsyncWrite + Unpin + Send + 'static>(
    io: impl Future<Output = Result<Io, String>>,
) -> Result<SendRequest<Incoming>, String> {
    let io = tokio::time::timeout(CONNECT_TIMEOUT, io)
        .await
        .map_err(|_| "it took too long to connect".to_owned())??;
    let (send, conn) = hyper::client::conn::http1::handshake(TokioIo::new(io))
        .await
        .map_err(|e| e.to_string())?;
    tokio::spawn(async move {
        let _ = conn.with_upgrades().await;
    });
    Ok(send)
}

/// Copies an upgraded connection's bytes both ways until either side
/// closes or `until` is done.
pub(crate) async fn splice(
    theirs: hyper::upgrade::OnUpgrade,
    ours: hyper::upgrade::OnUpgrade,
    until: impl Future<Output = ()>,
) {
    let (Ok(a), Ok(b)) = (theirs.await, ours.await) else {
        return;
    };
    let (mut a, mut b) = (TokioIo::new(a), TokioIo::new(b));
    tokio::select! {
        _ = tokio::io::copy_bidirectional(&mut a, &mut b) => {}
        _ = until => {}
    }
}

/// A connection that holds `guard` until it closes (a WebSocket's too,
/// since an upgrade keeps the connection).
pub struct Guarded<Io, G> {
    pub io: Io,
    pub guard: G,
}

impl<Io: AsyncRead + Unpin, G: Unpin> AsyncRead for Guarded<Io, G> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.io).poll_read(cx, buf)
    }
}

impl<Io: AsyncWrite + Unpin, G: Unpin> AsyncWrite for Guarded<Io, G> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.io).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.io).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}

/// Sends the browser to the web app at `app` to sign in, and back to
/// `host` and `path` after.
fn to_sign_in(app: &str, (host, path): (String, String)) -> Response<Out> {
    let q = form_urlencoded::Serializer::new(String::new())
        .append_pair("host", &host)
        .append_pair("path", &path)
        .finish();
    let mut r = page(StatusCode::SEE_OTHER, "Signing in to the preview.");
    let to = HeaderValue::from_str(&format!("{app}{SIGN_IN_PATH}?{q}")).expect("URL-encoded");
    r.headers_mut().insert(header::LOCATION, to);
    r
}

/// The sandbox port did not answer.
fn unanswered(t: &Target, e: String) -> Box<Response<Out>> {
    Box::new(page(
        StatusCode::BAD_GATEWAY,
        &format!("Nothing answered on port {} in the sandbox: {e}", t.port),
    ))
}

pub(crate) fn empty() -> Out {
    Empty::new().map_err(|e| match e {}).boxed_unsync()
}

/// dine's own answer: a short page that is never cached or sent on.
pub(crate) fn page(status: StatusCode, message: &str) -> Response<Out> {
    let body = format!(
        "<!doctype html><meta name=viewport content=\"width=device-width\"><title>dine</title><p style=\"font:16px system-ui;margin:2em\">{message}</p>"
    );
    let mut r = Response::new(
        Full::new(Bytes::from(body))
            .map_err(|e| match e {})
            .boxed_unsync(),
    );
    *r.status_mut() = status;
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    r
}

/// Connections into one sandbox the previews may hold at once, of the
/// machine's tunnels (`MAX_TUNNELS`), so one sandbox's pages cannot take
/// them all.
pub const MAX_PER_SANDBOX: usize = 48;
/// Connections into sandboxes all previews may hold at once, leaving the
/// rest of the machine's tunnels to everything else.
const MAX_SANDBOX_CONNECTIONS: usize = 128;

/// Whether a request comes from the browser itself or from a page of the
/// same sandbox. Every preview is a subdomain of one domain, so browsers
/// treat them all as one site and send a preview's cookie on requests
/// another sandbox's page makes: such requests are refused, except a plain
/// navigation (a link to the page). A WebSocket must come from a page of
/// the same sandbox. Requests without fetch metadata come from no browser
/// page (a script with the cookie already has the session).
pub fn from_its_sandbox(
    method: &hyper::Method,
    headers: &HeaderMap,
    t: &Target,
    domain: &str,
) -> bool {
    let get = |n: &str| headers.get(n).and_then(|v| v.to_str().ok());
    // The page that asked: its Origin, else its Referer's origin.
    let same_sandbox = || {
        let from = get("origin").or_else(|| get("referer")).unwrap_or("");
        let host = from
            .strip_prefix("https://")
            .and_then(|r| r.split(['/', '?', '#']).next())
            .unwrap_or("");
        parse_host(host, domain).is_some_and(|p| p.workspace == t.workspace)
    };
    let websocket = get("upgrade").is_some_and(|u| u.eq_ignore_ascii_case("websocket"));
    if websocket {
        return same_sandbox();
    }
    let navigation = get("sec-fetch-mode") == Some("navigate")
        && matches!(*method, hyper::Method::GET | hyper::Method::HEAD);
    match get("sec-fetch-site") {
        None | Some("none" | "same-origin") => true,
        Some("same-site") => navigation || same_sandbox(),
        _ => navigation,
    }
}

/// Every `name=value` the browser sent, over all its `Cookie` headers, as
/// bytes: a page can set cookies that are not text, and they must neither
/// hide dine's cookie nor be lost.
fn cookie_pairs(headers: &HeaderMap) -> impl Iterator<Item = (&[u8], &[u8])> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .flat_map(|v| v.as_bytes().split(|b| *b == b';'))
        .filter_map(|c| {
            let c = c.trim_ascii();
            let at = c.iter().position(|b| *b == b'=')?;
            Some((c[..at].trim_ascii(), c[at + 1..].trim_ascii()))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOMAIN: &str = "preview.example.net";

    fn target(port: u16) -> Target {
        Target {
            workspace: "k3x9ab2q".parse().unwrap(),
            port,
        }
    }

    fn cookie(v: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(header::COOKIE, HeaderValue::from_str(v).unwrap());
        h
    }

    #[test]
    fn a_preview_host_names_one_sandbox_port() {
        assert_eq!(
            host_of(&target(3000), DOMAIN),
            "3000-k3x9ab2q.preview.example.net"
        );
        for host in [
            "3000-k3x9ab2q.preview.example.net",
            "3000-K3X9AB2Q.Preview.Example.NET",
            "3000-k3x9ab2q.preview.example.net:443",
        ] {
            assert_eq!(parse_host(host, DOMAIN), Some(target(3000)), "{host}");
        }
        assert_eq!(
            parse_host("1-k3x9ab2q.preview.example.net", DOMAIN),
            Some(target(1))
        );
        assert_eq!(
            parse_host("65535-k3x9ab2q.preview.example.net", DOMAIN),
            Some(target(65535))
        );
    }

    #[test]
    fn anything_else_is_not_a_preview_host() {
        for host in [
            "",
            "preview.example.net",
            "3000-k3x9ab2q.preview.example.net.evil.example",
            "3000-k3x9ab2q.evil-preview.example.net",
            "3000-k3x9ab2qpreview.example.net",
            "a.3000-k3x9ab2q.preview.example.net",
            "3000-k3x9ab2q.example.net",
            "0-k3x9ab2q.preview.example.net",
            "03000-k3x9ab2q.preview.example.net",
            "65536-k3x9ab2q.preview.example.net",
            "+300-k3x9ab2q.preview.example.net",
            "3000-k3x9ab2.preview.example.net",
            "3000-k3x9ab2q9.preview.example.net",
            "3000_k3x9ab2q.preview.example.net",
            "3000-k3x9-b2q.preview.example.net",
            "k3x9ab2q-3000.preview.example.net",
            "3000-k3x9ab2q.preview.example.net:8443",
            "3000-k3x9ab2q.preview.example.net.",
        ] {
            assert_eq!(parse_host(host, DOMAIN), None, "{host:?}");
        }
    }

    #[test]
    fn a_browser_signs_in_at_the_web_apps_https_address_only() {
        use super::parse_app_url;
        assert_eq!(
            parse_app_url("https://dine.example.com/").unwrap(),
            "https://dine.example.com"
        );
        assert_eq!(
            parse_app_url("https://example.com:8443/dine/").unwrap(),
            "https://example.com:8443/dine"
        );
        for bad in [
            "http://127.0.0.1:7433/",
            "http://dine.example.com/",
            "https://u:p@dine.example.com/",
            "https://dine.example.com/?x=1",
            "https://dine.example.com/#x",
            "dine.example.com",
        ] {
            assert!(parse_app_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_preview_domain_must_be_a_plain_dns_name() {
        assert_eq!(parse_domain(" Preview.Example.net ").as_deref(), Ok(DOMAIN));
        for bad in [
            "",
            "net",
            "https://example.net",
            "*.example.net",
            "example.net/",
            "exa mple.net",
            "-x.example.net",
            "example..net",
            "example.net:443",
        ] {
            assert!(parse_domain(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_link_opens_once_on_its_own_host_into_a_session_for_that_host() {
        let gate = Gate::default();
        let by = Some(Issuer::Person("alice@example.com".into()));
        let token = gate.issue(target(3000), by.clone()).unwrap();
        let (session, who) = gate.redeem(&token, &target(3000)).unwrap();
        assert_eq!(who, by);
        assert!(
            gate.redeem(&token, &target(3000)).is_none(),
            "a link works once"
        );

        let with = cookie(&format!("theme=dark; {COOKIE}={session}"));
        assert!(gate.session(&with, &target(3000)).is_some());
        assert!(
            !gate.session(&with, &target(3001)).is_some(),
            "a session opens only its port"
        );
        assert!(!gate.session(&HeaderMap::new(), &target(3000)).is_some());
        assert!(
            !gate
                .session(&cookie(&format!("{COOKIE}=00{session}")), &target(3000))
                .is_some()
        );
        assert!(
            !gate
                .session(&cookie(&format!("x{COOKIE}={session}")), &target(3000))
                .is_some()
        );
    }

    #[test]
    fn a_link_opened_on_another_host_is_spent_and_refused() {
        let gate = Gate::default();
        let token = gate.issue(target(3000), None).unwrap();
        assert!(gate.redeem(&token, &target(3001)).is_none());
        assert!(gate.redeem(&token, &target(3000)).is_none());
        assert!(gate.redeem("", &target(3000)).is_none());
    }

    #[test]
    fn links_and_sessions_expire() {
        let gate = Gate::with_ttls(Duration::ZERO, Duration::from_secs(60));
        let token = gate.issue(target(3000), None).unwrap();
        assert!(gate.redeem(&token, &target(3000)).is_none());

        let gate = Gate::with_ttls(Duration::from_secs(60), Duration::ZERO);
        let token = gate.issue(target(3000), None).unwrap();
        let (session, _) = gate.redeem(&token, &target(3000)).unwrap();
        assert!(
            !gate
                .session(&cookie(&format!("{COOKIE}={session}")), &target(3000))
                .is_some()
        );
    }

    #[test]
    fn one_issuer_gets_a_limited_number_of_links_a_minute() {
        let gate = Gate::default();
        let alice = Some(Issuer::Person("alice@example.com".into()));
        for _ in 0..MINTS_PER_WINDOW {
            gate.issue(target(3000), alice.clone()).unwrap();
        }
        assert!(gate.issue(target(3000), alice).is_err());
        let bob = Some(Issuer::Person("bob@example.com".into()));
        assert!(
            gate.issue(target(3000), bob).is_ok(),
            "others are not held back"
        );
    }

    #[test]
    fn revoking_an_issuer_or_removing_a_sandbox_ends_its_sessions() {
        let gate = Gate::default();
        let alice = Some(Issuer::Person("alice@example.com".into()));
        let bob = Some(Issuer::Person("bob@example.com".into()));
        let open = |by: &Option<Issuer>| {
            let t = gate.issue(target(3000), by.clone()).unwrap();
            gate.redeem(&t, &target(3000)).unwrap().0
        };
        let (a, b) = (open(&alice), open(&bob));
        let pending = gate.issue(target(3000), alice.clone()).unwrap();
        gate.keep_issuers(|i, w| {
            assert_eq!(*w, target(3000).workspace);
            *i != Issuer::Person("alice@example.com".into())
        });
        assert!(
            !gate
                .session(&cookie(&format!("{COOKIE}={a}")), &target(3000))
                .is_some()
        );
        assert!(gate.redeem(&pending, &target(3000)).is_none());
        assert!(
            gate.session(&cookie(&format!("{COOKIE}={b}")), &target(3000))
                .is_some()
        );

        gate.forget(&target(3000).workspace);
        assert!(
            !gate
                .session(&cookie(&format!("{COOKIE}={b}")), &target(3000))
                .is_some()
        );
    }

    #[test]
    fn the_sandbox_never_sees_dines_cookie_or_the_proxys_headers() {
        let mut h = HeaderMap::new();
        h.append(
            header::COOKIE,
            HeaderValue::from_static("a=1; __Host-dine_preview=secret; b=2"),
        );
        h.append(
            header::COOKIE,
            HeaderValue::from_static("__Host-dine_preview=secret"),
        );
        h.insert(
            header::HOST,
            HeaderValue::from_static("3000-k3x9ab2q.preview.example.net"),
        );
        h.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://3000-k3x9ab2q.preview.example.net"),
        );
        h.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Basic dXNlcjpwYXNz"),
        );
        for n in [
            "x-forwarded-for",
            "x-forwarded-host",
            "x-forwarded-proto",
            "x-real-ip",
            "forwarded",
            "x-dine-proxy-secret",
            "x-auth-request-email",
            "proxy-authorization",
        ] {
            h.insert(n, HeaderValue::from_static("192.0.2.7"));
        }
        to_sandbox(&mut h, "3000-k3x9ab2q.preview.example.net", 3000);
        let cookies: Vec<_> = h.get_all(header::COOKIE).iter().collect();
        assert_eq!(cookies, ["a=1; b=2"]);
        assert_eq!(h[header::HOST], "localhost:3000");
        assert_eq!(h[header::ORIGIN], "http://localhost:3000");
        // The page's own basic auth is the page's.
        assert_eq!(h[header::AUTHORIZATION], "Basic dXNlcjpwYXNz");
        let left: Vec<_> = h.keys().map(|k| k.as_str()).collect();
        assert_eq!(left.len(), 4, "{left:?}");
    }

    #[test]
    fn only_dines_cookie_leaves_and_an_origin_from_elsewhere_stays() {
        let mut h = cookie("__Host-dine_preview=secret");
        h.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://3001-k3x9ab2q.preview.example.net"),
        );
        to_sandbox(&mut h, "3000-k3x9ab2q.preview.example.net", 3000);
        assert!(h.get(header::COOKIE).is_none());
        assert_eq!(
            h[header::ORIGIN],
            "https://3001-k3x9ab2q.preview.example.net"
        );
    }

    #[test]
    fn the_sandbox_cannot_touch_dines_cookie_or_set_one_for_every_preview() {
        let mut h = HeaderMap::new();
        for v in [
            "__Host-dine_preview=mine; Path=/; Secure",
            "__host-DINE_preview=mine",
            "sid=1; Domain=preview.example.net; Path=/; HttpOnly",
            "lang=en; Path=/; domain=.example.net",
            "plain=1",
        ] {
            h.append(header::SET_COOKIE, HeaderValue::from_static(v));
        }
        h.insert(
            header::LOCATION,
            HeaderValue::from_static("http://localhost:3000/login?next=/"),
        );
        to_browser(&mut h, "3000-k3x9ab2q.preview.example.net", 3000);
        let set: Vec<_> = h
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|v| v.to_str().unwrap())
            .collect();
        assert_eq!(
            set,
            ["sid=1; Path=/; HttpOnly", "lang=en; Path=/", "plain=1"]
        );
        assert_eq!(
            h[header::LOCATION],
            "https://3000-k3x9ab2q.preview.example.net/login?next=/"
        );

        let mut h = HeaderMap::new();
        h.insert(
            header::LOCATION,
            HeaderValue::from_static("http://localhost:30001/"),
        );
        to_browser(&mut h, "3000-k3x9ab2q.preview.example.net", 3000);
        assert_eq!(
            h[header::LOCATION],
            "http://localhost:30001/",
            "another port is not this preview"
        );
    }
    #[test]
    fn a_stray_cookie_does_not_lock_the_browser_out() {
        let gate = Gate::default();
        let token = gate.issue(target(3000), None).unwrap();
        let (session, _) = gate.redeem(&token, &target(3000)).unwrap();
        let mut h = HeaderMap::new();
        h.append(
            header::COOKIE,
            HeaderValue::from_bytes(b"junk=\xff\xfe").unwrap(),
        );
        h.append(
            header::COOKIE,
            HeaderValue::from_bytes(format!("x=\u{e9}; {COOKIE}={session}").as_bytes()).unwrap(),
        );
        assert!(gate.session(&h, &target(3000)).is_some());
        to_sandbox(&mut h, "3000-k3x9ab2q.preview.example.net", 3000);
        let left = h[header::COOKIE].as_bytes();
        assert!(!left.windows(COOKIE.len()).any(|w| w == COOKIE.as_bytes()));
        assert!(left.starts_with(b"junk=\xff\xfe; x="), "{left:?}");
    }

    #[test]
    fn a_domain_attribute_with_spaces_is_still_taken_off() {
        let mut h = HeaderMap::new();
        h.append(
            header::SET_COOKIE,
            HeaderValue::from_static("sid=1; Domain =example.net; Path=/"),
        );
        h.append(
            header::SET_COOKIE,
            HeaderValue::from_static("a=1;\tDOMAIN\t= preview.example.net"),
        );
        to_browser(&mut h, "3000-k3x9ab2q.preview.example.net", 3000);
        let set: Vec<_> = h
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|v| v.to_str().unwrap())
            .collect();
        assert_eq!(set, ["sid=1; Path=/", "a=1"]);
    }

    fn asked(method: &str, pairs: &[(&str, &str)]) -> bool {
        let mut h = HeaderMap::new();
        for (n, v) in pairs {
            let n = hyper::header::HeaderName::from_bytes(n.as_bytes()).unwrap();
            h.insert(n, HeaderValue::from_str(v).unwrap());
        }
        from_its_sandbox(&method.parse().unwrap(), &h, &target(3000), DOMAIN)
    }

    #[test]
    fn a_sandboxs_own_pages_and_the_browser_itself_may_ask() {
        let me = "https://3000-k3x9ab2q.preview.example.net";
        let sibling = "https://8000-k3x9ab2q.preview.example.net";
        assert!(asked("GET", &[]), "no fetch metadata: not a browser page");
        assert!(
            asked("GET", &[("sec-fetch-site", "none")]),
            "typed or bookmarked"
        );
        assert!(asked(
            "POST",
            &[("sec-fetch-site", "same-origin"), ("origin", me)]
        ));
        assert!(
            asked(
                "POST",
                &[("sec-fetch-site", "same-site"), ("origin", sibling)]
            ),
            "the sandbox's frontend calling its own API"
        );
        assert!(asked(
            "GET",
            &[
                ("sec-fetch-site", "same-site"),
                ("referer", &format!("{sibling}/app"))
            ]
        ));
        assert!(
            asked(
                "GET",
                &[
                    ("sec-fetch-site", "cross-site"),
                    ("sec-fetch-mode", "navigate")
                ]
            ),
            "a link from anywhere opens the page"
        );
        assert!(asked("GET", &[("upgrade", "websocket"), ("origin", me)]));
    }

    #[test]
    fn another_sandboxs_pages_may_not_ask() {
        let other = "https://3000-aaaaaaaa.preview.example.net";
        assert!(!asked(
            "POST",
            &[("sec-fetch-site", "same-site"), ("origin", other)]
        ));
        assert!(!asked(
            "GET",
            &[
                ("sec-fetch-site", "same-site"),
                ("referer", &format!("{other}/"))
            ]
        ));
        assert!(
            !asked("GET", &[("sec-fetch-site", "same-site")]),
            "no Origin or Referer: refused"
        );
        assert!(!asked(
            "GET",
            &[("sec-fetch-site", "same-site"), ("origin", "null")]
        ));
        assert!(
            !asked(
                "POST",
                &[
                    ("sec-fetch-site", "same-site"),
                    ("sec-fetch-mode", "navigate"),
                    ("origin", other)
                ]
            ),
            "a form posted from another sandbox"
        );
        assert!(!asked(
            "GET",
            &[
                ("sec-fetch-site", "cross-site"),
                ("sec-fetch-mode", "no-cors")
            ]
        ));
        assert!(!asked(
            "GET",
            &[("upgrade", "websocket"), ("origin", other)]
        ));
        assert!(!asked(
            "GET",
            &[("upgrade", "websocket"), ("origin", "https://evil.example")]
        ));
        assert!(!asked("GET", &[("upgrade", "websocket")]));
    }

    #[test]
    fn revoking_or_removing_tells_open_connections_to_check_again() {
        let gate = Gate::default();
        let token = gate
            .issue(
                target(3000),
                Some(Issuer::Person("alice@example.com".into())),
            )
            .unwrap();
        let (session, _) = gate.redeem(&token, &target(3000)).unwrap();
        let headers = cookie(&format!("{COOKIE}={session}"));
        assert_eq!(
            gate.session(&headers, &target(3000)).as_deref(),
            Some(session.as_str())
        );
        let mut changes = gate.changes();
        assert!(gate.live(&session));
        gate.keep_issuers(|_, _| false);
        assert!(changes.has_changed().unwrap());
        assert!(!gate.live(&session));
        changes.mark_unchanged();
        gate.forget(&target(3000).workspace);
        assert!(changes.has_changed().unwrap());
    }
}
