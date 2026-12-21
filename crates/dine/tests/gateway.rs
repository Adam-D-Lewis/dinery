//! LAN-open forwarding to the fleet's other machines: which machine a
//! WebSocket names, what may be forwarded, and the gateway's own key.

use dine::authz::Principal;
use dine::fleet::Fleet;
use dine::gateway::{self, Route};
use dine::lan_open::target;
use dine_proto::frame::{FrameDecoder, encode};
use dine_proto::{PolicyChange, Request, Response};
use iroh::SecretKey;
use std::os::unix::fs::PermissionsExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const RELAY: &str = "https://relay.example.net/";

fn head(path: &str) -> Vec<u8> {
    format!("GET {path} HTTP/1.1\r\nHost: dine\r\nOrigin: http://127.0.0.1:8080\r\n\r\n")
        .into_bytes()
}

#[test]
fn a_websocket_names_its_machine_in_the_query_or_means_this_one() {
    let k = SecretKey::generate().public();
    assert_eq!(target(&head("/ws")), Ok(None));
    assert_eq!(target(&head("/ws?machine=")), Ok(None));
    assert_eq!(target(&head(&format!("/ws?machine={k}"))), Ok(Some(k)));
    assert_eq!(target(&head(&format!("/ws?v=1&machine={k}"))), Ok(Some(k)));
    assert!(target(&head("/ws?machine=not-a-key")).is_err());
    assert!(
        target(&head(&format!("/ws?machine={k}&machine={k}"))).is_err(),
        "one machine per WebSocket"
    );
}

struct World {
    me: SecretKey,
    other: SecretKey,
    phone: SecretKey,
    fleet: Fleet,
}

fn world() -> World {
    let me = SecretKey::generate();
    let other = SecretKey::generate();
    let phone = SecretKey::generate();
    let mut fleet = Fleet::genesis(&me, "a", RELAY, 1);
    fleet
        .add_machine(&me, other.public(), "b", RELAY, 2)
        .unwrap();
    fleet.add_client(&me, phone.public(), "phone", 3).unwrap();
    World {
        me,
        other,
        phone,
        fleet,
    }
}

#[test]
fn only_machines_of_the_fleet_are_forwarded_to() {
    let w = world();
    let members = w.fleet.members();
    let me = w.me.public();
    assert_eq!(gateway::resolve(None, &me, &members), Ok(Route::Here));
    assert_eq!(gateway::resolve(Some(me), &me, &members), Ok(Route::Here));
    match gateway::resolve(Some(w.other.public()), &me, &members) {
        Ok(Route::Forward(m)) => {
            assert_eq!(m.id, w.other.public().to_string());
            assert_eq!((m.name.as_str(), m.relay.as_str()), ("b", RELAY));
        }
        other => panic!("{other:?}"),
    }
    let stranger = SecretKey::generate().public();
    for not_a_machine in [stranger, w.phone.public()] {
        let r = gateway::resolve(Some(not_a_machine), &me, &members);
        assert!(
            matches!(&r, Err(m) if m.contains("not a machine of this fleet")),
            "{r:?}"
        );
    }
}

fn mount() -> Request {
    Request::UpdatePolicy {
        workspace: "abcd1234".parse().unwrap(),
        change: PolicyChange::Mount {
            host: "/home".into(),
            guest: "/mnt".into(),
            read_only: false,
        },
    }
}

#[test]
fn forwarded_requests_have_lan_open_rights_and_never_remove_a_machine() {
    let w = world();
    let machines = w.fleet.members().machines;
    let is_machine = |id: &str| machines.keys().any(|k| k.to_string() == id);
    for allowed in [
        Request::List,
        Request::Watch { usage: false },
        Request::Fleet,
        Request::Attach {
            agent: "abcd1234".parse().unwrap(),
        },
        Request::Tunnel {
            workspace: "abcd1234".parse().unwrap(),
            port: 8000,
        },
        Request::Revoke {
            id: w.phone.public().to_string(),
        },
    ] {
        assert_eq!(
            gateway::check(&Principal::LanOpen, &allowed, is_machine),
            Ok(()),
            "{allowed:?}"
        );
    }
    for refused in [
        Request::AddClient {
            key: w.phone.public().to_string(),
            name: "x".into(),
            gateway: false,
        },
        Request::CreateInvite,
        Request::Join { token: "t".into() },
        mount(),
        Request::SyncFleet {
            fleet: "{}".into(),
            profile_head: None,
            schedules: None,
            updates: None,
        },
    ] {
        assert_eq!(
            gateway::check(&Principal::LanOpen, &refused, is_machine),
            Err("not allowed".to_owned()),
            "{refused:?}"
        );
    }
    for m in [w.me.public(), w.other.public()] {
        let r = gateway::check(
            &Principal::LanOpen,
            &Request::Revoke { id: m.to_string() },
            is_machine,
        );
        assert!(
            matches!(&r, Err(e) if e.contains("only the owner")),
            "{r:?}"
        );
    }
}

#[tokio::test]
async fn a_refused_first_request_is_answered_here_and_never_forwarded() {
    let (mut app, mut ours) = tokio::io::duplex(64 * 1024);
    app.write_all(&encode(&mount())).await.unwrap();
    let first = gateway::first_request(&mut ours, |r| {
        gateway::check(&Principal::LanOpen, r, |_| false)
    })
    .await
    .unwrap();
    assert!(first.is_none());
    drop(ours);
    let mut reply = Vec::new();
    app.read_to_end(&mut reply).await.unwrap();
    let mut dec = FrameDecoder::default();
    dec.push(&reply);
    assert_eq!(
        dec.next_frame::<Response>().unwrap(),
        Some(Response::Error {
            message: "not allowed".into()
        })
    );
}

#[tokio::test]
async fn after_an_allowed_attach_bytes_pass_both_ways_unparsed() {
    let attach = Request::Attach {
        agent: "abcd1234".parse().unwrap(),
    };
    let (mut app, mut ours) = tokio::io::duplex(64 * 1024);
    // The request, then terminal input that happens to look like a refused request.
    let sneaky = encode(&Request::AddClient {
        key: "k".into(),
        name: "n".into(),
        gateway: false,
    });
    app.write_all(&encode(&attach)).await.unwrap();
    app.write_all(&sneaky).await.unwrap();
    let first = gateway::first_request(&mut ours, |r| {
        gateway::check(&Principal::LanOpen, r, |_| false)
    })
    .await
    .unwrap()
    .expect("attach is allowed");
    assert_eq!(first, encode(&attach), "forwarded exactly as sent");

    // The remote machine: replies Ok, then terminal output.
    let (mut remote, upstream) = tokio::io::duplex(64 * 1024);
    let ok = encode(&Response::Ok);
    let relay = tokio::spawn(gateway::relay(ours, upstream, ok.clone()));
    let mut got = vec![0u8; sneaky.len()];
    remote.read_exact(&mut got).await.unwrap();
    assert_eq!(got, sneaky, "later bytes are not parsed or filtered");
    remote.write_all(b"\x00raw terminal bytes").await.unwrap();
    drop(remote);

    let mut back = Vec::new();
    app.read_to_end(&mut back).await.unwrap();
    let mut expected = ok;
    expected.extend_from_slice(b"\x00raw terminal bytes");
    assert_eq!(back, expected);
    drop(app);
    relay.await.unwrap().unwrap();
}

#[test]
fn the_gateway_key_is_made_once_kept_private_admitted_once_and_replaced_only_when_revoked() {
    let dir = std::env::temp_dir().join(format!("dine-gateway-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("lan-gateway");
    let mut w = world();

    let key = gateway::prepare_key(
        &sealed_for(path.parent().unwrap()),
        &path,
        &mut w.fleet,
        &w.me,
        "a",
        10,
    )
    .unwrap();
    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let members = w.fleet.members();
    assert_eq!(
        members.clients.get(&key.public()).map(String::as_str),
        Some("a LAN gateway")
    );
    assert!(!members.machines.contains_key(&key.public()));

    let ops = serde_json::to_string(&w.fleet).unwrap();
    let again = gateway::prepare_key(
        &sealed_for(path.parent().unwrap()),
        &path,
        &mut w.fleet,
        &w.me,
        "a",
        11,
    )
    .unwrap();
    assert_eq!(again.public(), key.public(), "reused across restarts");
    assert_eq!(
        serde_json::to_string(&w.fleet).unwrap(),
        ops,
        "not admitted twice"
    );

    // Revoked with `dine revoke`: a restart with --lan-open makes a new one.
    w.fleet.revoke(&w.me, key.public(), 12).unwrap();
    let fresh = gateway::prepare_key(
        &sealed_for(path.parent().unwrap()),
        &path,
        &mut w.fleet,
        &w.me,
        "a",
        13,
    )
    .unwrap();
    assert_ne!(fresh.public(), key.public());
    assert!(w.fleet.is_client(&fresh.public()));
    assert!(!w.fleet.is_client(&key.public()));
    let reread = gateway::prepare_key(
        &sealed_for(path.parent().unwrap()),
        &path,
        &mut w.fleet,
        &w.me,
        "a",
        14,
    )
    .unwrap();
    assert_eq!(reread.public(), fresh.public(), "the new key is saved");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_signed_in_persons_request_is_wrapped_for_the_other_machine_and_a_devices_is_not() {
    use dine_proto::profile::Role;
    let raw = |r: &Request| {
        let body = serde_json::to_vec(r).unwrap();
        let mut v = (body.len() as u32).to_be_bytes().to_vec();
        v.extend(body);
        v
    };
    let key = iroh::SecretKey::generate();
    let list = raw(&Request::List);
    assert_eq!(
        gateway::vouch(list.clone(), &Principal::LanOpen, &key, "m", None).unwrap(),
        list
    );
    let user = Principal::User {
        email: "alice@example.com".into(),
        role: Role::Member,
    };
    let wrapped = gateway::vouch(list, &user, &key, "m", None).unwrap();
    let n = u32::from_be_bytes(wrapped[..4].try_into().unwrap()) as usize;
    assert_eq!(n, wrapped.len() - 4);
    match serde_json::from_slice::<Request>(&wrapped[4..]).unwrap() {
        Request::AsUser {
            email,
            role,
            request,
            ..
        } => {
            assert_eq!((email.as_str(), role), ("alice@example.com", Role::Member));
            assert!(matches!(*request, Request::List));
        }
        other => panic!("{other:?}"),
    }
}

/// A request that grants credentials leaves the gateway signed with its key
/// for the person and the machine it goes to; nothing else can change it.
#[test]
fn a_grant_the_gateway_passes_on_is_signed_for_the_person_and_the_machine() {
    use dine_proto::profile::Role;
    let key = iroh::SecretKey::generate();
    let new = Request::UpdatePolicy {
        workspace: "w0000000".parse().unwrap(),
        change: dine_proto::PolicyChange::Grant {
            credential: "github".into(),
        },
    };
    let body = serde_json::to_vec(&new).unwrap();
    let mut frame = (body.len() as u32).to_be_bytes().to_vec();
    frame.extend(body);
    let user = Principal::User {
        email: "alice@example.com".into(),
        role: Role::Member,
    };
    let out = gateway::vouch(frame, &user, &key, "m1", None).unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out[4..]).unwrap();
    let Some(dine_proto::control::GrantProof::Signed { signature, request }) =
        dine::grants::proof_of(&v)
    else {
        panic!("{v}")
    };
    let now = dine::daemon::now_ms();
    let ok = dine::grants::verify(&signature, &request, "m1", now).unwrap();
    assert_eq!(ok.key, key.public());
    assert_eq!(ok.as_user.as_deref(), Some("alice@example.com"));
    assert_eq!(ok.request, new);
    // Not for another machine, and not once changed.
    assert!(dine::grants::verify(&signature, &request, "m2", now).is_err());
    let changed = request.replace("github", "aws-root");
    assert!(dine::grants::verify(&signature, &changed, "m1", now).is_err());
    // Not long after.
    assert!(dine::grants::verify(&signature, &request, "m1", now + 11 * 60 * 1000).is_err());
}

/// Sealed files for a test's own directory, with a key beside it.
fn sealed_for(dir: &std::path::Path) -> dine::state::Sealed {
    dine::state::Sealed::with_key_file(&dir.with_extension("key"), dir).unwrap()
}
