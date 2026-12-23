//! Plain HTTP on the LAN-open port for a terminal with no dine and no
//! sign-in cookie: the only paths a sign-in proxy lets through without
//! signing in (docs/work-handoff.md, docs/self-hosting.md). Each answer is
//! authorized by a one-time code or a device token (`crate::handoff_auth`),
//! never by a header the client could set: the sign-in proxy's email is
//! not read here.
//!
//! - `GET /handoff/<code>`: the script that fetches and runs a pack.
//! - `GET /handoff/<code>/pack?have=<commit>...`: the pack itself; uses the code up.
//! - `GET /handoff`: the script that sends this clone's work to a sandbox.
//! - `POST /handoff/device`, `POST /handoff/token`: RFC 8628 3.1 and 3.4.
//! - `POST /handoff/upload?offset=N`, `POST /handoff/finish`: with
//!   `Authorization: Bearer <token>`.

use crate::daemon::Daemon;
use crate::handoff_auth::Poll;
use crate::lan_open::{header, status};
use crate::work_pack;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const PULL: &str = include_str!("handoff/pull.sh");
const EXPIRED: &str = include_str!("handoff/expired.sh");
const HANDOFF: &str = include_str!("handoff/handoff.sh");

/// The most a form body may take.
const MAX_FORM: usize = 16 * 1024;
/// The most one upload piece may take (the script sends 8 MiB).
const MAX_PIECE: u64 = 16 << 20;
/// How long one read or write may wait for the other side.
const IO_TIMEOUT: Duration = Duration::from_secs(30);

/// What a request asks, when it is one of these paths exactly.
#[derive(Debug, PartialEq, Eq)]
pub enum Asked {
    PullScript(String),
    Pack { code: String, haves: Vec<String> },
    HandoffScript,
    Device,
    Token,
    Upload { offset: u64 },
    Finish,
}

fn is_code(s: &str) -> bool {
    s.len() == 52
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b))
}

/// The request line's method, path and query, when the head is a plain
/// request (no WebSocket upgrade) for one of these paths, exactly.
pub fn asked(head: &[u8]) -> Option<Asked> {
    let line = head.split(|b| *b == b'\r').next()?;
    let line = std::str::from_utf8(line).ok()?;
    let mut words = line.split(' ');
    let (method, target, version) = (words.next()?, words.next()?, words.next()?);
    if words.next().is_some() || !version.starts_with("HTTP/1.") {
        return None;
    }
    if header(head, "upgrade").is_some() {
        return None;
    }
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let params = || form_urlencoded::parse(query.as_bytes());
    match (method, path) {
        ("GET", "/handoff") => Some(Asked::HandoffScript),
        ("POST", "/handoff/device") => Some(Asked::Device),
        ("POST", "/handoff/token") => Some(Asked::Token),
        ("POST", "/handoff/finish") => Some(Asked::Finish),
        ("POST", "/handoff/upload") => {
            let offsets: Vec<_> = params().filter(|(k, _)| k == "offset").collect();
            match offsets.as_slice() {
                [(_, v)] => Some(Asked::Upload {
                    offset: v.parse().ok()?,
                }),
                _ => None,
            }
        }
        ("GET", p) => {
            let rest = p.strip_prefix("/handoff/")?;
            match rest.split_once('/') {
                None if is_code(rest) => Some(Asked::PullScript(rest.to_owned())),
                Some((code, "pack")) if is_code(code) => Some(Asked::Pack {
                    code: code.to_owned(),
                    haves: params()
                        .filter(|(k, _)| k == "have")
                        .map(|(_, v)| v.into_owned())
                        .take(work_pack::MAX_HAVES)
                        .collect(),
                }),
                _ => None,
            }
        }
        _ => None,
    }
}

/// The header a sign-in proxy sets on the route that skips signing in
/// (docs/self-hosting.md). A request carrying it gets only what `asked`
/// names; a client that sends it itself only shuts itself out.
pub const PUBLIC_HEADER: &str = "x-dine-public";

/// Whether a request that is not one of these must be refused: it came
/// through the route that skips signing in (`PUBLIC_HEADER`), or names a
/// path of theirs (a WebSocket to `/handoff`, say), where whatever names
/// the person (`X-Auth-Request-Email`) could be the client's own.
pub fn refused_elsewhere(head: &[u8]) -> bool {
    let path = head
        .split(|b| *b == b'\r')
        .next()
        .and_then(|l| std::str::from_utf8(l).ok())
        .and_then(|l| l.split(' ').nth(1))
        .unwrap_or("");
    let path = path.split(['?', '#']).next().unwrap_or("");
    header_present(head, PUBLIC_HEADER)
        || path == "/handoff"
        || path.starts_with("/handoff/")
        || path.contains("%2f")
        || path.contains("%2F")
}

/// Whether the head names `wanted` at all (once or more).
fn header_present(head: &[u8], wanted: &str) -> bool {
    let end = head
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .unwrap_or(head.len());
    head[..end].split(|b| *b == b'\n').skip(1).any(|line| {
        line.iter().position(|b| *b == b':').is_some_and(|i| {
            line[..i]
                .trim_ascii()
                .eq_ignore_ascii_case(wanted.as_bytes())
        })
    })
}

/// The client's address, for rate limits and the person approving: what
/// a proxy that proved itself says it is (`X-Real-Ip`, which the proxy sets
/// and never takes from the client), else the connection's. An IPv6
/// address counts as its /64, which one client holds whole.
pub(crate) fn client(head: &[u8], peer: IpAddr, proven_proxy: bool) -> IpAddr {
    let ip = match proven_proxy {
        true => header(head, "x-real-ip")
            .and_then(|v| v.parse().ok())
            .unwrap_or(peer),
        false => peer,
    };
    match ip {
        IpAddr::V6(v6) if v6.to_ipv4_mapped().is_none() => {
            let s = v6.segments();
            IpAddr::V6(std::net::Ipv6Addr::new(s[0], s[1], s[2], s[3], 0, 0, 0, 0))
        }
        IpAddr::V6(v6) => IpAddr::V4(v6.to_ipv4_mapped().expect("mapped")),
        v4 => v4,
    }
}

fn answer(code: u16, reason: &str, kind: &str, body: &[u8]) -> Vec<u8> {
    let mut out = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nContent-Security-Policy: default-src 'none'; sandbox\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    out.extend_from_slice(body);
    out
}

fn json(code: u16, v: serde_json::Value) -> Vec<u8> {
    let reason = match code {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        413 => "Payload Too Large",
        429 => "Too Many Requests",
        _ => "Error",
    };
    answer(
        code,
        reason,
        "application/json",
        serde_json::to_string(&v).expect("json").as_bytes(),
    )
}

fn oauth_error(code: u16, error: &str, description: &str) -> Vec<u8> {
    json(
        code,
        serde_json::json!({ "error": error, "error_description": description }),
    )
}

fn script(body: &str) -> Vec<u8> {
    answer(200, "OK", "text/plain; charset=utf-8", body.as_bytes())
}

/// `HAVES` as the body of the shell function `haves`.
fn pull_script(app: &str, code: &str) -> String {
    PULL.replace("@HAVES@", work_pack::HAVES.trim_end())
        .replace("@APP@", app)
        .replace("@CODE@", code)
}

fn handoff_script(app: &str) -> String {
    HANDOFF
        .replace("@SNAPSHOT@", work_pack::SNAPSHOT.trim_end())
        .replace("@APP@", app)
}

/// The bearer token of the request, if it carries exactly one.
fn bearer(head: &[u8]) -> Option<String> {
    let v = header(head, "authorization")?;
    let (scheme, token) = v.split_once(' ')?;
    scheme
        .eq_ignore_ascii_case("bearer")
        .then(|| token.trim().to_owned())
        .filter(|t| is_code(t))
}

/// Reads the body after `head`: `Content-Length` bytes, at most `max`.
/// None when the request has no length, a chunked body, or too much.
async fn body(tcp: &mut TcpStream, head: &[u8], max: u64) -> anyhow::Result<Option<Vec<u8>>> {
    if header(head, "transfer-encoding").is_some() {
        return Ok(None);
    }
    let Some(len) = header(head, "content-length").and_then(|v| v.parse::<u64>().ok()) else {
        return Ok(None);
    };
    if len > max {
        return Ok(None);
    }
    let end = head
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|p| p + 4)
        .unwrap_or(head.len());
    let mut got = head[end..].to_vec();
    got.truncate(len as usize);
    // Each read may wait `IO_TIMEOUT`, not the whole body: a slow link
    // gets there, a client that stops sending does not hold its place.
    let mut buf = vec![0u8; 64 * 1024];
    while got.len() < len as usize {
        let want = (len as usize - got.len()).min(buf.len());
        let n = tokio::time::timeout(IO_TIMEOUT, tcp.read(&mut buf[..want])).await??;
        anyhow::ensure!(n > 0, "the body ended early");
        got.extend_from_slice(&buf[..n]);
    }
    Ok(Some(got))
}

fn form(b: &[u8]) -> Vec<(String, String)> {
    form_urlencoded::parse(b)
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

fn field<'a>(f: &'a [(String, String)], name: &str) -> Option<&'a str> {
    let mut found = f.iter().filter(|(k, _)| k == name).map(|(_, v)| v.as_str());
    let one = found.next()?;
    found.next().is_none().then_some(one)
}

async fn send(tcp: &mut TcpStream, bytes: &[u8]) -> anyhow::Result<()> {
    tokio::time::timeout(IO_TIMEOUT, tcp.write_all(bytes)).await??;
    Ok(())
}

/// Answers `asked` on `tcp`. `head` is the request head as read (with
/// any body bytes after it); `peer` the connection's address.
pub async fn serve(
    d: Arc<Daemon>,
    head: &[u8],
    asked: Asked,
    peer: IpAddr,
    proven_proxy: bool,
    mut tcp: TcpStream,
) -> anyhow::Result<()> {
    let from = client(head, peer, proven_proxy);
    let app = d.app_origin();
    let reply = match asked {
        Asked::HandoffScript => script(&handoff_script(&app)),
        Asked::PullScript(code) => match d.link_alive(&code) {
            true => script(&pull_script(&app, &code)),
            false if !d.handoff_miss(from) => status(429, "Too Many Requests"),
            false => script(EXPIRED),
        },
        Asked::Pack { code, haves } => {
            return pack(&d, &code, haves, from, tcp).await;
        }
        Asked::Device => match body(&mut tcp, head, MAX_FORM as u64).await? {
            None => oauth_error(400, "invalid_request", "a form body is needed"),
            Some(b) => {
                let f = form(&b);
                let ask = crate::handoff_auth::Ask {
                    folder: field(&f, "folder").unwrap_or("").to_owned(),
                    branch: field(&f, "branch").unwrap_or("").to_owned(),
                    prompt: field(&f, "prompt").map(str::to_owned),
                    github: field(&f, "origin").and_then(crate::projects::github_origin),
                };
                match d.device_start(&ask, from) {
                    Err(e) => oauth_error(429, "slow_down", &format!("{e:#}")),
                    Ok(s) => {
                        let code = format!("{}-{}", &s.user_code[..4], &s.user_code[4..]);
                        let uri = format!("{app}/device");
                        json(
                            200,
                            serde_json::json!({
                                "device_code": s.device_code,
                                "user_code": code,
                                "verification_uri": uri,
                                "verification_uri_complete": format!("{uri}?code={code}"),
                                "expires_in": s.expires_in,
                                "interval": s.interval,
                            }),
                        )
                    }
                }
            }
        },
        Asked::Token => match body(&mut tcp, head, MAX_FORM as u64).await? {
            None => oauth_error(400, "invalid_request", "a form body is needed"),
            Some(b) => {
                let f = form(&b);
                match (field(&f, "grant_type"), field(&f, "device_code")) {
                    (Some("urn:ietf:params:oauth:grant-type:device_code"), Some(code)) => {
                        match d.device_poll(code) {
                            Poll::Token {
                                access_token,
                                expires_in,
                                approval,
                            } => json(
                                200,
                                serde_json::json!({
                                    "access_token": access_token,
                                    "token_type": "Bearer",
                                    "expires_in": expires_in,
                                    // Said back before anything is sent.
                                    "approved_by": d.approver_text(&approval),
                                }),
                            ),
                            Poll::Invalid if !d.handoff_miss(from) => {
                                oauth_error(429, "slow_down", "too many unknown codes")
                            }
                            p => oauth_error(400, p.error().expect("not a token"), ""),
                        }
                    }
                    (Some(_), _) => oauth_error(400, "unsupported_grant_type", ""),
                    _ => oauth_error(400, "invalid_request", "grant_type and device_code"),
                }
            }
        },
        Asked::Upload { offset } => {
            let Some(token) = signed_in(&d, head, from) else {
                return send(
                    &mut tcp,
                    &oauth_error(401, "invalid_token", "sign in again"),
                )
                .await;
            };
            upload(&d, &token, head, offset, tcp).await?;
            return Ok(());
        }
        Asked::Finish => {
            let Some(token) = signed_in(&d, head, from) else {
                return send(
                    &mut tcp,
                    &oauth_error(401, "invalid_token", "sign in again"),
                )
                .await;
            };
            let started = {
                let Ok(_busy) = d.handoff_busy() else {
                    send(&mut tcp, &status(503, "Service Unavailable")).await?;
                    return Ok(());
                };
                d.handoff_finish(&token).await
            };
            match started {
                Ok(s) => return follow(&d, s, tcp).await,
                Err(e) => {
                    let why = crate::handoff_auth::clip(&format!("{e:#}"), 4000, true);
                    let body: String = why.lines().map(|l| format!("error {l}\n")).collect();
                    answer(
                        400,
                        "Bad Request",
                        "text/plain; charset=utf-8",
                        body.as_bytes(),
                    )
                }
            }
        }
    };
    send(&mut tcp, &reply).await?;
    let _ = tcp.shutdown().await;
    Ok(())
}

/// `POST /handoff/finish` once the agent is made: the sandbox's steps as
/// lines of text while it starts, then `ok <url>` or `error <why>` lines
/// (`Daemon::follow_start`). The answer has no length: it ends when the
/// sandbox runs or fails.
async fn follow(
    d: &Arc<Daemon>,
    s: crate::daemon::Starting,
    mut tcp: TcpStream,
) -> anyhow::Result<()> {
    send(
        &mut tcp,
        b"HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nContent-Security-Policy: default-src 'none'; sandbox\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n",
    )
    .await?;
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    let following = tokio::spawn({
        let d = d.clone();
        async move { d.follow_start(s, tx).await }
    });
    while let Some(line) = rx.recv().await {
        if send(&mut tcp, format!("{line}\n").as_bytes())
            .await
            .is_err()
        {
            break;
        }
    }
    drop(rx);
    let _ = following.await;
    let _ = tcp.shutdown().await;
    Ok(())
}

/// The token a request carries, when it is one that may still upload; a
/// request without one counts as a miss.
fn signed_in(d: &Daemon, head: &[u8], from: IpAddr) -> Option<String> {
    let token = bearer(head).filter(|t| d.upload_grant(t).is_some());
    if token.is_none() {
        d.handoff_miss(from);
    }
    token
}

/// The answer to a pack code that is not live: a miss, past too many a 429.
fn gone(d: &Daemon, from: IpAddr) -> Vec<u8> {
    match d.handoff_miss(from) {
        true => answer(
            404,
            "Not Found",
            "text/plain; charset=utf-8",
            b"This link was used already or has expired.\n",
        ),
        false => status(429, "Too Many Requests"),
    }
}

/// `POST /handoff/upload?offset=N`: appends the body to the token's upload
/// when `offset` is where it ends.
async fn upload(
    d: &Arc<Daemon>,
    token: &str,
    head: &[u8],
    offset: u64,
    mut tcp: TcpStream,
) -> anyhow::Result<()> {
    let Ok(_busy) = d.handoff_busy() else {
        return send(&mut tcp, &status(503, "Service Unavailable")).await;
    };
    let file = d.upload_file(token)?;
    let waiting = d.sweep_uploads();
    let have = match offset {
        0 => 0,
        _ => std::fs::metadata(&file).map(|m| m.len()).unwrap_or(0),
    };
    let reply = match body(&mut tcp, head, MAX_PIECE).await? {
        None => oauth_error(
            413,
            "invalid_request",
            "pieces of at most 16 MiB, with a length",
        ),
        Some(_) if offset != have => oauth_error(
            400,
            "invalid_request",
            &format!("expected the bytes from {have}"),
        ),
        Some(b) if offset + b.len() as u64 > crate::daemon::MAX_HANDOFF_UPLOAD => {
            oauth_error(413, "invalid_request", "the work is over 2 GiB")
        }
        Some(b) if waiting + b.len() as u64 > crate::daemon::MAX_HANDOFF_UPLOADS => oauth_error(
            503,
            "temporarily_unavailable",
            "too much work is waiting to be sent: try again later",
        ),
        Some(b) => {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(offset == 0)
                .append(offset != 0)
                .open(&file)?;
            f.write_all(&b)?;
            json(
                200,
                serde_json::json!({ "received": offset + b.len() as u64 }),
            )
        }
    };
    send(&mut tcp, &reply).await
}

/// `GET /handoff/<code>/pack`: the pack, straight from the sandbox's machine.
async fn pack(
    d: &Arc<Daemon>,
    code: &str,
    haves: Vec<String>,
    from: IpAddr,
    mut tcp: TcpStream,
) -> anyhow::Result<()> {
    if !d.link_alive(code) {
        return send(&mut tcp, &gone(d, from)).await;
    }
    let Ok(_busy) = d.handoff_busy() else {
        return send(&mut tcp, &status(503, "Service Unavailable")).await;
    };
    let (size, mut stream, name) = match d.redeem_link(code, haves, from).await {
        Ok(Some(found)) => found,
        Ok(None) => {
            return send(&mut tcp, &gone(d, from)).await;
        }
        Err(e) => {
            let text = format!("Could not pack the work: {e:#}\n");
            return send(
                &mut tcp,
                &answer(
                    502,
                    "Bad Gateway",
                    "text/plain; charset=utf-8",
                    text.as_bytes(),
                ),
            )
            .await;
        }
    };
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {size}\r\nContent-Disposition: attachment; filename=\"{name}\"\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nContent-Security-Policy: default-src 'none'; sandbox\r\nConnection: close\r\n\r\n"
    );
    send(&mut tcp, head.as_bytes()).await?;
    let mut buf = vec![0u8; 256 * 1024];
    let mut sent = 0u64;
    while sent < size {
        let n = tokio::time::timeout(IO_TIMEOUT, stream.read(&mut buf)).await??;
        anyhow::ensure!(n > 0, "the pack ended at {sent} of {size} bytes");
        let n = n.min((size - sent) as usize);
        send(&mut tcp, &buf[..n]).await?;
        sent += n as u64;
    }
    let _ = tcp.shutdown().await;
    Ok(())
}

impl Daemon {
    fn handoff_busy(&self) -> Result<tokio::sync::OwnedSemaphorePermit, ()> {
        self.handoff_slots().try_acquire_owned().map_err(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get(line: &str) -> Option<Asked> {
        asked(format!("{line}\r\nHost: dine\r\n\r\n").as_bytes())
    }

    const CODE: &str = "abcdefghijklmnopqrstuvwxyz234567abcdefghijklmnopqrst";

    #[test]
    fn only_these_paths_exactly_are_handoff_requests() {
        assert_eq!(
            get(&format!("GET /handoff/{CODE} HTTP/1.1")),
            Some(Asked::PullScript(CODE.into()))
        );
        assert_eq!(
            get(&format!(
                "GET /handoff/{CODE}/pack?v=1&have=0123456789abcdef0123456789abcdef01234567 HTTP/1.1"
            )),
            Some(Asked::Pack {
                code: CODE.into(),
                haves: vec!["0123456789abcdef0123456789abcdef01234567".into()]
            })
        );
        assert_eq!(get("GET /handoff HTTP/1.1"), Some(Asked::HandoffScript));
        assert_eq!(get("POST /handoff/device HTTP/1.1"), Some(Asked::Device));
        assert_eq!(get("POST /handoff/token HTTP/1.1"), Some(Asked::Token));
        assert_eq!(
            get("POST /handoff/upload?offset=8 HTTP/1.1"),
            Some(Asked::Upload { offset: 8 })
        );
        assert_eq!(get("POST /handoff/finish HTTP/1.1"), Some(Asked::Finish));
        for other in [
            "GET /ws HTTP/1.1".to_owned(),
            "GET /handoff/ HTTP/1.1".into(),
            "GET /handoff/device HTTP/1.1".into(),
            "POST /handoff HTTP/1.1".into(),
            "GET /handoff/short HTTP/1.1".into(),
            format!("GET /handoff/{CODE}/ HTTP/1.1"),
            format!("GET /handoff/{CODE}/pack/../../ws HTTP/1.1"),
            format!("GET /handoff/{CODE}/../artifacts/x HTTP/1.1"),
            format!("GET /handoff/{} HTTP/1.1", CODE.to_uppercase()),
            "GET /ws/artifacts/x HTTP/1.1".into(),
            "POST /handoff/upload HTTP/1.1".into(),
            "POST /handoff/upload?offset=1&offset=2 HTTP/1.1".into(),
            "GET /handoff HTTP/2".into(),
        ] {
            assert_eq!(get(&other), None, "{other}");
        }
        // A WebSocket upgrade is never one, whatever its path.
        let up = asked(b"GET /handoff HTTP/1.1\r\nUpgrade: websocket\r\n\r\n");
        assert_eq!(up, None);
    }

    #[test]
    fn a_header_is_read_before_a_body_that_is_not_text() {
        let mut h = format!("POST /handoff/upload?offset=0 HTTP/1.1\r\nAuthorization: Bearer {CODE}\r\nContent-Length: 2\r\n\r\n").into_bytes();
        h.extend([0xff, 0xfe]);
        assert_eq!(bearer(&h), Some(CODE.into()));
    }

    #[test]
    fn anything_else_through_the_route_without_sign_in_is_refused() {
        let ws =
            "GET /ws HTTP/1.1\r\nUpgrade: websocket\r\nX-Auth-Request-Email: alice@example.com\r\n";
        assert!(!refused_elsewhere(format!("{ws}\r\n").as_bytes()));
        assert!(refused_elsewhere(
            format!("{ws}X-Dine-Public: 1\r\n\r\n").as_bytes()
        ));
        assert!(refused_elsewhere(
            format!("{ws}x-dine-public:\r\n\r\n").as_bytes()
        ));
        assert!(refused_elsewhere(
            format!("{ws}X-Dine-Public: 1\r\nX-Dine-Public: 2\r\n\r\n").as_bytes()
        ));
        for path in [
            "/handoff",
            "/handoff/device",
            "/handoff/x/artifacts/y",
            "/ws%2fartifacts",
        ] {
            let h = format!("GET {path} HTTP/1.1\r\nUpgrade: websocket\r\n\r\n");
            assert!(refused_elsewhere(h.as_bytes()), "{path}");
        }
        assert!(!refused_elsewhere(
            b"GET /ws/artifacts/0123/a.png HTTP/1.1\r\n\r\n"
        ));
    }

    #[test]
    fn a_bearer_token_is_one_code_and_nothing_else() {
        let h = |v: &str| format!("POST /handoff/finish HTTP/1.1\r\nAuthorization: {v}\r\n\r\n");
        assert_eq!(
            bearer(h(&format!("Bearer {CODE}")).as_bytes()),
            Some(CODE.into())
        );
        assert_eq!(
            bearer(h(&format!("bearer {CODE}")).as_bytes()),
            Some(CODE.into())
        );
        assert_eq!(bearer(h("Bearer x").as_bytes()), None);
        assert_eq!(bearer(h(&format!("Basic {CODE}")).as_bytes()), None);
    }

    #[test]
    fn the_scripts_name_the_app_and_the_code_and_parse() {
        let pull = pull_script("https://dine.example.org", CODE);
        assert!(pull.contains(&format!("https://dine.example.org/handoff/{CODE}/pack")));
        for p in ["@APP@", "@CODE@", "@HAVES@"] {
            assert!(!pull.contains(p), "{p} is filled");
        }
        let handoff = handoff_script("https://dine.example.org");
        assert!(handoff.contains("app=https://dine.example.org\n"));
        assert!(!handoff.contains("@SNAPSHOT@") && !handoff.contains("@APP@"));
    }

    /// The address the handoff line asks a remote at over HTTPS: an SSH
    /// remote's host and path, and none for what HTTPS cannot reach.
    #[test]
    fn the_handoff_line_asks_ssh_remotes_over_https() {
        let script = handoff_script("https://dine.example.org");
        let funcs = script
            .strip_suffix("main \"$@\"\n")
            .expect("ends with main");
        let ask = |remote: &str| {
            let o = std::process::Command::new("sh")
                .args(["-c", &format!("{funcs}\nhttps_remote \"$1\""), "sh", remote])
                .output()
                .unwrap();
            o.status
                .success()
                .then(|| String::from_utf8(o.stdout).unwrap().trim().to_owned())
        };
        let https = Some("https://example.org/alice/shop.git".to_owned());
        assert_eq!(ask("git@example.org:alice/shop.git"), https);
        assert_eq!(ask("example.org:alice/shop.git"), https);
        assert_eq!(ask("ssh://git@example.org/alice/shop.git"), https);
        assert_eq!(ask("https://example.org/alice/shop.git"), https);
        // A port says nothing of where HTTPS is; the rest are not remote.
        assert_eq!(ask("ssh://git@example.org:2222/alice/shop.git"), None);
        assert_eq!(ask("http://example.org/alice/shop.git"), None);
        assert_eq!(ask("/srv/git/shop.git"), None);
        assert_eq!(ask("file:///srv/git/shop.git"), None);
        assert_eq!(ask("git@example.org:-oProxyCommand=x"), None);
        assert_eq!(ask(""), None);
    }

    /// Every script a person's computer runs parses in each shell named in
    /// `DINE_TEST_SHELLS` (colon separated; `sh` when unset). CI names the
    /// `sh` of macOS (bash 3.2.57, a pinned prebuilt from scripts/macos-sh.sh) and dash:
    /// bash 3.2 cannot parse a `case` pattern without its leading `(`
    /// inside `$(...)`, which newer shells accept.
    #[test]
    fn every_shipped_script_parses_in_the_shells_people_have() {
        let app = "https://dine.example.org";
        let shipped = |name: &str| {
            std::fs::read_to_string(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../scripts")
                    .join(name),
            )
            .unwrap()
        };
        let scripts = [
            ("the resume line", pull_script(app, CODE)),
            ("the handoff line", handoff_script(app)),
            ("the expired line", EXPIRED.to_owned()),
            ("a pack", work_pack::resume_script()),
            ("the snapshot", work_pack::SNAPSHOT.to_owned()),
            ("the haves", work_pack::HAVES.to_owned()),
            ("install.sh", shipped("install.sh.in")),
            ("macos-verify.sh", shipped("macos-verify.sh")),
        ];
        let shells = std::env::var("DINE_TEST_SHELLS").unwrap_or_else(|_| "sh".into());
        let dir = std::env::temp_dir().join(format!("dine-shells-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut failed = vec![];
        for (name, body) in &scripts {
            let f = dir.join("script");
            std::fs::write(&f, body).unwrap();
            for shell in shells.split(':').filter(|s| !s.is_empty()) {
                let o = std::process::Command::new(shell)
                    .arg("-n")
                    .arg(&f)
                    .output()
                    .unwrap_or_else(|e| panic!("{shell}: {e}"));
                if !o.status.success() {
                    failed.push(format!(
                        "{name} in {shell}: {}",
                        String::from_utf8_lossy(&o.stderr).trim()
                    ));
                }
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert!(failed.is_empty(), "{}", failed.join("\n"));
    }

    #[test]
    fn the_client_is_the_address_the_proxy_names() {
        let peer: IpAddr = "192.0.2.10".parse().unwrap();
        let h = b"GET /handoff HTTP/1.1\r\nX-Real-Ip: 198.51.100.4\r\n\r\n";
        assert_eq!(
            client(h, peer, true),
            "198.51.100.4".parse::<IpAddr>().unwrap()
        );
        assert_eq!(client(b"GET /handoff HTTP/1.1\r\n\r\n", peer, true), peer);
        // Before the proxy has proven itself, anyone could send the header.
        assert_eq!(client(h, peer, false), peer);
        // One client holds a whole IPv6 /64.
        let h6 = b"GET /handoff HTTP/1.1\r\nX-Real-Ip: 2001:db8:1:2:aaaa::1\r\n\r\n";
        assert_eq!(
            client(h6, peer, true),
            "2001:db8:1:2::".parse::<IpAddr>().unwrap()
        );
    }
}
