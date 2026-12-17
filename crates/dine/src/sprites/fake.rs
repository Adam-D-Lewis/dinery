//! A fake Sprites 2 API for tests: just enough of it, kept in memory, so
//! no unit test reaches the network.

use http_body_util::{BodyExt, Full};
use hyper::body::{Bytes, Incoming};
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

pub const TOKEN: &str = "fake-token-for-tests";

/// What a test's exec handler answers: exit status and stdout.
pub type ExecFn = dyn Fn(&[String]) -> (i32, String) + Send + Sync;

#[derive(Default)]
pub struct State {
    /// Sprite name to its status (`running`, `suspended`, ...).
    pub sprites: BTreeMap<String, String>,
    /// Every request: "METHOD /path?query" and its body.
    pub log: Vec<(String, String)>,
    /// Files written: (sprite, path) to (mode, bytes).
    pub files: BTreeMap<(String, String), (String, Vec<u8>)>,
    /// Keep-awake lease end per Sprite, in ms from the request.
    pub leases: BTreeMap<String, u64>,
    /// Service grants that reach every Sprite (`service-grants`, `discovery`).
    pub grants: Vec<Value>,
    /// What `curl http://sprite.internal/v1/gateway/list` prints inside a
    /// Sprite; None: the default, no connector.
    pub gateway: Option<String>,
}

pub struct Fake {
    pub base: String,
    pub state: Arc<Mutex<State>>,
}

impl Fake {
    pub async fn start(exec: Box<ExecFn>) -> Fake {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        let state = Arc::new(Mutex::new(State::default()));
        let exec: Arc<ExecFn> = Arc::from(exec);
        let st = state.clone();
        tokio::spawn(async move {
            loop {
                let Ok((c, _)) = l.accept().await else { return };
                let (st, exec) = (st.clone(), exec.clone());
                tokio::spawn(async move {
                    let mut head = [0u8; 4096];
                    let n = c.peek(&mut head).await.unwrap_or(0);
                    let head = String::from_utf8_lossy(&head[..n]).to_lowercase();
                    if head.contains("upgrade: websocket") {
                        return websocket(c, &st).await;
                    }
                    let svc = hyper::service::service_fn(move |req| {
                        let (st, exec) = (st.clone(), exec.clone());
                        async move { Ok::<_, hyper::Error>(answer(req, &st, &*exec).await) }
                    });
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(TokioIo::new(c), svc)
                        .with_upgrades()
                        .await;
                });
            }
        });
        Fake { base, state }
    }

    pub fn add(&self, name: &str, status: &str) {
        let mut s = self.state.lock().unwrap();
        s.sprites.insert(name.into(), status.into());
    }

    pub fn requests(&self) -> Vec<String> {
        self.state
            .lock()
            .unwrap()
            .log
            .iter()
            .map(|(r, _)| r.clone())
            .collect()
    }
}

/// The exec WebSocket, without a TTY: `cat` echoes stdin to stdout until
/// end of stdin and exits 0; `exit N` exits N; `echo` prints its
/// arguments; `fail` prints to stderr and exits 1; anything else exits 0.
async fn websocket(c: tokio::net::TcpStream, st: &Mutex<State>) {
    use tokio_websockets::Message;
    let Ok((req, mut ws)) = tokio_websockets::ServerBuilder::new().accept(c).await else {
        return;
    };
    st.lock()
        .unwrap()
        .log
        .push((format!("WS {}", req.uri()), String::new()));
    let authorized = req
        .headers()
        .get("authorization")
        .is_some_and(|v| v == format!("Bearer {TOKEN}").as_str());
    let versioned = req
        .headers()
        .get("sprites-api-version")
        .is_some_and(|v| v == "2026-12-01");
    let cmd: Vec<String> = form_urlencoded::parse(req.uri().query().unwrap_or("").as_bytes())
        .filter(|(k, _)| k == "cmd")
        .map(|(_, v)| v.into_owned())
        .collect();
    if !authorized || !versioned {
        crate::ws::close(&mut ws).await;
        return;
    }
    let _ = crate::ws::send(
        &mut ws,
        Message::text(
            json!({"type": "session_info", "session_id": "s-1", "tty": false}).to_string(),
        ),
    )
    .await;
    let gateway = st
        .lock()
        .unwrap()
        .gateway
        .clone()
        .unwrap_or_else(|| r#"{"connections":[],"restricted":[],"available":[]}"#.into());
    let args: Vec<&str> = cmd.iter().map(String::as_str).collect();
    let done = match args.as_slice() {
        ["exit", n] => Some((n.parse::<u8>().unwrap(), Vec::new(), Vec::new())),
        ["echo", rest @ ..] => Some((0, format!("{}\n", rest.join(" ")).into_bytes(), Vec::new())),
        ["fail"] => Some((1, Vec::new(), b"boom\n".to_vec())),
        ["curl", .., url] if url.contains("sprite.internal/v1/gateway/list") => {
            Some((0, gateway.into_bytes(), Vec::new()))
        }
        ["cat"] => None,
        _ => Some((0, Vec::new(), Vec::new())),
    };
    if let Some((code, out, err)) = done {
        if !out.is_empty() {
            let _ = crate::ws::send(&mut ws, Message::binary([&[1u8][..], &out].concat())).await;
        }
        if !err.is_empty() {
            let _ = crate::ws::send(&mut ws, Message::binary([&[2u8][..], &err].concat())).await;
        }
        let _ = crate::ws::send(&mut ws, Message::binary(vec![3, code])).await;
        crate::ws::close(&mut ws).await;
        return;
    }
    while let Some(Ok(m)) = crate::ws::next(&mut ws).await {
        let data = m.as_payload().to_vec();
        match data.first() {
            Some(0) => {
                let mut out = vec![1];
                out.extend_from_slice(&data[1..]);
                let _ = crate::ws::send(&mut ws, Message::binary(out)).await;
            }
            Some(4) => {
                let _ = crate::ws::send(&mut ws, Message::binary(vec![3, 0])).await;
                crate::ws::close(&mut ws).await;
                return;
            }
            _ => {}
        }
    }
}

fn reply(status: StatusCode, ct: &str, body: String) -> Response<Full<Bytes>> {
    Response::builder()
        .status(status)
        .header("content-type", ct)
        .body(Full::new(Bytes::from(body)))
        .unwrap()
}

fn json_reply(status: StatusCode, v: Value) -> Response<Full<Bytes>> {
    reply(status, "application/json", v.to_string())
}

fn error(status: StatusCode, code: &str) -> Response<Full<Bytes>> {
    json_reply(
        status,
        json!({"error": {"code": code, "message": code, "details": {}, "request_id": null}}),
    )
}

fn ndjson(lines: &[Value]) -> Response<Full<Bytes>> {
    let body: String = lines.iter().map(|l| format!("{l}\n")).collect();
    reply(StatusCode::OK, "application/x-ndjson", body)
}

fn query(req: &Request<Incoming>) -> Vec<(String, String)> {
    form_urlencoded::parse(req.uri().query().unwrap_or("").as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

async fn answer(req: Request<Incoming>, st: &Mutex<State>, exec: &ExecFn) -> Response<Full<Bytes>> {
    let authorized = req
        .headers()
        .get("authorization")
        .is_some_and(|v| v == format!("Bearer {TOKEN}").as_str());
    let versioned = req
        .headers()
        .get("sprites-api-version")
        .is_some_and(|v| v == "2026-12-01");
    let method = req.method().clone();
    let path = req.uri().path().to_owned();
    let q = query(&req);
    let line = format!("{method} {}", req.uri());
    let body = req.into_body().collect().await.unwrap().to_bytes().to_vec();
    st.lock()
        .unwrap()
        .log
        .push((line, String::from_utf8_lossy(&body).into_owned()));
    if !authorized {
        return error(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    if !versioned {
        return error(StatusCode::BAD_REQUEST, "unknown_api_version");
    }
    let parts: Vec<&str> = path.trim_start_matches("/v1/sprites").split('/').collect();
    let mut s = st.lock().unwrap();
    match (method.as_str(), parts.as_slice()) {
        ("GET", [""]) => {
            let prefix = q
                .iter()
                .find(|(k, _)| k == "prefix")
                .map(|(_, v)| v.clone())
                .unwrap_or_default();
            let list: Vec<Value> = s
                .sprites
                .iter()
                .filter(|(n, _)| n.starts_with(&prefix))
                .map(|(n, st)| json!({"name": n, "status": st}))
                .collect();
            json_reply(
                StatusCode::OK,
                json!({"sprites": list, "has_more": false, "next_continuation_token": null}),
            )
        }
        ("POST", [""]) => {
            let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            let Some(name) = v["name"].as_str() else {
                return error(StatusCode::BAD_REQUEST, "invalid_name");
            };
            if s.sprites.contains_key(name) {
                return error(StatusCode::CONFLICT, "already_exists");
            }
            s.sprites.insert(name.into(), "running".into());
            json_reply(
                StatusCode::CREATED,
                json!({"name": name, "status": "running"}),
            )
        }
        (m, ["", name, rest @ ..]) => {
            let name = name.to_string();
            let Some(status) = s.sprites.get(&name).cloned() else {
                return error(StatusCode::NOT_FOUND, "not_found");
            };
            match (m, rest) {
                ("GET", []) => json_reply(StatusCode::OK, json!({"name": name, "status": status})),
                ("DELETE", []) => {
                    s.sprites.remove(&name);
                    reply(StatusCode::NO_CONTENT, "text/plain", String::new())
                }
                ("POST", [op @ ("start" | "stop" | "suspend")]) => {
                    let to = match *op {
                        "start" => "running",
                        "stop" => "warm",
                        _ => "suspended",
                    };
                    s.sprites.insert(name.clone(), to.into());
                    ndjson(&[
                        json!({"type": "sprite_status", "accepted": op}),
                        json!({"type": "sprite_stopped", "status": to}),
                    ])
                }
                ("POST", ["exec"]) => {
                    let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                    let argv: Vec<String> = v["argv"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(|x| x.as_str().map(String::from))
                                .collect()
                        })
                        .unwrap_or_default();
                    s.sprites.insert(name.clone(), "running".into());
                    drop(s);
                    let (code, out) = exec(&argv);
                    if code == -1 {
                        return ndjson(&[
                            json!({"type": "exec_status", "status": "started"}),
                            json!({"type": "error", "error": {"code": "exec_timeout", "message": "timed out"}}),
                        ]);
                    }
                    let b64 = data_encoding::BASE64.encode(out.as_bytes());
                    ndjson(&[
                        json!({"type": "exec_status", "status": "started"}),
                        json!({"type": "stdout", "data": b64, "encoding": "base64"}),
                        json!({"type": "exec", "exit_status": code, "stdout": b64, "stderr": "", "encoding": "base64"}),
                    ])
                }
                ("POST", ["keep-awake"]) => {
                    let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                    let ms = v["duration_ms"].as_u64().unwrap_or(0);
                    s.leases.insert(name, ms);
                    json_reply(StatusCode::OK, json!({"keep_awake_until_ms": ms}))
                }
                ("GET", ["keep-awake"]) => json_reply(
                    StatusCode::OK,
                    json!({"keep_awake_until_ms": s.leases.get(&name), "auto_idle": true, "idle_timeout_ms": 300000, "max_keep_awake_ms": 3600000}),
                ),
                ("GET", ["service-grants"]) => json_reply(
                    StatusCode::OK,
                    json!({"data": {"source": s.grants, "target": []}}),
                ),
                ("GET", ["discovery"]) => json_reply(
                    StatusCode::OK,
                    json!({"data": {"sprite": {"name": name}, "service_grants": s.grants}}),
                ),
                ("DELETE", ["keep-awake"]) => {
                    s.leases.remove(&name);
                    json_reply(StatusCode::OK, json!({"keep_awake_until_ms": null}))
                }
                ("PUT", ["fs", "write"]) => {
                    let get = |k: &str| {
                        q.iter()
                            .find(|(n, _)| n == k)
                            .map(|(_, v)| v.clone())
                            .unwrap_or_default()
                    };
                    s.files.insert((name, get("path")), (get("mode"), body));
                    json_reply(StatusCode::OK, json!({}))
                }
                ("PUT", ["services", _svc]) => ndjson(&[json!({"type": "service_started"})]),
                _ => error(StatusCode::NOT_FOUND, "no_such_route"),
            }
        }
        _ => error(StatusCode::NOT_FOUND, "no_such_route"),
    }
}
