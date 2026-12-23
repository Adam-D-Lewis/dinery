//! A command in a PTY that outlives its viewers.
//!
//! `run` owns the PTY and serves `<run_dir>/<id>.sock`. Every client sends a
//! `Hello` first. Interactive clients get the scrollback, then live output,
//! and may type and resize. Watchers get only status and exit frames. Any
//! client may report a hook status. Watchers that ask also get the
//! screen's last line of text whenever it changes, at most every 250 ms.
//!
//! Status comes from hooks over the socket and from output activity, never
//! from what the output says: a status escape sequence (the Program Status
//! Protocol's OSC 7501) in text the program prints or shows, a README or a
//! web page, would set it for anyone who can get text in front of it.

use crate::history::History;
use crate::screen::Screen;
use crate::status::StatusTracker;
use dine_proto::AgentStatus;
use dine_proto::term::{TermDecoder, TermFrame};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::{Winsize, tcsetwinsize};
use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const SCROLLBACK: usize = 2 << 20;
/// The most output on its way to a viewer: a whole scrollback, and as much
/// again printed meanwhile. In bytes, not frames: an agent redraws in many
/// small ones.
const CLIENT_BEHIND: usize = 2 * SCROLLBACK;
/// The most of anything on its way to a client. One that asks for more
/// without reading it is dropped.
const CLIENT_QUEUE: usize = 2 * CLIENT_BEHIND;
/// How long a killed program has to exit after SIGTERM before SIGKILL.
const KILL_GRACE: Duration = Duration::from_secs(3);
/// How long `kill` waits for the exit after SIGKILL.
const KILL_WAIT: Duration = Duration::from_secs(5);

struct Client {
    /// Which connection it is, so the one that leaves can be taken out.
    id: u64,
    out: Outbox,
    interactive: bool,
    activity: bool,
    /// A watcher that is told each prompt the program submits.
    proofs: bool,
    /// A viewer that is told where its output starts (`TermFrame::At`).
    placed: bool,
    /// A viewer that is too far behind is sent no output from this place
    /// on, until it has taken all it was sent (`Shared::catch_up`).
    missed: Option<u64>,
}

/// What is on its way to one client.
#[derive(Clone)]
struct Outbox {
    /// Its frames. None marks where a viewer missed output.
    tx: Sender<Option<Vec<u8>>>,
    /// The bytes in `tx`.
    waiting: Arc<AtomicUsize>,
    conn: Arc<UnixStream>,
}

impl Outbox {
    /// Sends what is queued on `conn` from a thread of its own, which calls
    /// `caught_up` where output was missed.
    fn start(conn: UnixStream, caught_up: impl Fn() + Send + 'static) -> Outbox {
        let (tx, rx) = channel::<Option<Vec<u8>>>();
        let out = Outbox {
            tx,
            waiting: Arc::default(),
            conn: Arc::new(conn),
        };
        let (left, conn) = (out.waiting.clone(), out.conn.clone());
        std::thread::spawn(move || {
            for frame in rx {
                let Some(frame) = frame else {
                    caught_up();
                    continue;
                };
                if (&*conn).write_all(&frame).is_err() {
                    break;
                }
                left.fetch_sub(frame.len(), Ordering::SeqCst);
            }
            let _ = conn.shutdown(std::net::Shutdown::Both);
        });
        out
    }

    /// Queues a frame. False once the client left, or takes nothing.
    fn send(&self, frame: Vec<u8>) -> bool {
        let len = frame.len();
        if self.waiting.fetch_add(len, Ordering::SeqCst) + len > CLIENT_QUEUE {
            // A write under way fails too, so nothing goes out after the gap.
            let _ = self.conn.shutdown(std::net::Shutdown::Both);
            return false;
        }
        self.tx.send(Some(frame)).is_ok()
    }
}

/// The attempts typists made, and what the program submitted after them
/// (`TermFrame::Took`), kept in a file (`Proofs::path`) so a server started
/// again for the same id tells them too.
#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Proofs {
    attempts: VecDeque<String>,
    took: VecDeque<dine_proto::Took>,
}

/// The attempts a submitted prompt is told with: the last few.
const ATTEMPTS: usize = 16;
/// Submitted prompts kept to tell watchers that attach later.
const TOOK: usize = 64;

impl Proofs {
    /// In the agent's home, which outlives the VM's /run when its sandbox
    /// stops: a prompt taken while dined was away, then the sandbox
    /// stopped, is still told once it runs again. The run directory when
    /// there is no home.
    fn path(id: &str) -> PathBuf {
        let dir = std::env::var_os("HOME")
            .map(|h| PathBuf::from(h).join(".local/state/dine"))
            .filter(|d| std::fs::create_dir_all(d).is_ok())
            .unwrap_or_else(crate::run_dir);
        dir.join(format!("{id}.took"))
    }

    fn load(id: &str) -> Proofs {
        std::fs::read(Proofs::path(id))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn save(&self, id: &str) {
        let path = Proofs::path(id);
        let tmp = path.with_extension("took.tmp");
        let Ok(json) = serde_json::to_vec(self) else {
            return;
        };
        let written = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)
            .and_then(|mut f| f.write_all(&json));
        if written.and_then(|()| std::fs::rename(&tmp, &path)).is_err() {
            eprintln!("dine-guest: could not keep {}", path.display());
        }
    }

    fn expect(&mut self, attempt: String) {
        if !self.attempts.contains(&attempt) {
            self.attempts.push_back(attempt);
        }
        while self.attempts.len() > ATTEMPTS {
            self.attempts.pop_front();
        }
    }

    fn submitted(&mut self, s: dine_proto::Submitted) -> dine_proto::Took {
        let t = dine_proto::Took {
            hash: s.hash,
            attempts: self.attempts.iter().cloned().collect(),
            by: s.by,
        };
        self.took.push_back(t.clone());
        while self.took.len() > TOOK {
            self.took.pop_front();
        }
        t
    }
}

/// An attempt id as dined makes them: short, letters, digits and dashes.
fn valid_attempt(id: &str) -> bool {
    (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// A `prompt_hash`: SHA-256 in lowercase hex.
fn valid_hash(h: &str) -> bool {
    h.len() == 64 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

struct Shared {
    history: History,
    /// When this server started: whose output a `dine_proto::At` counts.
    run: u64,
    tracker: StatusTracker,
    sent: AgentStatus,
    exit: Option<i32>,
    /// The program's process group, until it has been reaped (its id may
    /// then belong to another process).
    group: Option<rustix::process::Pid>,
    clients: Vec<Client>,
    next_client: u64,
    screen: Screen,
    /// Output arrived since the activity line was last read.
    screen_changed: bool,
    /// When the program last printed anything or a hook reported.
    progress: Instant,
    activity: Option<String>,
    proofs: Proofs,
    /// Its program's prompt log is read (`watch_prompt_log`).
    prompt_log: bool,
}

impl Shared {
    /// Queues a frame for the clients `to` picks and drops those that left.
    fn broadcast(&mut self, frame: &[u8], to: impl Fn(&Client) -> bool) {
        self.clients
            .retain(|c| !to(c) || c.out.send(frame.to_vec()));
    }

    /// Queues output, or a new size, that comes after the first `at` bytes
    /// for the viewers that are not too far behind.
    fn show(&mut self, frame: &TermFrame, at: u64) {
        let frame = frame.encode();
        self.clients.retain_mut(|c| {
            if !c.interactive || c.missed.is_some() {
                return true;
            }
            if c.out.waiting.load(Ordering::SeqCst) + frame.len() > CLIENT_BEHIND {
                c.missed = Some(at);
                return c.out.tx.send(None).is_ok();
            }
            c.out.send(frame.clone())
        });
    }

    /// Viewer `id` has taken all it was sent: it gets the output it missed,
    /// or the whole scrollback when that no longer holds all of it.
    fn catch_up(&mut self, id: u64) {
        let Some(c) = self.clients.iter_mut().find(|c| c.id == id) else {
            return;
        };
        let Some(missed) = c.missed.take() else {
            return;
        };
        let (out, placed) = (c.out.clone(), c.placed);
        let new = self.history.since(missed).unwrap_or_else(|| {
            if placed {
                return self.output(Some(dine_proto::At::default()));
            }
            // It does not know to clear its screen: at least no colour or
            // margin from before the gap stays (DECSTR, a soft reset).
            let reset = TermFrame::Data(b"\x1b[!p".to_vec());
            [vec![reset], self.output(None)].concat()
        });
        for f in new.into_iter().chain(self.exit.map(TermFrame::Exit)) {
            out.send(f.encode());
        }
    }

    /// What a viewer that attaches gets of the output: the whole scrollback,
    /// or only what it does not have (`AttachHello::from`).
    fn output(&self, from: Option<dine_proto::At>) -> Vec<TermFrame> {
        let Some(from) = from else {
            return self.history.replay();
        };
        let start = |bytes, modes: Vec<u8>| {
            let run = self.run;
            vec![TermFrame::At(dine_proto::Start {
                at: dine_proto::At { run, bytes },
                modes: String::from_utf8_lossy(&modes).into_owned(),
            })]
        };
        let h = &self.history;
        match h.since(from.bytes).filter(|_| from.run == self.run) {
            Some(new) => [start(from.bytes, Vec::new()), new].concat(),
            None => [start(h.start(), h.modes()), h.after(0)].concat(),
        }
    }

    fn publish_status(&mut self, now: Instant) {
        let cur = self.tracker.current(now);
        if cur != self.sent {
            self.sent = cur;
            self.broadcast(&TermFrame::Status(cur).encode(), |_| true);
        }
    }

    fn publish_activity(&mut self) {
        if !std::mem::take(&mut self.screen_changed) {
            return;
        }
        let line = self.screen.activity();
        if line != self.activity {
            self.activity = line;
            let frame = TermFrame::Activity(self.activity.clone().unwrap_or_default());
            self.broadcast(&frame.encode(), |c| c.activity);
        }
    }

    /// SIGTERM to the program's process group now, SIGKILL if it is still
    /// there after `KILL_GRACE`.
    fn kill(shared: &Arc<Mutex<Shared>>) {
        let signal = |shared: &Mutex<Shared>, sig| {
            if let Some(g) = shared.lock().unwrap().group {
                let _ = rustix::process::kill_process_group(g, sig);
            }
        };
        signal(shared, rustix::process::Signal::TERM);
        let shared = shared.clone();
        std::thread::spawn(move || {
            std::thread::sleep(KILL_GRACE);
            signal(&shared, rustix::process::Signal::KILL);
        });
    }

    /// Sets the terminal's size and tells every viewer, in line with the
    /// output, so each shows what follows at the size it was drawn for.
    fn resize(&mut self, master: &File, cols: u16, rows: u16) {
        let (cols, rows) = (cols.max(1), rows.max(1));
        if self.history.size() == (cols, rows) {
            return;
        }
        set_size(master, cols, rows);
        self.screen.resize(cols, rows);
        self.screen_changed = true;
        self.history.resize(cols, rows);
        self.show(&TermFrame::Resize { cols, rows }, self.history.end());
    }
}

pub fn socket_path(id: &str) -> PathBuf {
    crate::run_dir().join(format!("{id}.sock"))
}

pub fn run(id: &str, argv: &[String]) -> io::Result<i32> {
    // Its build, read now: the binary on disk may be replaced by a newer
    // one while this server runs.
    let _ = crate::health::own_build();
    let dir = crate::run_dir();
    std::fs::create_dir_all(&dir)?;
    let path = socket_path(id);
    if alive(id) {
        return Err(io::Error::other(format!("session {id} is already running")));
    }
    let listener = crate::listen_private(&path)?;

    let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC)?;
    grantpt(&master)?;
    unlockpt(&master)?;
    let slave_path = ptsname(&master, Vec::new())?;
    let slave = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(rustix::fs::OFlags::NOCTTY.bits() as i32)
        .open(slave_path.to_str().map_err(io::Error::other)?)?;
    let master = Arc::new(File::from(master));
    set_size(&master, 80, 24);

    // Hooks-only from the start when dined launched it so, before its
    // program prints anything; the program never sees the variable.
    let hooks_only = std::env::var_os(dine_proto::term::HOOKS_ONLY_ENV).is_some();
    let mut cmd = Command::new(&argv[0]);
    cmd.env_remove(dine_proto::term::HOOKS_ONLY_ENV);
    cmd.args(&argv[1..])
        .stdin(Stdio::from(slave.try_clone()?))
        .stdout(Stdio::from(slave.try_clone()?))
        .stderr(Stdio::from(slave))
        .env("TERM", "xterm-256color")
        .env("COLORTERM", "truecolor")
        .env("DINE_SESSION", id)
        .env("DINE_RUN", &dir);
    become_session_leader(&mut cmd);
    let mut child = cmd.spawn()?;
    drop(cmd);
    // A session leader's process group id is its pid.
    let group = rustix::process::Pid::from_raw(child.id() as i32);

    let mut tracker = StatusTracker::default();
    if hooks_only {
        tracker.hooks_only();
    }
    let shared = Arc::new(Mutex::new(Shared {
        history: History::new(80, 24, SCROLLBACK),
        run: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64),
        tracker,
        sent: AgentStatus::Starting,
        exit: None,
        group,
        clients: Vec::new(),
        next_client: 0,
        screen: Screen::new(80, 24),
        screen_changed: false,
        activity: None,
        progress: Instant::now(),
        proofs: Proofs::load(id),
        prompt_log: false,
    }));

    std::thread::spawn({
        let (shared, master) = (shared.clone(), master.clone());
        move || pump_output(&master, &shared)
    });
    std::thread::spawn({
        let shared = shared.clone();
        move || loop {
            std::thread::sleep(Duration::from_millis(250));
            let mut s = shared.lock().unwrap();
            s.publish_status(Instant::now());
            s.publish_activity();
        }
    });
    std::thread::spawn({
        let (shared, master, id) = (shared.clone(), master.clone(), id.to_owned());
        move || {
            for conn in listener.incoming().flatten() {
                let (shared, master, id) = (shared.clone(), master.clone(), id.clone());
                // No thread for this one (the guest is at its process
                // limit): drop it and keep listening, or the program would
                // run on where nobody can reach it again.
                let served =
                    std::thread::Builder::new().spawn(move || serve(conn, &shared, &master, &id));
                if let Err(e) = served {
                    eprintln!("dine-guest: dropping a connection, no thread to serve it: {e}");
                }
            }
        }
    });

    let status = child.wait()?;
    shared.lock().unwrap().group = None;
    let code = status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0));
    // Let the reader drain the last output before announcing the exit.
    std::thread::sleep(Duration::from_millis(100));
    let mut s = shared.lock().unwrap();
    s.exit = Some(code);
    s.tracker.on_exit(code);
    s.publish_status(Instant::now());
    // One that is behind is told once it has the output before it.
    s.broadcast(&TermFrame::Exit(code).encode(), |c| c.missed.is_none());
    drop(s);
    // Keep serving the scrollback and the exit code until dined removes us.
    loop {
        std::thread::park();
    }
}

#[allow(unsafe_code)]
fn become_session_leader(cmd: &mut Command) {
    // SAFETY: the closure runs between fork and exec and only makes two
    // syscalls, which are async-signal-safe. It touches no shared state.
    unsafe {
        cmd.pre_exec(|| {
            rustix::process::setsid()?;
            rustix::process::ioctl_tiocsctty(rustix::stdio::stdin())?;
            Ok(())
        });
    }
}

fn set_size(master: &File, cols: u16, rows: u16) {
    let ws = Winsize {
        ws_col: cols.max(1),
        ws_row: rows.max(1),
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let _ = tcsetwinsize(master, ws);
}

fn pump_output(master: &File, shared: &Mutex<Shared>) {
    let mut buf = vec![0u8; 64 * 1024];
    let mut reader = master;
    loop {
        let n = match reader.read(&mut buf) {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        let mut s = shared.lock().unwrap();
        let at = s.history.end();
        s.history.push(&buf[..n]);
        s.screen.feed(&buf[..n]);
        s.screen_changed = true;
        s.tracker.on_output(Instant::now());
        s.progress = Instant::now();
        s.show(&TermFrame::Data(buf[..n].to_vec()), at);
        s.publish_status(Instant::now());
    }
}

/// Takes a client out of the list when its connection is done.
struct Leaves {
    shared: Arc<Mutex<Shared>>,
    id: u64,
}

impl Drop for Leaves {
    fn drop(&mut self) {
        if let Ok(mut s) = self.shared.lock() {
            s.clients.retain(|c| c.id != self.id);
        }
    }
}

fn serve(mut conn: UnixStream, shared: &Arc<Mutex<Shared>>, master: &File, id: &str) {
    let mut dec = TermDecoder::default();
    let mut buf = [0u8; 32 * 1024];
    let _ = conn.set_read_timeout(Some(Duration::from_secs(5)));
    let hello = loop {
        match dec.next_frame() {
            Ok(Some(TermFrame::Hello(h))) => break h,
            Ok(None) => {}
            _ => return,
        }
        match conn.read(&mut buf) {
            Ok(0) | Err(_) => return,
            Ok(n) => dec.push(&buf[..n]),
        }
    };
    let _ = conn.set_read_timeout(None);

    let client = {
        let mut s = shared.lock().unwrap();
        s.next_client += 1;
        s.next_client
    };
    let caught_up = {
        let shared = shared.clone();
        move || shared.lock().unwrap().catch_up(client)
    };
    let Ok(out) = conn.try_clone().map(|c| Outbox::start(c, caught_up)) else {
        return;
    };

    {
        let mut s = shared.lock().unwrap();
        let mut first = Vec::new();
        // Size 0 by 0 is a client that only types (a scheduled prompt): it
        // leaves the size, and gets no scrollback.
        if hello.interactive && (hello.cols, hello.rows) != (0, 0) {
            s.resize(master, hello.cols, hello.rows);
            first.extend(s.output(hello.from).iter().map(TermFrame::encode));
        }
        let activity = hello.activity && !hello.interactive;
        if let Some(line) = s.activity.as_ref().filter(|_| activity) {
            first.push(TermFrame::Activity(line.clone()).encode());
        }
        // A client that asked hears that proofs are kept before its first
        // status, and a watcher every prompt kept.
        if hello.proofs {
            first.push(TermFrame::Proofs(dine_proto::term::PROOFS_LEVEL).encode());
            if !hello.interactive {
                first.extend(
                    s.proofs
                        .took
                        .iter()
                        .map(|t| TermFrame::Took(t.clone()).encode()),
                );
            }
        }
        first.push(TermFrame::Status(s.sent).encode());
        if let Some(code) = s.exit {
            first.push(TermFrame::Exit(code).encode());
        }
        for f in first {
            if !out.send(f) {
                return;
            }
        }
        s.clients.push(Client {
            id: client,
            out: out.clone(),
            interactive: hello.interactive,
            activity,
            proofs: hello.proofs && !hello.interactive,
            placed: hello.from.is_some(),
            missed: None,
        });
    }
    // However this connection ends, its client leaves the list: the queue's
    // last sender then goes, its writer thread ends and the socket closes.
    // Kept, an idle program never fails a write to it, and every client that
    // ever left would hold a thread and a file until the server could take
    // no connection at all.
    let _leaves = Leaves {
        shared: shared.clone(),
        id: client,
    };

    let mut writer = master;
    loop {
        loop {
            match dec.next_frame() {
                Ok(Some(TermFrame::Data(d))) if hello.interactive => {
                    if writer.write_all(&d).is_err() {
                        return;
                    }
                }
                Ok(Some(TermFrame::Resize { cols, rows })) if hello.interactive => {
                    shared.lock().unwrap().resize(master, cols, rows)
                }
                Ok(Some(TermFrame::Kill)) => Shared::kill(shared),
                Ok(Some(TermFrame::End)) if shared.lock().unwrap().exit.is_some() => {
                    // Gone before the server is, so a new program can take the id.
                    let _ = std::fs::remove_file(socket_path(id));
                    std::process::exit(0);
                }
                Ok(Some(TermFrame::Probe)) => {
                    let s = shared.lock().unwrap();
                    let p = dine_proto::health::Probe {
                        quiet_ms: s.progress.elapsed().as_millis() as u64,
                        pid: s.group.map(|g| g.as_raw_nonzero().get()),
                        exit: s.exit,
                        guest: crate::health::own_build(),
                    };
                    drop(s);
                    out.send(TermFrame::Probed(p).encode());
                }
                Ok(Some(TermFrame::ScreenRequest)) => {
                    // The live screen, at the terminal's own size: a replay
                    // at another size puts in-place redraws on other rows.
                    let text = shared.lock().unwrap().screen.text();
                    out.send(TermFrame::Screen(text).encode());
                }
                Ok(Some(TermFrame::Status(st))) => {
                    let mut s = shared.lock().unwrap();
                    s.tracker.on_hook(st);
                    s.progress = Instant::now();
                    s.publish_status(Instant::now());
                }
                Ok(Some(TermFrame::Expect(attempt))) if hello.proofs && valid_attempt(&attempt) => {
                    let mut s = shared.lock().unwrap();
                    s.proofs.expect(attempt);
                    s.proofs.save(id);
                }
                Ok(Some(TermFrame::Submitted(sub)))
                    if valid_hash(&sub.hash) && sub.by.as_deref().is_none_or(|b| b.len() <= 64) =>
                {
                    let mut s = shared.lock().unwrap();
                    let took = s.proofs.submitted(sub);
                    s.proofs.save(id);
                    s.broadcast(&TermFrame::Took(took).encode(), |c| c.proofs);
                }
                Ok(Some(TermFrame::HooksOnly)) if hello.proofs => {
                    let mut s = shared.lock().unwrap();
                    s.tracker.hooks_only();
                    s.publish_status(Instant::now());
                    // Taken: what this client sends next is handled after it.
                    out.send(TermFrame::Status(s.sent).encode());
                }
                Ok(Some(TermFrame::PromptLog(kind))) if hello.proofs => {
                    watch_prompt_log(shared, id, &kind);
                }
                Ok(Some(TermFrame::TurnEnd(st))) => {
                    let mut s = shared.lock().unwrap();
                    s.tracker.on_turn_end(st, Instant::now());
                    s.publish_status(Instant::now());
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(_) => return,
            }
        }
        match conn.read(&mut buf) {
            Ok(0) | Err(_) => return,
            Ok(n) => dec.push(&buf[..n]),
        }
    }
}

/// Reads the prompts the program records in a file of `kind` from now on
/// (`prompt_log`), as a prompt hook's reports. One reader per session.
fn watch_prompt_log(shared: &Arc<Mutex<Shared>>, id: &str, kind: &str) {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let Some(mut log) = std::env::current_dir()
        .ok()
        .and_then(|cwd| crate::prompt_log::open(kind, &cwd, home.as_deref()))
    else {
        return;
    };
    if std::mem::replace(&mut shared.lock().unwrap().prompt_log, true) {
        return;
    }
    let (shared, id, by) = (shared.clone(), id.to_owned(), format!("log:{kind}"));
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(Duration::from_millis(300));
            // Its program is gone: nothing more to read.
            if shared.lock().unwrap().exit.is_some() {
                return;
            }
            for prompt in log.poll() {
                let mut s = shared.lock().unwrap();
                let took = s.proofs.submitted(dine_proto::Submitted {
                    hash: dine_proto::prompt_hash(&prompt),
                    by: Some(by.clone()),
                });
                s.proofs.save(&id);
                s.broadcast(&TermFrame::Took(took).encode(), |c| c.proofs);
            }
        }
    });
}

/// `dine-guest session end <id>`: ends the session of a program that has
/// exited, so its id can run a new one. Fails while the program runs.
pub fn end(id: &str) -> io::Result<()> {
    let mut sock = UnixStream::connect(socket_path(id))?;
    let hello = dine_proto::AttachHello {
        interactive: false,
        cols: 0,
        rows: 0,
        activity: false,
        proofs: false,
        from: None,
    };
    sock.write_all(&TermFrame::Hello(hello).encode())?;
    sock.write_all(&TermFrame::End.encode())?;
    sock.set_read_timeout(Some(Duration::from_secs(2)))?;
    let mut buf = [0u8; 4096];
    loop {
        match sock.read(&mut buf) {
            // The server closed the stream: it is gone.
            Ok(0) => return Ok(()),
            Ok(_) => {}
            Err(_) => return Err(io::Error::other("the program is still running")),
        }
    }
}

/// True when a session server answers on the id's socket.
pub fn alive(id: &str) -> bool {
    UnixStream::connect(socket_path(id)).is_ok()
}

/// `dine-guest session kill <id>`: ends the session's program and returns
/// once it has exited.
pub fn kill(id: &str) -> io::Result<()> {
    let mut sock = UnixStream::connect(socket_path(id))?;
    let hello = dine_proto::AttachHello {
        interactive: false,
        cols: 0,
        rows: 0,
        activity: false,
        proofs: false,
        from: None,
    };
    sock.write_all(&TermFrame::Hello(hello).encode())?;
    sock.write_all(&TermFrame::Kill.encode())?;
    sock.set_read_timeout(Some(KILL_GRACE + KILL_WAIT))?;
    let mut dec = TermDecoder::default();
    let mut buf = [0u8; 4096];
    loop {
        while let Some(f) = dec.next_frame().map_err(io::Error::other)? {
            if let TermFrame::Exit(_) = f {
                return Ok(());
            }
        }
        match sock.read(&mut buf) {
            Ok(0) => {
                return Err(io::Error::other(
                    "the session closed before the program exited",
                ));
            }
            Ok(n) => dec.push(&buf[..n]),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                return Err(io::Error::other("the program did not exit"));
            }
            Err(e) => return Err(e),
        }
    }
}

/// `dine-guest session screen <id>`: everything the program printed, as
/// plain text, to stdout.
pub fn screen(id: &str) -> io::Result<String> {
    let mut sock = UnixStream::connect(socket_path(id))?;
    let hello = dine_proto::AttachHello {
        interactive: false,
        cols: 0,
        rows: 0,
        activity: false,
        proofs: false,
        from: None,
    };
    sock.write_all(&TermFrame::Hello(hello).encode())?;
    sock.write_all(&TermFrame::ScreenRequest.encode())?;
    sock.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut dec = TermDecoder::default();
    let mut buf = [0u8; 32 * 1024];
    loop {
        while let Some(f) = dec.next_frame().map_err(io::Error::other)? {
            if let TermFrame::Screen(text) = f {
                return Ok(text);
            }
        }
        match sock.read(&mut buf) {
            Ok(0) => return Err(io::Error::other("the session closed without answering")),
            Ok(n) => dec.push(&buf[..n]),
            Err(e) => return Err(e),
        }
    }
}

/// `dine-guest hook <status>`: report a status for the session in `$DINE_SESSION`.
pub fn hook(status: AgentStatus) -> io::Result<()> {
    tell(&[TermFrame::Status(status)])
}

/// A prompt-submit hook: the agent works, and submitted `prompt` (as its
/// `prompt_hash`, which is all dined needs to know it took a message).
pub fn submitted(prompt: Option<&str>) -> io::Result<()> {
    let working = TermFrame::Status(AgentStatus::Working);
    match prompt {
        // Working first: a server from an older dine-guest ends the
        // connection at a frame it does not know.
        Some(p) => tell(&[working, said("claude", p)]),
        None => tell(&[working]),
    }
}

/// A prompt-submit hook of an agent whose status comes otherwise: only
/// that it (`by`) submitted `prompt`.
pub fn prompt_only(by: &str, prompt: &str) -> io::Result<()> {
    tell(&[said(by, prompt)])
}

fn said(by: &str, prompt: &str) -> TermFrame {
    TermFrame::Submitted(dine_proto::Submitted {
        hash: dine_proto::prompt_hash(prompt),
        by: Some(by.to_owned()),
    })
}

/// Tells the session the hook runs in each of `frames`, as a hook client.
fn tell(frames: &[TermFrame]) -> io::Result<()> {
    let (id, run) = current()?;
    let mut sock = UnixStream::connect(run.join(format!("{id}.sock")))?;
    let hello = dine_proto::AttachHello {
        interactive: false,
        cols: 0,
        rows: 0,
        activity: false,
        proofs: false,
        from: None,
    };
    sock.write_all(&TermFrame::Hello(hello).encode())?;
    for f in frames {
        sock.write_all(&f.encode())?;
    }
    sock.flush()
}

/// The session a hook runs in, and its run directory: `$DINE_SESSION`, or
/// the nearest ancestor's.
pub fn current() -> io::Result<(String, PathBuf)> {
    let (id, run) = match std::env::var("DINE_SESSION") {
        Ok(id) => (id, crate::run_dir()),
        Err(_) => from_ancestors().ok_or_else(|| io::Error::other("DINE_SESSION is not set"))?,
    };
    if !crate::valid_session_id(&id) {
        return Err(io::Error::other("DINE_SESSION is not a session id"));
    }
    Ok((id, run))
}

/// `dine-guest hook codex-notify <json>`: keeps the last message of the
/// turn Codex just finished, for `session answer`, and tells the session
/// whether the turn ended waiting for the person.
pub fn codex_notify(json: &str) -> io::Result<()> {
    let kept = keep_codex_answer(json);
    tell(&[TermFrame::TurnEnd(crate::turn_end::status(json))])?;
    kept
}

fn keep_codex_answer(json: &str) -> io::Result<()> {
    let (id, run) = current()?;
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    let Some(kept) = crate::answer::codex_notification(json, now_ms) else {
        return Ok(());
    };
    let path = crate::answer::codex_file(&run, &id);
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, kept)?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    std::fs::rename(&tmp, &path)
}

/// The session of the nearest ancestor that has one, for hooks that some
/// agents run with a cleaned environment. Returns its id and run directory.
fn from_ancestors() -> Option<(String, PathBuf)> {
    let mut pid = std::os::unix::process::parent_id();
    for _ in 0..64 {
        if pid <= 1 {
            return None;
        }
        let env = std::fs::read(format!("/proc/{pid}/environ")).unwrap_or_default();
        let var = |name: &str| {
            env.split(|b| *b == 0).find_map(|kv| {
                let v = kv.strip_prefix(name.as_bytes())?.strip_prefix(b"=")?;
                String::from_utf8(v.to_vec()).ok()
            })
        };
        if let Some(id) = var("DINE_SESSION") {
            let run = var("DINE_RUN").map_or_else(|| "/run/dine".into(), PathBuf::from);
            return Some((id, run));
        }
        // The parent pid follows the command name, which may hold spaces.
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        pid = stat
            .rsplit_once(')')?
            .1
            .split_whitespace()
            .nth(1)?
            .parse()
            .ok()?;
    }
    None
}
