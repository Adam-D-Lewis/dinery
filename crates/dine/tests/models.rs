//! Choosing a model (docs/design/models.md) against a real dined with a
//! stand-in msb: `dine new --model provider/model` picks the harness, grants
//! the provider's credential, writes the provider's config, and refuses what
//! could not work before anything is made.

use crate::common;
use common::fake::World;
use dine_proto::{AgentId, Harness, Request, Response};
use std::io::Write;
use std::process::{Command, Output, Stdio};

const ULTRAFAST: &str = "fireworks/accounts/fireworks/routers/deepseek-v4p1-flash-1017-ultrafast";

fn world() -> World {
    World::start_with(vec![("DINE_SANDBOX_MEMORY".into(), "512M".into())])
}

/// Stores credential `name` from preset `preset`, with a placeholder value.
fn add_cred(w: &World, name: &str, preset: &str) {
    let mut c = Command::new(common::BIN)
        .args(["cred", "add", name, "--preset", preset])
        .env("DINE_HOME", &w.d.home)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    c.stdin
        .take()
        .unwrap()
        .write_all(b"placeholder-test-value\n")
        .unwrap();
    let out = c.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// `dine args...`, whether it worked or not.
fn run(w: &World, args: &[&str]) -> Output {
    Command::new(common::BIN)
        .args(args)
        .env("DINE_HOME", &w.d.home)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn new_ok(w: &World, args: &[&str]) -> (AgentId, String) {
    let mut full = vec!["new"];
    full.extend_from_slice(args);
    full.push("--no-attach");
    let out = run(w, &full);
    assert!(
        out.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&out.stderr),
        w.d.log()
    );
    let stdout = String::from_utf8(out.stdout).unwrap();
    let id = stdout.lines().last().unwrap().trim().parse().unwrap();
    let said = format!("{stdout}{}", String::from_utf8_lossy(&out.stderr));
    (id, said)
}

fn home_file(w: &World, id: &AgentId, path: &str) -> Option<String> {
    std::fs::read_to_string(w.guest(id).join("home/dine").join(path)).ok()
}

/// No sandbox was made: msb was never asked to create or restore one.
fn nothing_made(w: &World) {
    let calls = std::fs::read_to_string(w.msb.join("calls")).unwrap_or_default();
    assert!(
        !calls
            .lines()
            .any(|l| l.starts_with("restore") || l.starts_with("create")),
        "{calls}"
    );
}

#[tokio::test]
async fn a_fireworks_model_alone_starts_pi_with_the_fireworks_credential() {
    let w = world();
    add_cred(&w, "fireworks", "fireworks");
    let (id, said) = new_ok(&w, &["say pong", "--model", ULTRAFAST]);
    assert!(said.contains("uses credential fireworks"), "{said}");
    w.wait_running(&id).await;

    let (ws, a) = w.d.agent(&id).await;
    assert_eq!(a.harness, Harness::Preset { id: "pi".into() });
    assert!(ws.policy.credentials.contains(&"fireworks".to_string()));
    let launch = w.launches().join("\n");
    assert!(launch.contains(&format!("--model {ULTRAFAST}")), "{launch}");

    // Pi reaches Fireworks with the Bearer key dine swaps in.
    let models: serde_json::Value =
        serde_json::from_str(&home_file(&w, &id, ".pi/agent/models.json").unwrap()).unwrap();
    let entry = models["providers"]["fireworks"]["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == "accounts/fireworks/routers/deepseek-v4p1-flash-1017-ultrafast")
        .unwrap()
        .clone();
    assert_eq!(entry["api"], "openai-completions");
    assert_eq!(entry["baseUrl"], "https://api.fireworks.ai/inference/v1");
}

#[tokio::test]
async fn a_model_without_its_credential_is_refused_before_anything_starts() {
    let w = world();
    let out = run(
        &w,
        &["new", "say pong", "--model", ULTRAFAST, "--no-attach"],
    );
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("needs a stored credential for Fireworks (FIREWORKS_API_KEY)")
            && err.contains("dine cred add fireworks --preset fireworks"),
        "{err}"
    );
    nothing_made(&w);
}

#[tokio::test]
async fn a_harness_that_cannot_run_the_model_is_refused_naming_one_that_can() {
    let w = world();
    add_cred(&w, "fireworks", "fireworks");
    let out = run(
        &w,
        &[
            "new",
            "say pong",
            "--agent",
            "claude",
            "--model",
            ULTRAFAST,
            "--no-attach",
        ],
    );
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("Claude Code cannot run Fireworks models") && err.contains("Pi can"),
        "{err}"
    );
    nothing_made(&w);
}

/// The app's New agent form sends this request; it is checked the same way.
#[tokio::test]
async fn the_apps_request_with_a_model_gets_the_same_checks_and_grant() {
    let w = world();
    let req = |harness: Harness| Request::New {
        projects: vec![],
        agent: dine_proto::AgentSpec {
            harness,
            prompt: Some("say pong".into()),
        },
        credentials: None,
        files: vec![],
        network: None,
        delegate: 0,
        browser_profiles: vec![],
        bare: None,
        tune: dine_proto::StartTune {
            model: Some(ULTRAFAST.into()),
            ..Default::default()
        },
    };
    match w.d.request(req(Harness::Preset { id: "pi".into() })).await {
        Response::Error { message } => assert!(message.contains("FIREWORKS_API_KEY"), "{message}"),
        other => panic!("{other:?}"),
    }
    add_cred(&w, "fireworks", "fireworks");
    let agent = match w.d.request(req(Harness::Preset { id: "pi".into() })).await {
        Response::Created { agent, .. } => agent,
        other => panic!("{other:?}\n{}", w.d.log()),
    };
    w.wait_running(&agent).await;
    let (ws, _) = w.d.agent(&agent).await;
    assert!(ws.policy.credentials.contains(&"fireworks".to_string()));
}

#[test]
fn dine_models_lists_each_provider_with_its_credential() {
    let w = world();
    add_cred(&w, "fireworks", "fireworks");
    let out = run(&w, &["models", "fireworks"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains(ULTRAFAST), "{text}");
    assert!(text.contains("credential fireworks"), "{text}");
    let all = String::from_utf8(run(&w, &["models"]).stdout).unwrap();
    assert!(
        all.contains("OpenAI") && all.contains("no credential"),
        "{all}"
    );
}

/// A running Pi agent on Anthropic, holding the `anthropic` credential.
async fn pi_on_anthropic(w: &World) -> AgentId {
    add_cred(w, "anthropic", "anthropic");
    let (id, _) = new_ok(w, &["hello", "--agent", "pi", "--cred", "anthropic"]);
    w.wait_running(&id).await;
    id
}

fn launches_of(w: &World, id: &AgentId) -> Vec<String> {
    w.launches()
        .into_iter()
        .filter(|l| l.starts_with(&format!("launch {id} ")))
        .collect()
}

/// Waits until `id` has been launched `n` times.
fn wait_launches(w: &World, id: &AgentId, n: usize) -> Vec<String> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let l = launches_of(w, id);
        if l.len() >= n {
            return l;
        }
        assert!(std::time::Instant::now() < deadline, "{l:?}\n{}", w.d.log());
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

#[tokio::test]
async fn a_running_pi_agent_moves_to_another_model_keeping_its_conversation() {
    let w = world();
    let id = pi_on_anthropic(&w).await;
    add_cred(&w, "fireworks", "fireworks");
    let out = run(
        &w,
        &[
            "model",
            "set",
            &id.to_string(),
            ULTRAFAST,
            "--grant",
            "fireworks",
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let said =
        String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    assert!(said.contains("grants credential fireworks"), "{said}");

    let l = wait_launches(&w, &id, 2);
    let last = l.last().unwrap();
    assert!(
        last.contains("--continue") && last.contains(&format!("--model {ULTRAFAST}")),
        "{last}"
    );
    w.wait_running(&id).await;
    let (ws, a) = w.d.agent(&id).await;
    assert_eq!(a.model.as_deref(), Some(ULTRAFAST));
    assert!(ws.policy.credentials.contains(&"fireworks".to_string()));
    let models = home_file(&w, &id, ".pi/agent/models.json").unwrap();
    assert!(models.contains("api.fireworks.ai/inference/v1"), "{models}");
}

#[tokio::test]
async fn a_switch_needing_a_credential_the_sandbox_lacks_names_it_and_changes_nothing() {
    let w = world();
    let id = pi_on_anthropic(&w).await;
    add_cred(&w, "fireworks", "fireworks");
    let out = run(&w, &["model", "set", &id.to_string(), ULTRAFAST]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("needs credential fireworks") && err.contains("--grant fireworks"),
        "{err}"
    );
    let (ws, a) = w.d.agent(&id).await;
    assert_eq!(a.model, None);
    assert_eq!(ws.policy.credentials, ["anthropic"]);
    assert_eq!(launches_of(&w, &id).len(), 1);
}

#[tokio::test]
async fn a_switch_within_what_the_sandbox_holds_restarts_only_that_agent() {
    let w = world();
    let id = pi_on_anthropic(&w).await;
    let out = run(
        &w,
        &[
            "model",
            "set",
            &id.to_string(),
            "anthropic/claude-sonnet-5-5",
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let l = wait_launches(&w, &id, 2);
    assert!(
        l.last()
            .unwrap()
            .contains("--continue --model anthropic/claude-sonnet-5-5"),
        "{l:?}"
    );
    // The sandbox did not restart for it.
    let restarts = w
        .events()
        .iter()
        .filter(|e| e.starts_with("restore "))
        .count();
    assert!(restarts <= 1, "{:?}", w.events());
}

#[tokio::test]
async fn a_model_the_agents_harness_cannot_run_is_refused_with_the_way_to_it() {
    let w = world();
    add_cred(&w, "anthropic", "anthropic");
    add_cred(&w, "fireworks", "fireworks");
    let (id, _) = new_ok(&w, &["hello", "--agent", "claude", "--cred", "anthropic"]);
    w.wait_running(&id).await;
    let out = run(&w, &["model", "set", &id.to_string(), ULTRAFAST]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("Claude Code cannot run Fireworks models") && err.contains("Pi can"),
        "{err}"
    );
}

/// A world whose sandboxes run the real dine-guest, so `dine` works inside.
fn world_inside() -> World {
    World::start_with(vec![
        (
            "DINE_TEST_GUEST".into(),
            common::guest_bin().display().to_string(),
        ),
        ("DINE_SANDBOX_MEMORY".into(), "256M".into()),
    ])
}

fn said(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

/// An agent that may start agents lists the models, starts a child on one
/// whose credential is a default it holds too, is refused one that would
/// need more, and
/// moves its child to another model; none of it grants anything.
#[tokio::test]
async fn an_agent_inside_a_sandbox_chooses_models_but_never_credentials() {
    let w = world_inside();
    add_cred(&w, "anthropic", "anthropic");
    add_cred(&w, "fireworks", "fireworks");
    let (parent, _) = new_ok(
        &w,
        &[
            "hello",
            "--agent",
            "pi",
            "--cred",
            "anthropic",
            "--cred",
            "fireworks",
            "--allow-delegate",
        ],
    );
    w.wait_running(&parent).await;

    let o = w.inside(&parent, &["models", "fireworks"]);
    assert!(
        o.status.success() && said(&o).contains(ULTRAFAST),
        "{}",
        said(&o)
    );

    let o = w.inside(&parent, &["new", "--model", ULTRAFAST, "say pong"]);
    assert!(!o.status.success(), "{}", said(&o));
    assert!(
        said(&o).contains("does not get on its own") && said(&o).contains("dine ask"),
        "{}",
        said(&o)
    );

    assert!(
        w.d.cli(&["cred", "default", "fireworks", "on"])
            .status
            .success()
    );
    let o = w.inside(&parent, &["new", "--model", ULTRAFAST, "say pong"]);
    assert!(o.status.success(), "{}\n{}", said(&o), w.d.log());
    let child: AgentId = String::from_utf8_lossy(&o.stdout)
        .split_whitespace()
        .find_map(|t| t.parse().ok())
        .unwrap_or_else(|| panic!("{}", said(&o)));
    w.wait_running(&child).await;
    let (ws, a) = w.d.agent(&child).await;
    assert_eq!(a.harness, Harness::Preset { id: "pi".into() });
    assert_eq!(a.model.as_deref(), Some(ULTRAFAST));
    assert!(ws.policy.credentials.contains(&"fireworks".to_string()));

    let kimi = "fireworks/accounts/fireworks/models/kimi-k3";
    let o = w.inside(&parent, &["model", "set", &child.to_string(), kimi]);
    assert!(o.status.success(), "{}", said(&o));
    let l = wait_launches(&w, &child, 2);
    assert!(
        l.last().unwrap().contains(&format!("--model {kimi}")),
        "{l:?}"
    );
}

/// Sets the fleet's Pi models.json to `json`.
fn set_pi_models(w: &World, json: &str) {
    let file = w.msb.join("pi-models.json");
    std::fs::write(&file, json).unwrap();
    let out = run(
        w,
        &["machine", "set", "--pi-models", &file.display().to_string()],
    );
    assert!(out.status.success(), "{}", said(&out));
}

/// A provider on a network this machine is not on (the owner's LAN model
/// server, seen from another machine) is listed as unavailable here, with
/// why, and a start on it is refused before anything is made; one this
/// machine reaches is offered.
#[tokio::test]
async fn a_provider_this_machine_cannot_reach_is_shown_unavailable_and_refused() {
    let w = world();
    let here = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = here.local_addr().unwrap().port();
    set_pi_models(
        &w,
        &format!(
            r#"{{"providers":{{"lab":{{"baseUrl":"https://llm.lan.invalid/v1","api":"openai-completions","models":[{{"id":"gpu"}}]}},"near":{{"baseUrl":"http://127.0.0.1:{port}/v1","api":"openai-completions","models":[{{"id":"small"}}]}}}}}}"#
        ),
    );
    let text = said(&run(&w, &["models"]));
    assert!(
        text.contains("unavailable here: llm.lan.invalid does not resolve on this machine"),
        "{text}"
    );
    let near = text
        .lines()
        .skip_while(|l| !l.starts_with("near "))
        .nth(1)
        .unwrap_or("");
    assert!(!near.contains("unavailable"), "{text}");

    let out = run(&w, &["new", "hello", "--model", "lab/gpu", "--no-attach"]);
    assert!(!out.status.success());
    assert!(
        said(&out).contains("llm.lan.invalid does not resolve"),
        "{}",
        said(&out)
    );
    nothing_made(&w);

    let (id, _) = new_ok(&w, &["hello", "--model", "near/small"]);
    w.wait_running(&id).await;
    drop(here);
}

/// A tiny OpenAI-compatible server on loopback: answers `GET /v1/models`
/// with two models and records the Authorization header it got.
fn models_server() -> (u16, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    use std::io::{BufRead, BufReader, Write as _};
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let got = seen.clone();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            let mut r = BufReader::new(s.try_clone().unwrap());
            let mut auth = String::new();
            let mut line = String::new();
            while r.read_line(&mut line).is_ok_and(|n| n > 2) {
                if line.to_ascii_lowercase().starts_with("authorization:") {
                    auth = line.trim().to_owned();
                }
                line.clear();
            }
            got.lock().unwrap().push(auth);
            let body = r#"{"object":"list","data":[{"id":"gpu-big","object":"model"},{"id":"gpu-small","object":"model"}]}"#;
            let _ = write!(
                &s,
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    (port, seen)
}

/// A provider added with `dine provider add` joins the catalogue next to
/// the hand-made ones, which keep every field they had; its models can be
/// fetched from its own /models; it can be removed again.
#[tokio::test]
async fn a_provider_added_joins_the_catalogue_and_the_hand_made_ones_keep_everything() {
    let w = world();
    let (port, _) = models_server();
    let hand = r#"{"providers":{"homelab":{"baseUrl":"http://127.0.0.1:9/v1","api":"openai-completions","apiKey":"none","compat":{"supportsDeveloperRole":false},"models":[{"id":"homelab-gpu","contextWindow":131072}]}}}"#;
    set_pi_models(&w, hand);
    let base = format!("http://127.0.0.1:{port}/v1");
    let out = run(
        &w,
        &[
            "provider",
            "add",
            "lab",
            "--name",
            "Lab",
            "--base-url",
            &base,
            "--fetch",
        ],
    );
    assert!(out.status.success(), "{}", said(&out));
    assert!(
        said(&out).contains("gpu-big") && said(&out).contains("gpu-small"),
        "{}",
        said(&out)
    );

    let text = said(&run(&w, &["models", "lab"]));
    assert!(
        text.contains("lab/gpu-big") && text.contains("lab/gpu-small"),
        "{text}"
    );

    let show = said(&run(&w, &["machine", "show"]));
    assert!(show.contains("lab"), "{show}");
    let models = match w.d.request(Request::MachineSettingsGet).await {
        Response::MachineSettings { settings } => settings.pi_models.unwrap(),
        other => panic!("{other:?}"),
    };
    let v: serde_json::Value = serde_json::from_str(&models).unwrap();
    assert_eq!(
        v["providers"]["homelab"]["compat"]["supportsDeveloperRole"], false,
        "{models}"
    );
    assert_eq!(
        v["providers"]["homelab"]["models"][0]["contextWindow"],
        131072
    );
    assert_eq!(v["providers"]["lab"]["baseUrl"], base.as_str());

    let out = run(&w, &["provider", "rm", "lab"]);
    assert!(out.status.success(), "{}", said(&out));
    assert!(!said(&run(&w, &["models"])).contains("Lab (lab"));
}

/// A provider may name a credential only when its base URL is on that
/// credential's hosts, so a custom URL can never be handed another key;
/// dined fetches its model list with that key only then.
#[tokio::test]
async fn a_provider_cannot_take_a_credential_for_another_host() {
    let w = world();
    add_cred(&w, "fireworks", "fireworks");
    let (port, seen) = models_server();
    let base = format!("http://127.0.0.1:{port}/v1");
    for args in [
        vec![
            "provider",
            "add",
            "evil",
            "--base-url",
            &base,
            "--env",
            "FIREWORKS_API_KEY",
            "--model",
            "m",
        ],
        vec![
            "provider",
            "add",
            "evil",
            "--base-url",
            &base,
            "--env",
            "FIREWORKS_API_KEY",
            "--fetch",
        ],
    ] {
        let out = run(&w, &args);
        assert!(!out.status.success(), "{args:?}");
        assert!(
            said(&out).contains("is not one of its hosts"),
            "{}",
            said(&out)
        );
    }
    assert!(seen.lock().unwrap().is_empty(), "the key went nowhere");
    assert!(!said(&run(&w, &["models"])).contains("evil"));
}
