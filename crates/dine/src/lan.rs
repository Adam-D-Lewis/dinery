//! Previews for phones on the same network as this machine, before a
//! preview domain exists. A phone cannot run the preview service worker
//! from a plain `http://` LAN address, so dined serves the preview itself:
//! a listener on its private address passes requests on to the sandbox
//! port. `dine open` puts the same gate in front of its 127.0.0.1 port.
//!
//! The gate reads every request the browser sends, never what the guest
//! sends. A one-time link becomes an HttpOnly cookie, and each request,
//! not only a connection's first, must carry it. Every preview of one
//! address shares its cookies (cookies ignore ports) and is one site, so
//! the gate takes every `dine_` cookie off before the sandbox, lets no
//! sandbox set one, and lets a page of another port send nothing in but a
//! navigation.

use crate::preview_host::{HOP, Out, RECHECK, empty, handshake, is_websocket, page, splice};
use http_body_util::BodyExt;
use hyper::body::Incoming;
use hyper::header::{self, HeaderMap, HeaderValue};
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use iroh::PublicKey;
use std::collections::HashMap;
use std::convert::Infallible;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncWrite};

/// How long a link from the app stays usable.
const LINK_TTL: Duration = Duration::from_secs(120);
/// How long a browser stays let in after opening a link.
const SESSION_TTL: Duration = Duration::from_secs(12 * 3600);
/// The most of a request head the gate reads.
const MAX_HEAD: usize = 8 * 1024;
/// How long a browser connection may take to send its next request head.
const HEAD_TIMEOUT: Duration = Duration::from_secs(30);
const LINK_PATH: &str = "/__dine/lan";
/// Every gate's cookie starts with this (`dine_<random>`).
const COOKIE_PREFIX: &str = "dine_";

/// Who made a link: a device of the fleet, or a signed-in person.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Issuer {
    Device(PublicKey),
    Person(String),
}

struct Entry {
    expires: Instant,
    issuer: Option<Issuer>,
}

pub struct LanGate {
    /// The address browsers reach it at, `ip:port`: the only `Host` it answers.
    host: String,
    cookie: String,
    links: Mutex<HashMap<String, Entry>>,
    sessions: Mutex<HashMap<String, Entry>>,
    link_ttl: Duration,
    session_ttl: Duration,
}

impl LanGate {
    /// The gate of the listener browsers reach at `host` (`ip:port`).
    pub fn new(host: String) -> Self {
        Self::with_ttls(host, LINK_TTL, SESSION_TTL)
    }

    pub fn with_ttls(host: String, link_ttl: Duration, session_ttl: Duration) -> Self {
        LanGate {
            host,
            // Cookies ignore ports, so each gate on this address needs its own name.
            cookie: format!("{COOKIE_PREFIX}{}", random_hex(8)),
            links: Mutex::default(),
            sessions: Mutex::default(),
            link_ttl,
            session_ttl,
        }
    }

    /// The address it answers at, `ip:port`.
    pub fn host(&self) -> &str {
        &self.host
    }

    /// A new one-time token for the link `/__dine/lan?t=<token>`.
    pub fn issue(&self, issuer: Option<Issuer>) -> String {
        let token = random_hex(32);
        let entry = Entry {
            expires: Instant::now() + self.link_ttl,
            issuer,
        };
        self.links.lock().unwrap().insert(token.clone(), entry);
        token
    }

    /// Ends the links and sessions made by devices or people that
    /// `allowed` rejects.
    pub fn keep_issuers(&self, allowed: impl Fn(&Issuer) -> bool) {
        let keep = |e: &Entry| e.issuer.as_ref().is_none_or(&allowed);
        self.links.lock().unwrap().retain(|_, e| keep(e));
        self.sessions.lock().unwrap().retain(|_, e| keep(e));
    }

    /// Serves one browser connection, passing each request it lets in to
    /// the sandbox port on a connection `connect` makes (one kept for the
    /// browser connection's requests, and one per WebSocket).
    pub async fn serve<Io, F, Fut>(
        self: Arc<Self>,
        browser: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
        connect: F,
    ) where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Io, String>> + Send + 'static,
        Io: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let upstream: Arc<
            tokio::sync::Mutex<Option<hyper::client::conn::http1::SendRequest<Incoming>>>,
        > = Arc::default();
        let connect = Arc::new(connect);
        let svc = hyper::service::service_fn(move |req| {
            let (gate, upstream, connect) = (self.clone(), upstream.clone(), connect.clone());
            async move {
                let r = match gate.check(&req) {
                    Err(r) => r,
                    Ok(session) => gate.forward(req, session, &upstream, &*connect).await,
                };
                Ok::<_, Infallible>(r)
            }
        });
        let _ = hyper::server::conn::http1::Builder::new()
            .timer(TokioTimer::new())
            .header_read_timeout(HEAD_TIMEOUT)
            .max_buf_size(MAX_HEAD)
            .serve_connection(TokioIo::new(browser), svc)
            .with_upgrades()
            .await;
    }

    /// The session `req` may pass with, or dine's answer to it: a link
    /// opened, or a refusal.
    fn check(&self, req: &Request<Incoming>) -> Result<String, Response<Out>> {
        let h = req.headers();
        if h.get(header::HOST).and_then(|v| v.to_str().ok()) != Some(self.host.as_str()) {
            return Err(page(
                StatusCode::MISDIRECTED_REQUEST,
                "This is a dine preview, opened only at its own address.",
            ));
        }
        if req.uri().path() == LINK_PATH {
            return Err(self.open(req.uri().query().unwrap_or("")));
        }
        let Some(session) = self.session(h) else {
            return Err(page(StatusCode::FORBIDDEN, "Open this preview from dine."));
        };
        if !from_this_port(req.method(), h, &self.host) {
            return Err(page(
                StatusCode::FORBIDDEN,
                "A page at another address asked for this preview.",
            ));
        }
        Ok(session)
    }

    /// Opens a one-time link: a session cookie, then the preview's root.
    fn open(&self, query: &str) -> Response<Out> {
        let token = form_urlencoded::parse(query.as_bytes())
            .find(|(k, _)| k == "t")
            .map(|(_, v)| v.into_owned())
            .unwrap_or_default();
        let Some(issuer) = take_live(&self.links, &token) else {
            return page(
                StatusCode::FORBIDDEN,
                "This preview link has expired or was already used. Open it again from dine.",
            );
        };
        let session = random_hex(32);
        let entry = Entry {
            expires: Instant::now() + self.session_ttl,
            issuer,
        };
        self.sessions.lock().unwrap().insert(session.clone(), entry);
        let cookie = format!(
            "{}={session}; Path=/; HttpOnly; SameSite=Strict; Max-Age={}",
            self.cookie,
            self.session_ttl.as_secs()
        );
        let mut r = page(StatusCode::FOUND, "Opening the preview.");
        let h = r.headers_mut();
        h.insert(header::LOCATION, HeaderValue::from_static("/"));
        h.insert(
            header::SET_COOKIE,
            HeaderValue::from_str(&cookie).expect("hex"),
        );
        r
    }

    /// The live session the request's cookie names.
    fn session(&self, headers: &HeaderMap) -> Option<String> {
        let now = Instant::now();
        let sessions = self.sessions.lock().unwrap();
        cookies(headers)
            .filter_map(|(n, v)| (n == self.cookie).then_some(v))
            .find(|v| sessions.get(*v).is_some_and(|e| e.expires > now))
            .map(str::to_owned)
    }

    fn live(&self, session: &str) -> bool {
        let now = Instant::now();
        self.sessions
            .lock()
            .unwrap()
            .get(session)
            .is_some_and(|e| e.expires > now)
    }

    async fn forward<Io, F, Fut>(
        self: &Arc<Self>,
        mut req: Request<Incoming>,
        session: String,
        upstream: &tokio::sync::Mutex<Option<hyper::client::conn::http1::SendRequest<Incoming>>>,
        connect: &F,
    ) -> Response<Out>
    where
        F: Fn() -> Fut,
        Fut: Future<Output = Result<Io, String>>,
        Io: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let gone = |e: String| {
            page(
                StatusCode::BAD_GATEWAY,
                &format!("Nothing answered in the sandbox: {e}"),
            )
        };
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
        strip_cookies(h);
        // A WebSocket takes its connection for good, so it gets its own;
        // the browser connection's other requests share one, in turn.
        let mut kept = match websocket {
            true => None,
            false => Some(upstream.lock().await),
        };
        let pooled = kept.as_mut().and_then(|k| k.take());
        let mut send = match pooled {
            Some(mut s) => match s.ready().await {
                Ok(()) => s,
                Err(_) => match handshake(connect()).await {
                    Ok(s) => s,
                    Err(e) => return gone(e),
                },
            },
            None => match handshake(connect()).await {
                Ok(s) => s,
                Err(e) => return gone(e),
            },
        };
        if let Err(e) = send.ready().await {
            return gone(e.to_string());
        }
        let answer = send.send_request(req);
        if let Some(k) = kept.as_mut() {
            **k = Some(send);
        }
        let mut resp = match answer.await {
            Ok(r) => r,
            Err(e) => return gone(e.to_string()),
        };
        drop(kept);
        let sandbox_side = (resp.status() == StatusCode::SWITCHING_PROTOCOLS)
            .then(|| hyper::upgrade::on(&mut resp));
        let (mut parts, body) = resp.into_parts();
        for n in HOP {
            parts.headers.remove(*n);
        }
        strip_set_cookies(&mut parts.headers);
        if let (Some(theirs), Some(ours)) = (sandbox_side, browser_side) {
            let h = &mut parts.headers;
            h.insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
            h.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
            // Ends with its session: revoked or expired.
            let gate = self.clone();
            let ended = async move {
                while gate.live(&session) {
                    tokio::time::sleep(RECHECK).await;
                }
            };
            tokio::spawn(splice(theirs, ours, ended));
            return Response::from_parts(parts, empty());
        }
        Response::from_parts(parts, body.map_err(Into::into).boxed_unsync())
    }
}

/// Whether a request comes from the browser itself or a page of this
/// preview (`host`, `ip:port`). Every port of one address is one site, so
/// the browser sends this preview's cookie on what another port's page
/// asks for: that is refused, but for a navigation (a link). A WebSocket
/// must come from a page of this preview. Browsers send no fetch metadata
/// to a plain http LAN address, so a request naming another `Origin` is
/// refused too.
pub fn from_this_port(method: &Method, headers: &HeaderMap, host: &str) -> bool {
    let get = |n: &str| headers.get(n).and_then(|v| v.to_str().ok());
    let this = format!("http://{host}");
    let same_origin = || get("origin").is_some_and(|o| o == this);
    if is_websocket(headers) {
        return same_origin();
    }
    // A plain http address gets no fetch metadata from browsers, but a page's
    // request names its page's origin (a form post too): another port's is refused.
    if get("origin").is_some_and(|o| o != this) {
        return false;
    }
    let navigation =
        get("sec-fetch-mode") == Some("navigate") && matches!(*method, Method::GET | Method::HEAD);
    match get("sec-fetch-site") {
        None | Some("none" | "same-origin") => true,
        _ => navigation,
    }
}

/// Every `name=value` of the request's `Cookie` headers.
fn cookies(headers: &HeaderMap) -> impl Iterator<Item = (&str, &str)> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|c| c.trim().split_once('='))
}

fn is_dines(name: &[u8]) -> bool {
    name.len() >= COOKIE_PREFIX.len()
        && name[..COOKIE_PREFIX.len()].eq_ignore_ascii_case(COOKIE_PREFIX.as_bytes())
}

/// Takes every gate's cookie off, keeping the page's own.
fn strip_cookies(headers: &mut HeaderMap) {
    let kept: Vec<Vec<u8>> = headers
        .get_all(header::COOKIE)
        .iter()
        .flat_map(|v| v.as_bytes().split(|b| *b == b';'))
        .map(|c| c.trim_ascii())
        .filter(|c| !c.is_empty())
        .filter(|c| !is_dines(c.split(|b| *b == b'=').next().unwrap_or_default()))
        .map(<[u8]>::to_vec)
        .collect();
    headers.remove(header::COOKIE);
    if !kept.is_empty()
        && let Ok(v) = HeaderValue::from_bytes(&kept.join(&b"; "[..]))
    {
        headers.insert(header::COOKIE, v);
    }
}

/// Takes off any cookie the sandbox sets with a gate's name.
fn strip_set_cookies(headers: &mut HeaderMap) {
    let kept: Vec<HeaderValue> = headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter(|v| {
            let b = v.as_bytes();
            !is_dines(
                b.split(|c| *c == b'=')
                    .next()
                    .unwrap_or_default()
                    .trim_ascii(),
            )
        })
        .cloned()
        .collect();
    headers.remove(header::SET_COOKIE);
    for v in kept {
        headers.append(header::SET_COOKIE, v);
    }
}

/// The address LAN previews listen on. `setting` is `DINE_LAN_ADDR`: `off`,
/// or an address to use instead of the detected one. Only private and
/// tailnet (100.64.0.0/10) addresses qualify, so previews never listen on
/// a public interface.
pub fn choose_addr(
    setting: Option<&str>,
    detected: Option<IpAddr>,
) -> Result<Option<Ipv4Addr>, String> {
    let lan =
        |ip: Ipv4Addr| ip.is_private() || (ip.octets()[0] == 100 && ip.octets()[1] & 0xc0 == 64);
    match setting.map(str::trim) {
        Some("off") => Ok(None),
        Some(s) => match s.parse::<Ipv4Addr>() {
            Ok(ip) if lan(ip) => Ok(Some(ip)),
            _ => Err(format!(
                "DINE_LAN_ADDR={s:?} is not a private or tailnet IPv4 address (or \"off\")"
            )),
        },
        None => Ok(match detected {
            Some(IpAddr::V4(ip)) if ip.is_private() => Some(ip),
            _ => None,
        }),
    }
}

/// The address this machine uses to reach the internet. Connecting a UDP
/// socket sends nothing; it only makes the OS pick a source address.
pub fn detect_addr() -> Option<IpAddr> {
    let s = UdpSocket::bind(("0.0.0.0", 0)).ok()?;
    s.connect(("192.0.2.1", 9)).ok()?;
    Some(s.local_addr().ok()?.ip())
}

/// Removes a live entry and returns who issued it.
fn take_live(map: &Mutex<HashMap<String, Entry>>, key: &str) -> Option<Option<Issuer>> {
    let mut map = map.lock().unwrap();
    let now = Instant::now();
    map.retain(|_, e| e.expires > now);
    map.remove(key).map(|e| e.issuer)
}

pub(crate) fn random_hex(bytes: usize) -> String {
    let mut b = vec![0u8; bytes];
    getrandom::fill(&mut b).expect("the OS random source works");
    data_encoding::HEXLOWER.encode(&b)
}
