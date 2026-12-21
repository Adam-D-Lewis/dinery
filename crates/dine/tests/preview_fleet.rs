//! A preview of a sandbox on another machine of the fleet, through the
//! machine the HTTPS proxy reaches: two real dineds, the control plane in
//! LAN-open mode with the preview listener, the worker with only the
//! preview domain. The worker opens no port; its previews travel over the
//! fleet.

use crate::common;
use common::echo_port;
use common::fleet::{Fleet, fleet_lan_open};
use common::ws::WebWatch;
use dine_proto::profile::{ProfileChange, Role};
use dine_proto::{Request, Response};
use http_body_util::{BodyExt, Empty};
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use std::net::SocketAddr;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const DOMAIN: &str = "preview.example.net";

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// One request to the preview listener, as the HTTPS proxy sends it.
async fn get(
    listen: SocketAddr,
    host: &str,
    path: &str,
    cookie: Option<&str>,
) -> (u16, Vec<String>, String) {
    let (status, set, _, body) = get_as(listen, host, path, cookie, &[]).await;
    (status, set, body)
}

/// What a browser sends when it loads a page in a tab.
const PAGE_LOAD: &[(&str, &str)] = &[
    ("sec-fetch-mode", "navigate"),
    ("sec-fetch-dest", "document"),
    ("sec-fetch-site", "none"),
];

/// `get` with more headers, and the answer's `Location`.
async fn get_as(
    listen: SocketAddr,
    host: &str,
    path: &str,
    cookie: Option<&str>,
    headers: &[(&str, &str)],
) -> (u16, Vec<String>, Option<String>, String) {
    let tcp = TcpStream::connect(listen).await.unwrap();
    let (mut send, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tcp))
        .await
        .unwrap();
    tokio::spawn(conn);
    let mut b = hyper::Request::get(path).header("host", host);
    if let Some(c) = cookie {
        b = b.header("cookie", c);
    }
    for (n, v) in headers {
        b = b.header(*n, *v);
    }
    let r = send
        .send_request(b.body(Empty::<Bytes>::new()).unwrap())
        .await
        .unwrap();
    let status = r.status().as_u16();
    let set = r
        .headers()
        .get_all("set-cookie")
        .iter()
        .map(|v| v.to_str().unwrap().to_owned())
        .collect();
    let location = r
        .headers()
        .get("location")
        .map(|v| v.to_str().unwrap().to_owned());
    let body = r.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        set,
        location,
        String::from_utf8_lossy(&body).into_owned(),
    )
}

/// The control plane serving the web app and the preview listener, the
/// worker with only the preview domain; and the listener's address.
fn two_machines() -> (Fleet, SocketAddr) {
    let listen: SocketAddr = format!("127.0.0.1:{}", free_port()).parse().unwrap();
    let guest = common::guest_bin().display().to_string();
    let f = fleet_lan_open(
        vec![
            ("DINE_PREVIEW_DOMAIN".into(), DOMAIN.into()),
            ("DINE_PREVIEW_LISTEN".into(), listen.to_string()),
            ("DINE_PREVIEW_PROXY".into(), "127.0.0.1".into()),
            // Only the proxy's machine knows the web app.
            ("DINE_APP_URL".into(), "https://dine.example.com/".into()),
        ],
        vec![
            ("DINE_PREVIEW_DOMAIN".into(), DOMAIN.into()),
            ("DINE_TEST_GUEST".into(), guest),
        ],
    );
    f.cp.d.list_owner(ALICE);
    (f, listen)
}

#[tokio::test]
async fn a_preview_of_a_sandbox_on_another_machine_opens_through_the_proxys_machine() {
    let (f, listen) = two_machines();
    let agent = f
        .worker
        .d
        .new_agent(&["--agent", common::SHELL, "--no-creds", "--net", "open"]);
    f.worker.wait_running(&agent).await;
    // Port 3000 in the worker's sandbox is this test's stand-in server.
    let port = echo_port::serve().await;
    std::fs::write(f.worker.msb.join("port-3000"), port.port().to_string()).unwrap();

    // The plain address, typed in a browser, before the control plane knows
    // where the sandbox runs: sign in through the web app.
    let host = format!("3000-{}.{DOMAIN}", agent.workspace.as_str());
    let sign_in = format!("https://dine.example.com/preview-auth?host={host}&path=%2Fdocs%3Fx%3D1");
    let (status, _, to, _) = get_as(listen, &host, "/docs?x=1", None, PAGE_LOAD).await;
    assert_eq!((status, to.as_deref()), (303, Some(&*sign_in)));
    // A script or an API call is refused, never sent to sign in.
    let (status, _, to, _) =
        get_as(listen, &host, "/api", None, &[("sec-fetch-mode", "cors")]).await;
    assert_eq!((status, to), (401, None));

    // The app asks the worker for a link, through the control plane's gateway.
    let worker = f.keys[1].to_string();
    let ask = Request::LanPreview {
        workspace: agent.workspace.clone(),
        port: 3000,
    };
    let url =
        match common::ws::request_on(f.cp.d.lan_addr(), Some(ALICE), Some(&worker), ask.clone())
            .await
        {
            Response::LanPreview { url } => url,
            other => panic!("{other:?}\n{}\n{}", f.cp.d.log(), f.worker.d.log()),
        };
    let path = url
        .strip_prefix(&format!("https://{host}"))
        .unwrap_or_else(|| panic!("{url}"))
        .to_owned();
    assert!(path.starts_with("/__dine/open?t="), "{url}");

    // Without the cookie the worker refuses, through the control plane.
    let (status, _, _) = get(listen, &host, "/", None).await;
    assert_eq!(status, 401);
    // A page load: the worker knows no web app, the control plane sends it to sign in.
    let (status, _, to, _) = get_as(listen, &host, "/docs?x=1", None, PAGE_LOAD).await;
    assert_eq!(
        (status, to.as_deref()),
        (303, Some(&*sign_in)),
        "{}",
        f.worker.d.log()
    );

    // The app sends the browser to the link, going on to the page it asked for.
    let back = format!("{path}&next=%2Fdocs%3Fx%3D1");
    let (status, set, to, _) = get_as(listen, &host, &back, None, PAGE_LOAD).await;
    assert_eq!(status, 303, "{}\n{}", f.cp.d.log(), f.worker.d.log());
    assert_eq!(to.as_deref(), Some("/docs?x=1"));
    let session = set[0].split(';').next().unwrap().to_owned();
    assert!(session.starts_with("__Host-dine_preview="), "{set:?}");

    let (status, set, seen) =
        get(listen, &host, "/", Some(&format!("theme=dark; {session}"))).await;
    assert_eq!(status, 200, "{seen}\n{}", f.worker.d.log());
    assert!(seen.contains("host: localhost:3000\n"), "{seen}");
    assert!(seen.contains("cookie: theme=dark\n"), "{seen}");
    assert!(!seen.contains("dine_preview"), "{seen}");
    assert_eq!(set, ["sid=1; Path=/"]);

    // A replayed link opens nothing.
    let (status, _, _) = get(listen, &host, &path, None).await;
    assert_eq!(status, 403);

    // Hot reload: a WebSocket through both machines.
    let mut tcp = TcpStream::connect(listen).await.unwrap();
    let hello = format!(
        "GET /hmr HTTP/1.1\r\nhost: {host}\r\norigin: https://{host}\r\ncookie: {session}\r\nconnection: upgrade\r\nupgrade: websocket\r\nsec-websocket-version: 13\r\nsec-websocket-key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
    );
    tcp.write_all(hello.as_bytes()).await.unwrap();
    let mut got = Vec::new();
    let mut b = [0u8; 1024];
    while !got.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = tcp.read(&mut b).await.unwrap();
        assert!(n > 0, "closed: {:?}", String::from_utf8_lossy(&got));
        got.extend_from_slice(&b[..n]);
    }
    assert!(
        got.starts_with(b"HTTP/1.1 101"),
        "{}",
        String::from_utf8_lossy(&got)
    );
    tcp.write_all(b"hot reload").await.unwrap();
    let mut echo = [0u8; 10];
    tokio::time::timeout(Duration::from_secs(10), tcp.read_exact(&mut echo))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&echo, b"hot reload");

    // The worker keeps the audit line: its sandbox, its log.
    let audit = f
        .worker
        .d
        .request(Request::SandboxAudit {
            workspace: agent.workspace.clone(),
        })
        .await;
    assert!(format!("{audit:?}").contains("port 3000"), "{audit:?}");
}

const ALICE: &str = "alice@example.com";
const BOB: &str = "bob@example.com";

/// What the worker's watch, through the control plane's gateway, shows
/// `who` of `workspace` once it serves port 3000: the machine's preview
/// path (the first event's) and whether the sandbox is listed.
async fn worker_shows(f: &Fleet, who: &str, workspace: &str) -> (serde_json::Value, bool) {
    let worker = f.keys[1].to_string();
    let mut w = WebWatch::open_on(f.cp.d.lan_addr(), who, Some(&worker), false).await;
    let mut previews = serde_json::Value::Null;
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while std::time::Instant::now() < deadline {
        let Some(e) = w.next(Duration::from_secs(5)).await else {
            continue;
        };
        if e["event"] != "workspaces" {
            continue;
        }
        if previews.is_null() {
            previews = e["previews"].clone();
        }
        let listed = e["workspaces"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["id"] == workspace);
        match listed {
            Some(x) if x["ports"].as_array().unwrap().contains(&3000.into()) => {
                return (previews, true);
            }
            // Listed, but its port is not seen yet.
            Some(_) => {}
            None if !previews.is_null() => return (previews, false),
            None => {}
        }
    }
    panic!("the worker's watch never settled\n{}", f.worker.d.log());
}

/// The fleet owner, signed in to the web app on the control plane, opens
/// the plain address of a port in a sandbox the worker's owner started
/// from the CLI: every step the web app's /preview-auth page takes, as
/// that person through the control plane's gateway. A member, who does
/// not see that sandbox in the app, cannot open it either.
/// A person the control plane has just added is let in on a worker at
/// once, though the fleet's list of people has yet to reach it.
#[tokio::test]
async fn a_person_just_added_is_let_in_on_a_worker_at_once() {
    let (f, _) = two_machines();
    let cp = f.cp.d.lan_addr();
    let worker = f.keys[1].to_string();
    let me = common::ws::request_as(cp, ALICE, Request::Me).await;
    assert!(matches!(me, Response::Me { .. }), "{me:?}");
    let add = Request::ProfileUpdate {
        change: ProfileChange::SetUser {
            email: BOB.into(),
            role: Role::Member,
        },
    };
    let r = common::ws::request_as(cp, ALICE, add).await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    for who in [ALICE, BOB] {
        let r = common::ws::request_on(cp, Some(who), Some(&worker), Request::List).await;
        assert!(
            matches!(r, Response::Workspaces { .. }),
            "{who}: {r:?}\n{}",
            f.worker.d.log()
        );
    }
}

#[tokio::test]
async fn the_signed_in_owner_opens_a_cli_started_sandbox_on_the_worker_by_its_plain_address() {
    let (f, listen) = two_machines();
    let cp = f.cp.d.lan_addr();
    let worker = f.keys[1].to_string();
    // The first person the sign-in proxy names is the fleet's owner.
    let me = common::ws::request_as(cp, ALICE, Request::Me).await;
    assert!(matches!(me, Response::Me { .. }), "{me:?}");
    let add = Request::ProfileUpdate {
        change: ProfileChange::SetUser {
            email: BOB.into(),
            role: Role::Member,
        },
    };
    let r = common::ws::request_as(cp, ALICE, add).await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");

    // `dine new` at the worker: the owner at its socket, no person recorded.
    let agent = f
        .worker
        .d
        .new_agent(&["--agent", common::SHELL, "--no-creds", "--net", "open"]);
    f.worker.wait_running(&agent).await;
    let port = echo_port::serve().await;
    std::fs::write(f.worker.msb.join("port-3000"), port.port().to_string()).unwrap();
    std::fs::write(f.worker.guest(&agent).join("ports"), "[3000]").unwrap();
    let ws = agent.workspace.as_str();
    let host = format!("3000-{ws}.{DOMAIN}");

    // The plain address, typed: the control plane sends the browser to sign in.
    let (status, _, to, _) = get_as(listen, &host, "/", None, PAGE_LOAD).await;
    assert_eq!(status, 303);
    assert!(
        to.unwrap()
            .starts_with("https://dine.example.com/preview-auth?")
    );

    // The page learns the fleet's machines, then each lists what alice sees.
    match common::ws::request_as(cp, ALICE, Request::Fleet).await {
        Response::Fleet { machines, .. } => {
            assert!(machines.iter().any(|m| m.id == worker), "{machines:?}")
        }
        other => panic!("{other:?}"),
    }
    let (previews, listed) = worker_shows(&f, ALICE, ws).await;
    assert_eq!(
        previews,
        serde_json::json!({"path": "domain", "domain": DOMAIN})
    );
    assert!(listed, "the owner's agents list shows the worker's sandbox");

    // On the tap: a one-time link from the worker, through the control plane.
    let ask = Request::LanPreview {
        workspace: agent.workspace.clone(),
        port: 3000,
    };
    let url = match common::ws::request_on(cp, Some(ALICE), Some(&worker), ask.clone()).await {
        Response::LanPreview { url } => url,
        other => panic!("{other:?}\n{}\n{}", f.cp.d.log(), f.worker.d.log()),
    };
    let path = url
        .strip_prefix(&format!("https://{host}"))
        .unwrap_or_else(|| panic!("{url}"));
    let (status, set, to, _) = get_as(listen, &host, path, None, PAGE_LOAD).await;
    assert_eq!(
        (status, to.as_deref()),
        (303, Some("/")),
        "{}",
        f.worker.d.log()
    );
    let session = set[0].split(';').next().unwrap().to_owned();
    let (status, _, seen) = get(listen, &host, "/", Some(&session)).await;
    assert_eq!(status, 200, "{seen}\n{}", f.worker.d.log());
    assert!(seen.contains("host: localhost:3000\n"), "{seen}");

    // A member sees no such sandbox in the app, and gets no link to it.
    let (_, listed) = worker_shows(&f, BOB, ws).await;
    assert!(!listed, "a member is shown the owner's CLI sandbox");
    let r = common::ws::request_on(cp, Some(BOB), Some(&worker), ask).await;
    assert!(matches!(r, Response::Error { .. }), "{r:?}");
}
