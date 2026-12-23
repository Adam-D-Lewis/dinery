//! Settings > Connectors through a real dined: the owner's OAuth client is
//! kept on the machine and its secret never read back, and a connection
//! starts only from the exact redirect URI the client was set with.

use crate::common;
use common::fake::World;
use dine_proto::{Request, Response};

const REDIRECT: &str = "https://dine.example.com/connectors/callback";

async fn ok(w: &World, req: Request) {
    match w.d.request(req).await {
        Response::Ok => {}
        other => panic!("{other:?}\n{}", w.d.log()),
    }
}

async fn error(w: &World, req: Request) -> String {
    match w.d.request(req).await {
        Response::Error { message } => message,
        other => panic!("{other:?}"),
    }
}

fn begin(redirect: &str) -> Request {
    Request::ConnectBegin {
        provider: "google".into(),
        client: None,
        scopes: vec!["gmail.readonly".into()],
        redirect_uri: redirect.into(),
        reconnect: None,
        account: None,
    }
}

#[tokio::test]
async fn the_client_secret_stays_on_the_machine_and_a_connection_starts_only_from_its_redirect_uri()
{
    let w = World::start();
    let e = error(&w, begin(REDIRECT)).await;
    assert!(e.contains("no Google OAuth client"), "{e}");

    let e = error(
        &w,
        Request::ConnectorClientSet {
            provider: "google".into(),
            client: None,
            label: None,
            client_id: "client-1.apps.example".into(),
            client_secret: Some("placeholder-client-secret".into()),
            redirect_uri: "https://dine.example.com/somewhere-else".into(),
        },
    )
    .await;
    assert!(e.contains("/connectors/callback"), "{e}");
    ok(
        &w,
        Request::ConnectorClientSet {
            provider: "google".into(),
            client: None,
            label: None,
            client_id: "client-1.apps.example".into(),
            client_secret: Some("placeholder-client-secret".into()),
            redirect_uri: REDIRECT.into(),
        },
    )
    .await;
    // A new redirect URI without pasting the secret again keeps it.
    ok(
        &w,
        Request::ConnectorClientSet {
            provider: "google".into(),
            client: None,
            label: None,
            client_id: "client-1.apps.example".into(),
            client_secret: None,
            redirect_uri: REDIRECT.into(),
        },
    )
    .await;

    let list = w.d.request(Request::ConnectorList).await;
    let text = serde_json::to_string(&list).unwrap();
    assert!(!text.contains("placeholder-client-secret"), "{text}");
    let Response::Connectors { providers, .. } = list else {
        panic!("{list:?}")
    };
    let g = providers
        .iter()
        .find(|p| p.provider.id == "google")
        .unwrap();
    let client = &g.clients[0];
    assert_eq!(
        (client.client_id.as_str(), client.redirect_uri.as_str()),
        ("client-1.apps.example", REDIRECT)
    );
    // The client secret is sealed in the database, never plain on disk.
    for e in std::fs::read_dir(w.d.home.join("data")).unwrap().flatten() {
        let bytes = std::fs::read(e.path()).unwrap_or_default();
        assert!(
            !bytes
                .windows(b"placeholder-client-secret".len())
                .any(|x| x == b"placeholder-client-secret"),
            "{} holds the client secret",
            e.path().display()
        );
    }

    let e = error(&w, begin("https://other.example.com/connectors/callback")).await;
    assert!(e.contains("not the redirect URI"), "{e}");
    let Response::ConnectStart { url } = w.d.request(begin(REDIRECT)).await else {
        panic!()
    };
    assert!(
        url.starts_with("https://accounts.google.com/o/oauth2/v2/auth?"),
        "{url}"
    );
    assert!(
        url.contains("client_id=client-1.apps.example")
            && url.contains("code_challenge_method=S256")
    );
    assert!(!url.contains("placeholder-client-secret"));
    assert!(!w.d.log().contains("placeholder-client-secret"));

    // An unknown state never reaches Google.
    let e = error(
        &w,
        Request::ConnectFinish {
            state: "made-up".into(),
            code: Some("code".into()),
            error: None,
        },
    )
    .await;
    assert!(e.contains("start again"), "{e}");
    let e = error(
        &w,
        Request::ConnectFinish {
            state: "made-up".into(),
            code: None,
            error: Some("access_denied".into()),
        },
    )
    .await;
    assert!(e.contains("cancelled"), "{e}");
}

/// The `state` a sign-in address carries.
fn state_of(url: &str) -> String {
    let query = url.split_once('?').unwrap().1;
    form_urlencoded::parse(query.as_bytes())
        .find(|(k, _)| k == "state")
        .map(|(_, v)| v.into_owned())
        .unwrap()
}

#[tokio::test]
async fn each_sign_in_is_logged_with_its_client_and_a_refusal_says_why_and_through_which_client() {
    let w = World::start();
    for (label, id) in [
        (None, "client-1.apps.example"),
        (Some("Work"), "client-2.apps.example"),
    ] {
        ok(
            &w,
            Request::ConnectorClientSet {
                provider: "google".into(),
                client: None,
                label: label.map(Into::into),
                client_id: id.into(),
                client_secret: Some("placeholder-client-secret".into()),
                redirect_uri: REDIRECT.into(),
            },
        )
        .await;
    }
    let Response::Connectors { providers, .. } = w.d.request(Request::ConnectorList).await else {
        panic!()
    };
    let work = providers
        .iter()
        .find(|p| p.provider.id == "google")
        .unwrap()
        .clients[1]
        .id
        .clone();

    // The account the person means goes to Google as its sign-in hint.
    let Response::ConnectStart { url } =
        w.d.request(Request::ConnectBegin {
            provider: "google".into(),
            client: Some(work),
            scopes: vec!["gmail.readonly".into()],
            redirect_uri: REDIRECT.into(),
            reconnect: None,
            account: Some("alice@example.com".into()),
        })
        .await
    else {
        panic!()
    };
    assert!(url.contains("login_hint=alice%40example.com"), "{url}");
    let log = w.d.log();
    assert!(
        log.lines().any(|l| l.contains("connect begin")
            && l.contains("google")
            && l.contains("Work")
            && l.contains("…mple")),
        "{log}"
    );

    // Google's access_denied: through which client, and the usual causes in plain words.
    let e = error(
        &w,
        Request::ConnectFinish {
            state: state_of(&url),
            code: None,
            error: Some("access_denied".into()),
        },
    )
    .await;
    for part in [
        "Work OAuth client",
        "client id ending …mple",
        "Testing",
        "test user",
        "Internal",
    ] {
        assert!(e.contains(part), "{part} missing from: {e}");
    }
    let log = w.d.log();
    assert!(
        log.lines().any(|l| l.contains("connect finish")
            && l.contains("Work")
            && l.contains("access_denied")),
        "{log}"
    );
    // Its client id only by its ending, in the log and the refusal alike.
    assert!(!log.contains("client-2.apps.example"), "{log}");
    assert!(!e.contains("client-2.apps.example"), "{e}");
    assert!(!log.contains("placeholder-client-secret"));

    // A hint that is not an address is refused before anything reaches Google.
    let e = error(
        &w,
        Request::ConnectBegin {
            provider: "google".into(),
            client: None,
            scopes: vec!["gmail.readonly".into()],
            redirect_uri: REDIRECT.into(),
            reconnect: None,
            account: Some("not an address".into()),
        },
    )
    .await;
    assert!(e.contains("account"), "{e}");
}

/// A Google connection of `account`, stored as `Connect` stores one.
fn store_connection(w: &World, name: &str, account: &str) {
    let v = vault_of(&w.d.home);
    v.add(dine::vault::Credential {
        name: name.into(),
        env: "GOOGLE_WORKSPACE_CLI_TOKEN".into(),
        hosts: vec!["gmail.googleapis.com".into(), "www.googleapis.com".into()],
        value: "placeholder-access".into(),
        headers: vec!["Authorization".into()],
        oauth: Some(dine::oauth::Refresh {
            token_url: "https://oauth2.example/token".into(),
            client_id: "c".into(),
            client_secret: "placeholder-secret".into(),
            refresh_token: format!("placeholder-refresh-{name}"),
            scopes: vec!["https://www.googleapis.com/auth/gmail.readonly".into()],
            expires: u64::MAX / 2,
            ..Default::default()
        }),
        connection: Some(dine::vault::Connection {
            provider: "google".into(),
            account: account.into(),
            ..Default::default()
        }),
        ..Default::default()
    })
    .unwrap();
}

async fn connections(w: &World) -> Vec<dine_proto::CredentialInfo> {
    match w.d.request(Request::CredList).await {
        Response::Credentials { credentials } => credentials
            .into_iter()
            .filter(|c| c.connection.is_some())
            .collect(),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn two_accounts_list_apart_with_their_emails_and_a_rename_changes_only_the_shown_name() {
    let w = World::start();
    store_connection(
        &w,
        "google-alice-example-com-gmail-read",
        "alice@example.com",
    );
    store_connection(&w, "google-bob-example-org-gmail-read", "bob@example.org");
    let list = connections(&w).await;
    let labels: Vec<&str> = list
        .iter()
        .map(|c| c.connection.as_ref().unwrap().label.as_str())
        .collect();
    assert_eq!(
        labels,
        [
            "Google · alice@example.com · Gmail read-only",
            "Google · bob@example.org · Gmail read-only"
        ]
    );

    ok(
        &w,
        Request::ConnectionRename {
            credential: "google-bob-example-org-gmail-read".into(),
            label: Some("Work mail".into()),
        },
    )
    .await;
    let list = connections(&w).await;
    let bob = list
        .iter()
        .find(|c| c.id == "google-bob-example-org-gmail-read")
        .unwrap();
    let conn = bob.connection.as_ref().unwrap();
    assert_eq!(conn.label, "Google · bob@example.org · Work mail");
    assert_eq!(conn.named.as_deref(), Some("Work mail"));
    assert_eq!(conn.access, "Gmail read-only");
    // The token and the account are the provider's, untouched.
    let v = vault_of(&w.d.home);
    let stored = v
        .list()
        .unwrap()
        .into_iter()
        .find(|c| c.name == bob.id)
        .unwrap();
    assert_eq!(
        stored.oauth.unwrap().refresh_token,
        "placeholder-refresh-google-bob-example-org-gmail-read"
    );
    assert_eq!(stored.connection.unwrap().account, "bob@example.org");
    assert_eq!(stored.value, "placeholder-access");

    ok(
        &w,
        Request::ConnectionRename {
            credential: "google-bob-example-org-gmail-read".into(),
            label: None,
        },
    )
    .await;
    let list = connections(&w).await;
    assert_eq!(
        list[1].connection.as_ref().unwrap().label,
        "Google · bob@example.org · Gmail read-only"
    );

    let e = error(
        &w,
        Request::ConnectionRename {
            credential: "google-bob-example-org-gmail-read".into(),
            label: Some("two\nlines".into()),
        },
    )
    .await;
    assert!(e.contains("one line"), "{e}");
    w.add_credential();
    let e = error(
        &w,
        Request::ConnectionRename {
            credential: "anthropic".into(),
            label: Some("x".into()),
        },
    )
    .await;
    assert!(e.contains("no connection"), "{e}");
}

async fn token_providers_of(d: &common::Dine) -> Vec<dine_proto::connectors::TokenProvider> {
    let Response::Connectors {
        token_providers, ..
    } = d.request(Request::ConnectorList).await
    else {
        panic!("{}", d.log())
    };
    token_providers
}

#[tokio::test]
async fn the_machine_offers_the_built_in_services_and_those_its_owner_added() {
    // The owner's own service, defined in the machine's token-providers.json.
    let w = World::start();
    let list = token_providers_of(&w.d).await;
    let ids: Vec<&str> = list.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(ids, ["cloudflare", "slack", "twilio", "wiki"]);
    assert_eq!(list[3].hosts, ["wiki.example.com"]);
    assert!(list[3].lan);
}

/// A dined on a machine with a fleet, whose data directory `change` edits
/// first.
fn machine_with(change: impl FnOnce(&std::path::Path)) -> common::Dine {
    let msb = std::env::temp_dir().join(format!(
        "dine-token-providers-msb-{}-{}",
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
    common::Dine::start_with(env, |home| {
        common::fake::offline_fleet(home);
        change(&home.join("data"));
    })
}

#[tokio::test]
async fn the_owner_adds_and_removes_a_service_of_their_own_from_the_command_line() {
    let mut d = machine_with(|_| {});
    let ids = |l: Vec<dine_proto::connectors::TokenProvider>| -> Vec<String> {
        l.into_iter().map(|p| p.id).collect()
    };
    let out = d.cli(&[
        "connect",
        "provider",
        "add",
        "ledger",
        "--host",
        "ledger.example.com",
        "--header",
        "X-Api-Key",
        "--format",
        "{token}",
        "--lan",
    ]);
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(said.contains("restart dined"), "{said}");
    d.restart();
    let list = token_providers_of(&d).await;
    let ledger = list.iter().find(|p| p.id == "ledger").expect("offered");
    assert_eq!(ledger.header, "X-Api-Key");
    assert_eq!(ledger.env, "LEDGER_TOKEN");
    assert!(ledger.lan);

    // A whole definition from a file: every field, as written.
    let file = d.home.join("wiki.json");
    std::fs::write(&file, serde_json::to_vec(common::wiki()).unwrap()).unwrap();
    let from = [
        "connect",
        "provider",
        "add",
        "--from",
        file.to_str().unwrap(),
    ];
    // wiki is defined already: replacing it is asked for by name.
    assert!(!d.run(&from, "").status.success());
    d.cli(&[&from[..], &["--replace"]].concat());
    let ls = d.cli(&["connect", "provider", "ls"]);
    let ls = String::from_utf8_lossy(&ls.stdout);
    assert!(
        ls.contains("ledger") && ls.contains("wiki.example.com"),
        "{ls}"
    );

    // Refused: a name a built-in service has.
    let o = d.run(
        &[
            "connect",
            "provider",
            "add",
            "cloudflare",
            "--host",
            "x.example.com",
        ],
        "",
    );
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("already named"));

    // Taking a home-network service out lets every sandbox reach its host:
    // only with --force.
    assert!(
        !d.run(&["connect", "provider", "rm", "ledger"], "")
            .status
            .success()
    );
    d.cli(&["connect", "provider", "rm", "ledger", "--force"]);
    d.restart();
    assert_eq!(
        ids(token_providers_of(&d).await),
        ["cloudflare", "slack", "twilio", "wiki"]
    );
    assert_eq!(&token_providers_of(&d).await[3], common::wiki());
}

#[tokio::test]
async fn a_bad_token_providers_file_never_stops_the_machine() {
    let d =
        machine_with(|data| std::fs::write(data.join("token-providers.json"), "not json").unwrap());
    let ids: Vec<String> = token_providers_of(&d)
        .await
        .into_iter()
        .map(|p| p.id)
        .collect();
    assert_eq!(ids, ["cloudflare", "slack", "twilio"]);
    assert!(d.log().contains("token-providers.json"), "{}", d.log());
}

#[tokio::test]
async fn a_token_connection_lists_with_its_access_and_never_its_token() {
    let w = World::start();
    let v = vault_of(&w.d.home);
    v.add(dine::vault::Credential {
        name: "wiki-dine-agents-read".into(),
        env: "WIKI_TOKEN".into(),
        hosts: vec!["wiki.example.com".into()],
        value: "placeholder-wiki-token".into(),
        headers: vec!["Authorization".into()],
        connection: Some(dine::vault::Connection {
            provider: "wiki".into(),
            account: "dine agents".into(),
            token_scope: Some("read".into()),
            ..Default::default()
        }),
        ..Default::default()
    })
    .unwrap();
    let list = connections(&w).await;
    let text = serde_json::to_string(&list).unwrap();
    assert!(!text.contains("placeholder-wiki-token"), "{text}");
    let c = list[0].connection.as_ref().unwrap();
    assert_eq!(c.provider, "wiki");
    assert_eq!(c.label, "Wiki · dine agents · Read-only");
    assert_eq!(c.access, "Read-only");
    assert_eq!(c.capabilities[0].words(), "Wiki: read-only");
}

#[tokio::test]
async fn a_token_for_an_unknown_service_or_scope_is_refused() {
    let w = World::start();
    let e = error(
        &w,
        Request::TokenConnect {
            provider: "nowhere".into(),
            scope: "read".into(),
            token: "placeholder".into(),
            label: None,
            tags: vec![],
        },
    )
    .await;
    assert!(e.contains("no connector named nowhere"), "{e}");
    let e = error(
        &w,
        Request::TokenConnect {
            provider: "wiki".into(),
            scope: "admin".into(),
            token: "placeholder".into(),
            label: None,
            tags: vec![],
        },
    )
    .await;
    assert!(e.contains("no token scope admin"), "{e}");
}

#[tokio::test]
async fn a_sandbox_granted_a_token_connection_gets_its_skill_and_a_sandbox_without_it_does_not() {
    let w = World::start();
    w.add_credential();
    let v = vault_of(&w.d.home);
    v.add(dine::vault::Credential {
        name: "wiki-dine-agents-read".into(),
        env: "WIKI_TOKEN".into(),
        hosts: vec!["wiki.example.com".into()],
        value: "placeholder-wiki-token".into(),
        headers: vec!["Authorization".into()],
        connection: Some(dine::vault::Connection {
            provider: "wiki".into(),
            account: "dine agents".into(),
            token_scope: Some("read".into()),
            ..Default::default()
        }),
        ..Default::default()
    })
    .unwrap();
    // The machine on Wiki's home network.
    on_home_network(&w).await;
    let skill = ".claude/skills/dine-wiki/SKILL.md";
    let with = w.d.new_agent(&[
        "--agent",
        "claude",
        "--cred",
        "anthropic",
        "--cred",
        "wiki-dine-agents-read",
        "look at my wiki",
    ]);
    w.wait_running(&with).await;
    let body = std::fs::read_to_string(w.guest(&with).join("home/dine").join(skill)).unwrap();
    assert!(
        body.contains("$WIKI_TOKEN") && body.contains("read-only"),
        "{body}"
    );
    assert!(!body.contains("placeholder-wiki-token"));
    // And the list of everything it was given, with Wiki in it.
    let all = std::fs::read_to_string(
        w.guest(&with)
            .join("home/dine/.claude/skills/dine-connectors/SKILL.md"),
    )
    .unwrap();
    assert!(
        all.contains("## Wiki (read-only)") && all.contains("`$WIKI_TOKEN`"),
        "{all}"
    );
    for place in [".codex/skills", ".agents/skills"] {
        assert!(
            w.guest(&with)
                .join("home/dine")
                .join(place)
                .join("dine-wiki/SKILL.md")
                .exists()
        );
    }

    // Another machine with the same connection, granted to no sandbox.
    let w2 = World::start();
    w2.add_credential();
    let name = "wiki-dine-agents-read";
    let c = db_of(&w.d.home).credential_get(name).unwrap().unwrap();
    db_of(&w2.d.home).credential_put(&c).unwrap();
    let w = w2;
    let without =
        w.d.new_agent(&["--agent", "claude", "--cred", "anthropic", "hello"]);
    w.wait_running(&without).await;
    assert!(!w.guest(&without).join("home/dine").join(skill).exists());
}

async fn on_home_network(w: &World) {
    let set = Request::MachineSettingsSet {
        settings: dine_proto::MachineSettings {
            lan_hosts: vec!["wiki.example.com".into()],
            ..Default::default()
        },
    };
    match w.d.request(set).await {
        Response::MachineSettings { .. } => {}
        other => panic!("{other:?}"),
    }
}

// A machine that is not on Wiki's home network cannot reach it, so it
// refuses an agent granted Wiki instead of starting one that cannot
// work. On the machine that lists it among its LAN hosts, it starts.
#[tokio::test]
async fn an_agent_granted_a_home_network_service_starts_only_on_a_machine_that_reaches_it() {
    let w = World::start();
    w.add_credential();
    let v = vault_of(&w.d.home);
    v.add(dine::vault::Credential {
        name: "wiki-agents-read".into(),
        env: "WIKI_TOKEN".into(),
        hosts: vec!["wiki.example.com".into()],
        value: "placeholder-wiki-token".into(),
        headers: vec!["Authorization".into()],
        connection: Some(dine::vault::Connection {
            provider: "wiki".into(),
            account: "agents".into(),
            token_scope: Some("read".into()),
            ..Default::default()
        }),
        ..Default::default()
    })
    .unwrap();
    let new = |cred: &str| Request::New {
        projects: vec![],
        agent: dine_proto::AgentSpec {
            harness: dine_proto::Harness::Command { line: "sh".into() },
            prompt: None,
        },
        credentials: Some(vec![cred.into()]),
        files: vec![],
        network: None,
        delegate: 0,
        browser_profiles: vec![],
        bare: None,
        tune: Default::default(),
    };
    let why = error(&w, new("wiki-agents-read")).await;
    assert!(why.starts_with("Wiki is on a home network"), "{why}");
    on_home_network(&w).await;
    match w.d.request(new("wiki-agents-read")).await {
        Response::Created { .. } => {}
        other => panic!("{other:?}\n{}", w.d.log()),
    }
}

fn db_of(home: &std::path::Path) -> std::sync::Arc<dine::state::Db> {
    common::state_db(home)
}

fn vault_of(home: &std::path::Path) -> dine::vault::Vault {
    dine::vault::Vault::on(db_of(home))
}

fn set_client(label: &str, client_id: &str) -> Request {
    Request::ConnectorClientSet {
        provider: "google".into(),
        client: None,
        label: Some(label.into()),
        client_id: client_id.into(),
        client_secret: Some(format!("placeholder-secret-{label}")),
        redirect_uri: REDIRECT.into(),
    }
}

async fn google_clients(w: &World) -> Vec<dine_proto::connectors::ClientInfo> {
    match w.d.request(Request::ConnectorList).await {
        Response::Connectors { providers, .. } => {
            providers
                .into_iter()
                .find(|p| p.provider.id == "google")
                .unwrap()
                .clients
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn each_client_lists_the_accounts_it_connected_and_one_in_use_is_not_removed() {
    let w = World::start();
    ok(&w, set_client("Personal", "client-1.apps.example")).await;
    ok(&w, set_client("Work", "client-2.apps.example")).await;
    let clients = google_clients(&w).await;
    let (personal, work) = (clients[0].id.clone(), clients[1].id.clone());
    store_connection(
        &w,
        "google-alice-example-com-gmail-read",
        "alice@example.com",
    );
    let v = vault_of(&w.d.home);
    let mut c = v
        .list()
        .unwrap()
        .into_iter()
        .find(|c| c.name == "google-alice-example-com-gmail-read")
        .unwrap();
    c.connection.as_mut().unwrap().client = Some(personal.clone());
    v.add(c).unwrap();

    let clients = google_clients(&w).await;
    let seen: Vec<(&str, &str, Vec<&str>)> = clients
        .iter()
        .map(|c| {
            (
                c.label.as_str(),
                c.client_id.as_str(),
                c.accounts.iter().map(String::as_str).collect(),
            )
        })
        .collect();
    assert_eq!(
        seen,
        [
            (
                "Personal",
                "client-1.apps.example",
                vec!["alice@example.com"]
            ),
            ("Work", "client-2.apps.example", vec![])
        ]
    );

    // A connection starts through the client asked for, the default otherwise.
    let start = |client: Option<String>| Request::ConnectBegin {
        provider: "google".into(),
        client,
        scopes: vec!["gmail.readonly".into()],
        redirect_uri: REDIRECT.into(),
        reconnect: None,
        account: None,
    };
    let Response::ConnectStart { url } = w.d.request(start(Some(work.clone()))).await else {
        panic!()
    };
    assert!(url.contains("client_id=client-2.apps.example"), "{url}");
    let Response::ConnectStart { url } = w.d.request(start(None)).await else {
        panic!()
    };
    assert!(url.contains("client_id=client-1.apps.example"), "{url}");

    let e = error(
        &w,
        Request::ConnectorClientRemove {
            provider: "google".into(),
            client: Some(personal.clone()),
        },
    )
    .await;
    assert!(e.contains("alice@example.com"), "{e}");
    ok(
        &w,
        Request::ConnectorClientRename {
            provider: "google".into(),
            client: work.clone(),
            label: "Work Workspace".into(),
        },
    )
    .await;
    assert_eq!(google_clients(&w).await[1].label, "Work Workspace");
    ok(
        &w,
        Request::ConnectorClientRemove {
            provider: "google".into(),
            client: Some(work),
        },
    )
    .await;
    assert_eq!(google_clients(&w).await.len(), 1);
}

#[tokio::test]
async fn the_cli_adds_lists_and_removes_clients_and_takes_the_secret_on_stdin_only() {
    let w = World::start();
    for (label, id) in [
        ("Personal", "client-1.apps.example"),
        ("Work", "client-2.apps.example"),
    ] {
        let out = w.d.run(
            &[
                "connect",
                "client",
                "add",
                "google",
                "--label",
                label,
                "--client-id",
                id,
                "--redirect-uri",
                REDIRECT,
            ],
            &format!("placeholder-secret-{label}\n"),
        );
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let clients = google_clients(&w).await;
    assert_eq!(
        clients
            .iter()
            .map(|c| (c.label.as_str(), c.client_id.as_str()))
            .collect::<Vec<_>>(),
        [
            ("Personal", "client-1.apps.example"),
            ("Work", "client-2.apps.example")
        ]
    );

    let ls = w.d.cli(&["connect", "client", "ls"]);
    let text = String::from_utf8_lossy(&ls.stdout);
    for want in ["Personal", "Work", "…mple"] {
        assert!(text.contains(want), "{text}");
    }
    assert!(!text.contains("client-1.apps.example"), "{text}");
    assert!(!text.contains("placeholder-secret"), "{text}");

    w.d.cli(&["connect", "client", "rm", "google", &clients[1].id]);
    assert_eq!(google_clients(&w).await.len(), 1);
    let out =
        w.d.run(&["connect", "client", "rm", "google", "nonesuch"], "");
    assert!(!out.status.success());
}

/// A stand-in for Cloudflare's API on 127.0.0.1: every token is active,
/// with its id named after the token, and reaches one account and its
/// zone. Its address goes in dined's `DINE_CLOUDFLARE_API`.
async fn fake_cloudflare() -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            tokio::spawn(async move {
                let mut req = Vec::new();
                let mut buf = vec![0u8; 8192];
                while !String::from_utf8_lossy(&req).contains("\r\n\r\n") {
                    let n = s.read(&mut buf).await.unwrap();
                    if n == 0 {
                        return;
                    }
                    req.extend_from_slice(&buf[..n]);
                }
                let text = String::from_utf8_lossy(&req).to_string();
                let path = text.split(' ').nth(1).unwrap_or("").to_owned();
                let token = text
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("authorization: bearer ")
                            .map(str::to_owned)
                    })
                    .unwrap_or_default();
                let result = if path.starts_with("/user/tokens/verify") {
                    format!(
                        r#"{{"id":"id-{token}","status":"active","expires_on":"2027-06-01T00:00:00Z"}}"#
                    )
                } else if path.starts_with("/accounts") {
                    r#"[{"id":"acc1","name":"Example Co"}]"#.into()
                } else if path.starts_with("/zones") {
                    r#"[{"id":"zone1","name":"example.com","account":{"id":"acc1"}}]"#.into()
                } else {
                    "null".into()
                };
                let body = format!(
                    r#"{{"success":true,"errors":[],"result":{result},"result_info":{{"page":1,"total_pages":1}}}}"#
                );
                let out = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(out.as_bytes()).await;
            });
        }
    });
    base
}

// Two threads: the stand-in answers while this one waits for the CLI.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cloudflare_token_connects_from_the_cli_with_its_name_and_tags_and_shows_what_it_reaches()
{
    let api = fake_cloudflare().await;
    let w = World::start_with(vec![("DINE_CLOUDFLARE_API".into(), api)]);
    let out = w.d.run(
        &[
            "connect",
            "cloudflare",
            "--label",
            "Deploys",
            "--tag",
            "work",
            "--tag",
            "Web",
        ],
        "placeholder-cf-one\n",
    );
    let said = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(
        out.status.success(),
        "{said}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    for fact in [
        "Deploys",
        "Example Co (acc1)",
        "example.com (zone1)",
        "2027-06-01",
    ] {
        assert!(said.contains(fact), "{fact} missing from {said}");
    }
    assert!(!said.contains("placeholder-cf-one"), "{said}");

    // A second token of the same account is a connection of its own.
    let out = w.d.run(&["connect", "cloudflare"], "placeholder-cf-two\n");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let list = connections(&w).await;
    let text = serde_json::to_string(&list).unwrap();
    assert!(!text.contains("placeholder-cf-"), "{text}");
    assert_eq!(list.len(), 2, "{text}");
    let named = list
        .iter()
        .find(|c| c.connection.as_ref().unwrap().named.as_deref() == Some("Deploys"))
        .expect("the named one");
    assert_eq!(named.tags, ["work", "web"]);
    assert_eq!(named.env, "CLOUDFLARE_API_TOKEN");
    let conn = named.connection.as_ref().unwrap();
    assert_eq!(conn.provider, "cloudflare");
    assert_eq!(conn.label, "Cloudflare · Deploys");
    assert_eq!(conn.accounts[0].id, "acc1");
    assert_eq!(conn.zones[0].name, "example.com");
    assert_eq!(conn.zones[0].account.as_deref(), Some("acc1"));
    assert_eq!(conn.expires, Some(1_811_808_000));
    let other = list.iter().find(|c| c.id != named.id).unwrap();
    assert_eq!(other.connection.as_ref().unwrap().account, "Example Co");
}

#[tokio::test]
async fn the_cli_takes_a_token_on_stdin_only_and_refuses_an_empty_one() {
    let w = World::start();
    let out = w.d.run(&["connect", "cloudflare"], "\n");
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("stdin"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out =
        w.d.run(&["connect", "cloudflare", "placeholder-cf-arg"], "");
    assert!(!out.status.success(), "a token is never an argument");
    assert!(connections(&w).await.is_empty());
}
