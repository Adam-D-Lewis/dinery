//! A message counts as taken only once the agent submitted it, and is typed
//! in again until it does, never twice once it did. Against a real dined, a
//! real dine-guest session server and a stand-in for Claude Code
//! (fixtures/claude-standin.py) that resumes, shows dialogs, drops input
//! while it loads and works on its own, as the real one can.
//!
//! The loss these keep out, seen on a control plane: a sandbox stopped and
//! started again, a message sent right after, typed into a resumed Claude
//! Code that was not taking input (2.1.324 can show a select dialog on
//! resuming an old conversation, which drops a paste and takes Enter as its
//! answer). Its redraw looked like a turn starting, so the message was
//! marked read, and the agent never had it.

use crate::common;
use common::fake::{PROMPT, WIDGET, World};
use dine_proto::{AgentId, AgentMessage, AgentStatus, Request, Response};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// A sandbox running the stand-in Claude Code, its first prompt done.
async fn up() -> (World, AgentId) {
    up_with(vec![]).await
}

async fn up_with(mut env: Vec<(String, String)>) -> (World, AgentId) {
    let guest = common::guest_bin();
    env.extend([
        ("DINE_MESSAGES_MS".into(), "100".into()),
        ("DINE_TEST_GUEST".into(), guest.display().to_string()),
    ]);
    let w = World::start_with(env);
    std::fs::write(w.msb.join("real-sessions"), "").unwrap();
    let bin = w.msb.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let standin = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude-standin.py");
    std::os::unix::fs::symlink(standin, bin.join("claude")).unwrap();
    std::os::unix::fs::symlink(&guest, bin.join("dine-guest")).unwrap();
    w.add_credential();
    let id =
        w.d.new_agent(&[WIDGET, PROMPT, "--agent", "claude", "--cred", "anthropic"]);
    w.wait_running(&id).await;
    until("the first prompt done", &w, &id, async || {
        submitted(&w, &id, PROMPT) == 1 && w.d.agent(&id).await.1.status == AgentStatus::Idle
    })
    .await;
    (w, id)
}

fn standin(w: &World, id: &AgentId) -> PathBuf {
    w.guest(id).join("home/dine/standin")
}

/// Turns on one of the stand-in's behaviours (see its header).
fn set(w: &World, id: &AgentId, what: &str, value: &str) {
    std::fs::write(standin(w, id).join(what), value).unwrap();
}

fn events(w: &World, id: &AgentId) -> Vec<Value> {
    std::fs::read_to_string(standin(w, id).join("events.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

fn of<'a>(e: &'a [Value], event: &str) -> Vec<&'a Value> {
    e.iter().filter(|v| v["event"] == event).collect()
}

/// How many times the agent submitted `text`.
fn submitted(w: &World, id: &AgentId, text: &str) -> usize {
    of(&events(w, id), "submitted")
        .iter()
        .filter(|v| v["text"] == text)
        .count()
}

async fn messages(w: &World, id: &AgentId) -> Vec<AgentMessage> {
    match w.d.request(Request::Messages { agent: id.clone() }).await {
        Response::Messages { messages } => messages,
        other => panic!("{other:?}"),
    }
}

async fn send(w: &World, id: &AgentId, text: &str) -> u64 {
    let r =
        w.d.request(Request::SendMessage {
            agent: id.clone(),
            text: text.into(),
            now: false,
        })
        .await;
    match r {
        Response::MessageQueued { id, .. } => id,
        other => panic!("{other:?}\n{}", w.d.log()),
    }
}

async fn until(what: &str, w: &World, id: &AgentId, mut ok: impl AsyncFnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !ok().await {
        assert!(
            Instant::now() < deadline,
            "{what}\nevents: {:?}\nrun: {:?}\nstand-in: {:#?}\nsessions: {}\nmessages: {:#?}\n{}",
            w.events(),
            std::fs::read_dir(w.guest(id).join("run/dine"))
                .map(|d| d.flatten().map(|e| e.file_name()).collect::<Vec<_>>()),
            events(w, id),
            std::fs::read_to_string(w.msb.join("sessions.err")).unwrap_or_default(),
            messages(w, id).await,
            w.d.log()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

/// The owner's prompt after a stop: long, on many lines.
fn long() -> String {
    (0..45)
        .map(|i| format!("Line {i}: look at the widget module and check item {i} carefully."))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Message `n` was taken: the agent submitted `text` once, and dine marked
/// it read only after that.
async fn taken_once(w: &World, id: &AgentId, n: u64, text: &str) {
    until(
        "the agent submitted it and dine saw it",
        w,
        id,
        async || {
            messages(w, id)
                .await
                .iter()
                .any(|m| m.id == n && m.read_ms.is_some())
                && submitted(w, id, text) >= 1
        },
    )
    .await;
    // Long enough for a second typing to show: one is due once the agent
    // has been idle `RETRY_AFTER_MS` (5 s), as long after the last.
    tokio::time::sleep(Duration::from_secs(7)).await;
    let e = events(w, id);
    let subs: Vec<_> = of(&e, "submitted")
        .into_iter()
        .filter(|v| v["text"] == text)
        .collect();
    assert_eq!(subs.len(), 1, "submitted more than once: {e:#?}");
    let m = messages(w, id).await;
    let m = m.iter().find(|m| m.id == n).unwrap();
    let at = subs[0]["t"].as_u64().unwrap();
    assert!(
        m.read_ms.unwrap() >= at,
        "read at {:?}, before the agent submitted it at {at}: {m:?}",
        m.read_ms
    );
}

/// A start and a message right after: the resumed agent shows a dialog its
/// owner answers some seconds later. dine never types into the dialog (the
/// paste would be dropped and Enter would answer it), and the message goes
/// in once the input box is back.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_sent_right_after_a_start_waits_out_a_dialog_and_is_taken_once() {
    let (w, id) = up().await;
    set(&w, &id, "dialog-on-resume", "");
    w.stop_and_start(&id).await;
    let text = long();
    let n = send(&w, &id, &text).await;
    until(
        "resumed behind its dialog, and idle a while",
        &w,
        &id,
        async || {
            of(&events(&w, &id), "started").len() == 2
                && w.d
                    .agent(&id)
                    .await
                    .1
                    .since
                    .is_some_and(|s| now_ms().saturating_sub(s) > 4_000)
        },
    )
    .await;
    let e = events(&w, &id);
    assert!(
        of(&e, "dialog-answered").is_empty() && of(&e, "input-dropped").is_empty(),
        "typed into its dialog: {e:#?}"
    );
    assert!(
        messages(&w, &id).await[0].read_ms.is_none(),
        "{:?}",
        messages(&w, &id).await
    );
    set(&w, &id, "answer", "");
    taken_once(&w, &id, n, &text).await;
    let e = events(&w, &id);
    let answers = of(&e, "dialog-answered");
    assert_eq!(answers.len(), 1, "{e:#?}");
    assert_eq!(
        answers[0]["by"], "owner",
        "dine answered its dialog: {e:#?}"
    );
}

/// A message sent while the program still loads (a banner, then quiet, its
/// input dropped): not typed before it takes input, then taken once.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_sent_while_the_program_loads_is_typed_once_it_takes_input() {
    let (w, id) = up().await;
    set(&w, &id, "slow-start", "6");
    w.stop_and_start(&id).await;
    let n = send(&w, &id, "merge tree-lines and push").await;
    taken_once(&w, &id, n, "merge tree-lines and push").await;
    let e = events(&w, &id);
    assert!(
        of(&e, "input-dropped").is_empty(),
        "typed while it loaded: {e:#?}"
    );
}

/// The resumed agent starts a turn of its own as the message is pasted (a
/// background task from before the stop reporting in): the message waits
/// for that turn, and is read only once the agent submits it.
#[tokio::test(flavor = "multi_thread")]
async fn a_turn_of_the_agents_own_is_not_it_taking_a_message() {
    let (w, id) = up().await;
    set(&w, &id, "turn-on-paste", "3");
    w.stop_and_start(&id).await;
    let n = send(&w, &id, "then run the linter").await;
    taken_once(&w, &id, n, "then run the linter").await;
    assert_eq!(of(&events(&w, &id), "own-turn").len(), 1);
}

/// The program crashes as the message is pasted: dine starts it again on
/// its conversation, and types the message in again, once.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_its_program_crashed_on_is_typed_again_into_the_next_one() {
    let (w, id) = up().await;
    set(&w, &id, "crash-on-paste", "");
    let n = send(&w, &id, "rebase on main").await;
    until("crashed on it", &w, &id, async || {
        !of(&events(&w, &id), "crashed").is_empty()
    })
    .await;
    taken_once(&w, &id, n, "rebase on main").await;
    assert_eq!(of(&events(&w, &id), "started").len(), 2);
}

/// dined dies after the agent took the message and before it heard so:
/// the dined that comes back learns it from the session, and does not type
/// it again.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_taken_while_dined_was_down_is_not_typed_again() {
    let (mut w, id) = up().await;
    set(&w, &id, "hook-delay", "3");
    let n = send(&w, &id, "write the changelog").await;
    until("the agent took it", &w, &id, async || {
        submitted(&w, &id, "write the changelog") == 1
    })
    .await;
    w.d.crash();
    until("its hook ran", &w, &id, async || {
        of(&events(&w, &id), "hooked").len() == 2
    })
    .await;
    w.d.come_back();
    w.d.wait_started(&id).await;
    taken_once(&w, &id, n, "write the changelog").await;
}

/// A message not taken yet is work left: its sandbox is not paused. Once
/// taken, a pause and a start again never type it in twice.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_not_taken_holds_off_a_pause_and_a_resume_never_types_it_twice() {
    let (w, id) = up_with(vec![("DINE_IDLE_PAUSE".into(), "off".into())]).await;
    set(&w, &id, "dialog-on-resume", "");
    w.stop_and_start(&id).await;
    let text = "tidy the imports";
    let n = send(&w, &id, text).await;
    until("resumed behind its dialog", &w, &id, async || {
        of(&events(&w, &id), "started").len() == 2
            && w.d.agent(&id).await.1.status == AgentStatus::Idle
    })
    .await;
    let pause = Request::Pause {
        workspace: id.workspace.clone(),
    };
    match w.d.request(pause.clone()).await {
        Response::Error { message } => assert!(
            message.contains(&format!("has message {n} waiting")),
            "{message}"
        ),
        other => panic!("paused with a message not taken: {other:?}"),
    }
    std::fs::remove_file(standin(&w, &id).join("dialog-on-resume")).unwrap();
    set(&w, &id, "answer", "");
    taken_once(&w, &id, n, text).await;
    until("idle after its turn", &w, &id, async || {
        w.d.agent(&id).await.1.status == AgentStatus::Idle
    })
    .await;
    let r = w.d.request(pause).await;
    assert_eq!(r, Response::Ok, "{}", w.d.log());
    let start = Request::Start {
        workspace: id.workspace.clone(),
    };
    assert_eq!(w.d.request(start).await, Response::Ok, "{}", w.d.log());
    w.wait_running(&id).await;
    until("resumed again", &w, &id, async || {
        of(&events(&w, &id), "started").len() == 3
    })
    .await;
    // Past the time a message not taken would be typed in again.
    tokio::time::sleep(Duration::from_secs(8)).await;
    assert_eq!(submitted(&w, &id, text), 1, "{:#?}", events(&w, &id));
}

/// A command to Claude Code itself (`/compact`) never reaches its prompt
/// hook, so nothing could prove it taken: it is typed in once, never again.
#[tokio::test(flavor = "multi_thread")]
async fn a_command_to_the_program_is_typed_in_once() {
    let (w, id) = up().await;
    send(&w, &id, "/compact").await;
    until("typed in", &w, &id, async || {
        !of(&events(&w, &id), "command").is_empty()
    })
    .await;
    // Past the time a message not taken would be typed in again.
    tokio::time::sleep(Duration::from_secs(8)).await;
    let e = events(&w, &id);
    assert_eq!(of(&e, "command").len(), 1, "{e:#?}");
}

/// After a start, before any hook of its own, the agent's redraws are no
/// turn: a command typed in (which no hook reports) is not read on one.
#[tokio::test(flavor = "multi_thread")]
async fn a_redraw_after_a_start_is_no_turn() {
    let (w, id) = up().await;
    w.stop_and_start(&id).await;
    until("resumed and idle", &w, &id, async || {
        of(&events(&w, &id), "started").len() == 2
            && w.d.agent(&id).await.1.status == AgentStatus::Idle
    })
    .await;
    let n = send(&w, &id, "/compact").await;
    until("typed in", &w, &id, async || {
        !of(&events(&w, &id), "command").is_empty()
    })
    .await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    let m = messages(&w, &id).await;
    let m = m.iter().find(|m| m.id == n).unwrap();
    assert!(m.read_ms.is_none(), "a redraw read it: {m:?}");
    assert!(!w.d.log().contains("took its message"), "{}", w.d.log());
}

/// The paste shows in the input box only after dine stopped waiting for
/// it, so no Enter went: the text left there is dine's own, cleared before
/// the message is typed in again, and taken once.
#[tokio::test(flavor = "multi_thread")]
async fn text_a_typing_left_in_the_input_box_is_cleared_before_the_next() {
    let (w, id) = up().await;
    // The paste shows only once dine gave up on it. Before, it showed 5 s
    // late, and on a busy machine dine's own looks took as long, so the
    // paste showed while dine still looked, nothing was left to clear, and
    // the test failed.
    set(&w, &id, "paste-waits", "");
    let text = long();
    let n = send(&w, &id, &text).await;
    let gave_up = format!("message {n} did not show in its input box");
    until("dine gave up on the paste", &w, &id, async || {
        w.d.log().contains(&gave_up)
    })
    .await;
    set(&w, &id, "show-paste", "");
    taken_once(&w, &id, n, &text).await;
    let e = events(&w, &id);
    assert_eq!(of(&e, "paste-late").len(), 1, "{e:#?}");
    assert_eq!(of(&e, "cleared").len(), 1, "{e:#?}");
}

/// The owner's own draft in the input box is never cleared nor typed
/// into: the message waits until the box is empty.
#[tokio::test(flavor = "multi_thread")]
async fn a_draft_in_the_input_box_is_left_alone() {
    let (w, id) = up().await;
    let mut t = w.d.attach(&id).await;
    t.type_str("half a thought").await;
    let n = send(&w, &id, "run the tests").await;
    tokio::time::sleep(Duration::from_secs(4)).await;
    let e = events(&w, &id);
    assert!(of(&e, "cleared").is_empty(), "{e:#?}");
    assert_eq!(submitted(&w, &id, "run the tests"), 0, "{e:#?}");
    // The owner sends the draft; then the message goes in.
    t.type_str("\r").await;
    taken_once(&w, &id, n, "run the tests").await;
    assert_eq!(submitted(&w, &id, "half a thought"), 1);
}

/// The agent took the message while dined was down, and its sandbox
/// stopped before dined came back: the proof, kept in the agent's home,
/// is told by the next session, and the message is not typed again.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_taken_before_a_stop_dined_missed_is_not_typed_again() {
    let (mut w, id) = up().await;
    set(&w, &id, "hook-delay", "3");
    let n = send(&w, &id, "bump the version").await;
    until("the agent took it", &w, &id, async || {
        submitted(&w, &id, "bump the version") == 1
    })
    .await;
    w.d.crash();
    until("its hook ran", &w, &id, async || {
        of(&events(&w, &id), "hooked").len() == 2
    })
    .await;
    // The VM stops on its own while dined is away.
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake-msb.sh");
    let stopped = std::process::Command::new(script)
        .env("FAKE_MSB", &w.msb)
        .args(["stop", "-q", &id.workspace.sandbox_name()])
        .status()
        .unwrap();
    assert!(stopped.success());
    w.d.come_back();
    w.d.wait_started(&id).await;
    until("started again", &w, &id, async || {
        of(&events(&w, &id), "started").len() == 2
    })
    .await;
    taken_once(&w, &id, n, "bump the version").await;
}

/// Another program run in the agent's session (here an agent used as its
/// tool, whose own hook reports under its own name) never stands for the
/// agent: its report of the same text reads nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_report_from_another_program_in_the_session_reads_nothing() {
    let (w, id) = up().await;
    set(&w, &id, "dialog-on-resume", "");
    w.stop_and_start(&id).await;
    let n = send(&w, &id, "tidy the imports").await;
    until("resumed behind its dialog", &w, &id, async || {
        of(&events(&w, &id), "started").len() == 2
            && w.d.agent(&id).await.1.status == AgentStatus::Idle
    })
    .await;
    let mut hook = std::process::Command::new(common::guest_bin())
        .env("DINE_RUN", w.guest(&id).join("run/dine"))
        .env("DINE_SESSION", id.to_string())
        .args(["hook", "prompt", "codex", "/prompt"])
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    hook.stdin
        .take()
        .unwrap()
        .write_all(br#"{"prompt":"tidy the imports"}"#)
        .unwrap();
    assert!(hook.wait().unwrap().success());
    tokio::time::sleep(Duration::from_secs(2)).await;
    let m = messages(&w, &id).await;
    assert!(
        m[0].read_ms.is_none(),
        "another program's report read it: {m:?}"
    );
    set(&w, &id, "answer", "");
    taken_once(&w, &id, n, "tidy the imports").await;
}

/// An agent whose program was started by an earlier build (an upgrade
/// never starts it again) has none of the proof hooks loaded: its message
/// keeps the turn rule and is typed in once, never again for a proof that
/// cannot come.
#[tokio::test(flavor = "multi_thread")]
async fn a_program_started_by_an_earlier_build_keeps_the_turn_rule() {
    let (mut w, id) = up().await;
    w.d.crash_and_restart_with(|v| {
        for a in v["agents"].as_array_mut().unwrap() {
            a["proof_config"] = 0.into();
        }
    });
    w.d.wait_started(&id).await;
    let n = send(&w, &id, "bump the version").await;
    until("read by its turn", &w, &id, async || {
        messages(&w, &id)
            .await
            .iter()
            .any(|m| m.id == n && m.read_ms.is_some())
    })
    .await;
    let m = messages(&w, &id).await;
    let m = m.iter().find(|m| m.id == n).unwrap();
    assert!(!m.proof && m.attempts.len() == 1, "{m:?}");
    tokio::time::sleep(Duration::from_secs(7)).await;
    assert_eq!(submitted(&w, &id, "bump the version"), 1);
}

/// An earlier paste that shows only as dine types the next one in (a
/// program that draws late) would put the text in the box twice: Enter
/// goes only when the box holds this one paste, and the agent never gets
/// the text doubled.
#[tokio::test(flavor = "multi_thread")]
async fn enter_goes_only_when_the_box_holds_this_one_paste() {
    let (w, id) = up().await;
    set(&w, &id, "paste-shows-with-next", "");
    let text = long();
    let n = send(&w, &id, &text).await;
    taken_once(&w, &id, n, &text).await;
    let e = events(&w, &id);
    assert_eq!(of(&e, "paste-held").len(), 1, "{e:#?}");
    let all = of(&e, "submitted");
    assert!(
        all.iter()
            .all(|v| v["text"] == text.as_str() || v["text"] == PROMPT),
        "the agent got it with something else: {e:#?}"
    );
}
