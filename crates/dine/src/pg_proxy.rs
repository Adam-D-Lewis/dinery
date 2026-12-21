//! The Postgres proxy dined runs for a sandbox granted databases. A client
//! in the sandbox logs in with the placeholder password made for that
//! sandbox; the proxy finds the grant by it, logs in to the database itself
//! with the real password (SCRAM-SHA-256, md5 or a plain password, over TLS
//! when the credential asks), and relays the session. The real password,
//! the SCRAM exchange and the TLS keys never reach the client.
//!
//! What the client asks for does not decide anything: the user, database
//! and host are the credential's, and of its startup parameters only a few
//! harmless ones pass (`ALLOWED_PARAMS`), so `options=-c ...` cannot change
//! the session (Postgres applies other startup parameters as session
//! defaults). A read-only credential's session starts with
//! `default_transaction_read_only=on`, and every statement the client sends
//! (a simple query, statement by statement, or a Parse) is checked first
//! (`read_only_check`); function calls by OID are refused. The role should
//! still be one that can only read: this is a second layer, not the first.
//!
//! The statement timeout is the proxy's: past it, the proxy cancels the
//! statement upstream itself, so a session cannot set it away. A client's
//! cancel request names the key the proxy gave that session and is sent on
//! with the real one. `Proxy::set` without a grant refuses its placeholder
//! from then on and ends its open sessions, cancelling what they run.
//! Every session, refused ones included, ends with one `Session` record.
//! See docs/databases.md and docs/notes/credentials-research.md.

use hmac::{Hmac, KeyInit, Mac};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;

const CONNECT: Duration = Duration::from_secs(15);
/// The longest startup or password message a client may send.
const MAX_STARTUP: usize = 10_000;
/// The longest message a client may send: big enough for any query text.
const MAX_MESSAGE: usize = 64 << 20;
/// Startup parameters passed on from the client; the rest are dropped.
pub const ALLOWED_PARAMS: &[&str] = &[
    "application_name",
    "client_encoding",
    "DateStyle",
    "TimeZone",
    "extra_float_digits",
];
const SSL_REQUEST: u32 = 80877103;
const GSS_REQUEST: u32 = 80877104;
const CANCEL_REQUEST: u32 = 80877102;

/// How the proxy reaches the database over the network.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SslMode {
    /// Plain TCP: only for a database on a private network the machine is on.
    Disable,
    /// TLS, without checking whose certificate it is.
    Require,
    /// TLS, with the certificate checked against the CA and the name.
    VerifyFull,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tls {
    pub mode: SslMode,
    /// The name the certificate must be for, when it is not `host` (a relay
    /// in front of a managed database, say).
    pub name: Option<String>,
    /// The CA to trust, as PEM; else the public web roots.
    pub ca: Option<String>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Upstream {
    pub host: String,
    pub port: u16,
    pub database: String,
    pub user: String,
    pub password: String,
    pub tls: Tls,
}

impl std::fmt::Debug for Upstream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Upstream")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("database", &self.database)
            .field("user", &self.user)
            .field("tls", &self.tls)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Guard {
    pub read_only: bool,
    pub statement_timeout_ms: Option<u64>,
}

/// One database a sandbox holds, and the placeholder it logs in with.
#[derive(Clone, PartialEq, Eq)]
pub struct Grant {
    pub credential: String,
    pub placeholder: String,
    pub upstream: Upstream,
    pub guard: Guard,
}

impl std::fmt::Debug for Grant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Grant")
            .field("credential", &self.credential)
            .field("upstream", &self.upstream)
            .field("guard", &self.guard)
            .finish_non_exhaustive()
    }
}

/// What one client connection did, recorded when it ends. Never a password.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Session {
    /// The grant's credential; empty when the placeholder matched none.
    pub credential: String,
    pub started_ms: u64,
    pub ended_ms: u64,
    pub bytes_from_client: u64,
    pub bytes_to_client: u64,
    /// Statements the client sent (simple queries and Parse messages).
    pub statements: u64,
    /// Logins and statements refused.
    pub refused: u64,
    /// How it ended, in plain words.
    pub end: String,
}

type Log = Box<dyn Fn(Session) + Send + Sync>;

struct Live {
    grant: Grant,
    tls: Result<Arc<rustls::ClientConfig>, String>,
    cut: tokio::sync::watch::Sender<bool>,
}

/// Where a cancel request for a key the proxy gave goes.
struct CancelTo {
    live: Arc<Live>,
    pid: u32,
    key: Vec<u8>,
}

/// A backend key the proxy gave a client: process id and secret.
type CancelKey = (u32, Vec<u8>);

/// One sandbox's database proxy: the grants it holds now, the sessions'
/// cancel keys, and its log.
pub struct Proxy {
    grants: Mutex<Vec<Arc<Live>>>,
    cancels: Mutex<HashMap<CancelKey, Arc<CancelTo>>>,
    log: Log,
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn random<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).expect("the system's random source");
    b
}

/// The placeholder password sandbox `workspace` gets for credential
/// `credential`: derived from a key only dined holds, so it is the same
/// across restarts and differs for every sandbox and credential. It opens
/// nothing but that sandbox's own proxy.
pub fn placeholder(key: &[u8], workspace: &str, credential: &str) -> String {
    let mut m = <Hmac<Sha256> as KeyInit>::new_from_slice(key).expect("any key length");
    m.update(b"dine-pg-placeholder\0");
    m.update(workspace.as_bytes());
    m.update(b"\0");
    m.update(credential.as_bytes());
    let out = m.finalize().into_bytes();
    let hex: String = out[..20].iter().map(|b| format!("{b:02x}")).collect();
    format!("dine-pg-{hex}")
}

impl Proxy {
    pub fn new(log: Log) -> Proxy {
        Proxy {
            grants: Mutex::default(),
            cancels: Mutex::default(),
            log,
        }
    }

    /// The databases the sandbox holds from now on. One that is gone, or
    /// changed, is cut: its sessions end.
    pub fn set(&self, grants: Vec<Grant>) {
        let mut held = self.grants.lock().unwrap();
        let mut next = Vec::new();
        for g in grants {
            match held.iter().position(|l| l.grant == g) {
                Some(i) => next.push(held.remove(i)),
                None => next.push(Arc::new(Live {
                    tls: tls_config(&g.upstream.tls),
                    grant: g,
                    cut: tokio::sync::watch::channel(false).0,
                })),
            }
        }
        for gone in held.drain(..) {
            let _ = gone.cut.send(true);
        }
        *held = next;
    }

    fn find(&self, password: &[u8]) -> Option<Arc<Live>> {
        self.grants
            .lock()
            .unwrap()
            .iter()
            .find(|l| bool::from(l.grant.placeholder.as_bytes().ct_eq(password)))
            .cloned()
    }

    /// Serves one client connection until it closes.
    pub async fn serve<IO>(self: &Arc<Self>, io: IO)
    where
        IO: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let mut s = Session {
            started_ms: now_ms(),
            ..Default::default()
        };
        let end = self.session(io, &mut s).await;
        s.end = match end {
            Ok(why) | Err(why) => why,
        };
        s.ended_ms = now_ms();
        (self.log)(s);
    }

    async fn session<IO>(self: &Arc<Self>, io: IO, s: &mut Session) -> Result<String, String>
    where
        IO: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let (mut cr, mut cw) = tokio::io::split(io);
        // The startup: refuse encryption (the pipe is the sandbox's own),
        // answer a cancel, or take the parameters.
        let params = loop {
            let len = cr
                .read_u32()
                .await
                .map_err(|_| "client left before logging in")? as usize;
            if !(8..=MAX_STARTUP).contains(&len) {
                return Err(format!("client sent a malformed startup (length {len:#x})"));
            }
            let mut body = vec![0u8; len - 4];
            cr.read_exact(&mut body)
                .await
                .map_err(|_| "client left before logging in")?;
            s.bytes_from_client += len as u64;
            let code = u32::from_be_bytes(body[..4].try_into().unwrap());
            match code {
                SSL_REQUEST | GSS_REQUEST => {
                    cw.write_all(b"N").await.map_err(|e| e.to_string())?;
                    s.bytes_to_client += 1;
                }
                CANCEL_REQUEST if body.len() >= 8 => {
                    let pid = u32::from_be_bytes(body[4..8].try_into().unwrap());
                    let to = self
                        .cancels
                        .lock()
                        .unwrap()
                        .get(&(pid, body[8..].to_vec()))
                        .cloned();
                    return Ok(match to {
                        Some(to) => {
                            s.credential.clone_from(&to.live.grant.credential);
                            match cancel(&to).await {
                                Ok(()) => "cancel request sent on".into(),
                                Err(e) => format!("cancel request failed: {e}"),
                            }
                        }
                        None => {
                            s.refused += 1;
                            "cancel request for a key this sandbox was not given".into()
                        }
                    });
                }
                c if c >> 16 == 3 => {
                    break parse_params(&body[4..], c & 0xffff, &mut cw, s).await?;
                }
                _ => return Err(format!("client asked for protocol {code:#x}")),
            }
        };
        // Its password: the placeholder of one of the sandbox's grants.
        send(&mut cw, b'R', &3u32.to_be_bytes(), s).await?;
        let (kind, password) = read_msg(&mut cr, MAX_STARTUP, s).await?;
        let password = password.strip_suffix(&[0]).unwrap_or(&password);
        let live = match (kind, self.find(password)) {
            (b'p', Some(live)) => live,
            _ => {
                s.refused += 1;
                let e = error(
                    "FATAL",
                    "28P01",
                    "password authentication failed: this is not a password dine gave this sandbox",
                );
                let _ = send(&mut cw, b'E', &e, s).await;
                return Err("refused: not a placeholder of this sandbox".into());
            }
        };
        s.credential.clone_from(&live.grant.credential);
        let mut cut = live.cut.subscribe();
        let revoked = *cut.borrow();
        if revoked {
            return Err("revoked".into());
        }
        let up = match tokio::time::timeout(CONNECT * 2, login(&live, &params)).await {
            Ok(Ok(up)) => up,
            other => {
                let why = match other {
                    Ok(Err(why)) => why,
                    _ => "the database did not answer in time".to_string(),
                };
                let e = error(
                    "FATAL",
                    "08001",
                    &format!("dine could not log in to the database: {why}"),
                );
                let _ = send(&mut cw, b'E', &e, s).await;
                return Err(format!("upstream login failed: {why}"));
            }
        };
        let Login {
            conn,
            pid,
            key,
            hello,
        } = up;
        // The client gets its own key; a cancel with it is sent on with the real one.
        let mine = (
            u32::from_be_bytes(random::<4>()) & 0x7fff_ffff,
            random::<4>().to_vec(),
        );
        let to = Arc::new(CancelTo {
            live: live.clone(),
            pid,
            key,
        });
        self.cancels
            .lock()
            .unwrap()
            .insert(mine.clone(), to.clone());
        let _forget = Forget(self.clone(), mine.clone());
        let mut k = mine.0.to_be_bytes().to_vec();
        k.extend(&mine.1);
        let mut first = msg(b'R', &0u32.to_be_bytes());
        for (kind, body) in &hello {
            first.extend(msg(*kind, body));
        }
        first.extend(msg(b'K', &k));
        first.extend(msg(b'Z', b"I"));
        cw.write_all(&first).await.map_err(|e| e.to_string())?;
        s.bytes_to_client += first.len() as u64;

        let (ur, uw) = tokio::io::split(conn);
        let (tx, rx) = mpsc::channel::<Down>(64);
        let state = Arc::new(Mutex::new(Shared::default()));
        let guard = live.grant.guard.clone();
        let up_task = tokio::spawn(from_upstream(ur, tx.clone()));
        let client_task = tokio::spawn(from_client(cr, uw, tx, state.clone(), guard.read_only));
        let _abort = (Abort(up_task), Abort(client_task));
        let ended = to_client(
            &mut cw,
            rx,
            &state,
            &mut cut,
            &to,
            guard.statement_timeout_ms,
            s,
        )
        .await;
        {
            let st = state.lock().unwrap();
            s.bytes_from_client += st.bytes_from_client;
            s.statements += st.statements;
            s.refused += st.refused;
        }
        if ended == "revoked" {
            // Stop what it runs, so the backend does not live on.
            let _ = cancel(&to).await;
        }
        Ok(ended)
    }
}

/// Removes a session's cancel key when it ends.
struct Forget(Arc<Proxy>, CancelKey);

impl Drop for Forget {
    fn drop(&mut self) {
        self.0.cancels.lock().unwrap().remove(&self.1);
    }
}

struct Abort(tokio::task::JoinHandle<()>);

impl Drop for Abort {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The client's startup parameters that pass (`ALLOWED_PARAMS`). A client
/// asking for a newer protocol, or for protocol options, is told 3.0.
async fn parse_params<W: AsyncWrite + Unpin>(
    body: &[u8],
    minor: u32,
    cw: &mut W,
    s: &mut Session,
) -> Result<Vec<(String, String)>, String> {
    let mut fields = body
        .split(|b| *b == 0)
        .map(|f| String::from_utf8_lossy(f).into_owned());
    let mut kept = Vec::new();
    let mut options = Vec::new();
    while let Some(k) = fields.next().filter(|k| !k.is_empty()) {
        let v = fields.next().unwrap_or_default();
        if k.starts_with("_pq_.") {
            options.push(k);
        } else if ALLOWED_PARAMS.contains(&k.as_str()) && v.len() <= 256 {
            kept.push((k, v));
        }
    }
    if minor > 0 || !options.is_empty() {
        let mut b = 0u32.to_be_bytes().to_vec();
        b.extend((options.len() as u32).to_be_bytes());
        for o in &options {
            b.extend(o.as_bytes());
            b.push(0);
        }
        send(cw, b'v', &b, s).await?;
    }
    Ok(kept)
}

fn msg(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut m = Vec::with_capacity(body.len() + 5);
    m.push(kind);
    m.extend(((body.len() + 4) as u32).to_be_bytes());
    m.extend(body);
    m
}

async fn send<W: AsyncWrite + Unpin>(
    w: &mut W,
    kind: u8,
    body: &[u8],
    s: &mut Session,
) -> Result<(), String> {
    let m = msg(kind, body);
    w.write_all(&m).await.map_err(|e| e.to_string())?;
    s.bytes_to_client += m.len() as u64;
    Ok(())
}

async fn read_msg<R: AsyncRead + Unpin>(
    r: &mut R,
    max: usize,
    s: &mut Session,
) -> Result<(u8, Vec<u8>), String> {
    let kind = r.read_u8().await.map_err(|_| "client left")?;
    let len = r.read_u32().await.map_err(|_| "client left")? as usize;
    if len < 4 || len - 4 > max {
        return Err("client sent a malformed message".into());
    }
    let mut b = vec![0u8; len - 4];
    r.read_exact(&mut b).await.map_err(|_| "client left")?;
    s.bytes_from_client += len as u64 + 1;
    Ok((kind, b))
}

/// What a sandbox's connection gets while its databases cannot be served:
/// after its startup, a FATAL error psql prints (57P03, cannot connect now).
pub async fn unavailable<IO>(io: IO, message: &str)
where
    IO: AsyncRead + AsyncWrite + Unpin,
{
    let (mut r, mut w) = tokio::io::split(io);
    loop {
        let Ok(len) = r.read_u32().await else { return };
        let len = len as usize;
        if !(8..=MAX_STARTUP).contains(&len) {
            return;
        }
        let mut body = vec![0u8; len - 4];
        if r.read_exact(&mut body).await.is_err() {
            return;
        }
        match u32::from_be_bytes(body[..4].try_into().unwrap()) {
            SSL_REQUEST | GSS_REQUEST => {
                if w.write_all(b"N").await.is_err() {
                    return;
                }
            }
            _ => break,
        }
    }
    let e = error("FATAL", "57P03", message);
    let mut m = vec![b'E'];
    m.extend(((e.len() + 4) as u32).to_be_bytes());
    m.extend(e);
    let _ = w.write_all(&m).await;
    let _ = w.shutdown().await;
}

/// An ErrorResponse body.
fn error(severity: &str, code: &str, message: &str) -> Vec<u8> {
    let mut b = Vec::new();
    for (t, v) in [
        (b'S', severity),
        (b'V', severity),
        (b'C', code),
        (b'M', message),
    ] {
        b.push(t);
        b.extend(v.as_bytes());
        b.push(0);
    }
    b.push(0);
    b
}

/// The message field of an ErrorResponse body.
fn error_text(b: &[u8]) -> String {
    b.split(|c| *c == 0)
        .find(|f| f.first() == Some(&b'M'))
        .map(|f| String::from_utf8_lossy(&f[1..]).into_owned())
        .unwrap_or_else(|| "an error with no message".into())
}

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

/// A connection to the database, TLS as the credential asks. After the
/// server's one-byte answer to SSLRequest nothing else is read before the
/// handshake (CVE-2021-23222), and there is no plain-text fallback.
async fn dial(live: &Live) -> Result<Box<dyn Io>, String> {
    let u = &live.grant.upstream;
    let tcp = tokio::time::timeout(
        CONNECT,
        tokio::net::TcpStream::connect((u.host.as_str(), u.port)),
    )
    .await
    .map_err(|_| format!("{}:{} did not answer", u.host, u.port))?
    .map_err(|e| format!("{}:{}: {e}", u.host, u.port))?;
    let _ = tcp.set_nodelay(true);
    if u.tls.mode == SslMode::Disable {
        return Ok(Box::new(tcp));
    }
    let mut tcp = tcp;
    let mut req = 8u32.to_be_bytes().to_vec();
    req.extend(SSL_REQUEST.to_be_bytes());
    tcp.write_all(&req).await.map_err(|e| e.to_string())?;
    let mut one = [0u8; 1];
    tcp.read_exact(&mut one).await.map_err(|e| e.to_string())?;
    if one[0] != b'S' {
        return Err("the database does not offer TLS, and the credential asks for it".into());
    }
    let cfg = live.tls.clone()?;
    let name = u.tls.name.clone().unwrap_or_else(|| u.host.clone());
    let name = ServerName::try_from(name.clone())
        .map_err(|_| format!("{name:?} is not a TLS server name"))?;
    let tls = tokio_rustls::TlsConnector::from(cfg)
        .connect(name, tcp)
        .await
        .map_err(|e| format!("TLS: {e}"))?;
    Ok(Box::new(tls))
}

fn tls_config(t: &Tls) -> Result<Arc<rustls::ClientConfig>, String> {
    let provider = dine_tls::provider();
    let b = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?;
    let cfg = match t.mode {
        SslMode::Require => b
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AnyCert(provider)))
            .with_no_client_auth(),
        _ => {
            let mut roots = rustls::RootCertStore::empty();
            match &t.ca {
                Some(pem) => {
                    for c in CertificateDer::pem_slice_iter(pem.as_bytes()) {
                        let c = c.map_err(|e| format!("the database's CA is not PEM: {e}"))?;
                        roots
                            .add(c)
                            .map_err(|e| format!("the database's CA is not a certificate: {e}"))?;
                    }
                }
                None => roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned()),
            }
            b.with_root_certificates(roots).with_no_client_auth()
        }
    };
    Ok(Arc::new(cfg))
}

/// `sslmode=require`: any certificate, as libpq does; the signatures are
/// still checked, so the session is encrypted to whoever holds the key.
#[derive(Debug)]
struct AnyCert(Arc<rustls::crypto::CryptoProvider>);

impl rustls::client::danger::ServerCertVerifier for AnyCert {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// A session logged in upstream: the connection, the backend's real cancel
/// key, and the ParameterStatus and notice messages for the client.
struct Login {
    conn: Box<dyn Io>,
    pid: u32,
    key: Vec<u8>,
    hello: Vec<(u8, Vec<u8>)>,
}

async fn read_up<R: AsyncRead + Unpin>(r: &mut R) -> Result<(u8, Vec<u8>), String> {
    let kind = r
        .read_u8()
        .await
        .map_err(|e| format!("the database closed: {e}"))?;
    let len = r.read_u32().await.map_err(|e| e.to_string())? as usize;
    if !(4..=MAX_STARTUP * 10).contains(&len) {
        return Err("the database sent a malformed message".into());
    }
    let mut b = vec![0u8; len - 4];
    r.read_exact(&mut b).await.map_err(|e| e.to_string())?;
    Ok((kind, b))
}

async fn login(live: &Live, client: &[(String, String)]) -> Result<Login, String> {
    let u = &live.grant.upstream;
    let g = &live.grant.guard;
    let mut conn = dial(live).await?;
    let mut params: Vec<(String, String)> = vec![
        ("user".into(), u.user.clone()),
        ("database".into(), u.database.clone()),
    ];
    if !client.iter().any(|(k, _)| k == "application_name") {
        params.push(("application_name".into(), "dine".into()));
    }
    params.extend(client.iter().cloned());
    if g.read_only {
        params.push(("default_transaction_read_only".into(), "on".into()));
    }
    if let Some(ms) = g.statement_timeout_ms {
        params.push(("statement_timeout".into(), ms.to_string()));
    }
    let mut body = 196608u32.to_be_bytes().to_vec();
    for (k, v) in &params {
        body.extend(k.as_bytes());
        body.push(0);
        body.extend(v.as_bytes());
        body.push(0);
    }
    body.push(0);
    let mut start = ((body.len() + 4) as u32).to_be_bytes().to_vec();
    start.extend(body);
    conn.write_all(&start).await.map_err(|e| e.to_string())?;
    let mut scram: Option<Scram> = None;
    loop {
        let (kind, b) = read_up(&mut conn).await?;
        match kind {
            b'E' => return Err(error_text(&b)),
            b'R' if b.len() >= 4 => {
                let code = u32::from_be_bytes(b[..4].try_into().unwrap());
                let reply = match code {
                    0 => break,
                    3 => {
                        let mut p = u.password.as_bytes().to_vec();
                        p.push(0);
                        p
                    }
                    5 if b.len() >= 8 => {
                        let inner = md5_hex(&[u.password.as_bytes(), u.user.as_bytes()].concat());
                        let mut p =
                            format!("md5{}", md5_hex(&[inner.as_bytes(), &b[4..8]].concat()))
                                .into_bytes();
                        p.push(0);
                        p
                    }
                    10 => {
                        let offered: Vec<&[u8]> = b[4..].split(|c| *c == 0).collect();
                        if !offered.contains(&&b"SCRAM-SHA-256"[..]) {
                            return Err("the database offers no SASL method dine knows".into());
                        }
                        let s = Scram::new();
                        let first = s.client_first();
                        let mut p = b"SCRAM-SHA-256\0".to_vec();
                        p.extend((first.len() as u32).to_be_bytes());
                        p.extend(first.as_bytes());
                        scram = Some(s);
                        p
                    }
                    11 => {
                        let s = scram.as_mut().ok_or("the database skipped a SCRAM step")?;
                        s.client_final(&u.password, &b[4..])?.into_bytes()
                    }
                    12 => {
                        let s = scram.as_mut().ok_or("the database skipped a SCRAM step")?;
                        s.check_server(&b[4..])?;
                        continue;
                    }
                    other => {
                        return Err(format!(
                            "the database asks for a login dine does not do ({other})"
                        ));
                    }
                };
                conn.write_all(&msg(b'p', &reply))
                    .await
                    .map_err(|e| e.to_string())?;
            }
            _ => return Err("the database answered the login oddly".into()),
        }
    }
    if scram.as_ref().is_some_and(|s| !s.verified) {
        return Err("the database did not prove it knows the password (SCRAM)".into());
    }
    let (mut pid, mut key, mut hello) = (0, Vec::new(), Vec::new());
    loop {
        let (kind, b) = read_up(&mut conn).await?;
        match kind {
            b'K' if b.len() >= 8 => {
                pid = u32::from_be_bytes(b[..4].try_into().unwrap());
                key = b[4..].to_vec();
            }
            b'S' | b'N' => hello.push((kind, b)),
            b'Z' => break,
            b'E' => return Err(error_text(&b)),
            _ => {}
        }
    }
    Ok(Login {
        conn,
        pid,
        key,
        hello,
    })
}

/// Sends a cancel request for the backend `to` names, on a connection of
/// its own, as Postgres wants.
async fn cancel(to: &CancelTo) -> Result<(), String> {
    let mut c = dial(&to.live).await?;
    let mut m = ((12 + to.key.len()) as u32).to_be_bytes().to_vec();
    m.extend(CANCEL_REQUEST.to_be_bytes());
    m.extend(to.pid.to_be_bytes());
    m.extend(&to.key);
    c.write_all(&m).await.map_err(|e| e.to_string())?;
    c.flush().await.map_err(|e| e.to_string())?;
    // The server closes without a word; wait for that, briefly.
    let mut b = [0u8; 1];
    let _ = tokio::time::timeout(Duration::from_secs(2), c.read(&mut b)).await;
    Ok(())
}

/// SCRAM-SHA-256 as a client (RFC 5802, RFC 7677), without channel binding.
struct Scram {
    nonce: String,
    first_bare: String,
    auth_message: Option<String>,
    server_key: Option<[u8; 32]>,
    verified: bool,
}

fn hmac(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut m = <Hmac<Sha256> as KeyInit>::new_from_slice(key).expect("any key length");
    m.update(data);
    m.finalize().into_bytes().into()
}

impl Scram {
    fn new() -> Scram {
        let nonce = data_encoding::BASE64.encode(&random::<18>());
        Scram {
            first_bare: format!("n=,r={nonce}"),
            nonce,
            auth_message: None,
            server_key: None,
            verified: false,
        }
    }

    fn client_first(&self) -> String {
        format!("n,,{}", self.first_bare)
    }

    fn client_final(&mut self, password: &str, server_first: &[u8]) -> Result<String, String> {
        let sf =
            std::str::from_utf8(server_first).map_err(|_| "a SCRAM message that is not text")?;
        let attr = |k: &str| {
            sf.split(',')
                .find_map(|a| a.strip_prefix(k).map(str::to_owned))
        };
        let nonce = attr("r=").ok_or("SCRAM without a nonce")?;
        if !nonce.starts_with(&self.nonce) || nonce.len() <= self.nonce.len() {
            return Err("the database's SCRAM nonce does not extend dine's".into());
        }
        let salt = data_encoding::BASE64
            .decode(attr("s=").ok_or("SCRAM without a salt")?.as_bytes())
            .map_err(|_| "SCRAM salt is not base64")?;
        let rounds: u32 = attr("i=")
            .and_then(|i| i.parse().ok())
            .ok_or("SCRAM without an iteration count")?;
        if !(1..=10_000_000).contains(&rounds) {
            return Err("SCRAM iteration count out of range".into());
        }
        // Hi(): PBKDF2 with HMAC-SHA-256, one block.
        let mut u = hmac(
            password.as_bytes(),
            &[&salt[..], &1u32.to_be_bytes()].concat(),
        );
        let mut salted = u;
        for _ in 1..rounds {
            u = hmac(password.as_bytes(), &u);
            salted.iter_mut().zip(u).for_each(|(a, b)| *a ^= b);
        }
        let client_key = hmac(&salted, b"Client Key");
        let stored: [u8; 32] = Sha256::digest(client_key).into();
        let without_proof = format!("c=biws,r={nonce}");
        let auth = format!("{},{sf},{without_proof}", self.first_bare);
        let sig = hmac(&stored, auth.as_bytes());
        let proof: Vec<u8> = client_key.iter().zip(sig).map(|(a, b)| a ^ b).collect();
        self.server_key = Some(hmac(&salted, b"Server Key"));
        self.auth_message = Some(auth);
        Ok(format!(
            "{without_proof},p={}",
            data_encoding::BASE64.encode(&proof)
        ))
    }

    fn check_server(&mut self, server_final: &[u8]) -> Result<(), String> {
        let (Some(key), Some(auth)) = (&self.server_key, &self.auth_message) else {
            return Err("the database skipped a SCRAM step".into());
        };
        let sf =
            std::str::from_utf8(server_final).map_err(|_| "a SCRAM message that is not text")?;
        let v = sf
            .split(',')
            .find_map(|a| a.strip_prefix("v="))
            .ok_or("the database's SCRAM answer has no proof")?;
        let want = data_encoding::BASE64.encode(&hmac(key, auth.as_bytes()));
        if !bool::from(want.as_bytes().ct_eq(v.as_bytes())) {
            return Err(
                "the database's SCRAM proof is wrong: it is not the database the credential names"
                    .into(),
            );
        }
        self.verified = true;
        Ok(())
    }
}

/// MD5 (RFC 1321) as hex, for Postgres's md5 login only.
fn md5_hex(data: &[u8]) -> String {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    let k: Vec<u32> = (0..64)
        .map(|i| ((i as f64 + 1.0).sin().abs() * 4294967296.0) as u32)
        .collect();
    let (mut a0, mut b0, mut c0, mut d0) =
        (0x67452301u32, 0xefcdab89u32, 0x98badcfeu32, 0x10325476u32);
    let mut m = data.to_vec();
    m.push(0x80);
    while m.len() % 64 != 56 {
        m.push(0);
    }
    m.extend(((data.len() as u64) * 8).to_le_bytes());
    for chunk in m.chunks(64) {
        let w: Vec<u32> = chunk
            .chunks(4)
            .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
            .collect();
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let f = f.wrapping_add(a).wrapping_add(k[i]).wrapping_add(w[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f.rotate_left(S[i]));
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }
    [a0, b0, c0, d0]
        .iter()
        .flat_map(|x| x.to_le_bytes())
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// What the writer to the client gets, in the order things happened.
enum Down {
    /// Bytes from the database, up to (not including) a ReadyForQuery.
    Bytes(Vec<u8>),
    /// A ReadyForQuery from the database, with its status.
    Ready(u8),
    /// The database closed or sent something unreadable.
    Gone(String),
    /// The proxy's own answer to a refused message: written once the
    /// database answered `after` sync points (or, `before_ready`, just
    /// before its answer to sync point `after + 1`), then a ReadyForQuery
    /// when `ready`.
    Refusal {
        error: Vec<u8>,
        after: u64,
        before_ready: bool,
        ready: bool,
    },
    /// The client left.
    ClientGone(String),
}

/// What the two directions share.
#[derive(Default)]
struct Shared {
    /// When the statement now running was sent, if one is.
    busy: Option<Instant>,
    bytes_from_client: u64,
    statements: u64,
    refused: u64,
}

/// Reads the database's messages and passes them on, ReadyForQuery apart.
async fn from_upstream<R: AsyncRead + Unpin>(mut r: R, tx: mpsc::Sender<Down>) {
    let why = loop {
        let mut head = [0u8; 5];
        if let Err(e) = r.read_exact(&mut head).await {
            break format!("the database closed the connection: {e}");
        }
        let len = u32::from_be_bytes(head[1..].try_into().unwrap()) as usize;
        if len < 4 {
            break "the database sent a malformed message".into();
        }
        if head[0] == b'Z' {
            let mut st = [0u8; 1];
            if len != 5 || r.read_exact(&mut st).await.is_err() {
                break "the database sent a malformed message".into();
            }
            if tx.send(Down::Ready(st[0])).await.is_err() {
                return;
            }
            continue;
        }
        // Streamed in pieces: a row can be large.
        let mut left = len - 4;
        let mut first = head.to_vec();
        loop {
            let n = left.min(64 * 1024);
            let mut b = std::mem::take(&mut first);
            let at = b.len();
            b.resize(at + n, 0);
            if let Err(e) = r.read_exact(&mut b[at..]).await {
                let _ = tx
                    .send(Down::Gone(format!(
                        "the database closed the connection: {e}"
                    )))
                    .await;
                return;
            }
            left -= n;
            if tx.send(Down::Bytes(b)).await.is_err() {
                return;
            }
            if left == 0 {
                break;
            }
        }
    };
    let _ = tx.send(Down::Gone(why)).await;
}

/// Reads the client's messages, checks them against the guard and sends
/// them on. A refused one never reaches the database: the client gets an
/// error in its place, in order (`Down::Refusal`).
async fn from_client<R, W>(
    mut r: R,
    mut w: W,
    tx: mpsc::Sender<Down>,
    state: Arc<Mutex<Shared>>,
    read_only: bool,
) where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let refusal = |why: String| {
        error(
            "ERROR",
            "25006",
            &format!("this database is read-only through dine: {why}"),
        )
    };
    // Sync points (Query, Sync, FunctionCall) sent on; whether the batch
    // since the last one sent anything; whether it is being skipped.
    let (mut syncs, mut batch_sent, mut skipping) = (0u64, false, false);
    let mut pending_error: Option<Vec<u8>> = None;
    let why = loop {
        let mut s = Session::default();
        let (kind, body) = match read_msg(&mut r, MAX_MESSAGE, &mut s).await {
            Ok(m) => m,
            Err(e) => break e,
        };
        {
            let mut st = state.lock().unwrap();
            st.bytes_from_client += s.bytes_from_client;
            if matches!(kind, b'Q' | b'P') {
                st.statements += 1;
            }
        }
        let refuse = |kind: u8, body: &[u8]| -> Option<String> {
            if !read_only {
                return None;
            }
            match kind {
                b'Q' => read_only_check(&cstring(body)).err(),
                b'P' => {
                    // Parse: the statement's name, then its text.
                    let text = body.splitn(3, |b| *b == 0).nth(1).unwrap_or_default();
                    read_only_check(&String::from_utf8_lossy(text)).err()
                }
                b'F' => Some("function calls by OID are not allowed".into()),
                b'd' | b'c' | b'f' => Some("COPY into the database is not allowed".into()),
                _ => None,
            }
        };
        if skipping {
            // The rest of a refused batch, up to its Sync, is dropped.
            if kind == b'S' {
                skipping = false;
                let error = pending_error.take().unwrap_or_default();
                let item = if batch_sent {
                    // The database must answer what it already got.
                    if w.write_all(&msg(b'S', &[])).await.is_err() {
                        break "the database connection broke".into();
                    }
                    syncs += 1;
                    Down::Refusal {
                        error,
                        after: syncs - 1,
                        before_ready: true,
                        ready: false,
                    }
                } else {
                    Down::Refusal {
                        error,
                        after: syncs,
                        before_ready: false,
                        ready: true,
                    }
                };
                batch_sent = false;
                if tx.send(item).await.is_err() {
                    return;
                }
            }
            continue;
        }
        if let Some(why) = refuse(kind, &body) {
            state.lock().unwrap().refused += 1;
            match kind {
                b'Q' | b'F' => {
                    let item = Down::Refusal {
                        error: refusal(why),
                        after: syncs,
                        before_ready: false,
                        ready: true,
                    };
                    if tx.send(item).await.is_err() {
                        return;
                    }
                }
                _ => {
                    skipping = true;
                    pending_error = Some(refusal(why));
                }
            }
            continue;
        }
        match kind {
            b'Q' | b'F' | b'S' => {
                syncs += 1;
                batch_sent = false;
            }
            b'X' => {}
            _ => batch_sent = true,
        }
        if matches!(kind, b'Q' | b'F' | b'E') {
            let mut st = state.lock().unwrap();
            st.busy.get_or_insert_with(Instant::now);
        }
        if w.write_all(&msg(kind, &body)).await.is_err() {
            break "the database connection broke".into();
        }
        if kind == b'X' {
            break "client closed the session".into();
        }
    };
    let _ = tx.send(Down::ClientGone(why)).await;
}

fn cstring(b: &[u8]) -> String {
    String::from_utf8_lossy(b.strip_suffix(&[0]).unwrap_or(b)).into_owned()
}

/// Writes to the client, in order, until the session ends: the database's
/// messages, the proxy's refusals, and on revocation a final error. Also
/// keeps the statement timeout. Returns how it ended.
async fn to_client<W: AsyncWrite + Unpin>(
    cw: &mut W,
    mut rx: mpsc::Receiver<Down>,
    state: &Mutex<Shared>,
    cut: &mut tokio::sync::watch::Receiver<bool>,
    to: &CancelTo,
    timeout_ms: Option<u64>,
    s: &mut Session,
) -> String {
    let mut readies = 0u64;
    let mut status = b'I';
    let mut held: Vec<Down> = Vec::new();
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    let mut cancelled_at: Option<Instant> = None;
    loop {
        let ev = tokio::select! {
            ev = rx.recv() => match ev {
                Some(ev) => ev,
                None => return "the session ended".into(),
            },
            _ = async { let _ = cut.wait_for(|c| *c).await; } => {
                let e = error("FATAL", "57P01", "dine revoked this database for the sandbox");
                let _ = send(cw, b'E', &e, s).await;
                return "revoked".into();
            }
            _ = tick.tick() => {
                let busy = state.lock().unwrap().busy;
                if let (Some(ms), Some(since)) = (timeout_ms, busy)
                    && since.elapsed() >= Duration::from_millis(ms)
                    && cancelled_at.is_none_or(|c| c < since)
                {
                    cancelled_at = Some(Instant::now());
                    let _ = cancel(to).await;
                }
                continue;
            }
        };
        let mut out: Vec<u8> = Vec::new();
        match ev {
            Down::Bytes(b) => out = b,
            Down::Ready(st) => {
                // Refusals due just before this answer.
                held.retain(|h| match h {
                    Down::Refusal {
                        error,
                        after,
                        before_ready: true,
                        ..
                    } if *after == readies => {
                        out.extend(msg(b'E', error));
                        false
                    }
                    _ => true,
                });
                readies += 1;
                status = st;
                out.extend(msg(b'Z', &[st]));
                let mut st = state.lock().unwrap();
                st.busy = None;
            }
            Down::Gone(why) | Down::ClientGone(why) => {
                return why;
            }
            r @ Down::Refusal { .. } => held.push(r),
        }
        // Refusals whose turn has come.
        held.retain(|h| match h {
            Down::Refusal {
                error,
                after,
                before_ready: false,
                ready,
            } if *after <= readies => {
                out.extend(msg(b'E', error));
                if *ready {
                    out.extend(msg(b'Z', &[status]));
                }
                false
            }
            _ => true,
        });
        if !out.is_empty() {
            if cw.write_all(&out).await.is_err() {
                return "client left".into();
            }
            s.bytes_to_client += out.len() as u64;
        }
    }
}

/// Whether `sql` (one or more statements) only reads, for a read-only
/// credential. `Err` says why not, in plain words.
pub fn read_only_check(sql: &str) -> Result<(), String> {
    statements(sql).iter().try_for_each(|s| statement_check(s))
}

#[derive(Debug, PartialEq)]
enum Tok {
    Word(String),
    /// A quoted name, exactly as Postgres reads it (`""` is one `"`).
    Quoted(String),
    /// A quoted name with Unicode escapes (`U&"..."`), which can spell
    /// any name.
    Escaped,
    Other,
}

/// The statements of `sql`, each as its words (upper case) and other
/// tokens, with comments, strings, quoted names and dollar-quoted bodies
/// passed over whole.
fn statements(sql: &str) -> Vec<Vec<Tok>> {
    let c: Vec<char> = sql.chars().collect();
    let (mut i, mut out, mut cur) = (0usize, Vec::new(), Vec::new());
    while i < c.len() {
        let ch = c[i];
        if ch == ';' {
            out.push(std::mem::take(&mut cur));
            i += 1;
        } else if ch.is_whitespace() {
            i += 1;
        } else if ch == '-' && c.get(i + 1) == Some(&'-') {
            while i < c.len() && c[i] != '\n' {
                i += 1;
            }
        } else if ch == '/' && c.get(i + 1) == Some(&'*') {
            let mut depth = 0;
            while i < c.len() {
                if c[i] == '/' && c.get(i + 1) == Some(&'*') {
                    depth += 1;
                    i += 2;
                } else if c[i] == '*' && c.get(i + 1) == Some(&'/') {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    i += 1;
                }
            }
        } else if ch == '\'' || ch == '"' {
            // E'...' takes backslash escapes.
            let escapes = ch == '\''
                && matches!(cur.last(), Some(Tok::Word(w)) if w == "E")
                && i > 0
                && matches!(c[i - 1], 'e' | 'E');
            if escapes {
                cur.pop();
            }
            // U&"...": a name whose escapes can spell anything.
            let unicode = ch == '"'
                && i >= 2
                && c[i - 1] == '&'
                && matches!(c[i - 2], 'u' | 'U')
                && matches!(cur.get(cur.len().wrapping_sub(2)), Some(Tok::Word(w)) if w == "U");
            i += 1;
            let mut body = String::new();
            while i < c.len() {
                if (escapes && c[i] == '\\') || (c[i] == ch && c.get(i + 1) == Some(&ch)) {
                    body.extend(c.get(i + 1));
                    i += 2;
                } else if c[i] == ch {
                    i += 1;
                    break;
                } else {
                    body.push(c[i]);
                    i += 1;
                }
            }
            cur.push(match (ch, unicode) {
                ('"', true) => Tok::Escaped,
                ('"', false) => Tok::Quoted(body),
                _ => Tok::Other,
            });
        } else if ch == '$' && !c.get(i + 1).is_some_and(|d| d.is_ascii_digit()) {
            // $tag$ ... $tag$
            let mut j = i + 1;
            while j < c.len() && (c[j].is_alphanumeric() || c[j] == '_') {
                j += 1;
            }
            if c.get(j) == Some(&'$') {
                let tag: String = c[i..=j].iter().collect();
                let rest: String = c[j + 1..].iter().collect();
                let end = rest.find(&tag).map_or(c.len(), |p| {
                    j + 1 + rest[..p].chars().count() + tag.chars().count()
                });
                i = end;
                cur.push(Tok::Other);
            } else {
                i += 1;
                cur.push(Tok::Other);
            }
        } else if ch.is_alphabetic() || ch == '_' {
            let mut j = i;
            while j < c.len() && (c[j].is_alphanumeric() || c[j] == '_' || c[j] == '$') {
                j += 1;
            }
            cur.push(Tok::Word(c[i..j].iter().collect::<String>().to_uppercase()));
            i = j;
        } else {
            cur.push(Tok::Other);
            i += 1;
        }
    }
    out.push(cur);
    out
}

/// Settings a read-only session may change: how it shows things, never
/// what it may do.
const SAFE_SETTINGS: &[&str] = &[
    "SEARCH_PATH",
    "TIMEZONE",
    "DATESTYLE",
    "INTERVALSTYLE",
    "EXTRA_FLOAT_DIGITS",
    "APPLICATION_NAME",
    "CLIENT_ENCODING",
    "CLIENT_MIN_MESSAGES",
    "BYTEA_OUTPUT",
];

/// Words that change data or the session wherever they appear.
const WRITE_WORDS: &[&str] = &["INSERT", "UPDATE", "DELETE", "MERGE", "INTO", "TRUNCATE"];

/// Whether `name` (as Postgres reads it: lower case unless quoted) is a
/// function refused wherever it appears: one that changes a setting, runs
/// a query given as a string (past this check), writes though it sits in a
/// SELECT (a sequence, a large object, a file, WAL, a replication slot),
/// reads the server's files, or acts on the server or other sessions.
/// Locks (`pg_advisory_*`) and transaction ids pass: they change no data.
fn forbidden_call(name: &str) -> bool {
    const NAMES: &[&str] = &[
        "set_config",
        "query_to_xml",
        "query_to_xmlschema",
        "query_to_xml_and_xmlschema",
        "cursor_to_xml",
        "cursor_to_xmlschema",
        "ts_stat",
        "lo_import",
        "lo_export",
        "lo_from_bytea",
        "lo_put",
        "lo_unlink",
        "lo_create",
        "lo_creat",
        "lo_truncate",
        "lo_truncate64",
        "lowrite",
        "setval",
        "nextval",
        "pg_read_file",
        "pg_read_binary_file",
        "pg_stat_file",
        "pg_terminate_backend",
        "pg_cancel_backend",
        "pg_reload_conf",
        "pg_rotate_logfile",
        "pg_switch_wal",
        "pg_create_restore_point",
        "pg_notify",
        "pg_promote",
    ];
    const PREFIXES: &[&str] = &[
        "dblink",
        "pg_ls_",
        "pg_file_",
        "pg_logical_",
        "pg_replication_",
        "pg_backup_",
        "pg_wal_replay_",
        "pg_stat_reset",
    ];
    NAMES.contains(&name)
        || PREFIXES.iter().any(|p| name.starts_with(p))
        || name.contains("_replication_slot")
        || (name.starts_with("pg_") && name.ends_with("_backup"))
}

fn statement_check(t: &[Tok]) -> Result<(), String> {
    if t.contains(&Tok::Escaped) {
        return Err("a name with Unicode escapes (U&\"...\") is not allowed".into());
    }
    // A quoted name is the function of that exact name: "set_config" is
    // set_config, which Postgres folds an unquoted SET_CONFIG to.
    if let Some(q) = t.iter().find_map(|x| match x {
        Tok::Quoted(q) if forbidden_call(q) => Some(q),
        _ => None,
    }) {
        return Err(format!("{q} is not allowed"));
    }
    let words: Vec<&str> = t
        .iter()
        .filter_map(|x| match x {
            Tok::Word(w) => Some(w.as_str()),
            _ => None,
        })
        .collect();
    let Some(&first) = words.first() else {
        // Only parentheses and literals: nothing runs.
        return Ok(());
    };
    let none_of = |list: &[&str]| -> Result<(), String> {
        match words.iter().find(|w| list.contains(w)) {
            Some(w) => Err(format!("{w} is not allowed")),
            None => Ok(()),
        }
    };
    if let Some(w) = words.iter().find(|w| forbidden_call(&w.to_lowercase())) {
        return Err(format!("{w} is not allowed"));
    }
    match first {
        "SELECT" | "VALUES" | "TABLE" | "WITH" | "EXPLAIN" | "DECLARE" | "PREPARE" => {
            none_of(WRITE_WORDS)
        }
        "SHOW" | "FETCH" | "MOVE" | "CLOSE" | "DEALLOCATE" | "COMMIT" | "END" | "ROLLBACK"
        | "ABORT" | "SAVEPOINT" | "RELEASE" => Ok(()),
        "BEGIN" | "START" => none_of(&["WRITE"]),
        "SET" | "RESET" => {
            let name = match words.get(1) {
                Some(&("SESSION" | "LOCAL")) => words.get(2),
                other => other,
            };
            let name = match (name, words.get(3)) {
                (Some(&"TIME"), _) if words.contains(&"ZONE") => Some(&"TIMEZONE"),
                (n, _) => n,
            };
            match name {
                Some(n) if SAFE_SETTINGS.contains(n) => Ok(()),
                Some(n) => Err(format!("{first} {n} is not allowed")),
                None => Err(format!("{first} is not allowed")),
            }
        }
        other => Err(format!(
            "only SELECT, SHOW and EXPLAIN run here, and {other} is not one of them"
        )),
    }
}

/// What the role may do, asked of the server itself.
const PROBE: &str = "select current_user, \
     'PostgreSQL ' || current_setting('server_version'), \
     (select rolsuper from pg_roles where rolname = current_user), \
     (select count(*) from pg_class c join pg_namespace n on n.oid = c.relnamespace \
       where c.relkind in ('r', 'p') and n.nspname not in ('pg_catalog', 'information_schema') \
       and n.nspname not like 'pg_toast%' \
       and has_table_privilege(c.oid, 'INSERT, UPDATE, DELETE, TRUNCATE')), \
     has_database_privilege(current_database(), 'CREATE') \
       or exists (select 1 from pg_namespace n where n.nspname not in ('pg_catalog', 'information_schema') \
         and n.nspname not like 'pg_toast%' and has_schema_privilege(n.oid, 'CREATE'))";

/// Logs in to `u` as the proxy would and asks what its role may do
/// (`dine db test`). The answer holds no secret.
pub async fn probe(u: &Upstream) -> Result<dine_proto::db::DbTest, String> {
    let live = Live {
        tls: tls_config(&u.tls),
        grant: Grant {
            credential: String::new(),
            placeholder: String::new(),
            upstream: u.clone(),
            guard: Guard {
                read_only: true,
                statement_timeout_ms: Some(10_000),
            },
        },
        cut: tokio::sync::watch::channel(false).0,
    };
    let mut conn = tokio::time::timeout(CONNECT * 2, login(&live, &[]))
        .await
        .map_err(|_| "the database did not answer in time".to_string())??
        .conn;
    let mut q = PROBE.as_bytes().to_vec();
    q.push(0);
    conn.write_all(&msg(b'Q', &q))
        .await
        .map_err(|e| e.to_string())?;
    let mut row: Vec<Option<String>> = Vec::new();
    loop {
        let (kind, b) = read_up(&mut conn).await?;
        match kind {
            b'D' if b.len() >= 2 => {
                let mut at = 2;
                for _ in 0..u16::from_be_bytes([b[0], b[1]]) {
                    let len = i32::from_be_bytes(
                        b.get(at..at + 4).ok_or("a short row")?.try_into().unwrap(),
                    );
                    at += 4;
                    if len < 0 {
                        row.push(None);
                        continue;
                    }
                    let v = b.get(at..at + len as usize).ok_or("a short row")?;
                    row.push(Some(String::from_utf8_lossy(v).into_owned()));
                    at += len as usize;
                }
            }
            b'E' => return Err(error_text(&b)),
            b'Z' => break,
            _ => {}
        }
    }
    let col = |i: usize| row.get(i).cloned().flatten().unwrap_or_default();
    Ok(dine_proto::db::DbTest {
        user: col(0),
        server: col(1),
        superuser: col(2) == "t",
        writable_tables: col(3).parse().unwrap_or(0),
        can_create: col(4) == "t",
    })
}
