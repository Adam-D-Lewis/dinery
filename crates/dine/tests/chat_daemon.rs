//! A real dined (with a stand-in msb) keeps the owner's orchestrator chat:
//! one orchestrator per owner, started with no credential, messages queued
//! for it, and a long poll that answers as soon as something changes.

use crate::common;
use common::Dine;
use dine_proto::chat::Speaker;
use dine_proto::{Harness, Request, Response};
use std::path::Path;
use std::time::{Duration, Instant};

fn start() -> Dine {
    let msb = std::env::temp_dir().join(format!(
        "dine-chat-msb-{}-{}",
        std::process::id(),
        common::unique()
    ));
    std::fs::create_dir_all(&msb).unwrap();
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake-msb.sh");
    let env = vec![
        ("DINE_BACKEND".into(), "msb".into()),
        ("DINE_MSB".into(), script.display().to_string()),
        ("DINE_GUEST".into(), script.display().to_string()),
        ("FAKE_MSB".into(), msb.display().to_string()),
        ("MSB_HOME".into(), msb.display().to_string()),
        ("DINE_SANDBOX_MEMORY".into(), "256M".into()),
    ];
    Dine::start_with(env, offline_fleet)
}

fn offline_fleet(home: &Path) {
    let data = home.join("data");
    std::fs::create_dir_all(&data).unwrap();
    let key = dine::net::load_or_create_identity(&data.join("identity")).unwrap();
    let fleet = dine::fleet::Fleet::genesis(&key, "test", "https://relay.example.invalid./", 1);
    std::fs::write(data.join("fleet.json"), serde_json::to_vec(&fleet).unwrap()).unwrap();
}

async fn chat(
    d: &Dine,
    after: u64,
    wait_ms: Option<u32>,
) -> (Vec<dine_proto::chat::ChatItem>, u64, bool) {
    match d.request(Request::ChatGet { after, wait_ms }).await {
        Response::Chat {
            items,
            rev,
            orchestrator,
        } => (items, rev, orchestrator.is_some()),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn the_owner_starts_one_orchestrator_and_talks_to_it() {
    let d = start();
    // Before one is started: an empty chat, and nothing to send to.
    let (items, _, has) = chat(&d, 0, None).await;
    assert!(items.is_empty() && !has);
    assert!(matches!(
        d.request(Request::ChatSend {
            text: "status?".into()
        })
        .await,
        Response::Error { .. }
    ));

    let agent = match d
        .request(Request::ChatStart {
            harness: Harness::Claude,
        })
        .await
    {
        Response::Created { agent, .. } => agent,
        other => panic!("{other:?}"),
    };
    let ws = d
        .workspaces()
        .await
        .into_iter()
        .find(|w| w.id == agent.workspace)
        .unwrap();
    assert!(ws.orchestrator);
    // Its model sign-in at most: no other credential.
    assert!(
        ws.policy.credentials.iter().all(|c| c == "claude"),
        "{:?}",
        ws.policy.credentials
    );
    assert_eq!(ws.delegate, 1);
    // One per owner.
    match d
        .request(Request::ChatStart {
            harness: Harness::Codex,
        })
        .await
    {
        Response::Error { message } => assert!(message.contains("already"), "{message}"),
        other => panic!("{other:?}"),
    }

    let (items, rev, has) = chat(&d, 0, None).await;
    assert!(has);
    assert_eq!(items[0].from, Speaker::Dine);

    // A long poll answers as soon as the owner's message is in.
    let waiting = {
        let home = d.home.clone();
        tokio::spawn(async move {
            let at = Instant::now();
            let r = dine::client::Client::connect(&home.join("dined.sock"))
                .await
                .unwrap()
                .request(&Request::ChatGet {
                    after: rev,
                    wait_ms: Some(20_000),
                })
                .await
                .unwrap();
            (r, at.elapsed())
        })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(matches!(
        d.request(Request::ChatSend {
            text: "status?".into()
        })
        .await,
        Response::Ok
    ));
    let (r, took) = waiting.await.unwrap();
    let Response::Chat { items, .. } = r else {
        panic!("{r:?}")
    };
    assert!(took < Duration::from_secs(10), "{took:?}");
    assert_eq!(items.len(), 1);
    assert_eq!(
        (items[0].from, items[0].text.as_str()),
        (Speaker::Owner, "status?")
    );
    // Queued for the orchestrator's agent.
    match d.request(Request::Messages { agent }).await {
        Response::Messages { messages } => assert!(messages.iter().any(|m| m.text == "status?")),
        other => panic!("{other:?}"),
    }
    // Nothing to approve that the orchestrator did not propose.
    assert!(matches!(
        d.request(Request::ChatDecide {
            id: items[0].id,
            approve: true
        })
        .await,
        Response::Error { .. }
    ));
}
