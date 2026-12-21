//! Each grant records who made it and as whom, so whose it is is never
//! worked out again from rules that change (docs/design/grants.md). Grants
//! made before records existed are stamped once, by a numbered migration
//! that keeps every grant and tells the owners.

use crate::common;
use common::fake::{PROMPT, WIDGET, World};
use dine_proto::{AgentId, PolicyChange, Request, Response};
use std::time::{Duration, Instant};

const ALICE: &str = "alice@example.com";

/// Sandbox `id`'s saved record, as dined keeps it.
fn record(w: &World, id: &AgentId) -> serde_json::Value {
    let f =
        w.d.home
            .join("data/workspaces")
            .join(format!("{}.json", id.workspace));
    serde_json::from_slice(&std::fs::read(f).unwrap()).unwrap()
}

async fn change(w: &World, id: &AgentId, change: PolicyChange) {
    let r =
        w.d.request(Request::UpdatePolicy {
            workspace: id.workspace.clone(),
            change,
        })
        .await;
    assert_eq!(r, Response::Ok, "{}", w.d.log());
}

#[tokio::test]
async fn each_grant_records_who_made_it_and_a_revoke_ends_it() {
    let w = World::start();
    w.add_credential();
    let id =
        w.d.new_agent(&[WIDGET, PROMPT, "--agent", "claude", "--cred", "anthropic"]);
    w.wait_running(&id).await;
    let g = &record(&w, &id)["granted"]["anthropic"];
    assert_eq!(g["by"], serde_json::Value::Null, "{g}");
    assert_eq!(g["via"], "the owner at the machine", "{g}");
    assert!(g["at_ms"].as_u64().unwrap() > 0, "{g}");

    change(
        &w,
        &id,
        PolicyChange::Revoke {
            credential: "anthropic".into(),
        },
    )
    .await;
    assert_eq!(record(&w, &id)["granted"].get("anthropic"), None);
    change(
        &w,
        &id,
        PolicyChange::Grant {
            credential: "anthropic".into(),
        },
    )
    .await;
    let g = &record(&w, &id)["granted"]["anthropic"];
    assert_eq!(g["via"], "the owner at the machine", "{g}");
}

/// A data directory from before records: the grant has none and the state
/// is version 1. The next start stamps it as made before records, keeps
/// it, moves the state on, and tells the owners once. A start after that
/// runs no migration again.
#[tokio::test]
async fn grants_from_before_records_are_stamped_once_and_kept() {
    let mut w = World::start_activated_with(vec![]);
    w.d.list_owner(ALICE);
    assert!(matches!(
        common::ws::request_as(w.d.lan_addr(), ALICE, Request::Me).await,
        Response::Me { .. }
    ));
    w.add_credential();
    let id =
        w.d.new_agent(&[WIDGET, PROMPT, "--agent", "claude", "--cred", "anthropic"]);
    w.wait_running(&id).await;
    let data = w.d.home.join("data");
    w.d.crash();
    for e in std::fs::read_dir(data.join("workspaces"))
        .unwrap()
        .flatten()
    {
        let mut v: serde_json::Value =
            serde_json::from_slice(&std::fs::read(e.path()).unwrap()).unwrap();
        v.as_object_mut().unwrap().remove("granted");
        std::fs::write(e.path(), serde_json::to_vec(&v).unwrap()).unwrap();
    }
    std::fs::write(data.join("state-version"), "1\n").unwrap();
    w.d.come_back();
    let (ws, _) = w.d.agent(&id).await;
    assert_eq!(ws.policy.credentials, ["anthropic"]);
    let g = &record(&w, &id)["granted"]["anthropic"];
    assert_eq!(g["by"], serde_json::Value::Null, "{g}");
    assert!(
        g["via"].as_str().unwrap().contains("before dine recorded"),
        "{g}"
    );
    assert_eq!(
        std::fs::read_to_string(data.join("state-version"))
            .unwrap()
            .trim(),
        dine::state_version::CURRENT.to_string()
    );
    let until = Instant::now() + Duration::from_secs(30);
    loop {
        let r = common::ws::request_as(w.d.lan_addr(), ALICE, Request::Inbox).await;
        let Response::Inbox { items } = r else {
            panic!("{r:?}")
        };
        if items
            .iter()
            .any(|i| i.notice.text.contains("1 grant") && i.notice.text.contains("kept"))
        {
            break;
        }
        assert!(Instant::now() < until, "{items:?}\n{}", w.d.log());
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    // Once: a later start leaves records as they are.
    w.d.crash_and_restart_with(|v| {
        v["granted"]["anthropic"]["via"] = "kept as it was".into();
    });
    let (ws, _) = w.d.agent(&id).await;
    assert_eq!(ws.policy.credentials, ["anthropic"]);
    assert_eq!(
        record(&w, &id)["granted"]["anthropic"]["via"],
        "kept as it was"
    );
}
