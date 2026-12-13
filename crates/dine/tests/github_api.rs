//! dine's one way to GitHub's API: every call counted by what asked, ETags
//! sent so an unchanged answer costs nothing, and no call while the token's
//! hourly limit is used up or nearly so. A stand-in GitHub records each
//! request it gets.

use dine::github_api::{Client, Source};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

type Reply = (u16, Vec<(String, String)>, String);

/// A server answering each request with `answer(path, head)`; records heads.
async fn fake(
    answer: impl Fn(&str, &str) -> Reply + Send + Sync + 'static,
) -> (String, Arc<Mutex<Vec<String>>>) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let answer = Arc::new(answer);
    tokio::spawn(async move {
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            let (log, answer) = (log.clone(), answer.clone());
            tokio::spawn(async move {
                let mut buf = vec![0u8; 16384];
                let n = s.read(&mut buf).await.unwrap();
                let head = String::from_utf8_lossy(&buf[..n]).to_string();
                let path = head.split_whitespace().nth(1).unwrap_or("").to_owned();
                // The sandbox's own port probe is not GitHub's business.
                if path == "/" {
                    return;
                }
                log.lock().unwrap().push(head.clone());
                // Slow enough that requests asked together overlap.
                tokio::time::sleep(Duration::from_millis(50)).await;
                let (status, headers, body) = answer(&path, &head.to_ascii_lowercase());
                let mut out = format!(
                    "HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n",
                    body.len()
                );
                for (k, v) in headers {
                    out.push_str(&format!("{k}: {v}\r\n"));
                }
                out.push_str("\r\n");
                let _ = s.write_all(out.as_bytes()).await;
                let _ = s.write_all(body.as_bytes()).await;
            });
        }
    });
    (base, seen)
}

fn h(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn client(base: &str) -> Client {
    Client::with_base(dine::push::http_client().unwrap(), base)
}

fn now_s() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// An answer with an ETag, which a request naming it gets as 304.
fn etagged(_: &str, head: &str) -> Reply {
    if head.contains("if-none-match: \"v1\"") {
        return (304, h(&[("etag", "\"v1\"")]), String::new());
    }
    (200, h(&[("etag", "\"v1\"")]), r#"{"login":"alice"}"#.into())
}

#[tokio::test]
async fn an_unchanged_answer_is_asked_with_its_etag_and_counted_as_free() {
    let (base, seen) = fake(etagged).await;
    let gh = client(&base);
    let first = gh
        .get(Source::Identity, "github", Some("t0ken"), "/user", None)
        .await
        .unwrap();
    assert_eq!(first.status, 200);
    assert_eq!(first.etag.as_deref(), Some("\"v1\""));
    let again = gh
        .get(
            Source::Identity,
            "github",
            Some("t0ken"),
            "/user",
            Some("\"v1\""),
        )
        .await
        .unwrap();
    assert_eq!(again.status, 304);
    assert!(
        seen.lock().unwrap()[1]
            .to_ascii_lowercase()
            .contains("authorization: bearer t0ken")
    );
    let u = gh.usage();
    let id = u.iter().find(|s| s.source == "identity").unwrap();
    assert_eq!((id.calls, id.not_modified), (2, 1));
}

#[tokio::test]
async fn each_call_is_counted_under_what_asked_and_which_credential() {
    let (base, _) = fake(|_, _| (200, vec![], "{}".into())).await;
    let gh = client(&base);
    for _ in 0..3 {
        gh.get(Source::RepoList, "github", Some("a"), "/user/repos", None)
            .await
            .unwrap();
    }
    gh.get(Source::Avatar, "work", Some("b"), "/user", None)
        .await
        .unwrap();
    gh.graphql(
        Source::PrFeed,
        "github",
        "a",
        &serde_json::json!({"query": "{}"}),
    )
    .await
    .unwrap();
    let mut got: Vec<(String, String, u64)> = gh
        .usage()
        .into_iter()
        .map(|u| (u.source, u.credential, u.calls))
        .collect();
    got.sort();
    assert_eq!(
        got,
        [
            ("avatar".into(), "work".into(), 1),
            ("pr-feed".into(), "github".into(), 1),
            ("repo-list".into(), "github".into(), 3),
        ]
    );
}

#[tokio::test]
async fn a_used_up_limit_holds_every_call_until_it_resets() {
    let until = now_s() + 600;
    let reset = until.to_string();
    let (base, seen) = fake(move |_, _| {
        (
            403,
            h(&[
                ("x-ratelimit-remaining", "0"),
                ("x-ratelimit-limit", "5000"),
                ("x-ratelimit-reset", &reset),
                ("x-ratelimit-resource", "core"),
            ]),
            r#"{"message":"API rate limit exceeded"}"#.into(),
        )
    })
    .await;
    let gh = client(&base);
    let r = gh
        .get(Source::RepoList, "github", Some("a"), "/user/repos", None)
        .await
        .unwrap();
    assert_eq!(r.status, 403);
    for _ in 0..5 {
        let held = gh
            .get(Source::RepoList, "github", Some("a"), "/user/repos", None)
            .await
            .unwrap();
        assert_eq!(held.status, 429, "a held call answers as GitHub would");
        assert_eq!(held.rate.reset, Some(until), "it says when to ask again");
    }
    assert_eq!(seen.lock().unwrap().len(), 1, "nothing more reached GitHub");
    // Another credential has a limit of its own.
    gh.get(Source::RepoList, "other", Some("b"), "/user/repos", None)
        .await
        .unwrap();
    assert_eq!(seen.lock().unwrap().len(), 2);
    let u = gh.usage();
    let list = u
        .iter()
        .find(|s| s.source == "repo-list" && s.credential == "github")
        .unwrap();
    assert_eq!((list.calls, list.held), (1, 5));
}

#[tokio::test]
async fn a_nearly_used_up_limit_leaves_the_rest_to_the_persons_own_tools() {
    let reset = (now_s() + 600).to_string();
    let (base, seen) = fake(move |_, _| {
        (
            200,
            h(&[
                ("x-ratelimit-remaining", "40"),
                ("x-ratelimit-reset", &reset),
            ]),
            "{}".into(),
        )
    })
    .await;
    let gh = client(&base);
    gh.get(Source::Identity, "github", Some("a"), "/user", None)
        .await
        .unwrap();
    let r = gh
        .get(Source::Identity, "github", Some("a"), "/user", None)
        .await
        .unwrap();
    assert_eq!(r.status, 429);
    assert_eq!(seen.lock().unwrap().len(), 1);
    assert_eq!(gh.rate("github").and_then(|r| r.remaining), Some(40));
}

/// Without a token GitHub allows 60 calls an hour: one call leaving 59 is
/// far from used up, and must not hold the next for the rest of the hour.
#[tokio::test]
async fn a_small_limit_is_nearly_used_up_only_near_its_end() {
    let reset = (now_s() + 3600).to_string();
    let left = Arc::new(Mutex::new(60u64));
    let l = left.clone();
    let (base, seen) = fake(move |_, _| {
        let mut n = l.lock().unwrap();
        *n -= 1;
        (
            200,
            h(&[
                ("x-ratelimit-limit", "60"),
                ("x-ratelimit-remaining", &n.to_string()),
                ("x-ratelimit-reset", &reset),
            ]),
            "{}".into(),
        )
    })
    .await;
    let gh = client(&base);
    for _ in 0..58 {
        let r = gh
            .get(
                Source::Identity,
                "anonymous",
                None,
                "/repos/o/r/releases",
                None,
            )
            .await
            .unwrap();
        assert_eq!(r.status, 200);
    }
    // 2 of 60 left: the rest is held for the reset.
    let r = gh
        .get(
            Source::Identity,
            "anonymous",
            None,
            "/repos/o/r/releases",
            None,
        )
        .await
        .unwrap();
    assert_eq!(r.status, 429);
    assert_eq!(seen.lock().unwrap().len(), 58);
}

#[tokio::test]
async fn graphql_has_a_limit_of_its_own() {
    let reset = (now_s() + 600).to_string();
    let (base, seen) = fake(move |path, _| {
        let rest = (200, vec![], "{}".to_string());
        if path != "/graphql" {
            return rest;
        }
        (
            200,
            h(&[
                ("x-ratelimit-remaining", "0"),
                ("x-ratelimit-reset", &reset),
                ("x-ratelimit-resource", "graphql"),
            ]),
            r#"{"data":{}}"#.into(),
        )
    })
    .await;
    let gh = client(&base);
    let q = serde_json::json!({"query": "{}"});
    gh.graphql(Source::PrFeed, "github", "a", &q).await.unwrap();
    assert_eq!(
        gh.graphql(Source::PrFeed, "github", "a", &q)
            .await
            .unwrap()
            .status,
        429
    );
    let r = gh
        .get(Source::RepoList, "github", Some("a"), "/user/repos", None)
        .await
        .unwrap();
    assert_eq!(r.status, 200, "the REST limit is not used up");
    assert_eq!(seen.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn a_cached_answer_is_reused_then_revalidated_for_free() {
    let (base, seen) = fake(etagged).await;
    let gh = client(&base);
    let hour = Duration::from_secs(3600);
    let a = gh
        .get_cached(Source::Identity, "github", Some("a"), "/user", hour)
        .await
        .unwrap();
    let b = gh
        .get_cached(Source::Avatar, "github", Some("a"), "/user", hour)
        .await
        .unwrap();
    assert_eq!(
        (a.body.as_str(), b.body.as_str()),
        (r#"{"login":"alice"}"#, r#"{"login":"alice"}"#)
    );
    assert_eq!(
        seen.lock().unwrap().len(),
        1,
        "a young answer is not asked again"
    );
    let c = gh
        .get_cached(
            Source::Identity,
            "github",
            Some("a"),
            "/user",
            Duration::ZERO,
        )
        .await
        .unwrap();
    assert_eq!((c.status, c.body.as_str()), (200, r#"{"login":"alice"}"#));
    {
        let heads = seen.lock().unwrap();
        assert_eq!(heads.len(), 2);
        assert!(
            heads[1]
                .to_ascii_lowercase()
                .contains("if-none-match: \"v1\"")
        );
    }
    // Another token is another account: never answered from this one's.
    gh.get_cached(Source::Identity, "github", Some("b"), "/user", hour)
        .await
        .unwrap();
    assert_eq!(seen.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn the_same_cached_question_asked_at_once_reaches_github_once() {
    let (base, seen) = fake(etagged).await;
    let gh = Arc::new(client(&base));
    let mut asks = tokio::task::JoinSet::new();
    for _ in 0..8 {
        let gh = gh.clone();
        asks.spawn(async move {
            gh.get_cached(
                Source::Avatar,
                "github",
                Some("a"),
                "/user",
                Duration::from_secs(60),
            )
            .await
            .unwrap()
            .status
        });
    }
    assert!(asks.join_all().await.iter().all(|s| *s == 200));
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn only_paths_on_githubs_api_are_asked() {
    let (base, seen) = fake(etagged).await;
    let gh = client(&base);
    for bad in ["https://evil.example/user", "//evil.example/user", "user"] {
        assert!(
            gh.get(Source::Identity, "github", Some("a"), bad, None)
                .await
                .is_err(),
            "{bad}"
        );
    }
    assert!(seen.lock().unwrap().is_empty());
}

/// Each sandbox's GitHub calls come from the network audit log: requests
/// to api.github.com the log read, else the connections it saw, in the
/// last hour; every other host and older records are left out.
#[test]
fn each_sandboxs_github_calls_are_counted_from_the_network_audit_log() {
    use dine_proto::netaudit::{Event, Phase, Proto, Record};
    let dir = std::env::temp_dir().join(format!("dine-gh-netlog-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let w = dine::netlog::Writer::start(&dir, "test", Default::default()).unwrap();
    let now = dine::netlog::now_ms();
    let http = |sandbox: &str, host: &str, at_ms: u64| Record {
        at_ms,
        sandbox: sandbox.into(),
        owner: "owner".into(),
        ev: Event::Http {
            conn: 1,
            host: host.into(),
            dst_ip: String::new(),
            dst_port: 443,
            method: "GET".into(),
            path: "/user".into(),
            status: Some(200),
            up: 0,
            down: 0,
            dur_ms: 1,
            credential: Some("github".into()),
            via: "egress".into(),
        },
    };
    let conn = |sandbox: &str, host: &str, phase: Phase| Record {
        at_ms: now,
        sandbox: sandbox.into(),
        owner: "owner".into(),
        ev: Event::Conn {
            id: 2,
            phase,
            proto: Proto::Tcp,
            dst_ip: "192.0.2.1".into(),
            dst_port: 443,
            host: Some(host.into()),
            host_from: None,
            app: None,
            up: 0,
            down: 0,
            start_ms: now,
            dur_ms: 0,
            error: None,
        },
    };
    for _ in 0..3 {
        w.log(http("s-1", "api.github.com", now));
    }
    w.log(http("s-1", "api.anthropic.com", now));
    w.log(http("s-1", "api.github.com", now - 2 * 3600 * 1000));
    w.log(http("s-2", "API.GitHub.com", now));
    w.log(conn("s-3", "api.github.com", Phase::Open));
    w.log(conn("s-3", "api.github.com", Phase::Close));
    w.log(conn("s-3", "github.com", Phase::Open));
    w.flush();
    let got: Vec<(String, u64, u64)> = dine::github_api::sandbox_calls(&dir, now - 3600 * 1000)
        .into_iter()
        .map(|s| (s.sandbox, s.requests, s.connections))
        .collect();
    assert_eq!(
        got,
        [
            ("s-1".into(), 3, 0),
            ("s-2".into(), 1, 0),
            ("s-3".into(), 0, 1),
        ]
    );
}
