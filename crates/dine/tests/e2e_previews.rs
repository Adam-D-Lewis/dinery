//! Ports served inside a sandbox, reached through dined's tunnel.

use crate::common;
use common::{Dine, SHELL};
use dine::client::Client;
use dine::net::{self, CLIENT_ALPN, PREVIEW_ALPN};
use dine::wire::{read_frame, write_frame};
use dine_proto::ports::{PortInfo, PortKind};
use dine_proto::{Event, Request, Response, WorkspaceId};
use iroh::SecretKey;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const SERVER: &str = "sh -c 'mkdir -p /tmp/site && echo preview-works > /tmp/site/index.html && cd /tmp/site && python3 -m http.server 8000'";

async fn wait_port(d: &Dine, ws: &WorkspaceId, port: u16) {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let w = d
            .workspaces()
            .await
            .into_iter()
            .find(|w| &w.id == ws)
            .unwrap();
        if w.ports.contains(&port) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "port {port} never listed: {:?}",
            w.ports
        );
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

/// One HTTP request over a tunnel stream. The response is read to EOF.
async fn http_get(mut c: Client, ws: &WorkspaceId, port: u16) -> anyhow::Result<String> {
    let req = Request::Tunnel {
        workspace: ws.clone(),
        port,
    };
    let s = c.raw(&req).await?;
    s.write_all(b"GET / HTTP/1.0\r\nHost: localhost\r\n\r\n")
        .await?;
    let mut out = String::new();
    s.read_to_string(&mut out).await?;
    Ok(out)
}

#[tokio::test]
#[ignore = "boots real sandboxes: run scripts/e2e.sh"]
async fn a_sandbox_port_is_listed_and_reachable_through_the_tunnel() {
    let d = Dine::start();
    let agent = d.new_agent(&["--agent", SERVER]);
    d.wait_started(&agent).await;
    wait_port(&d, &agent.workspace, 8000).await;
    let body = http_get(d.client().await, &agent.workspace, 8000)
        .await
        .unwrap();
    assert!(body.starts_with("HTTP/1.0 200"), "{body}");
    assert!(body.contains("preview-works"), "{body}");
}

#[tokio::test]
#[ignore = "boots real sandboxes: run scripts/e2e.sh"]
async fn a_preview_key_reaches_only_its_port_and_only_until_it_expires() {
    let d = Dine::start();
    let agent = d.new_agent(&["--agent", SERVER]);
    d.wait_started(&agent).await;
    wait_port(&d, &agent.workspace, 8000).await;
    let m = d.machine().await;

    let preview = SecretKey::generate();
    let grant = Request::GrantPreview {
        workspace: agent.workspace.clone(),
        port: 8000,
        key: preview.public().to_string(),
        ttl_secs: Some(4),
    };
    assert!(matches!(
        d.client().await.request(&grant).await.unwrap(),
        Response::Granted { .. }
    ));

    let ep = net::client_endpoint(preview).await.unwrap();
    let conn = net::connect(&ep, &m, PREVIEW_ALPN).await.unwrap();
    let client = || async { Client::from_stream(net::open_stream(&conn).await.unwrap()) };

    let body = http_get(client().await, &agent.workspace, 8000)
        .await
        .unwrap();
    assert!(body.contains("preview-works"), "{body}");
    assert!(
        http_get(client().await, &agent.workspace, 8001)
            .await
            .is_err(),
        "another port is refused"
    );
    let list = client().await.request(&Request::List).await.unwrap();
    assert!(
        matches!(list, Response::Error { .. }),
        "a preview key cannot list agents: {list:?}"
    );

    tokio::time::sleep(Duration::from_secs(5)).await;
    assert!(
        http_get(client().await, &agent.workspace, 8000)
            .await
            .is_err(),
        "the grant expired"
    );

    let stranger = net::client_endpoint(SecretKey::generate()).await.unwrap();
    let refused = match net::connect(&stranger, &m, PREVIEW_ALPN).await {
        Err(_) => true,
        // dined may close a refused connection before or after it opens a stream.
        Ok(c) => match net::open_stream(&c).await {
            Err(_) => true,
            Ok(s) => http_get(Client::from_stream(s), &agent.workspace, 8000)
                .await
                .is_err(),
        },
    };
    assert!(refused, "a key without a grant gets nothing");
}

#[tokio::test]
#[ignore = "boots real sandboxes: run scripts/e2e.sh"]
async fn dine_open_forwards_a_local_port_to_the_sandbox() {
    if !loopback_works().await {
        eprintln!(
            "skipped: this host intercepts loopback TCP, so a local listener cannot be reached"
        );
        return;
    }
    let d = Dine::start();
    let agent = d.new_agent(&["--agent", SERVER]);
    d.wait_started(&agent).await;
    wait_port(&d, &agent.workspace, 8000).await;
    let mut child = tokio::process::Command::new(common::BIN)
        .args(["open", agent.workspace.as_str(), "--no-browser"])
        .env("DINE_HOME", &d.home)
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut line = String::new();
    let mut out = tokio::io::BufReader::new(child.stdout.take().unwrap());
    tokio::io::AsyncBufReadExt::read_line(&mut out, &mut line)
        .await
        .unwrap();
    let rest = line.split("http://").nth(1).unwrap();
    let (addr, link) = rest.split_at(rest.find('/').unwrap());
    let link = link.split_whitespace().next().unwrap();
    let ask = |path: &str, cookie: &str| {
        let head = format!("GET {path} HTTP/1.0\r\nHost: {addr}\r\n{cookie}\r\n");
        async move {
            let mut tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
            tcp.write_all(head.as_bytes()).await.unwrap();
            let mut body = String::new();
            tcp.read_to_string(&mut body).await.unwrap();
            body
        }
    };
    // The one-time link sets the cookie the page then needs.
    let opened = ask(link, "").await;
    let cookie = opened
        .lines()
        .find_map(|l| l.strip_prefix("set-cookie: "))
        .and_then(|c| c.split(';').next())
        .unwrap_or_else(|| panic!("{opened}"))
        .to_owned();
    let body = ask("/", &format!("Cookie: {cookie}\r\n")).await;
    assert!(body.contains("preview-works"), "{body}");
}

async fn loopback_works() -> bool {
    let Ok(l) = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await else {
        return false;
    };
    let addr = l.local_addr().unwrap();
    let accept = tokio::spawn(async move { l.accept().await.is_ok() });
    let _c = tokio::net::TcpStream::connect(addr).await;
    matches!(
        tokio::time::timeout(Duration::from_secs(1), accept).await,
        Ok(Ok(true))
    )
}

#[tokio::test]
#[ignore = "boots real sandboxes: run scripts/e2e.sh"]
async fn revoking_a_device_ends_the_previews_it_granted() {
    let d = Dine::start();
    let agent = d.new_agent(&["--agent", SERVER]);
    d.wait_started(&agent).await;
    wait_port(&d, &agent.workspace, 8000).await;
    let m = d.machine().await;

    // An added phone grants a preview key.
    let phone = SecretKey::generate();
    d.add_device(&phone, "phone");
    let phone_ep = net::client_endpoint(phone.clone()).await.unwrap();
    let cc = net::connect(&phone_ep, &m, CLIENT_ALPN).await.unwrap();
    let preview = SecretKey::generate();
    let grant = Request::GrantPreview {
        workspace: agent.workspace.clone(),
        port: 8000,
        key: preview.public().to_string(),
        ttl_secs: None,
    };
    assert!(matches!(
        Client::from_stream(net::open_stream(&cc).await.unwrap())
            .request(&grant)
            .await
            .unwrap(),
        Response::Granted { .. }
    ));

    let ep = net::client_endpoint(preview).await.unwrap();
    let conn = net::connect(&ep, &m, PREVIEW_ALPN).await.unwrap();
    let body = http_get(
        Client::from_stream(net::open_stream(&conn).await.unwrap()),
        &agent.workspace,
        8000,
    )
    .await
    .unwrap();
    assert!(body.contains("preview-works"));

    assert_eq!(
        d.client()
            .await
            .request(&Request::Revoke {
                id: phone.public().to_string()
            })
            .await
            .unwrap(),
        Response::Ok
    );
    let after = match net::open_stream(&conn).await {
        Err(_) => true,
        Ok(s) => http_get(Client::from_stream(s), &agent.workspace, 8000)
            .await
            .is_err(),
    };
    assert!(after, "the open preview connection is closed");
    let refused = match net::connect(&ep, &m, PREVIEW_ALPN).await {
        Err(_) => true,
        // dined may close a refused connection before or after it opens a stream.
        Ok(c) => match net::open_stream(&c).await {
            Err(_) => true,
            Ok(s) => http_get(Client::from_stream(s), &agent.workspace, 8000)
                .await
                .is_err(),
        },
    };
    assert!(refused, "the preview key cannot reconnect");
}

/// One HTTP/1.0 request over plain TCP, read to EOF.
async fn tcp_get(addr: &str, path: &str, cookie: Option<&str>) -> String {
    let mut tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
    let cookie = cookie
        .map(|c| format!("Cookie: {c}\r\n"))
        .unwrap_or_default();
    tcp.write_all(format!("GET {path} HTTP/1.0\r\nHost: {addr}\r\n{cookie}\r\n").as_bytes())
        .await
        .unwrap();
    let mut out = String::new();
    tcp.read_to_string(&mut out).await.unwrap();
    out
}

#[tokio::test]
#[ignore = "boots real sandboxes: run scripts/e2e.sh"]
async fn a_lan_link_opens_one_port_for_a_browser_on_the_same_network() {
    let d = Dine::start();
    let agent = d.new_agent(&["--agent", SERVER]);
    d.wait_started(&agent).await;
    wait_port(&d, &agent.workspace, 8000).await;
    let link = || async {
        let req = Request::LanPreview {
            workspace: agent.workspace.clone(),
            port: 8000,
        };
        match d.request(req).await {
            Response::LanPreview { url } => url,
            other => panic!("{other:?}\n{}", d.log()),
        }
    };
    let first = link().await;
    let rest = first.strip_prefix("http://").unwrap();
    let (addr, path) = rest.split_once('/').unwrap();
    let ip: std::net::Ipv4Addr = addr.rsplit_once(':').unwrap().0.parse().unwrap();
    assert!(ip.is_private(), "listens on a private address only: {ip}");
    assert!(path.starts_with("__dine/lan?t="), "{first}");
    let second = link().await;
    assert!(
        second.contains(addr),
        "the port keeps its listener: {second}"
    );
    assert_ne!(first, second, "each link has its own token");

    if !loopback_works().await {
        eprintln!(
            "skipped the browser half: this host intercepts TCP, so its own listener cannot be reached"
        );
        return;
    }
    let refused = tcp_get(addr, "/", None).await;
    assert!(refused.starts_with("HTTP/1.1 403"), "{refused}");
    let opened = tcp_get(addr, &format!("/{path}"), None).await;
    assert!(opened.starts_with("HTTP/1.1 302"), "{opened}");
    let cookie = opened
        .lines()
        .find_map(|l| l.strip_prefix("set-cookie: "))
        .and_then(|c| c.split(';').next())
        .unwrap();
    let page = tcp_get(addr, "/", Some(cookie)).await;
    assert!(page.contains("preview-works"), "{page}");
    let reused = tcp_get(addr, &format!("/{path}"), None).await;
    assert!(
        reused.starts_with("HTTP/1.1 403"),
        "a link works once: {reused}"
    );
}

/// Reads the Watch stream until the workspace's port info satisfies
/// `pred`, and returns it.
async fn watch_ports(
    s: &mut tokio::net::UnixStream,
    ws: &WorkspaceId,
    what: &str,
    within: Duration,
    pred: impl Fn(&[PortInfo]) -> bool,
) -> Vec<PortInfo> {
    let deadline = Instant::now() + within;
    let mut last = vec![];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let ev: Event = tokio::time::timeout(left, read_frame(s))
            .await
            .unwrap_or_else(|_| panic!("never saw {what}; last port info {last:?}"))
            .unwrap();
        let Event::Workspaces { workspaces, .. } = ev else {
            continue;
        };
        if let Some(w) = workspaces.iter().find(|w| &w.id == ws) {
            last = w.port_info.clone();
            if pred(&last) {
                return last;
            }
        }
    }
}

fn find(info: &[PortInfo], port: u16) -> Option<&PortInfo> {
    info.iter().find(|i| i.port == port)
}

/// A TCP echo server, written out line by line through the shell agent.
const ECHO_PY: &[&str] = &[
    "import socket, threading",
    "s = socket.socket()",
    "s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)",
    "s.bind((\"0.0.0.0\", 7000))",
    "s.listen()",
    "def serve(c):",
    "    while True:",
    "        d = c.recv(4096)",
    "        if not d: break",
    "        c.sendall(d)",
    "    c.close()",
    "while True:",
    "    c, _ = s.accept()",
    "    threading.Thread(target=serve, args=(c,), daemon=True).start()",
];

#[tokio::test]
#[ignore = "boots real sandboxes: run scripts/e2e.sh"]
async fn each_port_is_listed_with_its_page_title_and_a_new_title_follows() {
    let d = Dine::start();
    let agent = d.new_agent(&["--agent", SHELL]);
    d.wait_started(&agent).await;
    let mut t = d.attach(&agent).await;
    t.until("ready").await;
    t.run("mkdir -p /tmp/site && printf '<html><head><title>Checkout &amp;\\n preview</title></head></html>' > /tmp/site/index.html").await;
    t.run("(cd /tmp/site && nohup python3 -m http.server 8000 >/dev/null 2>&1 &)")
        .await;
    let script: Vec<String> = ECHO_PY.iter().map(|l| format!("'{l}'")).collect();
    t.run(&format!(
        "printf '%s\\n' {} > /tmp/echo.py",
        script.join(" ")
    ))
    .await;
    t.run("(nohup python3 /tmp/echo.py >/dev/null 2>&1 &)")
        .await;

    let mut s = tokio::net::UnixStream::connect(d.home.join("dined.sock"))
        .await
        .unwrap();
    write_frame(&mut s, &Request::Watch { usage: false })
        .await
        .unwrap();
    let ok: Response = read_frame(&mut s).await.unwrap();
    assert!(matches!(ok, Response::Ok), "{ok:?}");

    let info = watch_ports(
        &mut s,
        &agent.workspace,
        "the page title and the echo port",
        Duration::from_secs(60),
        |i| find(i, 8000).is_some_and(|p| p.title.is_some()) && find(i, 7000).is_some(),
    )
    .await;
    let page = find(&info, 8000).unwrap();
    assert_eq!(page.kind, PortKind::Http);
    assert_eq!(page.title.as_deref(), Some("Checkout & preview"));
    let echo = find(&info, 7000).unwrap();
    assert_eq!(echo.kind, PortKind::Other, "{echo:?}");
    assert_eq!(echo.title, None);

    t.run("printf '<title>Order placed</title>' > /tmp/site/index.html.new && mv /tmp/site/index.html.new /tmp/site/index.html").await;
    let changed = Instant::now();
    watch_ports(
        &mut s,
        &agent.workspace,
        "the new title",
        Duration::from_secs(35),
        |i| find(i, 8000).is_some_and(|p| p.title.as_deref() == Some("Order placed")),
    )
    .await;
    eprintln!("the new title showed after {:?}", changed.elapsed());
}
