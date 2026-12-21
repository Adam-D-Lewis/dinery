//! When each device of the fleet was last used: every machine notes the
//! last request of each device key that reaches it, a worker tells the
//! control plane, and the control plane keeps them (in memory, on disk at
//! most once a period) and answers them in `devices` to those who may see
//! them. A revoked device's record goes with it.

use crate::common;
use common::device;
use common::fake::World;
use dine_proto::{DeviceInfo, LastUsed, Request, Response, Via};
use std::time::{Duration, Instant};

/// Workers tell, and the control plane saves, every 200 ms instead of
/// every minute.
fn quick() -> Vec<(String, String)> {
    vec![("DINE_DEVICE_USE_EVERY_MS".into(), "200".into())]
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

fn devices_of(r: Response, d: &common::Dine) -> (Vec<DeviceInfo>, bool) {
    match r {
        Response::Devices {
            devices,
            last_used_shown,
        } => (devices, last_used_shown),
        other => panic!("{other:?}\n{}", d.log()),
    }
}

/// The owner at `d`'s socket asks `devices`.
async fn devices(d: &common::Dine) -> Vec<DeviceInfo> {
    let (devices, shown) = devices_of(d.request(Request::Devices).await, d);
    assert!(shown, "the owner is not shown when devices were used");
    devices
}

fn find<'a>(all: &'a [DeviceInfo], key: &iroh::SecretKey) -> Option<&'a DeviceInfo> {
    all.iter().find(|x| x.id == key.public().to_string())
}

/// Until `key`'s last use, as `d` answers it, is one `fits`.
async fn until_used(
    d: &common::Dine,
    key: &iroh::SecretKey,
    fits: impl Fn(&LastUsed) -> bool,
) -> LastUsed {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let all = devices(d).await;
        if let Some(u) = find(&all, key).and_then(|x| x.last_used.clone())
            && fits(&u)
        {
            return u;
        }
        assert!(Instant::now() < deadline, "never: {all:?}\n{}", d.log());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn list(key: &iroh::SecretKey, d: &common::Dine) {
    let to: iroh::PublicKey = d.machine().await.id.parse().unwrap();
    let r = device::send(key, d, to, &serde_json::to_value(Request::List).unwrap()).await;
    assert!(
        matches!(r, Response::Workspaces { .. }),
        "{r:?}\n{}",
        d.log()
    );
}

/// A device's request to a worker shows on the control plane, with the
/// machine it reached and how (directly, on this host's own network), and
/// its next request to the control plane itself moves it there. A device
/// never used has no last use.
#[tokio::test]
async fn the_control_plane_says_when_each_device_was_last_used_where_and_how() {
    let f = common::fleet::fleet_env(quick(), |_| {}, |_| {});
    let before = now_ms();
    // Adding it sends a request to the worker.
    let phone = device::add(&f).await;
    let idle = iroh::SecretKey::generate();
    f.cp.d.add_device(&idle, "tablet");
    let worker = f.keys[1].to_string();
    let u = until_used(&f.cp.d, &phone, |u| u.machine == worker).await;
    assert_eq!(u.via, Via::Lan, "{u:?}");
    assert!(before <= u.at_ms && u.at_ms <= now_ms(), "{u:?}");

    list(&phone, &f.cp.d).await;
    let cp = f.keys[0].to_string();
    let again = until_used(&f.cp.d, &phone, |u| u.machine == cp).await;
    assert!(again.at_ms >= u.at_ms, "{again:?} {u:?}");

    let all = devices(&f.cp.d).await;
    let tablet = find(&all, &idle).expect("the tablet is listed");
    assert_eq!(tablet.name, "tablet");
    assert_eq!(tablet.last_used, None, "{all:?}");
    // The app on the phone asks a worker, which passes it on (signed) to
    // the control plane.
    let ask = device::signed(&phone, f.keys[1], &Request::Devices);
    let r = device::send(&phone, &f.worker.d, f.keys[1], &ask).await;
    let (on_worker, shown) = devices_of(r, &f.worker.d);
    assert!(shown);
    let u = find(&on_worker, &phone).and_then(|x| x.last_used.clone());
    assert!(u.is_some_and(|u| u.at_ms >= again.at_ms), "{on_worker:?}");
    assert_eq!(
        find(&on_worker, &idle).map(|x| x.last_used.clone()),
        Some(None)
    );
}

/// The last use is still known after dined stops as systemd stops it, and
/// after it is killed once the period to save it has passed.
#[tokio::test]
async fn a_devices_last_use_survives_a_restart_and_a_crash() {
    let mut w = World::start_activated_with(quick());
    let laptop = iroh::SecretKey::generate();
    w.d.add_device(&laptop, "laptop");
    list(&laptop, &w.d).await;
    let first = until_used(&w.d, &laptop, |_| true).await;
    w.d.restart();
    let all = devices(&w.d).await;
    assert_eq!(
        find(&all, &laptop).and_then(|x| x.last_used.clone()),
        Some(first.clone()),
        "{}",
        w.d.log()
    );

    tokio::time::sleep(Duration::from_millis(5)).await;
    list(&laptop, &w.d).await;
    let second = until_used(&w.d, &laptop, |u| u.at_ms > first.at_ms).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    w.d.crash_and_restart();
    let all = devices(&w.d).await;
    assert_eq!(
        find(&all, &laptop).and_then(|x| x.last_used.clone()),
        Some(second),
        "{}",
        w.d.log()
    );
}

/// Revoking a device removes its record: from the answer, from the disk
/// at once (not at the next save, a minute later), and for good (a
/// revoked key never rejoins).
#[tokio::test]
async fn a_revoked_devices_last_use_goes_with_it() {
    let mut w = World::start_activated();
    let gone = iroh::SecretKey::generate();
    let kept = iroh::SecretKey::generate();
    w.d.add_device(&gone, "old phone");
    w.d.add_device(&kept, "laptop");
    list(&gone, &w.d).await;
    list(&kept, &w.d).await;
    until_used(&w.d, &gone, |_| true).await;
    until_used(&w.d, &kept, |_| true).await;
    // Saved as dined stops.
    w.d.restart();
    let saved = std::fs::read_to_string(w.d.home.join("data/device-use.json")).unwrap();
    assert!(saved.contains(&gone.public().to_string()), "{saved}");
    let r =
        w.d.request(Request::Revoke {
            id: gone.public().to_string(),
        })
        .await;
    assert!(matches!(r, Response::Ok), "{r:?}");
    let file = w.d.home.join("data/device-use.json");
    let on_disk = || std::fs::read_to_string(&file).unwrap();
    assert!(
        !on_disk().contains(&gone.public().to_string()),
        "{}",
        on_disk()
    );
    assert!(
        on_disk().contains(&kept.public().to_string()),
        "{}",
        on_disk()
    );

    w.d.crash_and_restart();
    let all = devices(&w.d).await;
    assert!(find(&all, &gone).is_none(), "{all:?}");
    assert!(
        find(&all, &kept)
            .and_then(|x| x.last_used.as_ref())
            .is_some()
    );
    assert!(
        !on_disk().contains(&gone.public().to_string()),
        "{}",
        on_disk()
    );
}

/// Devices act for the fleet's owner and belong to no person, so a member
/// or a viewer signed in through the LAN-open port sees the list as
/// before, but no device's last use. A person with the owner role sees
/// every device's.
#[tokio::test]
async fn only_owners_see_when_devices_were_used() {
    let w = World::start_activated_with(quick());
    w.d.list_owner("alice@example.com");
    w.d.cli(&["user", "add", "bob@example.com", "--role", "member"]);
    w.d.cli(&["user", "add", "carol@example.com", "--role", "viewer"]);
    let laptop = iroh::SecretKey::generate();
    w.d.add_device(&laptop, "laptop");
    let gateway = iroh::SecretKey::generate();
    let key = gateway.public().to_string();
    w.d.cli(&[
        "device",
        "add",
        &key,
        "--name",
        "desk LAN gateway",
        "--gateway",
    ]);
    list(&laptop, &w.d).await;
    until_used(&w.d, &laptop, |_| true).await;
    let ask = |who: &'static str| common::ws::request_as(w.d.lan_addr(), who, Request::Devices);

    let (all, shown) = devices_of(ask("alice@example.com").await, &w.d);
    assert!(shown);
    assert!(
        find(&all, &laptop)
            .and_then(|x| x.last_used.as_ref())
            .is_some(),
        "{all:?}"
    );
    assert!(find(&all, &gateway).is_some_and(|x| x.gateway), "{all:?}");

    for who in ["bob@example.com", "carol@example.com"] {
        let (all, shown) = devices_of(ask(who).await, &w.d);
        assert!(!shown, "{who}");
        assert!(find(&all, &laptop).is_some(), "{who}: {all:?}");
        assert!(all.iter().all(|x| x.last_used.is_none()), "{who}: {all:?}");
        // Nor which device is a sign-in gateway.
        assert!(all.iter().all(|x| !x.gateway), "{who}: {all:?}");
    }
}

/// A machine that is no longer the control plane (it handed the role on)
/// keeps no record: a worker removes the file it finds at start, so no
/// stale copy outlives later revocations.
#[tokio::test]
async fn a_worker_keeps_no_record_on_disk() {
    let f = common::fleet::fleet_env(
        quick(),
        |_| {},
        |data| std::fs::write(data.join("device-use.json"), "{}").unwrap(),
    );
    f.worker.d.machine().await;
    assert!(
        !f.worker.d.home.join("data/device-use.json").exists(),
        "{}",
        f.worker.d.log()
    );
}

/// The layout of the database at `path`: every table's schema, and for
/// each row its key and whether it is tagged (bound to the key). dined
/// rewrites some rows' contents as it runs (a credential's account check
/// stamps its time), so contents are left out; `stale` checks that every
/// tag still binds its row.
fn layout(path: &std::path::Path) -> Vec<String> {
    let c = rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .unwrap();
    let mut out = Vec::new();
    let tables: Vec<(String, String)> = c
        .prepare("SELECT name, sql FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .unwrap()
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get::<_, Option<String>>(1)?.unwrap_or_default(),
            ))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect();
    for (name, sql) in tables {
        let tagged = sql.contains("bound BLOB");
        out.push(sql);
        let tag = if tagged { "bound IS NOT NULL" } else { "NULL" };
        // The first column is each table's key.
        let key = c
            .prepare(&format!("SELECT * FROM \"{name}\" LIMIT 0"))
            .unwrap()
            .column_name(0)
            .unwrap()
            .to_owned();
        let mut s = c
            .prepare(&format!("SELECT quote(\"{key}\"), {tag} FROM \"{name}\""))
            .unwrap();
        let mut rows: Vec<String> = s
            .query_map([], |r| {
                Ok(format!(
                    "{name}: {} tagged={:?}",
                    r.get::<_, String>(0)?,
                    r.get_ref(1)?
                ))
            })
            .unwrap()
            .map(Result::unwrap)
            .collect();
        rows.sort();
        out.extend(rows);
    }
    out
}

/// Every row's tag still binds it (`dine state retag` finds none stale).
fn assert_no_stale(d: &common::Dine, when: &str) {
    let out = d.cli(&["state", "retag"]);
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(said.contains("Every row's tag binds it"), "{when}: {said}");
}

/// Keeping devices' last use changes nothing in how an existing control
/// plane's database stores and tags its rows, nor its state version:
/// after this build ran on it (a device used, its record saved), every
/// table and row is as before and every tag binds.
/// With `DINE_TEST_PREVIOUS_BIN` (the build before this change, as
/// `scripts/downgrade-check.sh` builds it), that build then runs on the
/// same data, answers, and leaves both the database and the record alone,
/// so this build back on it still knows the device's last use.
#[tokio::test]
async fn device_use_leaves_an_existing_control_planes_database_as_it_was() {
    let mut w = World::start_activated_with(quick());
    w.add_credential();
    let laptop = iroh::SecretKey::generate();
    w.d.add_device(&laptop, "laptop");
    let data = w.d.home.join("data");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !w.d.home.join("data-bound").exists() {
        assert!(Instant::now() < deadline, "never bound\n{}", w.d.log());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    w.d.signal(rustix::process::Signal::TERM);
    let _ = std::fs::remove_file(data.join("device-use.json"));
    assert_no_stale(&w.d, "before");
    let db = layout(&data.join("state.db"));
    let version = std::fs::read_to_string(data.join("state-version")).unwrap();

    // This build on it: a device used, its record saved.
    w.d.come_back();
    list(&laptop, &w.d).await;
    let used = until_used(&w.d, &laptop, |_| true).await;
    w.d.signal(rustix::process::Signal::TERM);
    assert!(data.join("device-use.json").exists());
    assert_eq!(
        layout(&data.join("state.db")),
        db,
        "this build changed the database"
    );
    assert_no_stale(&w.d, "after this build");
    assert_eq!(
        std::fs::read_to_string(data.join("state-version")).unwrap(),
        version
    );

    // The build before on it, then this build again.
    let Ok(before) = std::env::var("DINE_TEST_PREVIOUS_BIN") else {
        eprintln!("no DINE_TEST_PREVIOUS_BIN: the build before was not run on this data");
        return;
    };
    w.d.come_back_as(&before);
    let r = w.d.request(Request::CredList).await;
    assert!(
        matches!(&r, Response::Credentials { credentials } if !credentials.is_empty()),
        "the build before did not read the credential: {r:?}\n{}",
        w.d.log()
    );
    w.d.signal(rustix::process::Signal::TERM);
    assert_eq!(
        layout(&data.join("state.db")),
        db,
        "the build before changed the database"
    );
    assert_no_stale(&w.d, "after the build before");
    assert_eq!(
        std::fs::read_to_string(data.join("state-version")).unwrap(),
        version
    );
    w.d.come_back();
    let all = devices(&w.d).await;
    assert_eq!(
        find(&all, &laptop).and_then(|x| x.last_used.clone()),
        Some(used)
    );
}
