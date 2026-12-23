//! Signing Codex in with a ChatGPT plan through OpenAI's Sign in with
//! ChatGPT token sharing, through a real dined and a stand-in for OpenAI's
//! sign-in server (`common::openai`). Not tested against OpenAI itself.

use crate::common;
use common::fake::World;
use common::openai::{self, CLIENT};
use dine_proto::{Request, Response};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The files under `dir` that hold `needle`.
fn holds(dir: &Path, needle: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                todo.push(p);
            } else if std::fs::read(&p)
                .is_ok_and(|b| b.windows(needle.len()).any(|w| w == needle.as_bytes()))
            {
                out.push(p);
            }
        }
    }
    out
}

/// Begins a sign-in (`reconnect`: a connection's name) and returns OpenAI's page.
async fn begin(w: &World, reconnect: Option<&str>) -> String {
    match w
        .d
        .request(Request::ChatgptConnectBegin {
            reconnect: reconnect.map(Into::into),
        })
        .await
    {
        Response::ConnectStart { url } => url,
        other => panic!("{other:?}\n{}", w.d.log()),
    }
}

async fn finish(w: &World, callback: String) -> Response {
    w.d.request(Request::ChatgptConnectFinish { callback })
        .await
}

fn connected(r: Response) -> dine_proto::CredentialInfo {
    match r {
        Response::Connected { credential } => *credential,
        other => panic!("{other:?}"),
    }
}

fn error(r: Response) -> String {
    match r {
        Response::Error { message } => message,
        other => panic!("{other:?}"),
    }
}

/// A first sign-in registers a client of the person's own, from this
/// machine's stable host id; dined, holding the PKCE verifier, exchanges the
/// pasted address's code with the issued client and stores a connection
/// whose token reaches only api.openai.com. Neither token is ever on disk
/// in plain text. Disconnecting revokes the refresh token with that client.
#[tokio::test]
async fn a_first_sign_in_registers_a_client_and_stores_a_connection_for_api_openai_com() {
    let o = openai::serve().await;
    let w = World::start_with(o.env());
    let url = begin(&w, None).await;
    let q = openai::query(&url);
    assert!(
        url.starts_with(&format!("{}/api/accounts/authorize?", o.issuer)),
        "{url}"
    );
    assert_eq!(q["client_id"], "dynamic_agent_client");
    assert_eq!(q["agent_name_hint"], "dinery");
    assert_eq!(q["resource"], "https://api.openai.com/v1");
    assert_eq!(q["redirect_uri"], "http://127.0.0.1:1455/auth/callback");
    let host = q["ext_agent_host_id"].clone();
    assert!(host.starts_with("urn:uuid:"), "{host}");
    o.expect("code-1", &url);
    let c = connected(finish(&w, openai::callback(&url, "code-1", Some(CLIENT))).await);
    assert_eq!(c.env, "CODEX_CHATGPT_OAUTH_TOKEN");
    assert_eq!(c.hosts, ["api.openai.com"]);
    assert_eq!(c.headers, ["Authorization"]);
    let conn = c.connection.as_ref().unwrap();
    assert_eq!(
        (conn.provider.as_str(), conn.account.as_str()),
        ("chatgpt", "alice@example.com")
    );
    assert_eq!(conn.scopes, ["codex"]);
    let ex = o.seen.lock().unwrap().exchanged.clone();
    assert_eq!(ex.len(), 1);
    assert_eq!(ex[0]["client_id"], CLIENT);
    assert_eq!(ex[0]["resource"], "https://api.openai.com/v1");
    assert_eq!(ex[0]["redirect_uri"], "http://127.0.0.1:1455/auth/callback");
    assert!(!ex[0].contains_key("client_secret"), "{:?}", ex[0]);
    // The same machine is the same host for every sign-in.
    assert_eq!(
        openai::query(&begin(&w, None).await)["ext_agent_host_id"],
        host
    );
    for secret in [openai::ACCESS, openai::REFRESH] {
        assert_eq!(holds(&w.d.home, secret), Vec::<std::path::PathBuf>::new());
        assert!(!w.d.log().contains(secret));
    }
    assert_eq!(
        w.d.request(Request::CredRemove {
            name: c.name.clone()
        })
        .await,
        Response::Ok
    );
    let revoked = o.seen.lock().unwrap().revoked.clone();
    assert_eq!(revoked.len(), 1, "{revoked:?}");
    assert_eq!(revoked[0]["token"], openai::REFRESH);
    assert_eq!(revoked[0]["client_id"], CLIENT);
    assert!(
        !revoked[0].contains_key("client_secret"),
        "{:?}",
        revoked[0]
    );
}

/// The access token is renewed on the host with the issued client and for
/// api.openai.com/v1 (the resource), never with a secret.
#[tokio::test]
async fn the_access_token_is_renewed_with_the_issued_client_for_the_api() {
    let o = openai::serve().await;
    o.lasting(60);
    let w = World::start_with(o.env());
    let url = begin(&w, None).await;
    o.expect("code-1", &url);
    connected(finish(&w, openai::callback(&url, "code-1", Some(CLIENT))).await);
    let until = Instant::now() + Duration::from_secs(30);
    let r = loop {
        if let Some(r) = o.seen.lock().unwrap().refreshed.first().cloned() {
            break r;
        }
        assert!(Instant::now() < until, "never renewed\n{}", w.d.log());
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    assert_eq!(r["client_id"], CLIENT);
    assert_eq!(r["refresh_token"], openai::REFRESH);
    assert_eq!(r["resource"], "https://api.openai.com/v1");
    assert!(!r.contains_key("client_secret"), "{r:?}");
}

/// A sign-in OpenAI did not allow to use the ChatGPT plan is not stored,
/// and the refresh token it was given is revoked, not left live.
#[tokio::test]
async fn a_sign_in_without_the_plan_is_not_stored_and_leaves_no_live_refresh_token() {
    let o = openai::serve().await;
    o.grant("email offline_access openid profile");
    let w = World::start_with(o.env());
    let url = begin(&w, None).await;
    o.expect("code-1", &url);
    let e = error(finish(&w, openai::callback(&url, "code-1", Some(CLIENT))).await);
    assert!(e.contains("ChatGPT plan"), "{e}");
    let revoked = o.seen.lock().unwrap().revoked.clone();
    assert_eq!(revoked.len(), 1, "{revoked:?}");
    assert_eq!(
        (
            revoked[0]["token"].as_str(),
            revoked[0]["client_id"].as_str()
        ),
        (openai::REFRESH, CLIENT)
    );
    match w.d.request(Request::CredList).await {
        Response::Credentials { credentials } => assert!(credentials.is_empty(), "{credentials:?}"),
        other => panic!("{other:?}"),
    }
}

/// A pasted address finishes its sign-in once: pasted again, nothing is
/// exchanged. One for a sign-in this machine never began is refused.
#[tokio::test]
async fn a_pasted_address_finishes_its_sign_in_once() {
    let o = openai::serve().await;
    let w = World::start_with(o.env());
    let url = begin(&w, None).await;
    o.expect("code-1", &url);
    let back = openai::callback(&url, "code-1", Some(CLIENT));
    connected(finish(&w, back.clone()).await);
    let e = error(finish(&w, back).await);
    assert!(e.contains("start again"), "{e}");
    let e = error(
        finish(
            &w,
            "http://127.0.0.1:1455/auth/callback?code=c&state=never-begun&client_id=x".into(),
        )
        .await,
    );
    assert!(e.contains("start again"), "{e}");
    assert_eq!(o.seen.lock().unwrap().exchanged.len(), 1);
}

/// Signing a connection in again uses its own issued client (no new
/// registration) and preselects its account; a callback naming another
/// client is refused before any exchange.
#[tokio::test]
async fn signing_in_again_keeps_the_connections_own_client() {
    let o = openai::serve().await;
    let w = World::start_with(o.env());
    let url = begin(&w, None).await;
    o.expect("code-1", &url);
    let first = connected(finish(&w, openai::callback(&url, "code-1", Some(CLIENT))).await);
    let url = begin(&w, Some(&first.name)).await;
    let q = openai::query(&url);
    assert_eq!(q["client_id"], CLIENT);
    assert_eq!(q["login_hint"], "alice@example.com");
    assert!(!q.contains_key("agent_name_hint"), "{q:?}");
    let e = error(finish(&w, openai::callback(&url, "code-2", Some("oaiapp_other"))).await);
    assert!(e.contains("another client"), "{e}");
    let url = begin(&w, Some(&first.name)).await;
    o.expect("code-3", &url);
    let again = connected(finish(&w, openai::callback(&url, "code-3", None)).await);
    assert_eq!(again.name, first.name);
    let ex = o.seen.lock().unwrap().exchanged.clone();
    assert_eq!(ex.len(), 2, "the other client's code was never exchanged");
    assert_eq!(ex[1]["client_id"], CLIENT);
}

/// Two registrations with the same email (a personal and a team workspace)
/// are two connections: the second never replaces the first, whose own
/// client still signs it in again.
#[tokio::test]
async fn a_second_registration_with_the_same_email_is_a_connection_of_its_own() {
    let o = openai::serve().await;
    let w = World::start_with(o.env());
    let url = begin(&w, None).await;
    o.expect("code-1", &url);
    let first = connected(finish(&w, openai::callback(&url, "code-1", Some(CLIENT))).await);
    let url = begin(&w, None).await;
    o.expect("code-2", &url);
    let second = connected(finish(&w, openai::callback(&url, "code-2", Some("oaiapp_team"))).await);
    assert_ne!(second.name, first.name);
    let q = openai::query(&begin(&w, Some(&first.name)).await);
    assert_eq!(q["client_id"], CLIENT, "the first keeps its own client");
    let q = openai::query(&begin(&w, Some(&second.name)).await);
    assert_eq!(q["client_id"], "oaiapp_team");
}

/// A sign-in again finishes only into the connection it began for: if that
/// one was removed meanwhile and another took its name, nothing changes.
#[tokio::test]
async fn a_sign_in_again_never_lands_on_another_connection_that_took_the_name() {
    let o = openai::serve().await;
    let w = World::start_with(o.env());
    let url = begin(&w, None).await;
    o.expect("code-1", &url);
    let first = connected(finish(&w, openai::callback(&url, "code-1", Some(CLIENT))).await);
    let again = begin(&w, Some(&first.name)).await;
    o.expect("code-2", &again);
    assert_eq!(
        w.d.request(Request::CredRemove {
            name: first.name.clone()
        })
        .await,
        Response::Ok
    );
    let url = begin(&w, None).await;
    o.expect("code-3", &url);
    let other = connected(finish(&w, openai::callback(&url, "code-3", Some("oaiapp_other"))).await);
    assert_eq!(other.name, first.name, "the new registration took the name");
    let e = error(finish(&w, openai::callback(&again, "code-2", None)).await);
    assert!(e.contains("removed meanwhile"), "{e}");
    let q = openai::query(&begin(&w, Some(&other.name)).await);
    assert_eq!(q["client_id"], "oaiapp_other", "left as it was");
}

/// OpenAI's answer to a code exchange that holds a refresh token but is not
/// a whole sign-in (no id_token) is refused, and that refresh token revoked.
#[tokio::test]
async fn a_partial_answer_from_openai_leaves_no_live_refresh_token() {
    let o = openai::serve().await;
    o.without_id_token();
    let w = World::start_with(o.env());
    let url = begin(&w, None).await;
    o.expect("code-1", &url);
    let e = error(finish(&w, openai::callback(&url, "code-1", Some(CLIENT))).await);
    assert!(e.contains("id_token"), "{e}");
    let revoked = o.seen.lock().unwrap().revoked.clone();
    assert_eq!(revoked.len(), 1, "{revoked:?}");
    assert_eq!(
        (
            revoked[0]["token"].as_str(),
            revoked[0]["client_id"].as_str()
        ),
        (openai::REFRESH, CLIENT)
    );
}
