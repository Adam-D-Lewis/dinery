//! A new agent reaches only its own repositories on GitHub, through real
//! dineds, a stand-in for GitHub's API and a fake microsandbox: what the
//! vault holds, what GitHub was asked for, and which tokens went into
//! sandboxes. On a worker, too, and for the agents an agent starts.

use crate::common::{self, fake::World};
use crate::control_plane::{as_worker, events, wait_running};
use crate::github_app_daemon::{fake_github, installed, revoked, vault_of};
use dine_proto::github_access::{Access, Ask};
use dine_proto::{AgentId, AgentSpec, Harness, ProjectSource, Request, Response, StartTune};
use serde_json::{Value, json};
use sha2::Digest;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

type Seen = Arc<Mutex<Vec<String>>>;

/// GitHub's stand-in, tokens handed on at once, and sandboxes small enough
/// for several.
fn env(api: String) -> Vec<(String, String)> {
    vec![
        ("DINE_GITHUB_API".into(), api),
        ("DINE_OAUTH_EVERY_MS".into(), "200".into()),
        ("DINE_SANDBOX_MEMORY".into(), "256M".into()),
    ]
}

fn new(repos: &[&str], credentials: Option<&[&str]>, github: Option<Ask>) -> Request {
    Request::New {
        projects: repos
            .iter()
            .map(|r| ProjectSource::Git {
                url: format!("https://github.com/{r}"),
                branch: None,
            })
            .collect(),
        agent: AgentSpec {
            harness: Harness::Command { line: "sh".into() },
            prompt: None,
        },
        credentials: credentials.map(|c| c.iter().map(|s| (*s).to_owned()).collect()),
        files: vec![],
        network: None,
        delegate: 1,
        browser_profiles: vec![],
        bare: None,
        tune: StartTune {
            github,
            ..Default::default()
        },
    }
}

fn ask(access: &str, repos: &[&str]) -> Option<Ask> {
    Some(Ask {
        access: access.parse().unwrap(),
        repos: repos.iter().map(|r| (*r).to_owned()).collect(),
        all_repos: false,
    })
}

async fn start(d: &common::Dine, req: Request) -> (AgentId, Vec<String>) {
    match d.request(req).await {
        Response::Created { agent, notes } => (agent, notes),
        other => panic!("{other:?}\n{}", d.log()),
    }
}

async fn refused(d: &common::Dine, req: Request) -> String {
    match d.request(req).await {
        Response::Error { message } => message,
        other => panic!("{other:?}\n{}", d.log()),
    }
}

async fn granted(d: &common::Dine, a: &AgentId) -> Vec<String> {
    d.agent(a).await.0.policy.credentials
}

async fn default_on(d: &common::Dine, name: &str) {
    let r = d
        .request(Request::CredDefault {
            name: name.into(),
            on: true,
        })
        .await;
    assert_eq!(r, Response::Ok);
}

async fn limit(d: &common::Dine, name: &str, repos: &[&str]) {
    let r = d
        .request(Request::GithubLimits {
            credential: name.into(),
            repositories: repos.iter().map(|r| (*r).to_owned()).collect(),
            workflows: false,
            access: Access::Full,
            copy: None,
        })
        .await;
    assert!(matches!(r, Response::Connected { .. }), "{r:?}");
}

/// What each token GitHub gave was asked for with, in order.
fn minted(seen: &Seen) -> Vec<Value> {
    let bodies = seen.lock().unwrap().clone();
    bodies
        .iter()
        .filter(|r| r.starts_with("POST /app/installations/42/access_tokens "))
        .filter(|r| !r.contains(r#""nowhere""#))
        .map(|r| serde_json::from_str(r.split_once("\r\n\r\n").unwrap().1).unwrap())
        .collect()
}

fn token(n: usize) -> String {
    format!("ghs_minted_by_the_control_plane_{n}")
}

/// The limits of every token that went into a sandbox of the fake msb at
/// `msb`, each once: (repositories, contents).
fn sent(msb: &std::path::Path, seen: &Seen) -> Vec<(Value, Value)> {
    let ev = events(msb);
    let mut out: Vec<(Value, Value)> = Vec::new();
    for (n, body) in minted(seen).into_iter().enumerate() {
        let sha = data_encoding::HEXLOWER.encode(&sha2::Sha256::digest(token(n).as_bytes()));
        let went = ev
            .lines()
            .any(|l| l.starts_with("secret-value ") && l.ends_with(&sha[..16]));
        let what = (
            body["repositories"].clone(),
            body["permissions"]["contents"].clone(),
        );
        if went && !out.contains(&what) {
            out.push(what);
        }
    }
    out
}

async fn until(what: &str, d: &common::Dine, mut ok: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !ok() {
        assert!(Instant::now() < deadline, "{what}\n{}", d.log());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn a_new_agent_gets_a_token_for_its_own_repository_only() {
    let (api, seen) = fake_github().await;
    let w = World::start_with(env(api));
    let whole = installed(&w.d).await;

    let (a, _) = start(&w.d, new(&["octo-org/web"], Some(&[&whole]), None)).await;
    wait_running(&w.d, &a).await;
    let got = granted(&w.d, &a).await;
    assert_eq!(got, ["github-octo-org-web-full"]);
    assert_eq!(sent(&w.msb, &seen), [(json!(["web"]), json!("write"))]);

    // The same again is the same connection: GitHub is not asked twice.
    let before = minted(&seen).len();
    let (b, _) = start(&w.d, new(&["Octo-Org/Web"], Some(&[&whole]), None)).await;
    assert_eq!(granted(&w.d, &b).await, got);
    assert_eq!(minted(&seen).len(), before);

    // Read-only, in two repositories, asked for with no credential named.
    let both = ask("read", &["octo-org/api"]);
    let (c, _) = start(&w.d, new(&["octo-org/web"], None, both)).await;
    wait_running(&w.d, &c).await;
    let read = (json!(["api", "web"]), json!("read"));
    assert_eq!(sent(&w.msb, &seen).last(), Some(&read));
    let body = minted(&seen).pop().unwrap();
    assert_eq!(
        body["permissions"],
        json!({"contents": "read", "pull_requests": "read", "issues": "read",
               "actions": "read", "checks": "read", "metadata": "read"})
    );
    // Only what is listed.
    let custom = ask("contents=write,issues=read", &[]);
    start(&w.d, new(&["octo-org/web"], None, custom)).await;
    assert_eq!(
        minted(&seen).pop().unwrap()["permissions"],
        json!({"contents": "write", "issues": "read", "metadata": "read"})
    );
    assert!(
        sent(&w.msb, &seen)
            .iter()
            .all(|(repos, _)| repos.is_array())
    );

    // Everything, only when asked for.
    let all = Some(Ask {
        all_repos: true,
        ..Default::default()
    });
    let (d, _) = start(&w.d, new(&["octo-org/web"], None, all)).await;
    assert_eq!(granted(&w.d, &d).await, [whole]);
}

#[tokio::test]
async fn a_repository_the_app_cannot_reach_stops_only_who_named_the_connection() {
    let (api, _) = fake_github().await;
    let w = World::start_with(env(api));
    let whole = installed(&w.d).await;
    let named = |repo: &str| new(&[repo], Some(&[&whole]), None);
    let e = refused(&w.d, named("octo-org/nowhere")).await;
    assert!(e.contains("GitHub App is installed there"), "{e}");
    let e = refused(&w.d, named("stranger/tool")).await;
    assert!(e.contains("--github-all-repos"), "{e}");
    // As a default nobody named, it is left out and said.
    default_on(&w.d, &whole).await;
    for repo in ["octo-org/nowhere", "stranger/tool"] {
        let (a, notes) = start(&w.d, new(&[repo], None, None)).await;
        assert!(granted(&w.d, &a).await.is_empty(), "{repo}");
        let says = format!("Started without {whole}");
        assert!(notes.iter().any(|n| n.starts_with(&says)), "{notes:?}");
    }
}

/// The owner narrows the connection while agents hold parts of it: none
/// keeps more, at once, and none is widened when it is widened again.
#[tokio::test]
async fn parts_never_outlive_the_limits_of_their_connection() {
    let (api, seen) = fake_github().await;
    let w = World::start_with(env(api));
    let whole = installed(&w.d).await;
    let (both, _) = start(
        &w.d,
        new(&["octo-org/web", "octo-org/api"], Some(&[&whole]), None),
    )
    .await;
    let (api_only, _) = start(&w.d, new(&["octo-org/api"], Some(&[&whole]), None)).await;
    wait_running(&w.d, &both).await;
    wait_running(&w.d, &api_only).await;
    let (both, api_only) = (
        granted(&w.d, &both).await.remove(0),
        granted(&w.d, &api_only).await.remove(0),
    );
    let part = |name: &str| {
        let all = vault_of(&w.d.home).list().unwrap();
        all.into_iter().find(|c| c.name == name).unwrap()
    };
    let old = (part(&both).value, part(&api_only).value);
    let gone = |t: &str| {
        seen.lock().unwrap().iter().any(|r| {
            r.starts_with("DELETE /installation/token ") && r.contains(&format!("Bearer {t}\r\n"))
        })
    };

    limit(&w.d, &whole, &["web"]).await;
    let o = part(&both).oauth.unwrap();
    assert_eq!(o.github_repositories, ["web"]);
    assert!(!o.refused, "{o:?}");
    let o = part(&api_only).oauth.unwrap();
    assert!(o.refused, "{o:?}");
    assert!(
        o.error
            .unwrap()
            .contains("no longer allows it octo-org/api")
    );
    assert!(
        gone(&old.0) && gone(&old.1),
        "the wider tokens were revoked"
    );
    until("the running agent gets the narrower token", &w.d, || {
        sent(&w.msb, &seen).contains(&(json!(["web"]), json!("write")))
    })
    .await;
    let e = refused(&w.d, new(&["octo-org/api"], Some(&[&whole]), None)).await;
    assert!(e.contains("octo-org/web"), "{e}");

    limit(&w.d, &whole, &[]).await;
    assert_eq!(part(&both).oauth.unwrap().github_repositories, ["web"]);
    let o = part(&api_only).oauth.unwrap();
    assert_eq!(o.github_repositories, ["api"]);
    assert!(!o.refused, "within the limits again: {o:?}");
}

/// The connection's limits change without its parts following at once (a
/// dined stopped between the two, or the connection stored again by hand):
/// a part that now reaches more loses its token right away, not when it
/// would have expired.
#[tokio::test]
async fn a_part_its_connection_no_longer_allows_loses_its_token_at_once() {
    let (api, seen) = fake_github().await;
    let w = World::start_with(env(api));
    let whole = installed(&w.d).await;
    let (a, _) = start(&w.d, new(&["octo-org/api"], Some(&[&whole]), None)).await;
    wait_running(&w.d, &a).await;
    let part = granted(&w.d, &a).await.remove(0);
    let vault = vault_of(&w.d.home);
    let get = |name: &str| vault.list().unwrap().into_iter().find(|c| c.name == name);
    let old = get(&part).unwrap().value;

    let mut c = get(&whole).unwrap();
    c.oauth.as_mut().unwrap().github_repositories = vec!["web".into()];
    vault.add(c).unwrap();

    until("the part's token is given up", &w.d, || {
        get(&part).is_some_and(|c| c.value == dine::github_app::NO_TOKEN)
    })
    .await;
    let o = get(&part).unwrap().oauth.unwrap();
    assert!(o.refused, "{o:?}");
    until("the wider token is revoked", &w.d, || {
        seen.lock().unwrap().iter().any(|r| {
            r.starts_with("DELETE /installation/token ") && r.contains(&format!("Bearer {old}\r\n"))
        })
    })
    .await;
}

#[tokio::test]
async fn a_connection_goes_with_its_parts_and_not_while_an_agent_holds_one() {
    let (api, seen) = fake_github().await;
    let w = World::start_with(env(api));
    let whole = installed(&w.d).await;
    let (a, _) = start(&w.d, new(&["octo-org/web"], Some(&[&whole]), None)).await;
    wait_running(&w.d, &a).await;
    // What clients are told of it.
    let Response::Credentials { credentials } = w.d.request(Request::CredList).await else {
        panic!()
    };
    let conn = |id: &str| {
        let c = credentials.iter().find(|c| c.id == id).unwrap();
        c.connection.clone().unwrap()
    };
    let c = conn("github-octo-org-web-full");
    assert_eq!(c.label, "GitHub · octo-org/web · Full access");
    let g = c.github.unwrap();
    assert_eq!(
        (g.repos, g.part_of, g.exact),
        (vec!["octo-org/web".into()], Some(whole.clone()), true)
    );
    let g = conn(&whole).github.unwrap();
    assert_eq!((g.repos.len(), g.part_of, g.exact), (0, None, false));

    let remove = || Request::CredRemove {
        name: whole.clone(),
    };
    let e = refused(&w.d, remove()).await;
    assert!(e.contains(&a.workspace.to_string()), "{e}");
    w.d.request(Request::Remove {
        workspace: a.workspace.clone(),
        force: true,
    })
    .await;
    let before = revoked(&seen);
    assert_eq!(w.d.request(remove()).await, Response::Ok);
    assert!(vault_of(&w.d.home).list().unwrap().is_empty());
    assert_eq!(revoked(&seen), before + 2, "both tokens");
}

/// A sandbox is removed while a new token goes into it, as the token loop
/// does at any moment (`msb modify --secret` writes beside its VM): it is
/// removed all the same, and does not come back.
#[tokio::test]
async fn a_sandbox_removed_while_its_token_changes_is_gone() {
    let (api, _) = fake_github().await;
    let w = World::start_with(env(api));
    let whole = installed(&w.d).await;
    let (a, _) = start(&w.d, new(&["octo-org/web"], Some(&[&whole]), None)).await;
    wait_running(&w.d, &a).await;
    let vm = w.msb.join("vms").join(a.workspace.sandbox_name());
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let writer = {
        let (vm, stop) = (vm.clone(), stop.clone());
        std::thread::spawn(move || {
            use std::io::Write;
            let mut n = 0u64;
            while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                n += 1;
                // Into what is there; a folder already gone gets nothing.
                if let Ok(mut f) = std::fs::OpenOptions::new()
                    .append(true)
                    .create(true)
                    .open(vm.join(format!("values.{}", n % 64)))
                {
                    let _ = writeln!(f, "S\tGH_TOKEN\t\tapi.github.com");
                }
            }
        })
    };
    let r =
        w.d.request(Request::Remove {
            workspace: a.workspace.clone(),
            force: true,
        })
        .await;
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    writer.join().unwrap();
    assert_eq!(r, Response::Ok, "{}", w.d.log());
    assert!(w.d.workspaces().await.is_empty(), "{}", w.d.log());
}

/// A part no agent holds is not renewed, and goes after a week. One in
/// use is, and stays.
#[tokio::test]
async fn a_part_no_agent_holds_any_more_goes() {
    let (api, _) = fake_github().await;
    let w = World::start_with(env(api));
    let whole = installed(&w.d).await;
    let (a, _) = start(&w.d, new(&["octo-org/web"], Some(&[&whole]), None)).await;
    let (b, _) = start(&w.d, new(&["octo-org/api"], Some(&[&whole]), None)).await;
    wait_running(&w.d, &a).await;
    wait_running(&w.d, &b).await;
    let r =
        w.d.request(Request::Remove {
            workspace: a.workspace.clone(),
            force: true,
        })
        .await;
    assert_eq!(r, Response::Ok, "{}", w.d.log());
    // Eight days later.
    let vault = vault_of(&w.d.home);
    let old = dine::daemon::now() - 8 * 24 * 3600;
    for mut c in vault.list().unwrap() {
        let o = c.oauth.as_mut().unwrap();
        o.renewed = Some(old);
        o.expires = old + 3600;
        vault.add(c).unwrap();
    }
    let names = || -> Vec<String> {
        let all = vault.list().unwrap();
        all.into_iter().map(|c| c.name).collect()
    };
    until("the idle part goes", &w.d, || {
        !names().contains(&"github-octo-org-web-full".to_owned())
    })
    .await;
    until("the held one is renewed", &w.d, || {
        vault.list().unwrap().iter().any(|c| {
            c.name == "github-octo-org-api-full" && c.oauth.as_ref().unwrap().renewed.unwrap() > old
        })
    })
    .await;
    assert!(names().contains(&whole));
}

/// On a worker the control plane decides what a sandbox may hold, from
/// the device's signed request: the part, and not the whole connection,
/// which the same request named.
#[tokio::test]
async fn an_agent_on_a_worker_is_limited_too() {
    let (api, seen) = fake_github().await;
    let f = common::fleet::fleet_env(env(api), |_| {}, |_| {});
    let whole = installed(&f.cp.d).await;
    let device = common::device::add(&f).await;
    for (req, repos) in [
        (
            new(&["octo-org/web"], Some(&[&whole]), None),
            json!(["web"]),
        ),
        (
            new(&["octo-org/api"], None, ask("read", &[])),
            json!(["api"]),
        ),
    ] {
        let signed = common::device::signed(&device, f.keys[1], &req);
        let r = common::device::send(&device, &f.worker.d, f.keys[1], &signed).await;
        let Response::Created { agent, .. } = r else {
            panic!("{r:?}\n{}\n{}", f.worker.d.log(), f.cp.d.log())
        };
        wait_running(&f.worker.d, &agent).await;
        let got = sent(&f.worker.msb, &seen);
        assert_eq!(got.last().unwrap().0, repos, "{}", f.cp.d.log());
        assert!(got.iter().all(|(r, _)| r.is_array()), "{got:?}");
        // The worker cannot get the whole one for that sandbox either.
        let r = as_worker(
            &f,
            &Request::CpCredentials {
                names: Some(vec![whole.clone()]),
                workspace: Some(agent.workspace.clone()),
                proofs: vec![],
                removed: false,
                ask: vec![],
                born: None,
            },
        )
        .await;
        let text = serde_json::to_string(&r).unwrap();
        assert!(!text.contains("ghs_"), "{text}");
    }

    // A worker gets no part made that a device did not sign for: not for
    // another repository, and not without a signature.
    let before = minted(&seen).len();
    let req = new(&["octo-org/web"], Some(&[&whole]), None);
    let mut v = common::device::signed(&device, f.keys[1], &req);
    v["projects"][0]["url"] = json!("https://github.com/octo-org/secret");
    let forged = dine::grants::proof_of(&v).unwrap();
    let r = as_worker(&f, &Request::CpGithubParts { proof: forged }).await;
    assert!(matches!(r, Response::Error { .. }), "{r:?}");
    let run = dine_proto::control::GrantProof::Run { run: "x".into() };
    let r = as_worker(&f, &Request::CpGithubParts { proof: run }).await;
    assert!(matches!(r, Response::Error { .. }), "{r:?}");
    assert_eq!(minted(&seen).len(), before);
}

/// An agent limited to one repository starts another with `dine new` from
/// its sandbox: that one is limited the same, wherever it runs, though the
/// whole connection is on for new agents.
#[tokio::test]
async fn a_child_agent_is_limited_as_its_parent_is() {
    let (api, seen) = fake_github().await;
    let mut env = env(api);
    env.push((
        "DINE_TEST_GUEST".into(),
        common::guest_bin().display().to_string(),
    ));
    let f = common::fleet::fleet_env(env, |_| {}, |_| {});
    let whole = installed(&f.cp.d).await;
    default_on(&f.cp.d, &whole).await;
    let device = common::device::add(&f).await;

    let (here, _) = start(&f.cp.d, new(&["octo-org/web"], None, None)).await;
    let signed = common::device::signed(&device, f.keys[1], &new(&["octo-org/web"], None, None));
    let r = common::device::send(&device, &f.worker.d, f.keys[1], &signed).await;
    let Response::Created { agent: there, .. } = r else {
        panic!("{r:?}\n{}\n{}", f.worker.d.log(), f.cp.d.log())
    };
    let part = ["github-octo-org-web-full"];
    for (w, parent) in [(&f.cp, here), (&f.worker, there)] {
        wait_running(&w.d, &parent).await;
        assert_eq!(granted(&w.d, &parent).await, part);
        let api = "https://github.com/octo-org/api";
        let o = w.inside(&parent, &["new", api, "--agent", common::SHELL]);
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        );
        assert!(o.status.success(), "{said}\n{}", w.d.log());
        let child: AgentId = String::from_utf8_lossy(&o.stdout)
            .split_whitespace()
            .find_map(|t| t.parse().ok())
            .unwrap_or_else(|| panic!("{said}"));
        let mut found = false;
        for m in [&f.cp, &f.worker] {
            if let Some(c) =
                m.d.workspaces()
                    .await
                    .into_iter()
                    .find(|c| c.id == child.workspace)
            {
                found = true;
                assert_eq!(c.policy.credentials, part);
                wait_running(&m.d, &child).await;
            }
        }
        assert!(found, "{said}");
    }
    for w in [&f.cp, &f.worker] {
        let got = sent(&w.msb, &seen);
        assert!(got.iter().all(|(r, _)| *r == json!(["web"])), "{got:?}");
    }
}

#[tokio::test]
async fn a_connection_can_be_limited_to_reading() {
    let (api, seen) = fake_github().await;
    let w = World::start_with(env(api));
    let whole = installed(&w.d).await;
    let limits = |access: &str, workflows, copy: Option<&str>| Request::GithubLimits {
        credential: whole.clone(),
        repositories: vec!["web".into()],
        workflows,
        access: access.parse().unwrap(),
        copy: copy.map(str::to_owned),
    };
    let r =
        w.d.request(limits("read", false, Some("Web, reading")))
            .await;
    let Response::Connected { credential } = r else {
        panic!("{r:?}")
    };
    let body = minted(&seen).pop().unwrap();
    assert_eq!(body["permissions"]["contents"], "read");
    assert!(credential.connection.unwrap().access.contains("Read-only"));
    // An agent given it gets it as it is.
    let (a, _) = start(&w.d, new(&["octo-org/web"], Some(&[&credential.id]), None)).await;
    assert_eq!(granted(&w.d, &a).await, [credential.id]);
    let e = refused(&w.d, limits("read", true, None)).await;
    assert!(e.contains("workflow files"), "{e}");
    // An agent asks no more than the connection has.
    let r = w.d.request(limits("read", false, None)).await;
    assert!(matches!(r, Response::Connected { .. }), "{r:?}");
    let write = ask("contents=write", &[]);
    let e = refused(&w.d, new(&["octo-org/web"], Some(&[&whole]), write)).await;
    assert!(e.contains("may only read contents"), "{e}");
}

/// A schedule's runs get the connection limited to its repositories, on
/// this machine and on a worker, by default and when it names it (as the
/// app's form always did); more or less only when it says so.
// `run` waits on its thread: GitHub's stand-in answers on another.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_scheduled_agent_is_limited_too_unless_it_says_otherwise() {
    let (api, seen) = fake_github().await;
    let f = common::fleet::fleet_env(env(api), |_| {}, |_| {});
    let whole = installed(&f.cp.d).await;
    default_on(&f.cp.d, &whole).await;
    let part = "github-octo-org-web-full".to_owned();
    let read = "github-octo-org-web-read".to_owned();
    let named = ["--cred", whole.as_str()];
    let all = ["--cred", whole.as_str(), "--github-all-repos"];
    for (w, key, flags, gets) in [
        (&f.cp, f.keys[0], &[][..], &part),
        (&f.worker, f.keys[1], &[], &part),
        (&f.cp, f.keys[0], &named, &part),
        (&f.worker, f.keys[1], &named, &part),
        (&f.worker, f.keys[1], &["--github", "read"], &read),
        (&f.cp, f.keys[0], &all, &whole),
        (&f.worker, f.keys[1], &all, &whole),
    ] {
        let machine = key.to_string();
        let mut args = vec![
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
            "--machine",
            &machine,
        ];
        args.extend(flags);
        let o = f.cp.d.run(&args, "");
        assert!(o.status.success(), "{o:?}");
        let Response::Schedules { schedules, .. } = f.cp.d.request(Request::ScheduleList).await
        else {
            panic!()
        };
        let id = schedules.last().unwrap().id.clone();
        let had: Vec<_> = w.d.workspaces().await.into_iter().map(|w| w.id).collect();
        let r =
            f.cp.d
                .request(Request::ScheduleRunNow { id: id.clone() })
                .await;
        assert!(!matches!(r, Response::Error { .. }), "{r:?}");
        let deadline = Instant::now() + Duration::from_secs(60);
        let got = loop {
            let all = w.d.workspaces().await;
            if let Some(n) = all.into_iter().find(|n| !had.contains(&n.id)) {
                break n;
            }
            let why = format!("{}\n{}", f.cp.d.log(), w.d.log());
            assert!(Instant::now() < deadline, "{why}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        let held = &got.policy.credentials;
        assert_eq!(held, std::slice::from_ref(gets), "{flags:?}");
        if flags.is_empty() {
            until("its token goes in", &w.d, || {
                sent(&w.msb, &seen) == [(json!(["web"]), json!("write"))]
            })
            .await;
        }
        f.cp.d.request(Request::ScheduleDelete { id }).await;
    }
}

/// A schedule its owner shares and lends the credentials of: what someone
/// else's run borrows of the connection is the part for its repositories.
#[tokio::test]
async fn a_lent_schedule_lends_only_the_part_it_needs() {
    const ALICE: &str = "alice@example.com";
    const CAROL: &str = "carol@example.com";
    let (api, _seen) = fake_github().await;
    let w = World::start_activated_with(env(api));
    let whole = installed(&w.d).await;
    w.d.list_owner(ALICE);
    let lan = |who: &'static str, r: Request| common::ws::request_as(w.d.lan_addr(), who, r);
    lan(ALICE, Request::Me).await;
    let change = dine_proto::profile::ProfileChange::SetUser {
        email: CAROL.into(),
        role: dine_proto::profile::Role::Member,
    };
    let r = lan(ALICE, Request::ProfileUpdate { change }).await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    let o = w.d.run(
        &[
            "schedule",
            "add",
            "check",
            "--repo",
            "https://github.com/octo-org/web",
            "--agent",
            "sh",
            "--keep",
            "all",
            "--cron",
            "0 9 * * *",
            "--cred",
            &whole,
        ],
        "",
    );
    assert!(o.status.success(), "{o:?}");
    let Response::Schedules { schedules, .. } = w.d.request(Request::ScheduleList).await else {
        panic!()
    };
    let mut s = schedules[0].clone();
    s.shared = vec![dine_proto::share::With {
        who: CAROL.into(),
        edit: false,
    }];
    s.lend_credentials = true;
    let id = s.id.clone();
    let schedule = Box::new(s);
    let r = w.d.request(Request::ScheduleSave { schedule }).await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    let r = lan(CAROL, Request::ScheduleRunNow { id }).await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    let deadline = Instant::now() + Duration::from_secs(60);
    let got = loop {
        if let Some(w) = w.d.workspaces().await.into_iter().next() {
            break w;
        }
        let r = w.d.request(Request::ScheduleList).await;
        assert!(Instant::now() < deadline, "{r:?}\n{}", w.d.log());
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(got.policy.credentials, ["github-octo-org-web-full"]);
}

/// `dine handoff --github read`: the clone's repository, reading only.
// `run` waits on its thread: GitHub's stand-in answers on another.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn work_handed_off_can_be_given_less() {
    let (api, seen) = fake_github().await;
    let w = World::start_with(env(api));
    installed(&w.d).await;
    let dir = std::env::temp_dir().join(format!("dine-limit-clone-{}", common::unique()));
    std::fs::create_dir_all(&dir).unwrap();
    let origin = "git@github.com:octo-org/web.git";
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["remote", "add", "origin", origin],
        &["commit", "-q", "--allow-empty", "-m", "first"],
    ] {
        let o = std::process::Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["-c", "user.name=a", "-c", "user.email=a@example.com"])
            .args(args)
            .output()
            .unwrap();
        assert!(o.status.success(), "{o:?}");
    }
    let at = dir.to_str().unwrap();
    let mut args = vec!["handoff", "--dir", at, "--no-session", "--no-attach"];
    args.extend(["--yes", "--github", "read"]);
    let o = w.d.run(&args, "");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(o.status.success(), "{o:?}\n{}", w.d.log());
    let id: AgentId = String::from_utf8_lossy(&o.stdout).trim().parse().unwrap();
    assert_eq!(granted(&w.d, &id).await, ["github-octo-org-web-read"]);
    wait_running(&w.d, &id).await;
    assert_eq!(sent(&w.msb, &seen), [(json!(["web"]), json!("read"))]);
}
