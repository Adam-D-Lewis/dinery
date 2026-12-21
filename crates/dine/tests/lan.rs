//! The gate in front of LAN previews: a one-time link becomes a cookie,
//! every request of a connection must carry it, dine's cookies never reach
//! the sandbox, and another port's page cannot send requests into it.

use dine::lan::{Issuer, LanGate, choose_addr};
use http_body_util::{BodyExt, Empty, Full};
use hyper::body::Bytes;
use hyper::header::{HeaderMap, HeaderValue};
use hyper::{Request, StatusCode};
use hyper_util::rt::TokioIo;
use iroh::SecretKey;
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex};

const HOST: &str = "10.0.0.5:41000";

/// A stand-in sandbox port: answers each request with the head it got as
/// its body, and with whatever `Set-Cookie` the request asked for in
/// `x-set`.
fn sandbox() -> impl Fn() -> std::future::Ready<Result<DuplexStream, String>> + Send + Sync + 'static
{
    || {
        let (ours, theirs) = duplex(1 << 16);
        tokio::spawn(async move {
            let svc =
                hyper::service::service_fn(|req: Request<hyper::body::Incoming>| async move {
                    let mut head = format!("{} {}\n", req.method(), req.uri());
                    for (n, v) in req.headers() {
                        head.push_str(&format!("{n}: {}\n", v.to_str().unwrap_or("?")));
                    }
                    let mut r = hyper::Response::new(Full::new(Bytes::from(head)));
                    if let Some(set) = req.headers().get("x-set") {
                        r.headers_mut().append("set-cookie", set.clone());
                        r.headers_mut()
                            .append("set-cookie", HeaderValue::from_static("app=1; Path=/"));
                    }
                    Ok::<_, std::convert::Infallible>(r)
                });
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(theirs), svc)
                .await;
        });
        std::future::ready(Ok(ours))
    }
}

/// One browser connection to `gate`, kept alive across requests.
struct Browser(
    hyper::client::conn::http1::SendRequest<Empty<Bytes>>,
    String,
);

async fn browser(gate: &Arc<LanGate>) -> Browser {
    let (ours, theirs) = duplex(1 << 16);
    tokio::spawn(gate.clone().serve(theirs, sandbox()));
    let (send, conn) = hyper::client::conn::http1::handshake(TokioIo::new(ours))
        .await
        .unwrap();
    tokio::spawn(conn);
    Browser(send, gate.host().to_owned())
}

impl Browser {
    async fn ask(
        &mut self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
    ) -> (StatusCode, HeaderMap, String) {
        let mut req = Request::builder().method(method).uri(path);
        if !headers.iter().any(|(n, _)| *n == "host") {
            req = req.header("host", &self.1);
        }
        for (n, v) in headers {
            req = req.header(*n, *v);
        }
        self.0.ready().await.unwrap();
        let r = self
            .0
            .send_request(req.body(Empty::new()).unwrap())
            .await
            .unwrap();
        let (parts, body) = r.into_parts();
        let body = body.collect().await.unwrap().to_bytes();
        (
            parts.status,
            parts.headers,
            String::from_utf8_lossy(&body).into_owned(),
        )
    }

    async fn get(&mut self, path: &str, cookie: &str) -> (StatusCode, HeaderMap, String) {
        self.ask("GET", path, &[("cookie", cookie)]).await
    }
}

/// Opens `gate`'s link on a new connection: the cookie it set, as `name=value`.
async fn signed_in(gate: &Arc<LanGate>, issuer: Option<Issuer>) -> String {
    let token = gate.issue(issuer);
    let (status, h, body) = browser(gate)
        .await
        .ask("GET", &format!("/__dine/lan?t={token}"), &[])
        .await;
    assert_eq!(status, StatusCode::FOUND, "{body}");
    assert_eq!(h["location"], "/");
    let set = h["set-cookie"].to_str().unwrap();
    assert!(
        set.contains("HttpOnly") && set.contains("SameSite=Strict"),
        "{set}"
    );
    set.split(';').next().unwrap().to_owned()
}

#[tokio::test]
async fn a_link_becomes_a_cookie_that_lets_requests_through() {
    let gate = Arc::new(LanGate::new(HOST.into()));
    let cookie = signed_in(&gate, None).await;
    let (status, _, seen) = browser(&gate)
        .await
        .get("/app.js", &format!("theme=dark; {cookie}"))
        .await;
    assert_eq!(status, StatusCode::OK, "{seen}");
    assert!(seen.starts_with("GET /app.js"), "{seen}");
    assert!(seen.contains("cookie: theme=dark\n"), "{seen}");
}

#[tokio::test]
async fn a_link_works_once() {
    let gate = Arc::new(LanGate::new(HOST.into()));
    let token = gate.issue(None);
    let link = format!("/__dine/lan?t={token}");
    browser(&gate).await.ask("GET", &link, &[]).await;
    let (status, _, _) = browser(&gate).await.ask("GET", &link, &[]).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn requests_without_the_cookie_are_refused() {
    let gate = Arc::new(LanGate::new(HOST.into()));
    let cookie = signed_in(&gate, None).await;
    let (name, _) = cookie.split_once('=').unwrap();
    for c in ["", &format!("{name}=0000"), "dine_other=1234"] {
        let (status, _, seen) = browser(&gate).await.get("/", c).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{c}: {seen}");
    }
}

/// Each request of a kept-alive connection is checked, not only its first.
#[tokio::test]
async fn a_second_request_on_the_same_connection_without_the_cookie_is_refused() {
    let gate = Arc::new(LanGate::new(HOST.into()));
    let cookie = signed_in(&gate, None).await;
    let mut b = browser(&gate).await;
    assert_eq!(b.get("/", &cookie).await.0, StatusCode::OK);
    let (status, _, seen) = b.get("/admin", "").await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{seen}");
}

/// Cookies ignore ports: the browser sends every LAN preview's cookie of
/// this address to each. None of dine's reaches a sandbox.
#[tokio::test]
async fn another_gates_cookie_never_reaches_this_sandbox() {
    let (a, b) = (
        Arc::new(LanGate::new(HOST.into())),
        Arc::new(LanGate::new("10.0.0.5:41001".into())),
    );
    let theirs = signed_in(&b, None).await;
    let ours = signed_in(&a, None).await;
    // Another gate's cookie lets nothing into this one.
    assert_eq!(
        browser(&a).await.get("/", &theirs).await.0,
        StatusCode::FORBIDDEN
    );
    let (status, _, seen) = browser(&a)
        .await
        .get("/", &format!("{theirs}; app=1; {ours}"))
        .await;
    assert_eq!(status, StatusCode::OK, "{seen}");
    assert!(!seen.contains("dine_"), "{seen}");
    assert!(seen.contains("cookie: app=1\n"), "{seen}");
}

/// A sandbox cannot set, replace or clear a dine cookie, its own gate's or
/// another's.
#[tokio::test]
async fn a_sandbox_cannot_set_a_dine_cookie() {
    let gate = Arc::new(LanGate::new(HOST.into()));
    let cookie = signed_in(&gate, None).await;
    let (status, h, _) = browser(&gate)
        .await
        .ask(
            "GET",
            "/",
            &[
                ("cookie", &cookie),
                ("x-set", "dine_0123456789abcdef=x; Path=/"),
            ],
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let set: Vec<_> = h
        .get_all("set-cookie")
        .iter()
        .map(|v| v.to_str().unwrap())
        .collect();
    assert_eq!(set, ["app=1; Path=/"]);
}

/// A page on another port of the same address is the same site: the
/// browser attaches this preview's cookie to what it sends here. Only a
/// navigation to this preview gets through.
#[tokio::test]
async fn another_ports_page_cannot_post_into_this_preview() {
    let gate = Arc::new(LanGate::new(HOST.into()));
    let cookie = signed_in(&gate, None).await;
    let other = "http://10.0.0.5:41001";
    for (method, extra) in [
        (
            "POST",
            vec![
                ("sec-fetch-site", "same-site"),
                ("sec-fetch-mode", "cors"),
                ("origin", other),
            ],
        ),
        (
            "GET",
            vec![
                ("sec-fetch-site", "same-site"),
                ("sec-fetch-mode", "cors"),
                ("origin", other),
            ],
        ),
        (
            "POST",
            vec![
                ("sec-fetch-site", "same-site"),
                ("sec-fetch-mode", "navigate"),
                ("origin", other),
            ],
        ),
        (
            "GET",
            vec![
                ("upgrade", "websocket"),
                ("connection", "upgrade"),
                ("origin", other),
            ],
        ),
        (
            "POST",
            vec![
                ("sec-fetch-site", "cross-site"),
                ("sec-fetch-mode", "no-cors"),
            ],
        ),
        // Plain http on a LAN address: browsers send no fetch metadata, only Origin.
        ("POST", vec![("origin", other)]),
        ("GET", vec![("origin", other)]),
    ] {
        let mut h = vec![("cookie", cookie.as_str())];
        h.extend(extra.iter().copied());
        let (status, _, seen) = browser(&gate)
            .await
            .ask(method, "/api/delete-everything", &h)
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {extra:?}: {seen}");
    }
    // Its own pages, and a link followed from elsewhere, do.
    for extra in [
        vec![
            ("sec-fetch-site", "same-origin"),
            ("sec-fetch-mode", "cors"),
            ("origin", "http://10.0.0.5:41000"),
        ],
        vec![
            ("sec-fetch-site", "same-site"),
            ("sec-fetch-mode", "navigate"),
        ],
        vec![("sec-fetch-site", "none"), ("sec-fetch-mode", "navigate")],
    ] {
        let mut h = vec![("cookie", cookie.as_str())];
        h.extend(extra.iter().copied());
        let (status, _, seen) = browser(&gate).await.ask("GET", "/", &h).await;
        assert_eq!(status, StatusCode::OK, "{extra:?}: {seen}");
    }
}

/// A name that is not this preview's address (a DNS rebinding page) gets nothing.
#[tokio::test]
async fn another_host_name_is_refused() {
    let gate = Arc::new(LanGate::new(HOST.into()));
    let cookie = signed_in(&gate, None).await;
    let (status, _, _) = browser(&gate)
        .await
        .ask(
            "GET",
            "/",
            &[("cookie", &cookie), ("host", "rebind.example:41000")],
        )
        .await;
    assert_ne!(status, StatusCode::OK);
}

#[tokio::test]
async fn expired_links_and_sessions_are_refused() {
    let gate = Arc::new(LanGate::with_ttls(
        HOST.into(),
        Duration::ZERO,
        Duration::from_secs(60),
    ));
    let token = gate.issue(None);
    let (status, _, _) = browser(&gate)
        .await
        .ask("GET", &format!("/__dine/lan?t={token}"), &[])
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let gate = Arc::new(LanGate::with_ttls(
        HOST.into(),
        Duration::from_secs(60),
        Duration::ZERO,
    ));
    let cookie = signed_in(&gate, None).await;
    assert_eq!(
        browser(&gate).await.get("/", &cookie).await.0,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn revoking_the_device_that_opened_it_ends_the_session() {
    let gate = Arc::new(LanGate::new(HOST.into()));
    let phone = Issuer::Device(SecretKey::generate().public());
    let laptop = Issuer::Device(SecretKey::generate().public());
    let cookie = signed_in(&gate, Some(phone.clone())).await;
    let unused = gate.issue(Some(phone.clone()));
    let mut b = browser(&gate).await;

    gate.keep_issuers(|k| k != &laptop);
    assert_eq!(b.get("/", &cookie).await.0, StatusCode::OK);
    gate.keep_issuers(|k| k != &phone);
    // The same connection, at its next request.
    assert_eq!(b.get("/", &cookie).await.0, StatusCode::FORBIDDEN);
    let (status, _, _) = browser(&gate)
        .await
        .ask("GET", &format!("/__dine/lan?t={unused}"), &[])
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn an_oversized_request_head_is_refused() {
    let gate = Arc::new(LanGate::new(HOST.into()));
    let (mut ours, theirs) = duplex(1 << 16);
    tokio::spawn(gate.clone().serve(theirs, sandbox()));
    let mut request = b"GET / HTTP/1.1\r\nHost: 10.0.0.5:41000\r\nX-Pad: ".to_vec();
    request.resize(200_000, b'a');
    let _ = ours.write_all(&request).await;
    let mut reply = String::new();
    let _ = ours.read_to_string(&mut reply).await;
    assert!(reply.starts_with("HTTP/1.1 431"), "{reply}");
}

#[test]
fn previews_listen_only_on_a_private_address() {
    let home = Some("10.0.0.5".parse().unwrap());
    let cloud = Some("203.0.113.7".parse().unwrap());
    assert_eq!(
        choose_addr(None, home),
        Ok(Some(Ipv4Addr::new(10, 0, 0, 5)))
    );
    assert_eq!(
        choose_addr(None, cloud),
        Ok(None),
        "a public address is never used"
    );
    assert_eq!(choose_addr(None, None), Ok(None));
    assert_eq!(choose_addr(Some("off"), home), Ok(None));
    assert_eq!(
        choose_addr(Some("10.0.0.2"), cloud),
        Ok(Some(Ipv4Addr::new(10, 0, 0, 2)))
    );
    // A tailnet address, so phones on the same tailnet can open previews.
    assert_eq!(
        choose_addr(Some("100.101.1.2"), None),
        Ok(Some(Ipv4Addr::new(100, 101, 1, 2)))
    );
    assert!(choose_addr(Some("203.0.113.7"), home).is_err());
    assert!(choose_addr(Some("0.0.0.0"), home).is_err());
    assert!(choose_addr(Some("my-laptop"), home).is_err());
}
