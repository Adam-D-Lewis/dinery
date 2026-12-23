//! Runs a real PTY session on the host and talks to it the way dined does.

use dine_proto::term::{TermDecoder, TermFrame};
use dine_proto::{AgentStatus, At, AttachHello};
use std::io::{Read, Write};
use std::ops::Not;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_dine-guest");

/// A session server a test started, ended when the test is done, failed
/// or not: one left behind keeps running for good and holds the test
/// run's output open, so `cargo test | tail` never ends.
struct Server(Child);

impl std::ops::Deref for Server {
    type Target = Child;
    fn deref(&self) -> &Child {
        &self.0
    }
}

impl std::ops::DerefMut for Server {
    fn deref_mut(&mut self) -> &mut Child {
        &mut self.0
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start(run_dir: &Path, id: &str, argv: &[&str]) -> Server {
    start_with(run_dir, id, &[], argv)
}

/// `start`, with `env` in the session server's environment, as dined
/// launches it.
fn start_with(run_dir: &Path, id: &str, env: &[(&str, &str)], argv: &[&str]) -> Server {
    let child = Command::new(BIN)
        .envs(env.iter().copied())
        .env("DINE_RUN", run_dir)
        .env("HOME", run_dir)
        .current_dir(run_dir)
        .args(["session", "run", id, "--"])
        .args(argv)
        .spawn()
        .unwrap();
    let sock = run_dir.join(format!("{id}.sock"));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !sock.exists() {
        assert!(Instant::now() < deadline, "session socket never appeared");
        std::thread::sleep(Duration::from_millis(20));
    }
    Server(child)
}

struct Client {
    sock: UnixStream,
    dec: TermDecoder,
}

impl Client {
    fn attach(run_dir: &Path, id: &str, interactive: bool) -> Client {
        let hello = AttachHello {
            interactive,
            cols: 80,
            rows: 24,
            activity: false,
            proofs: false,
            from: None,
        };
        Client::hello(run_dir, id, hello)
    }

    /// A watcher, as dined's monitor is, that also wants the activity line.
    fn watch_activity(run_dir: &Path, id: &str) -> Client {
        let hello = AttachHello {
            interactive: false,
            cols: 0,
            rows: 0,
            activity: true,
            proofs: false,
            from: None,
        };
        Client::hello(run_dir, id, hello)
    }

    fn hello(run_dir: &Path, id: &str, hello: AttachHello) -> Client {
        let mut sock = UnixStream::connect(run_dir.join(format!("{id}.sock"))).unwrap();
        sock.set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        sock.write_all(&TermFrame::Hello(hello).encode()).unwrap();
        Client {
            sock,
            dec: TermDecoder::default(),
        }
    }

    fn send(&mut self, f: TermFrame) {
        self.sock.write_all(&f.encode()).unwrap();
    }

    /// Reads frames until `pred` holds over the collected output or 10 s pass.
    fn until(
        &mut self,
        mut pred: impl FnMut(&str, &[TermFrame]) -> bool,
    ) -> (String, Vec<TermFrame>) {
        let deadline = Instant::now() + Duration::from_secs(10);
        let (mut text, mut frames) = (String::new(), Vec::new());
        let mut buf = [0u8; 4096];
        while !pred(&text, &frames) {
            assert!(
                Instant::now() < deadline,
                "timed out; output so far: {text:?} frames: {frames:?}"
            );
            match self.sock.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => self.dec.push(&buf[..n]),
                Err(_) => {}
            }
            while let Some(f) = self.dec.next_frame().unwrap() {
                if let TermFrame::Data(d) = &f {
                    text.push_str(&String::from_utf8_lossy(d));
                }
                frames.push(f);
            }
        }
        (text, frames)
    }
}

#[test]
fn typed_input_reaches_the_program_and_output_survives_detach() {
    let dir = tempdir();
    let mut child = start(
        &dir,
        "s1",
        &["sh", "-c", "echo ready; while read l; do echo got:$l; done"],
    );

    let mut a = Client::attach(&dir, "s1", true);
    a.until(|t, _| t.contains("ready"));
    a.send(TermFrame::Data(b"hello\r".to_vec()));
    a.until(|t, _| t.contains("got:hello"));
    drop(a);

    let mut b = Client::attach(&dir, "s1", true);
    let (text, _) = b.until(|t, _| t.contains("got:hello"));
    assert!(
        text.contains("ready"),
        "scrollback replays from the start: {text:?}"
    );

    child.kill().unwrap();
    child.wait().unwrap();
}

#[test]
fn resize_reaches_the_pty() {
    let dir = tempdir();
    let mut child = start(&dir, "s2", &["sh", "-c", "read x; stty size"]);
    let mut a = Client::attach(&dir, "s2", true);
    a.send(TermFrame::Resize {
        cols: 132,
        rows: 43,
    });
    std::thread::sleep(Duration::from_millis(200));
    a.send(TermFrame::Data(b"\r".to_vec()));
    a.until(|t, _| t.contains("43 132"));
    child.kill().unwrap();
    child.wait().unwrap();
}

#[test]
fn a_typist_of_size_zero_leaves_the_terminal_size_alone() {
    let dir = tempdir();
    let mut child = start(
        &dir,
        "s2z",
        &["sh", "-c", "read x; stty size; read y; echo done:$y"],
    );
    let mut a = Client::attach(&dir, "s2z", true);
    a.send(TermFrame::Resize {
        cols: 132,
        rows: 43,
    });
    std::thread::sleep(Duration::from_millis(200));
    let hello = AttachHello {
        interactive: true,
        cols: 0,
        rows: 0,
        activity: false,
        proofs: false,
        from: None,
    };
    let mut typist = Client::hello(&dir, "s2z", hello);
    typist.send(TermFrame::Data(b"\r".to_vec()));
    a.until(|t, _| t.contains("43 132"));
    typist.send(TermFrame::Data(b"go\r".to_vec()));
    a.until(|t, _| t.contains("done:go"));
    child.kill().unwrap();
    child.wait().unwrap();
}

#[test]
fn exit_code_and_hook_status_reach_watchers() {
    let dir = tempdir();
    let script = format!("{BIN} hook needs_input; read x; exit 7");
    let mut child = start(&dir, "s3", &["sh", "-c", &script]);

    let mut w = Client::attach(&dir, "s3", false);
    w.until(|_, f| f.contains(&TermFrame::Status(AgentStatus::NeedsInput)));

    let mut a = Client::attach(&dir, "s3", true);
    a.send(TermFrame::Data(b"\r".to_vec()));
    let (_, frames) = w.until(|_, f| f.contains(&TermFrame::Exit(7)));
    assert!(frames.contains(&TermFrame::Status(AgentStatus::Exited { code: 7 })));
    assert!(
        !frames.iter().any(|f| matches!(f, TermFrame::Data(_))),
        "watchers get no terminal data"
    );
    child.kill().unwrap();
    child.wait().unwrap();
}

fn kill(run_dir: &Path, id: &str) -> std::process::Output {
    Command::new(BIN)
        .env("DINE_RUN", run_dir)
        .args(["session", "kill", id])
        .output()
        .unwrap()
}

/// The exit code a new watcher is told first, if the program has exited.
fn exit_code(run_dir: &Path, id: &str) -> Option<i32> {
    let mut w = Client::attach(run_dir, id, false);
    let (_, frames) = w.until(|_, f| f.iter().any(|f| matches!(f, TermFrame::Status(_))));
    frames.iter().find_map(|f| match f {
        TermFrame::Status(AgentStatus::Exited { code }) => Some(*code),
        _ => None,
    })
}

#[test]
fn kill_ends_the_program_and_what_it_started_before_returning() {
    let dir = tempdir();
    let pidfile = dir.join("bg.pid");
    let script = format!(
        "sleep 1000 & echo $! > {}; echo ready; wait",
        pidfile.display()
    );
    let mut child = start(&dir, "k1", &["sh", "-c", &script]);
    Client::attach(&dir, "k1", true).until(|t, _| t.contains("ready"));
    let bg: u32 = std::fs::read_to_string(&pidfile)
        .unwrap()
        .trim()
        .parse()
        .unwrap();

    let out = kill(&dir, "k1");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        exit_code(&dir, "k1").is_some(),
        "kill returned before the program exited"
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while gone_or_zombie(bg).not() {
        assert!(
            Instant::now() < deadline,
            "the program's child {bg} survived"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    child.kill().unwrap();
    child.wait().unwrap();
}

#[test]
fn a_program_that_ignores_term_is_killed_after_a_grace_period() {
    let dir = tempdir();
    let mut child = start(
        &dir,
        "k2",
        &[
            "sh",
            "-c",
            "trap '' TERM; echo ready; while :; do sleep 0.1; done",
        ],
    );
    Client::attach(&dir, "k2", true).until(|t, _| t.contains("ready"));
    let out = kill(&dir, "k2");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(exit_code(&dir, "k2"), Some(128 + 9));
    child.kill().unwrap();
    child.wait().unwrap();
}

#[test]
fn killing_a_program_that_already_exited_succeeds_at_once() {
    let dir = tempdir();
    let mut child = start(&dir, "k3", &["sh", "-c", "exit 4"]);
    let deadline = Instant::now() + Duration::from_secs(5);
    while exit_code(&dir, "k3").is_none() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(50));
    }
    let t = Instant::now();
    assert!(kill(&dir, "k3").status.success());
    assert!(t.elapsed() < Duration::from_secs(1));
    assert_eq!(exit_code(&dir, "k3"), Some(4), "the first exit code stays");
    child.kill().unwrap();
    child.wait().unwrap();
}

fn gone_or_zombie(pid: u32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(_) => true,
        Ok(s) => s
            .rsplit(')')
            .next()
            .is_some_and(|r| r.trim_start().starts_with('Z')),
    }
}

/// Some agents run hooks with a cleaned environment, without `DINE_SESSION`.
#[test]
fn a_hook_with_a_wiped_environment_still_finds_its_session() {
    let dir = tempdir();
    let script = format!("env -i {BIN} hook needs_input; read x");
    let mut child = start(&dir, "s8", &["sh", "-c", &script]);
    let mut w = Client::attach(&dir, "s8", false);
    w.until(|_, f| f.contains(&TermFrame::Status(AgentStatus::NeedsInput)));
    child.kill().unwrap();
    child.wait().unwrap();
}

#[test]
fn watchers_that_ask_get_the_screens_last_line_as_it_changes() {
    let dir = tempdir();
    let script = "echo step one; read x; printf 'step two\r'; printf 'step three'; read y";
    let mut child = start(&dir, "s7", &["sh", "-c", script]);
    let activity = |line: &str| TermFrame::Activity(line.into());

    let mut w = Client::watch_activity(&dir, "s7");
    w.until(|_, f| f.contains(&activity("step one")));
    let mut plain = Client::attach(&dir, "s7", false);
    let mut a = Client::attach(&dir, "s7", true);
    a.send(TermFrame::Data(b"\r".to_vec()));
    let (_, frames) = w.until(|_, f| f.contains(&activity("step three")));
    assert!(
        !frames.contains(&activity("step two")),
        "the overwritten frame is not the screen's line: {frames:?}"
    );

    // A watcher that arrives later gets the current line at once.
    let mut late = Client::watch_activity(&dir, "s7");
    late.until(|_, f| f.contains(&activity("step three")));

    let waited = Instant::now();
    let (_, frames) = plain.until(|_, _| waited.elapsed() > Duration::from_secs(1));
    assert!(
        !frames.iter().any(|f| matches!(f, TermFrame::Activity(_))),
        "watchers that did not ask get no activity"
    );
    child.kill().unwrap();
    child.wait().unwrap();
}

#[test]
fn a_watcher_cannot_type_into_the_terminal() {
    let dir = tempdir();
    let mut child = start(&dir, "s4", &["sh", "-c", "read l; echo got:$l"]);
    let mut w = Client::attach(&dir, "s4", false);
    w.send(TermFrame::Data(b"evil\r".to_vec()));
    std::thread::sleep(Duration::from_millis(300));
    let mut a = Client::attach(&dir, "s4", true);
    a.send(TermFrame::Data(b"good\r".to_vec()));
    let (text, _) = a.until(|t, _| t.contains("got:"));
    std::thread::sleep(Duration::from_millis(200));
    assert!(!text.contains("evil"), "{text:?}");
    child.kill().unwrap();
    child.wait().unwrap();
}

#[test]
fn clients_that_leave_an_idle_program_free_their_connection() {
    // A session server limited to 64 open files, as a long-running agent's
    // runs into its own limit, with a program that prints nothing.
    let dir = tempdir();
    let sock = dir.join("s9.sock");
    let mut child = Command::new("sh")
        .env("DINE_RUN", &dir)
        .args([
            "-c",
            r#"ulimit -n 64; exec "$0" session run s9 -- sleep 600"#,
            BIN,
        ])
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !sock.exists() {
        assert!(Instant::now() < deadline, "session socket never appeared");
        std::thread::sleep(Duration::from_millis(20));
    }

    // dined's status checks and closed terminals: each says hello, reads its
    // first status and goes.
    for _ in 0..200 {
        let mut w = Client::attach(&dir, "s9", false);
        w.until(|_, f| f.iter().any(|f| matches!(f, TermFrame::Status(_))));
    }

    // Each one that left gave back its thread and its socket.
    let threads = || {
        std::fs::read_dir(format!("/proc/{}/task", child.id()))
            .unwrap()
            .count()
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    while threads() > 10 {
        assert!(
            Instant::now() < deadline,
            "{} threads still serve clients that left",
            threads()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let mut a = Client::attach(&dir, "s9", true);
    a.until(|_, f| f.iter().any(|f| matches!(f, TermFrame::Status(_))));
    child.kill().unwrap();
    child.wait().unwrap();
}

fn tempdir() -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!(
        "dine-guest-test-{}-{}",
        std::process::id(),
        rand_suffix()
    ));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn rand_suffix() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    N.fetch_add(1, Ordering::Relaxed)
}

#[test]
fn a_live_session_is_never_replaced() {
    let dir = tempdir();
    let mut child = start(&dir, "s6", &["sh", "-c", "echo first; cat"]);
    let alive = |id: &str| {
        Command::new(BIN)
            .env("DINE_RUN", &dir)
            .args(["session", "alive", id])
            .status()
            .unwrap()
            .success()
    };
    assert!(alive("s6"));
    assert!(!alive("nope"));
    let second = Command::new(BIN)
        .env("DINE_RUN", &dir)
        .args(["session", "run", "s6", "--", "sh", "-c", "echo second"])
        .output()
        .unwrap();
    assert!(
        !second.status.success(),
        "a second run with the same id must fail"
    );
    let mut a = Client::attach(&dir, "s6", true);
    a.send(TermFrame::Data(b"still-me\r".to_vec()));
    let (text, _) = a.until(|t, _| t.contains("still-me\r\nstill-me"));
    assert!(
        text.contains("first") && !text.contains("second"),
        "{text:?}"
    );
    child.kill().unwrap();
    child.wait().unwrap();
}

#[test]
fn screen_command_prints_everything_the_program_printed_as_plain_text() {
    let dir = tempdir();
    let mut child = start(
        &dir,
        "s9",
        &[
            "sh",
            "-c",
            "echo first; printf '\\033[1mbold\\033[0m reply\\n'; for i in $(seq 1 60); do echo line$i; done; sleep 30",
        ],
    );
    let mut a = Client::attach(&dir, "s9", true);
    a.until(|t, _| t.contains("line60"));
    drop(a);

    let out = Command::new(BIN)
        .env("DINE_RUN", &dir)
        .args(["session", "screen", "s9"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    // Past the 24 rows of the terminal the program ran in, and with no escape codes.
    assert_eq!(lines[0], "first");
    assert_eq!(lines[1], "bold reply");
    assert_eq!(lines.last(), Some(&"line60"));
    assert!(!text.contains('\x1b'));

    child.kill().unwrap();
    child.wait().unwrap();
}

fn session(run_dir: &Path, args: &[&str]) -> bool {
    Command::new(BIN)
        .env("DINE_RUN", run_dir)
        .arg("session")
        .args(args)
        .status()
        .unwrap()
        .success()
}

/// A program that crashed leaves its session serving its exit code. `end`
/// takes that session away, so the agent can be started again under the
/// same id; a session whose program still runs is left alone.
#[test]
fn ending_an_exited_session_frees_its_id_and_a_running_one_is_kept() {
    let dir = tempdir();
    let mut crashed = start(&dir, "e1", &["sh", "-c", "kill -9 $$"]);
    let deadline = Instant::now() + Duration::from_secs(5);
    while exit_code(&dir, "e1").is_none() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(exit_code(&dir, "e1"), Some(128 + 9));
    assert!(session(&dir, &["end", "e1"]));
    assert!(
        !session(&dir, &["alive", "e1"]),
        "the exited session is gone"
    );
    assert!(
        crashed.wait().unwrap().success(),
        "its server exits cleanly"
    );
    let mut again = start(&dir, "e1", &["sh", "-c", "echo back; sleep 1000"]);
    Client::attach(&dir, "e1", true).until(|t, _| t.contains("back"));

    assert!(
        !session(&dir, &["end", "e1"]),
        "a running program is not ended"
    );
    assert!(session(&dir, &["alive", "e1"]));
    again.kill().unwrap();
    again.wait().unwrap();
}

#[test]
fn a_viewer_attaching_after_the_start_was_trimmed_still_gets_the_terminal_modes() {
    let dir = tempdir();
    // A full-screen program with the mouse on, as Pi, Codex and opencode
    // start, then more output than the replay keeps.
    let mut child = start(
        &dir,
        "s10",
        &[
            "sh",
            "-c",
            "printf '\\033[?1049h\\033[?1000h\\033[?1002h\\033[?1003h\\033[?1006h\\033[?2004h\\033[?2004l'; \
             head -c 3000000 /dev/zero | tr '\\0' x; echo END; sleep 30",
        ],
    );
    let mut a = Client::attach(&dir, "s10", true);
    a.until(|t, _| t.contains("END"));
    drop(a);

    let mut b = Client::attach(&dir, "s10", true);
    let (text, _) = b.until(|t, _| t.contains("END"));
    assert!(text.len() < 3_000_000, "the replay was trimmed");
    for on in ["?1049h", "?1000h", "?1002h", "?1003h", "?1006h"] {
        assert!(text.contains(&format!("\x1b[{on}")), "{on} is replayed");
    }
    // A mode the program turned off again stays off.
    assert!(!text.contains("\x1b[?2004h"));

    child.kill().unwrap();
    child.wait().unwrap();
}

/// A connection the server cannot start a thread for (the user is at its
/// process limit) is dropped, and the server keeps listening: once threads
/// can start again, the program it holds is reachable as before.
#[test]
fn a_connection_with_no_thread_to_serve_it_is_dropped_and_the_server_keeps_listening() {
    use rustix::process::{Pid, Resource, Rlimit, getrlimit, prlimit};
    let dir = tempdir();
    let id = format!("nothread{}", rand_suffix());
    let mut child = start(&dir, &id, &["sh", "-c", "echo held; sleep 30"]);
    // Fully up first: its socket exists before its own threads do.
    Client::attach(&dir, &id, true).until(|t, _| t.contains("held"));
    let server = Pid::from_raw(child.id() as i32);
    let none = Rlimit {
        current: Some(0),
        maximum: getrlimit(Resource::Nproc).maximum,
    };
    let was = prlimit(server, Resource::Nproc, none).unwrap();
    // Accepted, but no thread can start to serve it.
    let refused = UnixStream::connect(dir.join(format!("{id}.sock"))).unwrap();
    let mut buf = [0u8; 64];
    refused
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let _ = (&refused).read(&mut buf);
    prlimit(server, Resource::Nproc, was).unwrap();
    drop(refused);
    assert!(
        session(&dir, &["alive", &id]),
        "the server stopped listening"
    );
    let mut a = Client::attach(&dir, &id, true);
    a.until(|t, _| t.contains("held"));
    child.kill().unwrap();
    child.wait().unwrap();
}

/// Claude Code draws its footer at absolute rows of the terminal it runs
/// in and then rewrites only the cells that change (bytes as Claude Code
/// 2.1 sends them: home, cursor right and down, one coloured character).
/// `session screen` must show what that terminal shows: replayed on a
/// screen of another size, those writes landed on other rows and the
/// footer lost letters ("st rt", "t pics", "  ycle", " o interrupt").
#[test]
fn screen_shows_a_footer_redrawn_in_place_as_the_terminal_shows_it() {
    let dir = tempdir();
    let script = concat!(
        "read x; ",
        "for i in $(seq 1 20); do echo line$i; done; ",
        // The footer, at the bottom three rows of the 60x8 terminal.
        "printf '\\033[6;1HTip: Use /clear to start fresh when switching topics'; ",
        "printf '\\033[7;1Hand free up context'; ",
        "printf '\\033[8;1H(shift+tab to cycle) \\302\\267 esc to interrupt'; ",
        // A later frame changes the colour of a few letters only.
        "printf '\\033[H\\r\\033[21C\\033[5B\\033[38;2;230;149;117ma\\033[39m'; ",
        "printf '\\033[H\\r\\033[14C\\033[7B\\033[38;2;153;153;153mc\\033[39m'; ",
        "printf '\\033[H\\r\\033[27C\\033[7B\\033[38;2;153;153;153mt\\033[39m'; ",
        "printf '\\033[8;1H'; sleep 30",
    );
    let mut child = start(&dir, "s12", &["sh", "-c", script]);
    let mut a = Client::attach(&dir, "s12", true);
    a.send(TermFrame::Resize { cols: 60, rows: 8 });
    std::thread::sleep(Duration::from_millis(200));
    a.send(TermFrame::Data(b"\r".to_vec()));
    a.until(|t, _| t.contains("interrupt"));
    std::thread::sleep(Duration::from_millis(300));
    drop(a);

    let out = Command::new(BIN)
        .env("DINE_RUN", &dir)
        .args(["session", "screen", "s12"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    let n = lines.len();
    assert!(n >= 3, "{text}");
    assert_eq!(
        &lines[n - 3..],
        [
            "Tip: Use /clear to start fresh when switching topics",
            "and free up context",
            "(shift+tab to cycle) · esc to interrupt",
        ],
        "{text}"
    );
    // The output above it, scrolled off the 8 rows, is all there and intact.
    for i in 1..=15 {
        assert!(
            lines.contains(&format!("line{i}").as_str()),
            "line{i}: {text}"
        );
    }
    child.kill().unwrap();
    child.wait().unwrap();
}

/// Claude Code's Stop hook fires when a turn ends, also when the turn ends
/// waiting for background work (a background subagent or shell) that wakes
/// it again later; its input lists that work in `background_tasks`. Such an
/// agent is not waiting for input: it stays working until a turn ends with
/// nothing in flight.
#[test]
fn a_claude_stop_hook_with_background_work_in_flight_keeps_the_agent_working() {
    let dir = tempdir();
    let waiting = r#"{"hook_event_name":"Stop","stop_hook_active":false,"background_tasks":[{"id":"t-1","type":"subagent","status":"running","description":"research","agent_type":"general-purpose"}],"session_crons":[]}"#;
    let done = r#"{"hook_event_name":"Stop","stop_hook_active":false,"background_tasks":[],"session_crons":[]}"#;
    let script = format!(
        "{BIN} hook working; read x; echo '{waiting}' | {BIN} hook idle; echo stopped-1; read y; echo '{done}' | {BIN} hook idle; echo stopped-2; read z"
    );
    let mut child = start(&dir, "s10", &["sh", "-c", &script]);
    let mut w = Client::attach(&dir, "s10", false);
    w.until(|_, f| f.contains(&TermFrame::Status(AgentStatus::Working)));
    let mut a = Client::attach(&dir, "s10", true);
    a.send(TermFrame::Data(b"\r".to_vec()));
    a.until(|t, _| t.contains("stopped-1"));
    // A new watcher is told the status now.
    let mut now = Client::attach(&dir, "s10", false);
    let (_, frames) = now.until(|_, f| f.iter().any(|f| matches!(f, TermFrame::Status(_))));
    assert!(
        frames.contains(&TermFrame::Status(AgentStatus::Working)),
        "{frames:?}"
    );
    a.send(TermFrame::Data(b"\r".to_vec()));
    a.until(|t, _| t.contains("stopped-2"));
    w.until(|_, f| f.contains(&TermFrame::Status(AgentStatus::Idle)));
    child.kill().unwrap();
    child.wait().unwrap();
}

/// A turn that ends asking the person something in plain text waits for
/// them as much as a permission prompt does: needs input, not idle.
#[test]
fn a_stop_hook_whose_last_message_asks_the_person_is_needs_input() {
    let dir = tempdir();
    let asks = r#"{"hook_event_name":"Stop","stop_hook_active":false,"last_assistant_message":"Cut 3 is up. Holding for your notes on the preview.","background_tasks":[]}"#;
    let script = format!("{BIN} hook working; read x; echo '{asks}' | {BIN} hook idle; read y");
    let mut child = start(&dir, "s11", &["sh", "-c", &script]);
    let mut w = Client::attach(&dir, "s11", false);
    w.until(|_, f| f.contains(&TermFrame::Status(AgentStatus::Working)));
    let mut a = Client::attach(&dir, "s11", true);
    a.send(TermFrame::Data(b"\r".to_vec()));
    w.until(|_, f| f.contains(&TermFrame::Status(AgentStatus::NeedsInput)));
    child.kill().unwrap();
    child.wait().unwrap();
}

/// Codex reports no status of its own: its output says working, a quiet
/// terminal idle. Its notify program says how the turn ended, so a turn
/// that ends asking the person is needs input, not idle.
#[test]
fn codexs_notify_of_a_turn_that_asks_the_person_is_needs_input() {
    let dir = tempdir();
    let n =
        r#"{"type":"agent-turn-complete","last-assistant-message":"Fixed. Want me to push it?"}"#;
    let script = format!("echo working; {BIN} hook codex-notify '{n}'; read y");
    let mut child = start(&dir, "s12", &["sh", "-c", &script]);
    let mut w = Client::attach(&dir, "s12", false);
    w.until(|_, f| f.contains(&TermFrame::Status(AgentStatus::NeedsInput)));
    child.kill().unwrap();
    child.wait().unwrap();
}

/// Pi's turn-end hook says only that its turn ended. A turn whose last
/// message, in Pi's session file, asks the person is needs input, and the
/// agent is never shown idle on the way there.
#[test]
fn pis_turn_that_ends_asking_the_person_is_needs_input() {
    let dir = tempdir();
    let home = dir.join("home");
    let work = dir.join("film");
    std::fs::create_dir_all(&work).unwrap();
    let script = format!("{BIN} hook working; read x; {BIN} hook pi-idle; read y");
    let mut child = Command::new(BIN)
        .env("DINE_RUN", &dir)
        .env("HOME", &home)
        .current_dir(&work)
        .args(["session", "run", "s13", "--", "sh", "-c", &script])
        .spawn()
        .unwrap();
    let sock = dir.join("s13.sock");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !sock.exists() {
        assert!(Instant::now() < deadline, "session socket never appeared");
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut w = Client::attach(&dir, "s13", false);
    w.until(|_, f| f.contains(&TermFrame::Status(AgentStatus::Working)));

    let folder = work
        .to_str()
        .unwrap()
        .trim_start_matches('/')
        .replace('/', "-");
    let sessions = home.join(format!(".pi/agent/sessions/--{folder}--"));
    std::fs::create_dir_all(&sessions).unwrap();
    let prompt = serde_json::json!({"type": "message", "message": {"role": "user", "timestamp": 1,
        "content": [{"type": "text", "text": "render cut 3"}]}});
    let ask = serde_json::json!({"type": "message", "message": {"role": "assistant", "timestamp": 2,
        "content": [{"type": "text", "text": "Cut 3 is up. Holding for your notes."}]}});
    std::fs::write(
        sessions.join("2026-12-01T10-00-00-000Z_s-1.jsonl"),
        format!("{prompt}\n{ask}\n"),
    )
    .unwrap();

    let mut a = Client::attach(&dir, "s13", true);
    a.send(TermFrame::Data(b"\r".to_vec()));
    let (_, frames) = w.until(|_, f| f.contains(&TermFrame::Status(AgentStatus::NeedsInput)));
    assert!(
        !frames.contains(&TermFrame::Status(AgentStatus::Idle)),
        "{frames:?}"
    );
    child.kill().unwrap();
    child.wait().unwrap();
}

fn sized(run_dir: &Path, id: &str, cols: u16, rows: u16) -> Client {
    let hello = AttachHello {
        interactive: true,
        cols,
        rows,
        activity: false,
        proofs: false,
        from: None,
    };
    Client::hello(run_dir, id, hello)
}

/// The sizes and texts of `frames` in order, as `80x24` and `text:...`.
fn sizes_and_text(frames: &[TermFrame]) -> Vec<String> {
    frames
        .iter()
        .filter_map(|f| match f {
            TermFrame::Resize { cols, rows } => Some(format!("{cols}x{rows}")),
            TermFrame::Data(d) => Some(format!("text:{}", String::from_utf8_lossy(d).trim())),
            _ => None,
        })
        .filter(|s| s != "text:")
        .collect()
}

/// Two viewers of different sizes (a desktop and a phone) share one PTY:
/// each is told the size the other sets, in line with the output, so its
/// terminal shows the program's redraws at the size they were drawn for.
#[test]
fn every_viewer_is_told_the_size_another_viewer_sets() {
    let dir = tempdir();
    let mut child = start(&dir, "s20", &["sh", "-c", "echo ready; cat"]);
    let mut desk = sized(&dir, "s20", 175, 52);
    desk.until(|t, _| t.contains("ready"));
    let _phone = sized(&dir, "s20", 40, 30);
    desk.until(|_, f| f.contains(&TermFrame::Resize { cols: 40, rows: 30 }));
    desk.send(TermFrame::Resize {
        cols: 175,
        rows: 52,
    });
    // The resizer itself hears its new size too, as every viewer does.
    desk.until(|_, f| {
        f.contains(&TermFrame::Resize {
            cols: 175,
            rows: 52,
        })
    });
    child.kill().unwrap();
    child.wait().unwrap();
}

/// A viewer that attaches gets the history with the size it was written at
/// before each part, ending at the terminal's size now: replayed at one
/// width, a redraw made for another lands on the wrong rows and stays.
#[test]
fn the_replay_carries_the_size_each_part_was_written_at() {
    let dir = tempdir();
    let mut child = start(
        &dir,
        "s21",
        &[
            "sh",
            "-c",
            "read w; echo one; read x; echo two; read y; echo three; cat",
        ],
    );
    let mut desk = sized(&dir, "s21", 175, 52);
    std::thread::sleep(Duration::from_millis(200));
    desk.send(TermFrame::Data(b"\r".to_vec()));
    desk.until(|t, _| t.contains("one"));
    let mut phone = sized(&dir, "s21", 40, 30);
    phone.until(|t, _| t.contains("one"));
    phone.send(TermFrame::Data(b"\r".to_vec()));
    desk.until(|t, _| t.contains("two"));
    drop(phone);
    // The desktop takes the terminal back and the program prints again.
    desk.send(TermFrame::Resize {
        cols: 175,
        rows: 52,
    });
    desk.send(TermFrame::Data(b"\r".to_vec()));
    desk.until(|t, _| t.contains("three"));
    drop(desk);

    let mut again = sized(&dir, "s21", 100, 40);
    let (_, frames) = again.until(|_, f| {
        f.contains(&TermFrame::Resize {
            cols: 100,
            rows: 40,
        })
    });
    let seen = sizes_and_text(&frames);
    let at = |s: &str| {
        seen.iter()
            .position(|x| x.contains(s))
            .unwrap_or_else(|| panic!("{s} missing from {seen:?}"))
    };
    assert!(at("175x52") < at("one"), "{seen:?}");
    assert!(
        at("one") < at("40x30") && at("40x30") < at("two"),
        "{seen:?}"
    );
    let back = seen.iter().rposition(|x| x == "175x52").unwrap();
    assert!(at("two") < back && back < at("three"), "{seen:?}");
    assert_eq!(seen.last().map(String::as_str), Some("100x40"), "{seen:?}");
    child.kill().unwrap();
    child.wait().unwrap();
}

/// A viewer that attaches again, with what it has of the output.
fn returning(run_dir: &Path, id: &str, from: At) -> Client {
    let hello = AttachHello {
        interactive: true,
        cols: 80,
        rows: 24,
        activity: false,
        proofs: false,
        from: Some(from),
    };
    Client::hello(run_dir, id, hello)
}

/// All that a viewer that attaches is sent at once: up to the status.
fn first_of(v: &mut Client) -> (String, Vec<TermFrame>) {
    v.until(|_, f| matches!(f.last(), Some(TermFrame::Status(_))))
}

/// The place among `frames`, and how many came before it.
fn place(frames: &[TermFrame]) -> Option<(usize, At)> {
    let at = |(i, f): (usize, &TermFrame)| match f {
        TermFrame::At(s) => Some((i, s.at)),
        _ => None,
    };
    frames.iter().enumerate().find_map(at)
}

/// The web app attaches again each time its tab comes back to view: the
/// session sends it what it does not have, not the whole conversation.
#[test]
fn a_viewer_that_comes_back_gets_only_what_is_new() {
    let dir = tempdir();
    let script = "stty -echo; seq 30000; echo done; read x; echo more; cat";
    let _child = start(&dir, "s23", &["sh", "-c", script]);
    sized(&dir, "s23", 80, 24).until(|t, _| t.contains("done"));

    // One that has nothing yet learns where it is, one that does not ask is told nothing.
    let nothing = At { run: 0, bytes: 0 };
    let (text, frames) = first_of(&mut returning(&dir, "s23", nothing));
    let (_, at) = place(&frames).unwrap();
    assert!(at.run > 0 && at.bytes == 0, "{at:?}");
    assert!(text.starts_with("1\r\n2\r\n") && text.ends_with("done\r\n"));
    assert_eq!(place(&first_of(&mut sized(&dir, "s23", 80, 24)).1), None);

    // It has all of it, then all but the last line, then all but what is printed meanwhile.
    let all = text.len() as u64;
    let from = |bytes| At { run: at.run, bytes };
    let (text, frames) = first_of(&mut returning(&dir, "s23", from(all)));
    assert_eq!((text.as_str(), place(&frames)), ("", Some((0, from(all)))));
    let mut last = returning(&dir, "s23", from(all - 6));
    assert_eq!(first_of(&mut last).0, "done\r\n");
    last.send(TermFrame::Data(b"\r".to_vec()));
    last.until(|t, _| t.contains("more"));
    let (text, _) = first_of(&mut returning(&dir, "s23", from(all)));
    assert_eq!(text, "more\r\n");

    // Another server's output, or more than there is: the whole of it.
    for other in [At { run: 1, bytes: all }, from(all + 1000)] {
        let (text, frames) = first_of(&mut returning(&dir, "s23", other));
        assert_eq!(place(&frames).unwrap().1, from(0));
        assert!(text.starts_with("1\r\n") && text.ends_with("more\r\n"));
    }
}

/// Leaves `v` unread while the program prints all it has to, as a link
/// that stalls does.
fn stall(dir: &Path, id: &str, v: &mut Client, end: &str) {
    let mut other = sized(dir, id, 80, 24);
    v.send(TermFrame::Data(b"go\r".to_vec()));
    other.until(|t, _| t.contains(end));
}

/// A viewer whose link was too slow for all the output keeps its
/// connection, so what it types still gets through, and catches up once it
/// has taken what it was sent. By then too much was printed to send only
/// what it missed: it gets the scrollback, and is told where that starts.
#[test]
fn a_viewer_too_far_behind_catches_up_on_its_connection() {
    let dir = tempdir();
    let script = "stty -echo; printf '\\033[?2004h'; echo ready; read x; seq 1000000; echo finished; while read l; do echo got:$l; done";
    let _child = start(&dir, "s24", &["sh", "-c", script]);
    let mut slow = returning(&dir, "s24", At { run: 0, bytes: 0 });
    let mut plain = sized(&dir, "s24", 80, 24);
    let (ready, frames) = slow.until(|t, _| t.contains("ready"));
    plain.until(|t, _| t.contains("ready"));
    let (_, first) = place(&frames).unwrap();
    stall(&dir, "s24", &mut slow, "finished");
    slow.send(TermFrame::Data(b"hello\r".to_vec()));
    let (_, frames) = slow.until(|t, _| t.contains("got:hello"));

    let (i, at) = place(&frames).unwrap();
    let text = |f: &[TermFrame]| {
        let data = |f: &TermFrame| match f {
            TermFrame::Data(d) => String::from_utf8_lossy(d).into_owned(),
            _ => String::new(),
        };
        f.iter().map(data).collect::<String>()
    };
    let (before, after) = (text(&frames[..i]), text(&frames[i..]));
    assert!(before.starts_with("1\r\n2\r\n"), "what came before the gap");
    let seen = first.bytes + (ready.len() + before.len()) as u64;
    assert!(at.run == first.run && at.bytes > seen, "{at:?} {seen}");
    assert!(
        matches!(&frames[i], TermFrame::At(s) if s.modes == "\x1b[?2004h"),
        "{:?}",
        frames[i]
    );
    // From there on nothing is missing: all of it is as long as it says.
    let seq: usize = (1..=1_000_000).map(|n: u32| n.to_string().len() + 2).sum();
    let all = "\x1b[?2004hready\r\n".len() + seq + "finished\r\ngot:hello\r\n".len();
    assert_eq!(at.bytes as usize + after.len(), all);

    // One that does not know places gets the scrollback again too.
    let (text, frames) = plain.until(|t, _| t.contains("got:hello"));
    assert!(text.ends_with("finished\r\ngot:hello\r\n") && place(&frames).is_none());
    let reset = |f: &TermFrame| matches!(f, TermFrame::Data(d) if d == b"\x1b[!p");
    assert_eq!(frames.iter().filter(|f| reset(f)).count(), 1);
}

/// One that missed little is sent just that, and then that the program
/// ended.
#[test]
fn a_viewer_a_little_too_far_behind_misses_nothing() {
    let dir = tempdir();
    let script = "stty -echo; echo ready; read x; seq 700000; echo finished";
    let _child = start(&dir, "s26", &["sh", "-c", script]);
    let mut slow = returning(&dir, "s26", At { run: 0, bytes: 0 });
    slow.until(|t, _| t.contains("ready"));
    let mut other = sized(&dir, "s26", 80, 24);
    slow.send(TermFrame::Data(b"go\r".to_vec()));
    other.until(|_, f| matches!(f.last(), Some(TermFrame::Exit(0))));
    let (text, frames) = slow.until(|_, f| matches!(f.last(), Some(TermFrame::Exit(0))));
    let all: String = (1..=700_000).map(|n| format!("{n}\r\n")).collect();
    assert!(text == format!("{all}finished\r\n"), "{} bytes", text.len());
    assert_eq!(place(&frames), None);
}

/// Thousands of lines printed one by one are little to send: a viewer that
/// is behind by them gets them all.
#[test]
fn a_viewer_behind_by_many_small_pieces_misses_none() {
    let dir = tempdir();
    let script = "stty -echo; echo ready; read x; i=0; while [ $i -lt 20000 ]; do echo line $i; i=$((i+1)); done; echo finished; cat";
    let _child = start(&dir, "s25", &["sh", "-c", script]);
    let mut slow = sized(&dir, "s25", 80, 24);
    slow.until(|t, _| t.contains("ready"));
    stall(&dir, "s25", &mut slow, "finished");
    let (text, _) = slow.until(|t, _| t.contains("finished"));
    let all: String = (0..20000).map(|i| format!("line {i}\r\n")).collect();
    assert!(text == format!("{all}finished\r\n"), "{} bytes", text.len());
}

/// The status a watcher that attaches now is told first.
fn status_now(dir: &Path, id: &str) -> AgentStatus {
    let mut w = Client::attach(dir, id, false);
    let (_, frames) = w.until(|_, f| f.iter().any(|f| matches!(f, TermFrame::Status(_))));
    frames
        .into_iter()
        .find_map(|f| match f {
            TermFrame::Status(s) => Some(s),
            _ => None,
        })
        .unwrap()
}

/// Text the agent merely prints or shows (a README, a web page, a log)
/// may hold a Program Status sequence (OSC 7501). It sets nothing: only
/// the hooks dine installs, over the session's socket, report status.
#[test]
fn printed_status_sequences_do_not_change_status() {
    let dir = tempdir();
    let script = format!(
        r"printf '\033]7501;state=blocked:kind=question\033\\\033]7501;state=blocked\007'; echo shown; read x
{BIN} hook needs_input
printf '\033]7501;state=working\033\\\033]7501;state=idle\007'; echo after; read y"
    );
    let mut child = start(&dir, "s20", &["sh", "-c", &script]);
    let mut a = Client::attach(&dir, "s20", true);
    a.until(|t, _| t.contains("shown"));
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(status_now(&dir, "s20"), AgentStatus::Working);

    // The hook says it waits; printed sequences after it do not hide that.
    a.send(TermFrame::Data(b"\n".to_vec()));
    a.until(|t, _| t.contains("after"));
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(status_now(&dir, "s20"), AgentStatus::NeedsInput);
    child.kill().unwrap();
    child.wait().unwrap();
}

/// A client that wants to hear which prompts the program submitted.
fn with_proofs(run_dir: &Path, id: &str, interactive: bool) -> Client {
    let hello = AttachHello {
        interactive,
        cols: 0,
        rows: 0,
        activity: false,
        proofs: true,
        from: None,
    };
    Client::hello(run_dir, id, hello)
}

/// `dine-guest hook claude-prompt`, as Claude Code's UserPromptSubmit hook
/// runs it in the session: the hook's JSON on stdin.
fn submit(run_dir: &Path, id: &str, prompt: &str) {
    let mut c = Command::new(BIN)
        .env("DINE_RUN", run_dir)
        .env("DINE_SESSION", id)
        .args(["hook", "claude-prompt"])
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let json = serde_json::json!({"hook_event_name": "UserPromptSubmit", "prompt": prompt});
    c.stdin
        .take()
        .unwrap()
        .write_all(json.to_string().as_bytes())
        .unwrap();
    assert!(c.wait().unwrap().success());
}

fn took(frames: &[TermFrame]) -> Vec<dine_proto::Took> {
    frames
        .iter()
        .filter_map(|f| match f {
            TermFrame::Took(t) => Some(t.clone()),
            _ => None,
        })
        .collect()
}

/// What dine types in is proven taken only by the program submitting it:
/// the session tells a typist that it keeps proofs, and tells watchers each
/// prompt submitted after a typist's attempt, with that attempt. Claude
/// Code's hook gets the prompt trimmed or not, with its own line ends; the
/// proof is the same.
#[test]
fn a_prompt_submitted_after_an_attempt_is_told_with_that_attempt() {
    let dir = tempdir();
    let _s = start(&dir, "p1", &["sh", "-c", "sleep 30"]);
    submit(&dir, "p1", "fix the build");
    // The hook exits once it sent its report; the session takes it a moment
    // later. Seen first, so it is from before the attempt.
    let mut before = with_proofs(&dir, "p1", false);
    before.until(|_, f| !took(f).is_empty());
    let mut typist = with_proofs(&dir, "p1", true);
    let (_, first) = typist.until(|_, f| f.iter().any(|f| matches!(f, TermFrame::Status(_))));
    assert!(
        first.contains(&TermFrame::Proofs(dine_proto::term::PROOFS_LEVEL)),
        "{first:?}"
    );
    typist.send(TermFrame::Expect("attempt-1".into()));
    // The typist's frames are read in order: its attempt is in before
    // anything it types, so before the prompt it takes. The prompt is
    // submitted once what was typed reached the program (its terminal
    // echoes it), as a program submits only what it was given. Before, the
    // test submitted at once, and the hook's report, on a connection of
    // its own, could come before the session read the attempt.
    typist.send(TermFrame::Data(b"x".to_vec()));
    typist.until(|text, _| text.contains('x'));
    let mut w = with_proofs(&dir, "p1", false);
    w.until(|_, f| f.iter().any(|f| matches!(f, TermFrame::Status(_))));
    submit(&dir, "p1", "  fix the build\r\nthen push \n");
    let (_, frames) = w.until(|_, f| !took(f).is_empty());
    let t = took(&frames);
    assert_eq!(t.len(), 1, "{t:?}");
    assert_eq!(
        t[0].hash,
        dine_proto::prompt_hash("fix the build\nthen push")
    );
    assert_eq!(t[0].attempts, ["attempt-1"]);
    // A watcher that comes later (dined started again) is told it too; the
    // prompt from before the attempt is told with no attempt.
    let mut later = with_proofs(&dir, "p1", false);
    let (_, frames) = later.until(|_, f| took(f).len() >= 2);
    let t = took(&frames);
    assert!(t[0].attempts.is_empty(), "{t:?}");
    assert_eq!(t[0].hash, dine_proto::prompt_hash("fix the build"));
    assert_eq!(t[1].attempts, ["attempt-1"]);
    // One that did not ask hears none of it, as an older dined.
    let mut old = Client::attach(&dir, "p1", false);
    let (_, frames) = old.until(|_, f| f.iter().any(|f| matches!(f, TermFrame::Status(_))));
    std::thread::sleep(Duration::from_millis(300));
    let (_, more) = old.until(|_, _| true);
    assert!(
        !frames
            .iter()
            .chain(&more)
            .any(|f| matches!(f, TermFrame::Took(_) | TermFrame::Proofs(_))),
        "{frames:?}"
    );
}

/// The proofs outlive the session's server: one started again for the
/// same id (its program exited and was started again) still tells them, so
/// a prompt taken while dined was away is never typed in twice.
#[test]
fn proofs_outlive_the_sessions_server() {
    let dir = tempdir();
    let mut s = start(&dir, "p2", &["sh", "-c", "read x"]);
    let mut typist = with_proofs(&dir, "p2", true);
    typist.until(|_, f| f.iter().any(|f| matches!(f, TermFrame::Status(_))));
    typist.send(TermFrame::Expect("attempt-7".into()));
    typist.send(TermFrame::Data(b"x".to_vec()));
    std::thread::sleep(Duration::from_millis(200));
    submit(&dir, "p2", "write the changelog");
    typist.send(TermFrame::Data(b"\r".to_vec()));
    let mut w = with_proofs(&dir, "p2", false);
    w.until(|_, f| f.iter().any(|f| matches!(f, TermFrame::Exit(_))));
    assert!(session(&dir, &["end", "p2"]));
    s.wait().unwrap();
    let _s = start(&dir, "p2", &["sh", "-c", "sleep 30"]);
    let mut w = with_proofs(&dir, "p2", false);
    let (_, frames) = w.until(|_, f| !took(f).is_empty());
    let t = took(&frames);
    assert_eq!(t[0].attempts, ["attempt-7"], "{t:?}");
    assert_eq!(t[0].hash, dine_proto::prompt_hash("write the changelog"));
}

/// A session dined launches for an agent whose hooks say when it works
/// (`DINE_HOOKS_ONLY` in its environment) is hooks-only before its program
/// prints anything: a program started again that draws itself at once, or
/// echoes what dined types on another connection, takes no turn, whoever
/// attaches when. Before, dined said so only with a `HooksOnly` frame once
/// its watcher had attached, and output before that frame, or typed on
/// another connection while it was on its way, read as working: a turn the
/// agent never took. Its program does not get the variable.
#[test]
fn a_session_launched_hooks_only_never_says_working_on_output() {
    let dir = tempdir();
    let script = "echo \"hooks=${DINE_HOOKS_ONLY:-none}\"; i=0; while [ $i -lt 20 ]; do echo draw; sleep 0.05; i=$((i+1)); done; while :; do read line; echo \"echo $line\"; done";
    let _s = start_with(
        &dir,
        "h2",
        &[("DINE_HOOKS_ONLY", "1")],
        &["sh", "-c", script],
    );
    // Attached while it draws itself, and typed into on another connection.
    let mut w = with_proofs(&dir, "h2", false);
    let mut t = Client::attach(&dir, "h2", true);
    t.send(TermFrame::Data(b"one\r".to_vec()));
    let (_, frames) = w.until(|_, f| f.contains(&TermFrame::Status(AgentStatus::Idle)));
    t.send(TermFrame::Data(b"two\r".to_vec()));
    std::thread::sleep(Duration::from_millis(600));
    let (_, more) = w.until(|_, _| true);
    let seen: Vec<_> = frames.iter().chain(&more).collect();
    assert!(
        !seen.contains(&&TermFrame::Status(AgentStatus::Working)),
        "{seen:?}"
    );
    let (text, _) = t.until(|text, _| text.contains("hooks="));
    assert!(text.contains("hooks=none"), "{text:?}");
    let hook = Command::new(BIN)
        .env("DINE_RUN", &dir)
        .env("DINE_SESSION", "h2")
        .args(["hook", "working"])
        .status()
        .unwrap();
    assert!(hook.success());
    w.until(|_, f| f.contains(&TermFrame::Status(AgentStatus::Working)));
}

/// An agent whose hooks say when it works, told so by a `HooksOnly` frame
/// (a session launched before dined said it at launch): its output alone
/// never says working once the session has answered the frame with its
/// status, so a program started again that draws itself, or echoes what
/// is typed, takes no turn. Once quiet it is idle; a hook says working.
/// Before, nothing answered the frame, and input typed on another
/// connection right after it could be taken first.
#[test]
fn with_hooks_only_output_never_says_working() {
    let dir = tempdir();
    let script = "sleep 0.5; while :; do read line; echo \"echo $line\"; done";
    let _s = start(&dir, "h1", &["sh", "-c", script]);
    let mut w = with_proofs(&dir, "h1", false);
    // Attached: `Proofs`, then its status.
    w.until(|_, f| {
        f.contains(&TermFrame::Proofs(dine_proto::term::PROOFS_LEVEL))
            && f.iter().any(|f| matches!(f, TermFrame::Status(_)))
    });
    w.send(TermFrame::HooksOnly);
    // Taken: the session answers with its status (its program prints
    // nothing until typed into, so no other status comes first).
    w.until(|_, f| f.iter().any(|f| matches!(f, TermFrame::Status(_))));
    let mut t = Client::attach(&dir, "h1", true);
    t.send(TermFrame::Data(b"one\r".to_vec()));
    let (_, frames) = w.until(|_, f| f.contains(&TermFrame::Status(AgentStatus::Idle)));
    t.send(TermFrame::Data(b"two\r".to_vec()));
    std::thread::sleep(Duration::from_millis(600));
    let (_, more) = w.until(|_, _| true);
    // From the answer on; before it the frame had not taken effect.
    let seen: Vec<_> = frames.iter().chain(&more).collect();
    assert!(
        !seen.contains(&&TermFrame::Status(AgentStatus::Working)),
        "{seen:?}"
    );
    let hook = Command::new(BIN)
        .env("DINE_RUN", &dir)
        .env("DINE_SESSION", "h1")
        .args(["hook", "working"])
        .status()
        .unwrap();
    assert!(hook.success());
    w.until(|_, f| f.contains(&TermFrame::Status(AgentStatus::Working)));
}

/// `dine-guest hook prompt /pointer`: any agent's prompt-submit hook tells
/// the prompt at that pointer, and no status, so an agent whose status
/// comes from its output keeps it.
#[test]
fn a_prompt_hook_tells_the_prompt_at_its_pointer_and_no_status() {
    let dir = tempdir();
    let _s = start(&dir, "p3", &["sh", "-c", "sleep 30"]);
    let mut typist = with_proofs(&dir, "p3", true);
    typist.until(|_, f| f.iter().any(|f| matches!(f, TermFrame::Status(_))));
    typist.send(TermFrame::Expect("attempt-3".into()));
    // Read in order: the attempt is in before the probe's answer.
    typist.send(TermFrame::Probe);
    typist.until(|_, f| f.iter().any(|f| matches!(f, TermFrame::Probed(_))));
    let mut w = with_proofs(&dir, "p3", false);
    w.until(|_, f| f.iter().any(|f| matches!(f, TermFrame::Status(_))));
    let mut c = Command::new(BIN)
        .env("DINE_RUN", &dir)
        .env("DINE_SESSION", "p3")
        .args(["hook", "prompt", "qwen", "/submitted_prompt"])
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let json = r#"{"prompt":"expanded text","submitted_prompt":"rebase on main"}"#;
    c.stdin.take().unwrap().write_all(json.as_bytes()).unwrap();
    assert!(c.wait().unwrap().success());
    let (_, frames) = w.until(|_, f| !took(f).is_empty());
    let t = took(&frames);
    assert_eq!(t[0].hash, dine_proto::prompt_hash("rebase on main"));
    assert_eq!(t[0].attempts, ["attempt-3"]);
    assert_eq!(t[0].by.as_deref(), Some("qwen"), "whose report it is");
    assert!(
        !frames.contains(&TermFrame::Status(AgentStatus::Working)),
        "{frames:?}"
    );
}

/// aider has no hook: it records each prompt it takes in its chat history
/// (`#### ` before each line). Told `PromptLog("aider-chat")`, the session
/// tells each prompt appended from then on, as a hook's would be; what the
/// file held before is no prompt of now.
#[test]
fn aiders_chat_history_tells_the_prompts_it_takes() {
    let dir = tempdir();
    std::fs::create_dir_all(dir.join("repo/.git")).unwrap();
    std::fs::create_dir_all(dir.join("repo/src")).unwrap();
    let history = dir.join("repo/.aider.chat.history.md");
    std::fs::write(
        &history,
        "\n# aider chat started at 2026-12-23 15:28:20\n\n#### an old prompt  \n\nDone.\n",
    )
    .unwrap();
    // Started in a folder of the repository: the file is at its top.
    let child = Command::new(BIN)
        .env("DINE_RUN", &dir)
        .env("HOME", &dir)
        .current_dir(dir.join("repo/src"))
        .args(["session", "run", "a1", "--", "sh", "-c", "sleep 30"])
        .spawn()
        .unwrap();
    let _s = Server(child);
    let sock = dir.join("a1.sock");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !sock.exists() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut w = with_proofs(&dir, "a1", false);
    w.until(|_, f| f.contains(&TermFrame::Proofs(dine_proto::term::PROOFS_LEVEL)));
    w.send(TermFrame::PromptLog("aider-chat".into()));
    let mut typist = with_proofs(&dir, "a1", true);
    typist.until(|_, f| f.iter().any(|f| matches!(f, TermFrame::Status(_))));
    typist.send(TermFrame::Expect("attempt-9".into()));
    typist.send(TermFrame::Probe);
    typist.until(|_, f| f.iter().any(|f| matches!(f, TermFrame::Probed(_))));
    std::thread::sleep(Duration::from_millis(500));
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&history)
        .unwrap();
    f.write_all(b"\n#### rebase on main  \n#### then push  \n")
        .unwrap();
    let (_, frames) = w.until(|_, f| !took(f).is_empty());
    let t = took(&frames);
    assert_eq!(t.len(), 1, "{t:?}");
    assert_eq!(
        t[0].hash,
        dine_proto::prompt_hash("rebase on main\nthen push")
    );
    assert_eq!(t[0].attempts, ["attempt-9"]);
    assert_eq!(t[0].by.as_deref(), Some("log:aider-chat"));
    // aider's answer, then the same prompt again: told again.
    f.write_all(b"\nDone.\n\n#### rebase on main  \n#### then push  \n\nDone.\n")
        .unwrap();
    let (_, frames) = w.until(|_, f| !took(f).is_empty());
    assert_eq!(took(&frames).len(), 1, "{frames:?}");
}

/// A prompt hook run outside any session (the owner's own run of an agent
/// whose hook dine put in /etc) does nothing and never fails, so the agent
/// goes on; one whose condition does not hold tells nothing.
#[test]
fn a_prompt_hook_outside_a_session_or_its_condition_tells_nothing_and_succeeds() {
    let run = |env: &[(&str, &str)], args: &[&str], json: &str| {
        let mut c = Command::new(BIN);
        c.env_remove("DINE_SESSION")
            .args(args)
            .stdin(std::process::Stdio::piped());
        for (k, v) in env {
            c.env(k, v);
        }
        let mut c = c.spawn().unwrap();
        c.stdin.take().unwrap().write_all(json.as_bytes()).unwrap();
        c.wait().unwrap().success()
    };
    let outside = run(
        &[],
        &["hook", "prompt", "codex", "/prompt"],
        r#"{"prompt":"x"}"#,
    );
    assert!(outside);
    // A form it does not know (a config from another build) fails no one:
    // an agent may take a failed prompt hook as blocking the prompt.
    assert!(run(
        &[],
        &["hook", "prompt", "/prompt"],
        r#"{"prompt":"x"}"#
    ));
    assert!(run(&[], &["hook", "prompt"], ""));
    assert!(run(&[], &["hook", "claude-prompt"], r#"{"prompt":"x"}"#));
    let dir = tempdir();
    let _s = start(&dir, "p4", &["sh", "-c", "sleep 30"]);
    let mut w = with_proofs(&dir, "p4", false);
    w.until(|_, f| f.iter().any(|f| matches!(f, TermFrame::Status(_))));
    let env = [("DINE_RUN", dir.to_str().unwrap()), ("DINE_SESSION", "p4")];
    let args = [
        "hook",
        "prompt",
        "antigravity",
        "/lastUserInput",
        "/invocationNum=0",
    ];
    assert!(run(
        &env,
        &args,
        r#"{"lastUserInput":"later call","invocationNum":1}"#
    ));
    assert!(run(
        &env,
        &args,
        r#"{"lastUserInput":"first call","invocationNum":0}"#
    ));
    let (_, frames) = w.until(|_, f| !took(f).is_empty());
    let t = took(&frames);
    assert_eq!(t.len(), 1, "{t:?}");
    assert_eq!(t[0].hash, dine_proto::prompt_hash("first call"));
}
