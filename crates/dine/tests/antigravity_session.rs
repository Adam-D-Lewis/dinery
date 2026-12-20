//! A Google Antigravity agent keeps its sign-in for as long as it runs.
//!
//! msb reads a secret's value once per connection, when the connection
//! opens. agy keeps one connection to Cloud Code open for its whole
//! session (it calls `listExperiments` every minute, inside its 90 s idle
//! timeout), so through msb that connection carried the access token of
//! agy's start until Google refused it, an hour later, and agy, whose
//! refresh token is a dummy, said "Authentication expired". Antigravity's
//! hosts now go through dine's API guard, which puts the current access
//! token in on every request.
//!
//! Here, with a fake Google: the connection granted, one guest connection
//! held open while the access token is renewed past its lifetime, a dined
//! restart, a guest rollout, and the same again after each.
//!
//! And one call Google refuses: agy's refresh with dine's dummy refresh
//! token is answered by the guard, not Google, so agy carries on.

use crate::common;
use common::fake::World;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

const HOSTS: [&str; 4] = [
    "cloudcode-pa.googleapis.com",
    "daily-cloudcode-pa.googleapis.com",
    "www.googleapis.com",
    "oauth2.googleapis.com",
];
const NAME: &str = "agy-alice";

/// The access tokens the fake Google issued: a token stops working once two
/// newer ones were issued, as if it had expired.
#[derive(Default)]
struct Google {
    issued: Vec<String>,
    refuse: bool,
    seen: Vec<String>,
    /// Calls Cloud Code refuses next, whatever their token.
    refuse_calls: u32,
}

type Shared = Arc<Mutex<Google>>;

fn current(g: &Shared) -> String {
    g.lock().unwrap().issued.last().cloned().unwrap()
}

/// Google's token endpoint, plain http on this machine (allowed for tests).
async fn token_endpoint(g: Shared) -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/token", l.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let (s, _) = l.accept().await.unwrap();
            let g = g.clone();
            tokio::spawn(async move {
                let mut r = BufReader::new(s);
                let mut len = 0;
                loop {
                    let mut line = String::new();
                    if r.read_line(&mut line).await.unwrap_or(0) == 0 {
                        return;
                    }
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap();
                    }
                    if line == "\r\n" {
                        break;
                    }
                }
                let mut body = vec![0; len];
                r.read_exact(&mut body).await.unwrap();
                let answer = {
                    let mut g = g.lock().unwrap();
                    if g.refuse {
                        (400, r#"{"error":"invalid_grant","error_description":"Token has been expired or revoked."}"#.to_owned())
                    } else {
                        let t = format!("ya29.fake-{}", g.issued.len());
                        g.issued.push(t.clone());
                        // Due again a second later: renewed every second.
                        (
                            200,
                            format!(
                                r#"{{"access_token":"{t}","expires_in":601,"scope":"https://www.googleapis.com/auth/aicode https://www.googleapis.com/auth/cloud-platform","token_type":"Bearer"}}"#
                            ),
                        )
                    }
                };
                let s = r.get_mut();
                let _ = s
                    .write_all(
                        format!(
                            "HTTP/1.1 {} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                            answer.0,
                            answer.1.len(),
                            answer.1
                        )
                        .as_bytes(),
                    )
                    .await;
            });
        }
    });
    url
}

/// Cloud Code and userinfo: 200 for the current access token, else 401.
async fn cloud_code(g: Shared) -> (std::net::SocketAddr, std::path::PathBuf) {
    let key = rcgen::KeyPair::generate().unwrap();
    let cert =
        rcgen::CertificateParams::new(HOSTS.iter().map(|h| h.to_string()).collect::<Vec<_>>())
            .unwrap()
            .self_signed(&key)
            .unwrap();
    let root = std::env::temp_dir().join(format!("dine-fake-google-{}.pem", common::unique()));
    let b64 = data_encoding::BASE64.encode(cert.der());
    let lines: Vec<&str> = b64
        .as_bytes()
        .chunks(64)
        .map(|c| std::str::from_utf8(c).unwrap())
        .collect();
    std::fs::write(
        &root,
        format!(
            "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
            lines.join("\n")
        ),
    )
    .unwrap();
    let cfg = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![cert.der().clone()],
        rustls::pki_types::PrivateKeyDer::Pkcs8(key.serialize_der().into()),
    )
    .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(cfg));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (tcp, _) = l.accept().await.unwrap();
            let (acceptor, g) = (acceptor.clone(), g.clone());
            tokio::spawn(async move {
                let Ok(tls) = acceptor.accept(tcp).await else {
                    return;
                };
                let svc = hyper::service::service_fn(move |req: hyper::Request<_>| {
                    let g = g.clone();
                    async move {
                        let auth = req
                            .headers()
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_owned();
                        let ok = {
                            let mut g = g.lock().unwrap();
                            g.seen.push(format!("{} {auth}", req.uri()));
                            let refused = g.refuse_calls > 0;
                            g.refuse_calls = g.refuse_calls.saturating_sub(1);
                            // The newest two: one just issued reaches dined a
                            // moment after Google, which still takes the one
                            // before until it expires.
                            !refused
                                && g.issued
                                    .iter()
                                    .rev()
                                    .take(2)
                                    .any(|t| auth == format!("Bearer {t}"))
                        };
                        let _ = http_body_util::BodyExt::collect(req.into_body()).await;
                        let (status, body) = match ok {
                            true => (200, "{}"),
                            false => (401, r#"{"error":{"code":401,"status":"UNAUTHENTICATED"}}"#),
                        };
                        Ok::<_, std::convert::Infallible>(
                            hyper::Response::builder()
                                .status(status)
                                .body(http_body_util::Full::new(hyper::body::Bytes::from(body)))
                                .unwrap(),
                        )
                    }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(hyper_util::rt::TokioIo::new(tls), svc)
                    .await;
            });
        }
    });
    (addr, root)
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// A Google Antigravity connection, as `connect` stores one.
fn connect(w: &World, token_url: &str, first: &str) {
    dine::vault::Vault::on(common::state_db(&w.d.home))
        .add(dine::vault::Credential {
            name: NAME.into(),
            env: "ANTIGRAVITY_OAUTH_TOKEN".into(),
            hosts: HOSTS.iter().map(|h| h.to_string()).collect(),
            headers: vec!["Authorization".into()],
            value: first.into(),
            oauth: Some(dine::oauth::Refresh {
                token_url: token_url.into(),
                client_id: "1234-abc.apps.example".into(),
                client_secret: "placeholder-client-secret".into(),
                refresh_token: "placeholder-refresh-token".into(),
                scopes: vec![
                    "https://www.googleapis.com/auth/aicode".into(),
                    "https://www.googleapis.com/auth/cloud-platform".into(),
                ],
                expires: now() + 601,
                ..Default::default()
            }),
            connection: Some(dine::vault::Connection {
                provider: "antigravity".into(),
                account: "alice@example.com".into(),
                ..Default::default()
            }),
            ..Default::default()
        })
        .unwrap();
}

/// One connection from the guest to its port 443, as agy holds one.
struct GuestConn {
    tls: tokio_rustls::client::TlsStream<tokio::net::TcpStream>,
}

impl GuestConn {
    async fn open(port: u16, ca: &str, host: &str) -> Option<GuestConn> {
        use rustls::pki_types::pem::PemObject;
        let mut roots = rustls::RootCertStore::empty();
        for c in rustls::pki_types::CertificateDer::pem_slice_iter(ca.as_bytes()) {
            roots.add(c.ok()?).ok()?;
        }
        let cfg = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
        let tcp = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .ok()?;
        let tls = tokio_rustls::TlsConnector::from(Arc::new(cfg))
            .connect(host.to_owned().try_into().unwrap(), tcp)
            .await
            .ok()?;
        Some(GuestConn { tls })
    }

    /// The status of one keep-alive request with the placeholder.
    async fn call(&mut self, host: &str, path: &str, placeholder: &str) -> Option<u16> {
        // agy reads userinfo; everything else it posts.
        let method = match path {
            "/oauth2/v2/userinfo" => "GET",
            _ => "POST",
        };
        let req = format!(
            "{method} {path} HTTP/1.1\r\nhost: {host}\r\nauthorization: Bearer {placeholder}\r\ncontent-type: application/json\r\ncontent-length: 2\r\n\r\n{{}}"
        );
        self.send(&req).await.map(|(status, _)| status)
    }

    /// agy's refresh after Google refused a call, as Go's oauth2 makes it:
    /// its client and the refresh token of its token file. The status and
    /// the body.
    async fn refresh(&mut self, refresh_token: &str) -> Option<(u16, String)> {
        let form = format!(
            "client_id=1234-abc.apps.example&client_secret=agys-own&grant_type=refresh_token&refresh_token={refresh_token}"
        );
        let req = format!(
            "POST /token HTTP/1.1\r\nhost: oauth2.googleapis.com\r\ncontent-type: application/x-www-form-urlencoded\r\ncontent-length: {}\r\n\r\n{form}",
            form.len()
        );
        self.send(&req).await
    }

    /// The status and body of one keep-alive request.
    async fn send(&mut self, req: &str) -> Option<(u16, String)> {
        self.tls.write_all(req.as_bytes()).await.ok()?;
        let mut head = Vec::new();
        let mut b = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            if self.tls.read(&mut b).await.ok()? == 0 {
                return None;
            }
            head.push(b[0]);
        }
        let head = String::from_utf8_lossy(&head).to_ascii_lowercase();
        let status: u16 = head.split(' ').nth(1)?.parse().ok()?;
        let len: usize = head
            .lines()
            .find_map(|l| l.strip_prefix("content-length:"))
            .map_or(0, |v| v.trim().parse().unwrap());
        let mut body = vec![0; len];
        self.tls.read_exact(&mut body).await.ok()?;
        Some((status, String::from_utf8_lossy(&body).into_owned()))
    }
}

async fn until(w: &World, what: &str, ok: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !ok() {
        assert!(Instant::now() < deadline, "never {what}\n{}", w.d.log());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// A call agy makes to `host` with its token.
fn probe(host: &str) -> &'static str {
    match host {
        "www.googleapis.com" => "/oauth2/v2/userinfo",
        _ => "/v1internal:loadCodeAssist",
    }
}

/// A connection to Cloud Code through the guest's port 443, retried while
/// the services pipe comes up.
async fn open(w: &World, port: u16, ca: &str, host: &str, placeholder: &str) -> GuestConn {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(mut c) = GuestConn::open(port, ca, host).await
            && c.call(host, probe(host), placeholder).await == Some(200)
        {
            return c;
        }
        assert!(
            Instant::now() < deadline,
            "no working connection to {host} from the guest\n{}",
            w.d.log()
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// The renewals past the token `then` was current: it no longer works.
async fn outlive(w: &World, g: &Shared, then: &str) {
    until(w, "a renewal of the access token", || {
        let g = g.lock().unwrap();
        let at = g.issued.iter().position(|t| t == then).unwrap_or(0);
        g.issued.len() >= at + 3
    })
    .await;
}

#[tokio::test]
async fn an_antigravity_agent_keeps_its_sign_in_across_renewals_restarts_and_rollouts() {
    let g: Shared = Arc::default();
    g.lock().unwrap().issued.push("ya29.fake-first".into());
    let token_url = token_endpoint(g.clone()).await;
    let (google, root) = cloud_code(g.clone()).await;
    let shipped = std::env::temp_dir().join(format!("dine-guest-shipped-{}", common::unique()));
    std::fs::write(&shipped, "#!/bin/sh\n# build 1\n").unwrap();
    let mut w = World::start_with(vec![
        (
            "DINE_TEST_GUEST".into(),
            common::guest_bin().display().to_string(),
        ),
        ("DINE_GUEST".into(), shipped.display().to_string()),
        ("DINE_GUEST_ROLLOUT_MS".into(), "200".into()),
        ("DINE_OAUTH_EVERY_MS".into(), "200".into()),
        ("DINE_TEST_GUARD_UPSTREAM".into(), google.to_string()),
        ("DINE_TEST_GUARD_ROOT".into(), root.display().to_string()),
        // No call leaves for Google's real Cloud Code.
        ("DINE_TEST_CLOUD_CODE".into(), "https://127.0.0.1:9".into()),
    ]);
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    std::fs::write(w.msb.join("port-443"), port.to_string()).unwrap();
    connect(&w, &token_url, "ya29.fake-first");
    let id =
        w.d.new_agent(&["hi", "--agent", "antigravity", "--cred", NAME]);
    w.wait_running(&id).await;
    let guest = w.guest(&id);
    let vm = w.msb.join("vms").join(id.workspace.sandbox_name());

    // The guest sends Antigravity's hosts to the guard and trusts it.
    let etc_hosts = std::fs::read_to_string(guest.join("etc/hosts")).unwrap_or_default();
    for h in HOSTS {
        assert!(
            etc_hosts.contains(&format!("127.0.0.1 {h} # dine api guard")),
            "{h} is not sent to the guard:\n{etc_hosts}\n{}",
            w.d.log()
        );
    }
    let ca =
        std::fs::read_to_string(guest.join("usr/local/share/ca-certificates/dine-api-guard.crt"))
            .expect("the guard's CA in the guest");
    // msb holds no rule for them: it never pins a value to a connection.
    let saved = std::fs::read_to_string(vm.join("saved")).unwrap();
    for h in HOSTS {
        assert!(!saved.contains(h), "msb was given {h}:\n{saved}");
    }
    let placeholder = saved
        .lines()
        .find_map(|l| l.strip_prefix("E\tANTIGRAVITY_OAUTH_TOKEN\t"))
        .expect("the placeholder variable")
        .to_owned();
    assert!(placeholder.starts_with("$MSB_"), "{placeholder}");

    let cc = "daily-cloudcode-pa.googleapis.com";
    // One connection held open, as agy holds one, past several renewals.
    let mut held = open(&w, port, &ca, cc, &placeholder).await;
    let mut userinfo = open(&w, port, &ca, "www.googleapis.com", &placeholder).await;
    for round in 0..2 {
        let then = current(&g);
        outlive(&w, &g, &then).await;
        assert_eq!(
            held.call(cc, "/v1internal:listExperiments", &placeholder)
                .await,
            Some(200),
            "round {round}: the held connection lost its sign-in\n{}",
            w.d.log()
        );
        assert_eq!(
            userinfo
                .call("www.googleapis.com", "/oauth2/v2/userinfo", &placeholder)
                .await,
            Some(200),
            "round {round}: userinfo refused"
        );
    }

    // A deploy: dined restarts with a new dine-guest, which it rolls out.
    std::fs::write(&shipped, "#!/bin/sh\n# build 2\n").unwrap();
    w.d.restart();
    let mut held = open(&w, port, &ca, cc, &placeholder).await;
    until(&w, "the rollout", || {
        w.d.log().contains("installed the new dine-guest")
    })
    .await;
    for round in 0..2 {
        let then = current(&g);
        outlive(&w, &g, &then).await;
        assert_eq!(
            held.call(cc, "/v1internal:listExperiments", &placeholder)
                .await,
            Some(200),
            "after the restart, round {round}: the held connection lost its sign-in\n{}",
            w.d.log()
        );
    }

    // Every renewal and what reached the sandbox is in dined's journal; no token is.
    let log = w.d.log();
    assert!(
        log.contains(&format!("renewed {NAME}'s access token")),
        "{log}"
    );
    assert!(
        log.contains(&format!("{} has {NAME}'s new access token", id.workspace)),
        "{log}"
    );
    // No access token, refresh token or client secret in dined's log or
    // anywhere in the guest's files.
    for secret in [
        "ya29.fake",
        "placeholder-refresh-token",
        "placeholder-client-secret",
    ] {
        assert!(!log.contains(secret), "{secret} in dined's log:\n{log}");
        let out = std::process::Command::new("grep")
            .args(["-rl", secret])
            .arg(&guest)
            .output()
            .unwrap();
        assert!(
            out.stdout.is_empty(),
            "{secret} in {}",
            String::from_utf8_lossy(&out.stdout)
        );
    }
    // Every call reached Google with the real token, never the placeholder.
    assert!(!g.lock().unwrap().seen.iter().any(|a| a.contains("$MSB_")));
    // On www.googleapis.com the token goes only to userinfo: elsewhere the
    // placeholder goes as it is, and a new HMAC key is refused outright.
    let mut www = open(&w, port, &ca, "www.googleapis.com", &placeholder).await;
    assert_eq!(
        www.call("www.googleapis.com", "/drive/v3/files", &placeholder)
            .await,
        Some(401)
    );
    assert!(g.lock().unwrap().seen.last().unwrap().contains("$MSB_"));
    let before = g.lock().unwrap().seen.len();
    assert_eq!(
        www.call(
            "www.googleapis.com",
            "/storage/v1/projects/p-1/hmacKeys",
            &placeholder
        )
        .await,
        Some(403)
    );
    assert_eq!(g.lock().unwrap().seen.len(), before, "it reached Google");
    let _ = std::fs::remove_file(&root);
    let _ = std::fs::remove_file(&shipped);
}

/// A refresh token Google refuses: the connection asks to be reconnected,
/// and dined's journal says why.
#[tokio::test]
async fn a_refused_refresh_token_marks_the_connection_for_reconnecting() {
    let g: Shared = Arc::default();
    g.lock().unwrap().issued.push("ya29.fake-first".into());
    g.lock().unwrap().refuse = true;
    let token_url = token_endpoint(g.clone()).await;
    let w = World::start_with(vec![
        ("DINE_OAUTH_EVERY_MS".into(), "200".into()),
        ("DINE_TEST_CLOUD_CODE".into(), "https://127.0.0.1:9".into()),
    ]);
    connect(&w, &token_url, "ya29.fake-first");
    let id =
        w.d.new_agent(&["hi", "--agent", "antigravity", "--cred", NAME]);
    w.wait_running(&id).await;
    let vault = dine::vault::Vault::on(common::state_db(&w.d.home));
    until(&w, "the refusal recorded", || {
        vault
            .list()
            .unwrap()
            .into_iter()
            .find(|c| c.name == NAME)
            .and_then(|c| c.oauth)
            .is_some_and(|o| o.refused)
    })
    .await;
    let log = w.d.log();
    assert!(
        log.contains("Google Antigravity refused the refresh token")
            && log.contains("reconnect it"),
        "{log}"
    );
    assert!(!log.contains("ya29.fake"), "{log}");
}

/// Google refuses one of agy's calls (a token it no longer takes, a moment
/// before dine's renewal reached the guard). agy, whose token file holds
/// dine's dummy refresh token, refreshes at Google's token endpoint: the
/// guard answers with the placeholder, so agy's next call goes out with
/// the current access token instead of every call failing with
/// "invalid_grant" until agy restarts. The dummy never reaches Google.
#[tokio::test]
async fn an_agent_whose_call_google_refused_refreshes_through_dine_and_carries_on() {
    let g: Shared = Arc::default();
    g.lock().unwrap().issued.push("ya29.fake-first".into());
    let token_url = token_endpoint(g.clone()).await;
    let (google, root) = cloud_code(g.clone()).await;
    let w = World::start_with(vec![
        (
            "DINE_TEST_GUEST".into(),
            common::guest_bin().display().to_string(),
        ),
        ("DINE_TEST_GUARD_UPSTREAM".into(), google.to_string()),
        ("DINE_TEST_GUARD_ROOT".into(), root.display().to_string()),
        ("DINE_TEST_CLOUD_CODE".into(), "https://127.0.0.1:9".into()),
    ]);
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    std::fs::write(w.msb.join("port-443"), port.to_string()).unwrap();
    connect(&w, &token_url, "ya29.fake-first");
    let id =
        w.d.new_agent(&["hi", "--agent", "antigravity", "--cred", NAME]);
    w.wait_running(&id).await;
    let guest = w.guest(&id);
    let ca =
        std::fs::read_to_string(guest.join("usr/local/share/ca-certificates/dine-api-guard.crt"))
            .expect("the guard's CA in the guest");
    // agy's token file, as dine wrote it.
    let file: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(
            guest.join("home/dine/.gemini/antigravity-cli/antigravity-oauth-token"),
        )
        .expect("agy's token file"),
    )
    .unwrap();
    let placeholder = file["token"]["access_token"].as_str().unwrap().to_owned();
    let dummy = file["token"]["refresh_token"].as_str().unwrap().to_owned();
    assert!(placeholder.starts_with("$MSB_"), "{placeholder}");
    assert!(
        dummy.starts_with(dine::presets::AGY_DUMMY_REFRESH),
        "{dummy}"
    );

    let cc = "daily-cloudcode-pa.googleapis.com";
    let mut held = open(&w, port, &ca, cc, &placeholder).await;
    g.lock().unwrap().refuse_calls = 1;
    assert_eq!(
        held.call(cc, "/v1internal:loadCodeAssist", &placeholder)
            .await,
        Some(401)
    );
    let before = g.lock().unwrap().seen.len();
    let mut token = GuestConn::open(port, &ca, "oauth2.googleapis.com")
        .await
        .expect("the guest reaches Google's token endpoint through the guard");
    let (status, body) = token.refresh(&dummy).await.expect("an answer");
    assert_eq!(status, 200, "{body}\n{}", w.d.log());
    let fresh: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(fresh["access_token"], placeholder.as_str(), "{body}");
    assert_eq!(
        g.lock().unwrap().seen.len(),
        before,
        "the refresh reached Google"
    );
    assert_eq!(
        held.call(cc, "/v1internal:fetchUserInfo", &placeholder)
            .await,
        Some(200),
        "after its refresh, agy's call was refused\n{}",
        w.d.log()
    );
    let seen = g.lock().unwrap().seen.clone();
    assert!(!seen.iter().any(|s| s.contains(&dummy)), "{seen:?}");
    assert!(!w.d.log().contains(&dummy));
    let _ = std::fs::remove_file(&root);
}
