//! `dine-guest services <port>...`: dined holds it open in a sandbox that
//! was given host services (a cluster's API proxy, a cloud's token
//! endpoint). It listens on each port on 127.0.0.1 and carries every
//! connection up its stdin and stdout to dined, which knows the sandbox
//! from the pipe. It holds nothing secret.

use dine_proto::mux::{self, Frame};
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// How long a connection made while no dined is attached (a restart)
/// waits for the next one before it is closed.
pub const WAIT: Duration = Duration::from_secs(30);

type Out = Arc<Mutex<Box<dyn Write + Send>>>;

fn send(out: &Out, f: &Frame) -> io::Result<()> {
    let mut o = out.lock().unwrap();
    o.write_all(&mux::encode(f))?;
    o.flush()
}

/// dined's pipe as it is attached now; each attach is a new generation.
#[derive(Clone)]
struct Pipe {
    generation: u64,
    out: Out,
}

#[derive(Default)]
struct State {
    pipe: Option<Pipe>,
    generation: u64,
    /// Each connection, with the generation of the pipe that carries it.
    conns: HashMap<u32, (u64, TcpStream)>,
}

impl State {
    fn close(&mut self, keep: impl Fn(u64) -> bool) {
        self.conns.retain(|_, (g, s)| {
            let k = keep(*g);
            if !k {
                let _ = s.shutdown(Shutdown::Both);
            }
            k
        });
    }
}

/// Holds the service ports for as long as the sandbox runs, while dined
/// comes and goes: each pipe dined attaches carries the connections made
/// while it is attached. One made between pipes waits for the next, up to
/// its wait; one a pipe carried ends with that pipe.
pub struct Keeper {
    state: Mutex<State>,
    attached: Condvar,
    wait: Duration,
    next: AtomicU32,
}

impl Keeper {
    /// Starts accepting on `listeners` (each with the port dined knows its
    /// service by).
    pub fn new(listeners: Vec<(u16, TcpListener)>, wait: Duration) -> Arc<Keeper> {
        let k = Arc::new(Keeper {
            state: Mutex::default(),
            attached: Condvar::new(),
            wait,
            next: AtomicU32::new(1),
        });
        for (port, l) in listeners {
            let k = k.clone();
            std::thread::spawn(move || {
                for c in l.incoming().flatten() {
                    let k = k.clone();
                    std::thread::spawn(move || k.take(c, port));
                }
            });
        }
        k
    }

    /// Carries connection `c` up the pipe attached now, or the next one.
    fn take(&self, c: TcpStream, port: u16) {
        let deadline = Instant::now() + self.wait;
        let mut st = self.state.lock().unwrap();
        let pipe = loop {
            if let Some(p) = &st.pipe {
                break p.clone();
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                let _ = c.shutdown(Shutdown::Both);
                return;
            }
            st = self.attached.wait_timeout(st, left).unwrap().0;
        };
        let conn = self.next.fetch_add(1, Ordering::Relaxed);
        let Ok(mine) = c.try_clone() else { return };
        st.conns.insert(conn, (pipe.generation, mine));
        drop(st);
        if send(&pipe.out, &Frame::Open { conn, port }).is_err() {
            if let Some((_, s)) = self.state.lock().unwrap().conns.remove(&conn) {
                let _ = s.shutdown(Shutdown::Both);
            }
            return;
        }
        up(c, conn, &pipe.out);
    }

    /// Serves one pipe from dined until it ends. It replaces the pipe
    /// attached before it, whose connections end.
    pub fn attach(
        &self,
        mut from_dined: impl Read,
        to_dined: impl Write + Send + 'static,
    ) -> io::Result<()> {
        let generation = {
            let mut st = self.state.lock().unwrap();
            st.generation += 1;
            let generation = st.generation;
            st.pipe = Some(Pipe {
                generation,
                out: Arc::new(Mutex::new(Box::new(to_dined))),
            });
            st.close(|g| g == generation);
            generation
        };
        self.attached.notify_all();
        while let Ok(f) = mux::read(&mut from_dined) {
            match f {
                Frame::Data { conn, data } => {
                    let s = self
                        .state
                        .lock()
                        .unwrap()
                        .conns
                        .get(&conn)
                        .filter(|(g, _)| *g == generation)
                        .and_then(|(_, s)| s.try_clone().ok());
                    if let Some(mut s) = s
                        && s.write_all(&data).is_err()
                    {
                        self.state.lock().unwrap().conns.remove(&conn);
                    }
                }
                Frame::Close { conn } => {
                    let mut st = self.state.lock().unwrap();
                    if st.conns.get(&conn).is_some_and(|(g, _)| *g == generation)
                        && let Some((_, s)) = st.conns.remove(&conn)
                    {
                        let _ = s.shutdown(Shutdown::Write);
                    }
                }
                // dined is stopping: new connections wait for the next.
                Frame::Detach => {
                    let mut st = self.state.lock().unwrap();
                    if st.pipe.as_ref().is_some_and(|p| p.generation == generation) {
                        st.pipe = None;
                    }
                }
                // Only the guest opens connections.
                Frame::Open { .. } => break,
            }
        }
        let mut st = self.state.lock().unwrap();
        if st.pipe.as_ref().is_some_and(|p| p.generation == generation) {
            st.pipe = None;
        }
        st.close(|g| g != generation);
        Ok(())
    }
}

/// Serves `listeners` over one pipe until dined closes it, then closes
/// every connection (`dine-guest services <port>...`, a guest without a
/// keeper).
pub fn serve(
    listeners: Vec<(u16, TcpListener)>,
    from_dined: impl Read,
    to_dined: impl Write + Send + 'static,
) -> io::Result<()> {
    Keeper::new(listeners, WAIT).attach(from_dined, to_dined)
}

fn socket_path() -> PathBuf {
    crate::run_dir().join("services.sock")
}

fn pid_path() -> PathBuf {
    crate::run_dir().join("services.pid")
}

fn ports_path() -> PathBuf {
    crate::run_dir().join("services.ports")
}

/// The ports a keeper holds, from `services.ports` (`port`, or `port=at`
/// when it listens on `at` for dined's `port`: both), space-separated;
/// what does not parse is left out.
pub fn held_ports(text: &str) -> Vec<u16> {
    text.split_whitespace()
        .flat_map(|p| p.split('='))
        .filter_map(|p| p.parse().ok())
        .collect()
}

/// The guest ports the running keeper holds, if one runs.
pub fn held() -> Vec<u16> {
    match running() {
        Some(_) => held_ports(&std::fs::read_to_string(ports_path()).unwrap_or_default()),
        None => Vec::new(),
    }
}

/// The keeper's pid, if one runs.
fn running() -> Option<rustix::process::Pid> {
    let pid: i32 = std::fs::read_to_string(pid_path())
        .ok()?
        .trim()
        .parse()
        .ok()?;
    let pid = rustix::process::Pid::from_raw(pid)?;
    rustix::process::test_kill_process(pid).ok()?;
    Some(pid)
}

/// `dine-guest services keep <port>...`: started detached by dined, so it
/// outlives every dined. Holds the ports (`Keeper`) and takes each dined
/// that attaches on `<run dir>/services.sock`. A keeper already running
/// is stopped first: its ports are this one's now.
pub fn keep(ports: &[String], listen: Vec<(u16, u16)>) -> io::Result<()> {
    std::fs::create_dir_all(crate::run_dir())?;
    if let Some(old) = running() {
        let _ = rustix::process::kill_process(old, rustix::process::Signal::TERM);
        let until = Instant::now() + Duration::from_secs(5);
        while rustix::process::test_kill_process(old).is_ok() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    let mut listeners = Vec::new();
    for (p, at) in listen {
        // One port this guest will not let it hold (443 where ports under
        // 1024 stay privileged) leaves the others served.
        match TcpListener::bind(("127.0.0.1", at)) {
            Ok(l) => listeners.push((p, l)),
            Err(e) => eprintln!("dine-guest services: port {at}: {e}"),
        }
    }
    let path = socket_path();
    let sock = crate::listen_private(&path)?;
    std::fs::write(ports_path(), ports.join(" "))?;
    std::fs::write(pid_path(), std::process::id().to_string())?;
    let k = Keeper::new(listeners, WAIT);
    for c in sock.incoming().flatten() {
        let k = k.clone();
        std::thread::spawn(move || {
            if let Ok(r) = c.try_clone() {
                let _ = k.attach(r, c);
            }
        });
    }
    Ok(())
}

/// `dine-guest services ready [<port>...]`: whether a keeper runs, holding
/// exactly these ports when they are given.
pub fn ready(ports: &[String]) -> bool {
    running().is_some()
        && (ports.is_empty()
            || std::fs::read_to_string(ports_path()).is_ok_and(|p| p == ports.join(" ")))
}

/// `dine-guest services attach`: dined's pipe, on stdin and stdout, to the
/// keeper.
pub fn attach() -> io::Result<()> {
    let s = std::os::unix::net::UnixStream::connect(socket_path())?;
    crate::bridge::stdio(s, crate::bridge::OnEof::Shutdown)
}

/// Carries what the program in the sandbox writes on `c` up to dined.
fn up(mut c: TcpStream, conn: u32, out: &Out) {
    let mut buf = vec![0u8; mux::MAX_DATA];
    loop {
        match c.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let f = Frame::Data {
                    conn,
                    data: buf[..n].to_vec(),
                };
                if send(out, &f).is_err() {
                    return;
                }
            }
        }
    }
    let _ = send(out, &Frame::Close { conn });
}
