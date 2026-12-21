//! The orchestrator chat end to end, as the app uses it: a signed-in owner
//! types in the chat, the orchestrator's agent gets the words in its
//! terminal, its `dine say` answer shows in the chat; and the same after
//! dined restarts (a self-update, a rollback). Against the stand-in msb with
//! the real dine-guest inside.

use crate::common;
use common::fake::World;
use dine_proto::chat::Speaker;
use dine_proto::{AgentId, Harness, Request, Response};
use std::time::{Duration, Instant};

const ALICE: &str = "alice@example.com";

fn up() -> World {
    World::start_activated_with(vec![
        (
            "DINE_TEST_GUEST".into(),
            common::guest_bin().display().to_string(),
        ),
        ("DINE_SANDBOX_MEMORY".into(), "256M".into()),
        ("DINE_MESSAGES_MS".into(), "100".into()),
    ])
}

async fn as_alice(w: &World, r: Request) -> Response {
    common::ws::request_as(w.d.lan_addr(), ALICE, r).await
}

/// Its agent takes a turn on what it was given, as a harness does once the
/// message is typed in and Enter pressed: working, then idle again.
async fn takes_a_turn(w: &World, id: &AgentId) {
    until("dined has typed the message in", w, async || {
        match w.d.request(Request::Messages { agent: id.clone() }).await {
            Response::Messages { messages } => messages.iter().all(|m| m.delivered_ms.is_some()),
            _ => false,
        }
    })
    .await;
    let status = w.guest(id).join(format!("run/sessions/{id}.status"));
    std::fs::write(&status, "working").unwrap();
    until("it starts its turn", w, async || {
        w.d.agent(id).await.1.status == dine_proto::AgentStatus::Working
    })
    .await;
    std::fs::write(&status, "idle").unwrap();
    until("it ends its turn", w, async || {
        w.d.agent(id).await.1.status == dine_proto::AgentStatus::Idle
    })
    .await;
}

fn typed(w: &World, id: &AgentId) -> String {
    let f = w.guest(id).join(format!("run/sessions/{id}.typed"));
    String::from_utf8_lossy(&std::fs::read(f).unwrap_or_default()).into_owned()
}

async fn until(what: &str, w: &World, mut ok: impl AsyncFnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(40);
    while !ok().await {
        assert!(Instant::now() < deadline, "{what}\n{}", w.d.log());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The chat's items, as the app's first look gets them; none while dined
/// does not answer yet.
async fn said(w: &World, by: Speaker) -> Vec<String> {
    match common::ws::request_with_timeout(
        w.d.lan_addr(),
        Some(ALICE),
        Request::ChatGet {
            after: 0,
            wait_ms: None,
        },
    )
    .await
    {
        Some(Response::Chat { items, .. }) => items
            .into_iter()
            .filter(|i| i.from == by)
            .map(|i| i.text)
            .collect(),
        _ => Vec::new(),
    }
}

async fn send(w: &World, text: &str) {
    match as_alice(w, Request::ChatSend { text: text.into() }).await {
        Response::Ok => {}
        other => panic!("{other:?}\n{}", w.d.log()),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_owners_words_reach_the_orchestrator_and_its_answer_comes_back_across_a_restart() {
    let mut w = up();
    w.d.list_owner(ALICE);
    let me = as_alice(&w, Request::Me).await;
    assert!(matches!(me, Response::Me { .. }), "{me:?}\n{}", w.d.log());
    let orch = match as_alice(
        &w,
        Request::ChatStart {
            harness: Harness::Claude,
            credential: None,
        },
    )
    .await
    {
        Response::Created { agent, .. } => agent,
        other => panic!("{other:?}\n{}", w.d.log()),
    };
    w.wait_running(&orch).await;

    send(&w, "status?").await;
    until("the orchestrator gets the owner's words", &w, async || {
        typed(&w, &orch).contains("status?")
    })
    .await;
    takes_a_turn(&w, &orch).await;
    let o = w.inside(&orch, &["say", "All quiet."]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    until("its answer shows in the chat", &w, async || {
        said(&w, Speaker::Orchestrator)
            .await
            .contains(&"All quiet.".to_owned())
    })
    .await;

    // dined restarts, as for a self-update or its rollback.
    w.d.restart();
    until("dined answers the chat again", &w, async || {
        !said(&w, Speaker::Owner).await.is_empty()
    })
    .await;
    send(&w, "start an agent on example/app").await;
    until(
        "after the restart the orchestrator still gets the owner's words",
        &w,
        async || typed(&w, &orch).contains("start an agent on example/app"),
    )
    .await;
    takes_a_turn(&w, &orch).await;
    let o = w.inside(&orch, &["say", "On it."]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    until(
        "its answer after the restart shows in the chat",
        &w,
        async || {
            said(&w, Speaker::Orchestrator)
                .await
                .contains(&"On it.".to_owned())
        },
    )
    .await;
}
