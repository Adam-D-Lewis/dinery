//! A real dined: a sandbox that fails lands in the owner's bell once, across
//! a restart; the SMTP password is kept apart from the profile and the
//! credentials; and "Send test email" reports what the server did.

use dine::model::Workspace;
use dine::store::Store;
use dine::wire::{read_frame, write_frame};
use dine_proto::notify::{EventKind, Prefs, Security, Smtp};
use dine_proto::{AgentStatus, Harness, Policy, Request, Response};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};
use tokio::net::UnixStream;

const WS: &str = "cccc0003";

struct Dined(Child);

impl Drop for Dined {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn home(name: &str) -> PathBuf {
    let home = std::env::temp_dir().join(format!("dine-notify-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    let data = home.join("data");
    std::fs::create_dir_all(&data).unwrap();
    let key = iroh::SecretKey::generate();
    crate::common::plant_identity(&home, &key);
    let fleet = dine::fleet::Fleet::genesis(&key, "lab", "https://relay.example.net", 1);
    std::fs::write(data.join("fleet.json"), serde_json::to_vec(&fleet).unwrap()).unwrap();
    let msb = home.join("msb");
    std::fs::write(&msb, "#!/bin/sh\nexit 1\n").unwrap();
    std::fs::set_permissions(&msb, std::fs::Permissions::from_mode(0o755)).unwrap();
    home
}

/// A workspace left half-created: dined tries to create it again when it
/// starts, and the stand-in msb fails that. Its agent has `name`, if given.
fn half_created(home: &Path, name: Option<&str>) {
    let w: Workspace = serde_json::from_value(serde_json::json!({
        "id": WS,
        "name": WS,
        "state": "creating",
        "detail": null,
        "projects": [],
        "agents": [{
            "index": 0,
            "harness": Harness::Claude,
            "prompt": "Fix the login page\nIt breaks on Safari.",
            "name": name,
            "session_id": "s",
            "cwd": "/workspace",
            "status": AgentStatus::Starting,
        }],
        "policy": Policy::default(),
        "pending_policy": false,
        "recovery": null,
        "browser": false,
        "parent": null,
    }))
    .unwrap();
    Store::open(home.join("data/workspaces"))
        .unwrap()
        .save(&w)
        .unwrap();
}

fn start(home: &Path) -> Dined {
    Dined(
        Command::new(env!("CARGO_BIN_EXE_dine"))
            .arg("daemon")
            .env("DINE_HOME", home)
            .env("DINE_GUEST", home.join("no-guest"))
            .env("DINE_BACKEND", "msb")
            .env("DINE_MSB", home.join("msb"))
            .env("MSB_HOME", home)
            .env("DINE_RELAY", "https://relay.example.net")
            .spawn()
            .unwrap(),
    )
}

async fn ask(home: &Path, req: &Request) -> Response {
    let sock = home.join("dined.sock");
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut s = loop {
        match UnixStream::connect(&sock).await {
            Ok(s) => break s,
            Err(_) if Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(50)).await
            }
            Err(e) => panic!("dined did not start: {e}"),
        }
    };
    write_frame(&mut s, req).await.unwrap();
    read_frame(&mut s).await.unwrap()
}

async fn inbox(home: &Path) -> Vec<dine_proto::notify::InboxItem> {
    match ask(home, &Request::Inbox).await {
        Response::Inbox { items } => items,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_failed_sandbox_reaches_the_owners_bell_once_even_across_a_restart() {
    let home = home("bell");
    half_created(&home, None);
    let d = start(&home);
    let deadline = Instant::now() + Duration::from_secs(20);
    let items = loop {
        let items = inbox(&home).await;
        if !items.is_empty() || Instant::now() > deadline {
            break items;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    assert_eq!(items.len(), 1, "{items:?}");
    let n = &items[0].notice;
    assert_eq!(n.kind, EventKind::SandboxFailed);
    assert_eq!(n.title, "Fix the login page", "named as the app names it");
    assert!(n.link.ends_with(&format!("/{WS}")), "{}", n.link);
    assert!(!n.text.is_empty(), "says why");
    assert!(!items[0].read);

    assert_eq!(
        ask(&home, &Request::InboxRead { ids: vec![] }).await,
        Response::Ok
    );
    drop(d);
    let _d = start(&home);
    tokio::time::sleep(Duration::from_secs(4)).await;
    let items = inbox(&home).await;
    assert_eq!(items.len(), 1, "not again after a restart: {items:?}");
    assert!(items[0].read, "and still read");
}

/// A notice names an agent by the name its owner gave it, not its prompt.
#[tokio::test]
async fn a_named_agent_s_notice_is_titled_by_its_name() {
    let home = home("named");
    half_created(&home, Some("Login fixes"));
    let _d = start(&home);
    let deadline = Instant::now() + Duration::from_secs(20);
    let items = loop {
        let items = inbox(&home).await;
        if !items.is_empty() || Instant::now() > deadline {
            break items;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0].notice.title, "Login fixes");
}

#[tokio::test]
async fn a_connection_token_near_its_end_date_reaches_the_owners_bell() {
    let home = home("expiry");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    dine::vault::Vault::on(std::sync::Arc::new(state_db(&home)))
        .add(dine::vault::Credential {
            name: "cloudflare-example-co-token".into(),
            env: "CLOUDFLARE_API_TOKEN".into(),
            hosts: vec!["api.cloudflare.com".into()],
            value: "placeholder-cf-token".into(),
            headers: vec!["Authorization".into()],
            connection: Some(dine::vault::Connection {
                provider: "cloudflare".into(),
                account: "Example Co".into(),
                token_scope: Some("token".into()),
                expires: Some(now + 3 * 86_400),
                ..Default::default()
            }),
            ..Default::default()
        })
        .unwrap();
    let _d = start(&home);
    let deadline = Instant::now() + Duration::from_secs(20);
    let items = loop {
        let items = inbox(&home).await;
        if !items.is_empty() || Instant::now() > deadline {
            break items;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    assert_eq!(items.len(), 1, "{items:?}");
    let n = &items[0].notice;
    assert_eq!(n.kind, EventKind::ConnectionExpired);
    assert!(n.title.contains("Cloudflare"), "{}", n.title);
    assert!(n.text.contains("expires on"), "{}", n.text);
    assert!(n.link.starts_with("/settings/connectors"), "{}", n.link);
    assert!(!n.text.contains("placeholder-cf-token"));
}

fn smtp(port: u16, user: &str) -> Smtp {
    Smtp {
        host: "127.0.0.1".into(),
        port,
        security: Security::StartTls,
        username: user.into(),
        from: "dine@example.com".into(),
        machine: String::new(),
    }
}

#[tokio::test]
async fn the_smtp_password_is_sealed_on_the_control_plane_and_the_test_email_says_what_went_wrong()
{
    let home = home("smtp");
    let _d = start(&home);
    let r = ask(
        &home,
        &Request::SmtpSet {
            smtp: Some(smtp(2525, "alice@example.com")),
            password: None,
        },
    )
    .await;
    match r {
        Response::Error { message } => assert!(message.contains("password"), "{message}"),
        other => panic!("a server with a user name needs a password: {other:?}"),
    }

    // A fake server that offers no STARTTLS.
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for c in l.incoming() {
            let mut c = c.unwrap();
            c.write_all(b"220 hi\r\n").unwrap();
            let mut r = BufReader::new(c.try_clone().unwrap());
            let mut line = String::new();
            while r.read_line(&mut line).unwrap_or(0) > 0 {
                if line.starts_with("EHLO") {
                    c.write_all(b"250-hi\r\n250 AUTH PLAIN\r\n").unwrap();
                }
                line.clear();
            }
        }
    });
    let secret = "pw-0f9c2e7a51";
    let r = ask(
        &home,
        &Request::SmtpSet {
            smtp: Some(smtp(port, "alice@example.com")),
            password: Some(secret.into()),
        },
    )
    .await;
    let Response::Notify { settings } = r else {
        panic!("{r:?}")
    };
    assert!(settings.password_here);
    assert_eq!(settings.smtp.as_ref().map(|s| s.port), Some(port));
    assert!(
        !settings.smtp.as_ref().unwrap().machine.is_empty(),
        "this machine sends"
    );

    // Sealed in the control plane's database, and nowhere plain on disk.
    assert_eq!(
        state_db(&home)
            .secret_get("smtp-password")
            .unwrap()
            .as_deref(),
        Some(secret)
    );
    for e in std::fs::read_dir(home.join("data")).unwrap().flatten() {
        let bytes = std::fs::read(e.path()).unwrap_or_default();
        assert!(
            !bytes.windows(secret.len()).any(|x| x == secret.as_bytes()),
            "{} holds the password",
            e.path().display()
        );
    }
    let profile = serde_json::to_string(&ask(&home, &Request::ProfileGet).await).unwrap();
    assert!(!profile.contains(secret), "the profile travels the fleet");
    let creds = serde_json::to_string(&ask(&home, &Request::CredList).await).unwrap();
    assert!(
        !creds.contains("smtp"),
        "never a credential a sandbox can be given: {creds}"
    );

    match ask(&home, &Request::SmtpTest).await {
        Response::Error { message } => assert!(message.contains("address"), "{message}"),
        other => panic!("no address yet: {other:?}"),
    }
    let prefs = Prefs {
        address: Some("alice@example.com".into()),
        ..Default::default()
    };
    let r = ask(&home, &Request::NotifySet { prefs }).await;
    let Response::Notify { settings } = r else {
        panic!("{r:?}")
    };
    assert_eq!(settings.address.as_deref(), Some("alice@example.com"));
    match ask(&home, &Request::SmtpTest).await {
        Response::Error { message } => assert!(message.contains("STARTTLS"), "{message}"),
        other => panic!("the server offers no STARTTLS: {other:?}"),
    }

    let r = ask(
        &home,
        &Request::SmtpSet {
            smtp: None,
            password: None,
        },
    )
    .await;
    assert!(matches!(r, Response::Notify { settings } if settings.smtp.is_none()));
    assert_eq!(
        state_db(&home).secret_get("smtp-password").unwrap(),
        None,
        "turning email off forgets the password"
    );
}

fn state_db(home: &std::path::Path) -> dine::state::Db {
    let key = dine::state::Key::load(&dine::state::KeySource {
        credentials_dir: None,
        file: home.join("db.key"),
        data_dir: home.join("data"),
    })
    .unwrap();
    dine::state::Db::open(&home.join("data/state.db"), key).unwrap()
}
