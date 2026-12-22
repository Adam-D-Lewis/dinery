//! Runs a real dined with its own state directory against real microsandbox VMs.
//! These tests are `#[ignore]`d; `scripts/e2e.sh` builds dine-guest and runs them.

#![allow(dead_code)]

pub mod chaos;
pub mod chrome;
pub mod device;
pub mod echo_port;
pub mod fake;
pub mod fleet;
pub mod netns;
pub mod openai;
pub mod pinned;
pub mod relay;
pub mod secrets;
pub mod ws;

use dine::client::{Attached, Client};
use dine_proto::{
    AgentId, AgentInfo, AgentStatus, MachineInfo, Request, Response, SandboxState, WorkspaceInfo,
};
use iroh::SecretKey;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

pub const BIN: &str = env!("CARGO_BIN_EXE_dine");

/// A token connector of the owner's own on their home network ("wiki" at
/// wiki.example.com), as a machine's `token-providers.json` defines it.
pub const TOKEN_PROVIDERS: &str =
    include_str!("../../../dine-proto/tests/fixtures/token-providers.json");

/// That connector, added in this process too.
pub fn wiki() -> &'static dine_proto::connectors::TokenProvider {
    let (list, _) = dine_proto::connectors::parse_token_providers(TOKEN_PROVIDERS).unwrap();
    assert_eq!(
        dine_proto::connectors::add_token_providers(list),
        Vec::<String>::new()
    );
    dine_proto::connectors::token_provider("wiki").unwrap()
}

/// An agent that runs each line typed into it, for driving a sandbox from tests.
pub const SHELL: &str = "sh -c 'echo ready; while read -r c; do sh -c \"$c\"; done'";

pub struct Dine {
    pub home: PathBuf,
    daemon: Option<Child>,
    /// Extra environment for dined, such as a stand-in `msb`.
    env: Vec<(String, String)>,
    /// The listening sockets, held here as systemd's socket units hold
    /// them, and handed to each dined started.
    pub sockets: Option<Sockets>,
    /// The dine binary started as dined: this build's unless a test runs
    /// another one (`come_back_as`).
    bin: String,
}

/// dined's Unix socket and its LAN-open WebSocket port, bound once.
pub struct Sockets {
    pub unix: std::os::unix::net::UnixListener,
    pub lan: std::net::TcpListener,
    /// The relay access check's port (`dine-relay-access.socket`), when held.
    pub relay_access: Option<std::net::TcpListener>,
}

impl Dine {
    pub fn start() -> Dine {
        Dine::start_with(Vec::new(), |_| {})
    }

    /// A dined with extra environment variables, on a home `prepare` may
    /// fill first.
    pub fn start_with(env: Vec<(String, String)>, prepare: impl FnOnce(&std::path::Path)) -> Dine {
        let home =
            std::env::temp_dir().join(format!("dine-e2e-{}-{}", std::process::id(), unique()));
        std::fs::create_dir_all(&home).unwrap();
        prepare(&home);
        let mut d = Dine {
            home,
            daemon: None,
            env,
            sockets: None,
            bin: BIN.into(),
        };
        d.spawn_daemon();
        d
    }

    /// As `start_with`, with dined's sockets bound by the test and passed
    /// to dined the way systemd socket activation passes them, so they stay
    /// open across restarts. dined runs with `--lan-open`.
    pub fn start_activated(
        env: Vec<(String, String)>,
        prepare: impl FnOnce(&std::path::Path),
    ) -> Dine {
        Dine::start_activated_at("127.0.0.1:0".parse().unwrap(), env, prepare)
    }

    /// As `start_activated`, the LAN-open port bound at `lan`, as a
    /// `dined-lan.socket` with `ListenStream=` that address would.
    pub fn start_activated_at(
        lan: std::net::SocketAddr,
        env: Vec<(String, String)>,
        prepare: impl FnOnce(&std::path::Path),
    ) -> Dine {
        let home =
            std::env::temp_dir().join(format!("dine-e2e-{}-{}", std::process::id(), unique()));
        std::fs::create_dir_all(&home).unwrap();
        prepare(&home);
        let sockets = Sockets {
            unix: std::os::unix::net::UnixListener::bind(home.join("dined.sock")).unwrap(),
            lan: std::net::TcpListener::bind(lan).unwrap(),
            relay_access: None,
        };
        let mut d = Dine {
            home,
            daemon: None,
            env,
            sockets: Some(sockets),
            bin: BIN.into(),
        };
        d.spawn_daemon();
        d
    }

    /// As `start_activated`, also holding the relay access check's port on
    /// 127.0.0.1, as `dine-relay-access.socket` does on a relay's host.
    pub fn start_activated_relay(
        env: Vec<(String, String)>,
        prepare: impl FnOnce(&std::path::Path),
    ) -> Dine {
        let home =
            std::env::temp_dir().join(format!("dine-e2e-{}-{}", std::process::id(), unique()));
        std::fs::create_dir_all(&home).unwrap();
        prepare(&home);
        let sockets = Sockets {
            unix: std::os::unix::net::UnixListener::bind(home.join("dined.sock")).unwrap(),
            lan: std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap(),
            relay_access: Some(std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap()),
        };
        let mut d = Dine {
            home,
            daemon: None,
            env,
            sockets: Some(sockets),
            bin: BIN.into(),
        };
        d.spawn_daemon();
        d
    }

    /// Where the relay access check of `start_activated_relay` listens.
    pub fn relay_access_addr(&self) -> std::net::SocketAddr {
        let s = self.sockets.as_ref().unwrap();
        s.relay_access.as_ref().unwrap().local_addr().unwrap()
    }

    /// Where the LAN-open WebSocket of an activated dined listens.
    pub fn lan_addr(&self) -> std::net::SocketAddr {
        self.sockets.as_ref().unwrap().lan.local_addr().unwrap()
    }

    fn spawn_daemon(&mut self) {
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.home.join("dined.log"))
            .unwrap();
        let (mut cmd, _fds) = match &self.sockets {
            None => {
                let mut c = Command::new(&self.bin);
                c.arg("daemon");
                (c, None)
            }
            Some(s) => {
                let (c, fds) = activated(s, &self.bin);
                (c, Some(fds))
            }
        };
        // `@LAN@` in a value is the LAN-open port's address (`DINE_APP_URL`).
        let lan = self
            .sockets
            .as_ref()
            .map(|s| s.lan.local_addr().unwrap().to_string())
            .unwrap_or_default();
        let child = cmd
            .env("DINE_HOME", &self.home)
            .env("DINE_LAN_PROXY_SECRET", LAN_PROXY_SECRET)
            // Whether dined runs under systemd is the test's to say, not
            // the host's: a test runner that is itself a systemd service
            // passes its INVOCATION_ID on.
            .env_remove("INVOCATION_ID")
            .envs(self.env.iter().map(|(k, v)| (k, v.replace("@LAN@", &lan))))
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .unwrap();
        self.daemon = Some(child);
        if self.sockets.is_some() {
            // The socket is there all along; requests wait until dined serves them.
            return;
        }
        let sock = self.home.join("dined.sock");
        let deadline = Instant::now() + Duration::from_secs(10);
        while !sock.exists() {
            assert!(
                Instant::now() < deadline,
                "dined did not start: {}",
                self.log()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Removes the Unix socket a dined that bound it itself left behind.
    fn forget_socket(&self) {
        if self.sockets.is_none() {
            let _ = std::fs::remove_file(self.home.join("dined.sock"));
        }
    }

    /// Kills dined without warning, then starts it again on the same state.
    pub fn crash_and_restart(&mut self) {
        self.crash_and_restart_after(|_| {});
    }

    /// As `crash_and_restart`, with `change` run on the data directory while
    /// dined is down.
    pub fn crash_and_restart_after(&mut self, change: impl FnOnce(&std::path::Path)) {
        let mut child = self.daemon.take().unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        self.forget_socket();
        change(&self.home.join("data"));
        self.spawn_daemon();
    }

    /// Starts dined on this home as `come_back` would, expecting it to
    /// refuse and stop within 20 s; returns what it printed.
    pub fn start_refused(&self) -> String {
        let mut child = Command::new(BIN)
            .arg("daemon")
            .env("DINE_HOME", &self.home)
            .env("DINE_LAN_PROXY_SECRET", LAN_PROXY_SECRET)
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        while child.try_wait().unwrap().is_none() {
            if Instant::now() > deadline {
                let _ = child.kill();
                panic!("dined started when it should have refused");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let out = child.wait_with_output().unwrap();
        assert!(!out.status.success());
        String::from_utf8_lossy(&out.stderr).into_owned()
    }

    /// Sets `key` in dined's environment from its next start on.
    pub fn set_env(&mut self, key: &str, value: &str) {
        self.env.retain(|(k, _)| k != key);
        self.env.push((key.into(), value.into()));
    }

    /// Kills dined without warning and leaves it down until `come_back`.
    pub fn crash(&mut self) {
        let mut child = self.daemon.take().unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        self.forget_socket();
    }

    /// Starts dined again after `crash` or `signal`, on the same state.
    pub fn come_back(&mut self) {
        self.forget_socket();
        self.spawn_daemon();
    }

    /// As `come_back`, running the dine binary `bin` (another build) as
    /// dined, and this build again on the next `come_back`.
    #[allow(dead_code)]
    pub fn come_back_as(&mut self, bin: &str) {
        self.bin = bin.into();
        self.come_back();
        self.bin = BIN.into();
    }

    /// Kills dined without warning, changes each saved workspace record with
    /// `edit`, then starts dined again.
    pub fn crash_and_restart_with(&mut self, edit: impl Fn(&mut serde_json::Value)) {
        let mut child = self.daemon.take().unwrap();
        let left = children(child.id());
        child.kill().unwrap();
        child.wait().unwrap();
        // A command the killed dined had just started (a health check)
        // runs on: let it end before the sandbox "dies while dined is
        // down", or it would meet the dead VM and msb would boot it again.
        // Viewers that stream for good are not waited for past 3 s.
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline
            && left
                .iter()
                .any(|p| std::path::Path::new(&format!("/proc/{p}")).exists())
        {
            std::thread::sleep(Duration::from_millis(20));
        }
        let dir = self.home.join("data/workspaces");
        for e in std::fs::read_dir(&dir).unwrap().flatten() {
            let mut w: serde_json::Value =
                serde_json::from_slice(&std::fs::read(e.path()).unwrap()).unwrap();
            edit(&mut w);
            std::fs::write(e.path(), serde_json::to_vec(&w).unwrap()).unwrap();
        }
        self.forget_socket();
        self.spawn_daemon();
    }

    /// Stops dined the way systemd does on a restart (SIGTERM), waits for it
    /// to exit, then starts it again on the same state. Returns how long it
    /// took to exit.
    pub fn restart(&mut self) -> Duration {
        let mut child = self.daemon.take().unwrap();
        let t = Instant::now();
        let pid = rustix::process::Pid::from_child(&child);
        rustix::process::kill_process(pid, rustix::process::Signal::TERM).unwrap();
        child.wait().unwrap();
        let took = t.elapsed();
        self.forget_socket();
        self.spawn_daemon();
        took
    }

    /// Sends dined `signal` (TERM as systemd stops it, KILL as the OOM
    /// killer ends it) and waits for it to exit.
    pub fn signal(&mut self, signal: rustix::process::Signal) -> std::process::ExitStatus {
        let mut child = self.daemon.take().unwrap();
        let pid = rustix::process::Pid::from_child(&child);
        rustix::process::kill_process(pid, signal).unwrap();
        child.wait().unwrap()
    }

    /// Waits up to `within` for dined to exit on its own, as it does when
    /// its role in the fleet changes; `come_back` starts it again.
    pub fn wait_exit(&mut self, within: Duration) -> bool {
        self.wait_exit_status(within).is_some()
    }

    /// `wait_exit`, with how dined exited.
    pub fn wait_exit_status(&mut self, within: Duration) -> Option<std::process::ExitStatus> {
        let deadline = Instant::now() + within;
        let child = self.daemon.as_mut().expect("dined is running");
        while Instant::now() < deadline {
            if let Some(status) = child.try_wait().unwrap() {
                self.daemon = None;
                return Some(status);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        None
    }

    /// dined's process id.
    pub fn pid(&self) -> u32 {
        self.daemon.as_ref().expect("dined is running").id()
    }

    pub fn log(&self) -> String {
        std::fs::read_to_string(self.home.join("dined.log")).unwrap_or_default()
    }

    /// Lists `email` as an owner of the fleet, at the machine: the one
    /// way the first person comes to be (`dine user add`).
    pub fn list_owner(&self, email: &str) {
        self.cli(&["user", "add", email, "--role", "owner"]);
    }

    pub fn cli(&self, args: &[&str]) -> Output {
        let out = Command::new(BIN)
            .args(args)
            .env("DINE_HOME", &self.home)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "dine {args:?} failed: {}\n--- dined log ---\n{}",
            String::from_utf8_lossy(&out.stderr),
            self.log()
        );
        out
    }

    /// `dine args...` with `stdin`, whatever it ends with.
    pub fn run(&self, args: &[&str], stdin: &str) -> Output {
        let mut c = Command::new(BIN)
            .args(args)
            .env("DINE_HOME", &self.home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        use std::io::Write;
        c.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
        c.wait_with_output().unwrap()
    }

    /// `dine new ... --no-attach` and the agent id it prints.
    pub fn new_agent(&self, args: &[&str]) -> AgentId {
        let mut full = vec!["new"];
        full.extend_from_slice(args);
        full.push("--no-attach");
        let out = self.cli(&full);
        let stdout = String::from_utf8(out.stdout).unwrap();
        stdout.lines().last().unwrap().trim().parse().unwrap()
    }

    pub async fn client(&self) -> Client {
        Client::connect(&self.home.join("dined.sock"))
            .await
            .unwrap()
    }

    pub async fn request(&self, req: Request) -> Response {
        self.client().await.request(&req).await.unwrap()
    }

    /// How a device reaches this machine.
    pub async fn machine(&self) -> MachineInfo {
        match self.request(Request::Fleet).await {
            Response::Fleet { machines, .. } => machines[0].clone(),
            other => panic!("{other:?}"),
        }
    }

    /// This machine, or None while dined does not answer, as during the
    /// restart in place that a move to another relay makes (daemon/relay.rs).
    pub async fn try_machine(&self) -> Option<MachineInfo> {
        let client = Client::connect(&self.home.join("dined.sock")).await.ok()?;
        match client.request(&Request::Fleet).await.ok()? {
            Response::Fleet { machines, .. } => Some(machines[0].clone()),
            other => panic!("{other:?}"),
        }
    }

    /// The owner adds a device key with `dine device add`.
    pub fn add_device(&self, key: &SecretKey, name: &str) {
        self.cli(&["device", "add", &key.public().to_string(), "--name", name]);
    }

    /// Waits for a sandbox to go through a restart and come back running.
    pub async fn wait_restarted(&self, id: &AgentId) {
        let deadline = Instant::now() + Duration::from_secs(120);
        let mut seen = false;
        loop {
            let (w, _) = self.agent(id).await;
            assert_ne!(
                w.state,
                SandboxState::Failed,
                "restart failed: {:?}\n{}",
                w.detail,
                self.log()
            );
            seen |= w.state == SandboxState::Restarting;
            if seen && w.state == SandboxState::Running {
                return;
            }
            assert!(Instant::now() < deadline, "never restarted: {w:?}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    pub async fn workspaces(&self) -> Vec<WorkspaceInfo> {
        let r = self.client().await.request(&Request::List).await;
        match r.unwrap_or_else(|e| panic!("listing: {e:#}\n{}", self.log())) {
            Response::Workspaces { workspaces, .. } => workspaces,
            other => panic!("unexpected {other:?}"),
        }
    }

    pub async fn agent(&self, id: &AgentId) -> (WorkspaceInfo, AgentInfo) {
        for w in self.workspaces().await {
            if let Some(a) = w.agents.iter().find(|a| &a.id == id) {
                return (w.clone(), a.clone());
            }
        }
        panic!("agent {id} not listed");
    }

    /// Waits until the sandbox runs and the agent has left `Starting`.
    pub async fn wait_started(&self, id: &AgentId) {
        let deadline = Instant::now() + Duration::from_secs(180);
        loop {
            let (w, a) = self.agent(id).await;
            assert_ne!(
                w.state,
                SandboxState::Failed,
                "sandbox failed: {:?}\n{}",
                w.detail,
                self.log()
            );
            if w.state == SandboxState::Running && a.status != AgentStatus::Starting {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "agent never started: {w:?}\n{}",
                self.log()
            );
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    pub async fn attach(&self, id: &AgentId) -> Term {
        let t = self.client().await.attach(id, true, 100, 30).await.unwrap();
        Term {
            t,
            screen: String::new(),
        }
    }
}

impl Drop for Dine {
    fn drop(&mut self) {
        // Remove every sandbox this test made, even when it failed. With
        // the sockets held here and no dined, `dine ls` would wait forever.
        // A dined that exited by itself does not count as up.
        let up = match self.daemon.as_mut() {
            Some(c) => c.try_wait().ok().flatten().is_none(),
            None => self.sockets.is_none(),
        };
        let listed = match up {
            true => Command::new(BIN)
                .args(["ls", "--ids"])
                .env("DINE_HOME", &self.home)
                .output()
                .ok(),
            false => None,
        };
        if let Some(out) = listed {
            for ws in String::from_utf8_lossy(&out.stdout).split_whitespace() {
                let _ = Command::new(BIN)
                    .args(["rm", ws])
                    .env("DINE_HOME", &self.home)
                    .output();
            }
        }
        if let Some(mut c) = self.daemon.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        // Keep the log of a failed test for inspection.
        if !std::thread::panicking() {
            let _ = std::fs::remove_dir_all(&self.home);
        }
    }
}

pub struct Term {
    pub t: Attached,
    pub screen: String,
}

impl Term {
    pub async fn until(&mut self, needle: &str) {
        let deadline = Instant::now() + Duration::from_secs(60);
        while !self.screen.contains(needle) {
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(
                !left.is_zero(),
                "never saw {needle:?}; screen: {:?}",
                self.screen
            );
            match tokio::time::timeout(left, self.t.next_output()).await {
                Ok(Ok(Some(bytes))) => self.screen.push_str(&String::from_utf8_lossy(&bytes)),
                Ok(Ok(None)) => panic!(
                    "terminal closed before {needle:?}; screen: {:?}",
                    self.screen
                ),
                Ok(Err(e)) => panic!("attach error {e}"),
                Err(_) => {}
            }
        }
    }

    /// Runs a command in a `SHELL` agent and returns what it printed. The end
    /// marker is computed by the shell, so the echo of the typed line never matches.
    pub async fn run(&mut self, cmd: &str) -> String {
        let n = unique() + 1000;
        let start = self.screen.len();
        self.type_str(&format!("{cmd}; echo END$(({n}+1))\r")).await;
        let marker = format!("END{}", n + 1);
        self.until(&marker).await;
        let out = &self.screen[start..];
        out[..out.rfind(&marker).unwrap()].to_owned()
    }

    pub async fn type_str(&mut self, s: &str) {
        self.t.send_input(s.as_bytes()).await.unwrap();
    }
}

/// `dine daemon --lan-open` given `s` as fds 3 (`api`) and 4 (`lan`), with
/// `LISTEN_PID`, `LISTEN_FDS` and `LISTEN_FDNAMES` set as systemd sets them.
/// The returned fds are the inheritable copies the shell moves to 3 and 4;
/// drop them once the child is spawned.
fn activated(s: &Sockets, bin: &str) -> (Command, Vec<std::os::fd::OwnedFd>) {
    use std::os::fd::AsRawFd;
    let inheritable = |fd: &dyn std::os::fd::AsFd| {
        let d = rustix::io::fcntl_dupfd_cloexec(fd, 10).unwrap();
        rustix::io::fcntl_setfd(&d, rustix::io::FdFlags::empty()).unwrap();
        d
    };
    let mut fds = vec![inheritable(&s.unix), inheritable(&s.lan)];
    let mut names = "api:lan".to_owned();
    if let Some(r) = &s.relay_access {
        fds.push(inheritable(r));
        names.push_str(":relay-access");
    }
    let moves: String = fds
        .iter()
        .enumerate()
        .map(|(i, f)| format!("{}<&{} ", 3 + i, f.as_raw_fd()))
        .collect();
    let closes: String = fds
        .iter()
        .map(|f| format!("{}<&- ", f.as_raw_fd()))
        .collect();
    let script = format!(r#"exec {moves}{closes}; LISTEN_PID=$$ exec "$0" daemon --lan-open"#);
    // bash, as dash cannot name an fd above 9.
    let mut c = Command::new("bash");
    c.args(["-c", &script, bin])
        .env("LISTEN_FDS", fds.len().to_string())
        .env("LISTEN_FDNAMES", names);
    (c, fds)
}

/// What the tests' sign-in proxy proves itself with on LAN-open
/// (`X-Dine-Proxy-Secret`).
pub const LAN_PROXY_SECRET: &str = "test-lan-proxy-secret-0123456789abcdef";

/// The machine key of the dined whose home is `home`, read as a
/// compromised machine would read it.
#[allow(dead_code)]
/// The identity of the machine at `home`, opened with its key as dined
/// sealed it.
pub fn machine_key(home: &std::path::Path) -> iroh::SecretKey {
    sealed(home).identity().unwrap()
}

/// Makes `key` the identity of the machine at `home`, sealed as dined
/// keeps it (it refuses one in the clear).
pub fn plant_identity(home: &std::path::Path, key: &iroh::SecretKey) {
    let hex: String = key.to_bytes().iter().map(|b| format!("{b:02x}")).collect();
    std::fs::create_dir_all(home.join("data")).unwrap();
    sealed(home)
        .write(&home.join("data/identity"), hex.as_bytes())
        .unwrap();
}

/// The sealed files of the machine at `home` (`DINE_HOME`: its key is `db.key` there).
pub fn sealed(home: &std::path::Path) -> dine::state::Sealed {
    dine::state::Sealed::with_key_file(&home.join("db.key"), &home.join("data")).unwrap()
}

/// Sealed files for a test's own directory `dir`, with a key beside it.
pub fn sealed_in(dir: &std::path::Path) -> dine::state::Sealed {
    dine::state::Sealed::with_key_file(&dir.with_extension("key"), dir).unwrap()
}

/// A test's own directory, removed when the test passes (a failed test's is
/// kept for inspection). All integration tests share one process, so a
/// left-behind directory per test soon fills a sandbox's disk.
pub struct TempDir(pub std::path::PathBuf);

impl TempDir {
    /// A new, empty directory under the system's temporary directory.
    pub fn new(prefix: &str) -> TempDir {
        let d = std::env::temp_dir().join(format!("{prefix}-{}-{}", std::process::id(), unique()));
        std::fs::create_dir_all(&d).unwrap();
        TempDir(d)
    }
}

impl std::ops::Deref for TempDir {
    type Target = std::path::Path;
    fn deref(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

/// Held while a test's dined listens on the fixed LAN-open port
/// (`dine::lan_open::PORT`): every test shares one process, so two such
/// dineds would otherwise take the port from each other.
pub fn lan_port() -> std::sync::MutexGuard<'static, ()> {
    static PORT: std::sync::Mutex<()> = std::sync::Mutex::new(());
    PORT.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn unique() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    N.fetch_add(1, Ordering::Relaxed)
}

/// The control plane database of the dined in `home`, opened beside it
/// (SQLite's WAL lets both use it), to put rows in or read them.
pub fn state_db(home: &std::path::Path) -> std::sync::Arc<dine::state::Db> {
    let key = dine::state::Key::load(&dine::state::KeySource {
        credentials_dir: None,
        file: home.join("db.key"),
        data_dir: home.join("data"),
    })
    .unwrap();
    std::sync::Arc::new(dine::state::Db::open(&home.join("data/state.db"), key).unwrap())
}

/// The UDP ports process `pid` listens on, from /proc. None for a dined
/// that has just exited on its own (its role in the fleet changed) and is
/// not reaped yet: its /proc entry refuses to be read.
pub fn udp_ports(pid: u32) -> Vec<u16> {
    let Ok(fds) = std::fs::read_dir(format!("/proc/{pid}/fd")) else {
        return Vec::new();
    };
    let inodes: Vec<String> = fds
        .flatten()
        .filter_map(|e| std::fs::read_link(e.path()).ok())
        .filter_map(|l| {
            let l = l.to_string_lossy().into_owned();
            Some(l.strip_prefix("socket:[")?.strip_suffix(']')?.to_owned())
        })
        .collect();
    let mut ports = Vec::new();
    for table in ["udp", "udp6"] {
        let t = std::fs::read_to_string(format!("/proc/{pid}/net/{table}")).unwrap_or_default();
        for line in t.lines().skip(1) {
            let f: Vec<&str> = line.split_whitespace().collect();
            if f.len() > 9 && inodes.iter().any(|i| i == f[9]) {
                let port = f[1].rsplit(':').next().unwrap();
                ports.push(u16::from_str_radix(port, 16).unwrap());
            }
        }
    }
    ports.sort();
    ports.dedup();
    ports
}

/// The real dine-guest, built once into a target directory of its own (the
/// tests' cargo holds the workspace's). CI builds it the same way beside the
/// test binaries and names it in DINE_TEST_GUEST_BIN, so the machines that
/// only run the tests need no Rust toolchain.
pub fn guest_bin() -> std::path::PathBuf {
    if let Some(bin) = std::env::var_os("DINE_TEST_GUEST_BIN") {
        return bin.into();
    }
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let target = root.join("target/guest-for-tests");
    let ok = std::process::Command::new(env!("CARGO"))
        .args([
            "build",
            "-q",
            "-p",
            "dine-guest",
            "--bin",
            "dine-guest",
            "--target-dir",
        ])
        .arg(&target)
        .current_dir(&root)
        .status()
        .unwrap()
        .success();
    assert!(ok, "building dine-guest failed");
    target.join("debug/dine-guest")
}

/// The reference credential plug-in, `dine-redis-plugin`:
/// `DINE_TEST_REDIS_PLUGIN_BIN`, else built like `guest_bin`.
pub fn redis_plugin_bin() -> std::path::PathBuf {
    if let Some(bin) = std::env::var_os("DINE_TEST_REDIS_PLUGIN_BIN") {
        return bin.into();
    }
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let target = root.join("target/guest-for-tests");
    let ok = std::process::Command::new(env!("CARGO"))
        .args([
            "build",
            "-q",
            "-p",
            "dine-cred-plugin",
            "--bin",
            "dine-redis-plugin",
            "--target-dir",
        ])
        .arg(&target)
        .current_dir(&root)
        .status()
        .unwrap()
        .success();
    assert!(ok, "building dine-redis-plugin failed");
    target.join("debug/dine-redis-plugin")
}

/// What was typed, without the attach hellos (`{"interactive":...}`) and
/// frame headers viewers send: the keystrokes alone.
pub fn keystrokes(raw: &str) -> String {
    let mut out = String::new();
    let mut rest = raw;
    while let Some(i) = rest.find("{\"interactive\"") {
        // Its 4-byte length header goes with it.
        out.push_str(&rest[..i.saturating_sub(4)]);
        rest = rest[i..].find('}').map_or("", |j| &rest[i + j + 1..]);
    }
    out.push_str(rest);
    out.chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_owned()
}

/// The child processes of process `pid` now.
fn children(pid: u32) -> Vec<u32> {
    let Ok(tasks) = std::fs::read_dir(format!("/proc/{pid}/task")) else {
        return Vec::new();
    };
    tasks
        .flatten()
        .filter_map(|t| std::fs::read_to_string(t.path().join("children")).ok())
        .flat_map(|c| {
            c.split_whitespace()
                .filter_map(|p| p.parse().ok())
                .collect::<Vec<u32>>()
        })
        .collect()
}
