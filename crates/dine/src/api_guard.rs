//! A sandbox's calls to the APIs whose tokens could mint it a credential
//! of its own (Azure Resource Manager, Microsoft Graph, Cloudflare) go to
//! dined, never straight out with the real token in them. So do Google
//! Antigravity's, whose agent holds one connection open for its whole
//! session: msb reads a secret's value once per connection, the guard at
//! every request, so a renewed access token reaches it at its next call.
//!
//! In a sandbox holding such a token, the guest names those hosts
//! 127.0.0.1 (`/etc/hosts`) and trusts this guard's CA, so a client's call
//! reaches the guard on the guest's port 443, carried over the services
//! pipe. msb is given no rule for those hosts, so a call that finds its
//! own way out carries only the placeholder. The guard:
//!
//! - puts the real token in where the placeholder is, in headers only;
//! - on Azure Resource Manager, Graph and Cloudflare, lets reads through
//!   and a write only when it is on the guard's list of ordinary ones
//!   (`refused`); any other, which could mint a credential (`listKeys`, a
//!   deployment whose outputs call it, a new API token), run code holding
//!   one (a VM's run command, new Worker code) or give someone lasting
//!   access (a role assignment, a service principal, sharing), is refused
//!   before anything leaves, as is a Graph body setting
//!   `passwordCredentials` or `keyCredentials` however its member names are
//!   escaped, and an Azure body opening something to anyone
//!   (`arm_body_problem`);
//! - masks the real token out of every answer, and every key-shaped value
//!   out of an Azure, Graph or Cloudflare answer that is text, holding at
//!   most `ANSWER_BUDGET` bytes of those at once per sandbox;
//! - answers agy's refresh of the dummy refresh token dine wrote for it
//!   at Google's token endpoint (`TOKEN_HOST`) itself, with the
//!   placeholder, and puts no token into any call there.

use crate::scrub::{Scrub, mask};
use http_body_util::BodyExt;
use http_body_util::combinators::UnsyncBoxBody;
use hyper::body::{Bytes, Incoming};
use hyper::header::{self, HeaderValue};
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};

type Out = UnsyncBoxBody<Bytes, Box<dyn std::error::Error + Send + Sync>>;

/// The guest port the guard answers on: these clients call port 443.
pub const PORT: u16 = 443;

/// A body larger than this to Graph or Cloudflare is refused: it is read
/// whole to check what it sets.
const MAX_BODY: usize = 1 << 20;
const CONNECT: Duration = Duration::from_secs(15);
/// The most of an answer that is text the guard reads to mask keys in it.
const MAX_ANSWER: usize = 32 << 20;
/// The most of such answers one sandbox's guard holds at once, all its
/// connections together; an answer that would go past it is refused.
const ANSWER_BUDGET: usize = 64 << 20;
/// The hosts whose answers have every key-shaped value masked
/// (`scrub::mask_api_keys`).
const KEYED: &[&str] = &[
    "management.azure.com",
    "graph.microsoft.com",
    "api.cloudflare.com",
];

/// Whether `host` is one the guard stands in for.
pub fn guarded(host: &str) -> bool {
    IDENTITIES
        .iter()
        .flat_map(|(_, hosts)| hosts.iter())
        .any(|h| h.eq_ignore_ascii_case(host))
}

/// The guard's TLS identity: a CA whose key is dropped once it signed one
/// certificate, for the guarded hosts. The guest trusts the CA.
pub struct GuardTls {
    pub acceptor: tokio_rustls::TlsAcceptor,
    /// The CA, PEM: what the guest trusts.
    pub ca_pem: String,
}

impl GuardTls {
    /// The machine's guard identities, each made the first time, in `data`.
    pub fn load_or_make(sealed: &crate::state::Sealed, data: &Path) -> anyhow::Result<GuardTls> {
        // One at a time: sandboxes reaching a new identity together would
        // each make one and leave one's CA beside another's key.
        static MAKING: Mutex<()> = Mutex::new(());
        let _one = MAKING.lock().unwrap_or_else(|e| e.into_inner());
        let provider = dine_tls::provider();
        let mut by_name = rustls::server::ResolvesServerCertUsingSni::new();
        let mut ca_pem = String::new();
        for (sub, hosts) in IDENTITIES {
            let (ca_der, cert_der, key_der) =
                identity(sealed, &data.join("guard-tls"), sub, hosts)?;
            let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_der));
            let signer = provider.key_provider.load_private_key(key)?;
            let certified =
                rustls::sign::CertifiedKey::new(vec![CertificateDer::from(cert_der)], signer);
            for h in *hosts {
                by_name.add(h, certified.clone())?;
            }
            ca_pem.push_str(&crate::service_tls::pem("CERTIFICATE", &ca_der));
        }
        let mut cfg = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(by_name));
        cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(GuardTls {
            acceptor: tokio_rustls::TlsAcceptor::from(Arc::new(cfg)),
            ca_pem,
        })
    }
}

/// The guard's identities: the folder under `guard-tls` each is kept in,
/// and the hosts its certificate names. Each has its own CA, so hosts added
/// later never replace the CA a running sandbox already trusts.
const IDENTITIES: &[(&str, &[&str])] = &[
    (
        "",
        &[
            "management.azure.com",
            "graph.microsoft.com",
            "api.cloudflare.com",
        ],
    ),
    ("google", GOOGLE),
    ("google-token", &[TOKEN_HOST]),
    // ChatGPT (Codex): its backend API, and OpenAI's token endpoint, which
    // the guard answers Codex's refresh at (`crate::codex`).
    ("codex", &[CODEX_API]),
    ("codex-token", &[CODEX_TOKEN]),
];

/// Google Antigravity's hosts (`docs/connectors.md`, Google Antigravity).
const GOOGLE: &[&str] = &[
    "cloudcode-pa.googleapis.com",
    "daily-cloudcode-pa.googleapis.com",
    "www.googleapis.com",
];

/// Google's token endpoint. agy refreshes its token there after any call
/// Google refused, with the dummy refresh token dine wrote into its token
/// file, which Google refuses, and then fails every call until it restarts.
/// The guard answers that refresh itself with the placeholder, so the call
/// agy makes next goes out with the access token dine holds now.
pub const TOKEN_HOST: &str = "oauth2.googleapis.com";

/// ChatGPT's backend API, where Codex spends the access token
/// (`crate::codex::API_HOST`).
pub const CODEX_API: &str = "chatgpt.com";

/// OpenAI's token endpoint host. Codex refreshes there with the dummy
/// refresh token dine wrote into `auth.json`; the guard answers that refresh
/// itself with the placeholder (exactly as it does agy's at `TOKEN_HOST`),
/// and no token of dine's goes into any call to it. Every other call from
/// the sandbox there is refused (`refused`).
pub const CODEX_TOKEN: &str = "auth.openai.com";

/// Whether `host` is a token endpoint whose refresh the guard answers (agy's
/// or Codex's): its body is read whole, to see whose refresh token it carries.
fn is_token_host(host: &str) -> bool {
    host == TOKEN_HOST || host == CODEX_TOKEN
}

/// The refresh call ("METHOD /path") the guard answers at token host `host`:
/// agy's `POST /token`, Codex's `POST /oauth/token`. `None` for any other host.
fn refresh_call(host: &str) -> Option<&'static str> {
    match host {
        TOKEN_HOST => Some("POST /token"),
        CODEX_TOKEN => Some("POST /oauth/token"),
        _ => None,
    }
}

/// How long a CLI is told the placeholder it gets on a refresh lasts, as
/// Google says of its access tokens (agy; Codex ignores it, keeping the real
/// id_token's own expiry).
const REFRESHED_LASTS: u64 = 3599;

/// One identity's CA, certificate and key (DER), made the first time. The
/// key is sealed (`crate::state::Sealed`); one that does not open is made
/// again with its certificates.
fn identity(
    sealed: &crate::state::Sealed,
    root: &Path,
    sub: &str,
    hosts: &[&str],
) -> anyhow::Result<(Vec<u8>, Vec<u8>, Vec<u8>)> {
    let dir = match sub {
        "" => root.to_path_buf(),
        s => root.join(s),
    };
    let (ca, cert, key) = (
        dir.join("ca.der"),
        dir.join("cert.der"),
        dir.join("key.der"),
    );
    let read = || -> anyhow::Result<(Vec<u8>, Vec<u8>, Vec<u8>)> {
        Ok((
            std::fs::read(&ca)?,
            std::fs::read(&cert)?,
            sealed
                .read(&key)?
                .ok_or_else(|| anyhow::anyhow!("no key"))?,
        ))
    };
    match read() {
        Ok(v) => Ok(v),
        Err(_) => {
            let made = make(hosts)?;
            std::fs::create_dir_all(&dir)?;
            sealed.write(&key, &made.2)?;
            crate::fsutil::write_private(&cert, &made.1)?;
            crate::fsutil::write_private(&ca, &made.0)?;
            Ok(made)
        }
    }
}

fn make(hosts: &[&str]) -> anyhow::Result<(Vec<u8>, Vec<u8>, Vec<u8>)> {
    use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair, KeyUsagePurpose};
    let ca_key = KeyPair::generate()?;
    let mut ca = CertificateParams::new(Vec::<String>::new())?;
    // Each identity's CA has a name of its own: OpenSSL takes the first CA
    // named as a certificate's issuer, and the guest trusts them all.
    let name = match hosts.first().copied() {
        Some("management.azure.com") | None => "dine API guard CA".to_owned(),
        Some(first) => format!("dine API guard CA ({first})"),
    };
    ca.distinguished_name.push(rcgen::DnType::CommonName, name);
    ca.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    ca.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let ca_cert = ca.self_signed(&ca_key)?;
    let issuer = Issuer::new(ca, ca_key);
    let key = KeyPair::generate()?;
    let mut leaf = CertificateParams::new(hosts.iter().map(|h| h.to_string()).collect::<Vec<_>>())?;
    leaf.distinguished_name
        .push(rcgen::DnType::CommonName, "dine API guard");
    leaf.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
    leaf.use_authority_key_identifier_extension = true;
    let cert = leaf.signed_by(&key, &issuer)?;
    Ok((
        ca_cert.der().to_vec(),
        cert.der().to_vec(),
        key.serialize_der(),
    ))
}

/// One token the guard puts in: where its placeholder is, on calls to `host`.
#[derive(Clone)]
pub struct Swap {
    pub host: String,
    pub placeholder: String,
    pub real: String,
    /// The only headers the real value goes in (the credential's own).
    pub headers: Vec<String>,
    /// The credential's name, for the network audit log.
    pub credential: String,
    /// The only calls on `host` it goes with, as "METHOD /path", or
    /// "* /prefix/" for any call under a path ending in `/`, and
    /// "! /prefix/" for none under it, whatever else allows it
    /// (`only_paths`, `on_paths`; HEAD counts as GET); any call when empty.
    pub paths: Vec<String>,
}

/// Whether `call` ("METHOD /path", the path made plain by `plain_path`, so
/// no `..`, `.` or encoded `/` steps out of a prefix) is one of `paths`:
/// an exact "METHOD /path", or under a "* /prefix/" (any method), and under
/// no "! /prefix/". A path with an empty segment (`//`) is on none, since a
/// server may read it as `/`; a "! /prefix/" also covers the prefix without
/// its last `/`, in any letter case.
fn on_paths(paths: &[String], call: &str) -> bool {
    let path = call.split_once(' ').map_or("", |(_, p)| p);
    if path.contains("//") {
        return false;
    }
    let under = |prefix: &str| prefix.ends_with('/') && path.starts_with(prefix);
    let lower = path.to_ascii_lowercase();
    let denied = paths
        .iter()
        .filter_map(|p| p.strip_prefix("! "))
        .map(str::to_ascii_lowercase)
        .any(|d| lower.starts_with(&d) || lower == d.trim_end_matches('/'));
    !denied
        && paths.iter().any(|p| match p.strip_prefix("* ") {
            Some(prefix) => under(prefix),
            None => p == call,
        })
}

/// Where a ChatGPT connection's access token goes on `chatgpt.com` when it
/// is for Codex only (the default), from the openai/codex source at
/// rust-v0.169.0 and `dine audit net`. Codex's model API
/// (`/backend-api/codex/`: responses, compaction, models, analytics) but
/// not the git repositories OpenAI hosts for the account
/// (`/backend-api/codex/sites/`, Codex's git credential helper); and of
/// `/backend-api/wham/` only the calls the CLI makes about its own use
/// (usage, rate limits, settings, profile), not Codex Cloud (`tasks`,
/// `environments`: GitHub repositories connected through ChatGPT), remote
/// control (`remote/`, which mints a token of its own), spending reset
/// credits or emailing the account's admins. Never the apps and plugins
/// connected to the ChatGPT account (`/backend-api/ps/`) or the rest of
/// ChatGPT.
const CODEX_PATHS: &[&str] = &[
    "* /backend-api/codex/",
    CHATGPT_SITES,
    "GET /backend-api/wham/usage",
    "POST /backend-api/wham/usage/thread_usage/query",
    "POST /backend-api/wham/usage/thread-estimates/query",
    "GET /backend-api/wham/rate-limit-reset-credits",
    "GET /backend-api/wham/accounts/check",
    "GET /backend-api/wham/profiles/me",
    "GET /backend-api/wham/settings/user",
    "GET /backend-api/wham/config/bundle",
    "GET /backend-api/wham/workspace-messages",
    "GET /backend-api/wham/security-setup",
    "GET /backend-api/wham/agent-identities/jwks",
];

/// The calls on `chatgpt.com` that hand out a credential of their own, which
/// no ChatGPT connection's token goes to: the git repositories OpenAI hosts
/// for the account (Codex's git credential helper) and remote control
/// (enrolling mints a token).
const CHATGPT_SITES: &str = "! /backend-api/codex/sites/";
const CHATGPT_REMOTE: &str = "! /backend-api/wham/remote/";

/// Where a ChatGPT connection made with `--apps` goes on `chatgpt.com`: any
/// path, the apps and plugins of the account and Codex Cloud included, but
/// none that hands out a credential of its own.
const CHATGPT_APPS_PATHS: &[&str] = &["* /", CHATGPT_SITES, CHATGPT_REMOTE];

/// The only paths on `host` that credential variable `env`'s value goes
/// to; empty for any. Google Antigravity's token reaches
/// www.googleapis.com, which fronts much of Google's API (Cloud Storage,
/// whose HMAC keys a token with `cloud-platform` could mint), only to say
/// who is signed in, which agy asks before every prompt.
pub fn only_paths(env: &str, host: &str) -> Vec<String> {
    match (env, host.to_ascii_lowercase().as_str()) {
        ("ANTIGRAVITY_OAUTH_TOKEN", "www.googleapis.com") => {
            vec!["GET /oauth2/v2/userinfo".into()]
        }
        // Its placeholder answers agy's refresh there (`TOKEN_HOST`); the
        // real value goes in no call to it.
        ("ANTIGRAVITY_OAUTH_TOKEN", TOKEN_HOST) => vec!["POST /token".into()],
        // Codex's access token is spent only at chatgpt.com, on Codex's own
        // paths unless the connection reaches the ChatGPT apps
        // (`credential_paths`); the real value goes in no call to OpenAI's
        // token endpoint, where its placeholder answers Codex's refresh
        // (`CODEX_TOKEN`).
        ("CODEX_CHATGPT_OAUTH_TOKEN", CODEX_API) => {
            CODEX_PATHS.iter().map(|p| (*p).to_owned()).collect()
        }
        ("CODEX_CHATGPT_OAUTH_TOKEN", CODEX_TOKEN) => vec!["POST /oauth/token".into()],
        _ => Vec::new(),
    }
}

/// `only_paths` for credential `c`'s value: a ChatGPT connection made with
/// `--apps` (`Connection::apps`) reaches any path on chatgpt.com, the apps
/// and plugins of the ChatGPT account included, but none that hands out a
/// credential (`CHATGPT_APPS_PATHS`); every other credential, and
/// a Codex-only ChatGPT connection, reaches what `only_paths` says.
pub fn credential_paths(
    env: &str,
    host: &str,
    c: Option<&crate::vault::Credential>,
) -> Vec<String> {
    let apps = c
        .and_then(|c| c.connection.as_ref())
        .is_some_and(crate::vault::Connection::reaches_chatgpt_apps);
    match (env, host.to_ascii_lowercase().as_str()) {
        ("CODEX_CHATGPT_OAUTH_TOKEN", CODEX_API) if apps => {
            CHATGPT_APPS_PATHS.iter().map(|p| (*p).to_owned()).collect()
        }
        _ => only_paths(env, host),
    }
}

/// One call through the guard, for the network audit log: never a value.
#[derive(Debug, Clone)]
pub struct Call {
    pub host: String,
    pub method: String,
    /// With query values replaced (`dine_proto::netaudit::redact_path`).
    pub path: String,
    pub status: u16,
    /// Why the guard refused it, if it did.
    pub refused: Option<String>,
    pub credential: Option<String>,
    pub dur_ms: u64,
}

type CallLog = Box<dyn Fn(Call) + Send + Sync>;

/// Where a proxy writes down each call it passes on.
pub type CallSink = Arc<dyn Fn(Call) + Send + Sync>;

/// What a call turned out to be, as the guard answered it.
#[derive(Default)]
struct Seen {
    host: String,
    refused: Option<String>,
    credential: Option<String>,
}

/// One sandbox's guard: the tokens it holds now.
pub struct Guard {
    swaps: Mutex<Vec<Swap>>,
    /// Where each call is written down.
    log: Mutex<Option<Arc<CallLog>>>,
    upstream: Arc<rustls::ClientConfig>,
    /// Where every guarded host is reached instead (tests only).
    at: Option<SocketAddr>,
    /// Bytes of answers held to mask keys in (`ANSWER_BUDGET`).
    held: Arc<tokio::sync::Semaphore>,
}

fn answer(status: StatusCode, message: &str) -> Response<Out> {
    let body = serde_json::json!({
        "error": { "code": "DineRefused", "message": message },
        "success": false,
        "errors": [{ "code": 10000, "message": message }],
    })
    .to_string();
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(
            http_body_util::Full::new(Bytes::from(body))
                .map_err(|e| match e {})
                .boxed_unsync(),
        )
        .expect("a valid response")
}

/// Reads a request body whole (up to `MAX_BODY`), to inspect it.
async fn read_whole(body: Incoming) -> anyhow::Result<(Option<Bytes>, Option<Incoming>)> {
    let b = http_body_util::Limited::new(body, MAX_BODY)
        .collect()
        .await
        .map_err(|_| anyhow::anyhow!("dine reads at most {MAX_BODY} bytes of a call here"))?
        .to_bytes();
    Ok((Some(b), None))
}

/// The `grant_type` and `refresh_token` a refresh body carries, from a form
/// body (agy) or a JSON object (Codex sends its refresh as JSON).
fn refresh_fields(body: &[u8]) -> (Option<String>, Option<String>) {
    // A JSON object body: `{"grant_type":"refresh_token","refresh_token":…}`.
    if let Ok(serde_json::Value::Object(m)) = serde_json::from_slice::<serde_json::Value>(body) {
        let s = |k: &str| m.get(k).and_then(|v| v.as_str()).map(str::to_owned);
        return (s("grant_type"), s("refresh_token"));
    }
    let form: Vec<(String, String)> = form_urlencoded::parse(body).into_owned().collect();
    let f = |k: &str| form.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    (f("grant_type"), f("refresh_token"))
}

/// The guard's answer to a refresh at a token host (`call` is its
/// "METHOD /path") whose `body` carries the dummy refresh token dine wrote
/// for a CLI: the placeholder of the first credential whose token goes with
/// that refresh, or an `invalid_grant` when none does. Never the provider's:
/// the dummy does not leave. `None` for any other call, which passes on.
fn refreshed(body: &[u8], call: &str, swaps: &[Swap], noted: &mut Seen) -> Option<Response<Out>> {
    let (grant, refresh) = refresh_fields(body);
    if grant.as_deref() != Some("refresh_token")
        || !refresh?.starts_with(crate::presets::AGY_DUMMY_REFRESH)
    {
        return None;
    }
    let call = call.to_owned();
    let (status, body) = match swaps.iter().find(|s| s.paths.contains(&call)) {
        Some(s) => {
            noted.credential = Some(s.credential.clone());
            (
                StatusCode::OK,
                serde_json::json!({
                    "access_token": s.placeholder,
                    "token_type": "Bearer",
                    "expires_in": REFRESHED_LASTS,
                }),
            )
        }
        None => {
            let why = "dine: this sandbox holds no connection for this sign-in";
            noted.refused = Some(why.into());
            (
                StatusCode::BAD_REQUEST,
                serde_json::json!({ "error": "invalid_grant", "error_description": why }),
            )
        }
    };
    Some(
        Response::builder()
            .status(status)
            .header(header::CONTENT_TYPE, "application/json")
            .body(
                http_body_util::Full::new(Bytes::from(body.to_string()))
                    .map_err(|e| match e {})
                    .boxed_unsync(),
            )
            .expect("a valid response"),
    )
}

/// `path` percent-decoded, or `None` when a decoded byte would change how
/// it splits (`/`, `\\`, `;`, `%`) or it holds `..` or `;`: a path written to
/// read differently here than at the service.
/// `path` without its query, every `%XX` decoded (an invalid one kept as
/// it is).
fn decoded(path: &str) -> String {
    let raw = path.split('?').next().unwrap_or(path).as_bytes();
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        let hex = raw
            .get(i + 1..i + 3)
            .and_then(|h| std::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match (raw[i], hex) {
            (b'%', Some(c)) => {
                out.push(c);
                i += 3;
            }
            (b, _) => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Headers that ask a Google API to take a call as another method: a GET
/// carrying one could be a POST to it.
const METHOD_OVERRIDES: &[&str] = &[
    "x-http-method-override",
    "x-http-method",
    "x-method-override",
];

fn plain_path(path: &str) -> Option<String> {
    let raw = path.split('?').next().unwrap_or(path);
    if raw.contains(';') || raw.contains('\\') {
        return None;
    }
    let b = raw.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
            let c = u8::from_str_radix(hex, 16).ok()?;
            if matches!(c, b'/' | b'\\' | b';' | b'%' | b'.' | b'?' | b'#') || c < 0x20 {
                return None;
            }
            out.push(c);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    let p = String::from_utf8(out).ok()?;
    p.split('/').all(|s| s != ".." && s != ".").then_some(p)
}

/// Why a call to `host` would hand the sandbox a credential, if it would.
/// On Azure Resource Manager, Microsoft Graph and Cloudflare, reading
/// passes and a write passes only when it is on the guard's list of
/// ordinary writes (`arm_write_ok`, `graph_write_ok`, `cloudflare_write_ok`):
/// any other could mint a credential, run code holding one (a deployment
/// whose outputs call `listKeys()`, a VM's run command), or give someone
/// outside lasting access (a role assignment, a service principal).
pub fn refused(host: &str, method: &Method, path: &str, body: &[u8]) -> Option<String> {
    let why = |what: &str| {
        Some(format!(
            "dine: {what} would hand the sandbox a credential; dine keeps credentials outside it"
        ))
    };
    // OpenAI's sign-in server: Codex's refresh with dine's dummy is
    // answered before this (`refreshed`), and nothing else from the
    // sandbox goes there. dine holds the sign-in, so no grant there does
    // the sandbox any good, and one does harm: Codex's own login trades
    // an id_token for an OpenAI API key (`obtain_api_key`, an RFC 8693
    // token exchange). The sandbox's id_token is unsigned
    // (`crate::codex::unsigned`), so OpenAI would refuse it besides.
    // Reads too: nothing there is the sandbox's to read.
    if host.eq_ignore_ascii_case(CODEX_TOKEN) {
        return Some(format!(
            "dine: {method} {} to OpenAI's sign-in server is refused: dine holds the ChatGPT sign-in outside the sandbox, and lets only Codex's refresh, which it answers itself",
            path.split('?').next().unwrap_or("")
        ));
    }
    let off_list = || {
        Some(format!(
            "dine: {method} {} is not one of the ordinary writes dine lets through to {host}: \
             it could mint a credential, run code holding one, or give someone lasting access; \
             dine keeps credentials outside the sandbox",
            path.split('?').next().unwrap_or(path)
        ))
    };
    let read = matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS);
    match host.to_ascii_lowercase().as_str() {
        "api.cloudflare.com" => {
            if let Some(w) = cloudflare_refused(method, path) {
                return why(&w);
            }
            (!read && !cloudflare_write_ok(path))
                .then(off_list)
                .flatten()
        }
        "management.azure.com" => {
            let ok = read || plain_path(path).is_some_and(|p| arm_write_ok(method, &p));
            if !ok {
                return off_list();
            }
            (!read)
                .then(|| arm_body_problem(body))
                .flatten()
                .map(|w| format!("dine: {w} would give the public or someone outside lasting access; dine does not let it through"))
        }
        "graph.microsoft.com" => {
            if read {
                return None;
            }
            if let Some(name) = graph_sets_credential(body) {
                return why(&format!("setting {name}"));
            }
            (!graph_write_ok(method, path, body))
                .then(off_list)
                .flatten()
        }
        // Antigravity's: guarded so each call gets the current access token
        // (msb would keep one per connection). What its token may reach on
        // www.googleapis.com is limited by `only_paths`.
        h if GOOGLE.contains(&h) => {
            // Cloud Storage's HMAC keys are a lasting credential of their
            // own, asked for directly or inside a Cloud Storage batch. The
            // path is decoded whole (object names hold `/` as `%2F`).
            let p = decoded(path).to_ascii_lowercase();
            let hmac = p.split(['/', ';']).any(|seg| seg == "hmackeys");
            let batch = p.starts_with("/batch/storage");
            (!read && (hmac || batch)).then(|| format!("dine: {method} a Cloud Storage HMAC key would hand the sandbox a credential; dine keeps credentials outside it"))
        }
        // No token of dine's goes in there: what it hands out, it hands to
        // a sign-in the sandbox already has.
        TOKEN_HOST => None,
        // Codex's own backend API: its ChatGPT-plan token mints no
        // credential of the sandbox's own, so every call passes.
        CODEX_API => None,
        _ => why("a call to a host dine does not guard"),
    }
}

/// Resource types (provider namespace and type chain, lower case) an ARM
/// PUT, PATCH or DELETE may name: ones that hold no code to run, no
/// identity and no grant of access, and whose keys come only from a POST
/// the guard refuses. Anything else (deployments, VMs and their
/// extensions and run commands, web and function apps, key vaults, role
/// assignments, managed identities) is refused.
const ARM_TYPES: &[&str] = &[
    "microsoft.resources/tags",
    "microsoft.storage/storageaccounts",
    "microsoft.storage/storageaccounts/blobservices",
    "microsoft.storage/storageaccounts/blobservices/containers",
    "microsoft.storage/storageaccounts/fileservices",
    "microsoft.storage/storageaccounts/fileservices/shares",
    "microsoft.storage/storageaccounts/queueservices",
    "microsoft.storage/storageaccounts/queueservices/queues",
    "microsoft.storage/storageaccounts/tableservices",
    "microsoft.storage/storageaccounts/tableservices/tables",
    "microsoft.storage/storageaccounts/managementpolicies",
    "microsoft.network/virtualnetworks",
    "microsoft.network/virtualnetworks/subnets",
    "microsoft.network/networksecuritygroups",
    "microsoft.network/networksecuritygroups/securityrules",
    "microsoft.network/applicationsecuritygroups",
    "microsoft.network/publicipaddresses",
    "microsoft.network/networkinterfaces",
    "microsoft.network/loadbalancers",
    "microsoft.network/natgateways",
    "microsoft.network/privateendpoints",
    "microsoft.network/routetables",
    "microsoft.network/routetables/routes",
    "microsoft.network/dnszones",
    "microsoft.network/dnszones/a",
    "microsoft.network/dnszones/aaaa",
    "microsoft.network/dnszones/caa",
    "microsoft.network/dnszones/cname",
    "microsoft.network/dnszones/mx",
    "microsoft.network/dnszones/ns",
    "microsoft.network/dnszones/ptr",
    "microsoft.network/dnszones/srv",
    "microsoft.network/dnszones/txt",
    "microsoft.network/privatednszones",
    "microsoft.network/privatednszones/a",
    "microsoft.network/privatednszones/aaaa",
    "microsoft.network/privatednszones/cname",
    "microsoft.network/privatednszones/mx",
    "microsoft.network/privatednszones/ptr",
    "microsoft.network/privatednszones/srv",
    "microsoft.network/privatednszones/txt",
    "microsoft.network/privatednszones/virtualnetworklinks",
    "microsoft.compute/disks",
    "microsoft.compute/snapshots",
    "microsoft.compute/images",
    "microsoft.compute/availabilitysets",
    "microsoft.compute/proximityplacementgroups",
    "microsoft.insights/actiongroups",
    "microsoft.insights/activitylogalerts",
    "microsoft.insights/components",
    "microsoft.insights/diagnosticsettings",
    "microsoft.insights/metricalerts",
    "microsoft.insights/scheduledqueryrules",
    "microsoft.operationalinsights/workspaces",
    "microsoft.sql/servers/databases",
    "microsoft.sql/servers/firewallrules",
    "microsoft.dbforpostgresql/flexibleservers/databases",
    "microsoft.dbforpostgresql/flexibleservers/firewallrules",
    "microsoft.dbformysql/flexibleservers/databases",
    "microsoft.dbformysql/flexibleservers/firewallrules",
    "microsoft.web/serverfarms",
];

/// Why an ARM write's body would open what it writes to the public or
/// someone outside, if it would, wherever in the body it sits (a storage
/// account's or a network security group's own definition included;
/// member names read as ARM reads them, in any case): anonymous blob
/// access, a firewall rule for more than one address (or 0.0.0.0, which
/// lets in every Azure tenant), an inbound rule allowing anyone, a VNet
/// peering. A body that is not JSON is refused.
fn arm_body_problem(body: &[u8]) -> Option<String> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return None;
    }
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(body) else {
        return Some("a body dine cannot read as JSON".into());
    };
    fn lower(m: &serde_json::Map<String, serde_json::Value>) -> Vec<(String, &serde_json::Value)> {
        m.iter().map(|(k, v)| (k.to_ascii_lowercase(), v)).collect()
    }
    fn text(v: Option<&&serde_json::Value>) -> String {
        v.and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase()
    }
    fn anyone(prefix: &str) -> bool {
        let p = prefix.trim().to_ascii_lowercase();
        matches!(p.as_str(), "*" | "any" | "internet" | "0.0.0.0" | "::") || p.ends_with("/0")
    }
    fn walk(v: &serde_json::Value) -> Option<String> {
        match v {
            serde_json::Value::Object(m) => {
                let m = lower(m);
                let get = |k: &str| m.iter().find(|(n, _)| n == k).map(|(_, v)| v);
                if get("allowblobpublicaccess")
                    .is_some_and(|v| **v == serde_json::Value::Bool(true))
                {
                    return Some("anonymous blob access (allowBlobPublicAccess)".into());
                }
                if let Some(a) = get("publicaccess")
                    && !a.is_null()
                    && text(Some(a)) != "none"
                {
                    return Some(format!("a container open to anyone (publicAccess {a})"));
                }
                if get("startipaddress").is_some() || get("endipaddress").is_some() {
                    let (start, end) = (text(get("startipaddress")), text(get("endipaddress")));
                    if start != end || start.is_empty() || start == "0.0.0.0" {
                        return Some(format!("a firewall rule from {start} to {end}"));
                    }
                }
                if text(get("direction")) == "inbound" && text(get("access")) == "allow" {
                    let one = get("sourceaddressprefix").and_then(|v| v.as_str());
                    let many = get("sourceaddressprefixes").and_then(|v| v.as_array());
                    // Neither given is anyone, as is either naming anyone.
                    let wide = (one.is_none() && many.is_none_or(|a| a.is_empty()))
                        || one.is_some_and(anyone)
                        || many.is_some_and(|a| a.iter().any(|p| p.as_str().is_none_or(anyone)));
                    if wide {
                        return Some("an inbound rule allowing anyone".into());
                    }
                }
                if get("virtualnetworkpeerings")
                    .is_some_and(|p| p.as_array().is_none_or(|a| !a.is_empty()))
                    || get("remotevirtualnetwork").is_some()
                {
                    return Some("a VNet peering".into());
                }
                m.iter().find_map(|(_, v)| walk(v))
            }
            serde_json::Value::Array(a) => a.iter().find_map(walk),
            _ => None,
        }
    }
    walk(&v)
}

/// ARM actions (a POST's last segment) that change only whether something
/// runs, or read: starting a VM runs what the owner set it up to run.
const ARM_ACTIONS: &[&str] = &[
    "start",
    "stop",
    "restart",
    "deallocate",
    "poweroff",
    "redeploy",
    "checknameavailability",
    "register",
];

/// ARM reads asked with a POST: a Resource Graph or cost query.
const ARM_QUERIES: &[&str] = &[
    "microsoft.resourcegraph/resources",
    "microsoft.costmanagement/query",
];

/// Whether ARM write `method` on `path` (decoded, `plain_path`) is an
/// ordinary one: a resource group, a resource of an `ARM_TYPES` type, or
/// an `ARM_ACTIONS` action.
fn arm_write_ok(method: &Method, path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let segs: Vec<&str> = lower.split('/').filter(|s| !s.is_empty()).collect();
    let changes = matches!(*method, Method::PUT | Method::PATCH | Method::DELETE);
    if let ["subscriptions", _, "resourcegroups", _] = segs.as_slice() {
        return changes;
    }
    // The resource is named after the last `providers`: a namespace, then
    // type and name in turn; a POST's action follows the last name.
    let Some(at) = segs.iter().rposition(|s| *s == "providers") else {
        return false;
    };
    let Some((ns, rest)) = segs[at + 1..].split_first() else {
        return false;
    };
    let chain = |types: &[&str]| {
        std::iter::once(*ns)
            .chain(types.iter().step_by(2).copied())
            .collect::<Vec<_>>()
            .join("/")
    };
    match (method, rest.len() % 2) {
        (m, 0) if !rest.is_empty() && m != Method::POST => {
            ARM_TYPES.contains(&chain(rest).as_str())
        }
        (&Method::POST, 1) => {
            let action = rest[rest.len() - 1];
            ARM_ACTIONS.contains(&action) || ARM_QUERIES.contains(&chain(rest).as_str())
        }
        _ => false,
    }
}

/// Members of a Graph body that would set a credential.
const GRAPH_CREDENTIAL_MEMBERS: &[&str] = &[
    "passwordcredentials",
    "keycredentials",
    "passwordprofile",
    "federatedidentitycredentials",
];

/// The credential member a Graph body sets, if it sets one: every member
/// name, at any depth (a `$batch`'s requests too), as Graph reads it, so a
/// name spelled with JSON escapes counts. A body that is not JSON is read
/// as text.
fn graph_sets_credential(body: &[u8]) -> Option<&'static str> {
    fn walk(v: &serde_json::Value) -> Option<&'static str> {
        match v {
            serde_json::Value::Object(m) => m
                .iter()
                .find_map(|(k, _)| {
                    let k = k.to_ascii_lowercase();
                    GRAPH_CREDENTIAL_MEMBERS.iter().copied().find(|c| *c == k)
                })
                .or_else(|| m.values().find_map(walk)),
            serde_json::Value::Array(a) => a.iter().find_map(walk),
            _ => None,
        }
    }
    if body.iter().all(u8::is_ascii_whitespace) {
        return None;
    }
    match serde_json::from_slice::<serde_json::Value>(body) {
        Ok(v) => walk(&v),
        Err(_) => {
            let text = String::from_utf8_lossy(body).to_ascii_lowercase();
            GRAPH_CREDENTIAL_MEMBERS
                .iter()
                .copied()
                .find(|c| text.contains(c))
        }
    }
}

/// What under `/me` or `/users/{id}` is the user's own data, which Graph
/// writes may change: mail, calendar, files, to-do, contacts, notes, chats.
const GRAPH_USER_DATA: &[&str] = &[
    "messages",
    "mailfolders",
    "sendmail",
    "events",
    "calendar",
    "calendars",
    "calendargroups",
    "drive",
    "todo",
    "contacts",
    "contactfolders",
    "onenote",
    "outlook",
    "chats",
    "planner",
];

/// Path segments no Graph write may name, wherever (`graph_segments`):
/// sharing, membership, sign-in methods, app credentials and grants and
/// mail forwarding rules all give someone lasting access.
const GRAPH_NEVER: &[&str] = &[
    "permissions",
    "permission",
    "grant",
    "invite",
    "createlink",
    "addpassword",
    "addkey",
    "members",
    "owners",
    "$ref",
    "authentication",
    "approleassignments",
    "approleassignedto",
    "oauth2permissiongrants",
    "messagerules",
    "calendarpermissions",
];

/// Whether Graph write `method` on `path` (`/v1.0/...` or `/beta/...`)
/// is an ordinary one: on the user's own data (`GRAPH_USER_DATA`), a
/// SharePoint drive or list item, a chat or channel message, a read asked
/// with a POST; a `$batch` whose every request is one of those.
fn graph_write_ok(method: &Method, path: &str, body: &[u8]) -> bool {
    let Some(p) = plain_path(path) else {
        return false;
    };
    let segs = graph_segments(&p);
    let segs: Vec<&str> = segs.iter().map(String::as_str).collect();
    let ["v1.0" | "beta", rest @ ..] = segs.as_slice() else {
        return false;
    };
    if rest == ["$batch"] {
        let Ok(v) = serde_json::from_slice::<serde_json::Value>(body) else {
            return false;
        };
        let Some(reqs) = v.get("requests").and_then(|r| r.as_array()) else {
            return false;
        };
        return reqs.iter().all(|r| {
            let (Some(m), Some(url)) = (
                r.get("method").and_then(|m| m.as_str()),
                r.get("url").and_then(|u| u.as_str()),
            ) else {
                return false;
            };
            let Ok(m) = Method::from_bytes(m.to_ascii_uppercase().as_bytes()) else {
                return false;
            };
            if matches!(m, Method::GET | Method::HEAD) {
                return true;
            }
            let Some(p) = plain_path(&format!("/{}", url.trim_start_matches('/'))) else {
                return false;
            };
            let segs = graph_segments(&p);
            let segs: Vec<&str> = segs.iter().map(String::as_str).collect();
            graph_call_ok(&m, &segs)
        });
    }
    graph_call_ok(method, rest)
}

/// Path `p`'s segments as Graph reads them: lower case, an action or
/// function named without its `microsoft.graph.` namespace and without its
/// parameters (`microsoft.graph.createLink(...)` is `createlink`).
fn graph_segments(p: &str) -> Vec<String> {
    p.to_ascii_lowercase()
        .split('/')
        .filter(|s| !s.is_empty())
        .map(|s| {
            let s = s.strip_prefix("microsoft.graph.").unwrap_or(s);
            s.split('(').next().unwrap_or(s).to_owned()
        })
        .collect()
}

/// `graph_write_ok` for one call, its path's segments after the version.
fn graph_call_ok(method: &Method, segs: &[&str]) -> bool {
    if matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) {
        return true;
    }
    if segs.iter().any(|s| GRAPH_NEVER.contains(s)) {
        return false;
    }
    let reads = [
        "getbyids",
        "checkmembergroups",
        "getmembergroups",
        "checkmemberobjects",
        "getmemberobjects",
    ];
    if *method == Method::POST
        && (segs == ["search", "query"] || segs.last().is_some_and(|l| reads.contains(l)))
    {
        return true;
    }
    match segs {
        ["me", sub, ..] | ["users", _, sub, ..] => GRAPH_USER_DATA.contains(sub),
        ["drives", _, _, ..] => true,
        ["sites", _, "drive" | "drives" | "lists", ..] => true,
        ["chats", _, "messages", ..] => true,
        ["teams", _, "channels", _, "messages", ..] => true,
        _ => false,
    }
}

/// Whether a Cloudflare write on `path` is an ordinary one: Workers (not
/// new code, `cloudflare_refused`), KV, R2 buckets (not R2's temporary
/// credentials), D1, Pages, Queues, Vectorize, Workers AI and Images on an
/// account; a new zone; a zone's DNS records, cache, settings and firewall.
/// Not a zone's Workers routes, rulesets or page rules: they hand a zone's
/// traffic to code or another origin.
fn cloudflare_write_ok(path: &str) -> bool {
    let Some(p) = plain_path(path) else {
        return false;
    };
    let lower = p.to_ascii_lowercase();
    let segs: Vec<&str> = lower.split('/').filter(|s| !s.is_empty()).collect();
    match segs.as_slice() {
        ["client", "v4", "accounts", _, rest @ ..] => matches!(
            rest,
            ["workers", ..]
                | ["storage", "kv", ..]
                | ["r2", "buckets", ..]
                | ["d1", ..]
                | ["pages", ..]
                | ["queues", ..]
                | ["vectorize", ..]
                | ["ai", ..]
                | ["images", ..]
        ),
        ["client", "v4", "zones"] => true,
        ["client", "v4", "zones", _, area, ..] => matches!(
            *area,
            "dns_records" | "purge_cache" | "settings" | "firewall" | "filters"
        ),
        _ => false,
    }
}

/// What a Cloudflare call would hand out, if anything: API, service and
/// tunnel tokens, keys, certificates, or a member invited to the account.
/// The path is percent-decoded first, and one written to read differently
/// at Cloudflare is refused whatever it names.
fn cloudflare_refused(method: &Method, path: &str) -> Option<String> {
    let Some(p) = plain_path(path) else {
        return Some(format!(
            "{method} on a path with encoded separators, `;` or `..`"
        ));
    };
    let lower = p.to_ascii_lowercase();
    let segs: Vec<&str> = lower.split('/').filter(|s| !s.is_empty()).collect();
    let has = |s: &str| segs.contains(&s);
    let last = segs.last().copied().unwrap_or("");
    let before = |s: &str| segs.iter().position(|x| *x == s);
    // A tunnel's or WARP connector's token: handed out on a GET.
    if last == "token" && (has("cfd_tunnel") || has("warp_connector") || has("tunnels")) {
        return Some(format!("{method} a tunnel token"));
    }
    // Images and Stream signing keys: listed with their values, or made.
    if has("keys") && (has("stream") || has("images")) {
        return Some(format!("{method} signing keys"));
    }
    if matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) {
        return None;
    }
    for s in ["tokens", "service_tokens", "api_key"] {
        if has(s) {
            return Some(format!("{method} .../{s}"));
        }
    }
    // New Worker code, or a Pages deployment, runs with the secrets the
    // script or project already holds (`keep_bindings`, `inherit`
    // bindings, the content and versions uploads, a project's variables),
    // and could print them; the call alone does not show whether it holds
    // any. Deploying a version already uploaded runs no new code.
    let script = before("scripts").is_some_and(|i| {
        segs.len() == i + 2 || matches!(segs.get(i + 2), Some(&("content" | "versions")))
    });
    let code = script
        || (has("workers") && (has("content") || has("versions")))
        || (has("pages") && last == "deployments");
    if has("accounts") && code && *method != Method::DELETE {
        return Some(format!("{method} new Worker or Pages code"));
    }
    // Creating a tunnel answers with its token.
    if matches!(last, "cfd_tunnel" | "warp_connector" | "tunnels") {
        return Some(format!("{method} a new tunnel"));
    }
    // Someone else made a member of the account: a lasting way in.
    if last == "members"
        || before("members").is_some_and(|i| i + 2 == segs.len() && *method == Method::PUT)
    {
        return Some(format!("{method} an account member"));
    }
    if [
        "certificates",
        "mtls_certificates",
        "client_certificates",
        "origin_ca_certificates",
    ]
    .iter()
    .any(|c| has(c))
    {
        return Some(format!("{method} a certificate"));
    }
    None
}

impl Guard {
    /// A guard reaching the real hosts, or `at` (tests), trusting the
    /// public roots and `extra_roots` (tests).
    pub fn new(at: Option<SocketAddr>, extra_roots: Vec<CertificateDer<'static>>) -> Guard {
        let mut roots = rustls::RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        for r in extra_roots {
            let _ = roots.add(r);
        }
        let mut upstream = rustls::ClientConfig::builder_with_provider(dine_tls::provider())
            .with_safe_default_protocol_versions()
            .expect("ring supports the default versions")
            .with_root_certificates(roots)
            .with_no_client_auth();
        upstream.alpn_protocols = vec![b"http/1.1".to_vec()];
        Guard {
            swaps: Mutex::default(),
            log: Mutex::default(),
            upstream: Arc::new(upstream),
            at,
            held: Arc::new(tokio::sync::Semaphore::new(ANSWER_BUDGET)),
        }
    }

    /// Where each call is written down from now on.
    pub fn set_log(&self, log: impl Fn(Call) + Send + Sync + 'static) {
        *self.log.lock().unwrap() = Some(Arc::new(Box::new(log)));
    }

    /// The tokens held from now on.
    pub fn set(&self, swaps: Vec<Swap>) {
        *self.swaps.lock().unwrap() = swaps;
    }

    pub fn is_empty(&self) -> bool {
        self.swaps.lock().unwrap().is_empty()
    }

    /// Serves one connection whose TLS the guard ended.
    pub async fn serve<IO>(self: Arc<Self>, io: IO)
    where
        IO: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let me = self.clone();
        let svc = hyper::service::service_fn(move |req| {
            let me = me.clone();
            async move { Ok::<_, std::convert::Infallible>(me.handle(req).await) }
        });
        crate::http_conn::serve(io, svc, false).await;
    }

    async fn handle(&self, req: Request<Incoming>) -> Response<Out> {
        let start = std::time::Instant::now();
        let method = req.method().to_string();
        let path = dine_proto::netaudit::redact_path(
            req.uri().path_and_query().map_or("/", |p| p.as_str()),
        );
        let mut seen = Seen::default();
        let resp = self.answer(req, &mut seen).await;
        let log = self.log.lock().unwrap().clone();
        if let Some(log) = log {
            log(Call {
                host: seen.host,
                method,
                path,
                status: resp.status().as_u16(),
                refused: seen.refused,
                credential: seen.credential,
                dur_ms: start.elapsed().as_millis() as u64,
            });
        }
        resp
    }

    async fn answer(&self, req: Request<Incoming>, seen: &mut Seen) -> Response<Out> {
        let host = req
            .headers()
            .get(header::HOST)
            .and_then(|h| h.to_str().ok())
            .map(|h| h.split(':').next().unwrap_or(h).to_ascii_lowercase())
            .unwrap_or_default();
        let swaps: Vec<Swap> = self
            .swaps
            .lock()
            .unwrap()
            .iter()
            .filter(|s| s.host.eq_ignore_ascii_case(&host))
            .cloned()
            .collect();
        seen.host = host.clone();
        if swaps.is_empty() {
            let why = format!("dine: this sandbox holds no credential for {host}");
            seen.refused = Some(why.clone());
            return answer(StatusCode::FORBIDDEN, &why);
        }
        match self.pass_on(req, &host, &swaps, seen).await {
            Ok(r) => r,
            Err(e) => answer(
                StatusCode::BAD_GATEWAY,
                &format!("dine could not reach {host}: {e:#}"),
            ),
        }
    }

    async fn pass_on(
        &self,
        req: Request<Incoming>,
        host: &str,
        swaps: &[Swap],
        noted: &mut Seen,
    ) -> anyhow::Result<Response<Out>> {
        let (mut parts, body) = req.into_parts();
        let path = parts
            .uri
            .path_and_query()
            .map_or("/".to_owned(), |p| p.as_str().to_owned());
        // Graph bodies and Azure writes are read whole, to check what they
        // set, and token requests, to see whose refresh token they carry;
        // Cloudflare's refusals read only the path, so its uploads stream.
        let azure_write = host == "management.azure.com"
            && !matches!(parts.method, Method::GET | Method::HEAD | Method::OPTIONS);
        let (whole, streamed) = match host {
            "graph.microsoft.com" => read_whole(body).await?,
            h if is_token_host(h) => read_whole(body).await?,
            _ if azure_write => read_whole(body).await?,
            _ => (None, Some(body)),
        };
        let seen = whole.as_deref().unwrap_or(&[]);
        // A refresh of the dummy token at a token host is answered here with
        // the placeholder (agy at `/token`, Codex at `/oauth/token`); the
        // dummy never leaves, and the next call goes out with the current token.
        if parts.method == Method::POST
            && let Some(call) = refresh_call(host)
            && plain_path(&path).map(|p| format!("POST {p}")).as_deref() == Some(call)
            && let Some(r) = refreshed(seen, call, swaps, noted)
        {
            return Ok(r);
        }
        let overridden = GOOGLE.contains(&host)
            && METHOD_OVERRIDES
                .iter()
                .any(|h| parts.headers.contains_key(*h));
        let refusal = match overridden {
            true => Some(
                "dine: a method-override header is refused here; send the call with its own method"
                    .to_owned(),
            ),
            false => refused(host, &parts.method, &path, seen),
        };
        if let Some(why) = refusal {
            tracing::info!(host, path = %path.split('?').next().unwrap_or(""), "api guard refused: {why}");
            noted.refused = Some(why.clone());
            return Ok(answer(StatusCode::FORBIDDEN, &why));
        }
        // Each real value only in its credential's own headers, and only
        // on its paths when it has some.
        let read = match parts.method {
            Method::HEAD => Method::GET,
            ref m => m.clone(),
        };
        let call = plain_path(&path).map(|p| format!("{read} {p}"));
        let on_path =
            |s: &&Swap| s.paths.is_empty() || call.as_ref().is_some_and(|c| on_paths(&s.paths, c));
        // A token endpoint needs no token in a header.
        let swaps: &[Swap] = match is_token_host(host) {
            true => &[],
            false => swaps,
        };
        // A Codex-only ChatGPT connection's placeholder on a path its token
        // does not go to (the account's apps and plugins, `/backend-api/ps/`,
        // or the rest of ChatGPT) is refused here: nothing goes out, and
        // Codex gets no 401, which it would take for a lapsed sign-in.
        if host == CODEX_API
            && let Some(s) = swaps.iter().find(|s| {
                !on_path(s)
                    && parts.headers.iter().any(|(name, v)| {
                        s.headers
                            .iter()
                            .any(|h| h.eq_ignore_ascii_case(name.as_str()))
                            && v.to_str().is_ok_and(|t| t.contains(&s.placeholder))
                    })
            })
        {
            let why = format!(
                "dine: ChatGPT connection {} does not go to {}: one made for Codex only goes to Codex's own paths (`dine connect chatgpt --apps` makes one that reaches the ChatGPT apps too), and none goes where ChatGPT hands out a credential of its own (Codex's git sites, remote control)",
                s.credential,
                path.split('?').next().unwrap_or("")
            );
            tracing::info!(host, "api guard refused: {why}");
            noted.credential = Some(s.credential.clone());
            noted.refused = Some(why.clone());
            return Ok(answer(StatusCode::FORBIDDEN, &why));
        }
        for (name, v) in parts.headers.iter_mut() {
            let Ok(t) = v.to_str() else { continue };
            let mine: Vec<&Swap> = swaps
                .iter()
                .filter(on_path)
                .filter(|s| t.contains(&s.placeholder))
                .filter(|s| {
                    s.headers
                        .iter()
                        .any(|h| h.eq_ignore_ascii_case(name.as_str()))
                })
                .collect();
            if !mine.is_empty() {
                noted
                    .credential
                    .get_or_insert_with(|| mine[0].credential.clone());
                let mut t = t.to_owned();
                for s in mine {
                    t = t.replace(&s.placeholder, &s.real);
                }
                *v = HeaderValue::from_str(&t)?;
            }
        }
        for n in [
            "connection",
            "keep-alive",
            "proxy-connection",
            "te",
            "upgrade",
        ] {
            parts.headers.remove(n);
        }
        parts.headers.insert(
            header::ACCEPT_ENCODING,
            HeaderValue::from_static("identity"),
        );
        parts.uri = path.parse()?;
        let body: Out = match (whole, streamed) {
            (Some(b), _) => http_body_util::Full::new(b)
                .map_err(|e| match e {})
                .boxed_unsync(),
            (None, Some(b)) => b.map_err(|e| Box::new(e) as _).boxed_unsync(),
            (None, None) => unreachable!("one or the other"),
        };
        let up = Request::from_parts(parts, body);
        let tcp = match self.at {
            Some(a) => tokio::time::timeout(CONNECT, tokio::net::TcpStream::connect(a)).await,
            None => {
                tokio::time::timeout(CONNECT, tokio::net::TcpStream::connect((host, 443))).await
            }
        }
        .map_err(|_| anyhow::anyhow!("connecting timed out"))??;
        let tls = tokio::time::timeout(
            CONNECT,
            tokio_rustls::TlsConnector::from(self.upstream.clone())
                .connect(ServerName::try_from(host.to_owned())?, tcp),
        )
        .await
        .map_err(|_| anyhow::anyhow!("the TLS handshake timed out"))??;
        let (mut send, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tls)).await?;
        tokio::spawn(conn);
        let resp = send.send_request(up).await?;
        let (mut parts, body) = resp.into_parts();
        for n in ["keep-alive", "transfer-encoding", "connection"] {
            parts.headers.remove(n);
        }
        let secrets: Arc<Vec<Vec<u8>>> =
            Arc::new(swaps.iter().map(|s| s.real.as_bytes().to_vec()).collect());
        for v in parts.headers.values_mut() {
            let mut b = v.as_bytes().to_vec();
            if mask(&mut b, &secrets) {
                *v = HeaderValue::from_bytes(&b)?;
            }
        }
        let keep = secrets.iter().map(Vec::len).max().unwrap_or(1) - 1;
        let scrubbed = Scrub::new(body, secrets, keep, None, "");
        // An Azure, Graph or Cloudflare answer that is text is read whole,
        // so a key anywhere in it (a deployment's outputs, a connection
        // string) is masked wherever it falls. Files and event streams
        // stream as they are, with only the token masked.
        let text = parts
            .headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_ascii_lowercase)
            .is_none_or(|t| {
                !t.starts_with("text/event-stream")
                    && (t.starts_with("text/") || t.contains("json") || t.contains("xml"))
            });
        if !(text && KEYED.contains(&host)) {
            return Ok(Response::from_parts(parts, scrubbed.boxed_unsync()));
        }
        // Each byte held takes one from the sandbox's budget until the
        // sandbox has the answer, so its many connections together hold at
        // most `ANSWER_BUDGET`.
        let mut scrubbed = scrubbed;
        let mut whole = Vec::new();
        let mut permit: Option<tokio::sync::OwnedSemaphorePermit> = None;
        while let Some(frame) = scrubbed.frame().await {
            let frame = frame.map_err(|e| anyhow::anyhow!("reading {host}'s answer: {e}"))?;
            let Ok(d) = frame.into_data() else { continue };
            if whole.len() + d.len() > MAX_ANSWER {
                anyhow::bail!(
                    "{host}'s answer is larger than the {MAX_ANSWER} bytes dine reads to mask keys in"
                );
            }
            let more = u32::try_from(d.len())
                .ok()
                .and_then(|n| self.held.clone().try_acquire_many_owned(n).ok());
            let Some(more) = more else {
                let why = format!(
                    "dine: this sandbox has more answers from {host} held at once than dine masks keys in ({ANSWER_BUDGET} bytes); try again"
                );
                noted.refused = Some(why.clone());
                return Ok(answer(StatusCode::SERVICE_UNAVAILABLE, &why));
            };
            match permit.as_mut() {
                Some(p) => p.merge(more),
                None => permit = Some(more),
            }
            whole.extend_from_slice(&d);
        }
        crate::scrub::mask_api_keys(&mut whole);
        parts.headers.remove(header::CONTENT_LENGTH);
        Ok(Response::from_parts(
            parts,
            Held {
                body: http_body_util::Full::new(Bytes::from(whole)),
                _permit: permit,
            }
            .map_err(|e| match e {})
            .boxed_unsync(),
        ))
    }
}

/// A masked answer, holding its bytes of the sandbox's budget
/// (`ANSWER_BUDGET`) until the sandbox has it or is gone.
struct Held {
    body: http_body_util::Full<Bytes>,
    _permit: Option<tokio::sync::OwnedSemaphorePermit>,
}

impl hyper::body::Body for Held {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<hyper::body::Frame<Bytes>, Self::Error>>> {
        std::pin::Pin::new(&mut self.body).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> hyper::body::SizeHint {
        self.body.size_hint()
    }
}
