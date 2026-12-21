//! The public callback that finishes Connect AWS with no copy and paste.
//! The owner's CloudFormation stack ends with a small custom resource that
//! POSTs the trust anchor, profile and role it made, with the one-time
//! code dine put in the stack's parameters, to
//! `https://<relay host>/dine/aws-connect`.
//!
//! The fleet relay's host is the one machine with a public address. Its
//! port 443 is iroh-relay's alone, always. The callback is a process of its
//! own, `dine relay callback` ([`run`]), run by
//! `dine-connect-callback.service` from a copy of dine that `dine relay
//! enable` installs, on TCP [`PORT`]: neither a dined restart nor a dined
//! upgrade stops it, and it never goes through dined.
//!
//! It holds nothing: it checks the call's shape, limits how often anyone
//! may call, and leaves each call in its inbox ([`Inbox`]), a directory
//! dined on the same host empties, handing each call to the control plane,
//! which alone knows the codes it issued. While dined answers, the caller
//! gets its verdict (202 or 403); while dined is down, the call is kept and
//! the caller told 202. Its certificate is its own, self-signed; the
//! stack's caller pins its SHA-256 (a stack parameter), so the code reaches
//! only this host. Nothing secret is logged.

use serde::Deserialize;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;

/// The one path it serves.
pub const PATH: &str = "/dine/aws-connect";
/// The TCP port the callback listens on, on the relay's host.
pub const PORT: u16 = 7843;
/// What the stack's caller offers in its ClientHello (the template's
/// reporter sends it; the callback accepts it).
pub const ALPN: &[u8] = b"dine-connect/1";
const MAX_HEAD: usize = 4096;
const MAX_BODY: usize = 4096;
const READ_SECS: u64 = 10;
/// Connections at once, and from one address, before the TLS handshake.
const MAX_CONNECTIONS: usize = 256;
const MAX_PER_SOURCE: usize = 16;

/// What a stack sends.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, serde::Serialize)]
pub struct Callback {
    pub code: String,
    pub trust_anchor_arn: String,
    pub profile_arn: String,
    pub role_arn: String,
}

impl Callback {
    fn well_formed(&self) -> bool {
        let code = self.code.len() == 43
            && self
                .code
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        let arn = |a: &str| {
            a.starts_with("arn:aws") && a.len() <= 256 && !a.contains(char::is_whitespace)
        };
        code && arn(&self.trust_anchor_arn) && arn(&self.profile_arn) && arn(&self.role_arn)
    }
}

/// Hands a call on (to the control plane); an error answers 403.
pub type Forward =
    Arc<dyn Fn(Callback) -> Pin<Box<dyn Future<Output = anyhow::Result<()>> + Send>> + Send + Sync>;

/// How many calls one address may make a minute. A stack calls once; a
/// burst is someone guessing. Each address has its own count, so a flood
/// from one never turns away a stack calling from another.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub per_minute: u32,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits { per_minute: 30 }
    }
}

/// The callback's own TLS identity, made once in `dir`, and its pin.
pub struct CallbackTls {
    acceptor: tokio_rustls::TlsAcceptor,
    pin: String,
}

impl CallbackTls {
    /// The identity kept in `dir`, or a new self-signed one for `host`.
    pub fn load_or_make(
        sealed: &crate::state::Sealed,
        dir: &Path,
        host: &str,
    ) -> anyhow::Result<CallbackTls> {
        use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
        let (cert, key) = (dir.join("cert.der"), dir.join("key.der"));
        // The key is sealed; one that does not open is made again, and the
        // new pin reaches the control plane within minutes.
        let (cert_der, key_der) = match (std::fs::read(&cert), sealed.read(&key)) {
            (Ok(c), Ok(Some(k))) => (c, k),
            _ => {
                let key_pair = rcgen::KeyPair::generate()?;
                let mut p = rcgen::CertificateParams::new(vec![host.to_owned()])?;
                p.distinguished_name
                    .push(rcgen::DnType::CommonName, "dine connect callback");
                p.not_before = rcgen::date_time_ymd(2026, 1, 1);
                p.not_after = rcgen::date_time_ymd(2125, 1, 1);
                let c = p.self_signed(&key_pair)?;
                std::fs::create_dir_all(dir)?;
                // The key first: a certificate is only ever kept beside its own key.
                let k = key_pair.serialize_der();
                sealed.write(&key, &k)?;
                crate::fsutil::write_private(&cert, c.der())?;
                (c.der().to_vec(), k)
            }
        };
        let cfg = rustls::ServerConfig::builder_with_provider(dine_tls::provider())
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from(cert_der.clone())],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_der)),
            )?;
        let mut cfg = cfg;
        cfg.alpn_protocols = vec![ALPN.to_vec()];
        use sha2::Digest;
        Ok(CallbackTls {
            acceptor: tokio_rustls::TlsAcceptor::from(Arc::new(cfg)),
            pin: data_encoding::HEXLOWER.encode(&sha2::Sha256::digest(&cert_der)),
        })
    }

    /// The SHA-256 of the certificate, hex: what a caller pins.
    pub fn pin(&self) -> &str {
        &self.pin
    }

    /// The pin of the certificate kept in `dir`, once the callback made it.
    pub fn pin_in(dir: &Path) -> Option<String> {
        use sha2::Digest;
        let der = std::fs::read(dir.join("cert.der")).ok()?;
        Some(data_encoding::HEXLOWER.encode(&sha2::Sha256::digest(&der)))
    }
}

/// Calls waiting for dined, one file each, in the callback's directory:
/// `<id>.json` from the callback, `<id>.done` (the status) from dined.
pub struct Inbox {
    dir: std::path::PathBuf,
}

/// At most this many calls wait at once; more are turned away for now
/// (503, which the stack's reporter tries again).
const INBOX_MAX: usize = 64;

/// The inbox is full: the call may be made again in a moment.
#[derive(Debug, thiserror::Error)]
#[error("{INBOX_MAX} calls already wait for dined")]
pub struct Busy;
/// How long the callback waits for dined's verdict before telling the
/// caller its call was kept.
const VERDICT_WAIT: Duration = Duration::from_secs(8);

impl Inbox {
    /// The inbox of the callback whose directory is `dir`.
    pub fn of(dir: &Path) -> Inbox {
        Inbox {
            dir: dir.join("inbox"),
        }
    }

    fn files(&self, ext: &str) -> Vec<std::path::PathBuf> {
        let Ok(rd) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut v: Vec<_> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == ext))
            .collect();
        v.sort();
        v
    }

    /// Leaves `c` for dined and waits a while for its verdict: Ok when
    /// dined took it or is not there to say, Err when dined refused it.
    pub async fn put(&self, c: Callback) -> anyhow::Result<()> {
        if self.files("json").len() >= INBOX_MAX {
            return Err(Busy.into());
        }
        let mut id = [0u8; 16];
        getrandom::fill(&mut id)?;
        let id = data_encoding::HEXLOWER.encode(&id);
        let call = self.dir.join(format!("{id}.json"));
        // Written whole or not at all (`write_private` renames into place).
        crate::fsutil::write_private(&call, &serde_json::to_vec(&c)?)?;
        let done = self.dir.join(format!("{id}.done"));
        let deadline = Instant::now() + VERDICT_WAIT;
        while Instant::now() < deadline {
            if let Ok(v) = std::fs::read_to_string(&done) {
                let _ = std::fs::remove_file(&done);
                return match v.trim() {
                    "202" => Ok(()),
                    _ => Err(anyhow::anyhow!("the control plane refused it")),
                };
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        // dined is not there: the call waits for it.
        Ok(())
    }

    /// dined's side: hands each waiting call to `forward` and leaves its
    /// verdict. Verdicts nobody collected are thrown away after a minute.
    pub async fn drain<F, Fut>(&self, forward: F)
    where
        F: Fn(Callback) -> Fut,
        Fut: Future<Output = anyhow::Result<()>>,
    {
        for done in self.files("done") {
            let old = std::fs::metadata(&done)
                .and_then(|m| m.modified())
                .is_ok_and(|t| t.elapsed().unwrap_or_default() > Duration::from_secs(60));
            if old {
                let _ = std::fs::remove_file(&done);
            }
        }
        for call in self.files("json") {
            let Ok(bytes) = std::fs::read(&call) else {
                continue;
            };
            let status = match serde_json::from_slice::<Callback>(&bytes) {
                Ok(c) => match forward(c).await {
                    Ok(()) => 202,
                    Err(e) => {
                        tracing::info!("aws connect callback refused: {e:#}");
                        403
                    }
                },
                Err(_) => 400,
            };
            let _ = crate::fsutil::write_private(
                &call.with_extension("done"),
                status.to_string().as_bytes(),
            );
            let _ = std::fs::remove_file(&call);
        }
    }
}

/// `dine relay callback`: serves the callback on `listen` with the
/// identity kept in `dir` (made for `host` the first time), leaving each
/// call in `dir`'s [`Inbox`]. Runs until stopped.
pub async fn run(listen: &str, dir: &Path, host: &str) -> anyhow::Result<()> {
    crate::accept::raise_fd_limit();
    // Listening before the certificate exists: a caller that saw the pin
    // (dined registers it once the file is there) is never refused.
    let l = TcpListener::bind(listen).await?;
    let sealed = crate::state::Sealed::for_data(dir.parent().unwrap_or(dir))?;
    let tls = CallbackTls::load_or_make(&sealed, dir, host)?;
    let inbox = Arc::new(Inbox::of(dir));
    std::fs::create_dir_all(&inbox.dir)?;
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&inbox.dir, std::fs::Permissions::from_mode(0o700))?;
    tracing::info!(
        "serving the connect callback on {listen}, pin {}",
        tls.pin()
    );
    serve(
        l,
        tls,
        Limits::default(),
        Arc::new(move |c| {
            let inbox = inbox.clone();
            Box::pin(async move { inbox.put(c).await })
        }),
    )
    .await;
    Ok(())
}

struct Window {
    start: Instant,
    count: u32,
}

/// Serves the callback on `listener`, handing each well-formed call to
/// `forward`.
pub async fn serve(listener: TcpListener, tls: CallbackTls, limits: Limits, forward: Forward) {
    let windows: Arc<Mutex<std::collections::HashMap<std::net::IpAddr, Window>>> = Arc::default();
    let acceptor = tls.acceptor;
    // Before the TLS handshake: at most so many connections at once, and
    // from one address (an IPv6 /64 is one), so idle ones cannot take every
    // descriptor or keep a real call waiting.
    let gate = crate::accept::Gate::new(MAX_CONNECTIONS, MAX_PER_SOURCE);
    loop {
        let (tcp, from) = match listener.accept().await {
            Ok(c) => c,
            Err(e) => {
                crate::accept::after_error("the connect callback", &e).await;
                continue;
            }
        };
        let Some(pass) = gate.admit(from.ip()) else {
            continue;
        };
        // Counted per address before the handshake, which costs the most.
        let allowed = {
            let mut all = windows.lock().unwrap();
            let minute = Duration::from_secs(60);
            // Callers gone quiet are forgotten, so the map stays small.
            if all.len() > 4096 {
                all.retain(|_, w| w.start.elapsed() < minute);
            }
            let w = all
                .entry(crate::accept::source(from.ip()))
                .or_insert(Window {
                    start: Instant::now(),
                    count: 0,
                });
            if w.start.elapsed() >= minute {
                w.start = Instant::now();
                w.count = 0;
            }
            w.count += 1;
            w.count <= limits.per_minute
        };
        let (acceptor, forward) = (acceptor.clone(), forward.clone());
        tokio::spawn(async move {
            let _pass = pass;
            let Ok(Ok(mut s)) =
                tokio::time::timeout(Duration::from_secs(READ_SECS), acceptor.accept(tcp)).await
            else {
                return;
            };
            let status = match allowed {
                false => 429,
                true => {
                    match tokio::time::timeout(Duration::from_secs(READ_SECS), read(&mut s)).await {
                        Ok(Ok(c)) => match forward(c).await {
                            Ok(()) => 202,
                            Err(e) if e.is::<Busy>() => 503,
                            Err(e) => {
                                tracing::info!("aws connect callback refused: {e:#}");
                                403
                            }
                        },
                        Ok(Err(status)) => status,
                        Err(_) => 408,
                    }
                }
            };
            if status != 202 {
                tracing::info!(status, "aws connect callback turned away");
            }
            let _ = respond(&mut s, status).await;
        });
    }
}

/// The call, or the status that turns it away.
async fn read<S: AsyncRead + Unpin>(s: &mut S) -> Result<Callback, u16> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    let end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        if buf.len() > MAX_HEAD {
            return Err(431);
        }
        let n = s.read(&mut chunk).await.map_err(|_| 400u16)?;
        if n == 0 {
            return Err(400);
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = std::str::from_utf8(&buf[..end]).map_err(|_| 400u16)?;
    let mut line = head.lines().next().unwrap_or_default().split_whitespace();
    let (method, path) = (
        line.next().unwrap_or_default(),
        line.next().unwrap_or_default(),
    );
    if path != PATH {
        return Err(404);
    }
    if method != "POST" {
        return Err(405);
    }
    let len: usize = crate::lan_open::header(&buf[..end], "content-length")
        .and_then(|v| v.parse().ok())
        .ok_or(411u16)?;
    if len > MAX_BODY {
        return Err(413);
    }
    let mut body = buf[end..].to_vec();
    while body.len() < len {
        let n = s.read(&mut chunk).await.map_err(|_| 400u16)?;
        if n == 0 {
            return Err(400);
        }
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(len);
    let c: Callback = serde_json::from_slice(&body).map_err(|_| 400u16)?;
    match c.well_formed() {
        true => Ok(c),
        false => Err(400),
    }
}

async fn respond<S: AsyncWrite + Unpin>(s: &mut S, status: u16) -> std::io::Result<()> {
    let reason = match status {
        202 => "Accepted",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        411 => "Length Required",
        413 => "Payload Too Large",
        429 => "Too Many Requests",
        503 => "Service Unavailable",
        431 => "Request Header Fields Too Large",
        _ => "Error",
    };
    let body = format!("{{\"status\":{status}}}");
    s.write_all(
        format!(
            "HTTP/1.1 {status} {reason}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
        .as_bytes(),
    )
    .await?;
    s.shutdown().await
}
