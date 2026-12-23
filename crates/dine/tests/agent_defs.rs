//! Custom agents through a real dined and a stand-in msb: a start, from the
//! app's request or from a schedule, boots a sandbox with exactly the
//! definition's credentials, network, harness and model.

use crate::common;
use common::fake::World;
use dine_proto::agents::{AgentDef, inbox_triage};
use dine_proto::schedule::{Keep, RunStatus, Schedule, Target, When};
use dine_proto::{AgentId, Harness, Network, Request, Response, SandboxState};
use std::io::Write;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn def() -> AgentDef {
    AgentDef {
        id: "mail-check".into(),
        name: "Mail check".into(),
        model: Some("local/model-a".into()),
        credentials: vec!["anthropic".into()],
        network: Network {
            allowlist: true,
            allow: vec!["gmail.googleapis.com".into()],
            deny: vec![],
        },
        setup: None,
        builtin: false,
        ..inbox_triage()
    }
}

/// A credential new agents get when none are chosen, which a custom agent
/// must never get unless it names it.
fn add_default_credential(w: &World) {
    let mut c = Command::new(common::BIN)
        .args(["cred", "add", "github", "--preset", "github"])
        .env("DINE_HOME", &w.d.home)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    c.stdin
        .take()
        .unwrap()
        .write_all(b"placeholder-gh\n")
        .unwrap();
    assert!(c.wait().unwrap().success());
    assert!(
        w.d.cli(&["cred", "default", "github", "on"])
            .status
            .success()
    );
}

async fn ok(w: &World, req: Request) {
    match w.d.request(req).await {
        Response::Ok => {}
        other => panic!("{other:?}\n{}", w.d.log()),
    }
}

async fn start(w: &World, id: &str, prompt: Option<&str>) -> Result<AgentId, String> {
    match w
        .d
        .request(Request::AgentDefStart {
            id: id.into(),
            prompt: prompt.map(str::to_owned),
            files: vec![],
        })
        .await
    {
        Response::Created { agent, .. } => Ok(agent),
        Response::Error { message } => Err(message),
        other => panic!("{other:?}"),
    }
}

/// What the sandbox of `id` was given: its policy, its boot flags and its
/// agent's launch line.
async fn given(w: &World, id: &AgentId) -> (dine_proto::Policy, String, String) {
    w.wait_running(id).await;
    let (ws, a) = w.d.agent(id).await;
    assert_eq!(a.harness, Harness::Preset { id: "pi".into() });
    let name = id.workspace.sandbox_name();
    let calls = std::fs::read_to_string(w.msb.join("calls")).unwrap();
    let boot = calls
        .lines()
        .find(|l| l.starts_with("restore ") && l.contains(&name))
        .unwrap()
        .to_owned();
    let launch = w
        .launches()
        .into_iter()
        .find(|l| l.starts_with(&format!("launch {id} ")))
        .unwrap();
    (ws.policy, boot, launch)
}

fn assert_locked(policy: &dine_proto::Policy, boot: &str, launch: &str) {
    let d = def();
    assert_eq!(
        policy.credentials, d.credentials,
        "exactly its credentials, not the defaults"
    );
    assert_eq!(policy.network, d.network);
    assert!(boot.contains("--net-default deny"), "{boot}");
    assert!(
        boot.contains("--net-rule allow@gmail.googleapis.com"),
        "{boot}"
    );
    assert!(
        !boot.contains("allow@public"),
        "only the listed hosts: {boot}"
    );
    assert!(launch.contains("--model local/model-a"), "{launch}");
    assert!(launch.contains("--append-system-prompt"), "{launch}");
}

#[tokio::test]
async fn a_start_gets_exactly_the_definitions_settings_and_is_kept_as_a_run() {
    let w = World::start_with(vec![("DINE_SANDBOX_MEMORY".into(), "256M".into())]);
    w.add_credential();
    add_default_credential(&w);
    ok(
        &w,
        Request::AgentDefSave {
            def: Box::new(def()),
        },
    )
    .await;

    let agent = start(&w, "mail-check", Some("only the work inbox"))
        .await
        .unwrap();
    let (policy, boot, launch) = given(&w, &agent).await;
    assert_locked(&policy, &boot, &launch);
    assert!(
        launch.ends_with("only the work inbox "),
        "the starter's prompt: {launch}"
    );

    // The start is a run of the definition, so its answer gets a page.
    match w.d.request(Request::AgentDefList).await {
        Response::AgentDefs { defs, runs, .. } => {
            assert!(defs.iter().any(|d| d.id == "mail-check"));
            let r = runs
                .iter()
                .find(|r| r.agent.as_ref() == Some(&agent))
                .unwrap();
            assert_eq!(r.schedule, "agent:mail-check");
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn the_built_in_example_waits_for_a_credential_and_starts_once_given_one() {
    let w = World::start_with(vec![("DINE_SANDBOX_MEMORY".into(), "256M".into())]);
    w.add_credential();
    let e = start(&w, "inbox-triage", None).await.unwrap_err();
    assert!(e.contains("cannot start yet"), "{e}");

    // A client cannot clear what it needs by sending no setup text.
    let mut sneaky = inbox_triage();
    sneaky.setup = None;
    ok(
        &w,
        Request::AgentDefSave {
            def: Box::new(sneaky),
        },
    )
    .await;
    assert!(start(&w, "inbox-triage", None).await.is_err());

    // Any credential is not enough: it needs a Google (OAuth) one.
    let mut given = inbox_triage();
    given.credentials = vec!["anthropic".into()];
    ok(
        &w,
        Request::AgentDefSave {
            def: Box::new(given.clone()),
        },
    )
    .await;
    assert!(start(&w, "inbox-triage", None).await.is_err());

    store_oauth(&w);
    given.credentials = vec!["anthropic".into(), "google".into()];
    ok(
        &w,
        Request::AgentDefSave {
            def: Box::new(given),
        },
    )
    .await;
    let agent = start(&w, "inbox-triage", None).await.unwrap();
    w.wait_running(&agent).await;
}

#[tokio::test]
async fn a_schedule_of_a_custom_agent_runs_it_with_exactly_its_settings() {
    let w = World::start_with(vec![("DINE_SANDBOX_MEMORY".into(), "256M".into())]);
    w.add_credential();
    add_default_credential(&w);
    ok(
        &w,
        Request::AgentDefSave {
            def: Box::new(def()),
        },
    )
    .await;
    let me = w.d.machine().await.id;
    let s = Schedule {
        id: "s1".into(),
        name: "Morning mail".into(),
        machine: me,
        target: Target {
            repos: vec!["https://github.com/example/ignored".into()],
            harness: Harness::Claude,
            prompt: String::new(),
            // Ignored: the definition decides.
            credentials: None,
            machine: None,
            size: None,
            keep: Keep::All,
            network: None,
            agent_def: Some("mail-check".into()),
            delegate: 0,
            browser_profiles: vec![],
            bare: None,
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
    ok(
        &w,
        Request::ScheduleSave {
            schedule: Box::new(s),
        },
    )
    .await;
    ok(&w, Request::ScheduleRunNow { id: "s1".into() }).await;
    let deadline = Instant::now() + Duration::from_secs(60);
    let agent = loop {
        if let Response::Schedules { runs, .. } = w.d.request(Request::ScheduleList).await
            && let Some(r) = runs.iter().find(|r| r.schedule == "s1")
        {
            assert_ne!(
                r.status,
                RunStatus::Failed,
                "{:?}\n{}",
                r.message,
                w.d.log()
            );
            if let Some(a) = &r.agent {
                break a.clone();
            }
        }
        assert!(
            Instant::now() < deadline,
            "the run never started\n{}",
            w.d.log()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let (policy, boot, launch) = given(&w, &agent).await;
    assert_locked(&policy, &boot, &launch);
    assert!(
        launch.contains(&def().prompt),
        "the definition's prompt: {launch}"
    );
    let (ws, _) = w.d.agent(&agent).await;
    assert_eq!(ws.state, SandboxState::Running);
    assert!(
        !ws.projects.iter().any(|p| p == "ignored"),
        "{:?}",
        ws.projects
    );
}

#[tokio::test]
async fn the_cli_saves_a_definition_and_shows_dineds_warnings() {
    let w = World::start_with(vec![]);
    w.add_credential();
    let out = w.d.cli(&[
        "agents",
        "set",
        "mail",
        "--name",
        "Mail",
        "--agent",
        "pi",
        "--model",
        "local/model-a",
        "--cred",
        "anthropic",
        "--net",
        "only",
        "--allow",
        "gmail.googleapis.com",
        "--untrusted",
        "on",
        "--prompt",
        "what needs me?",
    ]);
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{said}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(said.contains("note: Only listed hosts"), "{said}");
    match w.d.request(Request::AgentDefList).await {
        Response::AgentDefs { defs, .. } => {
            let d = defs.iter().find(|d| d.id == "mail").unwrap();
            assert_eq!(d.harness, Harness::Preset { id: "pi".into() });
            assert_eq!(d.model.as_deref(), Some("local/model-a"));
            assert_eq!(d.credentials, vec!["anthropic"]);
            assert!(d.network.allowlist && d.untrusted_input && !d.delegate);
        }
        other => panic!("{other:?}"),
    }
    // Changing one thing keeps the rest.
    assert!(
        w.d.cli(&["agents", "set", "mail", "--net", "open"])
            .status
            .success()
    );
    let ls = String::from_utf8_lossy(&w.d.cli(&["agents", "ls"]).stdout).into_owned();
    assert!(ls.contains("pi on local/model-a"), "{ls}");
    assert!(
        ls.contains("warning: It reads untrusted content and can reach the whole internet"),
        "{ls}"
    );
}

#[tokio::test]
async fn dine_workflows_is_another_name_for_dine_agents() {
    let w = World::start_with(vec![]);
    let agents = w.d.cli(&["agents", "ls"]);
    let workflows = w.d.cli(&["workflows", "ls"]);
    assert!(
        workflows.status.success(),
        "{}",
        String::from_utf8_lossy(&workflows.stderr)
    );
    assert_eq!(workflows.stdout, agents.stdout);
    assert!(String::from_utf8_lossy(&agents.stdout).contains("Inbox triage"));
}

/// An OAuth credential as dined keeps it, with an access token that lasts
/// an hour, so no refresh is due. Returns it as stored.
fn store_oauth(w: &World) -> dine::vault::Credential {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let c = dine::vault::Credential {
        name: "google".into(),
        env: "GOOGLE_WORKSPACE_CLI_TOKEN".into(),
        hosts: vec!["gmail.googleapis.com".into(), "www.googleapis.com".into()],
        value: "placeholder-access".into(),
        headers: vec!["Authorization".into()],
        oauth: Some(dine::oauth::Refresh {
            token_url: "https://oauth2.example/token".into(),
            client_id: "client-1".into(),
            client_secret: "placeholder-client-secret".into(),
            refresh_token: "placeholder-refresh".into(),
            scopes: vec!["https://www.googleapis.com/auth/gmail.readonly".into()],
            expires: now + 3600,
            error: None,
            refused: false,
            ..Default::default()
        }),
        ..Default::default()
    };
    common::state_db(&w.d.home).credential_put(&c).unwrap();
    c
}

#[tokio::test]
async fn an_oauth_credential_reaches_the_sandbox_only_as_a_header_placeholder_and_is_handed_over_live()
 {
    let w = World::start_with(vec![("DINE_SANDBOX_MEMORY".into(), "256M".into())]);
    let cred = store_oauth(&w);
    let mut d = def();
    d.credentials = vec!["google".into()];
    d.model = None;
    ok(&w, Request::AgentDefSave { def: Box::new(d) }).await;

    // Clients see the scopes, never a token.
    match w.d.request(Request::CredList).await {
        Response::Credentials { credentials } => {
            let c = credentials.iter().find(|c| c.id == "google").unwrap();
            assert_eq!(c.oauth.as_ref().unwrap().scopes.len(), 1);
            let text = serde_json::to_string(c).unwrap();
            assert!(!text.contains("placeholder-"), "{text}");
        }
        other => panic!("{other:?}"),
    }

    let agent = start(&w, "mail-check", None).await.unwrap();
    w.wait_running(&agent).await;
    let name = agent.workspace.sandbox_name();
    // At boot: a secret bound to the Authorization header of Google's hosts,
    // and the variable gws reads holding its placeholder. msb is given no
    // rule for www.googleapis.com: dine's API guard puts the token in there,
    // the current one at every call, in the same header.
    let calls = std::fs::read_to_string(w.msb.join("calls")).unwrap();
    let boot = calls
        .lines()
        .find(|l| l.starts_with(&format!("modify {name}")) && l.contains("--env"))
        .unwrap_or_else(|| panic!("{calls}"));
    assert!(
        boot.contains(":headers=[Authorization],passthrough=*@gmail.googleapis.com "),
        "{boot}"
    );
    assert!(!boot.contains("www.googleapis.com"), "{boot}");
    let (ws, _) = w.d.agent(&agent).await;
    let guarded: Vec<_> = dine::policy::guard_swaps(&ws.policy, std::slice::from_ref(&cred))
        .unwrap()
        .into_iter()
        .map(|s| (s.host, s.real, s.headers, s.paths))
        .collect();
    assert_eq!(
        guarded,
        [(
            "www.googleapis.com".to_owned(),
            cred.value.clone(),
            vec!["Authorization".to_owned()],
            Vec::<String>::new()
        )]
    );
    assert!(
        boot.contains("--env GOOGLE_WORKSPACE_CLI_TOKEN=$MSB_DINE_SECRET_"),
        "{boot}"
    );
    // Then, with the sandbox up, the current token handed over without a
    // restart: the secret's name and hosts only, so msb keeps the rest.
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let events = std::fs::read_to_string(w.msb.join("events")).unwrap_or_default();
        if let Some(rot) = events.lines().find(|l| {
            l.starts_with(&format!(
                "modify {name} --format json --secret DINE_SECRET_"
            )) && !l.contains("--env")
        }) {
            assert!(rot.ends_with("@gmail.googleapis.com"), "{rot}");
            assert!(!rot.contains("--restart"), "{rot}");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "never handed over\n{events}\n{}",
            w.d.log()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn the_cli_lists_credentials_by_account_with_the_id_last() {
    let w = World::start();
    w.add_credential();
    ok(
        &w,
        Request::AgentDefSave {
            def: Box::new(def()),
        },
    )
    .await;
    let out = |args: &[&str]| String::from_utf8_lossy(&w.d.cli(args).stdout).into_owned();
    let creds = out(&["cred", "ls"]);
    let row = creds.lines().nth(1).unwrap_or_default();
    assert!(row.starts_with("Anthropic API"), "{creds}");
    assert!(row.trim_end().ends_with(" anthropic"), "{creds}");
    let defs = out(&["workflows", "ls"]);
    let line = defs.lines().find(|l| l.starts_with("mail-check")).unwrap();
    assert!(line.contains("Anthropic API"), "{defs}");
}

#[tokio::test]
async fn a_credentials_tags_are_kept_where_it_is_and_listed_with_it() {
    let w = World::start();
    w.add_credential();
    let tags = |t: &[&str]| Request::CredTags {
        name: "anthropic".into(),
        tags: t.iter().map(|s| s.to_string()).collect(),
    };
    ok(&w, tags(&["Work", "finance", "work"])).await;
    let Response::Credentials { credentials } = w.d.request(Request::CredList).await else {
        panic!()
    };
    assert_eq!(credentials[0].tags, ["work", "finance"]);
    match w.d.request(tags(&["two words"])).await {
        Response::Error { message } => assert!(message.contains("not a tag"), "{message}"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn the_cli_tags_a_credential_and_lists_its_tags() {
    let w = World::start();
    w.add_credential();
    let run = |args: &[&str]| {
        Command::new(common::BIN)
            .args(args)
            .env("DINE_HOME", &w.d.home)
            .output()
            .unwrap()
    };
    assert!(
        run(&["cred", "tag", "anthropic", "Work", "finance"])
            .status
            .success()
    );
    let ls = String::from_utf8_lossy(&run(&["cred", "ls"]).stdout).into_owned();
    assert!(ls.lines().next().unwrap().contains("TAGS"), "{ls}");
    assert!(ls.lines().nth(1).unwrap().contains("work,finance"), "{ls}");
    // A bad tag is refused with the rule; no tags clears them.
    let bad = run(&["cred", "tag", "anthropic", "two words"]);
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("not a tag"));
    assert!(run(&["cred", "tag", "anthropic"]).status.success());
    let ls = String::from_utf8_lossy(&run(&["cred", "ls"]).stdout).into_owned();
    assert!(!ls.contains("work,finance"), "{ls}");
}

#[tokio::test]
async fn a_credential_gets_a_display_name_and_keeps_its_id() {
    let w = World::start();
    w.add_credential();
    let rename = |label: Option<&str>| Request::CredRename {
        name: "anthropic".into(),
        label: label.map(str::to_owned),
    };
    ok(&w, rename(Some("  claude-personal "))).await;
    let Response::Credentials { credentials } = w.d.request(Request::CredList).await else {
        panic!()
    };
    assert_eq!(credentials[0].id, "anthropic");
    assert_eq!(credentials[0].label.as_deref(), Some("claude-personal"));
    // Stored again with a new value: its name stays.
    w.add_credential();
    let Response::Credentials { credentials } = w.d.request(Request::CredList).await else {
        panic!()
    };
    assert_eq!(credentials[0].label.as_deref(), Some("claude-personal"));
    match w.d.request(rename(Some("two\nlines"))).await {
        Response::Error { message } => assert!(message.contains("one line"), "{message}"),
        other => panic!("{other:?}"),
    }
    match w
        .d
        .request(Request::CredRename {
            name: "nobody".into(),
            label: Some("x".into()),
        })
        .await
    {
        Response::Error { message } => assert!(message.contains("no credential"), "{message}"),
        other => panic!("{other:?}"),
    }
    // No name: back to its own words.
    ok(&w, rename(None)).await;
    let Response::Credentials { credentials } = w.d.request(Request::CredList).await else {
        panic!()
    };
    assert_eq!(credentials[0].label, None);
}

#[tokio::test]
async fn the_cli_renames_a_credential_and_lists_it_by_its_name() {
    let w = World::start();
    w.add_credential();
    let run = |args: &[&str]| {
        Command::new(common::BIN)
            .args(args)
            .env("DINE_HOME", &w.d.home)
            .output()
            .unwrap()
    };
    let out = run(&["cred", "rename", "anthropic", "claude-personal"]);
    assert!(out.status.success(), "{out:?}");
    let ls = String::from_utf8_lossy(&run(&["cred", "ls"]).stdout).into_owned();
    let row = ls.lines().nth(1).unwrap_or_default();
    assert!(row.starts_with("claude-personal"), "{ls}");
    assert!(row.trim_end().ends_with(" anthropic"), "{ls}");
    assert!(run(&["cred", "rename", "anthropic", ""]).status.success());
    let ls = String::from_utf8_lossy(&run(&["cred", "ls"]).stdout).into_owned();
    assert!(!ls.contains("claude-personal"), "{ls}");
}

/// New agent prefilled from a workflow: a plain start with the workflow's
/// model, instructions and memory, its definition untouched.
#[tokio::test]
async fn a_plain_start_takes_a_workflows_model_instructions_and_size() {
    let w = World::start();
    w.add_credential();
    let created =
        w.d.request(Request::New {
            projects: vec![],
            agent: dine_proto::AgentSpec {
                harness: dine_proto::Harness::Claude,
                prompt: Some("check the inbox".into()),
            },
            credentials: Some(vec!["anthropic".into()]),
            files: vec![],
            network: None,
            delegate: 0,
            browser_profiles: vec![],
            bare: None,
            tune: dine_proto::StartTune {
                model: Some("claude-sonnet-5-5".into()),
                instructions: Some("Be brief.".into()),
                size: Some(dine_proto::schedule::Size {
                    cpus: None,
                    memory_mib: Some(1536),
                }),
                resume: None,
                sign_in: false,
                effort: None,
                place: Default::default(),
                github: None,
            },
        })
        .await;
    let Response::Created { agent, .. } = created else {
        panic!("{created:?}");
    };
    w.wait_running(&agent).await;
    let launch = w.launches().join("\n");
    assert!(launch.contains("--model claude-sonnet-5-5"), "{launch}");
    assert!(launch.contains("Be brief."), "{launch}");
    let (ws, _) = w.d.agent(&agent).await;
    assert_eq!(ws.policy.memory_mib, 1536);
}

/// `dine new` takes the model, instructions and size New agent sets.
#[tokio::test]
async fn dine_new_takes_a_model_instructions_and_size() {
    let w = World::start();
    w.add_credential();
    let agent = w.d.new_agent(&[
        "check the inbox",
        "--agent",
        "claude",
        "--cred",
        "anthropic",
        "--model",
        "claude-sonnet-5-5",
        "--instructions",
        "Be brief.",
        "--memory",
        "1536M",
        "--cpus",
        "1",
    ]);
    w.wait_running(&agent).await;
    let launch = w.launches().join("\n");
    assert!(launch.contains("--model claude-sonnet-5-5"), "{launch}");
    assert!(launch.contains("Be brief."), "{launch}");
    let (ws, _) = w.d.agent(&agent).await;
    assert_eq!((ws.policy.memory_mib, ws.policy.cpus), (1536, 1));
}

/// `dine new URL#BRANCH` clones that branch, as New agent's branch field does.
#[tokio::test]
async fn dine_new_clones_the_branch_after_the_hash() {
    let w = World::start();
    w.add_credential();
    let agent = w.d.new_agent(&[
        "https://github.com/octocat/widget#fix-login",
        "fix it",
        "--agent",
        "claude",
        "--cred",
        "anthropic",
    ]);
    w.wait_running(&agent).await;
    let ev = w.events().join("\n");
    assert!(
        ev.lines().any(
            |l| l.starts_with("clone https://github.com/octocat/widget ")
                && l.ends_with(" branch fix-login")
        ),
        "{ev}"
    );
    // A name git would refuse never reaches git.
    let out = w.d.run(
        &[
            "new",
            "https://github.com/octocat/widget#-x",
            "--agent",
            "claude",
            "--no-attach",
        ],
        "",
    );
    assert!(!out.status.success(), "{out:?}");
}

/// `dine new --file PATH` sends the file with the start, as New agent's
/// attachments: it is in the sandbox before the agent starts, and the
/// prompt names it.
#[tokio::test]
async fn dine_new_sends_files_with_the_start() {
    let w = World::start();
    w.add_credential();
    let dir = std::env::temp_dir().join(format!("dine-attach-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("report.csv");
    // Past one upload chunk, so it goes up in parts.
    let body: Vec<u8> = (0..(2 * 1024 * 1024 + 300))
        .map(|i| (i % 251) as u8)
        .collect();
    std::fs::write(&file, &body).unwrap();
    let agent = w.d.new_agent(&[
        "summarise the attached file",
        "--agent",
        "claude",
        "--cred",
        "anthropic",
        "--file",
        file.to_str().unwrap(),
    ]);
    w.wait_running(&agent).await;
    let events = w.events();
    let placed = events.iter().position(|e| e.starts_with("file "));
    let launch = events.iter().position(|e| e.starts_with("launch "));
    assert!(placed.is_some() && placed < launch, "{events:?}");
    let path = events[placed.unwrap()]
        .trim_start_matches("file ")
        .to_owned();
    assert!(path.ends_with("report.csv"), "{path}");
    assert_eq!(
        std::fs::read(w.guest(&agent).join(path.trim_start_matches('/'))).unwrap(),
        body
    );
    assert!(events[launch.unwrap()].contains(&path), "{events:?}");
    // A file that is not there fails before anything starts.
    let out = w.d.run(
        &[
            "new",
            "x",
            "--agent",
            "claude",
            "--file",
            "/nonexistent/x",
            "--no-attach",
        ],
        "",
    );
    assert!(!out.status.success());
    let _ = std::fs::remove_dir_all(&dir);
}
