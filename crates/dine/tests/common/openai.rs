//! A stand-in for OpenAI's sign-in server (`auth.openai.com`) for the
//! ChatGPT (Codex) sign-in through Sign in with ChatGPT token sharing:
//! dined is pointed at it with `DINE_TEST_CODEX_ISSUER`. A test tells it the
//! code it will paste and the nonce and PKCE challenge from the sign-in page
//! (`expect`); its token endpoint then checks the verifier against the
//! challenge as OpenAI would, and it records every exchange, refresh and
//! revoke, as the form fields it was sent.

use http_body_util::{BodyExt, Full};
use hyper::body::{Bytes, Incoming};
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;

/// The client OpenAI issues on a first sign-in.
pub const CLIENT: &str = "oaiapp_test1";
/// The refresh token every exchange hands out.
pub const REFRESH: &str = "rt-made-up-chatgpt-refresh";
/// The access token every exchange hands out.
pub const ACCESS: &str = "at-made-up-chatgpt-access";
/// The scopes a sign-in that allows the ChatGPT plan is granted.
pub const GRANTED: &str =
    "chatgpt.tokens.use.direct email offline_access openid profile resource.invoke";

pub type Form = HashMap<String, String>;

#[derive(Default)]
pub struct Seen {
    pub exchanged: Vec<Form>,
    pub refreshed: Vec<Form>,
    pub revoked: Vec<Form>,
}

#[derive(Default)]
struct Expect {
    /// code -> (nonce, PKCE challenge)
    codes: HashMap<String, (String, String)>,
    /// The scope the token endpoint answers with.
    scope: String,
    /// The access token's lifetime it answers with.
    expires_in: u64,
    /// Answer a code exchange without an id_token.
    no_id_token: bool,
}

pub struct OpenAi {
    pub issuer: String,
    pub seen: Arc<Mutex<Seen>>,
    expect: Arc<Mutex<Expect>>,
}

impl OpenAi {
    /// dined's environment pointing it at this stand-in.
    pub fn env(&self) -> Vec<(String, String)> {
        vec![("DINE_TEST_CODEX_ISSUER".into(), self.issuer.clone())]
    }

    /// Takes `code` for the sign-in whose page is `url`, as OpenAI would
    /// after the person approved it.
    pub fn expect(&self, code: &str, url: &str) {
        let q = query(url);
        self.expect.lock().unwrap().codes.insert(
            code.into(),
            (q["nonce"].clone(), q["code_challenge"].clone()),
        );
    }

    /// Answers every token request with `scope` from now on.
    pub fn grant(&self, scope: &str) {
        self.expect.lock().unwrap().scope = scope.into();
    }

    /// Answers every code exchange without an id_token from now on.
    pub fn without_id_token(&self) {
        self.expect.lock().unwrap().no_id_token = true;
    }

    /// Answers every token request with an access token lasting `secs`.
    pub fn lasting(&self, secs: u64) {
        self.expect.lock().unwrap().expires_in = secs;
    }
}

/// The query of `url` as a map.
pub fn query(url: &str) -> Form {
    let q = url.split_once('?').map_or("", |(_, q)| q);
    form_urlencoded::parse(q.as_bytes()).into_owned().collect()
}

/// The address OpenAI sends the browser back to for sign-in page `url`,
/// with `code` and, on a new registration, the issued `client`.
pub fn callback(url: &str, code: &str, client: Option<&str>) -> String {
    let q = query(url);
    let mut out = format!(
        "http://127.0.0.1:1455/auth/callback?code={code}&scope={}&state={}",
        GRANTED.replace(' ', "+"),
        q["state"]
    );
    if let Some(c) = client {
        out += &format!("&client_id={c}");
    }
    out
}

fn id_token(issuer: &str, client: &str, nonce: &str) -> String {
    let b64 = |b: &[u8]| data_encoding::BASE64URL_NOPAD.encode(b);
    let claims = serde_json::json!({
        "iss": issuer, "aud": client, "exp": 4_000_000_000u64, "nonce": nonce,
        "sub": "user-alice", "email": "alice@example.com",
    });
    format!(
        "{}.{}.{}",
        b64(br#"{"alg":"RS256"}"#),
        b64(claims.to_string().as_bytes()),
        b64(b"sig")
    )
}

fn pkce_ok(verifier: &str, challenge: &str) -> bool {
    use sha2::Digest;
    data_encoding::BASE64URL_NOPAD.encode(&sha2::Sha256::digest(verifier.as_bytes())) == challenge
}

/// Serves the stand-in.
pub async fn serve() -> OpenAi {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let issuer = format!("http://{}", l.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Seen::default()));
    let expect = Arc::new(Mutex::new(Expect {
        scope: GRANTED.into(),
        expires_in: 3600,
        ..Default::default()
    }));
    let (s, e, iss) = (seen.clone(), expect.clone(), issuer.clone());
    tokio::spawn(async move {
        while let Ok((tcp, _)) = l.accept().await {
            let (s, e, iss) = (s.clone(), e.clone(), iss.clone());
            tokio::spawn(async move {
                let svc = hyper::service::service_fn(move |req: Request<Incoming>| {
                    let (s, e, iss) = (s.clone(), e.clone(), iss.clone());
                    async move {
                        let path = req.uri().path().to_owned();
                        let body = req.into_body().collect().await?.to_bytes();
                        let form: Form = form_urlencoded::parse(&body).into_owned().collect();
                        let json = |status: u16, v: serde_json::Value| {
                            Response::builder()
                                .status(status)
                                .header("content-type", "application/json")
                                .body(Full::new(Bytes::from(v.to_string())))
                                .unwrap()
                        };
                        let field = |k: &str| form.get(k).cloned().unwrap_or_default();
                        Ok::<_, hyper::Error>(match path.as_str() {
                            "/api/accounts/oauth/token" => {
                                let (scope, expires_in) = {
                                    let g = e.lock().unwrap();
                                    (g.scope.clone(), g.expires_in)
                                };
                                let tokens = |id_token: Option<String>| {
                                    let mut v = serde_json::json!({
                                        "access_token": ACCESS,
                                        "refresh_token": REFRESH,
                                        "token_type": "Bearer",
                                        "expires_in": expires_in,
                                        "scope": scope,
                                    });
                                    if let Some(t) = id_token {
                                        v["id_token"] = t.into();
                                    }
                                    json(200, v)
                                };
                                match field("grant_type").as_str() {
                                    "authorization_code" => {
                                        s.lock().unwrap().exchanged.push(form.clone());
                                        let want =
                                            e.lock().unwrap().codes.get(&field("code")).cloned();
                                        match want {
                                            Some((nonce, challenge))
                                                if pkce_ok(&field("code_verifier"), &challenge) =>
                                            {
                                                let bare = e.lock().unwrap().no_id_token;
                                                tokens((!bare).then(|| {
                                                    id_token(&iss, &field("client_id"), &nonce)
                                                }))
                                            }
                                            _ => json(
                                                400,
                                                serde_json::json!({"error": "invalid_grant"}),
                                            ),
                                        }
                                    }
                                    "refresh_token" => {
                                        s.lock().unwrap().refreshed.push(form.clone());
                                        tokens(None)
                                    }
                                    _ => json(
                                        400,
                                        serde_json::json!({"error": "unsupported_grant_type"}),
                                    ),
                                }
                            }
                            "/api/accounts/oauth/revoke" => {
                                s.lock().unwrap().revoked.push(form.clone());
                                Response::builder()
                                    .status(200)
                                    .body(Full::new(Bytes::new()))
                                    .unwrap()
                            }
                            _ => Response::builder()
                                .status(404)
                                .body(Full::new(Bytes::new()))
                                .unwrap(),
                        })
                    }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(tcp), svc)
                    .await;
            });
        }
    });
    OpenAi {
        issuer,
        seen,
        expect,
    }
}
