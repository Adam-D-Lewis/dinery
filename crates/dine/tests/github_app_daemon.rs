//! Connecting GitHub as a GitHub App through a real dined, against a
//! stand-in for GitHub's API: the owner creates the fleet's app once from
//! its manifest, installs it on an account, and the connection's token is
//! minted by the control plane from then on. No sign-in is ever repeated,
//! and the app's private key and the tokens never leave the machine.

use crate::common;
use common::fake::World;
use dine_proto::{Request, Response};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

pub(crate) const REDIRECT: &str = "https://dine.example.com/connectors/callback";
const KEY: &str = include_str!("fixtures/github-app-test-key.pem");

/// A stand-in for api.github.com: the manifest conversion, one
/// installation (42, of account `octo-org`), its access tokens and their
/// revocation. Every request is recorded whole. The app is not installed
/// on a repository named `nowhere`: a token for it is refused.
pub(crate) async fn fake_github() -> (String, Arc<Mutex<Vec<String>>>) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let log = seen.clone();
    // Each token minted is another, as GitHub's are.
    let minted = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    tokio::spawn(async move {
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            let log = log.clone();
            let minted = minted.clone();
            tokio::spawn(async move {
                let mut req = Vec::new();
                let mut buf = vec![0u8; 8192];
                loop {
                    let n = s.read(&mut buf).await.unwrap();
                    req.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&req).to_string();
                    if let Some((head, rest)) = text.split_once("\r\n\r\n") {
                        let len = head
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length: ")
                                    .map(|v| v.trim().parse::<usize>().unwrap())
                            })
                            .unwrap_or(0);
                        if rest.len() >= len || n == 0 {
                            break;
                        }
                    }
                }
                let text = String::from_utf8_lossy(&req).to_string();
                let line = text.lines().next().unwrap_or_default().to_owned();
                log.lock().unwrap().push(text.clone());
                let (status, body) = if line
                    .starts_with("POST /app-manifests/the-code/conversions ")
                {
                    (
                        201,
                        serde_json::json!({
                            "id": 7,
                            "slug": "dine-fleet",
                            "name": "dine fleet",
                            "client_id": "Iv23liEXAMPLE",
                            "client_secret": "unused-client-secret",
                            "webhook_secret": null,
                            "pem": KEY,
                            "html_url": "https://github.com/apps/dine-fleet",
                            "owner": { "login": "alice", "id": 1 },
                        })
                        .to_string(),
                    )
                } else if line.starts_with("GET /app/installations/42 ") {
                    (
                        200,
                        serde_json::json!({
                            "id": 42,
                            "account": { "login": "octo-org", "id": 9, "type": "Organization" },
                            "repository_selection": "selected",
                            "permissions": { "contents": "write", "metadata": "read" },
                        })
                        .to_string(),
                    )
                } else if line.starts_with("POST /app/installations/42/access_tokens ")
                    && text.contains(r#""nowhere""#)
                {
                    let why = "There is at least one repository that does not exist or is not accessible to the parent installation.";
                    (422, serde_json::json!({ "message": why }).to_string())
                } else if line.starts_with("POST /app/installations/42/access_tokens ") {
                    (
                        201,
                        format!(
                            r#"{{"token":"ghs_minted_by_the_control_plane_{}","expires_at":"2099-01-01T00:00:00Z"}}"#,
                            minted.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                        ),
                    )
                } else if line.starts_with("DELETE /installation/token ") {
                    (204, String::new())
                } else {
                    (404, r#"{"message":"Not Found"}"#.to_owned())
                };
                let out = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(out.as_bytes()).await;
            });
        }
    });
    (url, seen)
}

pub(crate) fn vault_of(home: &std::path::Path) -> dine::vault::Vault {
    dine::vault::Vault::on(common::state_db(home))
}

fn query(url: &str, key: &str) -> Option<String> {
    let u = reqwest::Url::parse(url).unwrap();
    u.query_pairs()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned())
}

#[tokio::test]
async fn the_owner_creates_the_app_once_installs_it_and_its_token_is_minted_on_the_control_plane() {
    let (api, seen) = fake_github().await;
    let w = World::start_with(vec![("DINE_GITHUB_API".into(), api)]);

    // 1. Create the app: the browser posts the manifest to GitHub.
    let (action, manifest) = match w
        .d
        .request(Request::GithubAppBegin {
            redirect_uri: REDIRECT.into(),
            org: None,
        })
        .await
    {
        Response::GithubAppForm { action, manifest } => (action, manifest),
        other => panic!("{other:?}\n{}", w.d.log()),
    };
    assert!(
        action.starts_with("https://github.com/settings/apps/new?state="),
        "{action}"
    );
    let state = query(&action, "state").unwrap();
    let m: serde_json::Value = serde_json::from_str(&manifest).unwrap();
    assert_eq!(m["redirect_url"], REDIRECT);
    assert_eq!(m["setup_url"], REDIRECT);
    assert_eq!(m["public"], false);
    assert_eq!(m["hook_attributes"]["active"], false);
    assert_eq!(m["default_permissions"]["contents"], "write");
    assert_eq!(m["default_permissions"]["pull_requests"], "write");

    // An organization's app is made in its own settings.
    match w
        .d
        .request(Request::GithubAppBegin {
            redirect_uri: REDIRECT.into(),
            org: Some("octo-org".into()),
        })
        .await
    {
        Response::GithubAppForm { action, .. } => assert!(
            action
                .starts_with("https://github.com/organizations/octo-org/settings/apps/new?state="),
            "{action}"
        ),
        other => panic!("{other:?}"),
    }

    // 2. GitHub comes back with a code: dine converts it and sends the
    //    browser on to install the app.
    let install = match w
        .d
        .request(Request::ConnectFinish {
            state: state.clone(),
            code: Some("the-code".into()),
            error: None,
        })
        .await
    {
        Response::ConnectStart { url } => url,
        other => panic!("{other:?}\n{}", w.d.log()),
    };
    assert_eq!(
        install,
        "https://github.com/apps/dine-fleet/installations/new"
    );

    // The app is listed by its name; its key is never sent back.
    match w.d.request(Request::ConnectorList).await {
        Response::Connectors { github_app, .. } => {
            let app = github_app.expect("the app is listed");
            assert_eq!(app.slug, "dine-fleet");
            assert_eq!(app.owner, "alice");
            assert_eq!(app.install_url, install);
        }
        other => panic!("{other:?}"),
    }

    // Once the app exists, Connect goes straight to installing it.
    match w
        .d
        .request(Request::GithubAppBegin {
            redirect_uri: REDIRECT.into(),
            org: None,
        })
        .await
    {
        Response::ConnectStart { url } => assert_eq!(url, install),
        other => panic!("{other:?}"),
    }

    // 3. Installed: GitHub names the installation; dine asks GitHub, as the
    //    app, which account it is, and mints its first token.
    let info = match w
        .d
        .request(Request::GithubInstalled {
            installation_id: 42,
        })
        .await
    {
        Response::Connected { credential } => credential,
        other => panic!("{other:?}\n{}", w.d.log()),
    };
    assert_eq!(info.env, "GH_TOKEN");
    let conn = info.connection.as_ref().unwrap();
    assert_eq!(conn.provider, "github");
    assert_eq!(conn.account, "octo-org");
    let o = info
        .oauth
        .as_ref()
        .expect("renewed like any refreshed token");
    assert!(o.expires > 4_000_000_000, "{o:?}");
    // When it was last renewed shows beside when it next is.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert!(
        o.renewed.is_some_and(|r| r + 60 >= now && r <= now),
        "{o:?}"
    );

    // The vault holds the minted token and the key; no answer carries either.
    let stored = vault_of(&w.d.home)
        .list()
        .unwrap()
        .into_iter()
        .find(|c| c.name == info.name)
        .unwrap();
    assert!(
        stored.value.starts_with("ghs_minted_by_the_control_plane"),
        "{}",
        stored.value
    );
    let key = data_encoding::BASE64
        .decode(stored.oauth.as_ref().unwrap().client_secret.as_bytes())
        .unwrap();
    assert_eq!(key, KEY.as_bytes(), "the app's key is kept for minting");
    for r in [Request::ConnectorList, Request::CredList] {
        let text = format!("{:?}", w.d.request(r).await);
        let sealed = &stored.oauth.as_ref().unwrap().client_secret[..40];
        assert!(
            !text.contains("PRIVATE KEY") && !text.contains(sealed) && !text.contains("ghs_minted"),
            "{text}"
        );
    }
    let lines = seen.lock().unwrap().clone();
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("GET /app/installations/42 ")),
        "{lines:?}"
    );

    // An installation that is not this app's is refused.
    match w
        .d
        .request(Request::GithubInstalled {
            installation_id: 99,
        })
        .await
    {
        Response::Error { message } => assert!(message.contains("installation"), "{message}"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_manifest_code_for_a_state_dine_did_not_start_is_refused() {
    let (api, seen) = fake_github().await;
    let w = World::start_with(vec![("DINE_GITHUB_API".into(), api)]);
    match w
        .d
        .request(Request::ConnectFinish {
            state: "made-up".into(),
            code: Some("the-code".into()),
            error: None,
        })
        .await
    {
        Response::Error { .. } => {}
        other => panic!("{other:?}"),
    }
    assert!(
        seen.lock().unwrap().is_empty(),
        "nothing was sent to GitHub"
    );
}

/// The fleet's app made and installed on `octo-org`: its connection's id.
pub(crate) async fn installed(d: &common::Dine) -> String {
    let state = match d
        .request(Request::GithubAppBegin {
            redirect_uri: REDIRECT.into(),
            org: None,
        })
        .await
    {
        Response::GithubAppForm { action, .. } => query(&action, "state").unwrap(),
        other => panic!("{other:?}\n{}", d.log()),
    };
    match d
        .request(Request::ConnectFinish {
            state,
            code: Some("the-code".into()),
            error: None,
        })
        .await
    {
        Response::ConnectStart { .. } => {}
        other => panic!("{other:?}\n{}", d.log()),
    }
    match d
        .request(Request::GithubInstalled {
            installation_id: 42,
        })
        .await
    {
        Response::Connected { credential } => credential.name,
        other => panic!("{other:?}\n{}", d.log()),
    }
}

/// The body of the last token GitHub was asked for.
fn last_token_request(seen: &Arc<Mutex<Vec<String>>>) -> serde_json::Value {
    let all = seen.lock().unwrap().clone();
    let req = all
        .iter()
        .rev()
        .find(|r| r.starts_with("POST /app/installations/42/access_tokens "))
        .expect("a token was minted");
    serde_json::from_str(req.split_once("\r\n\r\n").unwrap().1).unwrap()
}

fn stored(w: &World, name: &str) -> dine::vault::Credential {
    vault_of(&w.d.home)
        .list()
        .unwrap()
        .into_iter()
        .find(|c| c.name == name)
        .unwrap_or_else(|| panic!("no credential {name}"))
}

/// How many tokens were revoked.
pub(crate) fn revoked(seen: &Arc<Mutex<Vec<String>>>) -> usize {
    seen.lock()
        .unwrap()
        .iter()
        .filter(|r| r.starts_with("DELETE /installation/token "))
        .count()
}

#[tokio::test]
async fn the_owner_limits_a_connection_to_repositories_and_allows_workflow_edits_on_a_copy() {
    let (api, seen) = fake_github().await;
    let w = World::start_with(vec![("DINE_GITHUB_API".into(), api)]);
    let name = installed(&w.d).await;
    // Out of the box: every repository of the installation, and no
    // workflow files.
    let first = last_token_request(&seen);
    assert!(first.get("repositories").is_none(), "{first}");
    assert!(first["permissions"].get("workflows").is_none(), "{first}");

    // 1. Only one repository: a new token is minted with that limit at
    //    once, and the old one, which reached them all, is revoked.
    let info = match w
        .d
        .request(Request::GithubLimits {
            credential: name.clone(),
            repositories: vec!["octo-org/dinery".into()],
            workflows: false,
            access: Default::default(),
            copy: None,
        })
        .await
    {
        Response::Connected { credential } => credential,
        other => panic!("{other:?}\n{}", w.d.log()),
    };
    assert_eq!(info.name, name, "the same connection, changed in place");
    let access = &info.connection.as_ref().unwrap().access;
    assert!(access.contains("dinery"), "{access}");
    assert!(access.contains("Cannot change workflow files"), "{access}");
    let body = last_token_request(&seen);
    assert_eq!(body["repositories"], serde_json::json!(["dinery"]));
    assert!(body["permissions"].get("workflows").is_none(), "{body}");
    assert_eq!(revoked(&seen), 1, "the old token was revoked");
    let o = stored(&w, &name).oauth.unwrap();
    assert_eq!(o.github_repositories, vec!["dinery".to_owned()]);
    assert!(!o.github_workflows);

    // 2. A repository of another account is no repository of this
    //    installation: refused before GitHub is asked.
    let asked = seen.lock().unwrap().len();
    match w
        .d
        .request(Request::GithubLimits {
            credential: name.clone(),
            repositories: vec!["someone-else/dinery".into()],
            workflows: false,
            access: Default::default(),
            copy: None,
        })
        .await
    {
        Response::Error { message } => assert!(message.contains("octo-org"), "{message}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(seen.lock().unwrap().len(), asked, "GitHub was not asked");

    // 3. Workflow edits on a second connection of the same installation,
    //    for the sandboxes that need them; the first keeps its limits and
    //    its token.
    let copy = match w
        .d
        .request(Request::GithubLimits {
            credential: name.clone(),
            repositories: vec![],
            workflows: true,
            access: Default::default(),
            copy: Some("Workflows".into()),
        })
        .await
    {
        Response::Connected { credential } => credential,
        other => panic!("{other:?}\n{}", w.d.log()),
    };
    assert_ne!(copy.name, name);
    assert_eq!(
        copy.connection.as_ref().unwrap().named.as_deref(),
        Some("Workflows")
    );
    let body = last_token_request(&seen);
    assert_eq!(body["permissions"]["workflows"], "write", "{body}");
    assert!(body.get("repositories").is_none(), "{body}");
    assert!(stored(&w, &copy.name).oauth.unwrap().github_workflows);
    let o = stored(&w, &name).oauth.unwrap();
    assert_eq!(o.github_repositories, vec!["dinery".to_owned()]);
    assert!(!o.github_workflows);
    assert_eq!(revoked(&seen), 1, "a copy revokes nothing");

    // 4. Installing the app again keeps the connection's limits.
    match w
        .d
        .request(Request::GithubInstalled {
            installation_id: 42,
        })
        .await
    {
        Response::Connected { .. } => {}
        other => panic!("{other:?}\n{}", w.d.log()),
    }
    let o = stored(&w, &name).oauth.unwrap();
    assert_eq!(o.github_repositories, vec!["dinery".to_owned()]);
    assert_eq!(
        last_token_request(&seen)["repositories"],
        serde_json::json!(["dinery"])
    );

    // 5. Removing a connection revokes its token at once.
    let before = revoked(&seen);
    match w
        .d
        .request(Request::CredRemove { name: name.clone() })
        .await
    {
        Response::Ok => {}
        other => panic!("{other:?}\n{}", w.d.log()),
    }
    assert_eq!(revoked(&seen), before + 1, "its token was revoked");

    // 6. Installing again then makes a connection of its own: never the
    //    copy, which keeps its workflow edits for the sandboxes given it.
    let again = match w
        .d
        .request(Request::GithubInstalled {
            installation_id: 42,
        })
        .await
    {
        Response::Connected { credential } => credential.name,
        other => panic!("{other:?}\n{}", w.d.log()),
    };
    assert_ne!(again, copy.name);
    assert!(stored(&w, &copy.name).oauth.unwrap().github_workflows);
    let o = stored(&w, &again).oauth.unwrap();
    assert!(
        !o.github_workflows && o.github_repositories.is_empty(),
        "{o:?}"
    );
}

/// Whether the sandbox's msb was handed `value` for a secret.
fn handed(w: &World, value: &str) -> bool {
    use sha2::Digest;
    let sha = data_encoding::HEXLOWER.encode(&sha2::Sha256::digest(value.as_bytes()));
    w.events()
        .iter()
        .any(|l| l.starts_with("secret-value ") && l.ends_with(&sha[..16]))
}

/// A running sandbox granted a connection gets the token minted with new
/// limits at once, even one that expires when the last one did, and never
/// keeps the revoked one.
#[tokio::test]
async fn a_running_sandbox_gets_the_token_minted_with_new_limits() {
    let (api, _seen) = fake_github().await;
    let w = World::start_with(vec![
        ("DINE_GITHUB_API".into(), api),
        ("DINE_OAUTH_EVERY_MS".into(), "200".into()),
    ]);
    let name = installed(&w.d).await;
    let first = stored(&w, &name).value;
    let id =
        w.d.new_agent(&["--agent", common::SHELL, "--cred", &name, "hello"]);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        let (ws, _) = w.d.agent(&id).await;
        if ws.state == dine_proto::SandboxState::Running && handed(&w, &first) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{ws:?}\n{}",
            w.d.log()
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    match w
        .d
        .request(Request::GithubLimits {
            credential: name.clone(),
            repositories: vec!["dinery".into()],
            workflows: false,
            access: Default::default(),
            copy: None,
        })
        .await
    {
        Response::Connected { .. } => {}
        other => panic!("{other:?}\n{}", w.d.log()),
    }
    let second = stored(&w, &name).value;
    assert_ne!(second, first);
    assert_eq!(
        stored(&w, &name).oauth.unwrap().expires,
        4_070_908_800,
        "the stand-in's tokens all expire at once"
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !handed(&w, &second) {
        assert!(
            std::time::Instant::now() < deadline,
            "the sandbox kept the revoked token\n{}",
            w.d.log()
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}
