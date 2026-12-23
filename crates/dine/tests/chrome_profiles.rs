//! Chrome profiles through a real dined: a profile is kept on the control
//! plane with its cookies and local storage sealed, lists the sites it is
//! signed in to, and can be marked read-only, renamed and removed.

use crate::common;
use common::chrome::{MARK, archive_of, chrome_dir};
use common::fake::World;
use data_encoding::BASE64;
use dine_proto::browser::ChromeProfile;
use dine_proto::{Request, Response};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Every file under `dir` holding `needle`.
fn holding(dir: &Path, needle: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(holding(&p, needle));
        } else if std::fs::read(&p)
            .is_ok_and(|b| b.windows(needle.len()).any(|w| w == needle.as_bytes()))
        {
            out.push(p);
        }
    }
    out
}

async fn profiles(w: &World) -> Vec<ChromeProfile> {
    match w.d.request(Request::ChromeProfileList).await {
        Response::ChromeProfiles { profiles, .. } => profiles,
        other => panic!("{other:?}\n{}", w.d.log()),
    }
}

async fn import(w: &World, name: &str, archive: String) -> Response {
    w.d.request(Request::ChromeProfileImport {
        name: name.into(),
        archive,
    })
    .await
}

#[tokio::test]
async fn an_imported_profile_is_sealed_lists_its_sites_and_can_be_set_and_removed() {
    let w = World::start();
    let dir = chrome_dir(&[(".github.com", false), ("mail.example.com", false)]);
    let archive = archive_of(&dir, &["Default"]);
    let saved = match import(&w, "Work", archive).await {
        Response::ChromeProfileSaved { profile } => profile,
        other => panic!("{other:?}\n{}", w.d.log()),
    };
    assert_eq!(saved.name, "Work");
    assert_eq!(saved.sites, ["github.com", "mail.example.com"]);
    assert!(!saved.read_only);
    assert_eq!(profiles(&w).await, std::slice::from_ref(&saved));

    // Its local storage is in the database, sealed; History was left out.
    assert_eq!(holding(&w.d.home, MARK), Vec::<PathBuf>::new());
    assert!(w.d.home.join("data/state.db").exists());

    // The same name twice is refused.
    let again = import(&w, "Work", archive_of(&dir, &["Default"])).await;
    assert!(
        matches!(&again, Response::Error { message } if message.contains("Work")),
        "{again:?}"
    );

    assert_eq!(
        w.d.request(Request::ChromeProfileSet {
            profile: "Work".into(),
            rename: Some("Work Google".into()),
            read_only: Some(true),
        })
        .await,
        Response::Ok
    );
    let now = profiles(&w).await;
    assert_eq!(
        (now[0].name.as_str(), now[0].read_only),
        ("Work Google", true)
    );

    assert_eq!(
        w.d.request(Request::ChromeProfileRemove {
            profile: "Work Google".into()
        })
        .await,
        Response::Ok
    );
    assert_eq!(profiles(&w).await, []);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn an_archive_with_anything_but_session_files_is_refused() {
    let w = World::start();
    let dir = chrome_dir(&[("github.com", false)]);
    // A link out of the profile, and no cookies at all.
    std::os::unix::fs::symlink("/etc/passwd", dir.join("Default/Local Storage/leveldb/x")).unwrap();
    for paths in [&["Default"][..], &["Default/History"][..]] {
        let r = import(&w, "Bad", archive_of(&dir, paths)).await;
        assert!(matches!(r, Response::Error { .. }), "{paths:?}: {r:?}");
    }
    let r = import(&w, "Bad", BASE64.encode(b"not a tar file at all")).await;
    assert!(matches!(r, Response::Error { .. }), "{r:?}");
    assert_eq!(profiles(&w).await, []);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn cookies_sealed_by_another_computers_keychain_are_counted_as_unusable() {
    let w = World::start();
    // v11: sealed with the GNOME keyring's key of the computer it came from.
    let dir = chrome_dir(&[("github.com", false), ("example.org", true)]);
    let p = match import(&w, "Laptop", archive_of(&dir, &["Default"])).await {
        Response::ChromeProfileSaved { profile } => profile,
        other => panic!("{other:?}"),
    };
    assert_eq!((p.cookies, p.locked_cookies), (2, 1));
    assert_eq!(p.sites, ["github.com"], "a locked cookie signs in nowhere");
    let _ = std::fs::remove_dir_all(dir);
}

/// Where a sandbox's Chrome keeps its profile, in the stand-in VM's files.
fn guest_chrome(w: &World, id: &dine_proto::AgentId) -> PathBuf {
    w.guest(id).join("home/dine/.config/dine-chrome")
}

/// The hosts of the cookies in a guest's profile.
fn guest_hosts(w: &World, id: &dine_proto::AgentId) -> Vec<String> {
    hosts_in(&guest_chrome(w, id))
}

/// The hosts of the cookies in Chrome profile directory `dir`.
fn hosts_in(dir: &Path) -> Vec<String> {
    let c = rusqlite::Connection::open(dir.join("Default/Cookies")).unwrap();
    let mut st = c
        .prepare("SELECT host_key FROM cookies ORDER BY host_key")
        .unwrap();
    st.query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

/// A World whose sandboxes run their host services for real, with the
/// cookie proxies of the first `n` Chrome profiles on host ports of their
/// own: those ports, by slot.
fn world_with_proxies(n: u16) -> (World, Vec<u16>) {
    let w = World::start_with(vec![(
        "DINE_TEST_GUEST".into(),
        common::guest_bin().display().to_string(),
    )]);
    let ports: Vec<u16> = (0..n).map(|_| free_port()).collect();
    for (i, at) in ports.iter().enumerate() {
        let p = dine_proto::mux::COOKIE_PORT + i as u16;
        std::fs::write(w.msb.join(format!("port-{p}")), at.to_string()).unwrap();
    }
    (w, ports)
}

/// The sites the machine's cookie proxy on host port `at` holds cookies
/// for, from the PAC file it gives Chrome.
async fn proxied_sites(at: u16) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    for _ in 0..100 {
        if let Ok(mut t) = tokio::net::TcpStream::connect(("127.0.0.1", at)).await {
            let ask = format!(
                "GET /proxy.pac HTTP/1.1\r\nhost: 127.0.0.1:{at}\r\nconnection: close\r\n\r\n"
            );
            let mut out = String::new();
            if t.write_all(ask.as_bytes()).await.is_ok()
                && t.read_to_string(&mut out).await.is_ok()
                && out.starts_with("HTTP/1.1 200")
            {
                return out;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("no cookie proxy on {at}")
}

/// What an agent signing in somewhere does to the profile: one more cookie.
fn sign_in_as_agent(w: &World, id: &dine_proto::AgentId, host: &str) {
    sign_in_in(&guest_chrome(w, id), host)
}

/// One more cookie, for `host`, in Chrome profile directory `dir`.
fn sign_in_in(dir: &Path, host: &str) {
    let c = rusqlite::Connection::open(dir.join("Default/Cookies")).unwrap();
    c.execute(
        "INSERT INTO cookies VALUES (9, ?1, '', 'sid', '', ?2, '/', 0)",
        rusqlite::params![host, dine::chrome_profile::seal_basic(b"agent", host)],
    )
    .unwrap();
}

async fn wait_state(w: &World, id: &dine_proto::AgentId, want: dine_proto::SandboxState) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        let (ws, _) = w.d.agent(id).await;
        if ws.state == want {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{ws:?}\n{}",
            w.d.log()
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

async fn stop(w: &World, id: &dine_proto::AgentId) {
    assert_eq!(
        w.d.request(Request::Stop {
            workspace: id.workspace.clone()
        })
        .await,
        Response::Ok,
        "{}",
        w.d.log()
    );
}

fn with_profile(w: &World, profile: &str) -> dine_proto::AgentId {
    w.d.new_agent(&[
        "look at my pull requests",
        "--agent",
        "claude",
        "--no-creds",
        "--browser-profile",
        profile,
    ])
}

async fn uses(w: &World) -> Vec<dine_proto::browser::ProfileUse> {
    match w.d.request(Request::ChromeProfileList).await {
        Response::ChromeProfiles { uses, .. } => uses,
        other => panic!("{other:?}"),
    }
}

/// A stop hands each profile back before the sandbox shows stopped, and
/// the profile is not held again for it meanwhile. For its first minute
/// dined holds again the profiles of running sandboxes it holds none of
/// (for Chromes that ran on through a restart, every 2 s); it took a
/// stopping sandbox for one, and recorded uses of its profiles that never
/// ended. Here msb's stop is held past two of those passes.
#[tokio::test]
async fn a_stopping_sandboxs_profile_is_handed_back_and_not_held_again() {
    let (w, _) = world_with_proxies(1);
    let dir = chrome_dir(&[("github.com", false)]);
    import(&w, "Work", archive_of(&dir, &["Default"])).await;
    let id = with_profile(&w, "Work");
    w.wait_running(&id).await;
    w.hold("stop");
    let stopping = stop(&w, &id);
    tokio::pin!(stopping);
    let held = async {
        while !w.msb.join("stop-started").exists() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        // Two passes of the loop.
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    };
    tokio::select! {
        () = &mut stopping => panic!("stopped while held"),
        () = held => {}
    }
    w.release("stop");
    stopping.await;
    let u = uses(&w).await;
    assert_eq!(u.len(), 1, "{u:?}");
    assert!(u[0].ended_ms.is_some(), "{u:?}");
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn an_agent_given_a_profile_starts_chrome_with_it_and_its_changes_are_saved_back_at_stop() {
    let (mut w, ports) = world_with_proxies(1);
    let dir = chrome_dir(&[("github.com", false)]);
    import(&w, "Work", archive_of(&dir, &["Default"])).await;

    let id = with_profile(&w, "Work");
    w.wait_running(&id).await;
    // The sandbox's Chrome runs, on the profile, with the store every
    // sandbox seals cookies with, and reaches the profile's sites through
    // the machine's cookie proxy.
    let chrome = w
        .launches()
        .into_iter()
        .find(|l| l.starts_with("launch chrome "))
        .unwrap_or_else(|| panic!("no Chrome: {:?}", w.events()));
    assert!(chrome.contains("--password-store=basic"), "{chrome}");
    assert!(
        chrome.contains("--proxy-pac-url=http://127.0.0.1:7485/proxy.pac")
            && chrome.contains("--ignore-certificate-errors-spki-list="),
        "{chrome}"
    );
    // No cookie of the profile, and no local storage, is in the sandbox:
    // the machine holds them.
    assert!(
        guest_hosts(&w, &id).is_empty(),
        "{:?}",
        guest_hosts(&w, &id)
    );
    assert!(
        holding(&guest_chrome(&w, &id), MARK).is_empty(),
        "its local storage"
    );
    assert!(proxied_sites(ports[0]).await.contains("\"github.com\""));
    // The machine wrote it nowhere but into the sandbox.
    assert_eq!(holding(&w.d.home, MARK), Vec::<PathBuf>::new());
    let u = uses(&w).await;
    assert_eq!(
        (u.len(), u[0].workspace.clone(), u[0].ended_ms),
        (1, id.workspace.clone(), None)
    );

    sign_in_as_agent(&w, &id, "mail.example.com");
    stop(&w, &id).await;
    let p = profiles(&w).await;
    assert_eq!(p[0].sites, ["github.com", "mail.example.com"]);
    let u = uses(&w).await;
    assert!(u[0].ended_ms.is_some() && u[0].saved, "{u:?}");

    // The next agent starts signed in where the last one signed in.
    let next = with_profile(&w, "Work");
    w.wait_running(&next).await;
    assert!(guest_hosts(&w, &next).is_empty());
    let sites = proxied_sites(ports[0]).await;
    assert!(
        sites.contains("\"github.com\"") && sites.contains("\"mail.example.com\""),
        "{sites}"
    );
    // A restarted dined holds them again for the Chrome running on.
    w.d.restart();
    let sites = proxied_sites(ports[0]).await;
    assert!(sites.contains("\"mail.example.com\""), "{sites}");
    assert_eq!(holding(&w.d.home, MARK), Vec::<PathBuf>::new());
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn an_agent_given_several_profiles_runs_a_chrome_on_each_and_each_is_handed_back_to_its_own()
{
    let (w, ports) = world_with_proxies(2);
    let work = chrome_dir(&[("github.com", false)]);
    let personal = chrome_dir(&[("mail.example.com", false)]);
    import(&w, "Work", archive_of(&work, &["Default"])).await;
    import(&w, "Personal", archive_of(&personal, &["Default"])).await;
    assert_eq!(
        w.d.request(Request::ChromeProfileSet {
            profile: "Work".into(),
            rename: None,
            read_only: Some(true),
        })
        .await,
        Response::Ok
    );

    let id = w.d.new_agent(&[
        "look at my mail and my pull requests",
        "--agent",
        "claude",
        "--no-creds",
        "--browser-profile",
        "Work",
        "--browser-profile",
        "Personal",
    ]);
    w.wait_running(&id).await;
    assert_eq!(
        w.d.agent(&id).await.0.browser_profiles,
        ["Work", "Personal"]
    );
    // One Chrome per profile, each on its own directory and DevTools port,
    // the first where a single profile's Chrome is.
    let first = guest_chrome(&w, &id);
    let second = w.guest(&id).join("home/dine/.config/dine-chrome-2");
    let launches = w.launches();
    let chrome = |session: &str| {
        launches
            .iter()
            .find(|l| l.starts_with(&format!("launch {session} ")))
            .unwrap_or_else(|| panic!("no {session}: {launches:?}"))
            .clone()
    };
    let (a, b) = (chrome("chrome"), chrome("chrome-2"));
    assert!(
        a.contains("--remote-debugging-port=9222 ")
            && a.contains("--user-data-dir=/home/dine/.config/dine-chrome "),
        "{a}"
    );
    assert!(
        b.contains("--remote-debugging-port=9223 ")
            && b.contains("--user-data-dir=/home/dine/.config/dine-chrome-2 "),
        "{b}"
    );
    // Each Chrome has a cookie proxy of its own, for its own profile.
    assert!(a.contains("--proxy-pac-url=http://127.0.0.1:7485/"), "{a}");
    assert!(b.contains("--proxy-pac-url=http://127.0.0.1:7486/"), "{b}");
    assert!(hosts_in(&first).is_empty() && hosts_in(&second).is_empty());
    let (pa, pb) = (proxied_sites(ports[0]).await, proxied_sites(ports[1]).await);
    assert!(
        pa.contains("\"github.com\"") && !pa.contains("mail"),
        "{pa}"
    );
    assert!(
        pb.contains("\"mail.example.com\"") && !pb.contains("github"),
        "{pb}"
    );
    // Its skill says which Chrome is which profile and how to drive each.
    let skill = std::fs::read_to_string(
        w.guest(&id)
            .join("home/dine/.claude/skills/dine-connectors/SKILL.md"),
    )
    .unwrap_or_else(|e| panic!("no dine-connectors skill: {e}"));
    let work_at = skill
        .lines()
        .position(|l| l.contains("Work") && l.contains("http://127.0.0.1:9222"))
        .unwrap_or_else(|| panic!("{skill}"));
    let personal_at = skill
        .lines()
        .position(|l| l.contains("Personal") && l.contains("http://127.0.0.1:9223"))
        .unwrap_or_else(|| panic!("{skill}"));
    assert!(work_at < personal_at, "{skill}");
    assert!(
        skill.contains("connectOverCDP(\"http://127.0.0.1:9223\")"),
        "{skill}"
    );

    // Each goes back to its own record; the read-only one keeps nothing.
    sign_in_in(&first, "chat.example.org");
    sign_in_in(&second, "calendar.example.com");
    stop(&w, &id).await;
    wait_state(&w, &id, dine_proto::SandboxState::Stopped).await;
    let p = profiles(&w).await;
    let sites = |name: &str| p.iter().find(|p| p.name == name).unwrap().sites.clone();
    assert_eq!(sites("Work"), ["github.com"]);
    assert_eq!(
        sites("Personal"),
        ["calendar.example.com", "mail.example.com"]
    );
    let u = uses(&w).await;
    assert_eq!(u.len(), 2, "{u:?}");
    assert!(u.iter().all(|u| u.ended_ms.is_some()), "{u:?}");
    let saved: Vec<bool> = p
        .iter()
        .map(|p| u.iter().find(|u| u.profile == p.id).unwrap().saved)
        .collect();
    // Sorted by name: Personal, then Work.
    assert_eq!(saved, [true, false]);

    // With the first removed, the sandbox keeps both grants (only a revoke
    // ends one, docs/design/grants.md): the first's directory is wiped and
    // its Chrome has no cookie proxy, and the other keeps its own place.
    assert_eq!(
        w.d.request(Request::ChromeProfileRemove {
            profile: "Work".into()
        })
        .await,
        Response::Ok
    );
    assert_eq!(
        w.d.request(Request::Start {
            workspace: id.workspace.clone()
        })
        .await,
        Response::Ok
    );
    w.wait_running(&id).await;
    assert_eq!(
        w.d.agent(&id).await.0.browser_profiles,
        ["Work", "Personal"]
    );
    let pb = proxied_sites(ports[1]).await;
    assert!(
        pb.contains("\"calendar.example.com\"") && pb.contains("\"mail.example.com\""),
        "{pb}"
    );
    assert!(!first.join("Default/Cookies").exists());
    let started = w.launches();
    let again = started
        .iter()
        .rev()
        .find(|l| l.starts_with("launch chrome "))
        .unwrap();
    assert!(!again.contains("--proxy-pac-url"), "{again}");
    let _ = std::fs::remove_dir_all(work);
    let _ = std::fs::remove_dir_all(personal);
}

#[tokio::test]
async fn a_read_only_profile_keeps_what_it_had_and_a_removed_one_is_wiped_from_the_sandbox() {
    let (w, ports) = world_with_proxies(1);
    let dir = chrome_dir(&[("github.com", false)]);
    import(&w, "Work", archive_of(&dir, &["Default"])).await;
    assert_eq!(
        w.d.request(Request::ChromeProfileSet {
            profile: "Work".into(),
            rename: None,
            read_only: Some(true),
        })
        .await,
        Response::Ok
    );
    let id = with_profile(&w, "Work");
    w.wait_running(&id).await;
    sign_in_as_agent(&w, &id, "mail.example.com");
    stop(&w, &id).await;
    wait_state(&w, &id, dine_proto::SandboxState::Stopped).await;
    assert_eq!(profiles(&w).await[0].sites, ["github.com"]);
    assert!(!uses(&w).await[0].saved);

    // Started again, it has the profile as saved, not the agent's change.
    assert_eq!(
        w.d.request(Request::Start {
            workspace: id.workspace.clone()
        })
        .await,
        Response::Ok
    );
    w.wait_running(&id).await;
    assert!(guest_hosts(&w, &id).is_empty());
    let sites = proxied_sites(ports[0]).await;
    assert!(
        sites.contains("\"github.com\"") && !sites.contains("mail"),
        "{sites}"
    );
    stop(&w, &id).await;
    wait_state(&w, &id, dine_proto::SandboxState::Stopped).await;

    // Removed, no sandbox starts with it, and one that had it starts
    // without it, keeping the grant (docs/design/grants.md): only a revoke
    // or removing the sandbox ends one.
    assert_eq!(
        w.d.request(Request::ChromeProfileRemove {
            profile: "Work".into()
        })
        .await,
        Response::Ok
    );
    let out = w.d.run(
        &[
            "new",
            "hello",
            "--agent",
            "claude",
            "--no-creds",
            "--browser-profile",
            "Work",
            "--no-attach",
        ],
        "",
    );
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("no Chrome profile named Work"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        w.d.request(Request::Start {
            workspace: id.workspace.clone()
        })
        .await,
        Response::Ok
    );
    w.wait_running(&id).await;
    assert!(
        !guest_chrome(&w, &id).join("Default/Cookies").exists(),
        "a removed profile's cookies stayed in the sandbox"
    );
    let (ws, _) = w.d.agent(&id).await;
    assert_eq!(ws.browser_profiles, ["Work"], "the grant was dropped");
    let _ = std::fs::remove_dir_all(dir);
}

/// A test site on loopback: `/login` and `/refresh` set a cookie, every
/// page shows the cookies the browser sent.
/// How many times the test site served `/login`.
static LOGINS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// This computer's address on its network: Chrome never sends loopback
/// through a proxy, so the test site is reached at this one.
fn my_address() -> Option<std::net::IpAddr> {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("10.255.255.255:9").ok()?;
    let ip = s.local_addr().ok()?.ip();
    (!ip.is_loopback() && !ip.is_unspecified()).then_some(ip)
}

fn test_site(ip: std::net::IpAddr) -> u16 {
    let l = std::net::TcpListener::bind((ip, 0)).unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            std::thread::spawn(move || serve(s));
        }
    });
    port
}

/// One request to the test site: `/login` and `/refresh` set a cookie,
/// every page shows the cookies the browser sent.
fn serve(s: std::net::TcpStream) {
    use std::io::{BufRead, BufReader, Write};
    {
        {
            let mut r = BufReader::new(s.try_clone().unwrap());
            let mut first = String::new();
            let _ = r.read_line(&mut first);
            let mut cookie = String::new();
            loop {
                let mut h = String::new();
                if r.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                    break;
                }
                if let Some(v) = h.to_ascii_lowercase().strip_prefix("cookie:") {
                    cookie = v.trim().to_owned();
                }
            }
            let set = match first.split(' ').nth(1) {
                Some("/login") => {
                    LOGINS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    "Set-Cookie: sid=s-42; Max-Age=86400; Path=/\r\n"
                }
                Some("/refresh") => "Set-Cookie: fresh=1; Max-Age=86400; Path=/\r\n",
                _ => "",
            };
            let body = format!("<p>cookies=[{cookie}]</p>");
            let _ = write!(
                &s,
                "HTTP/1.1 200 OK\r\n{set}Content-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    }
}

/// Chromium on this computer, if it has one.
fn chromium() -> Option<&'static str> {
    ["chromium", "chromium-browser", "google-chrome"]
        .into_iter()
        .find(|c| {
            Command::new(c)
                .arg("--version")
                .output()
                .is_ok_and(|o| o.status.success())
        })
}

/// What a page shows in a real Chrome on profile directory `dir`, run as
/// a sandbox runs it.
fn browse(chrome: &str, dir: &Path, url: &str) -> String {
    browse_with(chrome, dir, &[], url)
}

/// [`browse`], with Chrome flags of a sandbox's own (its cookie proxy).
fn browse_with(chrome: &str, dir: &Path, flags: &[String], url: &str) -> String {
    let out = Command::new(chrome)
        .args([
            "--headless=new",
            "--no-sandbox",
            "--disable-gpu",
            "--no-first-run",
            "--password-store=basic",
        ])
        .args(flags)
        .arg(format!("--user-data-dir={}", dir.display()))
        .args(["--dump-dom", url])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[tokio::test]
async fn a_sandboxs_chrome_on_a_profile_is_signed_in_and_what_it_signs_in_to_is_kept() {
    let Some(chrome) = chromium() else {
        eprintln!("SKIPPED: no Chromium on this computer to sign in with");
        return;
    };
    let Some(ip) = my_address() else {
        eprintln!("SKIPPED: this computer has no address but loopback");
        return;
    };
    let (w, ports) = world_with_proxies(1);
    let site = format!("http://{ip}:{}", test_site(ip));
    // The person signs in to the site in their own Chrome.
    let mine = std::env::temp_dir().join(format!("dine-real-chrome-{}", common::unique()));
    browse(chrome, &mine, &format!("{site}/login"));
    import(&w, "Work", archive_of(&mine, &["Default/Cookies"])).await;
    assert!(profiles(&w).await[0].sites.contains(&ip.to_string()));

    // An agent's sandbox Chrome, run with the flags dine gave it (its
    // cookie proxy reached where the test put it), is signed in, though
    // its own profile holds no cookie of the site.
    let id = with_profile(&w, "Work");
    w.wait_running(&id).await;
    let flags = |w: &World| -> Vec<String> {
        let launch = w
            .launches()
            .into_iter()
            .rfind(|l| l.starts_with("launch chrome "))
            .unwrap();
        launch
            .split(' ')
            .filter(|f| f.starts_with("--ignore-certificate-errors-spki-list="))
            .map(str::to_owned)
            .chain([format!(
                "--proxy-pac-url=http://127.0.0.1:{}/proxy.pac",
                ports[0]
            )])
            .collect()
    };
    let _ = proxied_sites(ports[0]).await;
    let page = browse_with(
        chrome,
        &guest_chrome(&w, &id),
        &flags(&w),
        &format!("{site}/"),
    );
    assert!(page.contains("sid=s-42"), "not signed in: {page}");
    assert!(
        guest_hosts(&w, &id).is_empty(),
        "{:?}",
        guest_hosts(&w, &id)
    );

    // What the site set meanwhile is the profile's after the stop.
    browse_with(
        chrome,
        &guest_chrome(&w, &id),
        &flags(&w),
        &format!("{site}/refresh"),
    );
    assert!(
        guest_hosts(&w, &id).is_empty(),
        "{:?}",
        guest_hosts(&w, &id)
    );
    stop(&w, &id).await;
    wait_state(&w, &id, dine_proto::SandboxState::Stopped).await;
    let next = with_profile(&w, "Work");
    w.wait_running(&next).await;
    let _ = proxied_sites(ports[0]).await;
    let page = browse_with(
        chrome,
        &guest_chrome(&w, &next),
        &flags(&w),
        &format!("{site}/"),
    );
    assert!(
        page.contains("sid=s-42") && page.contains("fresh=1"),
        "{page}"
    );
    let _ = std::fs::remove_dir_all(mine);
}

async fn sign_in(w: &World, name: &str, update: bool) -> dine_proto::AgentId {
    match w
        .d
        .request(Request::ChromeProfileSignIn {
            name: name.into(),
            update,
        })
        .await
    {
        Response::Created { agent, .. } => agent,
        other => panic!("{other:?}\n{}", w.d.log()),
    }
}

async fn save(w: &World, id: &dine_proto::AgentId) -> Response {
    w.d.request(Request::ChromeProfileSave {
        workspace: id.workspace.clone(),
    })
    .await
}

/// What the person does in a sign-in's Chrome: signs in to `hosts`.
fn person_signs_in(w: &World, id: &dine_proto::AgentId, hosts: &[(&str, bool)]) {
    let from = chrome_dir(hosts);
    let to = guest_chrome(w, id);
    std::fs::create_dir_all(&to).unwrap();
    let ok = Command::new("cp")
        .arg("-r")
        .arg(from.join("Default"))
        .arg(&to)
        .status()
        .unwrap();
    assert!(ok.success());
    let _ = std::fs::remove_dir_all(from);
}

async fn gone(w: &World, id: &dine_proto::AgentId) -> bool {
    !w.d.workspaces().await.iter().any(|x| x.id == id.workspace)
}

#[tokio::test]
async fn a_sign_in_opens_chrome_in_a_sandbox_of_its_own_and_save_keeps_it_as_a_profile() {
    let w = World::start();
    let id = sign_in(&w, "Personal", false).await;
    w.wait_running(&id).await;
    let info = w.d.agent(&id).await.0;
    assert_eq!(info.signin.as_deref(), Some("Personal"));
    assert_eq!(info.browser_port, Some(9222));
    assert_eq!(info.policy.credentials, Vec::<String>::new());
    assert!(
        w.launches().iter().any(|l| l.starts_with("launch chrome ")),
        "{:?}",
        w.events()
    );
    // Nothing to keep before the person signs in anywhere.
    assert!(matches!(save(&w, &id).await, Response::Error { .. }));

    person_signs_in(&w, &id, &[("github.com", false)]);
    let p = match save(&w, &id).await {
        Response::ChromeProfileSaved { profile } => profile,
        other => panic!("{other:?}\n{}", w.d.log()),
    };
    assert_eq!(
        (p.name.as_str(), p.sites.clone()),
        ("Personal", vec!["github.com".to_owned()])
    );
    assert!(gone(&w, &id).await, "the sign-in's sandbox is removed");
    assert_eq!(holding(&w.d.home, MARK), Vec::<PathBuf>::new());

    // A second new one of the same name is refused; Update reopens it.
    let again =
        w.d.request(Request::ChromeProfileSignIn {
            name: "Personal".into(),
            update: false,
        })
        .await;
    assert!(matches!(again, Response::Error { .. }), "{again:?}");
    // Update saves what the person did even on a read-only profile.
    assert_eq!(
        w.d.request(Request::ChromeProfileSet {
            profile: "Personal".into(),
            rename: None,
            read_only: Some(true),
        })
        .await,
        Response::Ok
    );
    let up = sign_in(&w, "Personal", true).await;
    w.wait_running(&up).await;
    assert_eq!(guest_hosts(&w, &up), ["github.com"]);
    sign_in_as_agent(&w, &up, "mail.example.com");
    let Response::ChromeProfileSaved { profile } = save(&w, &up).await else {
        panic!("{}", w.d.log())
    };
    assert_eq!(profile.sites, ["github.com", "mail.example.com"]);
    let u = uses(&w).await;
    assert_eq!(
        (u[0].agent.as_str(), u[0].saved),
        ("Sign-in", true),
        "{u:?}"
    );

    // Removing a sign-in cancels it: nothing is kept.
    let cancel = sign_in(&w, "Personal", true).await;
    w.wait_running(&cancel).await;
    sign_in_as_agent(&w, &cancel, "chat.example.org");
    assert_eq!(
        w.d.request(Request::Remove {
            workspace: cancel.workspace.clone(),
            force: false,
        })
        .await,
        Response::Ok
    );
    assert_eq!(
        profiles(&w).await[0].sites,
        ["github.com", "mail.example.com"]
    );
}

#[tokio::test]
async fn a_sign_in_left_open_ends_on_its_own_and_keeps_nothing() {
    // Its time (none here) runs from when its sandbox is up, however long
    // that takes. The removal it ends in is held at msb rm, so the person
    // signs in while the sandbox is still there.
    let w = World::start_with(vec![("DINE_SIGNIN_SECONDS".into(), "0".into())]);
    w.hold("rm");
    let id = sign_in(&w, "Personal", false).await;
    w.wait_held("rm");
    let (info, _) = w.d.agent(&id).await;
    assert_eq!(
        info.state,
        dine_proto::SandboxState::Running,
        "the sign-in ended before it opened\n{}",
        w.d.log()
    );
    person_signs_in(&w, &id, &[("github.com", false)]);
    w.release("rm");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !gone(&w, &id).await {
        assert!(std::time::Instant::now() < deadline, "{}", w.d.log());
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(profiles(&w).await, []);
}

#[tokio::test]
async fn the_cli_makes_lists_sets_and_removes_profiles() {
    let w = World::start();
    let dir = chrome_dir(&[("github.com", false)]);
    let out = w.d.cli(&[
        "browser",
        "profile",
        "new",
        "Work",
        "--from",
        dir.to_str().unwrap(),
    ]);
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(said.contains("github.com"), "{said}");
    w.d.cli(&["browser", "profile", "set", "Work", "--read-only", "on"]);
    let ls = String::from_utf8_lossy(&w.d.cli(&["browser", "profile", "ls"]).stdout).into_owned();
    let row = ls
        .lines()
        .find(|l| l.starts_with("Work"))
        .unwrap_or_else(|| panic!("{ls}"));
    assert!(
        row.contains("github.com") && row.contains("read-only"),
        "{ls}"
    );

    // Without --from it opens a sign-in; Enter keeps it.
    let mut c = Command::new(common::BIN)
        .args(["browser", "profile", "new", "Personal"])
        .env("DINE_HOME", &w.d.home)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let id = loop {
        let found = w.d.workspaces().await.into_iter().find(|x| {
            x.signin.as_deref() == Some("Personal") && x.state == dine_proto::SandboxState::Running
        });
        if let Some(x) = found {
            break x.agents[0].id.clone();
        }
        assert!(std::time::Instant::now() < deadline, "{}", w.d.log());
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    };
    person_signs_in(&w, &id, &[("mail.example.com", false)]);
    use std::io::Write;
    c.stdin.take().unwrap().write_all(b"\n").unwrap();
    let out = c.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let names: Vec<String> = profiles(&w).await.into_iter().map(|p| p.name).collect();
    assert_eq!(names, ["Personal", "Work"]);

    w.d.cli(&["browser", "profile", "rm", "Work"]);
    let names: Vec<String> = profiles(&w).await.into_iter().map(|p| p.name).collect();
    assert_eq!(names, ["Personal"]);
    let _ = std::fs::remove_dir_all(dir);
}

async fn run_agent(w: &World, schedule: &str) -> dine_proto::AgentId {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        if let Response::Schedules { runs, .. } = w.d.request(Request::ScheduleList).await
            && let Some(r) = runs.iter().find(|r| r.schedule == schedule)
        {
            assert_ne!(
                r.status,
                dine_proto::schedule::RunStatus::Failed,
                "{:?}",
                r.message
            );
            if let Some(a) = &r.agent {
                return a.clone();
            }
        }
        assert!(std::time::Instant::now() < deadline, "{}", w.d.log());
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn a_workflow_and_a_schedule_start_chrome_on_the_profile_they_name() {
    let w = World::start_with(vec![("DINE_SANDBOX_MEMORY".into(), "256M".into())]);
    let dir = chrome_dir(&[("github.com", false)]);
    import(&w, "Work", archive_of(&dir, &["Default"])).await;
    let set = |extra: &[&str]| {
        let mut a = vec!["workflows", "set", "prs"];
        a.extend_from_slice(extra);
        String::from_utf8_lossy(&w.d.cli(&a).stdout).into_owned()
    };
    set(&[
        "--name",
        "Pull requests",
        "--agent",
        "claude",
        "--no-creds",
        "--prompt",
        "what needs my review?",
        "--browser-profile",
        "Work",
    ]);
    let id = match w
        .d
        .request(Request::AgentDefStart {
            id: "prs".into(),
            prompt: None,
            files: vec![],
        })
        .await
    {
        Response::Created { agent, .. } => agent,
        other => panic!("{other:?}\n{}", w.d.log()),
    };
    w.wait_running(&id).await;
    assert_eq!(w.d.agent(&id).await.0.browser_profiles, ["Work"]);
    // On the profile, through the machine's cookie proxy: none of its
    // cookies in the sandbox.
    assert!(guest_hosts(&w, &id).is_empty());
    assert!(
        w.launches()
            .iter()
            .any(|l| l.contains("--proxy-pac-url=http://127.0.0.1:7485/proxy.pac")),
        "{:?}",
        w.launches()
    );

    // A workflow that reads untrusted content is warned before it gets one.
    let said = set(&["--untrusted", "on"]);
    assert!(said.contains("signed in as you"), "{said}");
    let Response::AgentDefs { warnings, .. } = w.d.request(Request::AgentDefList).await else {
        panic!()
    };
    assert!(
        warnings["prs"].iter().any(|x| x.code == "browser-profile"),
        "{warnings:?}"
    );
    set(&["--browser-profile", "none"]);
    let Response::AgentDefs { defs, .. } = w.d.request(Request::AgentDefList).await else {
        panic!()
    };
    assert_eq!(
        defs.iter()
            .find(|d| d.id == "prs")
            .unwrap()
            .browser_profiles,
        Vec::<String>::new()
    );

    // A schedule's run gets the profile it names.
    let me = w.d.machine().await.id;
    let s = dine_proto::schedule::Schedule {
        id: "s1".into(),
        name: "Morning".into(),
        machine: me,
        target: dine_proto::schedule::Target {
            repos: vec![],
            harness: dine_proto::Harness::Claude,
            prompt: "check the dashboards".into(),
            credentials: Some(vec![]),
            machine: None,
            size: None,
            keep: dine_proto::schedule::Keep::All,
            network: None,
            agent_def: None,
            delegate: 0,
            browser_profiles: vec!["Work".into()],
            bare: None,
            github: None,
        },
        when: dine_proto::schedule::When::Cron {
            expr: "0 8 * * *".into(),
        },
        tz: "UTC".into(),
        paused: false,
        idle_wait_secs: 3600,
        created_ms: 0,
        updated_ms: 0,
        deleted: false,
        owner: None,
        overlap: false,
        files: vec![],
        shared: Vec::new(),
        lend_credentials: false,
        auto_nudge: false,
    };
    for req in [
        Request::ScheduleSave {
            schedule: Box::new(s),
        },
        Request::ScheduleRunNow { id: "s1".into() },
    ] {
        assert_eq!(w.d.request(req).await, Response::Ok, "{}", w.d.log());
    }
    let run = run_agent(&w, "s1").await;
    w.wait_running(&run).await;
    // On the profile, through the machine's cookie proxy: none of its
    // cookies in the sandbox.
    assert!(guest_hosts(&w, &run).is_empty());
    assert!(
        w.launches()
            .iter()
            .any(|l| l.contains("--proxy-pac-url=http://127.0.0.1:7485/proxy.pac")),
        "{:?}",
        w.launches()
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn a_new_agent_is_told_which_of_its_profiles_sites_its_network_blocks() {
    let w = World::start();
    let dir = chrome_dir(&[("github.com", false), ("mail.example.com", false)]);
    import(&w, "Work", archive_of(&dir, &["Default"])).await;
    let out = w.d.cli(&[
        "new",
        "check my reviews",
        "--agent",
        "claude",
        "--no-creds",
        "--net",
        "only",
        "--allow",
        "github.com",
        "--browser-profile",
        "Work",
        "--no-attach",
    ]);
    let said = String::from_utf8_lossy(&out.stderr);
    let note = said
        .lines()
        .find(|l| l.contains("mail.example.com"))
        .unwrap_or_else(|| panic!("no note: {said}"));
    assert!(
        !note.contains("github.com"),
        "github.com is allowed: {note}"
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// A free loopback TCP port.
fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// The sandbox's Chrome as it runs live: started on the guest's profile
/// directory and left running, with DevTools on `port`, which the stand-in
/// msb hands to commands that name the guest's DevTools port.
fn run_guest_chrome(
    w: &World,
    id: &dine_proto::AgentId,
    chrome: &str,
    url: &str,
) -> std::process::Child {
    let port = free_port();
    std::fs::write(
        w.msb
            .join("vms")
            .join(id.workspace.sandbox_name())
            .join("chrome-port"),
        port.to_string(),
    )
    .unwrap();
    let dir = guest_chrome(w, id);
    std::fs::create_dir_all(&dir).unwrap();
    let vm = w.msb.join("vms").join(id.workspace.sandbox_name());
    Command::new(chrome)
        .args([
            "--headless=new",
            "--no-sandbox",
            "--disable-gpu",
            "--no-first-run",
            "--password-store=basic",
            "--remote-debugging-address=127.0.0.1",
        ])
        .arg(format!("--remote-debugging-port={port}"))
        .arg(format!("--user-data-dir={}", dir.display()))
        .arg(url)
        .stdout(std::process::Stdio::null())
        .stderr(std::fs::File::create(w.msb.join("chrome-stderr")).unwrap())
        // It runs in the VM: the stand-in msb ends it when the VM stops
        // or is removed, as a Chrome in a VM ends, before it removes the
        // VM's folder. Before, it went on writing there and the removal
        // failed ("Directory not empty").
        .env("DINE_FAKE_VM", vm)
        .spawn()
        .unwrap()
}

/// What a test reports when the guest's Chrome (`run_guest_chrome`) did
/// not do what it was started for: which Chrome, whether it still runs or
/// how it ended, the end of what it wrote to stderr, what its profile
/// folder holds, and the end of dined's log.
fn chrome_report(
    w: &World,
    id: &dine_proto::AgentId,
    chrome: &str,
    c: &mut std::process::Child,
) -> String {
    let tail = |text: &str, n: usize| {
        let lines: Vec<&str> = text.lines().collect();
        lines[lines.len().saturating_sub(n)..].join("\n")
    };
    let state = match c.try_wait() {
        Ok(None) => "still running".to_owned(),
        Ok(Some(status)) => format!("ended: {status}"),
        Err(e) => format!("unknown: {e}"),
    };
    let dir = guest_chrome(w, id);
    let folder = match std::fs::read_dir(&dir) {
        Ok(entries) => {
            let mut names: Vec<String> = entries
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            format!("{} holds {names:?}", dir.display())
        }
        Err(e) => format!("{}: {e}", dir.display()),
    };
    let stderr = std::fs::read_to_string(w.msb.join("chrome-stderr")).unwrap_or_default();
    format!(
        "{chrome} {state}\nprofile folder: {folder}\n--- end of its stderr ---\n{}\n--- end of dined's log ---\n{}",
        tail(&stderr, 40),
        tail(&w.d.log(), 60)
    )
}

#[tokio::test]
async fn saving_a_sign_in_keeps_what_its_still_running_chrome_signed_in_to() {
    let Some(chrome) = chromium() else {
        eprintln!("SKIPPED: no Chromium on this computer to sign in with");
        return;
    };
    let w = World::start();
    let site = format!(
        "http://127.0.0.1:{}",
        test_site("127.0.0.1".parse().unwrap())
    );
    let id = sign_in(&w, "Personal", false).await;
    w.wait_running(&id).await;
    let before = LOGINS.load(std::sync::atomic::Ordering::SeqCst);
    let mut c = run_guest_chrome(&w, &id, chrome, &format!("{site}/login"));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while LOGINS.load(std::sync::atomic::Ordering::SeqCst) == before {
        assert!(
            std::time::Instant::now() < deadline,
            "Chrome never opened the site\n{}",
            chrome_report(&w, &id, chrome, &mut c)
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    // Chrome still runs, its new cookie only in its memory, when Save is pressed.
    let saved = save(&w, &id).await;
    let _ = c.kill();
    let _ = c.wait();
    match saved {
        Response::ChromeProfileSaved { profile } => {
            assert_eq!(profile.sites, ["127.0.0.1"], "{}", w.d.log())
        }
        other => panic!("{other:?}\n{}", w.d.log()),
    }
}

#[tokio::test]
async fn a_sign_in_saved_from_the_app_with_no_site_yet_is_listed_in_the_app_and_the_cli() {
    let w = World::start_activated();
    w.d.list_owner("alice@example.com");
    let web = |r: Request| common::ws::request_as(w.d.lan_addr(), "alice@example.com", r);
    let id = match web(Request::ChromeProfileSignIn {
        name: "test-profile".into(),
        update: false,
    })
    .await
    {
        Response::Created { agent, .. } => agent,
        other => panic!("{other:?}\n{}", w.d.log()),
    };
    w.wait_running(&id).await;
    // Chrome opened a page that sets no cookie: its Cookies file is empty.
    person_signs_in(&w, &id, &[]);
    let p = match web(Request::ChromeProfileSave {
        workspace: id.workspace.clone(),
    })
    .await
    {
        Response::ChromeProfileSaved { profile } => profile,
        other => panic!("{other:?}\n{}", w.d.log()),
    };
    assert_eq!((p.name.as_str(), p.sites.len()), ("test-profile", 0));
    assert!(gone(&w, &id).await, "the sign-in's sandbox is removed");
    let listed = match web(Request::ChromeProfileList).await {
        Response::ChromeProfiles { profiles, .. } => profiles,
        other => panic!("{other:?}"),
    };
    assert_eq!(listed.len(), 1, "{listed:?}");
    // The owner at the machine sees it too.
    let ls = String::from_utf8_lossy(&w.d.cli(&["browser", "profile", "ls"]).stdout).into_owned();
    assert!(ls.lines().any(|l| l.starts_with("test-profile")), "{ls}");
    // And one made at the machine is the signed-in owner's to see.
    let dir = chrome_dir(&[("github.com", false)]);
    let made = import(&w, "Work", archive_of(&dir, &["Default"])).await;
    assert!(
        matches!(made, Response::ChromeProfileSaved { .. }),
        "{made:?}"
    );
    let _ = std::fs::remove_dir_all(dir);
    match web(Request::ChromeProfileList).await {
        Response::ChromeProfiles { profiles, .. } => assert_eq!(
            profiles.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
            ["Work", "test-profile"]
        ),
        other => panic!("{other:?}"),
    }

    // Another person never sees or removes it.
    let added = web(Request::ProfileUpdate {
        change: dine_proto::profile::ProfileChange::SetUser {
            email: "bob@example.com".into(),
            role: dine_proto::profile::Role::Member,
        },
    })
    .await;
    assert!(!matches!(added, Response::Error { .. }), "{added:?}");
    let bob = |r: Request| common::ws::request_as(w.d.lan_addr(), "bob@example.com", r);
    match bob(Request::ChromeProfileList).await {
        Response::ChromeProfiles { profiles, .. } => assert_eq!(profiles, []),
        other => panic!("{other:?}"),
    }
    let removed = bob(Request::ChromeProfileRemove {
        profile: "test-profile".into(),
    })
    .await;
    assert!(matches!(removed, Response::Error { .. }), "{removed:?}");
    assert_eq!(profiles(&w).await.len(), 2);
}

#[test]
fn a_sandbox_workflow_and_request_kept_with_one_profile_read_back_as_a_list_of_it() {
    let id = dine::model::random_workspace_id();
    let old = serde_json::json!({
        "id": id.to_string(), "name": "w", "state": "stopped", "detail": null,
        "projects": [], "agents": [],
        "chrome": {"profile": "p-1", "name": "Work", "owner": "alice@example.com"},
    });
    let w: dine::model::Workspace = serde_json::from_value(old).unwrap();
    let names: Vec<&str> = w.chrome.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["Work"]);
    let none: dine::model::Workspace = serde_json::from_value(serde_json::json!({
        "id": id.to_string(), "name": "w", "state": "stopped", "detail": null,
        "projects": [], "agents": [], "chrome": null,
    }))
    .unwrap();
    assert!(none.chrome.is_empty());

    let def: dine_proto::agents::AgentDef = serde_json::from_value({
        let mut d = serde_json::to_value(dine_proto::agents::inbox_triage()).unwrap();
        d["browser_profile"] = "Work".into();
        d
    })
    .unwrap();
    assert_eq!(def.browser_profiles, ["Work"]);

    let req: Request = serde_json::from_value(serde_json::json!({
        "op": "new", "projects": [],
        "agent": {"harness": {"kind": "claude"}, "prompt": null},
        "browser_profile": "Work",
    }))
    .unwrap();
    assert!(
        matches!(&req, Request::New { browser_profiles, .. } if browser_profiles == &["Work"]),
        "{req:?}"
    );
}

/// A guest writes its Chrome's `Cookies` database, and dine reads it on
/// the host at every stop and idle pause. One built to make that reading
/// run or allocate without bound is refused at once, whatever it hides
/// behind the `cookies` name; a database as Chrome writes it still reads.
#[test]
fn guest_cookie_view_is_refused() {
    use dine::chrome_profile::{Archive, ArchiveError};
    let hostile = [
        (
            "cookies a view over a recursive query: a million rows from a few KiB",
            "DROP TABLE cookies;
             CREATE VIEW cookies AS WITH RECURSIVE n(i) AS
               (SELECT 1 UNION ALL SELECT i + 1 FROM n LIMIT 1000000)
             SELECT i AS creation_utc, 'example.com' AS host_key, 'sid' AS name,
               'x' AS value, x'' AS encrypted_value, '/' AS path, 0 AS expires_utc FROM n;",
        ),
        (
            "meta a view",
            "DROP TABLE meta;
             CREATE VIEW meta AS SELECT 'version' AS key, '24' AS value;",
        ),
        (
            "a trigger that runs when dine empties the table",
            "CREATE TRIGGER spin BEFORE DELETE ON cookies BEGIN
               SELECT count(*) FROM (WITH RECURSIVE n(i) AS
                 (SELECT 1 UNION ALL SELECT i + 1 FROM n LIMIT 30000000) SELECT i FROM n);
             END;",
        ),
        (
            "a column computed when read, 100 MB a row",
            "ALTER TABLE cookies ADD COLUMN samesite INTEGER
               GENERATED ALWAYS AS (length(printf('%.*c', 100000000, 'x')));",
        ),
        ("a table dine does not know", "CREATE TABLE extra (x);"),
    ];
    for (what, sql) in hostile {
        let dir = chrome_dir(&[("github.com", false), ("example.org", false)]);
        let c = rusqlite::Connection::open(dir.join("Default/Cookies")).unwrap();
        c.execute_batch(sql).unwrap();
        drop(c);
        let t = std::time::Instant::now();
        let r = Archive::from_dir(&dir).and_then(|a| {
            a.cookies()?;
            a.with_cookies(&[])?;
            Ok(())
        });
        assert_eq!(r, Err(ArchiveError::BadCookies), "{what}");
        assert!(
            t.elapsed() < std::time::Duration::from_secs(2),
            "{what}: {:?}",
            t.elapsed()
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    // More cookies than any Chrome keeps (3,300) is refused too.
    let dir = chrome_dir(&[]);
    let c = rusqlite::Connection::open(dir.join("Default/Cookies")).unwrap();
    c.execute_batch(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n LIMIT 20001)
         INSERT INTO cookies SELECT i, 'example.com', '', 'sid' || i, 'x', x'', '/', 0 FROM n;",
    )
    .unwrap();
    drop(c);
    assert_eq!(
        Archive::from_dir(&dir).map(|_| ()),
        Err(ArchiveError::BadCookies)
    );
    let _ = std::fs::remove_dir_all(dir);

    // A database as Chrome writes it reads as before.
    let dir = chrome_dir(&[("github.com", false), ("example.org", false)]);
    let a = Archive::from_dir(&dir).unwrap();
    assert_eq!(a.summary().unwrap().sites, ["example.org", "github.com"]);
    assert_eq!(a.cookies().unwrap().len(), 2);
    let again = a.with_cookies(&a.cookies().unwrap()).unwrap();
    assert_eq!(again.cookies().unwrap().len(), 2);
    let _ = std::fs::remove_dir_all(dir);
}

/// Rewrites the `cookies` table of the SQLite file at `path` into a b-tree
/// whose interior pages each point hundreds of times at the next: a few
/// dozen KiB that a count walks for hours inside one SQLite step.
fn cookies_as_a_page_chain(path: &std::path::Path) {
    const PS: usize = 4096;
    let c = rusqlite::Connection::open(path).unwrap();
    let size: i64 = c.query_row("PRAGMA page_size", [], |r| r.get(0)).unwrap();
    assert_eq!(size as usize, PS);
    let root: u32 = c
        .query_row(
            "SELECT rootpage FROM sqlite_schema WHERE name = 'cookies'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    drop(c);
    let mut data = std::fs::read(path).unwrap();
    let pages = (data.len() / PS) as u32;
    let leaf = data[(root as usize - 1) * PS..root as usize * PS].to_vec();
    let levels = 17u32;
    let mut chain = vec![root];
    chain.extend((0..levels).map(|i| pages + 1 + i));
    let leaf_no = pages + 1 + levels;
    let interior = |child: u32| {
        let n = (PS - 12) / 7;
        let mut p = vec![0u8; PS];
        let content = PS - n * 5;
        p[0] = 0x05;
        p[3..5].copy_from_slice(&(n as u16).to_be_bytes());
        p[5..7].copy_from_slice(&(content as u16).to_be_bytes());
        p[8..12].copy_from_slice(&child.to_be_bytes());
        for i in 0..n {
            let off = content + i * 5;
            p[12 + 2 * i..14 + 2 * i].copy_from_slice(&(off as u16).to_be_bytes());
            p[off..off + 4].copy_from_slice(&child.to_be_bytes());
            p[off + 4] = 1;
        }
        p
    };
    data.resize(leaf_no as usize * PS, 0);
    for (i, pg) in chain.iter().enumerate() {
        let child = chain.get(i + 1).copied().unwrap_or(leaf_no);
        let at = (*pg as usize - 1) * PS;
        data[at..at + PS].copy_from_slice(&interior(child));
    }
    let at = (leaf_no as usize - 1) * PS;
    data[at..at + PS].copy_from_slice(&leaf);
    data[28..32].copy_from_slice(&leaf_no.to_be_bytes());
    std::fs::write(path, data).unwrap();
}

// Found by the independent review of ISO-F2: a count is one SQLite step,
// which the progress handler never stops. A cookie table whose b-tree
// is a chain of pages each pointing hundreds of times at the next made it
// run for good. Reading it is refused within the read's deadline.
#[test]
fn a_guest_cookie_table_that_loops_its_pages_is_refused_in_time() {
    use dine::chrome_profile::Archive;
    let dir = chrome_dir(&[("github.com", false)]);
    cookies_as_a_page_chain(&dir.join("Default/Cookies"));
    let t = std::time::Instant::now();
    let r = Archive::from_dir(&dir).and_then(|a| {
        a.cookies()?;
        a.with_cookies(&[])?;
        Ok(())
    });
    assert!(r.is_err(), "{r:?}");
    assert!(
        t.elapsed() < std::time::Duration::from_secs(20),
        "{:?}",
        t.elapsed()
    );
    let _ = std::fs::remove_dir_all(dir);
}
