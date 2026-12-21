//! `dine open`: a 127.0.0.1 port into a sandbox port, open to whoever
//! holds its one-time link (the browser `dine open` starts), never to
//! another local user who finds the port.

use crate::common;
use common::echo_port;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Sends `head` to `addr` and returns the whole answer.
async fn http(addr: &str, head: String) -> String {
    let mut tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
    tcp.write_all(head.as_bytes()).await.unwrap();
    let mut out = Vec::new();
    let _ = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        tcp.read_to_end(&mut out),
    )
    .await;
    String::from_utf8_lossy(&out).into_owned()
}

#[tokio::test]
async fn a_connection_without_the_link_cookie_never_reaches_the_sandbox() {
    let w = common::fake::World::start_with(vec![(
        "DINE_TEST_GUEST".into(),
        common::guest_bin().display().to_string(),
    )]);
    let agent = w.d.new_agent(&["--agent", common::SHELL, "--no-creds"]);
    w.wait_running(&agent).await;
    let port = echo_port::serve().await;
    std::fs::write(w.msb.join("port-3000"), port.port().to_string()).unwrap();

    let mut open = Command::new(common::BIN)
        .args(["open", agent.workspace.as_str(), "3000", "--no-browser"])
        .env("DINE_HOME", &w.d.home)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(open.stdout.as_mut().unwrap())
        .read_line(&mut line)
        .unwrap();
    let url = line
        .split_whitespace()
        .find(|t| t.starts_with("http://127.0.0.1:"))
        .unwrap_or_else(|| panic!("{line}"))
        .to_owned();
    let rest = url.strip_prefix("http://").unwrap();
    let (addr, path) = rest.split_at(rest.find('/').unwrap());
    let get = |path: &str, extra: &str| {
        format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\n{extra}Connection: close\r\n\r\n")
    };

    // Another local user who found the port, without the link.
    let r = http(addr, get("/", "")).await;
    assert!(r.starts_with("HTTP/1.1 403"), "{r}");
    assert!(!r.contains("host: localhost"), "{r}");
    // A page of another name for this address (DNS rebinding).
    let r = http(
        addr,
        format!(
            "GET / HTTP/1.1\r\nHost: rebind.example:{}\r\nConnection: close\r\n\r\n",
            &addr[10..]
        ),
    )
    .await;
    assert!(!r.starts_with("HTTP/1.1 200"), "{r}");

    // The browser dine open starts: the link, then the page with its cookie.
    assert!(path.starts_with("/__dine/lan?t="), "{url}");
    let r = http(addr, get(path, "")).await;
    assert!(r.starts_with("HTTP/1.1 302"), "{r}");
    let cookie = r
        .lines()
        .find_map(|l| l.strip_prefix("set-cookie: "))
        .and_then(|c| c.split(';').next())
        .unwrap_or_else(|| panic!("{r}"))
        .to_owned();
    let r = http(addr, get("/", &format!("Cookie: {cookie}\r\n"))).await;
    assert!(r.starts_with("HTTP/1.1 200"), "{r}\n{}", w.d.log());
    // The sandbox saw no cookie of dine's (the echo lists what it got).
    let seen = r.split("\r\n\r\n").nth(1).unwrap_or_default();
    assert!(seen.contains("host: ") && !seen.contains("cookie"), "{r}");
    // The link works once.
    let r = http(addr, get(path, "")).await;
    assert!(r.starts_with("HTTP/1.1 403"), "{r}");
    let _ = open.kill();
    let _ = open.wait();
}

/// The browser gets the one-time link from a file only this user can read,
/// never on a command line, which every local user sees in /proc.
#[test]
fn the_link_reaches_the_browser_in_a_private_file() {
    use std::os::unix::fs::PermissionsExt;
    let url = "http://127.0.0.1:4000/__dine/lan?t=0123abcd";
    let page = dine::open::link_page(url).unwrap();
    assert!(!page.to_string_lossy().contains("0123abcd"));
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&page), 0o600);
    assert_eq!(mode(page.parent().unwrap()), 0o700);
    assert!(std::fs::read_to_string(&page).unwrap().contains(url));
    std::fs::remove_dir_all(page.parent().unwrap()).unwrap();
}
