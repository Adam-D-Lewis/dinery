//! `dine` inside a sandbox: what each command asks dined and what it
//! prints, against a stand-in for dined on the uplink socket; and the
//! uplink itself, which carries those requests up a pipe to dined.

use dine_proto::delegate::{Delegate, Down, Parent, SandboxRequest, Up};
use dine_proto::{
    AgentInfo, AgentSpec, AgentStatus, Harness, ProjectSource, Response, SandboxState,
};
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

fn tmpdir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("dine-delegate-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn write_frame(w: &mut impl Write, msg: &impl serde::Serialize) {
    w.write_all(&dine_proto::frame::encode(msg)).unwrap();
    w.flush().unwrap();
}

fn read_frame<T: serde::de::DeserializeOwned>(r: &mut impl Read) -> T {
    let mut len = [0u8; 4];
    r.read_exact(&mut len).unwrap();
    let mut body = vec![0u8; u32::from_be_bytes(len) as usize];
    r.read_exact(&mut body).unwrap();
    serde_json::from_slice(&body).unwrap()
}

/// Stands in for dined behind the uplink socket in `dir`: answers each
/// connection with the next reply and returns the requests it got.
fn fake_dined(dir: &Path, replies: Vec<Response>) -> std::thread::JoinHandle<Vec<SandboxRequest>> {
    let l = UnixListener::bind(dir.join("dined.sock")).unwrap();
    std::thread::spawn(move || {
        let mut got = Vec::new();
        for reply in replies {
            let (mut s, _) = l.accept().unwrap();
            got.push(read_frame(&mut s));
            write_frame(&mut s, &reply);
        }
        got
    })
}

/// Runs `dine <args>` as the sandbox's agent `parent01` would.
fn dine(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_dine-guest"))
        .arg0("dine")
        .args(args)
        .env("DINE_RUN", dir)
        .env("DINE_SESSION", "parent01.1")
        .output()
        .unwrap()
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn agent(id: &str, status: AgentStatus, since: u64) -> AgentInfo {
    AgentInfo {
        id: id.parse().unwrap(),
        harness: Harness::Claude,
        prompt: Some("fix the login form".into()),
        name: None,
        status,
        activity: None,
        since: Some(since),
        stopped: false,
        started_by: None,
        note: None,
        stalled_since: None,
        stalled_why: None,
        pid: None,
        unseen_since: None,
        unpushed: None,
        unpushed_at: None,
        cut_short: None,
        model: None,
    }
}

fn delegate(id: &str, machine: &str, parent: Option<&str>, a: AgentInfo) -> Delegate {
    Delegate {
        machine: format!("{machine}-id"),
        machine_name: machine.into(),
        id: id.parse().unwrap(),
        name: "app".into(),
        state: SandboxState::Running,
        detail: None,
        projects: vec!["app".into()],
        agents: vec![a],
        parent: parent.map(|p| Parent {
            machine: "lab-id".into(),
            agent: p.parse().unwrap(),
            depth: 1,
        }),
        paused: None,
        vitals: None,
        left: vec![],
        credentials: vec![],
    }
}

#[test]
fn new_asks_for_a_child_with_the_repos_agent_machine_and_prompt_and_prints_its_id() {
    let dir = tmpdir("new");
    let server = fake_dined(
        &dir,
        vec![Response::Created {
            agent: "child001".parse().unwrap(),
            notes: vec![],
        }],
    );
    let out = dine(
        &dir,
        &[
            "new",
            "https://github.com/example/app",
            "--agent",
            "codex",
            "--machine",
            "lab",
            "--no-attach",
            "fix the login form",
        ],
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout).trim(), "child001");
    assert_eq!(
        server.join().unwrap(),
        vec![SandboxRequest::New {
            projects: vec![ProjectSource::Git {
                url: "https://github.com/example/app".into(),
                branch: None,
            }],
            agent: AgentSpec {
                harness: Harness::Codex,
                prompt: Some("fix the login form".into()),
            },
            machine: Some("lab".into()),
            from: Some("parent01.1".into()),
            model: None,
        }]
    );
}

#[test]
fn a_refusal_from_dined_is_printed_and_fails_the_command() {
    let dir = tmpdir("refused");
    let message = "this sandbox is at delegation depth 2 and the limit is 2".to_owned();
    let server = fake_dined(&dir, vec![Response::Error { message }]);
    let out = dine(&dir, &["new", "--agent", "claude", "write the docs"]);
    assert!(!out.status.success());
    assert!(
        text(&out.stderr).contains("delegation depth 2"),
        "{}",
        text(&out.stderr)
    );
    server.join().unwrap();
}

#[test]
fn ls_shows_this_sandbox_and_its_children_with_their_machines() {
    let dir = tmpdir("ls");
    let server = fake_dined(
        &dir,
        vec![Response::Delegates {
            delegates: vec![
                delegate(
                    "parent01",
                    "lab",
                    None,
                    agent("parent01", AgentStatus::Working, 1),
                ),
                delegate(
                    "child001",
                    "attic",
                    Some("parent01.1"),
                    agent("child001", AgentStatus::Idle, 1),
                ),
            ],
        }],
    );
    let out = dine(&dir, &["ls"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let shown = text(&out.stdout);
    let row = |id: &str| {
        shown
            .lines()
            .find(|l| l.starts_with(id))
            .unwrap()
            .to_owned()
    };
    assert!(row("parent01").contains("this sandbox"), "{shown}");
    assert!(row("parent01").contains("working") && row("parent01").contains("lab"));
    assert!(row("child001").contains("idle") && row("child001").contains("attic"));
    assert!(row("child001").contains("child of parent01.1"), "{shown}");
    assert_eq!(server.join().unwrap(), vec![SandboxRequest::List]);
}

#[test]
fn show_prints_the_status_and_the_end_of_the_terminal() {
    let dir = tmpdir("show");
    let server = fake_dined(
        &dir,
        vec![Response::Screen {
            status: AgentStatus::NeedsInput,
            text: "Should I push to main?".into(),
            stalled: None,
        }],
    );
    let out = dine(&dir, &["show", "child001", "--lines", "40"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let shown = text(&out.stdout);
    assert!(shown.contains("needs input"), "{shown}");
    assert!(shown.contains("Should I push to main?"), "{shown}");
    assert_eq!(
        server.join().unwrap(),
        vec![SandboxRequest::Show {
            agent: "child001".parse().unwrap(),
            lines: 40,
        }]
    );
}

#[test]
fn send_types_a_follow_up_prompt() {
    let dir = tmpdir("send");
    let server = fake_dined(&dir, vec![Response::Ok]);
    let out = dine(&dir, &["send", "child001.2", "yes, push to a branch"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(
        server.join().unwrap(),
        vec![SandboxRequest::Send {
            agent: "child001.2".parse().unwrap(),
            text: "yes, push to a branch".into(),
        }]
    );
}

#[test]
fn agent_starts_another_agent_in_a_sandbox() {
    let dir = tmpdir("agent");
    let server = fake_dined(
        &dir,
        vec![Response::Created {
            agent: "child001.1".parse().unwrap(),
            notes: vec![],
        }],
    );
    let out = dine(
        &dir,
        &["agent", "child001", "--agent", "claude", "review it"],
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout).trim(), "child001.1");
    assert_eq!(
        server.join().unwrap(),
        vec![SandboxRequest::AddAgent {
            workspace: "child001".parse().unwrap(),
            agent: AgentSpec {
                harness: Harness::Claude,
                prompt: Some("review it".into()),
            },
        }]
    );
}

#[test]
fn wait_returns_once_the_agent_stops_working() {
    let dir = tmpdir("wait");
    let list = |status, since| Response::Delegates {
        delegates: vec![delegate(
            "child001",
            "lab",
            Some("parent01"),
            agent("child001", status, since),
        )],
    };
    let server = fake_dined(
        &dir,
        vec![
            list(AgentStatus::Working, 10),
            list(AgentStatus::Working, 10),
            list(AgentStatus::Idle, 20),
        ],
    );
    let out = Command::new(env!("CARGO_BIN_EXE_dine-guest"))
        .arg0("dine")
        .args(["wait", "child001"])
        .env("DINE_RUN", &dir)
        .env("DINE_WAIT_POLL_MS", "10")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains("idle"), "{}", text(&out.stdout));
    assert_eq!(server.join().unwrap().len(), 3);
}

#[test]
fn wait_does_not_take_an_idle_status_from_before_a_follow_up_for_the_answer() {
    let dir = tmpdir("wait-stale");
    let list = |status, since| Response::Delegates {
        delegates: vec![delegate(
            "child001",
            "lab",
            Some("parent01"),
            agent("child001", status, since),
        )],
    };
    // Idle since before `dine send`, then working on it, then idle again.
    let server = fake_dined(
        &dir,
        vec![
            list(AgentStatus::Idle, 10),
            list(AgentStatus::Working, 30),
            list(AgentStatus::Idle, 40),
        ],
    );
    let out = Command::new(env!("CARGO_BIN_EXE_dine-guest"))
        .arg0("dine")
        .args(["wait", "child001"])
        .env("DINE_RUN", &dir)
        .env("DINE_WAIT_POLL_MS", "10")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(server.join().unwrap().len(), 3);
}

#[test]
fn the_uplink_carries_each_request_up_the_pipe_and_its_reply_back() {
    let dir = tmpdir("uplink");
    let mut up = Command::new(env!("CARGO_BIN_EXE_dine-guest"))
        .arg("uplink")
        .env("DINE_RUN", &dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let socket = dir.join("dined.sock");
    let start = Instant::now();
    while !socket.exists() {
        assert!(start.elapsed() < Duration::from_secs(5), "no socket");
        std::thread::sleep(Duration::from_millis(10));
    }
    let mut client = UnixStream::connect(&socket).unwrap();
    write_frame(&mut client, &SandboxRequest::List);

    let mut pipe_out = up.stdout.take().unwrap();
    let got: Up = read_frame(&mut pipe_out);
    assert_eq!(got.request, SandboxRequest::List);
    let mut pipe_in = up.stdin.take().unwrap();
    write_frame(
        &mut pipe_in,
        &Down {
            id: got.id,
            response: Response::Delegates { delegates: vec![] },
        },
    );
    let reply: Response = read_frame(&mut client);
    assert_eq!(reply, Response::Delegates { delegates: vec![] });

    // dined going away ends the uplink, and the socket with it.
    drop(pipe_in);
    let start = Instant::now();
    while up.try_wait().unwrap().is_none() {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "uplink kept running"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!socket.exists());
}

#[test]
fn without_an_uplink_dine_says_how_to_get_one() {
    let dir = tmpdir("none");
    let out = dine(&dir, &["ls"]);
    assert!(!out.status.success());
    assert!(text(&out.stderr).contains("dined"), "{}", text(&out.stderr));
}

#[test]
fn notify_asks_dined_to_tell_the_owner_with_the_title_channels_and_message() {
    let dir = tmpdir("notify");
    let said = |l: &str| Response::Notified {
        lines: vec![l.into()],
    };
    let server = fake_dined(&dir, vec![said("email: sent"), said("push: sent")]);
    let out = dine(
        &dir,
        &[
            "notify",
            "--title",
            "Tests pass",
            "--email",
            "All 412 tests pass.",
        ],
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout).trim(), "email: sent");
    // The message can also come on stdin, for long Markdown.
    let mut child = Command::new(env!("CARGO_BIN_EXE_dine-guest"))
        .arg0("dine")
        .args(["notify", "--push", "-"])
        .env("DINE_RUN", &dir)
        .env("DINE_SESSION", "parent01.1")
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"# Digest\n\n- one\n")
        .unwrap();
    assert!(child.wait().unwrap().success());
    assert_eq!(
        server.join().unwrap(),
        vec![
            SandboxRequest::Notify {
                title: Some("Tests pass".into()),
                text: "All 412 tests pass.".into(),
                email: true,
                push: false,
                from: Some("parent01.1".into()),
            },
            SandboxRequest::Notify {
                title: None,
                text: "# Digest\n\n- one\n".into(),
                email: false,
                push: true,
                from: Some("parent01.1".into()),
            },
        ]
    );
}

#[test]
fn notify_without_a_message_says_how_to_use_it_and_asks_nothing() {
    let dir = tmpdir("notify-usage");
    let out = dine(&dir, &["notify", "--email"]);
    assert!(!out.status.success());
    assert!(
        text(&out.stderr).contains("dine notify"),
        "{}",
        text(&out.stderr)
    );
}

fn published(id: &str, title: &str) -> dine_proto::artifacts::Artifact {
    dine_proto::artifacts::Artifact {
        id: id.into(),
        title: title.into(),
        format: dine_proto::artifacts::Format::Markdown,
        size: 2048,
        created_ms: 1_700_000_000_000,
        workspace: "parent01".parse().unwrap(),
        agent: None,
        agent_title: "Report".into(),
        owner: None,
        run: None,
        untrusted: false,
        media: None,
        files: vec![],
    }
}

#[test]
fn artifact_publish_sends_the_file_and_prints_its_page_and_list_shows_them() {
    let dir = tmpdir("artifact");
    let doc = dir.join("q3.md");
    std::fs::write(&doc, "# Q3\n").unwrap();
    let a = published("0123456789abcdef", "Q3");
    let server = fake_dined(
        &dir,
        vec![
            Response::ArtifactUpload {
                upload: "u1".into(),
            },
            Response::Ok,
            Response::ArtifactPublished {
                artifact: a.clone(),
                url: "https://dine.example.com/artifacts/0123456789abcdef".into(),
                removed_links: vec![],
            },
            Response::Artifacts { artifacts: vec![a] },
        ],
    );
    let out = dine(
        &dir,
        &[
            "artifact",
            "publish",
            doc.to_str().unwrap(),
            "--title",
            "Q3",
        ],
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout).trim(),
        "https://dine.example.com/artifacts/0123456789abcdef"
    );
    let out = dine(&dir, &["artifact", "list"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let listed = text(&out.stdout);
    assert!(
        listed.contains("0123456789abcdef") && listed.contains("Q3") && listed.contains("2.0 KiB"),
        "{listed}"
    );
    assert_eq!(
        server.join().unwrap(),
        vec![
            SandboxRequest::ArtifactBegin {
                file: "q3.md".into(),
                size: 5,
                title: Some("Q3".into()),
                from: Some("parent01.1".into()),
                files: vec![],
            },
            SandboxRequest::ArtifactPiece {
                upload: "u1".into(),
                part: 0,
                offset: 0,
                data: "IyBRMwo=".into(),
            },
            SandboxRequest::ArtifactFinish {
                upload: "u1".into()
            },
            SandboxRequest::ArtifactList,
        ]
    );
}

/// A link whose address publishing removed is named, so the agent can fix
/// it; the page's address is still the only thing on stdout.
#[test]
fn artifact_publish_names_each_link_that_lost_its_address() {
    let dir = tmpdir("artifact-links");
    let doc = dir.join("r.html");
    std::fs::write(&doc, "<a href=\"report.pdf\">PDF</a>").unwrap();
    let mut a = published("0123456789abcdef", "R");
    a.format = dine_proto::artifacts::Format::Html;
    let _server = fake_dined(
        &dir,
        vec![
            Response::ArtifactUpload {
                upload: "u1".into(),
            },
            Response::Ok,
            Response::ArtifactPublished {
                artifact: a,
                url: "https://dine.example.com/artifacts/0123456789abcdef".into(),
                removed_links: vec![
                    "report.pdf".into(),
                    "data:application/pdf;base64,JVBE...".into(),
                ],
            },
        ],
    );
    let out = dine(&dir, &["artifact", "publish", doc.to_str().unwrap()]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout).trim(),
        "https://dine.example.com/artifacts/0123456789abcdef"
    );
    let err = text(&out.stderr);
    assert!(
        err.contains("2 links lost their address")
            && err.contains("  report.pdf\n")
            && err.contains("  data:application/pdf;base64,JVBE...\n")
            && err.contains("plain text"),
        "{err}"
    );
}

#[test]
fn artifact_publish_sends_a_file_larger_than_a_frame_in_pieces_in_order() {
    use dine_proto::artifacts::CHUNK;
    let dir = tmpdir("artifact-big");
    let big = dir.join("big.html");
    let body: Vec<u8> = (0..2 * CHUNK + 3).map(|i| b'a' + (i % 26) as u8).collect();
    std::fs::write(&big, &body).unwrap();
    let server = fake_dined(
        &dir,
        vec![
            Response::ArtifactUpload {
                upload: "u1".into(),
            },
            Response::Ok,
            Response::Ok,
            Response::Ok,
            Response::ArtifactPublished {
                artifact: published("0123456789abcdef", "big"),
                url: "https://dine.example.com/artifacts/0123456789abcdef".into(),
                removed_links: vec![],
            },
        ],
    );
    let out = dine(&dir, &["artifact", "publish", big.to_str().unwrap()]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let got = server.join().unwrap();
    assert!(
        matches!(&got[0], SandboxRequest::ArtifactBegin { size, .. } if *size == body.len() as u64)
    );
    let mut sent = Vec::new();
    for r in &got[1..4] {
        match r {
            SandboxRequest::ArtifactPiece {
                upload,
                part: 0,
                offset,
                data,
            } => {
                assert_eq!((upload.as_str(), *offset), ("u1", sent.len() as u64));
                let piece = data_encoding::BASE64.decode(data.as_bytes()).unwrap();
                assert!(piece.len() <= CHUNK);
                sent.extend(piece);
            }
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(sent, body);
    assert!(matches!(&got[4], SandboxRequest::ArtifactFinish { .. }));
}

#[test]
fn artifact_publish_refuses_a_missing_file_without_asking_dined() {
    let dir = tmpdir("artifact-missing");
    for args in [
        vec!["artifact", "publish", "/nope/missing.md"],
        vec!["artifact", "publish"],
    ] {
        let out = dine(&dir, &args);
        assert!(!out.status.success(), "{args:?}");
        assert!(
            !text(&out.stderr).contains("cannot reach dined"),
            "{args:?}: {}",
            text(&out.stderr)
        );
    }
}

#[test]
fn a_sandbox_that_may_not_delegate_gets_every_guide_but_the_delegation_one() {
    let home = tmpdir("guide");
    let guide = |args: &[&str]| {
        let ok = Command::new(env!("CARGO_BIN_EXE_dine-guest"))
            .args(args)
            .env("HOME", &home)
            .status()
            .unwrap()
            .success();
        assert!(ok, "{args:?}");
    };
    let skill = |place: &str, name: &str| home.join(place).join(name).join("SKILL.md");
    let places = [".claude/skills", ".codex/skills", ".agents/skills"];
    guide(&["guide"]);
    for place in places {
        let text = std::fs::read_to_string(skill(place, "dine-delegate")).unwrap();
        assert!(text.starts_with("---\nname: dine-delegate\n"), "{text}");
    }
    // Turned off: the delegation guide goes, the others stay.
    guide(&["guide", "--no-delegate"]);
    for place in places {
        assert!(!skill(place, "dine-delegate").exists(), "{place}");
        assert!(skill(place, "dine-notify").exists(), "{place}");
        assert!(skill(place, "dine-artifact").exists(), "{place}");
        assert!(skill(place, "dine-call").exists(), "{place}");
    }
    // A sandbox that never had it is fine too.
    guide(&["guide", "--no-delegate"]);
}

fn call(state: dine_proto::calls::State) -> dine_proto::calls::Call {
    use dine_proto::calls::*;
    Call {
        id: "0123456789abcdef".into(),
        ask: Ask {
            to: "+442079460123".into(),
            business: "Example Bistro".into(),
            on_behalf_of: "Bob".into(),
            goal: "Book a table for 2 at 19:30 on Friday.".into(),
            source: Some("https://bistro.example.com/contact".into()),
        },
        state,
        created_ms: 1,
        workspace: "parent01".parse().unwrap(),
        agent: None,
        agent_title: "Dinner plans".into(),
        owner: None,
        limits: None,
        decided_by: None,
        decided_ms: None,
        provider_id: None,
        transcript: vec![],
        outcome: None,
        ended_reason: None,
        recording_url: None,
        cost_milli_usd: None,
        started_ms: None,
        ended_ms: None,
    }
}

#[test]
fn call_asks_for_approval_then_follows_the_call_and_prints_its_outcome() {
    use dine_proto::calls::{Outcome, Speaker, State, Turn};
    let dir = tmpdir("call");
    let mut ended = call(State::Ended);
    ended.transcript = vec![
        Turn {
            who: Speaker::Assistant,
            text: "Hello, I'm an AI assistant calling on behalf of Bob.".into(),
        },
        Turn {
            who: Speaker::Callee,
            text: "19:30 Friday is fine.".into(),
        },
    ];
    ended.outcome = Some(Outcome {
        achieved: true,
        summary: "Booked for 2 at 19:30 on Friday.".into(),
        reference: Some("B-42".into()),
        ..Default::default()
    });
    ended.recording_url = Some("https://storage.vapi.example/rec.wav".into());
    let server = fake_dined(
        &dir,
        vec![
            Response::CallAsked {
                call: call(State::AwaitingApproval),
                url: "https://dine.example.com/calls/0123456789abcdef".into(),
            },
            Response::Call {
                call: call(State::Ringing),
            },
            Response::Call { call: ended },
        ],
    );
    let out = Command::new(env!("CARGO_BIN_EXE_dine-guest"))
        .arg0("dine")
        .args([
            "call",
            "--to",
            "+44 20 7946 0123",
            "--business",
            "Example Bistro",
            "--for",
            "Bob",
            "--source",
            "https://bistro.example.com/contact",
            "Book a table for 2 at 19:30 on Friday.",
        ])
        .env("DINE_RUN", &dir)
        .env("DINE_SESSION", "parent01.1")
        .env("DINE_CALL_POLL_MS", "10")
        .output()
        .unwrap();
    let stdout = text(&out.stdout);
    assert!(out.status.success(), "{stdout}{}", text(&out.stderr));
    assert!(
        stdout.contains("https://dine.example.com/calls/0123456789abcdef"),
        "{stdout}"
    );
    assert!(stdout.contains("ringing"), "{stdout}");
    assert!(stdout.contains("Callee: 19:30 Friday is fine."), "{stdout}");
    assert!(
        stdout.contains("Booked for 2 at 19:30 on Friday."),
        "{stdout}"
    );
    assert!(stdout.contains("B-42"), "{stdout}");
    assert!(
        stdout.contains("https://storage.vapi.example/rec.wav"),
        "{stdout}"
    );
    let got = server.join().unwrap();
    match &got[0] {
        SandboxRequest::Call { ask, from } => {
            assert_eq!(ask.to, "+44 20 7946 0123");
            assert_eq!(ask.business, "Example Bistro");
            assert_eq!(ask.on_behalf_of, "Bob");
            assert_eq!(ask.goal, "Book a table for 2 at 19:30 on Friday.");
            assert_eq!(
                ask.source.as_deref(),
                Some("https://bistro.example.com/contact")
            );
            assert_eq!(from.as_deref(), Some("parent01.1"));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        got[1],
        SandboxRequest::CallGet {
            id: "0123456789abcdef".into()
        }
    );
}

#[test]
fn a_declined_call_fails_the_command_and_says_so() {
    let dir = tmpdir("call-declined");
    let _server = fake_dined(
        &dir,
        vec![
            Response::CallAsked {
                call: call(dine_proto::calls::State::AwaitingApproval),
                url: "https://dine.example.com/calls/0123456789abcdef".into(),
            },
            Response::Call {
                call: call(dine_proto::calls::State::Declined),
            },
        ],
    );
    let out = Command::new(env!("CARGO_BIN_EXE_dine-guest"))
        .arg0("dine")
        .args([
            "call",
            "--to",
            "+442079460123",
            "--business",
            "Example Bistro",
            "--for",
            "Bob",
            "Book a table.",
        ])
        .env("DINE_RUN", &dir)
        .env("DINE_CALL_POLL_MS", "10")
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(
        text(&out.stdout).contains("declined"),
        "{}",
        text(&out.stdout)
    );
}

#[test]
fn call_without_a_number_business_or_name_asks_nothing() {
    let dir = tmpdir("call-usage");
    for args in [
        vec!["call", "Book a table."],
        vec![
            "call",
            "--to",
            "+442079460123",
            "--for",
            "Bob",
            "Book a table.",
        ],
        vec![
            "call",
            "--to",
            "+442079460123",
            "--business",
            "X",
            "Book a table.",
        ],
        vec![
            "call",
            "--to",
            "+442079460123",
            "--business",
            "X",
            "--for",
            "Bob",
        ],
    ] {
        let out = dine(&dir, &args);
        assert!(!out.status.success(), "{args:?}");
        assert!(
            text(&out.stderr).contains("usage: dine call"),
            "{args:?}: {}",
            text(&out.stderr)
        );
    }
}

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";

#[test]
fn artifact_publish_brings_the_images_a_document_refers_to_beside_it() {
    let dir = tmpdir("artifact-images");
    let docs = dir.join("docs");
    std::fs::create_dir_all(docs.join("img")).unwrap();
    std::fs::write(docs.join("img/a.png"), PNG).unwrap();
    std::fs::write(
        docs.join("chart.svg"),
        b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>",
    )
    .unwrap();
    std::fs::write(docs.join("notes.txt"), b"not an image").unwrap();
    let md = docs.join("r.md");
    std::fs::write(
        &md,
        "# R\n\n![a](img/a.png) ![chart](./chart.svg \"Chart\") ![again](img/a.png)\n\
         ![remote](https://example.com/b.png) ![gone](missing.png) [notes](notes.txt)\n\
         ![ref][c]\n\n[c]: <img/a.png>\n",
    )
    .unwrap();
    let server = fake_dined(
        &dir,
        vec![
            Response::ArtifactUpload {
                upload: "u1".into(),
            },
            Response::Ok,
            Response::Ok,
            Response::Ok,
            Response::ArtifactPublished {
                artifact: published("0123456789abcdef", "R"),
                url: "https://dine.example.com/artifacts/0123456789abcdef".into(),
                removed_links: vec![],
            },
        ],
    );
    let out = dine(&dir, &["artifact", "publish", md.to_str().unwrap()]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    // The one that is not there is named, so the agent can fix it.
    assert!(
        text(&out.stderr).contains("missing.png"),
        "{}",
        text(&out.stderr)
    );
    let got = server.join().unwrap();
    let files = match &got[0] {
        SandboxRequest::ArtifactBegin { files, .. } => files.clone(),
        other => panic!("{other:?}"),
    };
    let named: Vec<(&str, u64)> = files.iter().map(|f| (f.path.as_str(), f.size)).collect();
    assert_eq!(named, [("img/a.png", PNG.len() as u64), ("chart.svg", 41)]);
    let parts: Vec<(u32, Vec<u8>)> = got[1..4]
        .iter()
        .map(|r| match r {
            SandboxRequest::ArtifactPiece { part, data, .. } => (
                *part,
                data_encoding::BASE64.decode(data.as_bytes()).unwrap(),
            ),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(parts[1], (1, PNG.to_vec()));
    assert_eq!(parts[2].0, 2);
}

#[test]
fn artifact_publish_refuses_an_image_outside_the_documents_folder_and_sends_nothing() {
    let dir = tmpdir("artifact-escape");
    let docs = dir.join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(dir.join("secret.png"), PNG).unwrap();
    std::os::unix::fs::symlink(dir.join("secret.png"), docs.join("link.png")).unwrap();
    for (name, body) in [
        ("up.md", "![x](../secret.png)"),
        ("link.md", "![x](link.png)"),
        ("page.html", "<p><IMG alt=x SRC='../secret.png'></p>"),
    ] {
        let doc = docs.join(name);
        std::fs::write(&doc, body).unwrap();
        let server = fake_dined(&dir, vec![]);
        let out = dine(&dir, &["artifact", "publish", doc.to_str().unwrap()]);
        assert!(!out.status.success(), "{name}");
        assert!(
            text(&out.stderr).contains("outside"),
            "{name}: {}",
            text(&out.stderr)
        );
        assert!(server.join().unwrap().is_empty(), "{name}");
        let _ = std::fs::remove_file(dir.join("dined.sock"));
    }
}

/// Runs `dine <args>` and returns what the fake dined got, checking it succeeded.
fn asked(name: &str, args: &[&str], reply: Response) -> (Vec<SandboxRequest>, String) {
    let dir = tmpdir(name);
    let server = fake_dined(&dir, vec![reply]);
    let out = dine(&dir, args);
    assert!(out.status.success(), "{}", text(&out.stderr));
    (server.join().unwrap(), text(&out.stdout))
}

#[test]
fn say_puts_a_message_in_the_orchestrator_chat() {
    let (got, _) = asked(
        "say",
        &["say", "Two agents work: k3x9ab2q and p7m2c8rd."],
        Response::Ok,
    );
    assert_eq!(
        got,
        vec![SandboxRequest::Say {
            text: "Two agents work: k3x9ab2q and p7m2c8rd.".into()
        }]
    );
}

#[test]
fn ask_proposes_a_typed_request_and_prints_its_id() {
    use dine_proto::chat::Proposal;
    let reply = || Response::ChatAsked { id: 7 };
    let (got, out) = asked(
        "ask-remove",
        &[
            "ask",
            "--remove",
            "k3x9ab2q",
            "--why",
            "finished a week ago",
        ],
        reply(),
    );
    assert_eq!(out.trim(), "7");
    assert_eq!(
        got,
        vec![SandboxRequest::Ask {
            proposal: Proposal::Remove {
                workspace: "k3x9ab2q".parse().unwrap()
            },
            why: "finished a week ago".into(),
        }]
    );
    let (got, _) = asked(
        "ask-grant",
        &["ask", "--grant", "github", "--to", "k3x9ab2q"],
        reply(),
    );
    assert_eq!(
        got,
        vec![SandboxRequest::Ask {
            proposal: Proposal::Grant {
                workspace: "k3x9ab2q".parse().unwrap(),
                credential: "github".into()
            },
            why: String::new(),
        }]
    );
    let (got, _) = asked(
        "ask-new",
        &[
            "ask",
            "--new",
            "https://github.com/example/app",
            "--agent",
            "codex",
            "--cred",
            "github",
            "--cred",
            "aws-dev",
            "--machine",
            "lab",
            "fix the login form",
        ],
        reply(),
    );
    assert_eq!(
        got,
        vec![SandboxRequest::Ask {
            proposal: Proposal::New {
                projects: vec![ProjectSource::Git {
                    url: "https://github.com/example/app".into(),
                    branch: None
                }],
                harness: Harness::Codex,
                prompt: "fix the login form".into(),
                credentials: vec!["github".into(), "aws-dev".into()],
                machine: Some("lab".into()),
                model: None,
            },
            why: String::new(),
        }]
    );
    let (got, _) = asked(
        "ask-answer",
        &["ask", "--answer", "k3x9ab2q.1", "2"],
        reply(),
    );
    assert_eq!(
        got,
        vec![SandboxRequest::Ask {
            proposal: Proposal::Answer {
                agent: "k3x9ab2q.1".parse().unwrap(),
                text: "2".into(),
                screen: String::new(),
            },
            why: String::new(),
        }]
    );
}

#[test]
fn ask_without_exactly_one_kind_is_refused_before_asking() {
    let dir = tmpdir("ask-none");
    for args in [
        &["ask", "--why", "x"][..],
        &[
            "ask", "--remove", "k3x9ab2q", "--grant", "github", "--to", "k3x9ab2q",
        ][..],
        &["ask", "--grant", "github"][..],
    ] {
        let out = dine(&dir, args);
        assert!(!out.status.success(), "{args:?}");
        assert!(text(&out.stderr).contains("usage"), "{}", text(&out.stderr));
    }
}

#[test]
fn pause_stop_start_kill_and_interrupt_name_one_sandbox_or_agent() {
    let ws = || "k3x9ab2q".parse().unwrap();
    let agent = || "k3x9ab2q.1".parse().unwrap();
    for (args, want) in [
        (
            ["pause", "k3x9ab2q"],
            SandboxRequest::Pause { workspace: ws() },
        ),
        (
            ["stop", "k3x9ab2q"],
            SandboxRequest::Stop { workspace: ws() },
        ),
        (
            ["start", "k3x9ab2q"],
            SandboxRequest::Start { workspace: ws() },
        ),
        (
            ["kill", "k3x9ab2q.1"],
            SandboxRequest::StopAgent { agent: agent() },
        ),
        (
            ["interrupt", "k3x9ab2q.1"],
            SandboxRequest::Interrupt { agent: agent() },
        ),
    ] {
        let (got, _) = asked(args[0], &args, Response::Ok);
        assert_eq!(got, vec![want]);
    }
}

#[test]
fn ls_json_prints_every_field_for_a_program_to_read() {
    let mut d = delegate(
        "child001",
        "attic",
        None,
        agent("child001", AgentStatus::Idle, 1),
    );
    d.left = vec!["child001 has work running: 42 cargo build".into()];
    let (got, out) = asked(
        "ls-json",
        &["ls", "--json"],
        Response::Delegates {
            delegates: vec![d.clone()],
        },
    );
    assert_eq!(got, vec![SandboxRequest::List]);
    let back: Vec<Delegate> = serde_json::from_str(&out).unwrap();
    assert_eq!(back, vec![d]);
}
