//! One person never sees another's sandboxes, on any machine of the fleet,
//! at any moment: not in a list, not in a live update.
//!
//! alice is the owner, bob a member. Their app reaches the worker through
//! the control plane's gateway, which wraps each request in `AsUser`.

use crate::common;
use common::device;
use common::fleet::{Fleet, fleet_with};
use dine_proto::profile::{ProfileChange, Role};
use dine_proto::{AgentId, AgentSpec, Event, Harness, Request, Response};
use std::time::{Duration, Instant};

const ALICE: &str = "alice@example.com";
const BOB: &str = "bob@example.com";

fn as_user(email: &str, role: Role, r: Request) -> serde_json::Value {
    serde_json::to_value(Request::AsUser {
        email: email.into(),
        role,
        request: Box::new(r),
        profile_head: None,
    })
    .unwrap()
}

async fn on_worker(f: &Fleet, key: &iroh::SecretKey, v: serde_json::Value) -> Response {
    device::send(key, &f.worker.d, f.keys[1], &v).await
}

fn new_sandbox() -> Request {
    Request::New {
        bare: None,
        projects: vec![],
        agent: AgentSpec {
            harness: Harness::Claude,
            prompt: Some("hello".into()),
        },
        credentials: Some(vec![]),
        files: vec![],
        network: None,
        delegate: 0,
        browser_profiles: vec![],
        tune: Default::default(),
    }
}

/// The sandboxes a `List` from `who` names, or None when it is refused.
async fn listed(f: &Fleet, key: &iroh::SecretKey, who: &str, role: Role) -> Option<Vec<String>> {
    match on_worker(f, key, as_user(who, role, Request::List)).await {
        Response::Workspaces { workspaces, .. } => {
            Some(workspaces.into_iter().map(|w| w.id.to_string()).collect())
        }
        _ => None,
    }
}

/// The first list a `Watch` from `who` sends, or None when it is refused.
async fn watched(f: &Fleet, key: &iroh::SecretKey, who: &str, role: Role) -> Option<Vec<String>> {
    let ep = dine::net::client_endpoint(key.clone()).await.unwrap();
    let mut addr = iroh::EndpointAddr::new(f.keys[1]);
    for p in common::udp_ports(f.worker.d.pid()) {
        addr = addr.with_ip_addr(([127, 0, 0, 1], p).into());
    }
    let conn = ep.connect(addr, dine::net::CLIENT_ALPN).await.unwrap();
    let mut s = dine::net::open_stream(&conn).await.unwrap();
    let req = as_user(who, role, Request::Watch { usage: false });
    dine::wire::write_frame(&mut s, &req).await.unwrap();
    match dine::wire::read_frame::<Response>(&mut s).await.unwrap() {
        Response::Ok => {}
        _ => return None,
    }
    match dine::wire::read_frame::<Event>(&mut s).await.unwrap() {
        Event::Workspaces { workspaces, .. } => {
            Some(workspaces.into_iter().map(|w| w.id.to_string()).collect())
        }
        other => panic!("{other:?}"),
    }
}

/// A worker that restarted keeps the list of people only in memory, so
/// until the control plane's reaches it again it cannot tell people apart.
/// It must then show a person nothing (refuse them), never everyone's.
#[tokio::test]
async fn a_worker_that_has_not_heard_the_list_of_people_shows_nobody_anything() {
    let mut f = fleet_with(|_| {}, |_| {});
    for (email, role) in [(ALICE, Role::Owner), (BOB, Role::Member)] {
        let r =
            f.cp.d
                .request(Request::ProfileUpdate {
                    change: ProfileChange::SetUser {
                        email: email.into(),
                        role,
                    },
                })
                .await;
        assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    }
    let key = device::add_gateway(&f).await;
    // Until the worker has the list, a person is refused; then served.
    let until = Instant::now() + Duration::from_secs(30);
    while listed(&f, &key, BOB, Role::Member).await.is_none() {
        assert!(Instant::now() < until, "{}", f.worker.d.log());
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let alices: AgentId =
        match on_worker(&f, &key, as_user(ALICE, Role::Owner, new_sandbox())).await {
            Response::Created { agent, .. } => agent,
            other => panic!("{other:?}\n{}", f.worker.d.log()),
        };
    let theirs = alices.workspace.to_string();
    let mine = listed(&f, &key, ALICE, Role::Owner).await.unwrap();
    assert_eq!(mine, std::slice::from_ref(&theirs));
    assert_eq!(listed(&f, &key, BOB, Role::Member).await, Some(vec![]));
    assert_eq!(watched(&f, &key, BOB, Role::Member).await, Some(vec![]));

    // The worker restarts (a deploy) while the control plane is out of reach.
    f.cp.d.crash();
    f.worker.d.crash_and_restart();
    let until = Instant::now() + Duration::from_secs(20);
    while f.worker.d.workspaces().await.is_empty() {
        assert!(Instant::now() < until, "{}", f.worker.d.log());
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    for _ in 0..3 {
        let l = listed(&f, &key, BOB, Role::Member).await;
        assert!(
            !l.iter().flatten().any(|w| *w == theirs),
            "bob's list names alice's sandbox: {l:?}"
        );
        let w = watched(&f, &key, BOB, Role::Member).await;
        assert!(
            !w.iter().flatten().any(|w| *w == theirs),
            "bob's live list names alice's sandbox: {w:?}"
        );
    }
}

/// Everything `watch` sends until it has been quiet for a second, or
/// for 10 s at most.
async fn drain(watch: &mut common::ws::WebWatch) -> Vec<String> {
    let mut seen = Vec::new();
    let until = Instant::now() + Duration::from_secs(10);
    while Instant::now() < until
        && let Some(e) = watch.next(Duration::from_secs(1)).await
    {
        seen.push(e.to_string());
    }
    seen
}

/// Whether `v` shows sandbox `id` stopped anywhere in it.
fn names_stopped(v: &serde_json::Value, id: &str) -> bool {
    match v {
        serde_json::Value::Object(o) => {
            (o.get("id").and_then(|i| i.as_str()) == Some(id)
                && o.get("state").and_then(|s| s.as_str()) == Some("stopped"))
                || o.values().any(|v| names_stopped(v, id))
        }
        serde_json::Value::Array(a) => a.iter().any(|v| names_stopped(v, id)),
        _ => false,
    }
}

async fn as_lan(w: &common::fake::World, who: &str, r: Request) -> Response {
    common::ws::request_as(w.d.lan_addr(), who, r).await
}

/// alice and bob both have the app open. Whatever alice's sandbox goes
/// through, bob's live stream (lists and usage) never names it, nor does
/// his bell; alice's does. A person taken off the list sees nothing more:
/// the stream they opened before ends.
#[tokio::test]
async fn a_persons_live_stream_never_names_another_persons_sandbox() {
    let w = common::fake::World::start_activated_with(vec![(
        "DINE_SANDBOX_MEMORY".into(),
        "256M".into(),
    )]);
    w.d.list_owner("alice@example.com");
    assert!(matches!(
        as_lan(&w, ALICE, Request::Me).await,
        Response::Me { .. }
    ));
    let r = as_lan(
        &w,
        ALICE,
        Request::ProfileUpdate {
            change: ProfileChange::SetUser {
                email: BOB.into(),
                role: Role::Member,
            },
        },
    )
    .await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    let bobs = match as_lan(&w, BOB, new_sandbox()).await {
        Response::Created { agent, .. } => agent,
        other => panic!("{other:?}"),
    };
    let mut alice = common::ws::WebWatch::open(w.d.lan_addr(), ALICE, true).await;
    let mut bob = common::ws::WebWatch::open(w.d.lan_addr(), BOB, true).await;

    let a = match as_lan(&w, ALICE, new_sandbox()).await {
        Response::Created { agent, .. } => agent,
        other => panic!("{other:?}"),
    };
    w.wait_running(&a).await;
    let ws = a.workspace.clone();
    for r in [
        Request::Screen {
            agent: a.clone(),
            lines: 10,
        },
        Request::StopAgent { agent: a.clone() },
        Request::Stop {
            workspace: ws.clone(),
        },
        Request::Start {
            workspace: ws.clone(),
        },
        Request::Pause {
            workspace: ws.clone(),
        },
        Request::Remove {
            workspace: ws.clone(),
            force: false,
        },
    ] {
        // Some are refused in some states; only what reaches bob counts.
        let _ = as_lan(&w, ALICE, r).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    let id = ws.to_string();
    let theirs = drain(&mut alice).await;
    assert!(
        theirs.iter().any(|e| e.contains(&id)),
        "alice never saw her own"
    );
    let his = drain(&mut bob).await;
    assert!(!his.is_empty(), "bob's stream sent nothing at all");
    for e in &his {
        assert!(!e.contains(&id), "bob was sent alice's sandbox: {e}");
    }
    match as_lan(&w, BOB, Request::Inbox).await {
        Response::Inbox { items } => {
            let all = serde_json::to_string(&items).unwrap();
            assert!(
                !all.contains(&id),
                "bob's bell names alice's sandbox: {all}"
            );
        }
        other => panic!("{other:?}"),
    }

    // bob leaves the list: his open stream shows him nothing more.
    let r = as_lan(
        &w,
        ALICE,
        Request::ProfileUpdate {
            change: ProfileChange::RemoveUser { email: BOB.into() },
        },
    )
    .await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    let _ = as_lan(&w, ALICE, new_sandbox()).await;
    // A change only made after he left: the machine's owner stops his
    // sandbox. What his stream had on its way from before may still come;
    // this never may. Before, any event naming his sandbox failed the
    // test, though a usage sample taken just before the removal could
    // arrive after it.
    let r =
        w.d.request(Request::Stop {
            workspace: bobs.workspace.clone(),
        })
        .await;
    assert_eq!(r, Response::Ok);
    let after = drain(&mut bob).await;
    let mine = bobs.workspace.to_string();
    for e in &after {
        assert!(
            !names_stopped(&serde_json::from_str(e).unwrap(), &mine),
            "a person off the list still sees: {e}"
        );
    }
    assert!(
        bob.ended(Duration::from_secs(10)).await,
        "bob's stream stays open"
    );
}

/// What the watchdog finds wrong with alice's sandbox reaches alice's live
/// usage, never bob's: its lines name the sandbox.
#[tokio::test]
async fn the_watchdog_tells_only_the_sandboxs_owner_what_is_wrong_with_it() {
    let w = common::fake::World::start_activated_with(vec![
        ("DINE_SANDBOX_MEMORY".into(), "256M".into()),
        // Every pass finds each sandbox's check too slow.
        ("DINE_WATCHDOG_MS".into(), "500".into()),
        ("DINE_WATCHDOG_SANDBOX_MS".into(), "1".into()),
    ]);
    w.d.list_owner("alice@example.com");
    assert!(matches!(
        as_lan(&w, ALICE, Request::Me).await,
        Response::Me { .. }
    ));
    let r = as_lan(
        &w,
        ALICE,
        Request::ProfileUpdate {
            change: ProfileChange::SetUser {
                email: BOB.into(),
                role: Role::Member,
            },
        },
    )
    .await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    let a = match as_lan(&w, ALICE, new_sandbox()).await {
        Response::Created { agent, .. } => agent,
        other => panic!("{other:?}"),
    };
    w.wait_running(&a).await;
    let mut alice = common::ws::WebWatch::open(w.d.lan_addr(), ALICE, true).await;
    let mut bob = common::ws::WebWatch::open(w.d.lan_addr(), BOB, true).await;
    let id = a.workspace.to_string();
    let problem = |e: &serde_json::Value| {
        e["usage"]["watchdog"]["problems"]
            .as_array()
            .is_some_and(|p| {
                p.iter()
                    .any(|l| l.as_str().is_some_and(|l| l.contains(&id)))
            })
    };
    let until = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(e) = alice.next(Duration::from_millis(500)).await
            && problem(&e)
        {
            break;
        }
        assert!(
            Instant::now() < until,
            "alice was never told\n{}",
            w.d.log()
        );
    }
    for e in drain(&mut bob).await {
        assert!(!e.contains(&id), "bob was sent alice's sandbox: {e}");
    }
}

fn paused_schedule(id: &str, machine: &str) -> dine_proto::schedule::Schedule {
    use dine_proto::schedule::*;
    Schedule {
        id: id.into(),
        name: "Nightly".into(),
        machine: machine.into(),
        target: Target {
            repos: vec![],
            harness: Harness::Claude,
            prompt: "check".into(),
            credentials: Some(vec![]),
            machine: None,
            size: None,
            keep: Keep::All,
            network: None,
            agent_def: None,
            delegate: 0,
            browser_profiles: vec![],
            bare: None,
            github: None,
        },
        when: When::Cron {
            expr: "0 3 * * *".into(),
        },
        tz: "UTC".into(),
        paused: true,
        idle_wait_secs: 3600,
        created_ms: 0,
        updated_ms: 0,
        deleted: false,
        owner: None,
        overlap: true,
        files: vec![],
        shared: vec![],
        lend_credentials: false,
        auto_nudge: false,
    }
}

/// Schedule ids and run ids `who` is shown.
async fn schedules_of(w: &common::fake::World, who: &str) -> (Vec<String>, Vec<String>) {
    match as_lan(w, who, Request::ScheduleList).await {
        Response::Schedules {
            schedules, runs, ..
        } => (
            schedules.into_iter().map(|s| s.id).collect(),
            runs.into_iter().map(|r| r.id).collect(),
        ),
        other => panic!("{other:?}"),
    }
}

/// Two people with the owner role are still two people: neither sees the
/// other's sandboxes, schedules or runs. Both see what was started from
/// the machine itself, which belongs to no one person.
#[tokio::test]
async fn two_owners_never_see_each_others_things() {
    const CAROL: &str = "carol@example.com";
    let w = common::fake::World::start_activated_with(vec![(
        "DINE_SANDBOX_MEMORY".into(),
        "256M".into(),
    )]);
    w.d.list_owner("alice@example.com");
    assert!(matches!(
        as_lan(&w, ALICE, Request::Me).await,
        Response::Me { .. }
    ));
    let r = as_lan(
        &w,
        ALICE,
        Request::ProfileUpdate {
            change: ProfileChange::SetUser {
                email: CAROL.into(),
                role: Role::Owner,
            },
        },
    )
    .await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    let a = match as_lan(&w, ALICE, new_sandbox()).await {
        Response::Created { agent, .. } => agent,
        other => panic!("{other:?}"),
    };
    let machines = w.d.request(new_sandbox()).await;
    let m = match machines {
        Response::Created { agent, .. } => agent,
        other => panic!("{other:?}"),
    };
    let ids = |r: Response| match r {
        Response::Workspaces { workspaces, .. } => workspaces
            .into_iter()
            .map(|w| w.id.to_string())
            .collect::<Vec<_>>(),
        other => panic!("{other:?}"),
    };
    let carols = ids(as_lan(&w, CAROL, Request::List).await);
    assert!(
        !carols.contains(&a.workspace.to_string()),
        "carol sees alice's"
    );
    assert!(
        carols.contains(&m.workspace.to_string()),
        "carol misses the machine's"
    );
    let alices = ids(as_lan(&w, ALICE, Request::List).await);
    assert!(alices.contains(&a.workspace.to_string()));
    assert!(alices.contains(&m.workspace.to_string()));
    assert!(matches!(
        as_lan(
            &w,
            CAROL,
            Request::Screen {
                agent: a.clone(),
                lines: 5
            }
        )
        .await,
        Response::Error { .. }
    ));

    // alice's schedule is hers; a run carol starts of her own is carol's.
    let me = w.d.machine().await.id;
    for (who, id) in [(ALICE, "alices"), (CAROL, "carols")] {
        let r = as_lan(
            &w,
            who,
            Request::ScheduleSave {
                schedule: Box::new(paused_schedule(id, &me)),
            },
        )
        .await;
        assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    }
    let r = as_lan(
        &w,
        CAROL,
        Request::ScheduleRunNow {
            id: "carols".into(),
        },
    )
    .await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    let (alice_s, alice_r) = schedules_of(&w, ALICE).await;
    let (carol_s, carol_r) = schedules_of(&w, CAROL).await;
    assert_eq!(alice_s, ["alices"]);
    assert_eq!(carol_s, ["carols"]);
    assert_eq!(carol_r.len(), 1, "carol's run is not listed for her");
    assert!(alice_r.is_empty(), "alice sees carol's run: {alice_r:?}");
}

/// A workflow lends only its owner's own credentials. alice naming bob's
/// in hers, lending them and sharing it with carol gives carol's run none
/// of bob's: the start is refused.
#[tokio::test]
async fn a_workflow_never_lends_someone_elses_credential() {
    const CAROL: &str = "carol@example.com";
    let w = common::fake::World::start_activated_with(vec![(
        "DINE_SANDBOX_MEMORY".into(),
        "256M".into(),
    )]);
    w.d.list_owner("alice@example.com");
    assert!(matches!(
        as_lan(&w, ALICE, Request::Me).await,
        Response::Me { .. }
    ));
    for who in [BOB, CAROL] {
        let r = as_lan(
            &w,
            ALICE,
            Request::ProfileUpdate {
                change: ProfileChange::SetUser {
                    email: who.into(),
                    role: Role::Member,
                },
            },
        )
        .await;
        assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    }
    let r = as_lan(
        &w,
        BOB,
        Request::CredAdd {
            name: "github".into(),
            env: "GH_TOKEN".into(),
            hosts: vec!["api.github.com".into()],
            value: Some("bob-gh-token".into()),
            headers: vec!["Authorization".into()],
        },
    )
    .await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    let bobs = format!("{}github", dine::scope::tag(BOB));
    let def = dine_proto::agents::AgentDef {
        id: "digest".into(),
        name: "Digest".into(),
        credentials: vec![bobs.clone()],
        setup: None,
        builtin: false,
        lend_credentials: true,
        shared: vec![dine_proto::share::With {
            who: CAROL.into(),
            edit: false,
        }],
        ..dine_proto::agents::inbox_triage()
    };
    let r = as_lan(&w, ALICE, Request::AgentDefSave { def: Box::new(def) }).await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    let r = as_lan(
        &w,
        CAROL,
        Request::AgentDefStart {
            id: "digest".into(),
            prompt: None,
            files: vec![],
        },
    )
    .await;
    if let Response::Created { agent, .. } = &r {
        let (ws, _) = w.d.agent(agent).await;
        panic!("carol's run holds {:?}", ws.policy.credentials);
    }
    assert!(
        matches!(&r, Response::Error { message } if message.contains(&bobs)),
        "{r:?}"
    );
}

/// A person taken off the list has nothing more started as them: their
/// schedule's next run fails instead of starting a sandbox.
#[tokio::test]
async fn a_removed_persons_schedule_starts_nothing_as_them() {
    let w = common::fake::World::start_activated_with(vec![(
        "DINE_SANDBOX_MEMORY".into(),
        "256M".into(),
    )]);
    w.d.list_owner("alice@example.com");
    assert!(matches!(
        as_lan(&w, ALICE, Request::Me).await,
        Response::Me { .. }
    ));
    let r = as_lan(
        &w,
        ALICE,
        Request::ProfileUpdate {
            change: ProfileChange::SetUser {
                email: BOB.into(),
                role: Role::Member,
            },
        },
    )
    .await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    let me = w.d.machine().await.id;
    let mut s = paused_schedule("bobs", &me);
    s.paused = false;
    let soon = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3;
    s.when = dine_proto::schedule::When::At { at: soon };
    let r = as_lan(
        &w,
        BOB,
        Request::ScheduleSave {
            schedule: Box::new(s),
        },
    )
    .await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    let r = as_lan(
        &w,
        ALICE,
        Request::ProfileUpdate {
            change: ProfileChange::RemoveUser { email: BOB.into() },
        },
    )
    .await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    let until = Instant::now() + Duration::from_secs(20);
    while Instant::now() < until {
        let all = w.d.workspaces().await;
        assert!(all.is_empty(), "a sandbox started as bob: {all:?}");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// Two emails whose credential prefixes (`scope::tag`) are the same.
fn same_tag() -> (String, String) {
    let mut seen = std::collections::HashMap::new();
    for i in 0u64.. {
        let email = format!("u{i}@example.com");
        if let Some(other) = seen.insert(dine::scope::tag(&email), email.clone()) {
            return (other, email);
        }
    }
    unreachable!()
}

/// A person's credentials are told apart by a short prefix of their
/// email's hash, so a second person with the same prefix would see and
/// use the first's: the owner cannot add them.
#[tokio::test]
async fn nobody_is_added_whose_credential_prefix_is_someone_elses() {
    let (first, second) = same_tag();
    let w = common::fake::World::start_activated();
    w.d.list_owner("alice@example.com");
    assert!(matches!(
        as_lan(&w, ALICE, Request::Me).await,
        Response::Me { .. }
    ));
    let add = |email: String| Request::ProfileUpdate {
        change: ProfileChange::SetUser {
            email,
            role: Role::Member,
        },
    };
    let r = as_lan(&w, ALICE, add(first)).await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    let r = as_lan(&w, ALICE, add(second.clone())).await;
    assert!(
        matches!(&r, Response::Error { message } if message.contains(&second)),
        "{r:?}"
    );
}

/// A person taken off the list loses the terminal and the live list they
/// had open: both streams end.
#[tokio::test]
async fn a_removed_persons_open_terminal_and_live_list_end() {
    let w = common::fake::World::start_activated_with(vec![(
        "DINE_SANDBOX_MEMORY".into(),
        "256M".into(),
    )]);
    w.d.list_owner("alice@example.com");
    assert!(matches!(
        as_lan(&w, ALICE, Request::Me).await,
        Response::Me { .. }
    ));
    let r = as_lan(
        &w,
        ALICE,
        Request::ProfileUpdate {
            change: ProfileChange::SetUser {
                email: BOB.into(),
                role: Role::Member,
            },
        },
    )
    .await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    let b = match as_lan(&w, BOB, new_sandbox()).await {
        Response::Created { agent, .. } => agent,
        other => panic!("{other:?}"),
    };
    w.wait_running(&b).await;
    let mut term = common::ws::WebTerm::attach_as(w.d.lan_addr(), Some(BOB), &b)
        .await
        .unwrap();
    let mut watch = common::ws::WebWatch::open(w.d.lan_addr(), BOB, false).await;
    drain(&mut watch).await;
    let r = as_lan(
        &w,
        ALICE,
        Request::ProfileUpdate {
            change: ProfileChange::RemoveUser { email: BOB.into() },
        },
    )
    .await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    term.ended(Duration::from_secs(10)).await;
    assert!(
        watch.ended(Duration::from_secs(10)).await,
        "bob's live list stays open"
    );
}

/// Whether `key`'s preview connection to `w` is served: a reply to a
/// tunnel request comes back, or the connection is refused.
async fn preview_served(w: &common::fake::World, key: &iroh::SecretKey, b: &AgentId) -> bool {
    let ep = dine::net::client_endpoint(key.clone()).await.unwrap();
    let me: iroh::PublicKey = w.d.machine().await.id.parse().unwrap();
    let mut addr = iroh::EndpointAddr::new(me);
    for p in common::udp_ports(w.d.pid()) {
        addr = addr.with_ip_addr(([127, 0, 0, 1], p).into());
    }
    let Ok(conn) = ep.connect(addr, dine::net::PREVIEW_ALPN).await else {
        return false;
    };
    let Ok(mut s) = dine::net::open_stream(&conn).await else {
        return false;
    };
    let req = Request::Tunnel {
        workspace: b.workspace.clone(),
        port: 8080,
    };
    if dine::wire::write_frame(&mut s, &req).await.is_err() {
        return false;
    }
    dine::wire::read_frame::<Response>(&mut s).await.is_ok()
}

/// A preview link a person made ends with their access: once taken off
/// the list, the preview key opens nothing more.
#[tokio::test]
async fn a_removed_persons_preview_link_opens_nothing() {
    let w = common::fake::World::start_activated_with(vec![(
        "DINE_SANDBOX_MEMORY".into(),
        "256M".into(),
    )]);
    w.d.list_owner("alice@example.com");
    assert!(matches!(
        as_lan(&w, ALICE, Request::Me).await,
        Response::Me { .. }
    ));
    let r = as_lan(
        &w,
        ALICE,
        Request::ProfileUpdate {
            change: ProfileChange::SetUser {
                email: BOB.into(),
                role: Role::Member,
            },
        },
    )
    .await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    let b = match as_lan(&w, BOB, new_sandbox()).await {
        Response::Created { agent, .. } => agent,
        other => panic!("{other:?}"),
    };
    w.wait_running(&b).await;
    let key = iroh::SecretKey::generate();
    let r = as_lan(
        &w,
        BOB,
        Request::GrantPreview {
            workspace: b.workspace.clone(),
            port: 8080,
            key: key.public().to_string(),
            ttl_secs: None,
        },
    )
    .await;
    assert!(matches!(r, Response::Granted { .. }), "{r:?}");
    assert!(preview_served(&w, &key, &b).await, "the link never worked");
    let r = as_lan(
        &w,
        ALICE,
        Request::ProfileUpdate {
            change: ProfileChange::RemoveUser { email: BOB.into() },
        },
    )
    .await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    assert!(
        !preview_served(&w, &key, &b).await,
        "bob's link still opens"
    );
}

/// Stores a Claude sign-in as `name`.
fn cred_add(name: &str, value: &str) -> Request {
    Request::CredAdd {
        name: name.into(),
        env: "CLAUDE_CODE_OAUTH_TOKEN".into(),
        hosts: vec!["api.anthropic.com".into()],
        value: Some(value.into()),
        headers: vec!["Authorization".into()],
    }
}

/// `new_sandbox` with `chosen` credentials (None: the defaults).
fn new_with(chosen: Option<Vec<String>>) -> Request {
    match new_sandbox() {
        Request::New {
            bare,
            projects,
            agent,
            files,
            network,
            delegate,
            browser_profiles,
            tune,
            ..
        } => Request::New {
            bare,
            projects,
            agent,
            credentials: chosen,
            files,
            network,
            delegate,
            browser_profiles,
            tune,
        },
        _ => unreachable!(),
    }
}

/// alice owns the fleet, bob is a member. Each stored a Claude sign-in
/// named `claude`, on by default: bob's in the app, the owner's at the
/// machine. Returns the world and bob's vault name.
async fn two_claude_tokens() -> (common::fake::World, String) {
    let w = common::fake::World::start_activated_with(vec![(
        "DINE_SANDBOX_MEMORY".into(),
        "256M".into(),
    )]);
    w.d.list_owner("alice@example.com");
    assert!(matches!(
        as_lan(&w, ALICE, Request::Me).await,
        Response::Me { .. }
    ));
    let r = as_lan(
        &w,
        ALICE,
        Request::ProfileUpdate {
            change: ProfileChange::SetUser {
                email: BOB.into(),
                role: Role::Member,
            },
        },
    )
    .await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    let r = as_lan(&w, BOB, cred_add("claude", "sk-ant-oat01-bob-placeholder")).await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    let r =
        w.d.request(cred_add("claude", "sk-ant-oat01-owner-placeholder"))
            .await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    let bobs = format!("{}claude", dine::scope::tag(BOB));
    // Both on by default, as each person set their own.
    let on = |name: &str| Request::CredDefault {
        name: name.into(),
        on: true,
    };
    let r = as_lan(&w, BOB, on(&bobs)).await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    let r = w.d.request(on("claude")).await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    (w, bobs)
}

/// bob, a member, stored his own Claude sign-in, on by default. The owner
/// at the machine stored hers under the same name and variable. A new
/// Claude agent the owner starts at the machine without choosing gets only
/// hers, with no note naming another account; naming bob's is refused,
/// as is checking or overwriting it.
#[tokio::test]
async fn the_owner_at_the_machine_never_gets_a_members_credential() {
    let (w, bobs) = two_claude_tokens().await;
    match w.d.request(new_with(None)).await {
        Response::Created { agent, notes } => {
            let (ws, _) = w.d.agent(&agent).await;
            assert_eq!(
                ws.policy.credentials,
                vec!["claude".to_owned()],
                "{notes:?} {:?}",
                w.d.request(Request::CredList).await
            );
            assert!(notes.is_empty(), "{notes:?}");
        }
        other => panic!("{other:?}"),
    }
    let r = w.d.request(new_with(Some(vec![bobs.clone()]))).await;
    assert!(
        matches!(&r, Response::Error { message } if message.contains("no credential named")),
        "the owner at the machine was granted bob's: {r:?}"
    );
    // Nor may the owner at the machine store, check or change his.
    let r = w.d.request(Request::CredCheck { name: bobs.clone() }).await;
    assert!(matches!(r, Response::Error { .. }), "{r:?}");
    let r =
        w.d.request(cred_add(&bobs, "sk-ant-oat01-overwrite-placeholder"))
            .await;
    assert!(matches!(r, Response::Error { .. }), "{r:?}");
}

/// A sandbox the owner started before credentials were scoped may hold
/// bob's token. A grant is a person's decision: dined never takes it back
/// on its own (docs/design/grants.md). At its next start it keeps the
/// grant, and the owners get one notice naming the sandbox and credential.
#[tokio::test]
async fn a_grant_believed_wrong_is_kept_and_the_owners_are_told() {
    let (mut w, bobs) = two_claude_tokens().await;
    let agent = match w.d.request(new_with(Some(vec!["claude".into()]))).await {
        Response::Created { agent, .. } => agent,
        other => panic!("{other:?}"),
    };
    w.wait_running(&agent).await;
    let held = bobs.clone();
    w.d.crash_and_restart_with(move |ws| {
        ws["policy"]["credentials"]
            .as_array_mut()
            .unwrap()
            .push(held.clone().into());
    });
    let both = vec!["claude".to_owned(), bobs.clone()];
    told(&w, &agent.workspace.to_string(), &bobs).await;
    // Kept, also after the notice and another restart.
    w.d.restart();
    let until = Instant::now() + Duration::from_secs(5);
    while Instant::now() < until {
        let (ws, _) = w.d.agent(&agent).await;
        assert_eq!(ws.policy.credentials, both, "{}", w.d.log());
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let n = inbox(&w, ALICE)
        .await
        .into_iter()
        .filter(|i| i.notice.text.contains(&bobs))
        .count();
    assert_eq!(n, 1, "one notice per grant and reason");
}

/// alice's bell on `w`.
async fn inbox(w: &common::fake::World, who: &str) -> Vec<dine_proto::notify::InboxItem> {
    match as_lan(w, who, Request::Inbox).await {
        Response::Inbox { items } => items,
        other => panic!("{other:?}"),
    }
}

/// Waits until alice's bell names sandbox `ws` and credential `cred`.
async fn told(w: &common::fake::World, ws: &str, cred: &str) {
    let until = Instant::now() + Duration::from_secs(30);
    loop {
        let items = inbox(w, ALICE).await;
        if items
            .iter()
            .any(|i| i.notice.text.contains(ws) && i.notice.text.contains(cred))
        {
            return;
        }
        assert!(Instant::now() < until, "{items:?}\n{}", w.d.log());
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// The owner at the machine never sees bob's credentials while bob is on
/// the list. Once bob is taken off it, they are nobody's: the owner sees
/// them and can delete them, and still cannot grant them.
#[tokio::test]
async fn a_removed_members_credentials_can_be_deleted_by_the_owner() {
    let (w, bobs) = two_claude_tokens().await;
    let listed = |r: Response| match r {
        Response::Credentials { credentials } => {
            credentials.into_iter().map(|c| c.id).collect::<Vec<_>>()
        }
        other => panic!("{other:?}"),
    };
    assert_eq!(listed(w.d.request(Request::CredList).await), ["claude"]);
    let remove = || Request::CredRemove { name: bobs.clone() };
    let r = w.d.request(remove()).await;
    assert!(matches!(r, Response::Error { .. }), "{r:?}");
    let r = as_lan(
        &w,
        ALICE,
        Request::ProfileUpdate {
            change: ProfileChange::RemoveUser { email: BOB.into() },
        },
    )
    .await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    assert!(listed(w.d.request(Request::CredList).await).contains(&bobs));
    let r = w.d.request(new_with(Some(vec![bobs.clone()]))).await;
    assert!(matches!(r, Response::Error { .. }), "granted: {r:?}");
    let r = w.d.request(remove()).await;
    assert!(matches!(r, Response::Ok), "{r:?}");
    assert_eq!(listed(w.d.request(Request::CredList).await), ["claude"]);
}

/// Only a credential's own person replaces its value: bob his own, never
/// the machine's of the same name, and the owner at the machine never his.
#[tokio::test]
async fn only_a_credentials_own_person_replaces_its_value() {
    let (w, bobs) = two_claude_tokens().await;
    let set = |name: &str, value: &str| Request::CredSetValue {
        name: name.into(),
        value: dine_proto::control::Secret(value.into()),
    };
    let r = as_lan(&w, BOB, set("claude", "sk-ant-oat01-bob-over-owner")).await;
    assert!(
        matches!(&r, Response::Error { message } if message.contains("no credential named")),
        "{r:?}"
    );
    let r = w.d.request(set(&bobs, "sk-ant-oat01-owner-over-bob")).await;
    assert!(
        matches!(&r, Response::Error { message } if message.contains("no credential named")),
        "{r:?}"
    );
    let r = as_lan(&w, BOB, set(&bobs, "sk-ant-oat01-bob-new-placeholder")).await;
    assert_eq!(r, Response::Ok);
    let vault = dine::vault::Vault::on(common::state_db(&w.d.home));
    let value = |n: &str| {
        vault
            .list()
            .unwrap()
            .into_iter()
            .find(|c| c.name == n)
            .unwrap()
            .value
    };
    assert_eq!(value(&bobs), "sk-ant-oat01-bob-new-placeholder");
    assert_eq!(value("claude"), "sk-ant-oat01-owner-placeholder");
}

/// The machine itself never acts for the fleet's one owner person: its
/// own CLI, and the schedules and delegated agents that run as it (which
/// others can save or start), see only the machine's credentials. alice,
/// the owner, may give her own to a sandbox no one person owns, as her
/// devices may (tests/control_plane.rs), and it stays lent when a second
/// owner means nobody's devices act for her: the owners are told.
#[tokio::test]
async fn the_machine_never_uses_the_owners_own_credentials_but_she_may_lend_them() {
    let w = common::fake::World::start_activated_with(vec![(
        "DINE_SANDBOX_MEMORY".into(),
        "256M".into(),
    )]);
    w.d.list_owner("alice@example.com");
    assert!(matches!(
        as_lan(&w, ALICE, Request::Me).await,
        Response::Me { .. }
    ));
    let r = as_lan(
        &w,
        ALICE,
        Request::ProfileUpdate {
            change: ProfileChange::SetUser {
                email: BOB.into(),
                role: Role::Member,
            },
        },
    )
    .await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    for who in [ALICE, BOB] {
        let r = as_lan(
            &w,
            who,
            Request::CredAdd {
                name: "google".into(),
                env: "GOOGLE_WORKSPACE_CLI_TOKEN".into(),
                hosts: vec!["www.googleapis.com".into()],
                value: Some(format!("{who}-token")),
                headers: vec!["Authorization".into()],
            },
        )
        .await;
        assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    }
    let alices = format!("{}google", dine::scope::tag(ALICE));
    let bobs = format!("{}google", dine::scope::tag(BOB));

    // The machine's CLI lists neither, and starts with neither.
    let ids = match w.d.request(Request::CredList).await {
        Response::Credentials { credentials } => {
            credentials.into_iter().map(|c| c.id).collect::<Vec<_>>()
        }
        r => panic!("{r:?}"),
    };
    assert!(!ids.contains(&alices) && !ids.contains(&bobs), "{ids:?}");
    let with = |c: &str| {
        let mut req = new_sandbox();
        if let Request::New { credentials, .. } = &mut req {
            *credentials = Some(vec![c.to_owned()]);
        }
        req
    };
    for c in [&alices, &bobs] {
        let r = w.d.request(with(c)).await;
        assert!(
            matches!(&r, Response::Error { message } if message.contains("no credential named")),
            "{r:?}"
        );
    }

    // alice lends her own to a sandbox the CLI started.
    let agent = match w.d.request(new_sandbox()).await {
        Response::Created { agent, .. } => agent,
        r => panic!("{r:?}"),
    };
    let r = as_lan(
        &w,
        ALICE,
        Request::UpdatePolicy {
            workspace: agent.workspace.clone(),
            change: dine_proto::PolicyChange::Grant {
                credential: alices.clone(),
            },
        },
    )
    .await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    let until = Instant::now() + Duration::from_secs(30);
    loop {
        let (ws, _) = w.d.agent(&agent).await;
        if ws.policy.credentials.contains(&alices) {
            break;
        }
        assert!(Instant::now() < until, "{:?}", ws.policy.credentials);
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    // With a second owner devices act for neither, so dined would not
    // let alice lend it now. Her grant stays hers; the owners are told.
    let r = as_lan(
        &w,
        ALICE,
        Request::ProfileUpdate {
            change: ProfileChange::SetUser {
                email: BOB.into(),
                role: Role::Owner,
            },
        },
    )
    .await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    told(&w, &agent.workspace.to_string(), &alices).await;
    let (ws, _) = w.d.agent(&agent).await;
    assert!(
        ws.policy.credentials.contains(&alices),
        "{:?}",
        ws.policy.credentials
    );
}
