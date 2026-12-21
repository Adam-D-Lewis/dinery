//! Another machine of the fleet pushes its log (`SyncFleet`), as every
//! machine does on start and every 30 seconds. dined answers with its own
//! log and keeps serving everything else.

use crate::common;
use common::{Dine, udp_ports};
use dine::fleet::Fleet;
use dine_proto::{Request, Response};
use iroh::endpoint::presets;
use iroh::{Endpoint, EndpointAddr, RelayMode, SecretKey};
use std::time::Duration;

const RELAY: &str = "https://relay.example.invalid./";

/// A fleet of dined's machine and `other`, saved before dined starts.
fn fleet_with(home: &std::path::Path, other: &SecretKey) {
    let data = home.join("data");
    std::fs::create_dir_all(&data).unwrap();
    let key = crate::common::machine_key(&home);
    let mut fleet = Fleet::genesis(&key, "test", RELAY, 1);
    fleet
        .add_machine(&key, other.public(), "other", RELAY, 2)
        .unwrap();
    std::fs::write(data.join("fleet.json"), serde_json::to_vec(&fleet).unwrap()).unwrap();
}

#[tokio::test]
async fn a_fleet_push_from_another_machine_is_answered_and_dined_keeps_serving() {
    let other = SecretKey::generate();
    let msb = std::env::temp_dir().join(format!("dine-fleet-sync-msb-{}", std::process::id()));
    std::fs::create_dir_all(&msb).unwrap();
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake-msb.sh").to_owned();
    let env = vec![
        ("DINE_BACKEND".into(), "msb".into()),
        ("DINE_MSB".into(), script.clone()),
        ("DINE_GUEST".into(), script),
        ("FAKE_MSB".into(), msb.display().to_string()),
        ("MSB_HOME".into(), msb.display().to_string()),
    ];
    let mut d = Dine::start_with(env, |h| fleet_with(h, &other));
    let me: iroh::PublicKey = match d.request(Request::Fleet).await {
        Response::Fleet { machines, .. } => machines[0].id.parse().unwrap(),
        r => panic!("{r:?}"),
    };
    let mut addr = EndpointAddr::new(me);
    for p in udp_ports(d.pid()) {
        addr = addr.with_ip_addr(([127, 0, 0, 1], p).into());
    }
    let ep = Endpoint::builder(presets::Minimal)
        .secret_key(other.clone())
        .relay_mode(RelayMode::Disabled)
        .bind()
        .await
        .unwrap();
    let conn = tokio::time::timeout(
        Duration::from_secs(10),
        ep.connect(addr, dine::net::FLEET_ALPN),
    )
    .await
    .expect("dialing dined")
    .unwrap();
    let ours = std::fs::read_to_string(d.home.join("data/fleet.json")).unwrap();
    let push = async {
        dine::client::Client::from_stream(dine::net::open_stream(&conn).await?)
            .request(&Request::SyncFleet {
                fleet: ours,
                profile_head: None,
                schedules: None,
                updates: Some(Vec::new()),
            })
            .await
    };
    let answer = tokio::time::timeout(Duration::from_secs(10), push).await;
    // A local request after the push: dined still serves.
    let after = tokio::time::timeout(Duration::from_secs(5), d.request(Request::Fleet)).await;
    let log = d.log();
    // A stuck dined would hang the cleanup's own requests.
    d.signal(rustix::process::Signal::KILL);
    let _ = std::fs::remove_dir_all(&msb);
    let answer = answer.unwrap_or_else(|_| panic!("no answer to the fleet push\n{log}"));
    assert!(
        matches!(answer, Ok(Response::FleetLog { .. })),
        "{answer:?}\n{log}"
    );
    assert!(
        matches!(after, Ok(Response::Fleet { .. })),
        "dined stopped serving after a fleet push\n{log}"
    );
}
