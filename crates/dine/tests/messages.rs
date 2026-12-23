//! `dine send AGENT "message"`: a message is kept on the machine until the
//! agent is ready for it, typed in once it is, survives dined restarts, and
//! reports when it was delivered and read. Against the stand-in `msb`.

use crate::common;
use common::fake::{PROMPT, WIDGET, World};
use dine_proto::{AgentId, AgentMessage, Request, Response};
use std::path::PathBuf;
use std::time::{Duration, Instant};

async fn up() -> (World, AgentId) {
    let w = World::start_with(vec![("DINE_MESSAGES_MS".into(), "100".into())]);
    w.add_credential();
    let id =
        w.d.new_agent(&[WIDGET, PROMPT, "--agent", "claude", "--cred", "anthropic"]);
    w.wait_running(&id).await;
    (w, id)
}

fn session(w: &World, id: &AgentId, ext: &str) -> PathBuf {
    w.guest(id).join(format!("run/sessions/{id}{ext}"))
}

fn set_status(w: &World, id: &AgentId, status: &str) {
    std::fs::write(session(w, id, ".status"), status).unwrap();
}

fn typed(w: &World, id: &AgentId) -> String {
    String::from_utf8_lossy(&std::fs::read(session(w, id, ".typed")).unwrap_or_default())
        .into_owned()
}

async fn messages(w: &World, id: &AgentId) -> Vec<AgentMessage> {
    match w.d.request(Request::Messages { agent: id.clone() }).await {
        Response::Messages { messages } => messages,
        other => panic!("{other:?}"),
    }
}

async fn until(what: &str, w: &World, mut ok: impl AsyncFnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(40);
    while !ok().await {
        assert!(
            Instant::now() < deadline,
            "{what}: {:?}\n{}",
            w.events(),
            w.d.log()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn wait_status(w: &World, id: &AgentId, status: dine_proto::AgentStatus) {
    until(&format!("status {status:?}"), w, async || {
        w.d.agent(id).await.1.status == status
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_waits_while_the_agent_works_and_is_typed_once_it_is_ready() {
    let (w, id) = up().await;
    set_status(&w, &id, "working");
    wait_status(&w, &id, dine_proto::AgentStatus::Working).await;
    let out = w.d.cli(&[
        "send",
        &id.to_string(),
        "merge tree-lines and push",
        "--no-wait",
    ]);
    assert!(out.status.success(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("queued"),
        "{out:?}"
    );
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(
        !typed(&w, &id).contains("merge tree-lines"),
        "typed while the agent worked"
    );
    let m = messages(&w, &id).await;
    assert_eq!(m.len(), 1, "{m:?}");
    assert!(m[0].delivered_ms.is_none() && m[0].read_ms.is_none());

    set_status(&w, &id, "idle");
    until("delivered", &w, async || {
        messages(&w, &id).await[0].delivered_ms.is_some()
    })
    .await;
    // Delivered is when its typing began: typed a moment after.
    until("typed", &w, async || {
        typed(&w, &id).contains("merge tree-lines and push")
    })
    .await;
    assert!(messages(&w, &id).await[0].read_ms.is_none());

    // The agent takes it: its turn starts.
    set_status(&w, &id, "working");
    until("read", &w, async || {
        messages(&w, &id).await[0].read_ms.is_some()
    })
    .await;
    assert_eq!(
        typed(&w, &id).matches("merge tree-lines and push").count(),
        1,
        "typed more than once"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_queued_message_survives_a_dined_restart() {
    let (mut w, id) = up().await;
    set_status(&w, &id, "working");
    wait_status(&w, &id, dine_proto::AgentStatus::Working).await;
    let queued =
        w.d.request(Request::SendMessage {
            agent: id.clone(),
            text: "push the finished branches".into(),
            now: false,
        })
        .await;
    assert!(
        matches!(queued, Response::MessageQueued { .. }),
        "{queued:?}"
    );
    w.d.crash_and_restart();
    w.d.wait_started(&id).await;
    set_status(&w, &id, "idle");
    until("delivered after the restart", &w, async || {
        messages(&w, &id)
            .await
            .first()
            .is_some_and(|m| m.delivered_ms.is_some())
    })
    .await;
    // Delivered is when its typing began: typed a moment after.
    until("typed after the restart", &w, async || {
        typed(&w, &id).contains("push the finished branches")
    })
    .await;
    assert_eq!(
        typed(&w, &id).matches("push the finished branches").count(),
        1
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn messages_are_delivered_one_at_a_time_in_order() {
    let (w, id) = up().await;
    set_status(&w, &id, "working");
    wait_status(&w, &id, dine_proto::AgentStatus::Working).await;
    for text in ["first note", "second note"] {
        w.d.request(Request::SendMessage {
            agent: id.clone(),
            text: text.into(),
            now: false,
        })
        .await;
    }
    set_status(&w, &id, "idle");
    until("the first delivered", &w, async || {
        typed(&w, &id).contains("first note")
    })
    .await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(
        !typed(&w, &id).contains("second note"),
        "the second was typed before the agent took the first"
    );
    set_status(&w, &id, "working");
    wait_status(&w, &id, dine_proto::AgentStatus::Working).await;
    set_status(&w, &id, "idle");
    until("the second delivered", &w, async || {
        messages(&w, &id).await[1].delivered_ms.is_some()
    })
    .await;
    until("the second typed", &w, async || {
        typed(&w, &id).contains("second note")
    })
    .await;
    let m = messages(&w, &id).await;
    assert!(
        m[0].read_ms.is_some() && m[1].delivered_ms.is_some(),
        "{m:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_for_an_unknown_agent_is_refused() {
    let (w, id) = up().await;
    let other = AgentId {
        workspace: id.workspace.clone(),
        index: 99,
    };
    let r =
        w.d.request(Request::SendMessage {
            agent: other,
            text: "hello".into(),
            now: false,
        })
        .await;
    assert!(matches!(r, Response::Error { .. }), "{r:?}");
}

/// `dine screen AGENT`: the agent's status and the end of its terminal as
/// plain text, so nobody needs the app to see what an agent is asking.
#[tokio::test(flavor = "multi_thread")]
async fn dine_screen_prints_the_agents_status_and_the_end_of_its_terminal() {
    let (w, id) = up().await;
    set_status(&w, &id, "needs_input");
    wait_status(&w, &id, dine_proto::AgentStatus::NeedsInput).await;
    std::fs::write(
        session(&w, &id, ".screen"),
        "cloned widget\nran the tests\nAllow git push to origin? (y/n)\n",
    )
    .unwrap();
    let out = w.d.cli(&["screen", &id.to_string(), "--lines", "2"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("needs input"), "{text}");
    assert!(text.contains("Allow git push to origin? (y/n)"), "{text}");
    assert!(text.contains("ran the tests"), "{text}");
    assert!(
        !text.contains("cloned widget"),
        "printed more than 2 lines: {text}"
    );
    let out = w.d.cli(&["screen", &id.to_string(), "--json"]);
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["status"]["state"], "needs_input", "{v}");
    assert!(v["text"].as_str().unwrap().contains("cloned widget"), "{v}");
}

/// `dine api`: any request the app sends, as JSON from the argument or
/// stdin, answered as JSON, so a script needs no command of its own for it.
#[tokio::test(flavor = "multi_thread")]
async fn dine_api_sends_one_json_request_and_prints_the_json_answer() {
    let (w, id) = up().await;
    std::fs::write(session(&w, &id, ".screen"), "Allow git push? (y/n)\n").unwrap();
    let req = format!(r#"{{"op":"screen","agent":"{id}","lines":5}}"#);
    let out = w.d.cli(&["api", &req]);
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["result"], "screen", "{v}");
    assert!(
        v["text"].as_str().unwrap().contains("Allow git push?"),
        "{v}"
    );

    // From stdin.
    let out = w.d.run(&["api"], r#"{"op":"list"}"#);
    assert!(out.status.success(), "{out:?}");
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["workspaces"][0]["id"], id.workspace.to_string(), "{v}");

    // A refusal is printed as dined sent it, and the command fails.
    let out =
        w.d.run(&["api", r#"{"op":"messages","agent":"zzzzzzzz"}"#], "");
    assert!(!out.status.success());
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["result"], "error", "{v}");

    // Not JSON, or a request this dine does not know: said before sending.
    let out = w.d.run(&["api", "list"], "");
    assert!(!out.status.success());
    let out = w.d.run(&["api", r#"{"op":"no_such_op"}"#], "");
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("no_such_op"),
        "{out:?}"
    );
}

/// `dine api '{"op":"watch"}'` follows the agents live: one JSON line per
/// event, the workspace list first.
#[tokio::test(flavor = "multi_thread")]
async fn dine_api_watch_prints_one_json_line_per_event() {
    use std::io::BufRead;
    let (w, id) = up().await;
    let mut c = std::process::Command::new(common::BIN)
        .args(["api", r#"{"op":"watch"}"#])
        .env("DINE_HOME", &w.d.home)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = std::io::BufReader::new(c.stdout.take().unwrap()).lines();
    let first = lines.next().unwrap().unwrap();
    c.kill().unwrap();
    c.wait().unwrap();
    let v: serde_json::Value = serde_json::from_str(&first).unwrap();
    assert!(first.contains(&id.workspace.to_string()), "{v}");
}

/// `--json` on the commands that list or show: the answer as dined sent it,
/// the same JSON `dine api` prints, for scripts.
#[tokio::test(flavor = "multi_thread")]
async fn listing_and_showing_commands_print_json_with_json() {
    let (w, id) = up().await;
    let json = |args: &[&str]| -> serde_json::Value {
        let out = w.d.cli(args);
        serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|e| panic!("dine {args:?}: {e}: {out:?}"))
    };
    let v = json(&["ls", "--json"]);
    assert_eq!(v["workspaces"][0]["id"], id.workspace.to_string(), "{v}");
    let v = json(&["--json", "messages", &id.to_string()]);
    assert_eq!(v["result"], "messages", "{v}");
    let v = json(&["cred", "ls", "--json"]);
    assert_eq!(v["credentials"][0]["name"], "anthropic", "{v}");
    let v = json(&["fleet", "--json"]);
    assert!(
        v["machines"].as_array().is_some_and(|m| !m.is_empty()),
        "{v}"
    );
    let v = json(&["schedule", "ls", "--json"]);
    assert_eq!(v["result"], "schedules", "{v}");
    let v = json(&["screen", &id.to_string(), "--json"]);
    assert_eq!(v["result"], "screen", "{v}");
    // A command that changes something says it has no JSON, and does nothing.
    let out = w.d.run(&["stop", &id.workspace.to_string(), "--json"], "");
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("--json"),
        "{out:?}"
    );
    assert_eq!(
        w.d.agent(&id).await.0.state,
        dine_proto::SandboxState::Running
    );
}

/// `dine send --now` types the message in while the agent works (Claude
/// Code and Codex queue typed input mid-turn), and reports it delivered
/// and read as any message is. The API takes `"now": true`.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_sent_now_is_typed_in_while_the_agent_works() {
    let (w, id) = up().await;
    set_status(&w, &id, "working");
    wait_status(&w, &id, dine_proto::AgentStatus::Working).await;
    let out = w.d.cli(&[
        "send",
        &id.to_string(),
        "also run the linter",
        "--now",
        "--no-wait",
    ]);
    assert!(out.status.success(), "{out:?}");
    until("typed while working", &w, async || {
        typed(&w, &id).contains("also run the linter")
    })
    .await;
    until("delivered", &w, async || {
        messages(&w, &id).await[0].delivered_ms.is_some()
    })
    .await;
    assert_eq!(messages(&w, &id).await[0].read_ms, None);
    // A plain message sent while it works still waits.
    w.d.cli(&["send", &id.to_string(), "then push", "--no-wait"]);
    // And the API's own form of --now.
    let req = format!(r#"{{"op":"send_message","agent":"{id}","text":"and the docs","now":true}}"#);
    w.d.cli(&["api", &req]);
    until("typed through the API", &w, async || {
        typed(&w, &id).contains("and the docs")
    })
    .await;
    assert!(
        !typed(&w, &id).contains("then push"),
        "a plain one did not wait"
    );
    // The turn ends: the agent took them, and the plain one goes in.
    set_status(&w, &id, "idle");
    until("read", &w, async || {
        messages(&w, &id)
            .await
            .iter()
            .filter(|m| m.read_ms.is_some())
            .count()
            >= 2
    })
    .await;
    until("the plain one typed once idle", &w, async || {
        typed(&w, &id).contains("then push")
    })
    .await;
}
