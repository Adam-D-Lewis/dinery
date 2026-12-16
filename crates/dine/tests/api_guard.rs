//! dine's API guard: a sandbox's calls to Azure Resource Manager,
//! Microsoft Graph and Cloudflare's API reach dined, which puts the real
//! token in, refuses the calls that would hand the sandbox a credential
//! of its own, and masks the token out of every answer.

use crate::common;
use dine::api_guard::{Guard, GuardTls, Swap};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const REAL: &str = "real-arm-token-0123456789abcdef";
const PLACEHOLDER: &str = "$MSB_DINE_SECRET_0123456789abcdef";

type Seen = Arc<Mutex<Vec<String>>>;

/// The real service: answers every call with its request line and the
/// Authorization it got, as a careless API might echo it.
async fn upstream() -> (
    std::net::SocketAddr,
    rustls::pki_types::CertificateDer<'static>,
    Seen,
) {
    let key = rcgen::KeyPair::generate().unwrap();
    let cert = rcgen::CertificateParams::new(vec![
        "management.azure.com".into(),
        "graph.microsoft.com".into(),
        "api.cloudflare.com".into(),
        "www.googleapis.com".into(),
        "oauth2.googleapis.com".into(),
        "chatgpt.com".into(),
        "auth.openai.com".into(),
    ])
    .unwrap()
    .self_signed(&key)
    .unwrap();
    let der = cert.der().clone();
    let cfg = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![der.clone()],
        rustls::pki_types::PrivateKeyDer::Pkcs8(key.serialize_der().into()),
    )
    .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(cfg));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let seen: Seen = Arc::default();
    let s2 = seen.clone();
    tokio::spawn(async move {
        loop {
            let (tcp, _) = l.accept().await.unwrap();
            let (acceptor, seen) = (acceptor.clone(), s2.clone());
            tokio::spawn(async move {
                let Ok(tls) = acceptor.accept(tcp).await else {
                    return;
                };
                let svc = hyper::service::service_fn(move |req: hyper::Request<_>| {
                    let seen = seen.clone();
                    async move {
                        let auth = req
                            .headers()
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_owned();
                        let probe = req
                            .headers()
                            .get("x-probe")
                            .and_then(|v| v.to_str().ok())
                            .map(|v| format!(" x-probe={v}"))
                            .unwrap_or_default();
                        let line = format!("{} {}{probe} {}", req.method(), req.uri(), auth);
                        // Read the whole body, as a real service does.
                        let _ = http_body_util::BodyExt::collect(req.into_body()).await;
                        seen.lock().unwrap().push(line.clone());
                        Ok::<_, std::convert::Infallible>(hyper::Response::new(
                            http_body_util::Full::new(hyper::body::Bytes::from(line)),
                        ))
                    }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(hyper_util::rt::TokioIo::new(tls), svc)
                    .await;
            });
        }
    });
    (addr, der, seen)
}

struct Setup {
    tls: GuardTls,
    guard: Arc<Guard>,
    seen: Seen,
    dir: std::path::PathBuf,
}

impl Drop for Setup {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn setup() -> Setup {
    let (addr, cert, seen) = upstream().await;
    let dir = std::env::temp_dir().join(format!("dine-api-guard-{}", common::unique()));
    std::fs::create_dir_all(&dir).unwrap();
    let tls = GuardTls::load_or_make(&sealed_for(&dir), &dir).unwrap();
    let guard = Arc::new(Guard::new(Some(addr), vec![cert]));
    guard.set(
        [
            "management.azure.com",
            "graph.microsoft.com",
            "api.cloudflare.com",
        ]
        .iter()
        .map(|h| Swap {
            host: h.to_string(),
            placeholder: PLACEHOLDER.into(),
            real: REAL.into(),
            headers: vec!["Authorization".into()],
            credential: "azure-prod".into(),
            paths: vec![],
        })
        .collect(),
    );
    Setup {
        tls,
        guard,
        seen,
        dir,
    }
}

/// One call to the guard as a sandbox's client makes it: TLS for `host`,
/// trusting only the guard's CA. The status and the body.
async fn call(s: &Setup, host: &str, method: &str, path: &str) -> (u16, String) {
    call_full(s, host, method, path, "", 0).await
}

/// `call`, with `extra` header lines and a body of `body` bytes.
async fn call_full(
    s: &Setup,
    host: &str,
    method: &str,
    path: &str,
    extra: &str,
    body: usize,
) -> (u16, String) {
    call_with(s, host, method, path, extra, &"x".repeat(body)).await
}

/// `call`, with `extra` header lines and `body`.
async fn call_with(
    s: &Setup,
    host: &str,
    method: &str,
    path: &str,
    extra: &str,
    body: &str,
) -> (u16, String) {
    let (a, b) = tokio::io::duplex(64 * 1024);
    let (acceptor, guard) = (s.tls.acceptor.clone(), s.guard.clone());
    tokio::spawn(async move {
        if let Ok(t) = acceptor.accept(b).await {
            guard.serve(t).await;
        }
    });
    let mut roots = rustls::RootCertStore::empty();
    for c in rustls::pki_types::CertificateDer::pem_slice_iter(s.tls.ca_pem.as_bytes()) {
        roots.add(c.unwrap()).unwrap();
    }
    let cfg = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_root_certificates(roots)
    .with_no_client_auth();
    let mut t = tokio_rustls::TlsConnector::from(Arc::new(cfg))
        .connect(host.to_owned().try_into().unwrap(), a)
        .await
        .unwrap();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nhost: {host}\r\nauthorization: Bearer {PLACEHOLDER}\r\n{extra}content-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    t.write_all(req.as_bytes()).await.unwrap();
    let mut out = Vec::new();
    let _ = t.read_to_end(&mut out).await;
    let text = String::from_utf8_lossy(&out).into_owned();
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let body = text
        .split_once("\r\n\r\n")
        .map(|(_, b)| b.to_owned())
        .unwrap_or_default();
    (status, body)
}

use rustls::pki_types::pem::PemObject;

#[tokio::test]
async fn a_call_gets_the_real_token_and_never_sees_it() {
    let s = setup().await;
    let (status, body) = call(
        &s,
        "management.azure.com",
        "GET",
        "/subscriptions?api-version=2022-12-01",
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert!(
        s.seen.lock().unwrap()[0].ends_with(&format!("Bearer {REAL}")),
        "{:?}",
        s.seen.lock().unwrap()
    );
    assert!(!body.contains(REAL), "the answer showed the token: {body}");
    assert!(body.contains(&"*".repeat(REAL.len())), "{body}");
}

#[tokio::test]
async fn calls_that_mint_a_credential_are_refused_before_they_leave() {
    let s = setup().await;
    let arm = "/subscriptions/s-1/resourceGroups/g-1/providers";
    for (host, method, path) in [
        (
            "management.azure.com",
            "POST",
            format!("{arm}/Microsoft.Storage/storageAccounts/a1/listKeys?api-version=2023-01-01"),
        ),
        (
            "management.azure.com",
            "POST",
            format!(
                "{arm}/Microsoft.Storage/storageAccounts/a1/regenerateKey?api-version=2023-01-01"
            ),
        ),
        (
            "management.azure.com",
            "POST",
            format!(
                "{arm}/Microsoft.ContainerService/managedClusters/k1/listClusterAdminCredential?api-version=2024-01-01"
            ),
        ),
        (
            "management.azure.com",
            "POST",
            format!(
                "{arm}/Microsoft.Web/sites/w1/config/publishingcredentials/list?api-version=2022-03-01"
            ),
        ),
        (
            "management.azure.com",
            "PUT",
            format!(
                "{arm}/Microsoft.ManagedIdentity/userAssignedIdentities/i1/federatedIdentityCredentials/f1?api-version=2023-01-31"
            ),
        ),
        (
            "graph.microsoft.com",
            "POST",
            "/v1.0/applications/app-1/addPassword".into(),
        ),
        (
            "graph.microsoft.com",
            "POST",
            "/v1.0/servicePrincipals/sp-1/addKey".into(),
        ),
        (
            "graph.microsoft.com",
            "POST",
            "/v1.0/applications/app-1/federatedIdentityCredentials".into(),
        ),
        (
            "graph.microsoft.com",
            "POST",
            "/v1.0/users/u-1/authentication/temporaryAccessPassMethods".into(),
        ),
        (
            "api.cloudflare.com",
            "POST",
            "/client/v4/user/tokens".into(),
        ),
        (
            "api.cloudflare.com",
            "PUT",
            "/client/v4/user/tokens/t-1/value".into(),
        ),
        (
            "api.cloudflare.com",
            "POST",
            "/client/v4/accounts/a-1/tokens".into(),
        ),
        (
            "api.cloudflare.com",
            "POST",
            "/client/v4/accounts/a-1/access/service_tokens".into(),
        ),
    ] {
        let (status, body) = call(&s, host, method, &path).await;
        assert_eq!(status, 403, "{method} {host}{path}: {body}");
        assert!(body.contains("credential"), "{body}");
    }
    assert!(
        s.seen.lock().unwrap().is_empty(),
        "a refused call reached the service: {:?}",
        s.seen.lock().unwrap()
    );

    // Reading is fine.
    assert_eq!(
        call(
            &s,
            "api.cloudflare.com",
            "GET",
            "/client/v4/user/tokens/verify"
        )
        .await
        .0,
        200
    );
    assert_eq!(
        call(&s, "graph.microsoft.com", "GET", "/v1.0/applications/app-1")
            .await
            .0,
        200
    );
}

/// Cloudflare: a path dressed up to dodge the refusals is refused too, and
/// calls that hand out a tunnel token, invite someone or make signing keys
/// or certificates are refused, reading included.
#[tokio::test]
async fn cloudflare_calls_that_hand_out_a_credential_are_refused_however_written() {
    let s = setup().await;
    for (method, path) in [
        ("POST", "/client/v4/user/%74okens"),
        ("POST", "/client/v4/user/tokens;x"),
        ("POST", "/client/v4/user/x%2F..%2Ftokens"),
        ("POST", "/client/v4/accounts/a-1/../../user/tokens"),
        ("GET", "/client/v4/accounts/a-1/cfd_tunnel/t-1/token"),
        ("GET", "/client/v4/accounts/a-1/warp_connector/t-1/token"),
        ("POST", "/client/v4/accounts/a-1/cfd_tunnel"),
        ("POST", "/client/v4/accounts/a-1/members"),
        ("POST", "/client/v4/accounts/a-1/stream/keys"),
        ("POST", "/client/v4/accounts/a-1/images/v1/keys"),
        ("POST", "/client/v4/certificates"),
        ("POST", "/client/v4/accounts/a-1/mtls_certificates"),
    ] {
        let (status, body) = call(&s, "api.cloudflare.com", method, path).await;
        assert_eq!(status, 403, "{method} {path}: {body}");
    }
    assert!(
        s.seen.lock().unwrap().is_empty(),
        "{:?}",
        s.seen.lock().unwrap()
    );
    // Listing tunnels and members is reading, and passes.
    for path in [
        "/client/v4/accounts/a-1/cfd_tunnel",
        "/client/v4/accounts/a-1/members",
    ] {
        assert_eq!(
            call(&s, "api.cloudflare.com", "GET", path).await.0,
            200,
            "{path}"
        );
    }
}

/// The token goes only in the credential's own header, and a Cloudflare
/// upload larger than the 1 MiB Graph bodies are read up to passes
/// (`wrangler deploy` of a big bundle).
#[tokio::test]
async fn the_token_goes_only_in_its_header_and_a_big_upload_passes() {
    let s = setup().await;
    let (status, body) = call_full(
        &s,
        "api.cloudflare.com",
        "PUT",
        "/client/v4/accounts/a-1/workers/scripts/w",
        &format!("x-probe: {PLACEHOLDER}\r\n"),
        3 << 20,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let seen = s.seen.lock().unwrap()[0].clone();
    assert!(seen.ends_with(&format!("Bearer {REAL}")), "{seen}");
    assert!(
        seen.contains(&format!("x-probe={PLACEHOLDER}")),
        "swapped into another header: {seen}"
    );
}

#[tokio::test]
async fn a_host_the_guard_does_not_hold_is_refused() {
    let s = setup().await;
    s.guard.set(vec![Swap {
        headers: vec!["Authorization".into()],
        host: "api.cloudflare.com".into(),
        placeholder: PLACEHOLDER.into(),
        real: REAL.into(),
        credential: "cf".into(),
        paths: vec![],
    }]);
    let (status, _) = call(&s, "management.azure.com", "GET", "/subscriptions").await;
    assert_eq!(status, 403);
    assert!(s.seen.lock().unwrap().is_empty());
}

/// Sealed files for a test's own directory, with a key beside it.
fn sealed_for(dir: &std::path::Path) -> dine::state::Sealed {
    dine::state::Sealed::with_key_file(&dir.with_extension("key"), dir).unwrap()
}

/// Each call through the guard reaches the network audit log: its host,
/// method, path with query values replaced, status and credential by name,
/// and a refusal with its reason; never the token.
#[tokio::test]
async fn each_call_is_written_down_without_its_token() {
    let s = setup().await;
    let calls: Arc<std::sync::Mutex<Vec<dine::api_guard::Call>>> = Arc::default();
    let into = calls.clone();
    s.guard.set_log(move |c| into.lock().unwrap().push(c));
    call(
        &s,
        "management.azure.com",
        "GET",
        "/subscriptions?api-version=2022-12-01",
    )
    .await;
    let arm = "/subscriptions/s-1/resourceGroups/g-1/providers/Microsoft.Storage/storageAccounts/a/listKeys?api-version=2023-01-01";
    call(&s, "management.azure.com", "POST", arm).await;
    let calls = calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert_eq!(calls[0].host, "management.azure.com");
    assert_eq!((calls[0].method.as_str(), calls[0].status), ("GET", 200));
    assert_eq!(calls[0].path, "/subscriptions?api-version=…");
    assert_eq!(calls[0].credential.as_deref(), Some("azure-prod"));
    assert!(calls[0].refused.is_none());
    assert_eq!(calls[1].status, 403);
    assert!(calls[1].refused.is_some(), "{:?}", calls[1]);
    assert!(!format!("{calls:?}").contains(REAL));
}

/// Google Antigravity's token reaches www.googleapis.com only on the path
/// agy needs there (who is signed in). Elsewhere on that host, Cloud
/// Storage's HMAC keys for one, the placeholder goes as it is.
#[tokio::test]
async fn antigravitys_token_reaches_only_userinfo_on_www_googleapis_com() {
    let s = setup().await;
    s.guard.set(vec![Swap {
        headers: vec!["Authorization".into()],
        host: "www.googleapis.com".into(),
        placeholder: PLACEHOLDER.into(),
        real: REAL.into(),
        credential: "agy".into(),
        paths: dine::api_guard::only_paths("ANTIGRAVITY_OAUTH_TOKEN", "www.googleapis.com"),
    }]);
    let (status, _) = call(&s, "www.googleapis.com", "GET", "/oauth2/v2/userinfo").await;
    assert_eq!(status, 200);
    for (method, path) in [
        (
            "POST",
            "/storage/v1/projects/p-1/hmacKeys?serviceAccountEmail=a",
        ),
        ("GET", "/oauth2/v2/userinfo/../../storage/v1/b"),
        ("GET", "/oauth2/v2/userinfo%2F..%2Fx"),
        ("GET", "/drive/v3/files"),
    ] {
        call(&s, "www.googleapis.com", method, path).await;
    }
    let seen = s.seen.lock().unwrap().clone();
    assert!(seen[0].ends_with(&format!("Bearer {REAL}")), "{seen:?}");
    assert!(seen.len() > 1, "{seen:?}");
    for line in &seen[1..] {
        assert!(!line.contains(REAL), "the token went to {line}");
    }
}

/// Every guarded host's certificate verifies with OpenSSL against the CA
/// file the guest gets, as curl and Python check it. Each identity's CA
/// has its own name, so OpenSSL picks the one that signed it.
#[tokio::test]
async fn openssl_trusts_every_guarded_host() {
    let s = setup().await;
    let ca = s.dir.join("guest-ca.pem");
    std::fs::write(&ca, &s.tls.ca_pem).unwrap();
    for host in [
        "management.azure.com",
        "api.cloudflare.com",
        "daily-cloudcode-pa.googleapis.com",
        "www.googleapis.com",
    ] {
        let (a, b) = tokio::io::duplex(64 * 1024);
        let acceptor = s.tls.acceptor.clone();
        tokio::spawn(async move {
            let _ = acceptor.accept(b).await;
        });
        let mut roots = rustls::RootCertStore::empty();
        for c in rustls::pki_types::CertificateDer::pem_slice_iter(s.tls.ca_pem.as_bytes()) {
            roots.add(c.unwrap()).unwrap();
        }
        let cfg = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
        let t = tokio_rustls::TlsConnector::from(Arc::new(cfg))
            .connect(host.to_owned().try_into().unwrap(), a)
            .await
            .unwrap();
        let leaf = t.get_ref().1.peer_certificates().unwrap()[0].clone();
        let path = s.dir.join(format!("{host}.der"));
        std::fs::write(&path, leaf.as_ref()).unwrap();
        let pem = s.dir.join(format!("{host}.pem"));
        let conv = std::process::Command::new("openssl")
            .args(["x509", "-inform", "DER", "-in"])
            .arg(&path)
            .arg("-out")
            .arg(&pem)
            .output()
            .unwrap();
        assert!(conv.status.success());
        let v = std::process::Command::new("openssl")
            .arg("verify")
            .arg("-CAfile")
            .arg(&ca)
            .arg(&pem)
            .output()
            .unwrap();
        assert!(
            v.status.success(),
            "{host}: {}{}",
            String::from_utf8_lossy(&v.stdout),
            String::from_utf8_lossy(&v.stderr)
        );
    }
}

/// On userinfo, Antigravity's token goes only with GET (and HEAD): a write
/// there gets the placeholder.
#[tokio::test]
async fn antigravitys_token_reaches_userinfo_only_to_read_it() {
    let s = setup().await;
    s.guard.set(vec![Swap {
        headers: vec!["Authorization".into()],
        host: "www.googleapis.com".into(),
        placeholder: PLACEHOLDER.into(),
        real: REAL.into(),
        credential: "agy".into(),
        paths: dine::api_guard::only_paths("ANTIGRAVITY_OAUTH_TOKEN", "www.googleapis.com"),
    }]);
    for method in ["POST", "PUT", "DELETE", "PATCH"] {
        call(&s, "www.googleapis.com", method, "/oauth2/v2/userinfo").await;
    }
    let seen = s.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 4, "{seen:?}");
    for line in &seen {
        assert!(!line.contains(REAL), "the token went with {line}");
    }
}

/// Cloud Storage's HMAC keys are a lasting credential: making one through
/// a guarded Google host is refused before it leaves, whatever token.
#[tokio::test]
async fn a_new_cloud_storage_hmac_key_is_refused() {
    let s = setup().await;
    s.guard.set(vec![Swap {
        headers: vec!["Authorization".into()],
        host: "www.googleapis.com".into(),
        placeholder: PLACEHOLDER.into(),
        real: REAL.into(),
        credential: "gcp-demo".into(),
        paths: vec![],
    }]);
    for path in [
        "/storage/v1/projects/p-1/hmacKeys?serviceAccountEmail=a",
        "/storage/v1/projects/p-1/HmacKeys",
        "/storage/v1/projects/p-1/hmacKeys/",
    ] {
        let (status, body) = call(&s, "www.googleapis.com", "POST", path).await;
        assert_eq!(status, 403, "{path}: {body}");
    }
    assert!(s.seen.lock().unwrap().is_empty());
    // Reading them is not minting one.
    let (status, _) = call(
        &s,
        "www.googleapis.com",
        "GET",
        "/storage/v1/projects/p-1/hmacKeys",
    )
    .await;
    assert_eq!(status, 200);
}

/// Sandboxes reaching a new machine's guard together all get one identity:
/// every CA file handed out is the one kept.
#[test]
fn guard_identities_made_at_once_are_one() {
    let dir = std::env::temp_dir().join(format!("dine-api-guard-race-{}", common::unique()));
    std::fs::create_dir_all(&dir).unwrap();
    let sealed = sealed_for(&dir);
    let pems: Vec<String> = std::thread::scope(|sc| {
        let hs: Vec<_> = (0..8)
            .map(|_| sc.spawn(|| GuardTls::load_or_make(&sealed, &dir).unwrap().ca_pem))
            .collect();
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let kept = GuardTls::load_or_make(&sealed_for(&dir), &dir)
        .unwrap()
        .ca_pem;
    for p in pems {
        assert_eq!(p, kept);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Cloud Storage object names hold `/` as `%2F`: changing such an object
/// through a guarded Google host still works.
#[tokio::test]
async fn a_storage_object_named_with_a_slash_can_still_be_changed() {
    let s = setup().await;
    s.guard.set(vec![Swap {
        headers: vec!["Authorization".into()],
        host: "www.googleapis.com".into(),
        placeholder: PLACEHOLDER.into(),
        real: REAL.into(),
        credential: "gcp-demo".into(),
        paths: vec![],
    }]);
    for method in ["PATCH", "DELETE"] {
        let (status, body) = call(
            &s,
            "www.googleapis.com",
            method,
            "/storage/v1/b/bkt/o/dir%2Ffile.txt",
        )
        .await;
        assert_eq!(status, 200, "{method}: {body}");
    }
}

/// An HMAC key asked for another way: inside a Cloud Storage batch, or as
/// a GET a method-override header turns into a POST. Both are refused.
#[tokio::test]
async fn an_hmac_key_by_batch_or_method_override_is_refused() {
    let s = setup().await;
    s.guard.set(vec![Swap {
        headers: vec!["Authorization".into()],
        host: "www.googleapis.com".into(),
        placeholder: PLACEHOLDER.into(),
        real: REAL.into(),
        credential: "gcp-demo".into(),
        paths: vec![],
    }]);
    let (status, _) = call(&s, "www.googleapis.com", "POST", "/batch/storage/v1").await;
    assert_eq!(status, 403);
    for header in [
        "x-http-method-override",
        "X-HTTP-Method",
        "x-method-override",
    ] {
        let (status, _) = call_full(
            &s,
            "www.googleapis.com",
            "GET",
            "/storage/v1/projects/p-1/hmacKeys",
            &format!("{header}: POST\r\n"),
            0,
        )
        .await;
        assert_eq!(status, 403, "{header}");
    }
    assert!(
        s.seen.lock().unwrap().is_empty(),
        "{:?}",
        s.seen.lock().unwrap()
    );
}

/// agy refreshes its token at Google's token endpoint after any call Google
/// refused, with the dummy refresh token dine wrote: the guard answers that
/// refresh itself with the placeholder, so agy carries on, and the dummy
/// never reaches Google. Any other call there passes on as it is, with no
/// token put in.
#[tokio::test]
async fn agys_refresh_of_dines_dummy_gets_the_placeholder_from_the_guard() {
    let s = setup().await;
    let token = "oauth2.googleapis.com";
    // Antigravity's, and a GCP account's, whose `*.googleapis.com` covers
    // the token host too: neither real value goes in there.
    s.guard.set(vec![
        Swap {
            headers: vec!["Authorization".into()],
            host: token.into(),
            placeholder: PLACEHOLDER.into(),
            real: REAL.into(),
            credential: "agy".into(),
            paths: dine::api_guard::only_paths("ANTIGRAVITY_OAUTH_TOKEN", token),
        },
        Swap {
            headers: vec!["Authorization".into()],
            host: token.into(),
            placeholder: PLACEHOLDER.into(),
            real: REAL.into(),
            credential: "gcp-prod".into(),
            paths: vec![],
        },
    ]);
    let form = "content-type: application/x-www-form-urlencoded\r\n";
    let (status, body) = call_with(
        &s,
        token,
        "POST",
        "/token",
        form,
        "client_id=1234-abc.apps.example&client_secret=x&grant_type=refresh_token&refresh_token=dine-holds-the-refresh-token-0a1b2c",
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["access_token"], PLACEHOLDER, "{body}");
    assert_eq!(v["token_type"], "Bearer", "{body}");
    assert!(v["expires_in"].as_u64().unwrap() > 0, "{body}");
    assert!(v.get("refresh_token").is_none(), "{body}");
    assert!(!body.contains(REAL));
    assert!(s.seen.lock().unwrap().is_empty(), "it reached Google");

    // Someone's own sign-in in the sandbox refreshes at Google as before,
    // and gets no token put in.
    let (status, body) = call_with(
        &s,
        token,
        "POST",
        "/token",
        form,
        "grant_type=refresh_token&refresh_token=1//a-real-one",
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let seen = s.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert!(seen[0].starts_with("POST /token"), "{seen:?}");
    assert!(!seen[0].contains(REAL), "{seen:?}");
}

/// Codex refreshes at OpenAI's token endpoint with a JSON body (not a form)
/// carrying the dummy refresh token dine wrote into `auth.json`: the guard
/// answers it with the placeholder access token, so Codex carries on with
/// the token dine holds now, and the dummy never reaches OpenAI. Codex keeps
/// its real id_token because the answer carries no id_token.
#[tokio::test]
async fn codexs_json_refresh_of_dines_dummy_gets_the_placeholder_from_the_guard() {
    let s = setup().await;
    let host = "auth.openai.com";
    s.guard.set(vec![Swap {
        headers: vec!["Authorization".into()],
        host: host.into(),
        placeholder: PLACEHOLDER.into(),
        real: REAL.into(),
        credential: "chatgpt".into(),
        paths: dine::api_guard::only_paths("CODEX_CHATGPT_OAUTH_TOKEN", host),
    }]);
    let json = "content-type: application/json\r\n";
    let (status, body) = call_with(
        &s,
        host,
        "POST",
        "/oauth/token",
        json,
        r#"{"client_id":"app_EMoamEEZ73f0CkXaXp7hrann","grant_type":"refresh_token","refresh_token":"dine-holds-the-refresh-token-abcdef"}"#,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["access_token"], PLACEHOLDER, "{body}");
    assert!(
        v.get("id_token").is_none(),
        "no id_token, so Codex keeps the real one: {body}"
    );
    assert!(v.get("refresh_token").is_none(), "{body}");
    assert!(!body.contains(REAL));
    assert!(s.seen.lock().unwrap().is_empty(), "it reached OpenAI");
}

/// On OpenAI's sign-in server only Codex's refresh of dine's dummy passes,
/// answered by the guard itself. Everything else from the sandbox is refused
/// before it leaves: Codex's own login trading an id_token for an OpenAI API
/// key (a token exchange), however its body is written (form, JSON, the
/// grant named twice, a JSON array), a refresh of any other token, and every
/// other call there (agent registration, device sign-in, revoke).
#[tokio::test]
async fn only_codexs_refresh_reaches_openais_sign_in_server() {
    let s = setup().await;
    let host = "auth.openai.com";
    s.guard.set(vec![Swap {
        headers: vec!["Authorization".into()],
        host: host.into(),
        placeholder: PLACEHOLDER.into(),
        real: REAL.into(),
        credential: "chatgpt".into(),
        paths: dine::api_guard::only_paths("CODEX_CHATGPT_OAUTH_TOKEN", host),
    }]);
    let exchange = "urn:ietf:params:oauth:grant-type:token-exchange";
    let form = "content-type: application/x-www-form-urlencoded\r\n";
    let json = "content-type: application/json\r\n";
    let enc = exchange.replace(':', "%3A");
    for (method, path, headers, body) in [
        (
            "POST",
            "/oauth/token",
            form,
            format!(
                "grant_type={enc}&client_id=app_EMoamEEZ73f0CkXaXp7hrann&requested_token=openai-api-key&subject_token=h.p.s&subject_token_type=urn%3Aietf%3Aparams%3Aoauth%3Atoken-type%3Aid_token"
            ),
        ),
        (
            "POST",
            "/oauth/token",
            json,
            format!(
                r#"{{"grant_type":"{exchange}","requested_token":"openai-api-key","subject_token":"h.p.s"}}"#
            ),
        ),
        (
            "POST",
            "/oauth/token",
            form,
            format!("grant_type=refresh_token&grant_type={enc}&subject_token=h.p.s"),
        ),
        (
            "POST",
            "/oauth/token",
            json,
            format!(r#"[{{"grant_type":"{exchange}","subject_token":"h.p.s"}}]"#),
        ),
        (
            "POST",
            "/oauth/token",
            json,
            r#"{"grant_type":"refresh_token","refresh_token":"a-real-one"}"#.to_owned(),
        ),
        (
            "POST",
            "/api/accounts/v1/agent/register",
            json,
            "{}".to_owned(),
        ),
        (
            "POST",
            "/api/accounts/deviceauth/usercode",
            json,
            "{}".to_owned(),
        ),
        ("POST", "/oauth/revoke", json, r#"{"token":"x"}"#.to_owned()),
        ("GET", "/api/accounts/me", "", String::new()),
    ] {
        let (status, answer) = call_with(&s, host, method, path, headers, &body).await;
        assert_eq!(status, 403, "{method} {path} {body}: {answer}");
        assert!(answer.contains("OpenAI's sign-in server"), "{answer}");
        assert!(!answer.contains(REAL), "{answer}");
    }
    assert!(s.seen.lock().unwrap().is_empty(), "it reached OpenAI");
}

/// A Codex-only ChatGPT connection's token goes only on Codex's own paths
/// on chatgpt.com: its placeholder on the ChatGPT apps' paths, or stepping
/// out of Codex's with `..` however written, is refused before it leaves,
/// so the sandbox reaches none of the apps connected to the account. One
/// made with `--apps` (no path limit) reaches them.
#[tokio::test]
async fn a_codex_only_chatgpt_token_never_reaches_the_chatgpt_apps() {
    let s = setup().await;
    let host = "chatgpt.com";
    let swap = |paths: Vec<String>| Swap {
        headers: vec!["Authorization".into()],
        host: host.into(),
        placeholder: PLACEHOLDER.into(),
        real: REAL.into(),
        credential: "chatgpt-codex".into(),
        paths,
    };
    s.guard.set(vec![swap(dine::api_guard::only_paths(
        "CODEX_CHATGPT_OAUTH_TOKEN",
        host,
    ))]);
    let allowed = [
        ("POST", "/backend-api/codex/responses"),
        ("POST", "/backend-api/codex/responses/compact"),
        ("GET", "/backend-api/codex/models?client_version=0.169.0"),
        ("GET", "/backend-api/wham/usage"),
        ("POST", "/backend-api/wham/usage/thread_usage/query"),
        ("GET", "/backend-api/wham/settings/user"),
        ("HEAD", "/backend-api/wham/accounts/check"),
    ];
    for (method, path) in allowed {
        let (status, body) = call_with(&s, host, method, path, "", "").await;
        assert_eq!(status, 200, "{method} {path}: {body}");
    }
    let seen = s.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), allowed.len(), "{seen:?}");
    assert!(
        seen.iter().all(|c| c.contains(&format!("Bearer {REAL}"))),
        "{seen:?}"
    );
    for (method, path) in [
        ("POST", "/backend-api/ps/mcp"),
        ("GET", "/backend-api/ps/plugins/installed"),
        ("GET", "/backend-api/conversations"),
        ("POST", "/backend-api/codex/../ps/mcp"),
        ("POST", "/backend-api/codex/%2e%2e/ps/mcp"),
        ("POST", "/backend-api/codex%2f..%2fps/mcp"),
        ("POST", "/backend-api/codexx/responses"),
        // Codex Cloud: tasks on GitHub repositories connected through ChatGPT.
        ("POST", "/backend-api/wham/tasks"),
        ("GET", "/backend-api/wham/tasks/list"),
        ("GET", "/backend-api/wham/environments"),
        // Remote control mints a token of its own.
        ("POST", "/backend-api/wham/remote/control/server/enroll"),
        // Spends the account's credits; mails its admins.
        ("POST", "/backend-api/wham/rate-limit-reset-credits/consume"),
        (
            "POST",
            "/backend-api/wham/accounts/send_add_credits_nudge_email",
        ),
        // A listed call by another method, or under it.
        ("POST", "/backend-api/wham/settings/user"),
        ("GET", "/backend-api/wham/usage/other"),
        // The git repositories OpenAI hosts for the account.
        ("GET", "/backend-api/codex/sites/git/r/info/refs"),
        ("POST", "/backend-api/codex/sites/git/r/git-receive-pack"),
    ] {
        let (status, body) = call_with(&s, host, method, path, "", "").await;
        assert_eq!(status, 403, "{method} {path}: {body}");
        assert!(body.contains("for Codex only"), "{body}");
        assert!(!body.contains(REAL), "{body}");
    }
    assert_eq!(
        s.seen.lock().unwrap().len(),
        allowed.len(),
        "a refused call reached chatgpt.com"
    );

    // Made with --apps: any path on chatgpt.com.
    s.guard.set(vec![swap(Vec::new())]);
    let (status, body) = call_with(&s, host, "POST", "/backend-api/ps/mcp", "", "{}").await;
    assert_eq!(status, 200, "{body}");
    let seen = s.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), allowed.len() + 1, "{seen:?}");
    assert!(
        seen[allowed.len()].contains(&format!("Bearer {REAL}")),
        "{seen:?}"
    );
}

/// Codex's access token is spent only at chatgpt.com: the guard swaps the
/// placeholder for the real token in Authorization there, and masks it out of
/// the answer.
#[tokio::test]
async fn codexs_access_token_reaches_chatgpt() {
    let s = setup().await;
    let host = "chatgpt.com";
    s.guard.set(vec![Swap {
        headers: vec!["Authorization".into()],
        host: host.into(),
        placeholder: PLACEHOLDER.into(),
        real: REAL.into(),
        credential: "chatgpt".into(),
        // Any backend-api path on chatgpt.com (no path restriction there).
        paths: dine::api_guard::only_paths("CODEX_CHATGPT_OAUTH_TOKEN", host),
    }]);
    let (status, body) =
        call_with(&s, host, "POST", "/backend-api/codex/responses", "", "{}").await;
    assert_eq!(status, 200, "{body}");
    let seen = s.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert!(
        seen[0].contains(&format!("Bearer {REAL}")),
        "the real token reaches chatgpt.com: {seen:?}"
    );
    // The answer echoed the real token; the guard masked it out.
    assert!(
        !body.contains(REAL),
        "the real token is masked from the answer: {body}"
    );
}
