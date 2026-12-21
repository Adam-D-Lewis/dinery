//! Transcripts outlive their sandbox (docs/design/transcripts.md): an
//! agent's conversation is captured to the control plane at each turn end
//! and once more before `rm`, scrubbed, and read back only by whoever may
//! see the workspace. Against the stand-in `msb`, whose guest commands run
//! for real on the VM's folder.

use crate::common;
use common::fake::{PROMPT, WIDGET, World};
use data_encoding::BASE64;
use dine_proto::transcripts::{Entry, Transcript};
use dine_proto::{AgentId, AgentStatus, Request, Response};
use std::path::PathBuf;
use std::time::{Duration, Instant};

async fn up(env: Vec<(String, String)>) -> (World, AgentId) {
    let w = World::start_with(env);
    w.add_credential();
    let id =
        w.d.new_agent(&[WIDGET, PROMPT, "--agent", "claude", "--cred", "anthropic"]);
    w.wait_running(&id).await;
    (w, id)
}

/// The agent's Claude Code session id, from the command dined launched.
fn session_id(w: &World, id: &AgentId) -> String {
    let launched = std::fs::read_to_string(w.guest(id).join(format!("run/sessions/{id}"))).unwrap();
    launched
        .split(|c: char| !(c.is_ascii_hexdigit() || c == '-'))
        .find(|t| t.len() == 36 && dine::work_pack::session_id(t))
        .unwrap_or_else(|| panic!("no session id in {launched}"))
        .to_owned()
}

fn session_file(w: &World, id: &AgentId) -> PathBuf {
    let dir = w
        .guest(id)
        .join("home/dine/.claude/projects/-workspace-widget");
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(format!("{}.jsonl", session_id(w, id)))
}

fn line(kind: &str, content: serde_json::Value) -> String {
    let role = kind;
    format!(
        "{}\n",
        serde_json::json!({
            "type": kind,
            "message": {"role": role, "content": content},
            "timestamp": "2026-12-20T09:00:00.000Z",
        })
    )
}

fn append(w: &World, id: &AgentId, text: &str) {
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(session_file(w, id))
        .unwrap();
    f.write_all(text.as_bytes()).unwrap();
}

fn set_status(w: &World, id: &AgentId, status: &str) {
    std::fs::write(
        w.guest(id).join(format!("run/sessions/{id}.status")),
        status,
    )
    .unwrap();
}

async fn wait_status(w: &World, id: &AgentId, status: AgentStatus) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while w.d.agent(id).await.1.status != status {
        assert!(Instant::now() < deadline, "{status:?}\n{}", w.d.log());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// One turn: working, then idle, so its end is captured.
async fn turn(w: &World, id: &AgentId) {
    set_status(w, id, "working");
    wait_status(w, id, AgentStatus::Working).await;
    set_status(w, id, "idle");
    wait_status(w, id, AgentStatus::Idle).await;
}

async fn get(w: &World, id: &AgentId) -> Option<Transcript> {
    match w
        .d
        .request(Request::TranscriptGet {
            workspace: id.workspace.clone(),
        })
        .await
    {
        Response::Transcript { transcript } => Some(transcript),
        _ => None,
    }
}

async fn read(w: &World, id: &AgentId, name: &str) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        match w
            .d
            .request(Request::TranscriptRead {
                workspace: id.workspace.clone(),
                name: name.into(),
                offset: out.len() as u64,
            })
            .await
        {
            Response::TranscriptBytes { data, size } => {
                out.extend(BASE64.decode(data.as_bytes()).unwrap());
                if out.len() as u64 >= size {
                    return out;
                }
            }
            other => panic!("{name}: {other:?}\n{}", w.d.log()),
        }
    }
}

fn chat(bytes: &[u8]) -> Vec<Entry> {
    bytes
        .split(|&b| b == b'\n')
        .filter(|l| !l.is_empty())
        .map(|l| serde_json::from_slice(l).unwrap())
        .collect()
}

/// Waits until the stored chat of agent 0 holds `needle`.
async fn until_chat_has(w: &World, id: &AgentId, needle: &str) -> Transcript {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(t) = get(w, id).await
            && t.logs.iter().any(|l| l.name == "0/chat.jsonl")
            && String::from_utf8_lossy(&read(w, id, "0/chat.jsonl").await).contains(needle)
        {
            return t;
        }
        assert!(
            Instant::now() < deadline,
            "no {needle:?} in the transcript: {:?}\n{}",
            get(w, id).await,
            w.d.log()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_turn_end_captures_the_conversation_and_only_what_is_new_after() {
    let (w, id) = up(Vec::new()).await;
    append(&w, &id, &line("user", serde_json::json!("count the tests")));
    append(
        &w,
        &id,
        &line(
            "assistant",
            serde_json::json!([
                {"type": "text", "text": "I'll count them."},
                {"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "cargo test"}},
            ]),
        ),
    );
    turn(&w, &id).await;
    let t = until_chat_has(&w, &id, "count them").await;
    assert_eq!(t.meta.workspace, id.workspace);
    assert_eq!(t.meta.agents.len(), 1);
    assert_eq!(t.meta.agents[0].prompt.as_deref(), Some(PROMPT));
    assert!(
        t.meta.credentials.contains(&"anthropic".to_owned()),
        "{t:?}"
    );
    assert!(t.deleted_ms.is_none());
    let entries = chat(&read(&w, &id, "0/chat.jsonl").await);
    assert!(
        entries
            .iter()
            .any(|e| e.kind == dine_proto::transcripts::Kind::Tool
                && e.tool.as_deref() == Some("Bash")),
        "{entries:?}"
    );

    // The next turn adds to it.
    append(
        &w,
        &id,
        &line(
            "assistant",
            serde_json::json!([{"type": "text", "text": "There are 12 tests."}]),
        ),
    );
    turn(&w, &id).await;
    until_chat_has(&w, &id, "There are 12 tests.").await;
    // The facts, the final report among them, are stored after the logs.
    let deadline = Instant::now() + Duration::from_secs(30);
    while get(&w, &id)
        .await
        .and_then(|t| t.meta.agents[0].final_report.clone())
        .as_deref()
        != Some("There are 12 tests.")
    {
        assert!(Instant::now() < deadline, "{:?}", get(&w, &id).await);
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let raw = read(&w, &id, &format!("0/claude/{}.jsonl", session_id(&w, &id))).await;
    assert_eq!(
        raw,
        std::fs::read(session_file(&w, &id)).unwrap(),
        "the raw log is kept as the harness wrote it"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn rm_stores_a_final_capture_first_and_it_survives_a_restart() {
    let (mut w, id) = up(Vec::new()).await;
    append(&w, &id, &line("user", serde_json::json!("ship it")));
    // Written after the last turn end: only the final capture has it.
    append(
        &w,
        &id,
        &line(
            "assistant",
            serde_json::json!([{"type": "text", "text": "Shipped in commit abc123."}]),
        ),
    );
    let out = w.d.cli(&["rm", &id.workspace.to_string()]);
    assert!(out.status.success(), "{out:?}\n{}", w.d.log());
    assert!(w.d.workspaces().await.is_empty());
    let t = until_chat_has(&w, &id, "Shipped in commit abc123.").await;
    assert!(t.deleted_ms.is_some(), "{t:?}");

    w.d.crash_and_restart();
    let t = until_chat_has(&w, &id, "Shipped in commit abc123.").await;
    assert!(t.deleted_ms.is_some());
    let out = w.d.cli(&["transcript", "ls"]);
    assert!(out.status.success(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stdout).contains(&id.workspace.to_string()),
        "{out:?}"
    );
    let out = w.d.cli(&["transcript", "show", &id.workspace.to_string()]);
    let shown = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success()
            && shown.contains("Shipped in commit abc123.")
            && shown.contains("ship it"),
        "{out:?}"
    );

    // Nothing of it is readable in the database file.
    let db = std::fs::read(w.d.home.join("data/state.db")).unwrap_or_default();
    let wal = std::fs::read(w.d.home.join("data/state.db-wal")).unwrap_or_default();
    for bytes in [db, wal] {
        assert!(
            !bytes.windows(7).any(|x| x == b"Shipped"),
            "the transcript is stored in the clear"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn rm_refuses_while_no_final_capture_can_be_stored_unless_forced() {
    let (w, id) = up(Vec::new()).await;
    append(&w, &id, &line("user", serde_json::json!("hello")));
    // The sandbox no longer answers: nothing can be read out of it.
    std::fs::write(w.msb.join("fail-exec"), "").unwrap();
    let out = w.d.run(&["rm", &id.workspace.to_string()], "");
    assert!(!out.status.success(), "{out:?}");
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(
        said.contains("transcript") && said.contains("--force"),
        "{said}"
    );
    assert_eq!(
        w.d.workspaces().await.len(),
        1,
        "deleted without its transcript"
    );

    let out = w.d.cli(&["rm", "--force", &id.workspace.to_string()]);
    assert!(out.status.success(), "{out:?}\n{}", w.d.log());
    assert!(w.d.workspaces().await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn secrets_are_masked_before_a_transcript_is_stored() {
    let (w, id) = up(Vec::new()).await;
    append(
        &w,
        &id,
        &line(
            "user",
            serde_json::json!(
                "use api_key=k-0123456789abcdef and ghp_abcdefghijklmnopqrstuvwxyz0123 and placeholder-test-value"
            ),
        ),
    );
    append(
        &w,
        &id,
        &line(
            "assistant",
            serde_json::json!([{"type": "text", "text": "noted"}]),
        ),
    );
    turn(&w, &id).await;
    until_chat_has(&w, &id, "noted").await;
    let raw = read(&w, &id, &format!("0/claude/{}.jsonl", session_id(&w, &id))).await;
    let chat = read(&w, &id, "0/chat.jsonl").await;
    for bytes in [raw, chat] {
        let s = String::from_utf8_lossy(&bytes);
        for secret in [
            "k-0123456789abcdef",
            "abcdefghijklmnopqrstuvwxyz0123",
            "placeholder-test-value",
        ] {
            assert!(!s.contains(secret), "{secret} kept: {s}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_huge_log_keeps_its_start_and_its_end() {
    // A 64 KiB limit stands for the real one, so the test stays quick.
    let (w, id) = up(vec![("DINE_TRANSCRIPT_MAX_LOG".into(), "65536".into())]).await;
    append(
        &w,
        &id,
        &line("user", serde_json::json!("the first prompt")),
    );
    let filler = "x".repeat(1000);
    for i in 0..300 {
        append(
            &w,
            &id,
            &line(
                "assistant",
                serde_json::json!([{"type": "text", "text": format!("step {i} {filler}")}]),
            ),
        );
    }
    append(
        &w,
        &id,
        &line(
            "assistant",
            serde_json::json!([{"type": "text", "text": "the final word"}]),
        ),
    );
    turn(&w, &id).await;
    let t = until_chat_has(&w, &id, "the final word").await;
    let raw_name = format!("0/claude/{}.jsonl", session_id(&w, &id));
    let raw = read(&w, &id, &raw_name).await;
    assert!(raw.len() <= 65536 + 1024, "{} bytes kept", raw.len());
    let s = String::from_utf8_lossy(&raw);
    assert!(s.contains("the first prompt") && s.contains("the final word"));
    assert!(s.contains("left out"), "no note of what was cut");
    assert!(t.logs.iter().all(|l| l.size <= 65536 + 1024), "{t:?}");
    // Every kept line is still whole.
    for l in s.lines() {
        serde_json::from_str::<serde_json::Value>(l).unwrap_or_else(|e| panic!("{e}: {l}"));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_store_refuses_captures_and_rm_says_so() {
    let (w, id) = up(vec![("DINE_TRANSCRIPT_TOTAL".into(), "100".into())]).await;
    append(
        &w,
        &id,
        &line("user", serde_json::json!("a prompt longer than the store")),
    );
    append(
        &w,
        &id,
        &line(
            "assistant",
            serde_json::json!([{"type": "text", "text": "x".repeat(400)}]),
        ),
    );
    let out = w.d.run(&["rm", &id.workspace.to_string()], "");
    assert!(!out.status.success(), "{out:?}");
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(said.contains("full") && said.contains("--force"), "{said}");
    assert_eq!(w.d.workspaces().await.len(), 1);
}

mod people {
    use super::*;
    use common::device;
    use common::fleet::{Fleet, fleet_with};
    use dine_proto::profile::{ProfileChange, Role};
    use dine_proto::{AgentSpec, Harness};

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

    /// `v` sent to the worker by the sign-in gateway `key`, which signs a
    /// person's request for them, as `dine::gateway::vouch` does.
    async fn on_worker(f: &Fleet, key: &iroh::SecretKey, mut v: serde_json::Value) -> Response {
        if v["op"] == "as_user" {
            let email = v["email"].as_str().unwrap().to_owned();
            dine::grants::sign(key, &f.keys[1].to_string(), Some(&email), &mut v["request"]);
        }
        device::send(key, &f.worker.d, f.keys[1], &v).await
    }

    async fn listed(f: &Fleet, key: &iroh::SecretKey, who: &str, role: Role) -> Vec<String> {
        match on_worker(
            f,
            key,
            as_user(
                who,
                role,
                Request::TranscriptList {
                    query: None,
                    before: None,
                },
            ),
        )
        .await
        {
            Response::Transcripts { transcripts, .. } => transcripts
                .into_iter()
                .map(|t| t.meta.workspace.to_string())
                .collect(),
            other => panic!("{other:?}\n{}", f.cp.d.log()),
        }
    }

    /// Alice's agent runs on the worker; its transcript reaches the control
    /// plane through the worker, and only alice reads it back: bob, a
    /// member of the same fleet, neither lists nor reads nor deletes it.
    #[tokio::test(flavor = "multi_thread")]
    async fn only_the_workspace_s_owner_reads_its_transcript() {
        let f = fleet_with(|_| {}, |_| {});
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
        let new = Request::New {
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
        };
        let deadline = Instant::now() + Duration::from_secs(30);
        let id: AgentId = loop {
            match on_worker(&f, &key, as_user(ALICE, Role::Owner, new.clone())).await {
                Response::Created { agent, .. } => break agent,
                other => {
                    assert!(Instant::now() < deadline, "{other:?}\n{}", f.worker.d.log());
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            }
        };
        f.worker.wait_running(&id).await;
        let launched =
            std::fs::read_to_string(f.worker.guest(&id).join(format!("run/sessions/{id}")))
                .unwrap();
        let sid = launched
            .split(|c: char| !(c.is_ascii_hexdigit() || c == '-'))
            .find(|t| t.len() == 36 && dine::work_pack::session_id(t))
            .unwrap()
            .to_owned();
        let dir = f
            .worker
            .guest(&id)
            .join("home/dine/.claude/projects/-workspace-work");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(format!("{sid}.jsonl")),
            line(
                "assistant",
                serde_json::json!([{"type": "text", "text": "alice's answer"}]),
            ),
        )
        .unwrap();
        let ws = id.workspace.clone();
        let rm = on_worker(
            &f,
            &key,
            as_user(
                ALICE,
                Role::Owner,
                Request::Remove {
                    workspace: ws.clone(),
                    force: false,
                },
            ),
        )
        .await;
        assert!(matches!(rm, Response::Ok), "{rm:?}\n{}", f.worker.d.log());

        assert_eq!(listed(&f, &key, ALICE, Role::Owner).await, [ws.to_string()]);
        let read = Request::TranscriptRead {
            workspace: ws.clone(),
            name: "0/chat.jsonl".into(),
            offset: 0,
        };
        match on_worker(&f, &key, as_user(ALICE, Role::Owner, read.clone())).await {
            Response::TranscriptBytes { data, .. } => {
                let bytes = BASE64.decode(data.as_bytes()).unwrap();
                assert!(String::from_utf8_lossy(&bytes).contains("alice's answer"));
            }
            other => panic!("{other:?}\n{}", f.worker.d.log()),
        }

        assert!(listed(&f, &key, BOB, Role::Member).await.is_empty());
        for r in [
            Request::TranscriptGet {
                workspace: ws.clone(),
            },
            read,
            Request::TranscriptDelete {
                workspace: ws.clone(),
            },
        ] {
            let got = on_worker(&f, &key, as_user(BOB, Role::Member, r.clone())).await;
            assert!(
                matches!(got, Response::Error { .. }),
                "bob got {r:?}: {got:?}"
            );
        }
        assert_eq!(listed(&f, &key, ALICE, Role::Owner).await, [ws.to_string()]);
    }
}

/// A workspace made before transcripts existed (or whose captures all
/// failed) is captured once when dined starts, before any turn ends.
#[tokio::test(flavor = "multi_thread")]
async fn a_dined_start_captures_workspaces_that_have_no_transcript_yet() {
    let (mut w, id) = up(vec![("DINE_TRANSCRIPT_BACKFILL_MS".into(), "100".into())]).await;
    append(
        &w,
        &id,
        &line("user", serde_json::json!("from before the upgrade")),
    );
    append(
        &w,
        &id,
        &line(
            "assistant",
            serde_json::json!([{"type": "text", "text": "an old answer"}]),
        ),
    );
    // Its transcript was never stored: as on a machine that ran an older dine.
    common::state_db(&w.d.home)
        .transcript_delete(&id.workspace.to_string())
        .unwrap();
    assert!(get(&w, &id).await.is_none());
    w.d.crash_and_restart();
    w.d.wait_started(&id).await;
    until_chat_has(&w, &id, "an old answer").await;
}

/// An agent that fills its log folder with more files than a capture
/// reads makes the capture fail, never hang: `rm` says so, and `rm
/// --force` deletes the sandbox at once.
#[tokio::test(flavor = "multi_thread")]
async fn a_flood_of_log_files_fails_a_capture_and_force_still_deletes() {
    let (w, id) = up(vec![
        ("DINE_TRANSCRIPT_MAX_LIST".into(), "65536".into()),
        ("DINE_TRANSCRIPT_TIMEOUT_MS".into(), "20000".into()),
    ])
    .await;
    let dir = session_file(&w, &id).parent().unwrap().to_owned();
    let sid = session_id(&w, &id);
    std::fs::create_dir_all(dir.join(&sid)).unwrap();
    for i in 0..2000 {
        std::fs::write(dir.join(&sid).join(format!("{i:0>150}.jsonl")), "").unwrap();
    }
    let t = Instant::now();
    let out = w.d.run(&["rm", &id.workspace.to_string()], "");
    assert!(!out.status.success(), "{out:?}");
    assert!(
        t.elapsed() < Duration::from_secs(30),
        "rm took {:?}",
        t.elapsed()
    );
    let t = Instant::now();
    let out = w.d.run(&["rm", "--force", &id.workspace.to_string()], "");
    assert!(out.status.success(), "{out:?}\n{}", w.d.log());
    assert!(
        t.elapsed() < Duration::from_secs(30),
        "rm --force took {:?}",
        t.elapsed()
    );
    assert!(w.d.workspaces().await.is_empty());
}

/// A transcript its owner deleted stays deleted: the sandbox's next turn
/// end does not bring it back.
#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_transcript_is_not_captured_again() {
    let (w, id) = up(Vec::new()).await;
    append(
        &w,
        &id,
        &line("user", serde_json::json!("my key is hunter2-long-secret")),
    );
    turn(&w, &id).await;
    until_chat_has(&w, &id, "hunter2").await;
    let r =
        w.d.request(Request::TranscriptDelete {
            workspace: id.workspace.clone(),
        })
        .await;
    assert_eq!(r, Response::Ok);
    append(
        &w,
        &id,
        &line(
            "assistant",
            serde_json::json!([{"type": "text", "text": "later"}]),
        ),
    );
    turn(&w, &id).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(get(&w, &id).await.is_none(), "it came back");
    let out = w.d.run(&["rm", &id.workspace.to_string()], "");
    assert!(out.status.success(), "{out:?}");
    assert!(get(&w, &id).await.is_none(), "it came back");
}

/// Prompts and messages are scrubbed like the logs.
#[tokio::test(flavor = "multi_thread")]
async fn what_is_said_of_a_workspace_is_scrubbed_too() {
    let w = World::start();
    w.add_credential();
    let id = w.d.new_agent(&[
        WIDGET,
        "push with ghp_abcdefghijklmnopqrstuvwxyz0123",
        "--agent",
        "claude",
        "--cred",
        "anthropic",
    ]);
    w.wait_running(&id).await;
    turn(&w, &id).await;
    let deadline = Instant::now() + Duration::from_secs(30);
    let t = loop {
        if let Some(t) = get(&w, &id).await {
            break t;
        }
        assert!(Instant::now() < deadline, "{}", w.d.log());
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let json = serde_json::to_string(&t.meta).unwrap();
    assert!(!json.contains("abcdefghijklmnopqrstuvwxyz0123"), "{json}");
}

/// A long list comes in pages that each fit a frame.
#[tokio::test(flavor = "multi_thread")]
async fn the_list_comes_in_pages() {
    let (w, a) = up(vec![("DINE_TRANSCRIPT_LIST_BYTES".into(), "200".into())]).await;
    let b = w.d.new_agent(&[
        WIDGET,
        PROMPT,
        "--agent",
        "claude",
        "--cred",
        "anthropic",
        "--memory",
        "512M",
    ]);
    w.wait_running(&b).await;
    for id in [&a, &b] {
        append(&w, id, &line("user", serde_json::json!("count the tests")));
        turn(&w, id).await;
        until_chat_has(&w, id, "count the tests").await;
    }
    let mut seen = Vec::new();
    let mut before = None;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match w
            .d
            .request(Request::TranscriptList {
                query: None,
                before,
            })
            .await
        {
            Response::Transcripts { transcripts, more } => {
                seen.extend(transcripts.iter().map(|t| t.meta.workspace.clone()));
                before = transcripts
                    .last()
                    .map(|t| (t.updated_ms, t.meta.workspace.clone()));
                if !more {
                    break;
                }
            }
            other => panic!("{other:?}"),
        }
        assert!(Instant::now() < deadline);
    }
    seen.sort();
    let mut want = vec![a.workspace.clone(), b.workspace.clone()];
    want.sort();
    assert_eq!(seen, want);
}
