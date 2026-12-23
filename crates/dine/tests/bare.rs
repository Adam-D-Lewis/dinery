//! A bare sandbox gets nothing of the owner's agent profile: none of its
//! files, not its git identity, none of the owner's credentials, and only
//! dine's own guides it was granted. A full sandbox next to it, made from
//! the same profile, gets all of it, so the absence is not an accident of
//! the stand-in `msb`.

use crate::common;
use common::SHELL;
use common::fake::World;
use dine_proto::profile::ProfileChange;
use dine_proto::{AgentId, Request, Response};
use std::collections::BTreeMap;
use std::path::Path;

const NAME: &str = "Alice Example";
const EMAIL: &str = "alice@example.com";
const MEMORY: &str = "profile-memory-7c1e";
const SKILL: &str = "profile-skill-7c1e";
const AGENTS: &str = "profile-agents-7c1e";

async fn update(w: &World, change: ProfileChange) {
    match w.d.request(Request::ProfileUpdate { change }).await {
        Response::Profile { .. } => {}
        other => panic!("{other:?}\n{}", w.d.log()),
    }
}

fn world() -> World {
    World::start_with(vec![
        (
            "DINE_TEST_GUEST".into(),
            common::guest_bin().display().to_string(),
        ),
        // Small, so two fit on the test machine.
        ("DINE_SANDBOX_MEMORY".into(), "256M".into()),
    ])
}

/// Every file under `dir`, with its text (lossy), by path.
fn files(dir: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in entries.flatten() {
            let p = e.path();
            let Ok(meta) = std::fs::symlink_metadata(&p) else {
                continue;
            };
            if meta.is_dir() {
                todo.push(p);
            } else if meta.is_file() {
                let text = String::from_utf8_lossy(&std::fs::read(&p).unwrap()).into_owned();
                out.insert(p.strip_prefix(dir).unwrap().display().to_string(), text);
            }
        }
    }
    out
}

fn git_config(home: &Path, key: &str) -> String {
    let o = std::process::Command::new("git")
        .args(["config", "--global", key])
        .env("HOME", home)
        .env_remove("GIT_CONFIG_GLOBAL")
        .output()
        .unwrap();
    String::from_utf8_lossy(&o.stdout).trim().to_owned()
}

/// The secrets and variables the VM was given (fake-msb's saved rules).
fn vm_env(w: &World, id: &AgentId) -> String {
    let vm = w.guest(id).parent().unwrap().to_path_buf();
    std::fs::read_to_string(vm.join("saved")).unwrap_or_default()
}

#[tokio::test]
async fn a_bare_sandbox_gets_none_of_the_profile_and_a_full_one_beside_it_gets_all() {
    let w = world();
    w.add_credential();
    // Given by default: a full sandbox gets it unasked, a bare one not.
    assert!(
        w.d.cli(&["cred", "default", "anthropic", "on"])
            .status
            .success()
    );
    update(
        &w,
        ProfileChange::Git {
            name: NAME.into(),
            email: EMAIL.into(),
        },
    )
    .await;
    update(
        &w,
        ProfileChange::PutFiles {
            files: BTreeMap::from([
                (".claude/CLAUDE.md".into(), MEMORY.into()),
                (".claude/skills/review/SKILL.md".into(), SKILL.into()),
                (".codex/AGENTS.md".into(), AGENTS.into()),
            ]),
        },
    )
    .await;

    let full = w.d.new_agent(&["--agent", SHELL]);
    let bare = w.d.new_agent(&["--agent", SHELL, "--bare"]);
    w.wait_running(&full).await;
    w.wait_running(&bare).await;

    // The full one: the control.
    let full_home = w.guest(&full).join("home/dine");
    let got = files(&full_home);
    for want in [MEMORY, SKILL, AGENTS] {
        assert!(
            got.values().any(|t| t.contains(want)),
            "the full sandbox lacks {want}: {:?}",
            got.keys()
        );
    }
    assert_eq!(git_config(&full_home, "user.email"), EMAIL);
    assert!(vm_env(&w, &full).contains("ANTHROPIC_API_KEY"));

    // The bare one: nothing of the profile, anywhere in its home.
    let bare_home = w.guest(&bare).join("home/dine");
    let got = files(&bare_home);
    assert!(!got.is_empty(), "the bare sandbox's home was never written");
    for (path, text) in &got {
        for leak in [MEMORY, SKILL, AGENTS, NAME, EMAIL] {
            assert!(!text.contains(leak), "{path} in the bare home holds {leak}");
        }
    }
    for gone in [".claude/CLAUDE.md", ".codex/AGENTS.md"] {
        assert!(!got.contains_key(gone), "the bare home has {gone}");
    }
    assert!(
        !got.keys()
            .any(|p| p.contains("dine-notify") || p.contains("dine-delegate")),
        "a bare sandbox got a guide it was not granted: {:?}",
        got.keys()
    );
    assert_eq!(
        git_config(&bare_home, "user.name"),
        dine_proto::bare::GIT_NAME
    );
    assert_eq!(
        git_config(&bare_home, "user.email"),
        dine_proto::bare::GIT_EMAIL
    );
    // No credential, so no secret or variable in its VM.
    let env = vm_env(&w, &bare);
    assert!(!env.contains("ANTHROPIC_API_KEY"), "{env}");
    for leak in [MEMORY, NAME, EMAIL] {
        assert!(!env.contains(leak), "{env}");
    }

    // Strict defaults, as the app shows them.
    let (info, _) = w.d.agent(&bare).await;
    assert!(info.bare.is_some());
    assert!(info.policy.credentials.is_empty(), "{:?}", info.policy);
    assert!(info.policy.network.allowlist && info.policy.network.allow.is_empty());
    assert_eq!(info.delegate, 0);
    let (info, _) = w.d.agent(&full).await;
    assert!(info.bare.is_none());
}

#[tokio::test]
async fn a_bare_sandbox_may_be_granted_notify_and_a_credential_but_never_delegation() {
    let w = world();
    w.add_credential();
    let bare = w.d.new_agent(&[
        "--agent",
        SHELL,
        "--bare",
        "--bare-notify",
        "--cred",
        "anthropic",
    ]);
    w.wait_running(&bare).await;
    let got = files(&w.guest(&bare).join("home/dine"));
    assert!(
        got.keys().any(|p| p.contains("dine-notify")),
        "{:?}",
        got.keys()
    );
    assert!(vm_env(&w, &bare).contains("ANTHROPIC_API_KEY"));

    let o = std::process::Command::new(common::BIN)
        .args([
            "new",
            "--agent",
            SHELL,
            "--bare",
            "--allow-delegate",
            "--no-attach",
        ])
        .env("DINE_HOME", &w.d.home)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(!o.status.success());
    assert!(
        String::from_utf8_lossy(&o.stderr).contains(dine_proto::bare::NO_DELEGATE),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
}

/// `dine ARGS` run inside the sandbox of `id`, through its uplink.

#[tokio::test]
async fn a_bare_agent_notifies_only_when_granted_and_its_messages_and_documents_are_untrusted() {
    let w = world();
    let quiet = w.d.new_agent(&["--agent", SHELL, "--bare"]);
    let told =
        w.d.new_agent(&["--agent", SHELL, "--bare", "--bare-notify"]);
    let full = w.d.new_agent(&["--agent", SHELL]);
    for id in [&quiet, &told, &full] {
        w.wait_running(id).await;
    }

    let o = w.inside(&quiet, &["notify", "from-quiet"]);
    assert!(!o.status.success());
    assert!(
        String::from_utf8_lossy(&o.stderr).contains(dine_proto::bare::NO_NOTIFY),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    for id in [&told, &full] {
        let o = w.inside(id, &["notify", &format!("from-{}", id.workspace)]);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    }
    let items = match w.d.request(Request::Inbox).await {
        Response::Inbox { items } => items,
        other => panic!("{other:?}"),
    };
    let notice = |ws: &AgentId| {
        items
            .iter()
            .find(|i| i.notice.text.contains(&format!("from-{}", ws.workspace)))
            .unwrap_or_else(|| panic!("{items:?}"))
            .notice
            .clone()
    };
    assert!(notice(&told).untrusted);
    assert!(!notice(&full).untrusted);
    assert!(!items.iter().any(|i| i.notice.text.contains("from-quiet")));

    // Documents are allowed, and marked.
    for id in [&quiet, &full] {
        let doc = w.guest(id).join("workspace/report.md");
        std::fs::create_dir_all(doc.parent().unwrap()).unwrap();
        std::fs::write(&doc, format!("# report {}", id.workspace)).unwrap();
        let o = w.inside(id, &["artifact", "publish", doc.to_str().unwrap()]);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    }
    let docs = match w.d.request(Request::ArtifactList).await {
        Response::Artifacts { artifacts } => artifacts,
        other => panic!("{other:?}"),
    };
    let of = |id: &AgentId| docs.iter().find(|a| a.workspace == id.workspace).unwrap();
    assert!(of(&quiet).untrusted);
    assert!(!of(&full).untrusted);
}

#[tokio::test]
async fn a_bare_sandbox_can_never_be_allowed_to_start_agents() {
    let w = world();
    let bare = w.d.new_agent(&["--agent", SHELL, "--bare"]);
    w.wait_running(&bare).await;
    let r =
        w.d.request(Request::SetDelegate {
            workspace: bare.workspace.clone(),
            delegate: 1,
        })
        .await;
    match r {
        Response::Error { message } => {
            assert!(message.contains(dine_proto::bare::NO_DELEGATE), "{message}")
        }
        other => panic!("{other:?}"),
    }
    let (info, _) = w.d.agent(&bare).await;
    assert_eq!(info.delegate, 0);
}

/// A profile file, so a test can see whether a sandbox got the profile.
async fn with_profile(w: &World) {
    update(
        w,
        ProfileChange::PutFiles {
            files: BTreeMap::from([(".claude/CLAUDE.md".into(), MEMORY.into())]),
        },
    )
    .await;
}

fn got_profile(w: &World, id: &AgentId) -> bool {
    w.guest(id).join("home/dine/.claude/CLAUDE.md").exists()
}

#[tokio::test]
async fn a_bare_workflow_starts_bare_and_may_never_start_agents() {
    let w = world();
    with_profile(&w).await;
    let out = w.d.cli(&[
        "workflows",
        "set",
        "red",
        "--name",
        "Red team",
        "--agent",
        SHELL,
        "--no-creds",
        "--bare",
        "on",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let ls = String::from_utf8_lossy(&w.d.cli(&["workflows", "ls"]).stdout).into_owned();
    assert!(ls.contains("bare"), "{ls}");
    let agent = match w
        .d
        .request(Request::AgentDefStart {
            id: "red".into(),
            prompt: Some("go".into()),
            files: vec![],
        })
        .await
    {
        Response::Created { agent, .. } => agent,
        other => panic!("{other:?}\n{}", w.d.log()),
    };
    w.wait_running(&agent).await;
    let (info, _) = w.d.agent(&agent).await;
    assert!(info.bare.is_some());
    assert!(!got_profile(&w, &agent));

    let out = std::process::Command::new(common::BIN)
        .args(["workflows", "set", "red", "--delegate", "on"])
        .env("DINE_HOME", &w.d.home)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains(dine_proto::bare::NO_DELEGATE),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // Off again, it is a full workflow.
    assert!(
        w.d.cli(&["workflows", "set", "red", "--bare", "off"])
            .status
            .success()
    );
    match w.d.request(Request::AgentDefList).await {
        Response::AgentDefs { defs, .. } => {
            assert!(defs.iter().find(|d| d.id == "red").unwrap().bare.is_none())
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_bare_schedules_runs_are_bare() {
    use dine_proto::schedule::{Keep, Schedule, Target, When};
    let w = world();
    with_profile(&w).await;
    let me = w.d.machine().await.id;
    let s = Schedule {
        id: "s1".into(),
        name: "Probe".into(),
        machine: me,
        target: Target {
            repos: vec![],
            harness: dine_proto::Harness::from_cli(SHELL),
            prompt: "go".into(),
            credentials: None,
            machine: None,
            size: None,
            keep: Keep::All,
            network: None,
            agent_def: None,
            delegate: 0,
            browser_profiles: vec![],
            bare: Some(dine_proto::bare::Bare::default()),
            github: None,
        },
        when: When::Cron {
            expr: "0 8 * * *".into(),
        },
        tz: "UTC".into(),
        paused: false,
        idle_wait_secs: 3600,
        created_ms: 0,
        updated_ms: 0,
        deleted: false,
        owner: None,
        overlap: false,
        files: vec![],
        shared: Vec::new(),
        lend_credentials: false,
        auto_nudge: false,
    };
    match w
        .d
        .request(Request::ScheduleSave {
            schedule: Box::new(s),
        })
        .await
    {
        Response::Ok => {}
        other => panic!("{other:?}"),
    }
    match w
        .d
        .request(Request::ScheduleRunNow { id: "s1".into() })
        .await
    {
        Response::Ok => {}
        other => panic!("{other:?}"),
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let agent = loop {
        if let Response::Schedules { runs, .. } = w.d.request(Request::ScheduleList).await
            && let Some(a) = runs
                .iter()
                .find(|r| r.schedule == "s1")
                .and_then(|r| r.agent.clone())
        {
            break a;
        }
        assert!(std::time::Instant::now() < deadline, "{}", w.d.log());
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    };
    w.wait_running(&agent).await;
    let (info, _) = w.d.agent(&agent).await;
    assert!(info.bare.is_some());
    assert!(info.policy.credentials.is_empty());
    assert!(!got_profile(&w, &agent));
}

#[tokio::test]
async fn dine_agent_bare_adds_an_agent_only_to_a_bare_sandbox() {
    let w = world();
    let full = w.d.new_agent(&["--agent", SHELL]);
    let bare = w.d.new_agent(&["--agent", SHELL, "--bare"]);
    w.wait_running(&full).await;
    w.wait_running(&bare).await;
    let add = |ws: &str| {
        std::process::Command::new(common::BIN)
            .args(["agent", ws, "--agent", SHELL, "--bare", "--no-attach"])
            .env("DINE_HOME", &w.d.home)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap()
    };
    let o = add(&full.workspace.to_string());
    assert!(!o.status.success());
    assert!(
        String::from_utf8_lossy(&o.stderr)
            .contains(&format!("{} is not a bare sandbox", full.workspace)),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    let o = add(&bare.workspace.to_string());
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
}

#[tokio::test]
async fn a_bare_claude_code_gets_its_config_without_any_mcp_server() {
    let w = world();
    let full = w.d.new_agent(&["--agent", "claude", "--no-creds"]);
    let bare = w.d.new_agent(&["--agent", "claude", "--bare"]);
    w.wait_running(&full).await;
    w.wait_running(&bare).await;
    let config =
        |id: &AgentId| std::fs::read_to_string(w.guest(id).join("home/dine/.claude.json")).unwrap();
    assert!(config(&full).contains("playwright-mcp"));
    let b = config(&bare);
    assert!(!b.contains("playwright-mcp"), "{b}");
    assert!(b.contains("hasCompletedOnboarding"), "{b}");
}
