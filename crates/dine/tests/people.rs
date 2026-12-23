//! Each person's own: what one signed-in person keeps (their agent
//! profile, workflows, schedules) is theirs alone unless they share it,
//! and the API never hands another person any of it.
//!
//! alice signs in first and so is the owner; bob is a member, carol a
//! viewer. Every request goes through the sign-in proxy's port as the
//! person it names, as the app sends it.

use crate::common;
use common::fake::World;
use dine_proto::profile::{FileRef, Profile, ProfileChange, Role, ShareItem, Shared};
use dine_proto::{AgentId, AgentSpec, Harness, Request, Response};
use std::collections::BTreeMap;

const ALICE: &str = "alice@example.com";
const BOB: &str = "bob@example.com";
const CAROL: &str = "carol@example.com";

async fn as_(w: &World, who: &str, r: Request) -> Response {
    common::ws::request_as(w.d.lan_addr(), who, r).await
}

/// A fleet whose dined writes the real profile into sandboxes, with alice
/// the owner, bob a member and carol a viewer.
async fn people() -> World {
    let w = World::start_activated_with(vec![
        (
            "DINE_TEST_GUEST".into(),
            common::guest_bin().display().to_string(),
        ),
        ("DINE_SANDBOX_MEMORY".into(), "256M".into()),
    ]);
    w.d.list_owner("alice@example.com");
    // The first person the proxy names is the owner.
    assert!(matches!(
        as_(&w, ALICE, Request::Me).await,
        Response::Me { .. }
    ));
    for (email, role) in [(BOB, Role::Member), (CAROL, Role::Viewer)] {
        let r = as_(
            &w,
            ALICE,
            Request::ProfileUpdate {
                change: ProfileChange::SetUser {
                    email: email.into(),
                    role,
                },
            },
        )
        .await;
        assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    }
    w
}

fn put(files: &[(&str, &str)]) -> Request {
    Request::ProfileUpdate {
        change: ProfileChange::PutFiles {
            files: files
                .iter()
                .map(|(p, b)| (p.to_string(), b.to_string()))
                .collect(),
        },
    }
}

async fn profile(w: &World, who: &str) -> Profile {
    match as_(w, who, Request::ProfileGet).await {
        Response::Profile { profile, .. } => *profile,
        other => panic!("{other:?}"),
    }
}

fn ok(r: Response) -> Response {
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    r
}

fn refused(r: Response) {
    assert!(matches!(r, Response::Error { .. }), "not refused: {r:?}");
}

fn shas(files: &BTreeMap<String, FileRef>) -> BTreeMap<String, String> {
    files
        .iter()
        .map(|(p, f)| (p.clone(), f.sha256.clone()))
        .collect()
}

fn sha(body: &str) -> String {
    FileRef::of(body.as_bytes()).sha256
}

/// A new sandbox started by `who`, as the app starts one.
async fn start(w: &World, who: &str) -> AgentId {
    let r = as_(
        w,
        who,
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
        },
    )
    .await;
    match r {
        Response::Created { agent, .. } => agent,
        other => panic!("{other:?}\n{}", w.d.log()),
    }
}

/// The text at `path` under the sandbox's agent home, once dined wrote it.
async fn in_sandbox(w: &World, id: &AgentId, path: &str) -> Option<String> {
    let f = w.guest(id).join("home/dine").join(path);
    for _ in 0..100 {
        if let Ok(t) = std::fs::read_to_string(&f) {
            return Some(t);
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    None
}

#[tokio::test]
async fn each_person_has_their_own_agent_profile_and_sandboxes_get_only_theirs() {
    let w = people().await;
    ok(as_(
        &w,
        ALICE,
        put(&[
            (".claude/CLAUDE.md", "alice's rules"),
            (".claude/skills/deploy/SKILL.md", "alice's deploy skill"),
        ]),
    )
    .await);
    // bob starts with nothing of alice's, and keeps his own.
    let bob = profile(&w, BOB).await;
    assert!(bob.files.is_empty(), "{:?}", bob.files);
    ok(as_(&w, BOB, put(&[(".claude/CLAUDE.md", "bob's rules")])).await);
    ok(as_(
        &w,
        BOB,
        Request::ProfileUpdate {
            change: ProfileChange::Learn { on: true },
        },
    )
    .await);
    let bob = profile(&w, BOB).await;
    assert_eq!(
        shas(&bob.files),
        BTreeMap::from([(".claude/CLAUDE.md".to_owned(), sha("bob's rules"))])
    );
    assert!(bob.learn);
    // alice's is as she left it, at the machine too.
    for p in [profile(&w, ALICE).await, {
        match w.d.request(Request::ProfileGet).await {
            Response::Profile { profile, .. } => *profile,
            other => panic!("{other:?}"),
        }
    }] {
        assert_eq!(p.files[".claude/CLAUDE.md"].sha256, sha("alice's rules"));
        assert!(p.files.contains_key(".claude/skills/deploy/SKILL.md"));
        assert!(!p.learn);
    }
    // Nobody reads another person's file by its hash, not even a viewer.
    for who in [BOB, CAROL] {
        refused(
            as_(
                &w,
                who,
                Request::ProfileBlob {
                    sha256: sha("alice's rules"),
                    offset: 0,
                },
            )
            .await,
        );
    }
    refused(
        as_(
            &w,
            ALICE,
            Request::ProfileBlob {
                sha256: sha("bob's rules"),
                offset: 0,
            },
        )
        .await,
    );
    // A viewer changes nothing, theirs or anyone's.
    refused(as_(&w, CAROL, put(&[(".claude/CLAUDE.md", "carol")])).await);

    // Each sandbox gets its starter's.
    let a = start(&w, ALICE).await;
    let b = start(&w, BOB).await;
    assert_eq!(
        in_sandbox(&w, &a, ".claude/CLAUDE.md").await.as_deref(),
        Some("alice's rules")
    );
    assert_eq!(
        in_sandbox(&w, &b, ".claude/CLAUDE.md").await.as_deref(),
        Some("bob's rules")
    );
    assert_eq!(
        in_sandbox(&w, &b, ".claude/skills/deploy/SKILL.md").await,
        None
    );
}

#[tokio::test]
async fn a_shared_skill_is_read_only_for_whom_it_is_shared_with_until_unshared() {
    let w = people().await;
    ok(as_(
        &w,
        ALICE,
        put(&[
            (".claude/CLAUDE.md", "alice's rules"),
            (".claude/skills/deploy/SKILL.md", "alice's deploy skill"),
            (".claude/skills/secret/SKILL.md", "not for bob"),
        ]),
    )
    .await);
    let share = |with: Vec<String>, edit: bool| Request::ProfileUpdate {
        change: ProfileChange::Share {
            item: ShareItem::Skill {
                name: "deploy".into(),
            },
            with,
            edit,
        },
    };
    // Only the skill's owner shares it.
    refused(as_(&w, BOB, share(vec![BOB.into()], false)).await);
    ok(as_(&w, ALICE, share(vec![BOB.into()], false)).await);

    let bob = profile(&w, BOB).await;
    assert!(bob.files.is_empty(), "shared files are not his own");
    let s: &Shared = bob
        .shared_with_me
        .iter()
        .find(|s| {
            s.item
                == ShareItem::Skill {
                    name: "deploy".into(),
                }
        })
        .unwrap_or_else(|| panic!("{:?}", bob.shared_with_me));
    assert_eq!(s.owner, ALICE);
    assert!(!s.edit);
    assert_eq!(
        shas(&s.files),
        BTreeMap::from([(
            ".claude/skills/deploy/SKILL.md".to_owned(),
            sha("alice's deploy skill")
        )])
    );
    // He reads it, and nothing else of hers.
    ok(as_(
        &w,
        BOB,
        Request::ProfileBlob {
            sha256: sha("alice's deploy skill"),
            offset: 0,
        },
    )
    .await);
    refused(
        as_(
            &w,
            BOB,
            Request::ProfileBlob {
                sha256: sha("not for bob"),
                offset: 0,
            },
        )
        .await,
    );
    // carol was not named.
    assert!(profile(&w, CAROL).await.shared_with_me.is_empty());
    // Read-only: he cannot change it.
    refused(
        as_(
            &w,
            BOB,
            Request::ProfileUpdate {
                change: ProfileChange::InShared {
                    owner: ALICE.into(),
                    inner: Box::new(ProfileChange::PutFiles {
                        files: BTreeMap::from([(
                            ".claude/skills/deploy/SKILL.md".into(),
                            "bob's version".into(),
                        )]),
                    }),
                },
            },
        )
        .await,
    );
    // His sandbox has it, beside his own.
    let b = start(&w, BOB).await;
    assert_eq!(
        in_sandbox(&w, &b, ".claude/skills/deploy/SKILL.md")
            .await
            .as_deref(),
        Some("alice's deploy skill")
    );
    assert_eq!(in_sandbox(&w, &b, ".claude/CLAUDE.md").await, None);

    // Shared to edit, he may change it, and it changes for alice.
    ok(as_(&w, ALICE, share(vec![BOB.into()], true)).await);
    ok(as_(
        &w,
        BOB,
        Request::ProfileUpdate {
            change: ProfileChange::InShared {
                owner: ALICE.into(),
                inner: Box::new(ProfileChange::PutFiles {
                    files: BTreeMap::from([(
                        ".claude/skills/deploy/SKILL.md".into(),
                        "bob's version".into(),
                    )]),
                }),
            },
        },
    )
    .await);
    assert_eq!(
        profile(&w, ALICE).await.files[".claude/skills/deploy/SKILL.md"].sha256,
        sha("bob's version")
    );
    // Even shared to edit, only that skill: not her CLAUDE.md.
    refused(
        as_(
            &w,
            BOB,
            Request::ProfileUpdate {
                change: ProfileChange::InShared {
                    owner: ALICE.into(),
                    inner: Box::new(ProfileChange::PutFiles {
                        files: BTreeMap::from([(".claude/CLAUDE.md".into(), "x".into())]),
                    }),
                },
            },
        )
        .await,
    );

    // Unshared, it is gone for him.
    ok(as_(
        &w,
        ALICE,
        Request::ProfileUpdate {
            change: ProfileChange::Unshare {
                item: ShareItem::Skill {
                    name: "deploy".into(),
                },
            },
        },
    )
    .await);
    assert!(profile(&w, BOB).await.shared_with_me.is_empty());

    // The whole profile, with everyone.
    ok(as_(
        &w,
        ALICE,
        Request::ProfileUpdate {
            change: ProfileChange::Share {
                item: ShareItem::Profile,
                with: vec!["*".into()],
                edit: false,
            },
        },
    )
    .await);
    let carol = profile(&w, CAROL).await;
    assert_eq!(carol.shared_with_me.len(), 1);
    assert!(
        carol.shared_with_me[0]
            .files
            .contains_key(".claude/CLAUDE.md")
    );
}

fn add_credential(name: &str, value: &str) -> Request {
    Request::CredAdd {
        name: name.into(),
        env: "GH_TOKEN".into(),
        hosts: vec!["api.github.com".into()],
        value: Some(value.into()),
        headers: vec!["Authorization".into()],
    }
}

/// alice's `github`, as the machine keeps it: under her own prefix.
fn alices_github() -> String {
    format!("{}github", dine::scope::tag(ALICE))
}

/// alice's workflow, granted her `github`.
fn digest() -> dine_proto::agents::AgentDef {
    dine_proto::agents::AgentDef {
        id: "digest".into(),
        name: "Digest".into(),
        credentials: vec![alices_github()],
        setup: None,
        builtin: false,
        ..dine_proto::agents::inbox_triage()
    }
}

async fn defs(w: &World, who: &str) -> (Vec<String>, Vec<dine_proto::schedule::Run>) {
    match as_(w, who, Request::AgentDefList).await {
        Response::AgentDefs { defs, runs, .. } => (
            defs.into_iter()
                .filter(|d| !d.builtin)
                .map(|d| d.id)
                .collect(),
            runs,
        ),
        other => panic!("{other:?}"),
    }
}

fn start_def(id: &str) -> Request {
    Request::AgentDefStart {
        id: id.into(),
        prompt: None,
        files: vec![],
    }
}

/// The credentials the sandbox of `agent` was granted.
async fn granted(w: &World, agent: &AgentId) -> Vec<String> {
    let (ws, _) = w.d.agent(agent).await;
    ws.policy.credentials.clone()
}

fn shared_with(who: &str, edit: bool) -> Vec<dine_proto::share::With> {
    vec![dine_proto::share::With {
        who: who.into(),
        edit,
    }]
}

#[tokio::test]
async fn a_workflow_is_its_owners_until_shared_and_runs_with_the_runners_own_credentials() {
    let w = people().await;
    ok(as_(&w, ALICE, add_credential("github", "alice-gh-token")).await);
    ok(as_(
        &w,
        ALICE,
        Request::AgentDefSave {
            def: Box::new(digest()),
        },
    )
    .await);
    // The owner at the machine is alice's fleet owner: it sees it.
    assert_eq!(defs(&w, ALICE).await.0, ["digest"]);
    // Nobody else lists, runs, changes or removes it.
    for who in [BOB, CAROL] {
        assert!(defs(&w, who).await.0.is_empty(), "{who} sees it");
        refused(as_(&w, who, start_def("digest")).await);
    }
    let mut theirs = digest();
    theirs.prompt = "bob's prompt".into();
    refused(
        as_(
            &w,
            BOB,
            Request::AgentDefSave {
                def: Box::new(theirs.clone()),
            },
        )
        .await,
    );
    refused(
        as_(
            &w,
            BOB,
            Request::AgentDefRemove {
                id: "digest".into(),
            },
        )
        .await,
    );

    // Shared with bob to run: he lists and runs it, as himself.
    let mut d = digest();
    d.shared = shared_with(BOB, false);
    ok(as_(
        &w,
        ALICE,
        Request::AgentDefSave {
            def: Box::new(d.clone()),
        },
    )
    .await);
    assert_eq!(defs(&w, BOB).await.0, ["digest"]);
    assert!(defs(&w, CAROL).await.0.is_empty());
    // Without a github of his own, it does not borrow alice's.
    match as_(&w, BOB, start_def("digest")).await {
        Response::Error { message } => assert!(message.contains("github"), "{message}"),
        other => panic!("ran with someone else's credential: {other:?}"),
    }
    ok(as_(&w, BOB, add_credential("github", "bob-gh-token")).await);
    let run = match as_(&w, BOB, start_def("digest")).await {
        Response::Created { agent, .. } => agent,
        other => panic!("{other:?}\n{}", w.d.log()),
    };
    let mine = granted(&w, &run).await;
    assert_eq!(mine.len(), 1);
    assert_eq!(mine, [format!("{}github", dine::scope::tag(BOB))]);
    assert_eq!(w.d.agent(&run).await.1.started_by.as_deref(), Some(BOB));
    // His run is his: alice does not see it, he sees only his.
    assert_eq!(defs(&w, BOB).await.1.len(), 1);
    assert!(defs(&w, ALICE).await.1.is_empty());
    // Run-only: he cannot change it, nor share it on.
    refused(
        as_(
            &w,
            BOB,
            Request::AgentDefSave {
                def: Box::new(theirs.clone()),
            },
        )
        .await,
    );

    // alice lets runs use the workflow's own credentials.
    d.lend_credentials = true;
    ok(as_(
        &w,
        ALICE,
        Request::AgentDefSave {
            def: Box::new(d.clone()),
        },
    )
    .await);
    let lent = match as_(&w, BOB, start_def("digest")).await {
        Response::Created { agent, .. } => agent,
        other => panic!("{other:?}"),
    };
    assert_eq!(granted(&w, &lent).await, [alices_github()]);

    // Shared to edit, he changes it, and the sharing stays alice's to set.
    let mut d2 = digest();
    d2.shared = shared_with(BOB, true);
    ok(as_(&w, ALICE, Request::AgentDefSave { def: Box::new(d2) }).await);
    let mut edited = theirs.clone();
    edited.shared = shared_with("*", true);
    edited.lend_credentials = true;
    ok(as_(
        &w,
        BOB,
        Request::AgentDefSave {
            def: Box::new(edited),
        },
    )
    .await);
    match as_(&w, ALICE, Request::AgentDefList).await {
        Response::AgentDefs { defs, .. } => {
            let d = defs.iter().find(|d| d.id == "digest").unwrap();
            assert_eq!(d.prompt, "bob's prompt");
            assert_eq!(d.owner.as_deref(), Some(ALICE));
            assert_eq!(d.shared, shared_with(BOB, true));
            assert!(!d.lend_credentials);
        }
        other => panic!("{other:?}"),
    }
    assert!(defs(&w, CAROL).await.0.is_empty());
}

fn schedule(id: &str) -> dine_proto::schedule::Schedule {
    use dine_proto::schedule::*;
    Schedule {
        id: id.into(),
        name: "Nightly".into(),
        machine: String::new(),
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

async fn schedules(w: &World, who: &str) -> Vec<String> {
    match as_(w, who, Request::ScheduleList).await {
        Response::Schedules { schedules, .. } => schedules.into_iter().map(|s| s.id).collect(),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_schedule_is_its_owners_until_shared_to_run_or_edit() {
    let w = people().await;
    let me = w.d.machine().await.id;
    let mut s = schedule("nightly");
    s.machine = me;
    ok(as_(
        &w,
        ALICE,
        Request::ScheduleSave {
            schedule: Box::new(s.clone()),
        },
    )
    .await);
    assert_eq!(schedules(&w, ALICE).await, ["nightly"]);
    for who in [BOB, CAROL] {
        assert!(schedules(&w, who).await.is_empty(), "{who} sees it");
    }
    refused(
        as_(
            &w,
            BOB,
            Request::ScheduleRunNow {
                id: "nightly".into(),
            },
        )
        .await,
    );
    refused(
        as_(
            &w,
            BOB,
            Request::SchedulePause {
                id: "nightly".into(),
                paused: false,
            },
        )
        .await,
    );
    refused(
        as_(
            &w,
            BOB,
            Request::ScheduleDelete {
                id: "nightly".into(),
            },
        )
        .await,
    );
    refused(
        as_(
            &w,
            BOB,
            Request::ScheduleSave {
                schedule: Box::new(s.clone()),
            },
        )
        .await,
    );

    // To run: he runs it, and changes nothing.
    s.shared = shared_with(BOB, false);
    ok(as_(
        &w,
        ALICE,
        Request::ScheduleSave {
            schedule: Box::new(s.clone()),
        },
    )
    .await);
    assert_eq!(schedules(&w, BOB).await, ["nightly"]);
    ok(as_(
        &w,
        BOB,
        Request::ScheduleRunNow {
            id: "nightly".into(),
        },
    )
    .await);
    refused(
        as_(
            &w,
            BOB,
            Request::SchedulePause {
                id: "nightly".into(),
                paused: false,
            },
        )
        .await,
    );
    refused(
        as_(
            &w,
            BOB,
            Request::ScheduleDelete {
                id: "nightly".into(),
            },
        )
        .await,
    );
    // His run is his, and starts as him.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let run = loop {
        let r = match as_(&w, BOB, Request::ScheduleList).await {
            Response::Schedules { runs, .. } => runs,
            other => panic!("{other:?}"),
        };
        if let Some(a) = r.iter().find_map(|r| r.agent.clone()) {
            break a;
        }
        // A run that fails starts no agent: fail, never wait for good.
        assert!(
            std::time::Instant::now() < deadline,
            "no agent started: {r:?}\n{}",
            w.d.log()
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    };
    assert_eq!(w.d.agent(&run).await.1.started_by.as_deref(), Some(BOB));
    match as_(&w, ALICE, Request::ScheduleList).await {
        Response::Schedules { runs, .. } => assert!(runs.is_empty(), "{runs:?}"),
        other => panic!("{other:?}"),
    }
    // When his run ends, he is told, not alice. The run is listed with its
    // agent while its sandbox is still being made: it ends once it runs.
    w.wait_running(&run).await;
    std::fs::write(w.guest(&run).join(format!("run/sessions/{run}.exit")), "0").unwrap();
    let inbox = |who: &'static str| {
        let w = &w;
        async move {
            match as_(w, who, Request::Inbox).await {
                Response::Inbox { items } => items
                    .into_iter()
                    .filter(|i| i.notice.id.starts_with("run:"))
                    .count(),
                other => panic!("{other:?}"),
            }
        }
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while inbox(BOB).await == 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "bob was never told; alice has {}\n{}",
            inbox(ALICE).await,
            w.d.log()
        );
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    assert_eq!(inbox(ALICE).await, 0, "alice was told of bob's run");

    // To edit: he pauses it.
    s.shared = shared_with(BOB, true);
    ok(as_(
        &w,
        ALICE,
        Request::ScheduleSave {
            schedule: Box::new(s),
        },
    )
    .await);
    ok(as_(
        &w,
        BOB,
        Request::SchedulePause {
            id: "nightly".into(),
            paused: true,
        },
    )
    .await);
    assert!(schedules(&w, CAROL).await.is_empty());
}

async fn listed(w: &World, who: &str) -> Vec<String> {
    match as_(w, who, Request::List).await {
        Response::Workspaces { workspaces, .. } => {
            workspaces.into_iter().map(|w| w.id.to_string()).collect()
        }
        other => panic!("{other:?}"),
    }
}

/// Sandboxes, their terminals and what their agents published are their
/// starter's: no other person sees them, whatever their role. The owner at
/// the machine sees them all.
#[tokio::test]
async fn nobody_sees_another_persons_sandboxes_terminals_or_documents() {
    let w = people().await;
    let a = start(&w, ALICE).await;
    let b = start(&w, BOB).await;
    assert_eq!(listed(&w, ALICE).await, [a.workspace.to_string()]);
    assert_eq!(listed(&w, BOB).await, [b.workspace.to_string()]);
    assert!(
        listed(&w, CAROL).await.is_empty(),
        "a viewer sees everyone's"
    );
    // The disk names folders of the host's home: the owner's to see only.
    let disk = |who: &'static str| {
        let w = &w;
        async move {
            match as_(w, who, Request::List).await {
                Response::Workspaces { disk, .. } => disk.is_some(),
                other => panic!("{other:?}"),
            }
        }
    };
    assert!(disk(ALICE).await);
    assert!(!disk(BOB).await, "a member sees the host's disk");
    assert!(!disk(CAROL).await, "a viewer sees the host's disk");
    let all = match w.d.request(Request::List).await {
        Response::Workspaces { workspaces, .. } => workspaces.len(),
        other => panic!("{other:?}"),
    };
    assert_eq!(all, 2);
    // Nothing about bob's sandbox answers alice or carol, nor alice's bob.
    for (who, theirs) in [(ALICE, &b), (CAROL, &b), (CAROL, &a), (BOB, &a)] {
        for r in [
            Request::Messages {
                agent: theirs.clone(),
            },
            Request::Changes {
                workspace: theirs.workspace.clone(),
            },
            Request::FailureLog {
                workspace: theirs.workspace.clone(),
            },
            Request::SandboxAudit {
                workspace: theirs.workspace.clone(),
            },
            Request::Vitals {
                workspace: theirs.workspace.clone(),
                from_ms: None,
                to_ms: None,
                max_points: None,
            },
            Request::Screen {
                agent: theirs.clone(),
                lines: 40,
            },
        ] {
            refused(as_(&w, who, r).await);
        }
    }
    // Each sees their own sandbox's CPU and memory.
    let own = as_(
        &w,
        BOB,
        Request::Vitals {
            workspace: b.workspace.clone(),
            from_ms: None,
            to_ms: None,
            max_points: None,
        },
    )
    .await;
    assert!(matches!(own, Response::Vitals { .. }), "{own:?}");
    // A document bob's agent publishes is his alone.
    let file = w.guest(&b).join("workspace/report.md");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "# bob's report").unwrap();
    let o = w.inside(&b, &["artifact", "publish", file.to_str().unwrap()]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let doc = match w.d.request(Request::ArtifactList).await {
        Response::Artifacts { artifacts } => artifacts[0].id.clone(),
        other => panic!("{other:?}"),
    };
    let docs = |who: &'static str| {
        let w = &w;
        async move {
            match as_(w, who, Request::ArtifactList).await {
                Response::Artifacts { artifacts } => artifacts.len(),
                other => panic!("{other:?}"),
            }
        }
    };
    assert_eq!(docs(BOB).await, 1);
    assert_eq!(docs(ALICE).await, 0);
    assert_eq!(docs(CAROL).await, 0);
    refused(as_(&w, CAROL, Request::ArtifactGet { id: doc.clone() }).await);
    refused(as_(&w, ALICE, Request::ArtifactGet { id: doc }).await);
}

/// Document `id` read the way the app reads it, piece after piece through
/// the sign-in proxy's port, as `who`.
async fn read_document(w: &World, who: &str, id: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut version = None;
    loop {
        let r = Request::ArtifactRead {
            id: id.into(),
            path: None,
            images: false,
            offset: out.len() as u64,
            version: version.clone(),
        };
        match as_(w, who, r).await {
            Response::ArtifactBytes {
                data,
                size,
                version: v,
                ..
            } => {
                out.extend(data_encoding::BASE64.decode(data.as_bytes()).unwrap());
                version = Some(v);
                if out.len() as u64 >= size {
                    return Ok(out);
                }
            }
            Response::Error { message } => return Err(message),
            other => panic!("{other:?}"),
        }
    }
}

#[tokio::test]
async fn a_document_many_frames_large_goes_up_and_comes_back_to_the_app_byte_identical() {
    let w = people().await;
    let b = start(&w, BOB).await;
    w.wait_running(&b).await;
    let mut body = String::from("# Big report\n\n");
    while body.len() < 3 * dine_proto::frame::MAX_FRAME + 17 {
        body.push_str("| a row | with ünïcödé | and a number 12345 |\n");
    }
    let file = w.guest(&b).join("workspace/big.md");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, &body).unwrap();
    let o = w.inside(&b, &["artifact", "publish", file.to_str().unwrap()]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let doc = match as_(&w, BOB, Request::ArtifactList).await {
        Response::Artifacts { artifacts } => artifacts[0].clone(),
        other => panic!("{other:?}"),
    };
    assert_eq!(
        (doc.size, doc.title.as_str()),
        (body.len() as u64, "Big report")
    );
    assert!(read_document(&w, BOB, &doc.id).await.unwrap() == body.as_bytes());
    // Read in pieces, it is still bob's alone.
    assert!(read_document(&w, ALICE, &doc.id).await.is_err());
}

const PNG: &[u8] =
    b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x06\0\0\0\x1f\x15\xc4\x89";
const SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="40" onload="alert(1)"><script>alert(2)</script><a href="javascript:alert(3)"><rect width="40" height="40" fill="#4338CA"/></a></svg>"##;

#[tokio::test]
async fn a_documents_images_are_served_to_whom_may_see_it_as_images_that_run_nothing() {
    let w = people().await;
    let b = start(&w, BOB).await;
    w.wait_running(&b).await;
    let dir = w.guest(&b).join("workspace/r");
    std::fs::create_dir_all(dir.join("img")).unwrap();
    std::fs::write(dir.join("img/flow.svg"), SVG).unwrap();
    std::fs::write(dir.join("chart.png"), PNG).unwrap();
    std::fs::write(
        dir.join("r.md"),
        "# R\n\n![](img/flow.svg) ![](chart.png)\n",
    )
    .unwrap();
    for f in ["r.md", "chart.png"] {
        let o = w.inside(&b, &["artifact", "publish", dir.join(f).to_str().unwrap()]);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    }
    let docs = match as_(&w, BOB, Request::ArtifactList).await {
        Response::Artifacts { artifacts } => artifacts,
        other => panic!("{other:?}"),
    };
    let md = docs.iter().find(|a| a.title == "R").unwrap();
    let png = docs.iter().find(|a| a.title == "chart").unwrap();
    let get = |who: Option<&'static str>,
               target: String,
               extra: &'static [(&'static str, &'static str)]| {
        let addr = w.d.lan_addr();
        async move { common::ws::get_as(addr, who, &target, extra).await }
    };
    // An SVG of the document, as an image that may run and load nothing.
    let (code, head, body) = get(
        Some(BOB),
        format!("/ws/artifacts/{}/img/flow.svg", md.id),
        &[],
    )
    .await;
    assert_eq!(code, 200, "{head}");
    assert_eq!(body, SVG.as_bytes());
    for h in [
        "content-type: image/svg+xml",
        "content-security-policy: default-src 'none'; style-src 'unsafe-inline'; img-src data:; sandbox",
        "x-content-type-options: nosniff",
        "cross-origin-resource-policy: same-origin",
        // Not kept in the browser's cache past sign-out or removal.
        "cache-control: private, no-store",
    ] {
        assert!(head.contains(h), "{h} in {head}");
    }
    // A PNG of the document, and an image published on its own.
    let (code, head, body) =
        get(Some(BOB), format!("/ws/artifacts/{}/chart.png", md.id), &[]).await;
    assert_eq!((code, body.as_slice()), (200, PNG), "{head}");
    assert!(head.contains("content-type: image/png"), "{head}");
    let (code, _, body) = get(Some(BOB), format!("/ws/artifacts/{}", png.id), &[]).await;
    assert_eq!((code, body.as_slice()), (200, PNG));
    // Someone who may not see it gets what a missing one gets.
    let missing = get(
        Some(BOB),
        "/ws/artifacts/0123456789abcdef/chart.png".into(),
        &[],
    )
    .await
    .0;
    assert_eq!(missing, 404);
    for who in [ALICE, CAROL] {
        assert_eq!(
            get(Some(who), format!("/ws/artifacts/{}/chart.png", md.id), &[])
                .await
                .0,
            missing,
            "{who}"
        );
    }
    // A Markdown or HTML document itself is never served as a page here.
    assert_eq!(
        get(Some(BOB), format!("/ws/artifacts/{}", md.id), &[])
            .await
            .0,
        missing
    );
    // Nor is anything to another site's page, or a path out of the document.
    let cross = get(
        Some(BOB),
        format!("/ws/artifacts/{}/chart.png", md.id),
        &[("Sec-Fetch-Site", "cross-site")],
    )
    .await
    .0;
    assert_eq!(cross, 403);
    for path in [
        "../chart.png",
        "img/../../chart.png",
        "%2e%2e/chart.png",
        "img%2fflow.svg",
    ] {
        assert_eq!(
            get(Some(BOB), format!("/ws/artifacts/{}/{path}", md.id), &[])
                .await
                .0,
            missing,
            "{path}"
        );
    }
}

fn share(item: ShareItem, with: &[&str], edit: bool) -> Request {
    Request::ProfileUpdate {
        change: ProfileChange::Share {
            item,
            with: with.iter().map(|w| w.to_string()).collect(),
            edit,
        },
    }
}

fn file(path: &str) -> ShareItem {
    ShareItem::File { path: path.into() }
}

const MEMORY_A: &str = ".claude/projects/-workspace-api/memory/MEMORY.md";
const MEMORY_B: &str = ".claude/projects/-workspace-api/memory/deploys.md";

/// One file shared on its own (an instruction file, an agent, a command,
/// one memory file), each to whom it names; nothing else of the sharer's
/// comes with it.
#[tokio::test]
async fn single_files_are_shared_on_their_own() {
    let w = people().await;
    ok(as_(
        &w,
        ALICE,
        put(&[
            (".codex/AGENTS.md", "alice's codex rules"),
            (".claude/agents/reviewer.md", "a careful reviewer"),
            (".claude/commands/ship.md", "ship it"),
            (MEMORY_A, "remember the api"),
            (MEMORY_B, "deploys on fridays"),
        ]),
    )
    .await);
    // A path that is not one of hers is not hers to share.
    refused(
        as_(
            &w,
            ALICE,
            share(file(".claude/agents/none.md"), &[BOB], false),
        )
        .await,
    );
    for p in [".codex/AGENTS.md", ".claude/agents/reviewer.md", MEMORY_A] {
        ok(as_(&w, ALICE, share(file(p), &[BOB], false)).await);
    }
    ok(as_(
        &w,
        ALICE,
        share(file(".claude/commands/ship.md"), &["*"], false),
    )
    .await);
    let bob = profile(&w, BOB).await;
    let got: Vec<String> = bob
        .shared_with_me
        .iter()
        .flat_map(|s| s.files.keys().cloned())
        .collect();
    for p in [
        ".codex/AGENTS.md",
        ".claude/agents/reviewer.md",
        MEMORY_A,
        ".claude/commands/ship.md",
    ] {
        assert!(got.iter().any(|g| g == p), "{p} not shared: {got:?}");
    }
    assert!(
        !got.iter().any(|g| g == MEMORY_B),
        "an unchosen memory file came along"
    );
    // carol got only what everyone got.
    let carol = profile(&w, CAROL).await;
    assert_eq!(carol.shared_with_me.len(), 1);
    assert!(
        carol.shared_with_me[0]
            .files
            .contains_key(".claude/commands/ship.md")
    );

    let b = start(&w, BOB).await;
    assert_eq!(
        in_sandbox(&w, &b, ".claude/agents/reviewer.md")
            .await
            .as_deref(),
        Some("a careful reviewer")
    );
    assert_eq!(
        in_sandbox(&w, &b, MEMORY_A).await.as_deref(),
        Some("remember the api")
    );
    assert_eq!(in_sandbox(&w, &b, MEMORY_B).await, None);
}

/// A shared item never overwrites the recipient's own: a skill, agent or
/// command of the same name comes in under the sharer's name beside it,
/// and a fixed file (instructions, memory) is left out. Both are said in
/// Shared with you.
#[tokio::test]
async fn shared_items_never_overwrite_the_recipients_own_and_say_so() {
    let w = people().await;
    ok(as_(
        &w,
        ALICE,
        put(&[
            (".claude/CLAUDE.md", "alice's rules"),
            (".claude/skills/deploy/SKILL.md", "alice's deploy"),
            (".claude/agents/reviewer.md", "alice's reviewer"),
        ]),
    )
    .await);
    ok(as_(
        &w,
        BOB,
        put(&[
            (".claude/CLAUDE.md", "bob's rules"),
            (".claude/skills/deploy/SKILL.md", "bob's deploy"),
            (".claude/agents/reviewer.md", "bob's reviewer"),
        ]),
    )
    .await);
    ok(as_(&w, ALICE, share(file(".claude/CLAUDE.md"), &[BOB], false)).await);
    ok(as_(
        &w,
        ALICE,
        share(
            ShareItem::Skill {
                name: "deploy".into(),
            },
            &[BOB],
            false,
        ),
    )
    .await);
    ok(as_(
        &w,
        ALICE,
        share(file(".claude/agents/reviewer.md"), &[BOB], false),
    )
    .await);

    let bob = profile(&w, BOB).await;
    let placed: BTreeMap<String, Option<String>> = bob
        .shared_with_me
        .iter()
        .flat_map(|s| s.placed.clone())
        .collect();
    assert_eq!(placed[".claude/CLAUDE.md"], None, "{placed:?}");
    assert_eq!(
        placed[".claude/skills/deploy/SKILL.md"].as_deref(),
        Some(".claude/skills/deploy-from-alice/SKILL.md")
    );
    assert_eq!(
        placed[".claude/agents/reviewer.md"].as_deref(),
        Some(".claude/agents/reviewer-from-alice.md")
    );

    let b = start(&w, BOB).await;
    assert_eq!(
        in_sandbox(&w, &b, ".claude/CLAUDE.md").await.as_deref(),
        Some("bob's rules")
    );
    assert_eq!(
        in_sandbox(&w, &b, ".claude/skills/deploy/SKILL.md")
            .await
            .as_deref(),
        Some("bob's deploy")
    );
    assert_eq!(
        in_sandbox(&w, &b, ".claude/skills/deploy-from-alice/SKILL.md")
            .await
            .as_deref(),
        Some("alice's deploy")
    );
    assert_eq!(
        in_sandbox(&w, &b, ".claude/agents/reviewer-from-alice.md")
            .await
            .as_deref(),
        Some("alice's reviewer")
    );

    // Revoked, it leaves his running sandbox at its next profile write.
    w.wait_running(&b).await;
    ok(as_(
        &w,
        ALICE,
        Request::ProfileUpdate {
            change: ProfileChange::Unshare {
                item: file(".claude/agents/reviewer.md"),
            },
        },
    )
    .await);
    let gone = w
        .guest(&b)
        .join("home/dine/.claude/agents/reviewer-from-alice.md");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while gone.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "still there\n{}",
            w.d.log()
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

/// Each person's file contents are kept as long as their profile names
/// them, however the rest of the profile changes.
#[tokio::test]
async fn a_members_files_outlive_the_cleanup_of_unnamed_contents() {
    let w = World::start_activated_with(vec![("DINE_PROFILE_KEEP_MS".into(), "0".into())]);
    w.d.list_owner("alice@example.com");
    assert!(matches!(
        as_(&w, ALICE, Request::Me).await,
        Response::Me { .. }
    ));
    ok(as_(
        &w,
        ALICE,
        Request::ProfileUpdate {
            change: ProfileChange::SetUser {
                email: BOB.into(),
                role: Role::Member,
            },
        },
    )
    .await);
    ok(as_(&w, BOB, put(&[(".claude/CLAUDE.md", "bob's rules")])).await);
    // Any later change cleans up contents no file names.
    ok(as_(&w, ALICE, put(&[(".claude/CLAUDE.md", "alice's rules")])).await);
    match as_(
        &w,
        BOB,
        Request::ProfileBlob {
            sha256: sha("bob's rules"),
            offset: 0,
        },
    )
    .await
    {
        Response::ProfileBlob { .. } => {}
        other => panic!("bob's file is gone: {other:?}"),
    }
}

/// AUTH-5: the network audit log: a person sees only their own sandboxes'
/// calls, whatever their role (an owner-role person too), a viewer none of
/// another's, and the owner at the machine every one.
#[tokio::test]
async fn an_owner_role_person_sees_only_their_own_network_records() {
    use dine_proto::netaudit::{Event, NetQuery, Record};
    let w = people().await;
    let log = dine::netlog::Writer::start(
        &w.d.home.join("data").join(dine::netlog::DIR),
        "egress",
        dine::netlog::Opts::default(),
    )
    .unwrap();
    for (sandbox, owner) in [("aaaa1111", ALICE), ("bbbb2222", BOB)] {
        log.log(Record {
            at_ms: dine::netlog::now_ms(),
            sandbox: sandbox.into(),
            owner: owner.into(),
            ev: Event::Dns {
                qname: format!("{sandbox}.example.com"),
                qtype: "A".into(),
                rcode: "NOERROR".into(),
                answers: vec![],
                dur_ms: 1,
            },
        });
    }
    log.close();
    let seen = |who: Option<&'static str>, query: NetQuery| {
        let w = &w;
        async move {
            let r = Request::NetAudit {
                query,
                summary: false,
                fleet: false,
            };
            let r = match who {
                Some(who) => as_(w, who, r).await,
                None => w.d.request(r).await,
            };
            match r {
                Response::NetAudit { parts } => parts[0]
                    .records
                    .iter()
                    .filter(|r| !r.is_meta())
                    .map(|r| r.sandbox.clone())
                    .collect::<Vec<_>>(),
                other => panic!("{other:?}"),
            }
        }
    };
    // alice has the owner role: she sees her own, not bob's.
    assert_eq!(seen(Some(ALICE), NetQuery::default()).await, ["aaaa1111"]);
    assert_eq!(seen(Some(BOB), NetQuery::default()).await, ["bbbb2222"]);
    assert!(seen(Some(CAROL), NetQuery::default()).await.is_empty());
    // Naming another's sandbox or person changes nothing.
    let alices = NetQuery {
        sandbox: Some("aaaa1111".into()),
        ..NetQuery::default()
    };
    assert!(seen(Some(BOB), alices.clone()).await.is_empty());
    let bobs = NetQuery {
        sandbox: Some("bbbb2222".into()),
        ..NetQuery::default()
    };
    assert_eq!(
        seen(None, NetQuery::default()).await,
        ["aaaa1111", "bbbb2222"]
    );
    assert_eq!(seen(None, bobs).await, ["bbbb2222"]);
}

/// bob, a member, starts a sandbox that may start agents and his
/// orchestrator; demoted to viewer, neither starts or drives anything
/// more, on the next request.
#[tokio::test]
async fn a_demoted_persons_sandbox_starts_no_agents() {
    let w = people().await;
    let r = as_(
        &w,
        BOB,
        Request::New {
            bare: None,
            projects: vec![],
            agent: AgentSpec {
                harness: Harness::Command {
                    line: common::SHELL.into(),
                },
                prompt: None,
            },
            credentials: Some(vec![]),
            files: vec![],
            network: None,
            delegate: 1,
            browser_profiles: vec![],
            tune: Default::default(),
        },
    )
    .await;
    let parent = match r {
        Response::Created { agent, .. } => agent,
        other => panic!("{other:?}\n{}", w.d.log()),
    };
    let orch = match as_(
        &w,
        BOB,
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
    w.wait_running(&parent).await;
    w.wait_running(&orch).await;
    // While a member, he may.
    let o = w.inside(&parent, &["new", "--agent", common::SHELL]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let child = String::from_utf8_lossy(&o.stdout)
        .split_whitespace()
        .find_map(|t| t.parse::<AgentId>().ok())
        .unwrap();
    w.wait_running(&child).await;

    let r = as_(
        &w,
        ALICE,
        Request::ProfileUpdate {
            change: ProfileChange::SetUser {
                email: BOB.into(),
                role: Role::Viewer,
            },
        },
    )
    .await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");

    for (from, args) in [
        (&parent, vec!["new", "--agent", common::SHELL]),
        (
            &parent,
            vec!["agent", child.workspace.as_str(), "--agent", common::SHELL],
        ),
        (&orch, vec!["new", "--agent", "claude", "look around"]),
        (&orch, vec!["stop", child.workspace.as_str()]),
    ] {
        let o = w.inside(from, &args);
        let said = String::from_utf8_lossy(&o.stderr);
        assert!(
            !o.status.success() && said.contains("viewer"),
            "{args:?}: {said}"
        );
    }
}

/// Project memory may have been learned from any agent: alice's
/// orchestrator, which drives all her agents, gets none of it, while her
/// other sandboxes do, and her own instructions reach both.
#[tokio::test]
async fn the_orchestrators_profile_has_no_memory_learned_from_other_sandboxes() {
    let w = people().await;
    let mem = ".claude/projects/-workspace-work/memory/MEMORY.md";
    ok(as_(
        &w,
        ALICE,
        put(&[
            (mem, "- learned elsewhere\n"),
            (".claude/CLAUDE.md", "Use TDD.\n"),
        ]),
    )
    .await);
    let plain = start(&w, ALICE).await;
    let orch = match as_(
        &w,
        ALICE,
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
    w.wait_running(&plain).await;
    w.wait_running(&orch).await;
    assert_eq!(
        in_sandbox(&w, &plain, mem).await.as_deref(),
        Some("- learned elsewhere\n")
    );
    assert_eq!(
        in_sandbox(&w, &orch, ".claude/CLAUDE.md").await.as_deref(),
        Some("Use TDD.\n")
    );
    assert!(
        !w.guest(&orch).join("home/dine").join(mem).exists(),
        "the orchestrator got learned memory"
    );
}

/// A schedule bob saved as a member starts nothing once he is a viewer:
/// its next run fails, saying why, and no sandbox is made.
#[tokio::test]
async fn a_demoted_persons_schedule_starts_nothing() {
    let w = people().await;
    let mut s = schedule("bobs");
    s.machine = w.d.machine().await.id;
    s.paused = false;
    s.when = dine_proto::schedule::When::At {
        at: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 2,
    };
    s.target.harness = Harness::Command {
        line: common::SHELL.into(),
    };
    ok(as_(
        &w,
        BOB,
        Request::ScheduleSave {
            schedule: Box::new(s),
        },
    )
    .await);
    ok(as_(
        &w,
        ALICE,
        Request::ProfileUpdate {
            change: ProfileChange::SetUser {
                email: BOB.into(),
                role: Role::Viewer,
            },
        },
    )
    .await);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(90);
    let run = loop {
        let runs = match as_(&w, BOB, Request::ScheduleList).await {
            Response::Schedules { runs, .. } => runs,
            other => panic!("{other:?}"),
        };
        if let Some(r) = runs
            .into_iter()
            .find(|r| r.schedule == "bobs" && (r.finished_ms.is_some() || r.agent.is_some()))
        {
            break r;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no run\n{}",
            w.d.log()
        );
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    };
    assert_eq!(
        run.status,
        dine_proto::schedule::RunStatus::Failed,
        "{run:?}"
    );
    assert!(
        run.message.as_deref().is_some_and(|m| m.contains("viewer")),
        "{run:?}"
    );
    assert!(run.agent.is_none(), "{run:?}");
}
