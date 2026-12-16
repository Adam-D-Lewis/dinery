//! Connecting an account with OAuth 2.0 (authorization code with PKCE)
//! against a stand-in provider that answers like Google: the browser only
//! carries the code back, dined exchanges it with the verifier and client
//! secret, names the account, and keeps the refresh token.

use crate::common;

use dine::authz::Principal;
use dine::connect::{Begin, Client, Connector, revoke};
use dine_proto::connectors::{Provider, provider};
use dine_proto::profile::Role;
use sha2::Digest;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// One recorded request: its first line, headers and body.
#[derive(Clone, Debug)]
struct Seen {
    line: String,
    head: String,
    body: String,
}

/// A provider on 127.0.0.1: `/token`, `/userinfo` and `/revoke` answer
/// with the given status and body.
struct Fake {
    base: String,
    seen: Arc<Mutex<Vec<Seen>>>,
}

type Answers = Vec<(&'static str, u16, String)>;

async fn fake(answers: Answers) -> Fake {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let answers = Arc::new(answers);
    tokio::spawn(async move {
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            let (log, answers) = (log.clone(), answers.clone());
            tokio::spawn(async move {
                let mut req = Vec::new();
                let mut buf = vec![0u8; 8192];
                let (line, head, body) = loop {
                    let n = s.read(&mut buf).await.unwrap();
                    req.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&req).to_string();
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let len = head
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length: ")
                                    .map(|v| v.trim().parse::<usize>().unwrap())
                            })
                            .unwrap_or(0);
                        if body.len() >= len || n == 0 {
                            break (
                                head.lines().next().unwrap().to_owned(),
                                head.to_owned(),
                                body.to_owned(),
                            );
                        }
                    }
                };
                log.lock().unwrap().push(Seen {
                    line: line.clone(),
                    head,
                    body,
                });
                let path = line.split(' ').nth(1).unwrap_or("").to_owned();
                let (status, body) = answers
                    .iter()
                    .find(|(p, _, _)| path.starts_with(p))
                    .map(|(_, s, b)| (*s, b.clone()))
                    .unwrap_or((404, "{}".into()));
                let out = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(out.as_bytes()).await;
            });
        }
    });
    Fake { base, seen }
}

impl Fake {
    /// Google's definition, with every endpoint here.
    fn provider(&self) -> Provider {
        let mut p = provider("google").unwrap().clone();
        p.auth_url = "https://accounts.example/auth".into();
        p.token_url = format!("{}/token", self.base);
        p.revoke_url = Some(format!("{}/revoke", self.base));
        p.identity.url = format!("{}/userinfo", self.base);
        p
    }

    fn seen(&self, path: &str) -> Vec<Seen> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|s| s.line.split(' ').nth(1).unwrap_or("").starts_with(path))
            .cloned()
            .collect()
    }
}

const REDIRECT: &str = "https://dine.example.com/connectors/callback";

fn client() -> Client {
    Client {
        id: "personal".into(),
        label: "Personal".into(),
        client_id: "client-1.apps.example".into(),
        client_secret: "placeholder-client-secret".into(),
        redirect_uri: REDIRECT.into(),
    }
}

fn token_answer(scope: &str, refresh: bool) -> String {
    let refresh = if refresh {
        r#","refresh_token":"placeholder-refresh-token""#
    } else {
        ""
    };
    format!(
        r#"{{"access_token":"placeholder-access-token","expires_in":3599,"scope":"{scope}","token_type":"Bearer"{refresh}}}"#
    )
}

fn userinfo() -> (&'static str, u16, String) {
    (
        "/userinfo",
        200,
        r#"{"sub":"1","email":"alice@example.com","email_verified":true}"#.into(),
    )
}

fn alice() -> Principal {
    Principal::User {
        email: "alice@example.com".into(),
        role: Role::Member,
    }
}

fn query(url: &str) -> Vec<(String, String)> {
    let q = url.split_once('?').unwrap().1;
    form_urlencoded::parse(q.as_bytes()).into_owned().collect()
}

fn get<'a>(form: &'a [(String, String)], k: &str) -> &'a str {
    form.iter()
        .find(|(x, _)| x == k)
        .map(|(_, v)| v.as_str())
        .unwrap_or_else(|| panic!("no {k} in {form:?}"))
}

fn begin<'a>(p: &'a Provider, c: &'a Client, scopes: &[&str], by: Principal) -> Begin<'a> {
    Begin {
        provider: p,
        client: c,
        scopes: scopes.iter().map(|s| s.to_string()).collect(),
        redirect_uri: REDIRECT.into(),
        by,
        reconnect: None,
        account: None,
    }
}

const NOW: u64 = 1_800_000_000;

#[tokio::test]
async fn the_code_is_exchanged_by_dined_with_the_pkce_verifier_and_the_account_names_the_credential()
 {
    let gmail = "https://www.googleapis.com/auth/gmail.readonly";
    let f = fake(vec![
        (
            "/token",
            200,
            token_answer(
                &format!("{gmail} openid https://www.googleapis.com/auth/userinfo.email"),
                true,
            ),
        ),
        userinfo(),
    ])
    .await;
    let (p, c) = (f.provider(), client());
    let x = Connector::new(dine::push::http_client().unwrap());
    let url = x
        .begin(begin(&p, &c, &["gmail.readonly"], alice()), NOW)
        .unwrap();

    // The browser goes to the provider with a state and an S256 challenge.
    assert!(url.starts_with("https://accounts.example/auth?"), "{url}");
    let q = query(&url);
    assert_eq!(get(&q, "response_type"), "code");
    assert_eq!(get(&q, "client_id"), "client-1.apps.example");
    assert_eq!(get(&q, "redirect_uri"), REDIRECT);
    assert_eq!(get(&q, "scope"), format!("{gmail} openid email profile"));
    assert_eq!(get(&q, "code_challenge_method"), "S256");
    assert_eq!(get(&q, "access_type"), "offline");
    // A new connection always shows Google's account chooser, so a second
    // account can be picked while the browser is signed in to the first.
    assert_eq!(get(&q, "prompt"), "select_account consent");
    assert!(!q.iter().any(|(k, _)| k == "login_hint"));
    let state = get(&q, "state").to_owned();
    let challenge = get(&q, "code_challenge").to_owned();
    assert!(state.len() >= 43, "a state of 256 random bits");
    assert!(!url.contains("placeholder-client-secret"));

    let done = x
        .finish(&state, "placeholder-code", &alice(), NOW + 30)
        .await
        .unwrap();
    assert!(!done.reconnect);
    let cred = done.credential;

    let token = &f.seen("/token")[0];
    let form: Vec<(String, String)> = form_urlencoded::parse(token.body.as_bytes())
        .into_owned()
        .collect();
    assert_eq!(get(&form, "grant_type"), "authorization_code");
    assert_eq!(get(&form, "code"), "placeholder-code");
    assert_eq!(get(&form, "redirect_uri"), REDIRECT);
    assert_eq!(get(&form, "client_secret"), "placeholder-client-secret");
    let verifier = get(&form, "code_verifier");
    let hashed = data_encoding::BASE64URL_NOPAD.encode(&sha2::Sha256::digest(verifier.as_bytes()));
    assert_eq!(hashed, challenge, "the verifier answers the challenge");
    let ui = &f.seen("/userinfo")[0];
    assert!(ui.line.starts_with("GET "));
    assert!(
        ui.head
            .to_ascii_lowercase()
            .contains("authorization: bearer placeholder-access-token")
    );

    // One credential: the access token as its value, sent only in the
    // Authorization header to the hosts Gmail needs; the refresh token kept.
    let tag = dine::scope::tag("alice@example.com");
    assert!(
        cred.name.starts_with(&format!("{tag}google-")),
        "{}",
        cred.name
    );
    assert_eq!(cred.env, "GOOGLE_WORKSPACE_CLI_TOKEN");
    assert_eq!(cred.hosts, ["gmail.googleapis.com", "www.googleapis.com"]);
    assert_eq!(cred.headers, ["Authorization"]);
    assert_eq!(cred.value, "placeholder-access-token");
    let o = cred.oauth.as_ref().unwrap();
    assert_eq!(o.refresh_token, "placeholder-refresh-token");
    assert_eq!(o.token_url, p.token_url);
    assert_eq!(o.expires, NOW + 30 + 3599);
    let conn = cred.connection.as_ref().unwrap();
    assert_eq!(
        (conn.provider.as_str(), conn.account.as_str()),
        ("google", "alice@example.com")
    );
    // Nothing secret in what gets logged.
    let shown = format!("{cred:?}");
    assert!(
        !shown.contains("placeholder-refresh-token") && !shown.contains("placeholder-access-token")
    );
}

#[tokio::test]
async fn a_state_works_once_only_for_who_began_it_and_only_for_ten_minutes() {
    let f = fake(vec![
        (
            "/token",
            200,
            token_answer("https://www.googleapis.com/auth/gmail.readonly", true),
        ),
        userinfo(),
    ])
    .await;
    let (p, c) = (f.provider(), client());
    let x = Connector::new(dine::push::http_client().unwrap());
    let state_of = |url: String| get(&query(&url), "state").to_owned();

    let s = state_of(
        x.begin(begin(&p, &c, &["gmail.readonly"], alice()), NOW)
            .unwrap(),
    );
    let bob = Principal::User {
        email: "bob@example.com".into(),
        role: Role::Member,
    };
    let e = x
        .finish(&s, "code", &bob, NOW)
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("started by someone else"), "{e}");
    // Refused before anything reached the provider, and gone afterwards.
    assert!(f.seen("/token").is_empty());
    assert!(x.finish(&s, "code", &alice(), NOW).await.is_err());

    let s = state_of(
        x.begin(begin(&p, &c, &["gmail.readonly"], alice()), NOW)
            .unwrap(),
    );
    let e = x
        .finish(&s, "code", &alice(), NOW + 601)
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("start again"), "{e}");

    let e = x
        .finish("made-up", "code", &alice(), NOW)
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("start again"), "{e}");
    assert!(f.seen("/token").is_empty());

    let s = state_of(
        x.begin(begin(&p, &c, &["gmail.readonly"], alice()), NOW)
            .unwrap(),
    );
    x.finish(&s, "code", &alice(), NOW).await.unwrap();
    assert!(
        x.finish(&s, "code", &alice(), NOW).await.is_err(),
        "used once"
    );
}

#[tokio::test]
async fn a_redirect_uri_other_than_the_clients_is_refused_before_the_browser_leaves() {
    let f = fake(vec![]).await;
    let (p, c) = (f.provider(), client());
    let x = Connector::new(dine::push::http_client().unwrap());
    let mut b = begin(&p, &c, &["gmail.readonly"], alice());
    b.redirect_uri = "https://dine.example.com/connectors/callback/".into();
    let e = x.begin(b, NOW).unwrap_err().to_string();
    assert!(e.contains("redirect URI"), "{e}");
    let mut b = begin(&p, &c, &["gmail.nope"], alice());
    b.redirect_uri = REDIRECT.into();
    assert!(x.begin(b, NOW).is_err(), "an unknown scope");
}

#[tokio::test]
async fn the_connection_covers_only_what_the_person_allowed_on_the_consent_screen() {
    // Google lets a person untick scopes: only Drive came back.
    let f = fake(vec![
        (
            "/token",
            200,
            token_answer(
                "https://www.googleapis.com/auth/drive.readonly openid",
                true,
            ),
        ),
        userinfo(),
    ])
    .await;
    let (p, c) = (f.provider(), client());
    let x = Connector::new(dine::push::http_client().unwrap());
    let url = x
        .begin(
            begin(&p, &c, &["gmail.readonly", "drive.readonly"], alice()),
            NOW,
        )
        .unwrap();
    let s = get(&query(&url), "state").to_owned();
    let cred = x
        .finish(&s, "code", &alice(), NOW)
        .await
        .unwrap()
        .credential;
    assert_eq!(cred.hosts, ["www.googleapis.com"]);
    assert_eq!(
        cred.oauth.unwrap().scopes,
        ["https://www.googleapis.com/auth/drive.readonly", "openid"]
    );

    // Nothing of what was asked: no credential.
    let f = fake(vec![
        ("/token", 200, token_answer("openid", true)),
        userinfo(),
    ])
    .await;
    let p = f.provider();
    let url = x
        .begin(begin(&p, &c, &["gmail.readonly"], alice()), NOW)
        .unwrap();
    let s = get(&query(&url), "state").to_owned();
    let e = x
        .finish(&s, "code", &alice(), NOW)
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("none of the access"), "{e}");
}

#[tokio::test]
async fn no_refresh_token_or_a_refused_code_stores_nothing_and_says_why() {
    let gmail = "https://www.googleapis.com/auth/gmail.readonly";
    let f = fake(vec![
        ("/token", 200, token_answer(gmail, false)),
        userinfo(),
    ])
    .await;
    let (p, c) = (f.provider(), client());
    let x = Connector::new(dine::push::http_client().unwrap());
    let url = x
        .begin(begin(&p, &c, &["gmail.readonly"], alice()), NOW)
        .unwrap();
    let s = get(&query(&url), "state").to_owned();
    let e = x
        .finish(&s, "code", &alice(), NOW)
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("no refresh token"), "{e}");

    let f = fake(vec![(
        "/token",
        400,
        r#"{"error":"invalid_grant","error_description":"Malformed auth code."}"#.into(),
    )])
    .await;
    let p = f.provider();
    let url = x
        .begin(begin(&p, &c, &["gmail.readonly"], alice()), NOW)
        .unwrap();
    let s = get(&query(&url), "state").to_owned();
    let e = x
        .finish(&s, "code", &alice(), NOW)
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("invalid_grant"), "{e}");
}

#[tokio::test]
async fn a_reconnect_replaces_the_same_credential_and_must_be_the_same_account() {
    let gmail = "https://www.googleapis.com/auth/gmail.readonly";
    let f = fake(vec![("/token", 200, token_answer(gmail, true)), userinfo()]).await;
    let (p, c) = (f.provider(), client());
    let x = Connector::new(dine::push::http_client().unwrap());
    let mut b = begin(&p, &c, &["gmail.readonly"], alice());
    b.reconnect = Some(("u-1234abcd-google-1".into(), "alice@example.com".into()));
    let url = x.begin(b, NOW).unwrap();
    // Google starts on the same account, with no chooser.
    let q = query(&url);
    assert_eq!(get(&q, "login_hint"), "alice@example.com");
    assert_eq!(get(&q, "prompt"), "consent");
    let s = get(&q, "state").to_owned();
    let done = x.finish(&s, "code", &alice(), NOW).await.unwrap();
    assert!(done.reconnect);
    let cred = done.credential;
    assert_eq!(cred.name, "u-1234abcd-google-1");
    assert_eq!(cred.oauth.unwrap().error, None);

    let mut b = begin(&p, &c, &["gmail.readonly"], alice());
    b.reconnect = Some(("u-1234abcd-google-1".into(), "carol@example.com".into()));
    let url = x.begin(b, NOW).unwrap();
    let s = get(&query(&url), "state").to_owned();
    let e = x
        .finish(&s, "code", &alice(), NOW)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        e.contains("carol@example.com") && e.contains("alice@example.com"),
        "{e}"
    );
}

#[tokio::test]
async fn a_disconnect_revokes_the_refresh_token_at_the_provider() {
    let f = fake(vec![("/revoke", 200, "{}".into())]).await;
    let http = dine::push::http_client().unwrap();
    revoke(
        &http,
        &format!("{}/revoke", f.base),
        "placeholder-refresh-token",
        "refresh_token",
        Some(("client-1", "placeholder-client-secret")),
    )
    .await
    .unwrap();
    let r = &f.seen("/revoke")[0];
    assert!(r.line.starts_with("POST "));
    assert!(
        r.head
            .to_ascii_lowercase()
            .contains("application/x-www-form-urlencoded")
    );
    // RFC 7009 2.1: a confidential client authenticates when it revokes.
    assert_eq!(
        r.body,
        "token=placeholder-refresh-token&token_type_hint=refresh_token&client_id=client-1&client_secret=placeholder-client-secret"
    );

    // Already revoked or expired at the provider: nothing left to revoke.
    let f = fake(vec![(
        "/revoke",
        400,
        r#"{"error":"invalid_token"}"#.into(),
    )])
    .await;
    revoke(
        &http,
        &format!("{}/revoke", f.base),
        "t",
        "refresh_token",
        None,
    )
    .await
    .unwrap();

    // Any other 400 (the client was refused): the token may still work.
    let f = fake(vec![(
        "/revoke",
        400,
        r#"{"error":"invalid_client"}"#.into(),
    )])
    .await;
    let e = revoke(
        &http,
        &format!("{}/revoke", f.base),
        "t",
        "refresh_token",
        Some(("c", "s")),
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(e.contains("invalid_client"), "{e}");

    // The provider did not answer: the token may still work, so say so.
    let f = fake(vec![("/revoke", 503, "{}".into())]).await;
    let e = revoke(
        &http,
        &format!("{}/revoke", f.base),
        "t",
        "refresh_token",
        None,
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(e.contains("503"), "{e}");
}

mod placing {
    use dine::connect::{base_name, place};
    use dine::vault::{Connection, Credential};
    use dine_proto::connectors::provider;

    fn conn(name: &str, account: &str, scopes: &[&str]) -> Credential {
        let g = provider("google").unwrap();
        Credential {
            name: name.into(),
            env: "GOOGLE_WORKSPACE_CLI_TOKEN".into(),
            hosts: vec!["www.googleapis.com".into()],
            value: "placeholder-access".into(),
            oauth: Some(dine::oauth::Refresh {
                scopes: scopes
                    .iter()
                    .map(|s| g.scope(s).unwrap().scope.clone())
                    .chain(["openid".to_owned()])
                    .collect(),
                refresh_token: format!("placeholder-refresh-{name}"),
                ..Default::default()
            }),
            connection: Some(Connection {
                provider: "google".into(),
                account: account.into(),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn new(account: &str, scopes: &[&str]) -> Credential {
        let g = provider("google").unwrap();
        let ids: Vec<String> = scopes.iter().map(|s| s.to_string()).collect();
        conn(&base_name(g, account, &ids, ""), account, scopes)
    }

    #[test]
    fn a_name_says_provider_account_and_access_and_fits_the_vault() {
        let g = provider("google").unwrap();
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(
            base_name(g, "alice@example.com", &s(&["gmail.readonly"]), ""),
            "google-alice-example-com-gmail-read"
        );
        // Longer access words shorten the account part, never past 40.
        let two = base_name(
            g,
            "alice@example.com",
            &s(&["drive.readonly", "gmail.readonly"]),
            "",
        );
        assert!(
            two.starts_with("google-alice-exam") && two.ends_with("-gmail-read-drive-read"),
            "{two}"
        );
        assert!(two.len() <= 40, "{two}");
        // A person's own connections carry their 11-character prefix within 40.
        let tag = dine::scope::tag("alice@example.com");
        let long = base_name(
            g,
            "a.very.long.name@subsidiary.example.com",
            &s(&["calendar.readonly"]),
            &tag,
        );
        assert!(long.starts_with(&format!("{tag}google-a-very")), "{long}");
        assert!(
            long.len() <= 40 && long.ends_with("calendar-read"),
            "{long}"
        );
        assert!(!long.contains("--") && !long.ends_with('-'));
    }

    /// OpenAI grants every ChatGPT sign-in the same OAuth scopes, so the
    /// connection's own choice says what it reaches: one made with `--apps`
    /// is a connection of its own beside the account's Codex-only one, never
    /// over it; signing in again the same way updates that one.
    #[test]
    fn a_chatgpt_connection_with_the_apps_is_its_own_beside_a_codex_only_one() {
        let p = dine_proto::connectors::provider("chatgpt").unwrap();
        let chatgpt = |apps: bool| {
            let scopes = dine::codex::catalogue_scopes(apps);
            let name = dine::connect::base_name(p, "alice@example.com", &scopes, "");
            dine::codex::credential(
                name,
                dine::codex::Tokens {
                    id_token: "h.p.s".into(),
                    access_token: "a".into(),
                    refresh_token: "r".into(),
                    expires: 4_000_000_000,
                    scopes: vec!["openid".into(), "profile".into(), "email".into()],
                },
                dine::codex::IdInfo {
                    email: Some("alice@example.com".into()),
                    account_id: Some("acct-1".into()),
                },
                apps,
                1,
            )
        };
        let codex = chatgpt(false);
        assert_eq!(codex.name, "chatgpt-alice-example-com-codex");
        assert_eq!(dine::connect::scopes_of(&codex), ["codex"]);
        let apps = place(std::slice::from_ref(&codex), chatgpt(true), "");
        assert_eq!(apps.name, "chatgpt-alice-example-com-codex-apps");
        assert!(apps.connection.as_ref().unwrap().apps);
        assert_eq!(dine::connect::scopes_of(&apps), ["codex", "apps"]);
        let mut renamed = codex.clone();
        renamed.name = "chatgpt-work".into();
        let again = place(&[renamed, apps.clone()], chatgpt(false), "");
        assert_eq!(again.name, "chatgpt-work", "the Codex-only one, updated");
        assert!(!again.connection.unwrap().apps);
    }

    #[test]
    fn another_account_is_added_beside_the_first_never_over_it() {
        let alice = new("alice@example.com", &["gmail.readonly"]);
        let bob = place(
            std::slice::from_ref(&alice),
            new("bob@example.org", &["gmail.readonly"]),
            "",
        );
        assert_ne!(bob.name, alice.name);
        assert_eq!(bob.connection.as_ref().unwrap().account, "bob@example.org");
    }

    #[test]
    fn the_same_account_with_the_same_access_updates_that_connection_and_keeps_its_name() {
        let mut was = new("alice@example.com", &["gmail.readonly"]);
        was.name = "google-alice-mail".into();
        was.connection.as_mut().unwrap().label = Some("Personal mail".into());
        let again = place(
            &[was.clone()],
            new("Alice@Example.com", &["gmail.readonly"]),
            "",
        );
        assert_eq!(again.name, "google-alice-mail");
        assert_eq!(
            again.connection.unwrap().label.as_deref(),
            Some("Personal mail")
        );
    }

    #[test]
    fn the_same_account_with_other_access_is_a_connection_of_its_own() {
        let mail = new("alice@example.com", &["gmail.readonly"]);
        let drive = place(
            std::slice::from_ref(&mail),
            new("alice@example.com", &["drive.readonly"]),
            "",
        );
        assert_ne!(drive.name, mail.name);
    }

    #[test]
    fn a_taken_name_gets_a_number_and_the_credential_holding_it_is_left_alone() {
        let g = provider("google").unwrap();
        let ids = vec!["gmail.readonly".to_owned()];
        // Someone else's credential already has the name this one would get:
        // a plain key, then a connection of another account whose name was cut short.
        let mut key = Credential {
            name: base_name(g, "alice@example.com", &ids, ""),
            ..Default::default()
        };
        let other = conn(
            &format!("{}-2", key.name),
            "alice@example.co",
            &["gmail.readonly"],
        );
        let placed = place(
            &[key.clone(), other.clone()],
            new("alice@example.com", &["gmail.readonly"]),
            "",
        );
        assert_eq!(placed.name, format!("{}-3", key.name));
        // Only a person's own connections can be updated: the same account
        // under another prefix is someone else's.
        key.name = "u-00000000-google-alice-example-com-gma".into();
        let theirs = conn(&key.name, "alice@example.com", &["gmail.readonly"]);
        let mine = place(
            std::slice::from_ref(&theirs),
            new("alice@example.com", &["gmail.readonly"]),
            "",
        );
        assert_ne!(mine.name, theirs.name);
    }
}

// API token connections: the owner pastes a token made in the service
// itself; dined asks the service whose token it is and what it allows
// before keeping it.

fn wiki_here(f: &Fake) -> dine_proto::connectors::TokenProvider {
    let mut p = common::wiki().clone();
    p.check.as_mut().unwrap().url = format!("{}/api/v1/auth/caller", f.base);
    p
}

fn caller(scope: &str) -> (&'static str, u16, String) {
    (
        "/api/v1/auth/caller",
        200,
        format!(
            r#"{{"via":"token","token":{{"id":"t-1","name":"dine agents","scope":"{scope}"}}}}"#
        ),
    )
}

const PASTED: &str = "placeholder-pasted-token";

#[tokio::test]
async fn a_pasted_token_is_checked_with_the_service_and_kept_for_its_hosts_and_header_only() {
    let f = fake(vec![caller("read")]).await;
    let p = wiki_here(&f);
    let c = dine::connect::token_connection(
        &dine::push::http_client().unwrap(),
        &p,
        PASTED,
        "read",
        None,
        "",
        NOW,
    )
    .await
    .unwrap();
    assert_eq!(c.name, "wiki-dine-agents-read");
    assert_eq!(c.env, "WIKI_TOKEN");
    assert_eq!(c.hosts, ["wiki.example.com"]);
    assert_eq!(c.headers, ["Authorization"]);
    assert_eq!(c.value, PASTED);
    assert_eq!(c.grant_by_default, Some(false));
    let conn = c.connection.unwrap();
    assert_eq!(conn.provider, "wiki");
    assert_eq!(conn.account, "dine agents");
    assert_eq!(conn.token_scope.as_deref(), Some("read"));
    let seen = f.seen("/api/v1/auth/caller");
    assert_eq!(seen.len(), 1);
    assert!(
        seen[0]
            .head
            .to_ascii_lowercase()
            .contains(&format!("authorization: bearer {PASTED}")),
        "{}",
        seen[0].head
    );
}

#[tokio::test]
async fn a_token_the_service_refuses_is_not_kept() {
    let f = fake(vec![("/api/v1/auth/caller", 401, "{}".into())]).await;
    let p = wiki_here(&f);
    let e = dine::connect::token_connection(
        &dine::push::http_client().unwrap(),
        &p,
        PASTED,
        "read",
        None,
        "",
        NOW,
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(e.contains("Wiki refused the token"), "{e}");
    assert!(!e.contains(PASTED), "{e}");
}

#[tokio::test]
async fn a_token_that_can_write_is_never_kept_as_read_only() {
    // The access shown in dine is what the service says, not what was picked.
    let f = fake(vec![caller("read_write")]).await;
    let p = wiki_here(&f);
    let e = dine::connect::token_connection(
        &dine::push::http_client().unwrap(),
        &p,
        PASTED,
        "read",
        None,
        "",
        NOW,
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(e.contains("Read and write"), "{e}");
}

#[tokio::test]
async fn a_service_without_token_support_is_named_as_the_reason() {
    let f = fake(vec![]).await; // every path answers 404
    let p = wiki_here(&f);
    let e = dine::connect::token_connection(
        &dine::push::http_client().unwrap(),
        &p,
        PASTED,
        "read",
        None,
        "",
        NOW,
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(e.contains("does not accept API tokens"), "{e}");
}

#[tokio::test]
async fn a_blank_or_multi_line_token_or_an_unknown_scope_is_refused_before_anything_is_sent() {
    let f = fake(vec![caller("read")]).await;
    let p = wiki_here(&f);
    let http = dine::push::http_client().unwrap();
    for (token, scope) in [
        ("", "read"),
        ("a\nb", "read"),
        ("has space", "read"),
        (PASTED, "admin"),
    ] {
        assert!(
            dine::connect::token_connection(&http, &p, token, scope, None, "", NOW)
                .await
                .is_err(),
            "{token:?} {scope}"
        );
    }
    assert!(f.seen("/").is_empty());
}

fn wiki_connection(name: &str, scope: &str) -> dine::vault::Credential {
    common::wiki();
    dine::vault::Credential {
        name: name.into(),
        env: "WIKI_TOKEN".into(),
        hosts: vec!["wiki.example.com".into()],
        value: PASTED.into(),
        headers: vec!["Authorization".into()],
        connection: Some(dine::vault::Connection {
            provider: "wiki".into(),
            account: "dine agents".into(),
            token_scope: Some(scope.into()),
            ..Default::default()
        }),
        ..Default::default()
    }
}

#[test]
fn a_sandbox_granted_a_token_connection_is_taught_to_use_it_and_others_are_not() {
    let vault = [wiki_connection("wiki-dine-agents-read", "read")];
    let skills = dine::connect::agent_skills(
        &["wiki-dine-agents-read".into()],
        &vault,
        &Default::default(),
    );
    let (name, body) = skills
        .iter()
        .find(|(n, _)| n == "dine-wiki")
        .expect("dine-wiki");
    assert_eq!(name, "dine-wiki");
    assert!(
        body.starts_with("---\nname: dine-wiki\ndescription: "),
        "{body}"
    );
    assert!(body.contains("$WIKI_TOKEN"), "{body}");
    assert!(body.contains("read-only"), "{body}");
    assert!(!body.contains(PASTED), "{body}");
    assert!(dine::connect::agent_skills(&[], &vault, &Default::default()).is_empty());
}

fn plain(name: &str, env: &str, hosts: &[&str]) -> dine::vault::Credential {
    dine::vault::Credential {
        name: name.into(),
        env: env.into(),
        hosts: hosts.iter().map(|h| h.to_string()).collect(),
        value: format!("secret-of-{name}"),
        ..Default::default()
    }
}

// Every sandbox is told what it was given: one skill lists each granted
// credential with what it is, where it goes, the variable holding its
// placeholder and how to send it. An agent's own sign-in is not listed.
#[test]
fn a_sandbox_is_told_each_credential_it_was_given_and_how_to_use_it() {
    let google = dine::vault::Credential {
        connection: Some(dine::vault::Connection {
            provider: "google".into(),
            account: "alice@example.com".into(),
            ..Default::default()
        }),
        headers: vec!["Authorization".into()],
        ..plain(
            "google-alice",
            "GOOGLE_WORKSPACE_CLI_TOKEN",
            &["gmail.googleapis.com", "www.googleapis.com"],
        )
    };
    let vault = [
        wiki_connection("wiki-agents-read", "read"),
        google,
        plain("github", "GH_TOKEN", &["github.com", "api.github.com"]),
        plain("grafana", "GRAFANA_TOKEN", &["grafana.example.com"]),
        plain("claude", "CLAUDE_CODE_OAUTH_TOKEN", &["api.anthropic.com"]),
    ];
    let granted: Vec<String> = vault.iter().map(|c| c.name.clone()).collect();
    let skills = dine::connect::agent_skills(&granted, &vault, &Default::default());
    let (_, body) = skills
        .iter()
        .find(|(n, _)| n == "dine-connectors")
        .expect("dine-connectors");
    assert!(
        body.starts_with("---\nname: dine-connectors\ndescription: "),
        "{body}"
    );
    let description = body.lines().nth(2).unwrap();
    for what in ["Wiki", "Google", "GitHub", "grafana"] {
        assert!(description.contains(what), "{description}");
    }
    for fact in [
        "https://wiki.example.com",
        "`$WIKI_TOKEN`",
        "Authorization: Bearer $WIKI_TOKEN",
        "dine-wiki",
        "alice@example.com",
        "gws",
        "`$GOOGLE_WORKSPACE_CLI_TOKEN`",
        "`gh` reads",
        "`$GH_TOKEN`",
        "`$GRAFANA_TOKEN`",
        "grafana.example.com",
    ] {
        assert!(body.contains(fact), "{fact} missing from\n{body}");
    }
    assert!(!body.contains("CLAUDE_CODE_OAUTH_TOKEN"), "{body}");
    assert!(
        !body.contains("secret-of-") && !body.contains(PASTED),
        "{body}"
    );
    // Nothing granted, nothing to tell.
    assert!(
        !dine::connect::agent_skills(&["claude".into()], &vault, &Default::default())
            .iter()
            .any(|(n, _)| n == "dine-connectors")
    );
}

// The service's own API description, when the machine could read it, is
// summed up in the connector's skill, one line per endpoint; without it the
// skill lists the endpoints the connector knows.
#[test]
fn a_token_connectors_skill_lists_its_endpoints_from_the_service_or_the_catalogue() {
    let yaml = "openapi: 3.1.0\npaths:\n  /api/v1/tax:\n    get:\n      operationId: getTax\n      summary: >-\n        The tax for one tax year,\n        with every source of income.\n    parameters: []\n  /api/v1/tax-bills/{id}:\n    put:\n      summary: Change a tax bill.\n    delete:\n      summary: \"Remove a tax bill.\"\ncomponents:\n  schemas: {}\n";
    assert_eq!(
        dine::connect::openapi_endpoints(yaml),
        [
            "GET /api/v1/tax: The tax for one tax year, with every source of income.",
            "PUT /api/v1/tax-bills/{id}: Change a tax bill.",
            "DELETE /api/v1/tax-bills/{id}: Remove a tax bill.",
        ]
    );
    let vault = [wiki_connection("wiki-agents-read", "read")];
    let granted = ["wiki-agents-read".to_string()];
    let described = std::collections::BTreeMap::from([(
        "wiki".to_string(),
        dine::connect::openapi_endpoints(yaml),
    )]);
    let skills = dine::connect::agent_skills(&granted, &vault, &described);
    let (_, body) = skills.iter().find(|(n, _)| n == "dine-wiki").unwrap();
    assert!(
        body.contains("- GET /api/v1/tax: The tax for one tax year"),
        "{body}"
    );
    let skills = dine::connect::agent_skills(&granted, &vault, &Default::default());
    let (_, body) = skills.iter().find(|(n, _)| n == "dine-wiki").unwrap();
    assert!(body.contains("- GET /api/v1/tax-years"), "{body}");
}

// Cloudflare: a token carries its own permissions. dined asks Cloudflare
// whether it is active and when it expires, then which accounts and zones
// it reaches, and keeps those with the connection.

fn cloudflare_here(f: &Fake) -> dine_proto::connectors::TokenProvider {
    let mut p = dine_proto::connectors::token_provider("cloudflare")
        .unwrap()
        .clone();
    p.base_url = f.base.clone();
    p
}

fn cf(result: &str, page: u32, total_pages: u32) -> String {
    format!(
        r#"{{"success":true,"errors":[],"messages":[],"result":{result},"result_info":{{"page":{page},"per_page":50,"total_pages":{total_pages},"count":1,"total_count":{total_pages}}}}}"#
    )
}

fn verified(status: &str) -> String {
    cf(
        &format!(r#"{{"id":"tok-1","status":"{status}","expires_on":"2027-06-01T00:00:00Z"}}"#),
        1,
        1,
    )
}

const CF_REFUSED: &str =
    r#"{"success":false,"errors":[{"code":1000,"message":"Invalid API Token"}],"result":null}"#;

fn accounts_and_zones() -> Vec<(&'static str, u16, String)> {
    vec![
        (
            "/accounts?",
            200,
            cf(r#"[{"id":"acc1","name":"Example Co"}]"#, 1, 1),
        ),
        (
            "/zones?page=2&",
            200,
            cf(
                r#"[{"id":"zone2","name":"example.org","account":{"id":"acc1","name":"Example Co"}}]"#,
                2,
                2,
            ),
        ),
        (
            "/zones?",
            200,
            cf(
                r#"[{"id":"zone1","name":"example.com","account":{"id":"acc1","name":"Example Co"}}]"#,
                1,
                2,
            ),
        ),
    ]
}

async fn connect_cloudflare(
    f: &Fake,
    label: Option<&str>,
) -> anyhow::Result<dine::vault::Credential> {
    dine::connect::token_connection(
        &dine::push::http_client().unwrap(),
        &cloudflare_here(f),
        PASTED,
        "token",
        label,
        "",
        NOW,
    )
    .await
}

#[tokio::test]
async fn a_cloudflare_token_is_verified_and_kept_with_the_accounts_and_zones_it_reaches() {
    let mut answers = vec![("/user/tokens/verify", 200, verified("active"))];
    answers.extend(accounts_and_zones());
    let f = fake(answers).await;
    let c = connect_cloudflare(&f, None).await.unwrap();
    assert_eq!(c.env, "CLOUDFLARE_API_TOKEN");
    assert_eq!(c.hosts, ["api.cloudflare.com"]);
    assert_eq!(c.headers, ["Authorization"]);
    assert_eq!(c.value, PASTED);
    let conn = c.connection.unwrap();
    assert_eq!(conn.provider, "cloudflare");
    assert_eq!(conn.account, "Example Co", "named after its first account");
    assert_eq!(conn.label, None);
    assert_eq!(conn.expires, Some(1_811_808_000)); // 2027-06-01T00:00:00Z
    let ids = |r: &[dine_proto::connectors::Reached]| -> Vec<String> {
        r.iter().map(|x| format!("{}={}", x.id, x.name)).collect()
    };
    assert_eq!(ids(&conn.accounts), ["acc1=Example Co"]);
    assert_eq!(ids(&conn.zones), ["zone1=example.com", "zone2=example.org"]);
    assert!(
        conn.zones
            .iter()
            .all(|z| z.account.as_deref() == Some("acc1"))
    );
    for path in ["/user/tokens/verify", "/accounts", "/zones"] {
        let seen = f.seen(path);
        assert!(!seen.is_empty(), "{path} not asked");
        assert!(
            seen.iter().all(|s| s
                .head
                .to_ascii_lowercase()
                .contains(&format!("authorization: bearer {PASTED}"))),
            "{path}"
        );
    }
    assert_eq!(f.seen("/zones").len(), 2, "both pages of zones");
}

#[tokio::test]
async fn a_cloudflare_token_with_a_label_is_named_by_it() {
    let mut answers = vec![("/user/tokens/verify", 200, verified("active"))];
    answers.extend(accounts_and_zones());
    let f = fake(answers).await;
    let c = connect_cloudflare(&f, Some("Deploys")).await.unwrap();
    let conn = c.connection.unwrap();
    assert_eq!(conn.account, "Deploys");
    assert_eq!(conn.label.as_deref(), Some("Deploys"));
    assert_eq!(c.name, "cloudflare-deploys-token");
}

#[tokio::test]
async fn an_account_owned_cloudflare_token_is_verified_through_its_account() {
    // Account API tokens fail /user/tokens/verify; their account's own
    // verify endpoint answers for them.
    let mut answers = vec![
        ("/user/tokens/verify", 401, CF_REFUSED.into()),
        ("/accounts/acc1/tokens/verify", 200, verified("active")),
    ];
    answers.extend(accounts_and_zones());
    let f = fake(answers).await;
    let c = connect_cloudflare(&f, None).await.unwrap();
    let conn = c.connection.unwrap();
    assert_eq!(conn.account, "Example Co");
    assert_eq!(conn.zones.len(), 2);
    assert_eq!(f.seen("/accounts/acc1/tokens/verify").len(), 1);
}

#[tokio::test]
async fn an_expired_disabled_or_refused_cloudflare_token_is_not_kept_and_says_why() {
    for (verify, words) in [
        ((200, verified("expired")), "expired"),
        ((200, verified("disabled")), "disabled"),
        ((401, CF_REFUSED.to_owned()), "refused the token"),
    ] {
        let mut answers = vec![("/user/tokens/verify", verify.0, verify.1)];
        // A refused token lists nothing either.
        if verify.0 == 401 {
            answers.push(("/accounts", 401, CF_REFUSED.into()));
        } else {
            answers.extend(accounts_and_zones());
        }
        let f = fake(answers).await;
        let e = connect_cloudflare(&f, None).await.unwrap_err().to_string();
        assert!(e.contains(words), "{words}: {e}");
        assert!(!e.contains(PASTED), "{e}");
        assert!(
            f.seen("/zones").is_empty(),
            "nothing listed for a bad token"
        );
    }
}

#[tokio::test]
async fn a_cloudflare_listing_that_never_ends_is_read_only_so_far() {
    let f = fake(vec![
        ("/user/tokens/verify", 200, verified("active")),
        (
            "/accounts?",
            200,
            cf(r#"[{"id":"acc1","name":"Example Co"}]"#, 1, 1),
        ),
        (
            "/zones?",
            200,
            cf(r#"[{"id":"z","name":"example.com"}]"#, 1, 100_000),
        ),
    ])
    .await;
    connect_cloudflare(&f, None).await.unwrap();
    let asked = f.seen("/zones").len();
    assert!((2..=40).contains(&asked), "asked {asked} pages");
}

#[test]
fn two_cloudflare_tokens_of_one_account_are_two_connections_and_the_same_token_again_is_one() {
    let token = |id: &str| dine::vault::Credential {
        name: "cloudflare-example-co-token".into(),
        env: "CLOUDFLARE_API_TOKEN".into(),
        hosts: vec!["api.cloudflare.com".into()],
        value: format!("placeholder-{id}"),
        headers: vec!["Authorization".into()],
        connection: Some(dine::vault::Connection {
            provider: "cloudflare".into(),
            account: "Example Co".into(),
            token_scope: Some("token".into()),
            token_id: Some(id.into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let have = [token("tok-1")];
    let other = dine::connect::place(&have, token("tok-2"), "");
    assert_eq!(other.name, "cloudflare-example-co-token-2");
    let again = dine::connect::place(&have, token("tok-1"), "");
    assert_eq!(again.name, "cloudflare-example-co-token");
}

fn cloudflare_connection(
    name: &str,
    accounts: &[(&str, &str)],
    zones: &[(&str, &str)],
) -> dine::vault::Credential {
    let reached = |l: &[(&str, &str)], acct: Option<&str>| {
        l.iter()
            .map(|(id, name)| dine_proto::connectors::Reached {
                id: id.to_string(),
                name: name.to_string(),
                account: acct.map(str::to_owned),
            })
            .collect()
    };
    dine::vault::Credential {
        name: name.into(),
        env: "CLOUDFLARE_API_TOKEN".into(),
        hosts: vec!["api.cloudflare.com".into()],
        value: PASTED.into(),
        headers: vec!["Authorization".into()],
        connection: Some(dine::vault::Connection {
            provider: "cloudflare".into(),
            account: "Example Co".into(),
            token_scope: Some("token".into()),
            accounts: reached(accounts, None),
            zones: reached(zones, accounts.first().map(|a| a.0)),
            expires: Some(1_811_808_000),
            ..Default::default()
        }),
        ..Default::default()
    }
}

#[test]
fn a_sandbox_with_cloudflare_tokens_is_told_what_each_reaches_and_how_to_deploy_and_change_dns() {
    let vault = [
        cloudflare_connection(
            "cloudflare-example-co-token",
            &[("acc1", "Example Co")],
            &[("zone1", "example.com")],
        ),
        cloudflare_connection(
            "cloudflare-staging-token",
            &[("acc2", "Staging")],
            &[("zone2", "staging.example.org")],
        ),
    ];
    let granted: Vec<String> = vault.iter().map(|c| c.name.clone()).collect();
    let skills = dine::connect::agent_skills(&granted, &vault, &Default::default());
    let (_, body) = skills
        .iter()
        .find(|(n, _)| n == "dine-connectors")
        .expect("dine-connectors");
    for fact in [
        "Example Co (acc1)",
        "example.com (zone1)",
        "Staging (acc2)",
        "staging.example.org (zone2)",
        "2027-06-01",
        "`$CLOUDFLARE_API_TOKEN`",
        "`$CLOUDFLARE_API_TOKEN_CLOUDFLARE_STAGING_TOKEN`",
        "wrangler whoami",
        "CLOUDFLARE_ACCOUNT_ID",
        "CLOUDFLARE_API_TOKEN=\"$CLOUDFLARE_API_TOKEN_CLOUDFLARE_STAGING_TOKEN\" CLOUDFLARE_ACCOUNT_ID=acc2 wrangler deploy",
        "curl -fsS -H \"Authorization: Bearer $CLOUDFLARE_API_TOKEN\" https://api.cloudflare.com/client/v4/zones/zone1/dns_records",
        "-X POST",
        "\"proxied\"",
        "-X DELETE",
    ] {
        assert!(body.contains(fact), "{fact} missing from\n{body}");
    }
    let (_, skill) = skills
        .iter()
        .find(|(n, _)| n == "dine-cloudflare")
        .expect("dine-cloudflare");
    for rule in ["403", "401", "Settings > Connectors", "Change only what"] {
        assert!(skill.contains(rule), "{rule} missing from\n{skill}");
    }
    for text in [body, skill] {
        assert!(!text.contains(PASTED), "{text}");
    }
}

#[tokio::test]
async fn two_accounts_connected_through_their_own_clients_each_refresh_through_it() {
    let gmail = "https://www.googleapis.com/auth/gmail.readonly";
    let personal_google = fake(vec![("/token", 200, token_answer(gmail, true)), userinfo()]).await;
    let work_google = fake(vec![
        ("/token", 200, token_answer(gmail, true)),
        (
            "/userinfo",
            200,
            r#"{"sub":"2","email":"alice@work.example.org","email_verified":true}"#.into(),
        ),
    ])
    .await;
    let personal = client();
    let work = Client {
        id: "work".into(),
        label: "Work".into(),
        client_id: "client-2.apps.example".into(),
        client_secret: "placeholder-work-secret".into(),
        redirect_uri: REDIRECT.into(),
    };
    let x = Connector::new(dine::push::http_client().unwrap());
    let mut connected = Vec::new();
    for (f, c) in [(&personal_google, &personal), (&work_google, &work)] {
        let p = f.provider();
        let url = x
            .begin(begin(&p, c, &["gmail.readonly"], alice()), NOW)
            .unwrap();
        assert_eq!(get(&query(&url), "client_id"), c.client_id);
        let state = get(&query(&url), "state").to_owned();
        let done = x.finish(&state, "code", &alice(), NOW).await.unwrap();
        connected.push(done.credential);
    }
    let seen: Vec<(&str, Option<&str>)> = connected
        .iter()
        .map(|c| {
            let conn = c.connection.as_ref().unwrap();
            (conn.account.as_str(), conn.client.as_deref())
        })
        .collect();
    assert_eq!(
        seen,
        [
            ("alice@example.com", Some("personal")),
            ("alice@work.example.org", Some("work"))
        ]
    );

    let http = dine::push::http_client().unwrap();
    for (cred, f, c) in [
        (&connected[0], &personal_google, &personal),
        (&connected[1], &work_google, &work),
    ] {
        dine::oauth::refresh(&http, cred.oauth.as_ref().unwrap(), NOW + 3600)
            .await
            .unwrap();
        let last = f.seen("/token").pop().unwrap();
        let form: Vec<(String, String)> = form_urlencoded::parse(last.body.as_bytes())
            .into_owned()
            .collect();
        assert_eq!(get(&form, "grant_type"), "refresh_token");
        assert_eq!(get(&form, "client_id"), c.client_id);
        assert_eq!(get(&form, "client_secret"), c.client_secret);
    }
}

// A granted cluster is listed with its context, what it allows and that
// kubectl just works; the token is in no skill.
#[test]
fn a_sandbox_is_told_which_clusters_it_has_and_their_limits() {
    let kube =
        |name: &str, ctx: &str, namespaces: &[&str], read_only: bool| dine::vault::Credential {
            name: name.into(),
            env: dine::vault::KUBE_ENV.into(),
            value: format!("token-of-{name}"),
            kube: Some(dine::vault::KubeCluster {
                context: ctx.into(),
                server: format!("https://{ctx}.example.com:6443"),
                namespace: namespaces.first().map(|n| n.to_string()),
                namespaces: namespaces.iter().map(|n| n.to_string()).collect(),
                read_only,
                ..Default::default()
            }),
            ..Default::default()
        };
    let vault = [
        kube("kube-prod", "prod", &["web", "jobs"], true),
        kube("kube-lab", "lab", &[], false),
    ];
    let granted: Vec<String> = vault.iter().map(|c| c.name.clone()).collect();
    let skills = dine::connect::agent_skills(&granted, &vault, &Default::default());
    let (_, body) = skills.iter().find(|(n, _)| n == "dine-connectors").unwrap();
    let description = body.lines().nth(2).unwrap();
    assert!(
        description.contains("Kubernetes prod") && description.contains("Kubernetes lab"),
        "{description}"
    );
    for fact in [
        "kubectl --context kube-prod",
        "namespaces web, jobs",
        "read-only",
        "kubectl --context kube-lab",
        "every namespace",
        "~/.kube/config",
        "prod.example.com",
    ] {
        assert!(body.contains(fact), "{fact} missing from\n{body}");
    }
    assert!(!body.contains("token-of-"), "{body}");
}

// A granted database is listed with what it is, how to connect
// (psql "$DATABASE_URL_<NAME>"), and whether it is read-only; the
// password is in no skill.
#[test]
fn a_sandbox_is_told_which_databases_it_has_and_how_to_connect() {
    let db = |name: &str, read_only: bool, timeout: Option<u64>| dine::vault::Credential {
        name: name.into(),
        env: dine::vault::DB_ENV.into(),
        value: format!("password-of-{name}"),
        db: Some(dine::vault::Database {
            engine: "postgres".into(),
            host: "10.20.0.1".into(),
            port: 5432,
            database: "analytics".into(),
            user: "agents".into(),
            network: "wg-ops".into(),
            sslmode: dine::pg_proxy::SslMode::VerifyFull,
            tls_name: Some("db.example.com".into()),
            ca: None,
            read_only,
            statement_timeout_ms: timeout,
        }),
        ..Default::default()
    };
    let vault = [
        db("warehouse", true, Some(30_000)),
        db("scratch-eu", false, None),
    ];
    let granted: Vec<String> = vault.iter().map(|c| c.name.clone()).collect();
    let skills = dine::connect::agent_skills(&granted, &vault, &Default::default());
    let (_, body) = skills.iter().find(|(n, _)| n == "dine-connectors").unwrap();
    let description = body.lines().nth(2).unwrap();
    assert!(
        description.contains("Postgres warehouse") && description.contains("Postgres scratch-eu"),
        "{description}"
    );
    for fact in [
        "psql \"$DATABASE_URL_WAREHOUSE\"",
        "psql \"$DATABASE_URL_SCRATCH_EU\"",
        "analytics",
        "read-only",
        "30 s",
        "may write",
        "audit log",
    ] {
        assert!(body.contains(fact), "{fact} missing from\n{body}");
    }
    assert!(!body.contains("password-of-"), "{body}");
}

// A granted cloud account is listed with its account, what it allows and
// that the cloud's CLIs and SDKs just work; no secret is in any skill.
#[test]
fn a_sandbox_is_told_which_cloud_accounts_it_has() {
    use dine_proto::cloud::CloudSpec;
    let cloud = |name: &str, spec: CloudSpec| dine::vault::Credential {
        name: name.into(),
        env: dine::vault::cloud_env(&spec).into(),
        value: format!("secret-of-{name}"),
        cloud: Some(spec),
        ..Default::default()
    };
    let vault = [
        cloud(
            "aws-123456789012",
            CloudSpec::Aws {
                access_key_id: "AKIAIOSFODNN7EXAMPLE".into(),
                role_arn: Some("arn:aws:iam::123456789012:role/agents".into()),
                external_id: None,
                session_policy: None,
                services: vec!["s3".into()],
                regions: vec!["eu-west-1".into()],
                actions: Vec::new(),
                roles_anywhere: None,
            },
        ),
        cloud(
            "gcp-demo-project",
            CloudSpec::Gcp {
                project_id: "demo-project".into(),
                client_email: "agents@demo-project.iam.gserviceaccount.com".into(),
                scopes: vec![],
                federation: None,
            },
        ),
        cloud(
            "azure-00000000",
            CloudSpec::Azure {
                tenant_id: "00000000-0000-0000-0000-000000000001".into(),
                client_id: "00000000-0000-0000-0000-000000000002".into(),
                subscription_id: Some("00000000-0000-0000-0000-000000000003".into()),
                resources: vec![],
                connect: None,
            },
        ),
    ];
    let granted: Vec<String> = vault.iter().map(|c| c.name.clone()).collect();
    let skills = dine::connect::agent_skills(&granted, &vault, &Default::default());
    let (_, body) = skills.iter().find(|(n, _)| n == "dine-connectors").unwrap();
    let description = body.lines().nth(2).unwrap();
    for what in [
        "AWS aws-123456789012",
        "Google Cloud gcp-demo-project",
        "Azure azure-00000000",
    ] {
        assert!(description.contains(what), "{what} not in {description}");
    }
    for fact in [
        "AWS account 123456789012",
        "Google Cloud project demo-project",
        "Azure subscription 00000000-0000-0000-0000-000000000003",
        "`aws` CLI",
        "s3",
        "eu-west-1",
        "presigned",
        "gcloud",
        "agents@demo-project.iam.gserviceaccount.com",
        "identity tokens",
        "DefaultAzureCredential",
        "az login --identity",
        "audit log",
    ] {
        assert!(body.contains(fact), "{fact} missing from\n{body}");
    }
    assert!(!body.contains("secret-of-"), "{body}");
    // Limited to a region, the skill says so and names no other default.
    assert!(!body.contains("pass `--region`"), "{body}");
}

// An account with no region limit: the profile's region is a default only,
// so agents know they may work in any region.
#[test]
fn an_account_without_a_region_limit_is_told_every_region_works() {
    use dine_proto::cloud::{CloudSpec, RolesAnywhere};
    let spec = CloudSpec::Aws {
        access_key_id: String::new(),
        role_arn: Some("arn:aws:iam::123456789012:role/dine-agents".into()),
        external_id: None,
        session_policy: None,
        services: vec![],
        regions: vec![],
        actions: Vec::new(),
        roles_anywhere: Some(RolesAnywhere {
            region: "us-east-1".into(),
            trust_anchor_arn: "arn:aws:rolesanywhere:us-east-1:123456789012:trust-anchor/t".into(),
            profile_arn: "arn:aws:rolesanywhere:us-east-1:123456789012:profile/p".into(),
            expires: 2_100_000_000,
        }),
    };
    let vault = [dine::vault::Credential {
        name: "aws-123456789012".into(),
        env: dine::vault::cloud_env(&spec).into(),
        value: "secret-of-aws".into(),
        cloud: Some(spec),
        ..Default::default()
    }];
    let skills =
        dine::connect::agent_skills(&["aws-123456789012".into()], &vault, &Default::default());
    let (_, body) = skills.iter().find(|(n, _)| n == "dine-connectors").unwrap();
    assert!(body.contains("every region"), "{body}");
    assert!(body.contains("only a fallback"), "{body}");
    assert!(body.contains("pass `--region`"), "{body}");
}

// Several accounts of one kind: the skill names each with the exact
// command that uses it, and which is the default.
#[test]
fn a_sandbox_with_several_accounts_of_a_kind_is_told_how_to_use_each() {
    use dine_proto::cloud::CloudSpec;
    let cloud = |name: &str, spec: CloudSpec| dine::vault::Credential {
        cloud: Some(spec),
        ..plain(name, "X", &[])
    };
    let aws = |account: &str| CloudSpec::Aws {
        access_key_id: "AKIAEXAMPLE".into(),
        role_arn: Some(format!("arn:aws:iam::{account}:role/agents")),
        external_id: None,
        session_policy: None,
        services: vec![],
        regions: vec![],
        actions: Vec::new(),
        roles_anywhere: None,
    };
    let gcp = |project: &str| CloudSpec::Gcp {
        project_id: project.into(),
        client_email: format!("agents@{project}.iam.gserviceaccount.com"),
        scopes: vec![],
        federation: None,
    };
    let azure = |n: &str| CloudSpec::Azure {
        tenant_id: "00000000-0000-0000-0000-000000000001".into(),
        client_id: format!("00000000-0000-0000-0000-00000000000{n}"),
        subscription_id: Some(format!(
            "{n}{n}{n}{n}{n}{n}{n}{n}-0000-0000-0000-000000000003"
        )),
        resources: vec![],
        connect: None,
    };
    let google = |name: &str, account: &str| dine::vault::Credential {
        connection: Some(dine::vault::Connection {
            provider: "google".into(),
            account: account.into(),
            ..Default::default()
        }),
        ..plain(
            name,
            "GOOGLE_WORKSPACE_CLI_TOKEN",
            &["gmail.googleapis.com"],
        )
    };
    let vault = [
        cloud("aws-222222222222", aws("222222222222")),
        cloud("aws-111111111111", aws("111111111111")),
        cloud("gcp-demo", gcp("demo")),
        cloud("gcp-other", gcp("other")),
        cloud("azure-11111111", azure("1")),
        cloud("azure-22222222", azure("2")),
        google("google-alice", "alice@example.com"),
        google("google-bob", "bob@example.org"),
    ];
    // Granted in this order: the first of each kind is its default.
    let granted: Vec<String> = [
        "aws-111111111111",
        "aws-222222222222",
        "gcp-demo",
        "gcp-other",
        "azure-11111111",
        "azure-22222222",
        "google-alice",
        "google-bob",
    ]
    .map(String::from)
    .to_vec();
    let skills = dine::connect::agent_skills(&granted, &vault, &Default::default());
    let (_, body) = skills.iter().find(|(n, _)| n == "dine-connectors").unwrap();
    let section = |title: &str| {
        let at = body
            .find(&format!("\n## {title}\n"))
            .unwrap_or_else(|| panic!("no {title} in\n{body}"));
        let rest = &body[at + 4..];
        rest[..rest.find("\n## ").unwrap_or(rest.len())].to_owned()
    };
    for (title, command, default) in [
        (
            "AWS aws-111111111111",
            "aws --profile aws-111111111111",
            true,
        ),
        (
            "AWS aws-222222222222",
            "aws --profile aws-222222222222",
            false,
        ),
        (
            "Google Cloud gcp-demo",
            "gcloud --configuration gcp-demo",
            true,
        ),
        (
            "Google Cloud gcp-other",
            "gcloud --configuration gcp-other",
            false,
        ),
        (
            "Azure azure-11111111",
            "AZURE_CLIENT_ID=00000000-0000-0000-0000-000000000001",
            true,
        ),
        (
            "Azure azure-22222222",
            "AZURE_CLIENT_ID=00000000-0000-0000-0000-000000000002",
            false,
        ),
        (
            "Google · alice@example.com",
            "GOOGLE_WORKSPACE_CLI_TOKEN=\"$GOOGLE_WORKSPACE_CLI_TOKEN_GOOGLE_ALICE\" gws",
            true,
        ),
        (
            "Google · bob@example.org",
            "GOOGLE_WORKSPACE_CLI_TOKEN=\"$GOOGLE_WORKSPACE_CLI_TOKEN_GOOGLE_BOB\" gws",
            false,
        ),
    ] {
        let s = section(title);
        assert!(s.contains(command), "{command} missing from\n{s}");
        assert_eq!(
            s.contains("the default"),
            default,
            "{title} default: {default}\n{s}"
        );
    }
}

/// Cloudflare names the account inside `result` (`/client/v4/user`): the
/// identity field is a JSON pointer.
#[tokio::test]
async fn an_account_named_in_a_nested_field_names_the_connection() {
    let f = fake(vec![
        (
            "/token",
            200,
            token_answer("user:read zone:read offline_access", true),
        ),
        (
            "/userinfo",
            200,
            r#"{"success":true,"result":{"id":"u1","email":"alice@example.com"}}"#.into(),
        ),
    ])
    .await;
    let mut p = provider("cloudflare").unwrap().clone();
    p.auth_url = "https://accounts.example/auth".into();
    p.token_url = format!("{}/token", f.base);
    p.revoke_url = Some(format!("{}/revoke", f.base));
    p.identity.url = format!("{}/userinfo", f.base);
    let c = client();
    let x = Connector::new(dine::push::http_client().unwrap());
    let read: Vec<&str> = p
        .presets
        .iter()
        .find(|x| x.id == p.default_preset)
        .unwrap()
        .scopes
        .iter()
        .map(String::as_str)
        .collect();
    let url = x.begin(begin(&p, &c, &read, alice()), NOW).unwrap();
    let q = query(&url);
    let scope = get(&q, "scope");
    assert!(
        scope.contains("offline_access") && scope.contains("user:read"),
        "{scope}"
    );
    let state = get(&q, "state").to_owned();
    let done = x
        .finish(&state, "placeholder-code", &alice(), NOW + 30)
        .await
        .unwrap();
    let cred = done.credential;
    assert_eq!(
        cred.connection.as_ref().unwrap().account,
        "alice@example.com"
    );
    assert_eq!(cred.env, "CLOUDFLARE_API_TOKEN");
    assert_eq!(cred.hosts, ["api.cloudflare.com"]);
    assert_eq!(cred.headers, ["Authorization"]);
    assert!(cred.oauth.is_some(), "refreshed by dine");
}
