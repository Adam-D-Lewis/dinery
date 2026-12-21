//! docs/pairing.md against a real dined over iroh: a device that is not
//! in the fleet asks on the pair ALPN, shows a code, and is let in when
//! someone signed in picks that code; or it brings a one-time code
//! someone signed in made. It may ask nothing else.

use crate::common;
use common::{Dine, udp_ports};
use dine_proto::{Request, Response};
use iroh::endpoint::{Connection, presets};
use iroh::{Endpoint, EndpointAddr, RelayMode, SecretKey};
use std::time::Duration;

fn fake_msb() -> (Vec<(String, String)>, std::path::PathBuf) {
    let msb = std::env::temp_dir().join(format!(
        "dine-pairing-msb-{}-{}",
        std::process::id(),
        common::unique()
    ));
    std::fs::create_dir_all(&msb).unwrap();
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake-msb.sh").to_owned();
    let env = vec![
        ("DINE_BACKEND".into(), "msb".into()),
        ("DINE_MSB".into(), script.clone()),
        ("DINE_GUEST".into(), script),
        ("FAKE_MSB".into(), msb.display().to_string()),
        ("MSB_HOME".into(), msb.display().to_string()),
    ];
    (env, msb)
}

/// A fleet of just dined's machine, saved before it starts, so it needs no
/// relay to come up.
fn alone(home: &std::path::Path) {
    let data = home.join("data");
    std::fs::create_dir_all(&data).unwrap();
    let key = crate::common::machine_key(home);
    let fleet = dine::fleet::Fleet::genesis(&key, "test", "https://relay.example.invalid./", 1);
    std::fs::write(data.join("fleet.json"), serde_json::to_vec(&fleet).unwrap()).unwrap();
}

/// A connection and the endpoint it lives on, which must outlive it.
struct Link(#[allow(dead_code)] Endpoint, Connection);

impl std::ops::Deref for Link {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        &self.1
    }
}

async fn dial(d: &Dine, key: &SecretKey, alpn: &[u8]) -> anyhow::Result<Link> {
    let me: iroh::PublicKey = match d.request(Request::Fleet).await {
        Response::Fleet { machines, .. } => machines[0].id.parse().unwrap(),
        r => panic!("{r:?}"),
    };
    let mut addr = EndpointAddr::new(me);
    for p in udp_ports(d.pid()) {
        addr = addr.with_ip_addr(([127, 0, 0, 1], p).into());
    }
    let ep = Endpoint::builder(presets::Minimal)
        .secret_key(key.clone())
        .relay_mode(RelayMode::Disabled)
        .bind()
        .await?;
    let conn = tokio::time::timeout(Duration::from_secs(10), ep.connect(addr, alpn)).await??;
    Ok(Link(ep, conn))
}

async fn ask(conn: &Connection, req: Request) -> Response {
    let r = async {
        dine::client::Client::from_stream(dine::net::open_stream(conn).await?)
            .request(&req)
            .await
    };
    match tokio::time::timeout(Duration::from_secs(10), r).await {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => Response::Error {
            message: format!("{e:#}"),
        },
        Err(_) => Response::Error {
            message: "no answer".into(),
        },
    }
}

/// Whether `key` may list agents on the client ALPN: it is in the fleet.
async fn admitted(d: &Dine, key: &SecretKey) -> bool {
    match dial(d, key, dine::net::CLIENT_ALPN).await {
        Ok(c) => matches!(ask(&c, Request::List).await, Response::Workspaces { .. }),
        Err(_) => false,
    }
}

fn status(r: Response) -> String {
    match r {
        Response::PairStatus { status } => status,
        other => panic!("{other:?}"),
    }
}

fn error(r: Response) -> String {
    match r {
        Response::Error { message } => message,
        other => panic!("an error, not {other:?}"),
    }
}

/// The device asks on the pair ALPN; returns its device code and user code.
async fn start(pair: &Link, name: &str) -> (String, String) {
    match ask(pair, Request::PairStart { name: name.into() }).await {
        Response::PairStarted {
            device_code,
            user_code,
            ..
        } => (device_code, user_code),
        other => panic!("started: {other:?}"),
    }
}

/// Polls until the machine answers something other than "pending",
/// keeping to the interval (RFC 8628).
async fn settled(pair: &Link, device_code: &str) -> String {
    for _ in 0..6 {
        tokio::time::sleep(Duration::from_millis(5100)).await;
        let s = status(
            ask(
                pair,
                Request::PairPoll {
                    device_code: device_code.into(),
                },
            )
            .await,
        );
        if s != "authorization_pending" {
            return s;
        }
    }
    "authorization_pending".into()
}

#[tokio::test]
async fn a_device_is_let_in_by_the_code_it_shows_and_the_owner_hears_of_it() {
    let (env, msb) = fake_msb();
    let mut d = Dine::start_with(env, alone);
    let phone = SecretKey::generate();
    let pair = dial(&d, &phone, dine::net::PAIR_ALPN).await.unwrap();

    // A newcomer may ask to join and nothing else.
    assert_eq!(error(ask(&pair, Request::List).await), "not allowed");
    assert_eq!(error(ask(&pair, Request::PairInvite).await), "not allowed");
    assert!(!admitted(&d, &phone).await);

    let (device_code, user_code) = start(&pair, "iPhone app").await;
    // Nothing is shown to anyone until someone types the code.
    let typed = format!("{}-{}", &user_code[..4], &user_code[4..]).to_lowercase();
    let Response::Pairing { pairing } = d
        .request(Request::PairLookup {
            code: typed.clone(),
        })
        .await
    else {
        panic!("looked up")
    };
    assert_eq!(pairing.name, "iPhone app");
    assert_eq!(pairing.key, phone.public().to_string());
    assert_eq!(pairing.user_code, user_code);
    let r = d
        .request(Request::PairDecide {
            code: typed,
            approve: true,
            key: None,
        })
        .await;
    assert!(matches!(r, Response::Ok), "{r:?}\n{}", d.log());

    assert_eq!(settled(&pair, &device_code).await, "admitted");
    assert!(
        admitted(&d, &phone).await,
        "the phone signs in with its own key"
    );
    let Response::Inbox { items } = d.request(Request::Inbox).await else {
        panic!("inbox")
    };
    assert!(
        items.iter().any(|i| i.notice.title == "iPhone app"
            && i.notice.kind == dine_proto::notify::EventKind::DeviceAdded),
        "the owner hears a device was added: {items:?}"
    );

    d.signal(rustix::process::Signal::KILL);
    let _ = std::fs::remove_dir_all(&msb);
}

/// The first device of a fleet of one has nobody signed in to approve it:
/// the owner at the machine types its code into the terminal instead.
#[tokio::test]
async fn the_owner_approves_a_device_from_the_terminal_by_its_code() {
    let (env, msb) = fake_msb();
    let mut d = Dine::start_with(env, alone);
    let laptop = SecretKey::generate();
    let pair = dial(&d, &laptop, dine::net::PAIR_ALPN).await.unwrap();
    let (device_code, user_code) = start(&pair, "Firefox on Linux").await;
    let shown = format!("{}-{}", &user_code[..4], &user_code[4..]);

    let out = d.cli(&["device", "approve", &shown]);
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{said}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        said.contains("Firefox on Linux"),
        "names the device it let in: {said}"
    );
    assert_eq!(settled(&pair, &device_code).await, "admitted");
    assert!(admitted(&d, &laptop).await);

    let again = d.run(&["device", "approve", &shown], "");
    assert!(!again.status.success(), "a used code lets nobody else in");
    assert!(
        String::from_utf8_lossy(&again.stderr).contains("no device is waiting with that code"),
        "{}",
        String::from_utf8_lossy(&again.stderr)
    );

    d.signal(rustix::process::Signal::KILL);
    let _ = std::fs::remove_dir_all(&msb);
}

#[tokio::test]
async fn a_wrong_or_refused_code_lets_nobody_in() {
    let (env, msb) = fake_msb();
    let mut d = Dine::start_with(env, alone);
    let phone = SecretKey::generate();
    let pair = dial(&d, &phone, dine::net::PAIR_ALPN).await.unwrap();
    let (device_code, user_code) = start(&pair, "iPhone app").await;

    let wrong = if user_code == "BCDFGHJK" {
        "CDFGHJKL"
    } else {
        "BCDFGHJK"
    };
    let e = error(d.request(Request::PairLookup { code: wrong.into() }).await);
    assert!(e.contains("no device is waiting with that code"), "{e}");
    let e = error(
        d.request(Request::PairDecide {
            code: wrong.into(),
            approve: true,
            key: None,
        })
        .await,
    );
    assert!(e.contains("no device is waiting with that code"), "{e}");

    let r = d
        .request(Request::PairDecide {
            code: user_code.clone(),
            approve: false,
            key: None,
        })
        .await;
    assert!(matches!(r, Response::Ok), "{r:?}");
    assert_eq!(settled(&pair, &device_code).await, "access_denied");
    assert!(!admitted(&d, &phone).await);

    d.signal(rustix::process::Signal::KILL);
    let _ = std::fs::remove_dir_all(&msb);
}

#[tokio::test]
async fn a_scanned_code_is_confirmed_by_whoever_showed_it() {
    let (env, msb) = fake_msb();
    let mut d = Dine::start_with(env, alone);
    let Response::PairInvited {
        token,
        expires_secs,
    } = d.request(Request::PairInvite).await
    else {
        panic!("invited")
    };
    assert_eq!(expires_secs, 300);
    let status = |r: Response| match r {
        Response::PairInviteStatus { pairing } => pairing,
        other => panic!("{other:?}"),
    };
    assert_eq!(
        status(
            d.request(Request::PairInviteStatus {
                token: token.clone()
            })
            .await
        ),
        None
    );

    // The phone scans it and shows a code; whoever showed the QR code
    // sees that phone and that code, and nothing is let in yet.
    let phone = SecretKey::generate();
    let pair = dial(&d, &phone, dine::net::PAIR_ALPN).await.unwrap();
    let Response::PairStarted {
        device_code,
        user_code,
        ..
    } = ask(
        &pair,
        Request::PairRedeem {
            token: token.clone(),
            name: "iPhone app".into(),
        },
    )
    .await
    else {
        panic!("started")
    };
    let seen = status(
        d.request(Request::PairInviteStatus {
            token: token.clone(),
        })
        .await,
    )
    .unwrap();
    assert_eq!(
        (seen.key, seen.user_code.clone()),
        (phone.public().to_string(), user_code.clone())
    );
    assert!(!admitted(&d, &phone).await, "not before it is approved");

    // Someone else who saw the QR code gets nothing.
    let thief = SecretKey::generate();
    let other = dial(&d, &thief, dine::net::PAIR_ALPN).await.unwrap();
    let e = error(
        ask(
            &other,
            Request::PairRedeem {
                token,
                name: "iPhone app".into(),
            },
        )
        .await,
    );
    assert!(e.contains("used already or has expired"), "{e}");

    let r = d
        .request(Request::PairDecide {
            code: seen.user_code,
            approve: true,
            key: None,
        })
        .await;
    assert!(matches!(r, Response::Ok), "{r:?}");
    assert_eq!(settled(&pair, &device_code).await, "admitted");
    assert!(admitted(&d, &phone).await);
    assert!(!admitted(&d, &thief).await);

    d.signal(rustix::process::Signal::KILL);
    let _ = std::fs::remove_dir_all(&msb);
}

/// Devices added at the same moment are each let in, and all of them are
/// still in the fleet after dined restarts.
#[tokio::test]
async fn devices_added_at_once_are_all_let_in() {
    let (env, msb) = fake_msb();
    let mut d = Dine::start_with(env, alone);
    let keys: Vec<SecretKey> = (0..16).map(|_| SecretKey::generate()).collect();
    std::thread::scope(|s| {
        for (i, key) in keys.iter().enumerate() {
            let d = &d;
            s.spawn(move || d.add_device(key, &format!("laptop {i}")));
        }
    });
    d.crash_and_restart_after(|_| {});
    let Response::Fleet { clients, .. } = d.request(Request::Fleet).await else {
        panic!("no fleet")
    };
    for key in &keys {
        let id = key.public().to_string();
        assert!(
            clients.iter().any(|c| c.id == id),
            "{id} is missing: {clients:?}"
        );
    }
    d.signal(rustix::process::Signal::KILL);
    let _ = std::fs::remove_dir_all(&msb);
}

#[tokio::test]
async fn removing_a_device_removes_the_devices_it_let_in() {
    let (env, msb) = fake_msb();
    let mut d = Dine::start_with(env, alone);
    // A phone already in the fleet lets a tablet in.
    let phone = SecretKey::generate();
    let r = d
        .request(Request::AddClient {
            key: phone.public().to_string(),
            name: "phone".into(),
            gateway: false,
        })
        .await;
    assert!(matches!(r, Response::Ok), "{r:?}");
    let tablet = SecretKey::generate();
    let pair = dial(&d, &tablet, dine::net::PAIR_ALPN).await.unwrap();
    let (_, user_code) = start(&pair, "tablet").await;
    let client = dial(&d, &phone, dine::net::CLIENT_ALPN).await.unwrap();
    let r = ask(
        &client,
        Request::PairDecide {
            code: user_code,
            approve: true,
            key: None,
        },
    )
    .await;
    assert!(matches!(r, Response::Ok), "{r:?}\n{}", d.log());
    assert!(admitted(&d, &tablet).await);

    // The phone is stolen: signing it out signs out what it let in.
    let r = d
        .request(Request::Revoke {
            id: phone.public().to_string(),
        })
        .await;
    assert!(matches!(r, Response::Ok), "{r:?}");
    assert!(!admitted(&d, &phone).await);
    assert!(
        !admitted(&d, &tablet).await,
        "the tablet left with the phone\n{}",
        d.log()
    );

    d.signal(rustix::process::Signal::KILL);
    let _ = std::fs::remove_dir_all(&msb);
}

#[tokio::test]
async fn an_idle_pair_connection_is_closed() {
    let (env, msb) = fake_msb();
    let mut d = Dine::start_with(env, alone);
    let idle = dial(&d, &SecretKey::generate(), dine::net::PAIR_ALPN)
        .await
        .unwrap();
    let closed = tokio::time::timeout(Duration::from_secs(25), idle.closed()).await;
    assert!(
        closed.is_ok(),
        "a pair connection that asks nothing keeps no slot"
    );

    d.signal(rustix::process::Signal::KILL);
    let _ = std::fs::remove_dir_all(&msb);
}

/// A sign-in gateway passes on a listed person's request (`AsUser`): a
/// device it lets in that way still leaves with it.
#[tokio::test]
async fn a_device_speaking_for_a_person_is_still_the_approver_it_is() {
    use dine_proto::profile::{ProfileChange, Role};
    let (env, msb) = fake_msb();
    let mut d = Dine::start_with(env, alone);
    let r = d
        .request(Request::ProfileUpdate {
            change: ProfileChange::SetUser {
                email: "alice@example.com".into(),
                role: Role::Owner,
            },
        })
        .await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    let phone = SecretKey::generate();
    let r = d
        .request(Request::AddClient {
            key: phone.public().to_string(),
            name: "phone".into(),
            gateway: true,
        })
        .await;
    assert!(matches!(r, Response::Ok), "{r:?}");
    let as_alice = |r: Request| Request::AsUser {
        email: "alice@example.com".into(),
        role: Role::Owner,
        request: Box::new(r),
        profile_head: None,
    };
    let client = dial(&d, &phone, dine::net::CLIENT_ALPN).await.unwrap();
    let Response::PairInvited { token, .. } = ask(&client, as_alice(Request::PairInvite)).await
    else {
        panic!("invited")
    };
    let tablet = SecretKey::generate();
    let pair = dial(&d, &tablet, dine::net::PAIR_ALPN).await.unwrap();
    let Response::PairStarted { user_code, .. } = ask(
        &pair,
        Request::PairRedeem {
            token,
            name: "tablet".into(),
        },
    )
    .await
    else {
        panic!("started")
    };
    let r = ask(
        &client,
        as_alice(Request::PairDecide {
            code: user_code,
            approve: true,
            key: None,
        }),
    )
    .await;
    assert!(matches!(r, Response::Ok), "{r:?}\n{}", d.log());
    assert!(admitted(&d, &tablet).await);

    let r = d
        .request(Request::Revoke {
            id: phone.public().to_string(),
        })
        .await;
    assert!(matches!(r, Response::Ok), "{r:?}");
    assert!(
        !admitted(&d, &tablet).await,
        "the tablet left with the phone\n{}",
        d.log()
    );

    d.signal(rustix::process::Signal::KILL);
    let _ = std::fs::remove_dir_all(&msb);
}

/// Starts a fleet of one, its control plane in LAN-open mode, with
/// `people` listed as owners.
async fn lan_open_with(people: &[&str]) -> (Dine, std::path::PathBuf) {
    let (mut env, msb) = fake_msb();
    env.push(("DINE_LAN_ORIGINS".into(), common::ws::ORIGIN.into()));
    let d = Dine::start_activated(env, alone);
    for p in people {
        d.list_owner(p);
    }
    (d, msb)
}

/// A new device asks on the pair ALPN; `email`, signed in through the
/// LAN-open port, approves it by the code it shows.
async fn let_in_through_lan(d: &Dine, email: &str, device: &SecretKey) -> Link {
    let pair = dial(d, device, dine::net::PAIR_ALPN).await.unwrap();
    let Response::PairStarted { user_code, .. } = ask(
        &pair,
        Request::PairStart {
            name: "laptop".into(),
        },
    )
    .await
    else {
        panic!("started")
    };
    let web = |r: Request| common::ws::request_as(d.lan_addr(), email, r);
    let Response::Pairing { pairing } = web(Request::PairLookup {
        code: user_code.clone(),
    })
    .await
    else {
        panic!("looked up")
    };
    let r = web(Request::PairDecide {
        code: user_code,
        approve: true,
        key: Some(pairing.key),
    })
    .await;
    assert!(matches!(r, Response::Ok), "{r:?}\n{}", d.log());
    assert!(admitted(d, device).await, "{}", d.log());
    pair
}

/// The key of the control plane's LAN gateway, from the fleet list.
async fn gateway_of(d: &Dine) -> String {
    match d.request(Request::Fleet).await {
        Response::Fleet { clients, .. } => clients
            .into_iter()
            .find(|c| c.name.ends_with("LAN gateway"))
            .map(|c| c.id)
            .expect("a LAN gateway"),
        r => panic!("{r:?}"),
    }
}

async fn wait_gone(d: &Dine, key: &SecretKey) -> bool {
    let until = std::time::Instant::now() + Duration::from_secs(20);
    while std::time::Instant::now() < until {
        if !admitted(d, key).await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    false
}

/// AUTH-3: bob, an owner, lets his laptop in through the sign-in proxy;
/// alice removes bob. The laptop goes with him: a removed person keeps no
/// device of the fleet's.
#[tokio::test]
async fn removing_a_person_removes_the_devices_they_let_in() {
    use dine_proto::profile::ProfileChange;
    let (d, msb) = lan_open_with(&["alice@example.com", "bob@example.com"]).await;
    let laptop = SecretKey::generate();
    let _pair = let_in_through_lan(&d, "bob@example.com", &laptop).await;
    let r = d
        .request(Request::ProfileUpdate {
            change: ProfileChange::RemoveUser {
                email: "bob@example.com".into(),
            },
        })
        .await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    assert!(
        wait_gone(&d, &laptop).await,
        "bob's laptop stayed after he was removed\n{}",
        d.log()
    );
    let _ = std::fs::remove_dir_all(&msb);
}

/// AUTH-3: a device a person let in through this machine's own LAN-open
/// port leaves when the gateway is revoked.
#[tokio::test]
async fn revoking_the_gateway_removes_what_people_let_in_here() {
    let (d, msb) = lan_open_with(&["alice@example.com"]).await;
    let laptop = SecretKey::generate();
    let _pair = let_in_through_lan(&d, "alice@example.com", &laptop).await;
    let gateway = gateway_of(&d).await;
    let r = d.request(Request::Revoke { id: gateway }).await;
    assert!(matches!(r, Response::Ok), "{r:?}");
    assert!(
        wait_gone(&d, &laptop).await,
        "the laptop stayed after the gateway it came through was revoked\n{}",
        d.log()
    );
    let _ = std::fs::remove_dir_all(&msb);
}

/// AUTH-4: a plain device speaks for no person: `AsUser` is a sign-in
/// gateway's only.
#[tokio::test]
async fn a_plain_device_cannot_speak_for_a_person() {
    use dine_proto::profile::{ProfileChange, Role};
    let (env, msb) = fake_msb();
    let d = Dine::start_with(env, alone);
    for (email, role) in [
        ("alice@example.com", Role::Owner),
        ("bob@example.com", Role::Member),
    ] {
        let r = d
            .request(Request::ProfileUpdate {
                change: ProfileChange::SetUser {
                    email: email.into(),
                    role,
                },
            })
            .await;
        assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    }
    let phone = SecretKey::generate();
    let r = d
        .request(Request::AddClient {
            key: phone.public().to_string(),
            name: "phone".into(),
            gateway: false,
        })
        .await;
    assert!(matches!(r, Response::Ok), "{r:?}");
    let client = dial(&d, &phone, dine::net::CLIENT_ALPN).await.unwrap();
    let r = ask(
        &client,
        Request::AsUser {
            email: "bob@example.com".into(),
            role: Role::Member,
            request: Box::new(Request::CredList),
            profile_head: None,
        },
    )
    .await;
    assert!(
        error(r).contains("only a sign-in gateway"),
        "a plain device spoke for bob"
    );
    let _ = std::fs::remove_dir_all(&msb);
}
