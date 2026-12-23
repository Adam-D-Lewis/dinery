//! A GitHub App connection: the control plane holds the app's private key
//! and mints installation tokens from it, against a stand-in for GitHub's
//! API that answers like the real one. Nothing here needs signing in again.

use dine::github_app;
use dine::oauth::{Refresh, RefreshError, refresh};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// A throwaway RSA key made for these tests only (PKCS#1, as GitHub gives).
const KEY: &str = include_str!("fixtures/github-app-test-key.pem");

/// One recorded request: its first line, headers and body.
type Seen = Arc<Mutex<Vec<String>>>;

/// An API answering every request with `status` and `body`.
async fn api(status: u16, body: &'static str) -> (String, Seen) {
    api_with(move |_| (status, body.to_owned())).await
}

/// An API answering each request (as recorded) as `answer` says.
async fn api_with(
    answer: impl Fn(&str) -> (u16, String) + Send + Sync + 'static,
) -> (String, Seen) {
    let answer = Arc::new(answer);
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let seen: Seen = Arc::default();
    let log = seen.clone();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            let log = log.clone();
            let answer = answer.clone();
            tokio::spawn(async move {
                let mut req = Vec::new();
                let mut buf = vec![0u8; 8192];
                loop {
                    let n = s.read(&mut buf).await.unwrap();
                    req.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&req).to_string();
                    if let Some((head, rest)) = text.split_once("\r\n\r\n") {
                        let len = head
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length: ")
                                    .map(|v| v.trim().parse::<usize>().unwrap())
                            })
                            .unwrap_or(0);
                        if rest.len() >= len || n == 0 {
                            log.lock().unwrap().push(text.clone());
                            break;
                        }
                    }
                }
                let (status, body) = answer(&String::from_utf8_lossy(&req));
                let out = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(out.as_bytes()).await;
            });
        }
    });
    (url, seen)
}

fn installation(api: &str) -> Refresh {
    github_app::installation_refresh(api, "Iv23liEXAMPLE", KEY, 42)
}

fn jwt_of(request: &str) -> String {
    request
        .lines()
        .find_map(|l| {
            l.to_ascii_lowercase()
                .starts_with("authorization: bearer ")
                .then(|| l["authorization: bearer ".len()..].trim().to_owned())
        })
        .expect("a bearer JWT")
}

fn claims(jwt: &str) -> serde_json::Value {
    let part = jwt.split('.').nth(1).unwrap();
    serde_json::from_slice(
        &data_encoding::BASE64URL_NOPAD
            .decode(part.as_bytes())
            .unwrap(),
    )
    .unwrap()
}

/// Whether `jwt` is RS256-signed by [`KEY`].
fn signed_with_key(jwt: &str) -> bool {
    use rustls::pki_types::{PrivateKeyDer, pem::PemObject};
    let Ok(PrivateKeyDer::Pkcs1(der)) = PrivateKeyDer::from_pem_slice(KEY.as_bytes()) else {
        panic!("the fixture is a PKCS#1 key")
    };
    let pair = ring::signature::RsaKeyPair::from_der(der.secret_pkcs1_der()).unwrap();
    let (signed, sig) = jwt.rsplit_once('.').unwrap();
    let header: serde_json::Value = serde_json::from_slice(
        &data_encoding::BASE64URL_NOPAD
            .decode(signed.split('.').next().unwrap().as_bytes())
            .unwrap(),
    )
    .unwrap();
    header["alg"] == "RS256"
        && ring::signature::UnparsedPublicKey::new(
            &ring::signature::RSA_PKCS1_2048_8192_SHA256,
            ring::signature::KeyPair::public_key(&pair).as_ref(),
        )
        .verify(
            signed.as_bytes(),
            &data_encoding::BASE64URL_NOPAD
                .decode(sig.as_bytes())
                .unwrap(),
        )
        .is_ok()
}

#[tokio::test]
async fn an_installation_token_is_minted_with_the_apps_signed_jwt() {
    let (url, seen) = api(
        201,
        r#"{"token":"ghs_installationtoken","expires_at":"2026-11-26T13:00:00Z","permissions":{"contents":"write"}}"#,
    )
    .await;
    let now = 1_795_000_000;
    let fresh = refresh(
        &dine::push::http_client().unwrap(),
        &installation(&url),
        now,
    )
    .await
    .unwrap();
    assert_eq!(fresh.access_token, "ghs_installationtoken");
    assert_eq!(
        fresh.expires,
        "2026-11-26T13:00:00Z"
            .parse::<jiff::Timestamp>()
            .unwrap()
            .as_second() as u64
    );
    let req = seen.lock().unwrap()[0].clone();
    assert!(
        req.starts_with("POST /app/installations/42/access_tokens "),
        "{req}"
    );
    // Signed by the app: iss is its client ID, iat a minute back for clock
    // drift, and it lasts under GitHub's 10-minute limit.
    let jwt = jwt_of(&req);
    let c = claims(&jwt);
    assert_eq!(c["iss"], "Iv23liEXAMPLE");
    assert_eq!(c["iat"], now - 60);
    assert!(c["exp"].as_u64().unwrap() <= now + 600);
    assert!(
        signed_with_key(&jwt),
        "the JWT is signed with the app's key"
    );
    // Nothing of the key goes anywhere.
    assert!(!req.contains("PRIVATE KEY"));
}

#[tokio::test]
async fn a_removed_installation_is_refused_so_the_owner_is_told() {
    let (url, _) = api(404, r#"{"message":"Not Found"}"#).await;
    let e = refresh(
        &dine::push::http_client().unwrap(),
        &installation(&url),
        1_795_000_000,
    )
    .await
    .unwrap_err();
    let RefreshError::Refused(why) = e else {
        panic!("not refused: {e}")
    };
    assert!(why.contains("installation"), "{why}");
}

#[tokio::test]
async fn github_being_down_is_tried_again() {
    let (url, _) = api(503, r#"{"message":"Service Unavailable"}"#).await;
    let e = refresh(
        &dine::push::http_client().unwrap(),
        &installation(&url),
        1_795_000_000,
    )
    .await
    .unwrap_err();
    assert!(matches!(e, RefreshError::Failed(_)), "{e}");
}

/// The JSON body of a recorded request.
fn body_of(request: &str) -> serde_json::Value {
    let (_, body) = request.split_once("\r\n\r\n").expect("a request");
    serde_json::from_str(body).unwrap_or_else(|e| panic!("{e}: {body:?}"))
}

/// The permissions a minted token asked for, as GitHub was sent them.
async fn asked_for(r: &Refresh, seen: &Seen) -> serde_json::Value {
    refresh(&dine::push::http_client().unwrap(), r, 1_795_000_000)
        .await
        .unwrap();
    body_of(&seen.lock().unwrap().last().unwrap().clone())
}

const TOKEN: &str = r#"{"token":"ghs_installationtoken","expires_at":"2026-11-26T13:00:00Z"}"#;

#[tokio::test]
async fn a_token_cannot_edit_workflows_unless_the_connection_allows_it() {
    let (url, seen) = api(201, TOKEN).await;
    let body = asked_for(&installation(&url), &seen).await;
    // What git and gh need, and no more: workflow files are left out, so
    // a pushed workflow cannot run with the repository's Actions secrets.
    assert_eq!(
        body["permissions"],
        serde_json::json!({
            "contents": "write",
            "pull_requests": "write",
            "issues": "write",
            "actions": "read",
            "checks": "read",
            "metadata": "read",
        })
    );
    // Every repository the app is installed on, as before.
    assert!(body.get("repositories").is_none(), "{body}");

    let allowed = Refresh {
        github_workflows: true,
        ..installation(&url)
    };
    let body = asked_for(&allowed, &seen).await;
    assert_eq!(body["permissions"]["workflows"], "write", "{body}");
    assert_eq!(body["permissions"]["contents"], "write", "{body}");
}

#[tokio::test]
async fn a_connection_limited_to_repositories_mints_tokens_for_only_those() {
    let (url, seen) = api(201, TOKEN).await;
    let limited = Refresh {
        github_repositories: vec!["dinery".into(), "notes".into()],
        ..installation(&url)
    };
    let body = asked_for(&limited, &seen).await;
    assert_eq!(body["repositories"], serde_json::json!(["dinery", "notes"]));
    assert!(body["permissions"].get("workflows").is_none(), "{body}");
}

#[tokio::test]
async fn an_installation_holding_fewer_permissions_gets_a_token_with_what_it_holds() {
    // Its owner took issues off the app on GitHub and made pull requests
    // read-only: GitHub refuses a token asking for more, so dine asks again
    // for what the installation holds, never more than it asked first.
    let (url, seen) = api_with(|req| {
        if req.starts_with("GET /app/installations/42 ") {
            return (
                200,
                r#"{"id":42,"permissions":{"contents":"write","pull_requests":"read","metadata":"read","actions":"read","checks":"read","workflows":"write","administration":"write"}}"#.into(),
            );
        }
        let body = req.split_once("\r\n\r\n").unwrap().1;
        let asked: serde_json::Value = serde_json::from_str(body).unwrap();
        match asked["permissions"].get("issues") {
            Some(_) => (
                422,
                r#"{"message":"The permissions requested are not granted to this installation."}"#.into(),
            ),
            None => (201, TOKEN.into()),
        }
    })
    .await;
    let fresh = refresh(
        &dine::push::http_client().unwrap(),
        &installation(&url),
        1_795_000_000,
    )
    .await
    .unwrap();
    assert_eq!(fresh.access_token, "ghs_installationtoken");
    let body = body_of(&seen.lock().unwrap().last().unwrap().clone());
    assert_eq!(
        body["permissions"],
        serde_json::json!({
            "contents": "write",
            "pull_requests": "read",
            "actions": "read",
            "checks": "read",
            "metadata": "read",
        })
    );
}

#[tokio::test]
async fn a_repository_the_installation_does_not_reach_names_the_command_that_fixes_it() {
    let (url, _) = api_with(|req| match req.starts_with("GET /app/installations/42 ") {
        true => (
            200,
            r#"{"id":42,"permissions":{"contents":"write","pull_requests":"write","issues":"write","metadata":"read","actions":"read","checks":"read"}}"#.into(),
        ),
        false => (
            422,
            r#"{"message":"There is at least one repository that does not exist or is not accessible to the parent installation."}"#.into(),
        ),
    })
    .await;
    let limited = Refresh {
        github_repositories: vec!["gone".into()],
        ..installation(&url)
    };
    let e = refresh(&dine::push::http_client().unwrap(), &limited, 1_795_000_000)
        .await
        .unwrap_err();
    let RefreshError::Refused(why) = e else {
        panic!("not refused: {e}")
    };
    assert!(why.contains("not accessible"), "{why}");
    assert!(why.contains("dine connect github limit"), "{why}");
}
