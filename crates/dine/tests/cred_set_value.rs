//! Replacing a stored token in place (`Request::CredSetValue`): a token
//! expires or is rotated, and its owner pastes the new one. The credential
//! keeps its id, variable, hosts, headers, name, tags and default; every
//! sandbox granted it keeps the grant and sends the new value from its
//! next connection on, with no restart. The value is never sent back or
//! logged. Real dineds driving the stand-in msb (`common::fake`), whose
//! `vms/<name>/values` is what msb's proxy swaps each placeholder for.

use crate::common;
use common::fake::{PROMPT, World};
use common::fleet::fleet_with;
use dine_proto::control::Secret;
use dine_proto::{AgentId, CredentialInfo, Request, Response, SandboxState};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// What `World::add_credential` stores.
const OLD: &str = "placeholder-test-value";
const NEW: &str = "sk-ant-api03-rotated-5e7b19c2";
const ENV: &str = "ANTHROPIC_API_KEY";

fn set_value(name: &str, value: &str) -> Request {
    Request::CredSetValue {
        name: name.into(),
        value: Secret(value.into()),
    }
}

fn vm(w: &World, id: &AgentId) -> PathBuf {
    w.msb.join("vms").join(id.workspace.sandbox_name())
}

/// What msb's proxy puts in place of the placeholder of variable `env` in
/// the running VM in `vm`.
fn swapped(vm: &Path, env: &str) -> Option<String> {
    let active = std::fs::read_to_string(vm.join("active")).ok()?;
    let secret = active.lines().find_map(|l| {
        let f: Vec<&str> = l.split('\t').collect();
        (f.len() >= 3 && f[0] == "E" && f[1] == env)
            .then(|| f[2].trim_start_matches("$MSB_").to_owned())
    })?;
    let values = std::fs::read_to_string(vm.join("values")).ok()?;
    values
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .find(|(n, _)| *n == secret)
        .map(|(_, v)| v.to_owned())
}

async fn until_swapped(vm: &Path, env: &str, want: &str, log: impl Fn() -> String) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if swapped(vm, env).as_deref() == Some(want) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the running sandbox swaps {:?} for ${env}, not the new value\n{}",
            swapped(vm, env),
            log()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn running(d: &common::Dine, id: &AgentId) {
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let (w, _) = d.agent(id).await;
        assert_ne!(w.state, SandboxState::Failed, "{:?}\n{}", w.detail, d.log());
        if w.state == SandboxState::Running {
            return;
        }
        assert!(Instant::now() < deadline, "{w:?}\n{}", d.log());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn listed(r: Response, name: &str) -> CredentialInfo {
    match r {
        Response::Credentials { credentials } => credentials
            .into_iter()
            .find(|c| c.id == name)
            .unwrap_or_else(|| panic!("{name} is not listed")),
        other => panic!("{other:?}"),
    }
}

fn shown(r: &Response, value: &str) -> bool {
    serde_json::to_string(r).unwrap().contains(value)
}

/// Every file under `dir` that holds `needle` in plain text.
fn holding(dir: &Path, needle: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(holding(&p, needle));
        } else if std::fs::read(&p)
            .is_ok_and(|b| b.windows(needle.len()).any(|w| w == needle.as_bytes()))
        {
            out.push(p);
        }
    }
    out
}

/// The owner pastes a new token for a credential a running sandbox holds:
/// the sandbox keeps its grant and swaps in the new value without a
/// restart; everything else about the credential stays; the old value is
/// gone from the database; neither value is in any answer or the log.
#[tokio::test]
async fn a_new_value_replaces_the_old_in_place_and_reaches_a_running_sandbox() {
    let w = World::start();
    w.add_credential();
    for r in [
        Request::CredTags {
            name: "anthropic".into(),
            tags: vec!["work".into()],
        },
        Request::CredRename {
            name: "anthropic".into(),
            label: Some("claude-work".into()),
        },
        Request::CredDefault {
            name: "anthropic".into(),
            on: true,
        },
    ] {
        assert_eq!(w.d.request(r).await, Response::Ok, "{}", w.d.log());
    }
    let before = listed(w.d.request(Request::CredList).await, "anthropic");
    let id =
        w.d.new_agent(&[PROMPT, "--agent", common::SHELL, "--cred", "anthropic"]);
    running(&w.d, &id).await;
    let vm = vm(&w, &id);
    until_swapped(&vm, ENV, OLD, || w.d.log()).await;
    let boots = std::fs::read_to_string(w.msb.join("events")).unwrap_or_default();

    let r = w.d.request(set_value("anthropic", NEW)).await;
    assert_eq!(r, Response::Ok, "{}", w.d.log());

    until_swapped(&vm, ENV, NEW, || w.d.log()).await;
    let (ws, _) = w.d.agent(&id).await;
    assert_eq!(ws.state, SandboxState::Running);
    assert_eq!(ws.policy.credentials, ["anthropic"], "the grant was kept");
    let events = std::fs::read_to_string(w.msb.join("events")).unwrap_or_default();
    assert_eq!(
        events[boots.len()..]
            .lines()
            .filter(|l| l.starts_with("start") || l.contains("--restart"))
            .count(),
        0,
        "the sandbox was restarted: {events}"
    );

    let list = w.d.request(Request::CredList).await;
    assert!(!shown(&list, NEW) && !shown(&list, OLD), "{list:?}");
    let after = listed(list, "anthropic");
    assert_eq!(after.id, before.id);
    assert_eq!(after.env, before.env);
    assert_eq!(after.hosts, before.hosts);
    assert_eq!(after.headers, before.headers);
    assert_eq!(after.tags, ["work"]);
    assert_eq!(after.label.as_deref(), Some("claude-work"));
    assert!(after.grant_by_default);

    let stored = dine::vault::Vault::on(common::state_db(&w.d.home))
        .list()
        .unwrap()
        .into_iter()
        .find(|c| c.name == "anthropic")
        .unwrap();
    assert_eq!(stored.value, NEW);
    for v in [NEW, OLD] {
        assert_eq!(
            holding(&w.d.home, v),
            Vec::<PathBuf>::new(),
            "{v} on disk in plain text"
        );
        assert!(!w.d.log().contains(v), "{v} in the log");
    }
}

/// Only a token is replaced this way; the rest sign in again or are added
/// anew. A missing name, an empty value and one with a line break are
/// refused, and nothing changes.
#[tokio::test]
async fn what_cannot_be_replaced_is_refused_and_left_as_it_was() {
    let w = World::start();
    w.add_credential();
    for (req, why) in [
        (set_value("nope", NEW), "no credential named nope"),
        (set_value("anthropic", "  "), "empty"),
        (set_value("anthropic", "a\nb"), "line break"),
    ] {
        match w.d.request(req).await {
            Response::Error { message } => {
                assert!(message.contains(why), "{message}");
                assert!(!message.contains("a\nb"), "{message}");
            }
            other => panic!("{other:?}"),
        }
    }
    dine::vault::Vault::on(common::state_db(&w.d.home))
        .add(dine::vault::Credential {
            name: "gmail".into(),
            env: "GOOGLE_WORKSPACE_CLI_TOKEN".into(),
            hosts: vec!["gmail.googleapis.com".into()],
            headers: vec!["Authorization".into()],
            value: "ya29.access-placeholder".into(),
            oauth: Some(dine::oauth::Refresh {
                token_url: "https://oauth2.example/token".into(),
                client_id: "1234-abc.apps.googleusercontent.com".into(),
                client_secret: "client-secret-placeholder".into(),
                refresh_token: "1//refresh-placeholder".into(),
                expires: u64::MAX / 2,
                ..Default::default()
            }),
            ..Default::default()
        })
        .unwrap();
    match w.d.request(set_value("gmail", NEW)).await {
        Response::Error { message } => assert!(message.contains("sign"), "{message}"),
        other => panic!("{other:?}"),
    }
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
    assert_eq!(value("anthropic"), OLD);
    assert_eq!(value("gmail"), "ya29.access-placeholder");
}

/// Asked on a worker, the value is replaced on the control plane, the one
/// place it is kept, and the worker's running sandbox holding it sends the
/// new value without a restart.
#[tokio::test]
async fn replaced_from_a_worker_it_changes_on_the_control_plane_and_reaches_the_workers_sandbox() {
    let f = fleet_with(|_| {}, |_| {});
    f.cp.add_credential();
    let id = common::device::new_on_worker(
        &f,
        &[PROMPT, "--agent", common::SHELL, "--cred", "anthropic"],
    )
    .await;
    running(&f.worker.d, &id).await;
    let vm = vm(&f.worker, &id);
    let logs = || {
        format!(
            "--- worker ---\n{}\n--- control plane ---\n{}",
            f.worker.d.log(),
            f.cp.d.log()
        )
    };
    until_swapped(&vm, ENV, OLD, logs).await;

    // Unsigned, from the worker's own socket: refused, the worker changes
    // nothing on the control plane for anyone. A device's request, passed
    // on by the worker, is taken.
    let r = f.worker.d.request(set_value("anthropic", NEW)).await;
    assert!(matches!(r, Response::Error { .. }), "{r:?}");
    let device = common::device::add(&f).await;
    let signed = common::device::signed(&device, f.keys[1], &set_value("anthropic", NEW));
    let r = common::device::send(&device, &f.worker.d, f.keys[1], &signed).await;
    assert_eq!(r, Response::Ok, "{}", logs());

    until_swapped(&vm, ENV, NEW, logs).await;
    let (ws, _) = f.worker.d.agent(&id).await;
    assert_eq!(ws.policy.credentials, ["anthropic"]);
    let stored = dine::vault::Vault::on(common::state_db(&f.cp.d.home))
        .list()
        .unwrap()
        .into_iter()
        .find(|c| c.name == "anthropic")
        .unwrap();
    assert_eq!(stored.value, NEW);
    for v in [NEW, OLD] {
        assert!(
            !f.worker.d.log().contains(v) && !f.cp.d.log().contains(v),
            "{v} in a log"
        );
        assert_eq!(
            holding(&f.worker.d.home, v),
            Vec::<PathBuf>::new(),
            "{v} on the worker's disk"
        );
        assert_eq!(
            holding(&f.cp.d.home.join("data"), v),
            Vec::<PathBuf>::new(),
            "{v} on the control plane's disk"
        );
    }
}

/// `dine cred update NAME` reads the new value from stdin, never from its
/// arguments, and changes only the value.
#[tokio::test]
async fn the_cli_replaces_a_value_read_from_stdin_only() {
    let w = World::start();
    w.add_credential();
    let refused = w.d.run(&["cred", "update", "anthropic", NEW], "");
    assert!(
        !refused.status.success(),
        "a value in the arguments was taken"
    );
    let out =
        w.d.run(&["cred", "update", "anthropic"], &format!("{NEW}\n"));
    assert!(
        out.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&out.stderr),
        w.d.log()
    );
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(said.contains("anthropic") && !said.contains(NEW), "{said}");
    let stored = dine::vault::Vault::on(common::state_db(&w.d.home))
        .list()
        .unwrap()
        .into_iter()
        .find(|c| c.name == "anthropic")
        .unwrap();
    assert_eq!(stored.value, NEW);
    assert_eq!(stored.env, ENV);
}

/// A `claude setup-token` token reaches a sandbox as two secrets: the
/// whole token, and the part after its public prefix for agents that read
/// the prefix themselves (`presets::SPLIT_SECRETS`). Both swap in the new
/// token's parts.
#[tokio::test]
async fn a_replaced_claude_token_reaches_both_of_its_secrets() {
    let w = World::start();
    let add = w.d.run(
        &["cred", "add", "claude", "--preset", "claude"],
        "sk-ant-oat01-old-placeholder-7d1e\n",
    );
    assert!(
        add.status.success(),
        "{}",
        String::from_utf8_lossy(&add.stderr)
    );
    let id =
        w.d.new_agent(&[PROMPT, "--agent", common::SHELL, "--cred", "claude"]);
    running(&w.d, &id).await;
    let vm = vm(&w, &id);
    until_swapped(
        &vm,
        "REST_OF_CLAUDE_CODE_OAUTH_TOKEN",
        "old-placeholder-7d1e",
        || w.d.log(),
    )
    .await;
    let r =
        w.d.request(set_value("claude", "sk-ant-oat01-new-placeholder-02bf"))
            .await;
    assert_eq!(r, Response::Ok, "{}", w.d.log());
    until_swapped(
        &vm,
        "CLAUDE_CODE_OAUTH_TOKEN",
        "sk-ant-oat01-new-placeholder-02bf",
        || w.d.log(),
    )
    .await;
    until_swapped(
        &vm,
        "REST_OF_CLAUDE_CODE_OAUTH_TOKEN",
        "new-placeholder-02bf",
        || w.d.log(),
    )
    .await;
}
