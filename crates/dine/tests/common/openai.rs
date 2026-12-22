//! A stand-in for OpenAI's sign-in server (`auth.openai.com`) for the
//! ChatGPT (Codex) device-code sign-in: dined is pointed at it with
//! `DINE_TEST_CODEX_ISSUER`. It approves every sign-in at once, hands out
//! made-up tokens, and records each exchange and revoke it is asked for.

use http_body_util::{BodyExt, Full};
use hyper::body::{Bytes, Incoming};
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;

#[derive(Default)]
pub struct Seen {
    /// How many times a sign-in was polled at `/api/accounts/deviceauth/token`.
    pub polled: usize,
    /// The authorization codes exchanged at `/oauth/token`, in order.
    pub exchanged: Vec<String>,
    /// The tokens revoked at `/oauth/revoke`, in order.
    pub revoked: Vec<String>,
}

pub struct OpenAi {
    pub issuer: String,
    pub seen: Arc<Mutex<Seen>>,
}

/// The refresh token every exchange hands out.
pub const REFRESH: &str = "rt-made-up-chatgpt-refresh";
/// The access token every exchange hands out.
pub const ACCESS: &str = "at-made-up-chatgpt-access";

impl OpenAi {
    /// dined's environment pointing it at this stand-in.
    pub fn env(&self) -> Vec<(String, String)> {
        vec![("DINE_TEST_CODEX_ISSUER".into(), self.issuer.clone())]
    }
}

/// An id_token (unsigned) whose claims name `alice@example.com` and, when
/// given, ChatGPT account `account`.
fn id_token(account: Option<&str>) -> String {
    let b64 = |b: &[u8]| data_encoding::BASE64URL_NOPAD.encode(b);
    let mut claims = serde_json::json!({ "email": "alice@example.com" });
    if let Some(a) = account {
        claims["https://api.openai.com/auth"] = serde_json::json!({ "chatgpt_account_id": a });
    }
    format!(
        "{}.{}.{}",
        b64(br#"{"alg":"none"}"#),
        b64(claims.to_string().as_bytes()),
        b64(b"sig")
    )
}

/// Serves the stand-in. `account`: the ChatGPT account id its id_tokens
/// carry (`None` for a plain API account, which has none).
pub async fn serve(account: Option<&'static str>) -> OpenAi {
    serve_holding(account, false).await
}

/// `serve`; with `hold`, the first poll of a sign-in is answered only once a
/// second one has come in (or after 10 s), so the two overlap.
pub async fn serve_holding(account: Option<&'static str>, hold: bool) -> OpenAi {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let issuer = format!("http://{}", l.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Seen::default()));
    let s = seen.clone();
    tokio::spawn(async move {
        while let Ok((tcp, _)) = l.accept().await {
            let s = s.clone();
            tokio::spawn(async move {
                let svc = hyper::service::service_fn(move |req: Request<Incoming>| {
                    let s = s.clone();
                    async move {
                        let path = req.uri().path().to_owned();
                        let body = req.into_body().collect().await?.to_bytes();
                        let json = |v: serde_json::Value| {
                            Response::builder()
                                .header("content-type", "application/json")
                                .body(Full::new(Bytes::from(v.to_string())))
                                .unwrap()
                        };
                        Ok::<_, hyper::Error>(match path.as_str() {
                            "/api/accounts/deviceauth/usercode" => json(serde_json::json!({
                                "device_auth_id": "dev-1",
                                "user_code": "ABCD-1234",
                                "interval": "1",
                            })),
                            "/api/accounts/deviceauth/token" => {
                                let n = {
                                    let mut g = s.lock().unwrap();
                                    g.polled += 1;
                                    g.polled
                                };
                                let until =
                                    std::time::Instant::now() + std::time::Duration::from_secs(10);
                                while hold
                                    && n == 1
                                    && s.lock().unwrap().polled < 2
                                    && std::time::Instant::now() < until
                                {
                                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                                }
                                json(serde_json::json!({
                                    "authorization_code": "code-1",
                                    "code_verifier": "verifier-1",
                                }))
                            }
                            "/oauth/token" => {
                                let code = form_urlencoded::parse(&body)
                                    .find(|(k, _)| k == "code")
                                    .map(|(_, v)| v.into_owned())
                                    .unwrap_or_default();
                                s.lock().unwrap().exchanged.push(code);
                                json(serde_json::json!({
                                    "id_token": id_token(account),
                                    "access_token": ACCESS,
                                    "refresh_token": REFRESH,
                                    "expires_in": 3600,
                                }))
                            }
                            "/oauth/revoke" => {
                                let v: serde_json::Value =
                                    serde_json::from_slice(&body).unwrap_or_default();
                                let t = v["token"].as_str().unwrap_or_default().to_owned();
                                s.lock().unwrap().revoked.push(t);
                                json(serde_json::json!({}))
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
    OpenAi { issuer, seen }
}
