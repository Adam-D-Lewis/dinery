//! A self-hosted iroh-relay asks dined who may use it (`access = http` in
//! its config), and `dine relay set` moves the whole fleet onto it. Against
//! a real dined with a stand-in `msb` and no network.
use crate::common;
use common::fake::World;
use dine_proto::{Request, Response};
use iroh::SecretKey;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::process::Command;
use std::time::{Duration, Instant};

const OWN_RELAY: &str = "https://relay.example.com";

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

struct Relayed {
    w: World,
    port: u16,
}

fn world() -> Relayed {
    let port = free_port();
    let w = World::start_with(vec![(
        "DINE_RELAY_ACCESS".into(),
        format!("127.0.0.1:{port}"),
    )]);
    Relayed { w, port }
}

impl Relayed {
    /// Sends `head` as is and returns (status code, body).
    fn send(&self, head: &str) -> (u16, String) {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut conn = loop {
            match TcpStream::connect(("127.0.0.1", self.port)) {
                Ok(c) => break c,
                Err(e) => {
                    assert!(Instant::now() < deadline, "{e}\n{}", self.w.d.log());
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        };
        conn.set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        conn.write_all(head.as_bytes()).unwrap();
        let mut out = String::new();
        conn.read_to_string(&mut out).unwrap();
        let status = out
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let body = out.split_once("\r\n\r\n").map_or("", |(_, b)| b).to_owned();
        (status, body)
    }

    /// The request iroh-relay sends for an endpoint that connects to it.
    fn check(&self, id: &str) -> (u16, String) {
        self.send(&format!(
            "POST /relay-access HTTP/1.1\r\nhost: 127.0.0.1:{}\r\nx-iroh-endpoint-id: {id}\r\nx-iroh-nodeid: {id}\r\ncontent-length: 0\r\naccept: */*\r\n\r\n",
            self.port
        ))
    }

    fn admitted(&self, id: &str) -> bool {
        self.check(id) == (200, "true".into())
    }

    fn cli_ok(&self, args: &[&str]) -> String {
        let out = self.w.d.cli(args);
        assert!(
            out.status.success(),
            "{args:?}: {}\n{}",
            String::from_utf8_lossy(&out.stderr),
            self.w.d.log()
        );
        String::from_utf8(out.stdout).unwrap()
    }
}

#[tokio::test]
async fn the_relay_admits_the_fleets_machines_and_devices() {
    let r = world();
    let machine = r.w.d.machine().await;
    let phone = SecretKey::generate();
    r.w.d.add_device(&phone, "phone");

    assert!(r.admitted(&machine.id), "{}", r.w.d.log());
    assert!(r.admitted(&phone.public().to_string()));
}

/// A key the fleet does not know is refused, the first one too: the
/// relay is not open to anyone but the fleet (docs/design/exposure.md).
#[tokio::test]
async fn the_relay_refuses_a_key_the_fleet_does_not_know() {
    let r = world();
    let _ = r.w.d.machine().await;
    for _ in 0..3 {
        let stranger = SecretKey::generate().public().to_string();
        assert_eq!(r.check(&stranger), (403, "false".into()));
    }
}

/// The owner at the machine lets one named key on for a while, so a new
/// machine can join through the relay; nobody else gets on with it.
#[tokio::test]
async fn a_key_the_owner_admits_by_name_gets_on() {
    let r = world();
    let _ = r.w.d.machine().await;
    let newcomer = SecretKey::generate().public().to_string();
    assert!(!r.admitted(&newcomer));
    r.cli_ok(&["relay", "admit", &newcomer, "--minutes", "5"]);
    assert!(r.admitted(&newcomer));
    assert!(!r.admitted(&SecretKey::generate().public().to_string()));
}

#[tokio::test]
async fn a_revoked_device_is_refused_at_once() {
    let r = world();
    let phone = SecretKey::generate();
    r.w.d.add_device(&phone, "phone");
    let id = phone.public().to_string();
    assert!(r.admitted(&id));

    r.cli_ok(&["revoke", &id]);
    assert!(!r.admitted(&id), "the very next check refuses it");
}

#[tokio::test]
async fn a_malformed_check_is_refused() {
    let r = world();
    let machine = r.w.d.machine().await;
    let host = format!("host: 127.0.0.1:{}", r.port);
    for head in [
        // No endpoint id.
        format!("POST /relay-access HTTP/1.1\r\n{host}\r\ncontent-length: 0\r\n\r\n"),
        // Not a key.
        format!("POST /relay-access HTTP/1.1\r\n{host}\r\nx-iroh-endpoint-id: not-a-key\r\n\r\n"),
        // Two different ids.
        format!(
            "POST /relay-access HTTP/1.1\r\n{host}\r\nx-iroh-endpoint-id: {}\r\nx-iroh-endpoint-id: {}\r\n\r\n",
            machine.id,
            SecretKey::generate().public()
        ),
        // Not a POST.
        format!(
            "GET /relay-access HTTP/1.1\r\n{host}\r\nx-iroh-endpoint-id: {}\r\n\r\n",
            machine.id
        ),
        // Some other path.
        format!(
            "POST /other HTTP/1.1\r\n{host}\r\nx-iroh-endpoint-id: {}\r\n\r\n",
            machine.id
        ),
        // Not HTTP at all.
        "\x16\x03\x01garbage\r\n\r\n".into(),
    ] {
        let (status, body) = r.send(&head);
        assert!(
            !(status == 200 && body == "true"),
            "{head:?} got {status} {body:?}"
        );
    }
}

#[test]
fn the_access_check_listens_only_on_a_loopback_address() {
    let home = std::env::temp_dir().join(format!(
        "dine-relay-{}-{}",
        std::process::id(),
        common::unique()
    ));
    common::fake::offline_fleet(&home);
    let out = Command::new(common::BIN)
        .args(["daemon", "--relay-access", "0.0.0.0:7436"])
        .env("DINE_HOME", &home)
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "dined started: {err}");
    assert!(err.contains("loopback"), "{err}");
}

#[tokio::test]
async fn dine_relay_set_points_the_whole_fleet_at_one_relay() {
    let r = world();
    assert!(r.cli_ok(&["relay"]).contains("n0"), "the default");

    r.cli_ok(&["relay", "set", OWN_RELAY]);
    match r.w.d.request(Request::Fleet).await {
        Response::Fleet { relay, .. } => {
            assert_eq!(relay.as_deref(), Some(format!("{OWN_RELAY}/").as_str()))
        }
        other => panic!("{other:?}"),
    }
    let shown = r.cli_ok(&["relay"]);
    assert!(shown.contains(OWN_RELAY), "{shown}");
    // So an app that was closed during the move finds the fleet again.
    let config = r.cli_ok(&["web-config"]);
    let config: serde_json::Value = serde_json::from_str(&config).unwrap();
    assert_eq!(config["relay"], format!("{OWN_RELAY}/"));

    r.cli_ok(&["relay", "reset"]);
    match r.w.d.request(Request::Fleet).await {
        Response::Fleet { relay, .. } => assert_eq!(relay, None),
        other => panic!("{other:?}"),
    }
    let config: serde_json::Value = serde_json::from_str(&r.cli_ok(&["web-config"])).unwrap();
    assert!(config.get("relay").is_none(), "{config}");
}

#[tokio::test]
async fn a_fleet_relay_must_be_an_https_url() {
    let r = world();
    for bad in ["http://relay.example.com", "relay.example.com", "ftp://x"] {
        let out = Command::new(common::BIN)
            .args(["relay", "set", bad])
            .env("DINE_HOME", &r.w.d.home)
            .output()
            .unwrap();
        assert!(!out.status.success(), "{bad} was accepted");
        match r.w.d.request(Request::Fleet).await {
            Response::Fleet { relay, .. } => assert_eq!(relay, None, "{bad}"),
            other => panic!("{other:?}"),
        }
    }
}

/// The access check's port belongs to systemd (`dine-relay-access.socket`),
/// not to dined: while dined restarts, another local user cannot take it
/// and answer "yes" for everyone; the relay's check waits for the next
/// dined, which answers it.
#[tokio::test]
async fn nobody_else_can_answer_the_relays_check_while_dined_restarts() {
    let msb = common::TempDir::new("dine-fake-msb");
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake-msb.sh");
    let env = vec![
        ("DINE_GUEST".into(), script.display().to_string()),
        ("DINE_BACKEND".into(), "msb".into()),
        ("DINE_MSB".into(), script.display().to_string()),
        ("FAKE_MSB".into(), msb.display().to_string()),
        ("MSB_HOME".into(), msb.display().to_string()),
    ];
    let d = common::Dine::start_activated_relay(env, common::fake::offline_fleet);
    let addr = d.relay_access_addr();
    let r = Relayed {
        w: World::of(d, msb),
        port: addr.port(),
    };
    let machine = r.w.d.machine().await;
    assert!(r.admitted(&machine.id), "{}", r.w.d.log());

    let mut r = r;
    r.w.d.crash();
    let squatter = std::net::TcpListener::bind(addr);
    assert!(
        squatter.is_err(),
        "another process took {addr} while dined was down"
    );
    let stranger = SecretKey::generate().public().to_string();
    let port = r.port;
    let asked = std::thread::spawn(move || ask_on(port, &stranger));
    r.w.d.come_back();
    let (status, body) = asked.join().unwrap();
    assert_eq!((status, body.as_str()), (403, "false"), "{}", r.w.d.log());
    assert!(r.admitted(&machine.id), "the next dined answers");
}

/// The relay's check for `id` on `port`, as iroh-relay sends it: one
/// connection, which waits as long as it takes to be answered.
fn ask_on(port: u16, id: &str) -> (u16, String) {
    let mut conn = TcpStream::connect(("127.0.0.1", port)).unwrap();
    conn.set_read_timeout(Some(Duration::from_secs(60)))
        .unwrap();
    conn.write_all(
        format!(
            "POST /relay-access HTTP/1.1\r\nhost: 127.0.0.1:{port}\r\nx-iroh-endpoint-id: {id}\r\ncontent-length: 0\r\n\r\n"
        )
        .as_bytes(),
    )
    .unwrap();
    let mut out = String::new();
    let _ = conn.read_to_string(&mut out);
    let status = out
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let body = out.split_once("\r\n\r\n").map_or("", |(_, b)| b).to_owned();
    (status, body)
}
