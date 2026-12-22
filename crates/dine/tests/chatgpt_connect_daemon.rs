//! Signing Codex in with a ChatGPT subscription through a real dined and a
//! stand-in for OpenAI's sign-in server (`common::openai`): what dined does
//! with the tokens OpenAI hands it when the sign-in cannot be finished.

use crate::common;
use common::fake::World;
use common::openai;
use dine_proto::{Request, Response};
use std::time::{Duration, Instant};

/// Begins a sign-in and returns its state.
async fn begin(w: &World) -> String {
    begin_with(w, false).await
}

/// Begins a sign-in, reaching the ChatGPT apps too when `apps`.
async fn begin_with(w: &World, apps: bool) -> String {
    match w.d.request(Request::ChatgptConnectBegin { apps }).await {
        Response::ChatgptDeviceCode { state, .. } => state,
        other => panic!("{other:?}\n{}", w.d.log()),
    }
}

/// Polls `state` until it is no longer pending.
async fn finish(w: &World, state: &str) -> Response {
    let until = Instant::now() + Duration::from_secs(30);
    loop {
        tokio::time::sleep(Duration::from_millis(300)).await;
        match w
            .d
            .request(Request::ChatgptConnectPoll {
                state: state.into(),
            })
            .await
        {
            Response::ChatgptPending => assert!(Instant::now() < until, "{}", w.d.log()),
            other => return other,
        }
    }
}

/// A plain API account has no ChatGPT account id, so Codex cannot use it
/// and nothing is stored; the refresh token OpenAI just issued for it is
/// revoked, not left live at OpenAI with nobody holding it.
#[tokio::test]
async fn a_sign_in_that_cannot_be_stored_leaves_no_live_refresh_token() {
    let o = openai::serve(None).await;
    let w = World::start_with(o.env());
    let state = begin(&w).await;
    match finish(&w, &state).await {
        Response::Error { message } => {
            assert!(message.contains("account id"), "{message}");
            assert!(!message.contains(openai::REFRESH), "{message}");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(o.seen.lock().unwrap().revoked, [openai::REFRESH]);
    assert!(!w.d.log().contains(openai::REFRESH));
}

/// Two polls of one sign-in that overlap (the CLI and the app, or a slow
/// answer from OpenAI) exchange its authorization code once: a code used
/// twice may make OpenAI revoke the tokens it already gave for it.
#[tokio::test]
async fn overlapping_polls_exchange_the_code_once() {
    let o = openai::serve_holding(Some("acct-1"), true).await;
    let w = World::start_with(o.env());
    let state = begin(&w).await;
    let poll = || {
        w.d.request(Request::ChatgptConnectPoll {
            state: state.clone(),
        })
    };
    // The first poll waits at OpenAI until a second one asks too.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let first = poll();
    let second = async {
        tokio::time::sleep(Duration::from_millis(1200)).await;
        poll().await
    };
    let (a, b) = tokio::join!(first, second);
    let connected = [&a, &b]
        .iter()
        .filter(|r| matches!(r, Response::Connected { .. }))
        .count();
    assert_eq!(connected, 1, "{a:?}\n{b:?}");
    assert_eq!(o.seen.lock().unwrap().exchanged, ["code-1"]);
}

/// The orchestrator starts with a model sign-in and nothing more: a
/// ChatGPT connection that also reaches the account's apps is refused for
/// it, a Codex-only one is taken.
#[tokio::test]
async fn the_orchestrator_never_signs_in_with_a_chatgpt_connection_that_reaches_the_apps() {
    let o = openai::serve(Some("acct-1")).await;
    let w = World::start_with(o.env());
    let mut names = Vec::new();
    for apps in [true, false] {
        let state = begin_with(&w, apps).await;
        match finish(&w, &state).await {
            Response::Connected { credential } => names.push(credential.name.clone()),
            other => panic!("{other:?}"),
        }
    }
    let start = |name: &str| {
        w.d.request(Request::ChatStart {
            harness: dine_proto::Harness::Codex,
            credential: Some(name.into()),
        })
    };
    match start(&names[0]).await {
        Response::Error { message } => assert!(message.contains("more than"), "{message}"),
        other => panic!("{other:?}"),
    }
    match start(&names[1]).await {
        Response::Created { .. } => {}
        other => panic!("{other:?}\n{}", w.d.log()),
    }
}
