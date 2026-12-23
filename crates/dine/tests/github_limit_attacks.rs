//! Attacks on the limits of a new agent's GitHub access
//! (`github_limit_daemon` has what it is meant to do). Each test states a
//! guarantee; a failing one shows where it does not hold.

use crate::common::{self, fake::World};
use crate::control_plane::{as_worker, events, wait_running};
use crate::github_app_daemon::{fake_github, installed, vault_of};
use dine_proto::github_access::Ask;
use dine_proto::{AgentId, AgentSpec, Harness, ProjectSource, Request, Response, StartTune};
use serde_json::{Value, json};
use sha2::Digest;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const KEY: &str = include_str!("fixtures/github-app-test-key.pem");
pub(crate) const PART: &str = "github-octo-org-web-full";

/// One token GitHub gave.
#[derive(Clone, Debug)]
pub(crate) struct Minted {
    pub token: String,
    pub body: Value,
    pub revoked: bool,
}

/// A stand-in for GitHub that keeps what each token may do, and can be slow
/// or failing.
#[derive(Default)]
pub(crate) struct Hub {
    pub minted: Mutex<Vec<Minted>>,
    pub n: AtomicUsize,
    /// How long a revocation takes, in ms.
    pub slow_revoke: AtomicU64,
    pub slow_mint: AtomicU64,
    /// Revocations answer 502.
    pub no_revoke: std::sync::atomic::AtomicBool,
    /// Mints from this many on answer 502 (0: none).
    pub fail_from: AtomicUsize,
}

impl Hub {
    pub fn live(&self) -> Vec<Minted> {
        let m = self.minted.lock().unwrap().clone();
        m.into_iter().filter(|m| !m.revoked).collect()
    }
}

pub(crate) async fn hub() -> (String, Arc<Hub>) {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let hub: Arc<Hub> = Arc::default();
    let h = hub.clone();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            let h = h.clone();
            tokio::spawn(async move {
                let mut req = Vec::new();
                let mut buf = vec![0u8; 65536];
                let text = loop {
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
                            break text;
                        }
                    }
                    if n == 0 {
                        break text;
                    }
                };
                let (status, body) = answer(&h, &text).await;
                let out = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(out.as_bytes()).await;
            });
        }
    });
    (url, hub)
}

async fn answer(h: &Hub, text: &str) -> (u16, String) {
    let line = text.lines().next().unwrap_or_default();
    if line.starts_with("POST /app-manifests/the-code/conversions ") {
        let app = json!({"id": 7, "slug": "dine-fleet", "name": "dine fleet",
            "client_id": "Iv23liEXAMPLE", "client_secret": "unused", "webhook_secret": null,
            "pem": KEY, "html_url": "https://github.com/apps/dine-fleet",
            "owner": { "login": "alice", "id": 1 }});
        return (201, app.to_string());
    }
    if line.starts_with("GET /app/installations/42 ") {
        let at = json!({"id": 42, "account": {"login": "octo-org", "id": 9, "type": "Organization"},
            "repository_selection": "all", "permissions": {"contents": "write", "metadata": "read"}});
        return (200, at.to_string());
    }
    if line.starts_with("POST /app/installations/42/access_tokens ") {
        let body: Value = serde_json::from_str(text.split_once("\r\n\r\n").unwrap().1).unwrap();
        let from = h.fail_from.load(Ordering::SeqCst);
        if from > 0 && h.n.load(Ordering::SeqCst) >= from {
            return (502, "{}".into());
        }
        tokio::time::sleep(Duration::from_millis(h.slow_mint.load(Ordering::SeqCst))).await;
        let token = format!("ghs_attack_{}", h.n.fetch_add(1, Ordering::SeqCst));
        h.minted.lock().unwrap().push(Minted {
            token: token.clone(),
            body,
            revoked: false,
        });
        let t = json!({"token": token, "expires_at": "2099-01-01T00:00:00Z"});
        return (201, t.to_string());
    }
    if line.starts_with("DELETE /installation/token ") {
        if h.no_revoke.load(Ordering::SeqCst) {
            return (502, "{}".into());
        }
        tokio::time::sleep(Duration::from_millis(h.slow_revoke.load(Ordering::SeqCst))).await;
        for m in h.minted.lock().unwrap().iter_mut() {
            if text.contains(&format!("Bearer {}\r\n", m.token)) {
                m.revoked = true;
            }
        }
        return (204, String::new());
    }
    (404, r#"{"message":"Not Found"}"#.to_owned())
}

pub(crate) fn env(api: &str) -> Vec<(String, String)> {
    vec![
        ("DINE_GITHUB_API".into(), api.into()),
        ("DINE_OAUTH_EVERY_MS".into(), "200".into()),
        ("DINE_SANDBOX_MEMORY".into(), "256M".into()),
    ]
}

fn shell() -> Harness {
    Harness::Command { line: "sh".into() }
}

pub(crate) fn new_as(
    harness: Harness,
    urls: &[&str],
    credentials: Option<&[&str]>,
    tune: StartTune,
) -> Request {
    Request::New {
        projects: urls
            .iter()
            .map(|r| ProjectSource::Git {
                url: match r.contains("://") {
                    true => (*r).to_owned(),
                    false => format!("https://github.com/{r}"),
                },
                branch: None,
            })
            .collect(),
        agent: AgentSpec {
            harness,
            prompt: None,
        },
        credentials: credentials.map(|c| c.iter().map(|s| (*s).to_owned()).collect()),
        files: vec![],
        network: None,
        delegate: 0,
        browser_profiles: vec![],
        bare: None,
        tune,
    }
}

pub(crate) fn new(urls: &[&str], credentials: Option<&[&str]>) -> Request {
    new_as(shell(), urls, credentials, StartTune::default())
}

pub(crate) async fn start(d: &common::Dine, req: Request) -> (AgentId, Vec<String>) {
    match d.request(req).await {
        Response::Created { agent, notes } => (agent, notes),
        other => panic!("{other:?}\n{}", d.log()),
    }
}

pub(crate) async fn granted(d: &common::Dine, a: &AgentId) -> Vec<String> {
    d.agent(a).await.0.policy.credentials
}

pub(crate) async fn default_on(d: &common::Dine, name: &str) {
    let r = d
        .request(Request::CredDefault {
            name: name.into(),
            on: true,
        })
        .await;
    assert_eq!(r, Response::Ok);
}

pub(crate) async fn limit(d: &common::Dine, name: &str, repos: &[&str], access: &str) -> Response {
    d.request(Request::GithubLimits {
        credential: name.into(),
        repositories: repos.iter().map(|r| (*r).to_owned()).collect(),
        workflows: false,
        access: access.parse().unwrap(),
        copy: None,
    })
    .await
}

fn sha(token: &str) -> String {
    data_encoding::HEXLOWER.encode(&sha2::Sha256::digest(token.as_bytes()))[..16].to_owned()
}

/// Whether `token` went into a sandbox of the fake msb at `msb`.
pub(crate) fn went(msb: &std::path::Path, token: &str) -> bool {
    let s = sha(token);
    events(msb)
        .lines()
        .any(|l| l.starts_with("secret-value ") && l.ends_with(&s))
}

/// The values the control plane hands a worker that claims `names` with
/// the proof of `signed`, for no sandbox in particular.
pub(crate) async fn claim(f: &common::fleet::Fleet, signed: &Value, names: &[&str]) -> String {
    let r = as_worker(
        f,
        &Request::CpCredentials {
            names: Some(names.iter().map(|n| (*n).to_owned()).collect()),
            workspace: None,
            proofs: vec![dine::grants::proof_of(signed).unwrap()],
            removed: false,
            ask: vec![],
            born: None,
        },
    )
    .await;
    serde_json::to_string(&r).unwrap()
}

/// Limited to its repository, in a fleet whose control plane runs gVisor (a VPS
/// with no KVM) and whose worker runs microVMs.
#[tokio::test]
async fn a_control_plane_on_gvisor_limits_a_worker_on_msb_too() {
    let (api, hub) = hub().await;
    let mut cp = env(&api);
    let store = std::env::temp_dir().join(format!("dine-attack-gv-{}", common::unique()));
    cp.push(("DINE_BACKEND".into(), "gvisor".into()));
    cp.push(("DINE_RUNSC".into(), "/bin/false".into()));
    cp.push(("DINE_GVISOR_DIR".into(), store.display().to_string()));
    let f = common::fleet::fleet_lan_open(cp, env(&api));
    let whole = installed(&f.cp.d).await;
    default_on(&f.cp.d, &whole).await;
    let device = common::device::add(&f).await;
    let signed = common::device::signed(&device, f.keys[1], &new(&["octo-org/web"], None));
    let r = common::device::send(&device, &f.worker.d, f.keys[1], &signed).await;
    let Response::Created { agent, notes } = r else {
        panic!("{r:?}\n{}\n{}", f.worker.d.log(), f.cp.d.log())
    };
    wait_running(&f.worker.d, &agent).await;
    let got = granted(&f.worker.d, &agent).await;
    let sent: Vec<Value> = hub
        .live()
        .into_iter()
        .filter(|m| went(&f.worker.msb, &m.token))
        .map(|m| m.body["repositories"].clone())
        .collect();
    let _ = std::fs::remove_dir_all(&store);
    assert_eq!(got, [PART], "tokens sent reach {sent:?}; notes {notes:?}");
    assert_eq!(sent, [json!(["web"])]);
}

/// What must fail: a worker claims, with a request a device signed, the whole
/// connection that request's agent does not get.
async fn whole_claimed(harness: Harness, pat: bool, on: &str) -> String {
    let (api, _hub) = hub().await;
    let f = common::fleet::fleet_env(env(&api), |_| {}, |_| {});
    let whole = installed(&f.cp.d).await;
    default_on(&f.cp.d, &whole).await;
    if pat {
        let o =
            f.cp.d
                .run(&["cred", "add", "github"], "ghp_owners_own_token\n");
        assert!(o.status.success(), "{o:?}");
        default_on(&f.cp.d, "github").await;
    }
    let device = common::device::add(&f).await;
    let signed = common::device::signed(
        &device,
        f.keys[1],
        &new_as(harness, &[on], None, StartTune::default()),
    );
    claim(&f, &signed, &[&whole]).await
}

#[tokio::test]
async fn a_worker_cannot_claim_the_whole_connection_with_a_signed_default_start() {
    let text = whole_claimed(shell(), false, "octo-org/web").await;
    assert!(!text.contains("ghs_"), "{text}");
}

#[tokio::test]
async fn nor_when_the_agent_starts_on_a_strangers_repository() {
    let text = whole_claimed(shell(), false, "stranger/tool").await;
    assert!(!text.contains("ghs_"), "{text}");
}

#[tokio::test]
async fn nor_when_the_owners_token_is_the_default_that_agent_gets() {
    let text = whole_claimed(shell(), true, "octo-org/web").await;
    assert!(!text.contains("ghs_"), "{text}");
}

#[tokio::test]
async fn nor_with_an_agent_preset() {
    let text = whole_claimed(Harness::Claude, true, "octo-org/web").await;
    assert!(!text.contains("ghs_"), "{text}");
}

/// The same signature named the connection, and is used once.
#[tokio::test]
async fn a_signed_start_that_names_the_connection_opens_only_the_part_once() {
    let (api, hub) = hub().await;
    let f = common::fleet::fleet_env(env(&api), |_| {}, |_| {});
    let whole = installed(&f.cp.d).await;
    let device = common::device::add(&f).await;
    let req = new(&["octo-org/web"], Some(&[&whole]));
    let signed = common::device::signed(&device, f.keys[1], &req);
    let proof = dine::grants::proof_of(&signed).unwrap();
    // Any number of times, and it makes one part.
    for _ in 0..3 {
        let r = as_worker(
            &f,
            &Request::CpGithubParts {
                proof: proof.clone(),
            },
        )
        .await;
        let Response::GithubParts { add, drop, .. } = r else {
            panic!("{r:?}")
        };
        assert_eq!((add, drop), (vec![PART.to_owned()], vec![whole.clone()]));
    }
    assert_eq!(hub.minted.lock().unwrap().len(), 2);
    let text = claim(&f, &signed, &[&whole, PART]).await;
    let part = vault_of(&f.cp.d.home).list().unwrap();
    let part = part.iter().find(|c| c.name == PART).unwrap().value.clone();
    assert!(text.contains(&part), "{text}");
    assert_eq!(text.matches("ghs_").count(), 1, "{text}");
    let again = claim(&f, &signed, &[&whole, PART]).await;
    assert!(!again.contains("ghs_"), "{again}");
    // For another machine it proves nothing.
    let other = common::device::signed(&device, f.keys[0], &req);
    let proof = dine::grants::proof_of(&other).unwrap();
    let r = as_worker(&f, &Request::CpGithubParts { proof }).await;
    assert!(matches!(r, Response::Error { .. }), "{r:?}");
}

/// Work handed off from a clone of octo-org/web.
// `run` waits on its thread: GitHub's stand-in answers on another.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn handed_off_work_reaches_only_its_own_repository() {
    let (api, _hub) = hub().await;
    let w = World::start_with(env(&api));
    let whole = installed(&w.d).await;
    default_on(&w.d, &whole).await;
    let dir = std::env::temp_dir().join(format!("dine-attack-clone-{}", common::unique()));
    std::fs::create_dir_all(&dir).unwrap();
    let git = |args: &[&str]| {
        let o = std::process::Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["-c", "user.name=a", "-c", "user.email=a@example.com"])
            .args(args)
            .output()
            .unwrap();
        assert!(o.status.success(), "{o:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    git(&[
        "remote",
        "add",
        "origin",
        "https://github.com/octo-org/web.git",
    ]);
    std::fs::write(dir.join("a.txt"), "hello\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "first"]);
    let o = w.d.run(
        &[
            "handoff",
            "--dir",
            dir.to_str().unwrap(),
            "--no-session",
            "--no-attach",
            "--yes",
        ],
        "",
    );
    let _ = std::fs::remove_dir_all(&dir);
    let said = String::from_utf8_lossy(&o.stderr).into_owned();
    assert!(o.status.success(), "{said}\n{}", w.d.log());
    let id: AgentId = String::from_utf8_lossy(&o.stdout)
        .split_whitespace()
        .find_map(|t| t.parse().ok())
        .unwrap();
    let got = granted(&w.d, &id).await;
    assert_eq!(got, [PART], "said: {said}");
}

/// A schedule that names no credentials, on one repository.
// `run` waits on its thread: GitHub's stand-in answers on another.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_scheduled_agent_with_default_credentials_reaches_only_its_repository() {
    let (api, _hub) = hub().await;
    let w = World::start_with(env(&api));
    let whole = installed(&w.d).await;
    default_on(&w.d, &whole).await;
    let o = w.d.run(
        &[
            "schedule",
            "add",
            "check",
            "--name",
            "nightly",
            "--repo",
            "https://github.com/octo-org/web",
            "--agent",
            "sh",
            "--keep",
            "all",
            "--cron",
            "0 9 * * *",
        ],
        "",
    );
    let said = format!("{o:?}");
    assert!(o.status.success(), "{said}");
    let Response::Schedules { schedules, .. } = w.d.request(Request::ScheduleList).await else {
        panic!()
    };
    let o = w.d.run(&["schedule", "run-now", &schedules[0].id], "");
    assert!(o.status.success(), "{o:?}");
    let deadline = Instant::now() + Duration::from_secs(60);
    let got = loop {
        if let Some(s) = w.d.workspaces().await.into_iter().next() {
            break s.policy.credentials;
        }
        assert!(Instant::now() < deadline, "{}", w.d.log());
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(got, [PART]);
}

/// An unused part (not renewed since its last agent went) named for a new
/// agent on a worker: the token its sandbox boots with works.
#[tokio::test]
async fn an_idle_part_named_on_a_worker_boots_with_a_live_token() {
    let (api, hub) = hub().await;
    // Loops as in production: once a minute.
    let mut e = env(&api);
    e.retain(|(k, _)| k != "DINE_OAUTH_EVERY_MS");
    let f = common::fleet::fleet_env(e, |_| {}, |_| {});
    let whole = installed(&f.cp.d).await;
    let device = common::device::add(&f).await;
    let (a, _) = start(&f.cp.d, new(&["octo-org/web"], Some(&[&whole]))).await;
    wait_running(&f.cp.d, &a).await;
    f.cp.d
        .request(Request::Remove {
            workspace: a.workspace.clone(),
            force: true,
        })
        .await;
    // Two hours later: no agent held it, so it was not renewed.
    let vault = vault_of(&f.cp.d.home);
    let mut c = vault
        .list()
        .unwrap()
        .into_iter()
        .find(|c| c.name == PART)
        .unwrap();
    let old = c.value.clone();
    let o = c.oauth.as_mut().unwrap();
    o.expires = dine::daemon::now() - 3600;
    o.renewed = Some(dine::daemon::now() - 7200);
    vault.add(c).unwrap();
    let signed = common::device::signed(&device, f.keys[1], &new(&["octo-org/web"], Some(&[PART])));
    let r = common::device::send(&device, &f.worker.d, f.keys[1], &signed).await;
    let Response::Created { agent, .. } = r else {
        panic!("{r:?}\n{}", f.worker.d.log())
    };
    wait_running(&f.worker.d, &agent).await;
    let _ = hub;
    assert!(
        !went(&f.worker.msb, &old),
        "the sandbox booted (and cloned) with a token that expired an hour ago"
    );
}

/// The owner removes the connection while an agent starts.
#[tokio::test]
async fn no_part_outlives_a_connection_removed_while_an_agent_starts() {
    let (api, hub) = hub().await;
    let w = World::start_with(env(&api));
    let whole = installed(&w.d).await;
    hub.slow_revoke.store(1500, Ordering::SeqCst);
    let remove = async {
        w.d.request(Request::CredRemove {
            name: whole.clone(),
        })
        .await
    };
    let begin = async {
        tokio::time::sleep(Duration::from_millis(400)).await;
        w.d.request(new(&["octo-org/web"], Some(&[&whole]))).await
    };
    let (removed, started) = tokio::join!(remove, begin);
    tokio::time::sleep(Duration::from_secs(2)).await;
    let left: Vec<String> = vault_of(&w.d.home)
        .list()
        .unwrap()
        .into_iter()
        .map(|c| c.name)
        .collect();
    let live: Vec<Value> = hub
        .live()
        .into_iter()
        .map(|m| m.body["repositories"].clone())
        .collect();
    if removed == Response::Ok {
        assert!(
            live.is_empty() && left.is_empty(),
            "removed, yet {left:?} is kept with live tokens for {live:?}; the start answered {started:?}"
        );
    }
}

/// GitHub fails just after the connection's own new token.
#[tokio::test]
async fn a_narrowed_part_never_hands_out_its_older_wider_token() {
    let (api, hub) = hub().await;
    let w = World::start_with(env(&api));
    let whole = installed(&w.d).await;
    let (a, _) = start(
        &w.d,
        new(&["octo-org/web", "octo-org/api"], Some(&[&whole])),
    )
    .await;
    wait_running(&w.d, &a).await;
    let part = granted(&w.d, &a).await.remove(0);
    let value = || {
        let l = vault_of(&w.d.home).list().unwrap();
        l.into_iter().find(|c| c.name == part).unwrap()
    };
    let wide = value().value;
    hub.no_revoke.store(true, Ordering::SeqCst);
    // The connection's own narrower token is the last GitHub gives.
    hub.fail_from
        .store(hub.n.load(Ordering::SeqCst) + 1, Ordering::SeqCst);
    let r = limit(&w.d, &whole, &["web"], "full").await;
    let c = value();
    assert_eq!(
        c.oauth.as_ref().unwrap().github_repositories,
        ["web"],
        "{r:?}"
    );
    assert_ne!(
        c.value, wide,
        "the vault says {part} reaches only web and still holds, and hands out, the token for api too"
    );
}

/// Under load: agents start while the owner keeps changing the
/// limits. Once all is quiet no live token reaches more than the connection.
#[tokio::test]
async fn no_live_token_is_wider_than_the_connection_after_a_storm() {
    let (api, hub) = hub().await;
    let w = World::start_with(env(&api));
    let whole = installed(&w.d).await;
    hub.slow_mint.store(15, Ordering::SeqCst);
    hub.slow_revoke.store(10, Ordering::SeqCst);
    let sets: [&[&str]; 5] = [
        &["octo-org/web"],
        &["octo-org/api"],
        &["octo-org/web", "octo-org/api"],
        &["octo-org/docs", "octo-org/web"],
        &["octo-org/api", "octo-org/docs"],
    ];
    let starts = async {
        let mut made = 0;
        for round in 0..4 {
            let all = sets.iter().map(|s| w.d.request(new(s, Some(&[&whole]))));
            for r in futures_join(all.collect()).await {
                match r {
                    Response::Created { .. } => made += 1,
                    Response::Error { message } => assert!(
                        message.contains("limits")
                            || message.contains("among")
                            || message.contains("changed")
                            || message.contains("memory")
                            || message.contains("free disk"),
                        "round {round}: {message}"
                    ),
                    other => panic!("{other:?}"),
                }
            }
        }
        made
    };
    let owner = async {
        for (repos, access) in [
            (&["web"][..], "full"),
            (&[], "read"),
            (&["api", "docs"], "contents=write"),
            (&[], "full"),
            (&["web", "api"], "read"),
            (&["docs"], "full"),
            (&["web"], "read"),
        ] {
            let r = limit(&w.d, &whole, repos, access).await;
            assert!(matches!(r, Response::Connected { .. }), "{r:?}");
            tokio::time::sleep(Duration::from_millis(60)).await;
        }
    };
    let (made, ()) = tokio::join!(starts, owner);
    let r = limit(&w.d, &whole, &["web"], "read").await;
    assert!(matches!(r, Response::Connected { .. }), "{r:?}");
    tokio::time::sleep(Duration::from_secs(2)).await;
    let wide: Vec<Minted> = hub
        .live()
        .into_iter()
        .filter(|m| {
            m.body["repositories"] != json!(["web"]) || m.body["permissions"]["contents"] != "read"
        })
        .collect();
    assert!(wide.is_empty(), "{made} started; still live: {wide:#?}");
    assert!(made > 0);
}

/// Polls every future on this task at once.
pub(crate) async fn futures_join<F: Future>(fs: Vec<F>) -> Vec<F::Output> {
    let mut fs: Vec<_> = fs.into_iter().map(|f| Box::pin(f)).collect();
    let mut out: Vec<Option<F::Output>> = fs.iter().map(|_| None).collect();
    std::future::poll_fn(move |cx| {
        for (f, o) in fs.iter_mut().zip(out.iter_mut()) {
            if o.is_none()
                && let std::task::Poll::Ready(v) = f.as_mut().poll(cx)
            {
                *o = Some(v);
            }
        }
        match out.iter().all(Option::is_some) {
            true => std::task::Poll::Ready(out.iter_mut().map(|o| o.take().unwrap()).collect()),
            false => std::task::Poll::Pending,
        }
    })
    .await
}

/// Addresses `git clone` takes as github.com's, on a connection's own
/// repository.
#[tokio::test]
async fn other_spellings_of_a_github_address_are_still_its_own_repository() {
    let (api, _seen) = fake_github().await;
    let w = World::start_with(env(&api));
    let whole = installed(&w.d).await;
    let mut bad = Vec::new();
    for url in [
        "https://GitHub.com/octo-org/web",
        "https://www.github.com/octo-org/web",
        "https://github.com:443/octo-org/web",
        "https://github.com/octo-org/web.git/",
        "https://github.com//octo-org/web",
    ] {
        if let Response::Error { message } = w.d.request(new(&[url], Some(&[&whole]))).await {
            bad.push(format!("{url}: {message}"));
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
}

/// Two people of one fleet, each with a connection of their own.
#[tokio::test]
async fn a_persons_part_is_theirs_alone() {
    use dine_proto::profile::Role;
    let (api, hub) = hub().await;
    let f = common::fleet::fleet_lan_open(env(&api), env(&api));
    let d = &f.cp.d;
    // The app is made; its first connection, everyone's with the owner
    // role, goes.
    let shared = installed(d).await;
    d.list_owner("ann@example.com");
    d.list_owner("bob@example.com");
    let r = d.request(Request::CredRemove { name: shared }).await;
    assert_eq!(r, Response::Ok);
    let as_ = |who: &'static str, r: Request| common::ws::request_as(d.lan_addr(), who, r);
    let r = as_(
        "ann@example.com",
        Request::GithubInstalled {
            installation_id: 42,
        },
    )
    .await;
    let Response::Connected { credential } = r else {
        panic!("{r:?}")
    };
    let hers = credential.id.clone();
    assert!(dine::scope::is_tagged(&hers), "{hers}");
    let r = as_("ann@example.com", new(&["octo-org/web"], Some(&[&hers]))).await;
    let Response::Created { agent, .. } = r else {
        panic!("{r:?}\n{}", d.log())
    };
    let got = granted(d, &agent).await;
    assert_eq!(got.len(), 1);
    assert!(
        got[0].starts_with(&dine::scope::tag("ann@example.com")),
        "{got:?}"
    );
    // The same on a worker, signed for her by the sign-in gateway.
    let gateway = common::device::add_gateway(&f).await;
    let vouched = |who: &str, r: &Request| -> Value {
        let body = serde_json::to_vec(r).unwrap();
        let mut raw = (body.len() as u32).to_be_bytes().to_vec();
        raw.extend(body);
        let p = dine::authz::Principal::User {
            email: who.into(),
            role: Role::Owner,
        };
        let out = dine::gateway::vouch(raw, &p, &gateway, &f.keys[1].to_string(), None).unwrap();
        serde_json::from_slice(&out[4..]).unwrap()
    };
    let v = vouched("ann@example.com", &new(&["octo-org/api"], Some(&[&hers])));
    let r = common::device::send(&gateway, &f.worker.d, f.keys[1], &v).await;
    let Response::Created { agent: there, .. } = r else {
        panic!("{r:?}\n{}\n{}", f.worker.d.log(), f.cp.d.log())
    };
    wait_running(&f.worker.d, &there).await;
    let sent: Vec<Value> = hub
        .live()
        .into_iter()
        .filter(|m| went(&f.worker.msb, &m.token))
        .map(|m| m.body["repositories"].clone())
        .collect();
    assert_eq!(sent, [json!(["api"])], "{}", f.cp.d.log());
    let v = vouched("bob@example.com", &new(&["octo-org/api"], Some(&[&hers])));
    let text = claim(&f, &v["request"], &[&hers, &got[0]]).await;
    assert!(!text.contains("ghs_"), "{text}");
    // Bob can neither name hers nor its part, nor see them, nor get one made.
    for name in [&hers, &got[0]] {
        let r = as_("bob@example.com", new(&["octo-org/web"], Some(&[name]))).await;
        assert!(matches!(r, Response::Error { .. }), "{r:?}");
    }
    let ask = StartTune {
        github: Some(Ask::default()),
        ..Default::default()
    };
    let before = hub.minted.lock().unwrap().len();
    let r = as_(
        "bob@example.com",
        new_as(shell(), &["octo-org/web"], None, ask),
    )
    .await;
    assert!(matches!(r, Response::Error { .. }), "{r:?}");
    assert_eq!(hub.minted.lock().unwrap().len(), before);
    let r = as_("bob@example.com", Request::CredList).await;
    let text = serde_json::to_string(&r).unwrap();
    assert!(!text.contains("octo-org"), "{text}");
}

/// What a device signed for besides GitHub still reaches the sandbox when
/// the connection was narrowed between the start and the claim.
#[tokio::test]
async fn a_narrowed_connection_withholds_only_github_from_a_starting_agent() {
    let (api, _hub) = hub().await;
    let f = common::fleet::fleet_env(env(&api), |_| {}, |_| {});
    let whole = installed(&f.cp.d).await;
    f.cp.add_credential();
    let device = common::device::add(&f).await;
    let req = new(&["octo-org/web"], Some(&["anthropic", &whole]));
    let signed = common::device::signed(&device, f.keys[1], &req);
    let proof = dine::grants::proof_of(&signed).unwrap();
    let r = as_worker(&f, &Request::CpGithubParts { proof }).await;
    assert!(matches!(r, Response::GithubParts { .. }), "{r:?}");
    let r = limit(&f.cp.d, &whole, &["api"], "full").await;
    assert!(matches!(r, Response::Connected { .. }), "{r:?}");
    let text = claim(&f, &signed, &["anthropic", PART]).await;
    assert!(!text.contains("ghs_"), "{text}");
    assert!(
        text.contains("placeholder-test-value"),
        "the model sign-in was withheld too: {text}"
    );
}

/// A part its owner turned on for new agents is in use, though
/// none holds it this week.
#[tokio::test]
async fn a_part_turned_on_for_new_agents_is_kept() {
    let (api, _hub) = hub().await;
    let w = World::start_with(env(&api));
    let whole = installed(&w.d).await;
    let (a, _) = start(&w.d, new(&["octo-org/web"], Some(&[&whole]))).await;
    wait_running(&w.d, &a).await;
    w.d.request(Request::Remove {
        workspace: a.workspace.clone(),
        force: true,
    })
    .await;
    default_on(&w.d, PART).await;
    let vault = vault_of(&w.d.home);
    let mut c = vault
        .list()
        .unwrap()
        .into_iter()
        .find(|c| c.name == PART)
        .unwrap();
    let old = dine::daemon::now() - 8 * 24 * 3600;
    let o = c.oauth.as_mut().unwrap();
    o.renewed = Some(old);
    o.expires = old + 3600;
    vault.add(c).unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(
        vault.list().unwrap().iter().any(|c| c.name == PART),
        "removed, though it is on for new agents\n{}",
        w.d.log()
    );
}

/// By default a sandbox gets one GitHub sign-in for an account, and never
/// the second connection its owner made for workflow files.
#[tokio::test]
async fn two_connections_on_one_account_give_one_token_by_default() {
    let (api, hub) = hub().await;
    let w = World::start_with(env(&api));
    let whole = installed(&w.d).await;
    default_on(&w.d, &whole).await;
    let r =
        w.d.request(Request::GithubLimits {
            credential: whole.clone(),
            repositories: vec![],
            workflows: true,
            access: Default::default(),
            copy: Some("CI".into()),
        })
        .await;
    let Response::Connected { credential } = r else {
        panic!("{r:?}")
    };
    default_on(&w.d, &credential.id).await;
    let (a, notes) = start(&w.d, new(&["octo-org/web"], None)).await;
    wait_running(&w.d, &a).await;
    let got = granted(&w.d, &a).await;
    let workflows = hub
        .live()
        .iter()
        .any(|m| m.body["permissions"]["workflows"] == "write" && went(&w.msb, &m.token));
    assert!(
        got.len() == 1 && !workflows,
        "{got:?}, workflow files: {workflows}; {notes:?}"
    );
}

/// On a worker: the owner narrows the connection, and the sandbox there
/// gets the narrower token. Held there, the
/// part is renewed and kept however long ago that was.
#[tokio::test]
async fn a_worker_gets_the_narrower_token_and_its_part_is_kept() {
    let (api, hub) = hub().await;
    let f = common::fleet::fleet_env(env(&api), |_| {}, |_| {});
    let whole = installed(&f.cp.d).await;
    let device = common::device::add(&f).await;
    let req = new(&["octo-org/web", "octo-org/api"], Some(&[&whole]));
    let signed = common::device::signed(&device, f.keys[1], &req);
    let r = common::device::send(&device, &f.worker.d, f.keys[1], &signed).await;
    let Response::Created { agent, .. } = r else {
        panic!("{r:?}\n{}", f.worker.d.log())
    };
    wait_running(&f.worker.d, &agent).await;
    let part = granted(&f.worker.d, &agent).await.remove(0);
    let r = limit(&f.cp.d, &whole, &["web"], "read").await;
    assert!(matches!(r, Response::Connected { .. }), "{r:?}");
    let sent = |after: usize| {
        let m = hub.minted.lock().unwrap().clone();
        m.into_iter()
            .skip(after)
            .any(|m| m.body["repositories"] == json!(["web"]) && went(&f.worker.msb, &m.token))
    };
    let wait = async |after: usize| {
        let deadline = Instant::now() + Duration::from_secs(60);
        while !sent(after) {
            assert!(
                Instant::now() < deadline,
                "{}\n{}",
                f.worker.d.log(),
                f.cp.d.log()
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    wait(0).await;
    assert!(
        hub.live()
            .iter()
            .all(|m| m.body["repositories"] == json!(["web"]))
    );
    // The worker's sandbox is stopped, the control plane was off for 8 days.
    let before = hub.minted.lock().unwrap().len();
    let vault = vault_of(&f.cp.d.home);
    let mut c = vault
        .list()
        .unwrap()
        .into_iter()
        .find(|c| c.name == part)
        .unwrap();
    let old = dine::daemon::now() - 8 * 24 * 3600;
    let o = c.oauth.as_mut().unwrap();
    o.renewed = Some(old);
    o.expires = old + 3600;
    vault.add(c).unwrap();
    wait(before).await;
    assert!(vault.list().unwrap().iter().any(|c| c.name == part));
}

/// Over a restart: held by a stopped sandbox, or named by a
/// schedule only.
#[tokio::test]
async fn a_restart_after_a_week_off_removes_no_part_in_use() {
    let (api, _hub) = hub().await;
    let mut w = World::start_with(env(&api));
    let whole = installed(&w.d).await;
    let (a, _) = start(&w.d, new(&["octo-org/web"], Some(&[&whole]))).await;
    let (b, _) = start(&w.d, new(&["octo-org/api"], Some(&[&whole]))).await;
    wait_running(&w.d, &a).await;
    wait_running(&w.d, &b).await;
    let r =
        w.d.request(Request::Stop {
            workspace: a.workspace.clone(),
        })
        .await;
    assert_eq!(r, Response::Ok);
    let api_part = granted(&w.d, &b).await.remove(0);
    let o = w.d.run(
        &[
            "schedule",
            "add",
            "check",
            "--name",
            "n",
            "--agent",
            "sh",
            "--cron",
            "0 9 * * *",
            "--cred",
            &api_part,
        ],
        "",
    );
    assert!(o.status.success(), "{o:?}");
    w.d.request(Request::Remove {
        workspace: b.workspace.clone(),
        force: true,
    })
    .await;
    w.d.crash();
    {
        let vault = vault_of(&w.d.home);
        let old = dine::daemon::now() - 8 * 24 * 3600;
        for mut c in vault.list().unwrap() {
            let o = c.oauth.as_mut().unwrap();
            o.renewed = Some(old);
            o.expires = old + 3600;
            vault.add(c).unwrap();
        }
    }
    w.d.come_back();
    tokio::time::sleep(Duration::from_secs(2)).await;
    let mut names: Vec<String> = vault_of(&w.d.home)
        .list()
        .unwrap()
        .into_iter()
        .map(|c| c.name)
        .collect();
    names.sort();
    assert_eq!(
        names,
        [api_part.as_str(), "github-octo-org-app", PART],
        "{}",
        w.d.log()
    );
}

/// GitHub is slow to give tokens for three new repositories; an agent on a
/// repository whose part is ready does not wait for them.
#[tokio::test]
async fn a_ready_part_does_not_wait_for_others_being_made() {
    let (api, hub) = hub().await;
    let w = World::start_with(env(&api));
    let whole = installed(&w.d).await;
    start(&w.d, new(&["octo-org/web"], Some(&[&whole]))).await;
    hub.slow_mint.store(2000, Ordering::SeqCst);
    let slow = async {
        let all = ["octo-org/a", "octo-org/b", "octo-org/c"];
        futures_join(
            all.iter()
                .map(|r| w.d.request(new(&[r], Some(&[&whole]))))
                .collect(),
        )
        .await
    };
    let ready = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let t = Instant::now();
        start(&w.d, new(&["octo-org/web"], Some(&[&whole]))).await;
        t.elapsed()
    };
    let (_, took) = tokio::join!(slow, ready);
    assert!(took < Duration::from_secs(1), "waited {took:?}");
}
