//! A dined driving a stand-in `msb` (tests/fake-msb.sh) that keeps each
//! VM as a directory, so the VMs outlive dined just as microVMs do, and
//! logs the boots, clones, secret settings and agent launches dined asks for.

use super::Dine;
use dine_proto::{AgentId, SandboxState};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const WIDGET: &str = "https://github.com/example/widget";
pub const PACK: &str = "https://github.com/example/widget-pack";
pub const PROMPT: &str = "fix the flaky test";
/// The variable and host of the `anthropic` credential preset.
pub const SECRET: &str = "--env ANTHROPIC_API_KEY=$MSB_DINE_SECRET_";

pub struct World {
    pub d: Dine,
    pub msb: PathBuf,
    /// Ends `msb`'s keepers and removes it once `d` has stopped (fields
    /// drop in this order).
    _msb_dir: MsbDir,
}

/// The stand-in msb's directory. A sandbox the test never removed leaves
/// its detached `dine-guest services keep` running, as a real VM would
/// until it stops: dropped once dined is gone (so it starts no new one),
/// this ends them, or every test run leaves more processes behind, then
/// removes the directory.
struct MsbDir(super::TempDir);

impl Drop for MsbDir {
    fn drop(&mut self) {
        let vms = std::fs::read_dir(self.0.join("vms"));
        for vm in vms.into_iter().flatten().flatten() {
            let pid = std::fs::read_to_string(vm.path().join("fs/run/dine/services.pid"));
            if let Some(pid) = pid
                .ok()
                .and_then(|p| p.trim().parse().ok())
                .and_then(rustix::process::Pid::from_raw)
            {
                let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
            }
        }
    }
}

impl World {
    /// The world of dined `d` driving the stand-in msb in `msb`.
    pub fn of(d: Dine, msb: super::TempDir) -> World {
        World {
            d,
            msb: msb.0.clone(),
            _msb_dir: MsbDir(msb),
        }
    }

    pub fn start() -> World {
        World::start_with(Vec::new())
    }

    pub fn start_with(env: Vec<(String, String)>) -> World {
        World::start_on(env, None)
    }

    /// A world whose dined gets its sockets as systemd socket activation
    /// passes them (`Dine::start_activated`).
    pub fn start_activated() -> World {
        World::start_activated_with(Vec::new())
    }

    /// `start_activated`, dined also given `env`.
    pub fn start_activated_with(env: Vec<(String, String)>) -> World {
        World::start_activated_at("127.0.0.1:0".parse().unwrap(), env)
    }

    /// `start_activated_with`, the LAN-open port bound at `lan`.
    pub fn start_activated_at(lan: std::net::SocketAddr, mut env: Vec<(String, String)>) -> World {
        env.push(("DINE_LAN_ORIGINS".into(), super::ws::ORIGIN.into()));
        World::start_on(env, Some(lan))
    }

    fn start_on(mut env: Vec<(String, String)>, lan: Option<std::net::SocketAddr>) -> World {
        let msb_dir = super::TempDir::new("dine-fake-msb");
        let msb = msb_dir.0.clone();
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake-msb.sh");
        // A test may ship its own dine-guest (to upgrade it); else the stand-in.
        if !env.iter().any(|(k, _)| k == "DINE_GUEST") {
            env.push(("DINE_GUEST".into(), script.display().to_string()));
        }
        env.extend([
            ("DINE_BACKEND".into(), "msb".into()),
            ("DINE_MSB".into(), script.display().to_string()),
            ("FAKE_MSB".into(), msb.display().to_string()),
            ("MSB_HOME".into(), msb.display().to_string()),
        ]);
        let d = match lan {
            Some(lan) => Dine::start_activated_at(lan, env, offline_fleet),
            None => Dine::start_with(env, offline_fleet),
        };
        World::of(d, msb_dir)
    }

    /// Stores a credential new sandboxes are given with `--cred anthropic`.
    pub fn add_credential(&self) {
        let mut c = Command::new(super::BIN)
            .args(["cred", "add", "anthropic", "--preset", "anthropic"])
            .env("DINE_HOME", &self.d.home)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        use std::io::Write;
        c.stdin
            .take()
            .unwrap()
            .write_all(b"placeholder-test-value\n")
            .unwrap();
        assert!(c.wait().unwrap().success(), "{}", self.d.log());
    }

    pub fn hold(&self, step: &str) {
        // So `wait_held` waits for this hold, not an earlier one.
        let _ = std::fs::remove_file(self.msb.join(format!("{step}-started")));
        std::fs::write(self.msb.join(format!("hold-{step}")), "").unwrap();
    }

    pub fn release(&self, step: &str) {
        let _ = std::fs::remove_file(self.msb.join(format!("hold-{step}")));
    }

    /// Waits until a held `step` is under way.
    pub fn wait_held(&self, step: &str) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !self.msb.join(format!("{step}-started")).exists() {
            assert!(
                Instant::now() < deadline,
                "no {step} began\n{}",
                self.d.log()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// `dine new` with both repos; returns once `step` (clone or modify) is
    /// under way and held there.
    pub fn new_held_at(&self, step: &str) -> AgentId {
        self.hold(step);
        let id = self.d.new_agent(&[
            WIDGET,
            PACK,
            PROMPT,
            "--agent",
            "claude",
            "--cred",
            "anthropic",
        ]);
        self.wait_held(step);
        id
    }

    pub fn events(&self) -> Vec<String> {
        std::fs::read_to_string(self.msb.join("events"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    pub fn launches(&self) -> Vec<String> {
        self.events()
            .into_iter()
            .filter(|e| e.starts_with("launch "))
            .collect()
    }

    /// `dine args...` run inside `id`'s sandbox, through its uplink to
    /// dined (the test needs `DINE_TEST_GUEST`).
    #[allow(dead_code)]
    pub fn inside(&self, id: &AgentId, args: &[&str]) -> std::process::Output {
        let bin = std::env::temp_dir().join(format!("dine-guest-bin-{}", std::process::id()));
        std::fs::create_dir_all(&bin).unwrap();
        let dine = bin.join("dine");
        let _ = std::os::unix::fs::symlink(super::guest_bin(), &dine);
        let run = self.guest(id).join("run/dine");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !run.join("dined.sock").exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "no uplink\n{}",
                self.d.log()
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        std::process::Command::new(&dine)
            .args(args)
            .env("DINE_RUN", &run)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap()
    }

    pub fn guest(&self, id: &AgentId) -> PathBuf {
        self.msb
            .join("vms")
            .join(id.workspace.sandbox_name())
            .join("fs")
    }

    pub fn cloned(&self, id: &AgentId, project: &str) -> bool {
        self.guest(id)
            .join("workspace")
            .join(project)
            .join(".git")
            .is_dir()
    }

    /// The state dined saved for sandbox `ws`: what a dined started after a
    /// crash takes up.
    fn saved_state(&self, ws: &dine_proto::WorkspaceId) -> Option<SandboxState> {
        let saved = self.d.home.join(format!("data/workspaces/{ws}.json"));
        let v: serde_json::Value = serde_json::from_slice(&std::fs::read(saved).ok()?).ok()?;
        serde_json::from_value(v.get("state")?.clone()).ok()
    }

    pub async fn wait_running(&self, id: &AgentId) {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let (w, _) = self.d.agent(id).await;
            assert_ne!(
                w.state,
                SandboxState::Failed,
                "{:?}\n{}",
                w.detail,
                self.d.log()
            );
            // dined shows a change a moment before it is on disk; a test
            // that crashes dined next needs the saved state to be running.
            if w.state == SandboxState::Running && self.saved_state(&id.workspace) == Some(w.state)
            {
                return;
            }
            assert!(Instant::now() < deadline, "{w:?}\n{}", self.d.log());
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Its owner stops agent `id`'s sandbox and starts it again; returns
    /// once it runs.
    pub async fn stop_and_start(&self, id: &AgentId) {
        let ws = id.workspace.clone();
        for r in [
            dine_proto::Request::Stop {
                workspace: ws.clone(),
            },
            dine_proto::Request::Start { workspace: ws },
        ] {
            let r = self.d.request(r).await;
            assert!(
                matches!(r, dine_proto::Response::Ok),
                "{r:?}\n{}",
                self.d.log()
            );
        }
        self.wait_running(id).await;
    }

    /// The sandbox runs with both repos cloned and its agent launched once,
    /// with its original prompt, after the clones and after the VM it runs
    /// in was given its secrets.
    pub async fn assert_up(&self, id: &AgentId) {
        self.assert_up_as(id, true).await
    }

    /// `first`: launched as a first launch, not through the resume path.
    pub async fn assert_up_as(&self, id: &AgentId, first: bool) {
        self.wait_running(id).await;
        assert!(self.cloned(id, "widget") && self.cloned(id, "widget-pack"));
        let launches = self.launches();
        assert_eq!(launches.len(), 1, "{:?}", self.events());
        assert!(launches[0].contains(PROMPT), "{launches:?}");
        assert!(
            !first || !launches[0].contains("--resume"),
            "a first launch, not a resume: {launches:?}"
        );
        let events = self.events();
        let at = |p: &dyn Fn(&String) -> bool| events.iter().rposition(p);
        let launch = at(&|e| e.starts_with("launch ")).unwrap();
        let last_clone = at(&|e| e.starts_with("clone ")).unwrap();
        assert!(last_clone < launch, "launched before the repos: {events:?}");
        // The VM's last boot from the base, then its secrets, then the agent.
        let boot = at(&|e| e.starts_with("restore ")).unwrap();
        let secrets = at(&|e| e.starts_with("modify ") && e.contains(SECRET));
        assert!(
            secrets.is_some_and(|s| boot < s && s < launch),
            "the agent runs in a VM that never got its secrets: {events:?}"
        );
    }
}

/// A fleet of one saved ahead, so dined starts without first reaching a
/// relay, which a machine with no internet access never does.
pub fn offline_fleet(home: &Path) {
    let data = home.join("data");
    std::fs::create_dir_all(&data).unwrap();
    let key = crate::common::machine_key(home);
    let fleet = dine::fleet::Fleet::genesis(&key, "test", "https://relay.example.invalid./", 1);
    std::fs::write(data.join("fleet.json"), serde_json::to_vec(&fleet).unwrap()).unwrap();
    // A machine set up by this build, whose owner added a service of their own.
    std::fs::write(data.join("token-providers.json"), super::TOKEN_PROVIDERS).unwrap();
}

impl Drop for World {
    fn drop(&mut self) {
        for step in ["clone", "modify", "start", "stop"] {
            self.release(step);
        }
    }
}
