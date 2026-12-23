//! Each sandbox runs in its own systemd unit, never in dined's, so nothing
//! that happens to dined (a crash, kill -9, a restart, a deploy, an OOM
//! kill of dined.service) reaches a sandbox or its agents.
//!
//! This host has no systemd and no KVM, so `msb`, `systemd-run`,
//! `systemctl` and `busctl` are stand-ins that model the one thing that
//! matters: which unit (cgroup) each process belongs to. A process belongs
//! to the unit in its `FAKE_UNIT` variable, inherited by its children like
//! a cgroup, or to the unit `busctl` moved it to; with neither it is in
//! dined.service, where dined runs. `kill_unit` does what systemd does when
//! it stops or OOM-kills a unit: every process in it dies.

use dine::model::{Agent, Workspace};
use dine::sandbox::{As, MsbCli};
use dine::units::Units;
use dine_proto::{AgentStatus, Policy, SandboxState};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const FAKE_MSB: &str = r#"
D=$(dirname "$0")
echo "msb $*" >> "$D/msb.log"
mkdir -p "$D/vm" "$D/session"
spawn_vm() {
  echo "${FAKE_UNIT:-dined.service}" > "$D/vm/$1.unit"
  "$0" machine --name "$1" </dev/null >/dev/null 2>&1 &
  echo $! > "$D/vm/$1.pid"
  # A scope is active while a process in it lives.
  if [ -n "$FAKE_UNIT" ]; then echo "$FAKE_UNIT $!" >> "$D/units"; fi
}
alive() { [ -f "$1" ] && kill -0 "$(cat "$1")" 2>/dev/null; }
case "$1" in
  machine|job) trap 'exit 0' TERM; while :; do sleep 1; done ;;
  start) for n; do name=$n; done; spawn_vm "$name" ;;
  restore) shift; while [ "$1" != --name ]; do shift; done; spawn_vm "$2" ;;
  stop|rm) for n; do name=$n; done
    alive "$D/vm/$name.pid" && kill "$(cat "$D/vm/$name.pid")"
    [ "$1" = rm ] && rm -f "$D/vm/$name.pid"
    exit 0 ;;
  snapshot|cp) exit 0 ;;
  ls)
    printf '['; sep=
    for f in "$D"/vm/*.pid; do
      [ -f "$f" ] || continue
      st=Stopped; alive "$f" && st=Running
      printf '%s{"name":"%s","status":"%s"}' "$sep" "$(basename "$f" .pid)" "$st"; sep=,
    done
    echo ']' ;;
  exec)
    detach=; stream=; prev=
    while [ $# -gt 0 ]; do
      case "$1" in -d) detach=1 ;; --stream) stream=1 ;; --) shift; break ;; esac
      prev=$1; shift
    done
    name=$prev
    if [ -n "$detach" ]; then
      # A runtime-owned job: it lives in the VM and dies with it.
      [ "$3" = run ] && cat "$D/vm/$name.pid" > "$D/session/$4"
      echo job; exit 0
    fi
    if [ "$1 $2 $3" = "dine-guest session alive" ]; then
      [ -f "$D/session/$4" ] && alive "$D/vm/$name.pid" && [ "$(cat "$D/session/$4")" = "$(cat "$D/vm/$name.pid")" ]
      exit
    fi
    [ -n "$stream" ] && exec cat >/dev/null
    exit 0 ;;
  modify)
    name=$2
    case " $* " in *" --restart "*)
      alive "$D/vm/$name.pid" && kill "$(cat "$D/vm/$name.pid")"
      spawn_vm "$name" ;;
    esac
    echo '{"applied": true}' ;;
esac
"#;

const FAKE_SYSTEMD_RUN: &str = r#"
D=$(dirname "$0")
echo "systemd-run $*" >> "$D/systemd-run.log"
unit=
while [ $# -gt 0 ]; do
  case "$1" in --unit=*) unit=${1#--unit=} ;; --) shift; break ;; esac
  shift
done
FAKE_UNIT=$unit exec "$@"
"#;

const FAKE_SYSTEMCTL: &str = r#"
D=$(dirname "$0")
echo "systemctl $*" >> "$D/systemctl.log"
for a; do pattern=$a; done
case " $* " in *" list-units "*)
  [ -f "$D/units" ] || exit 0
  while read -r unit pid; do
    case "$unit" in $pattern) kill -0 "$pid" 2>/dev/null && echo "$unit loaded active running x" ;; esac
  done < "$D/units" ;;
esac
exit 0
"#;

const FAKE_BUSCTL: &str = r#"
D=$(dirname "$0")
echo "busctl $*" >> "$D/busctl.log"
mkdir -p "$D/cg"
while [ $# -gt 0 ] && [ "$1" != StartTransientUnit ]; do shift; done
unit=$3
while [ $# -gt 0 ] && [ "$1" != PIDs ]; do shift; done
n=$3; shift 3
i=0
while [ $i -lt "$n" ]; do echo "$unit" > "$D/cg/$1"; shift; i=$((i+1)); done
"#;

struct Host {
    dir: PathBuf,
}

impl Host {
    fn new(name: &str) -> Host {
        let dir = std::env::temp_dir().join(format!(
            "dine-units-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let h = Host { dir };
        h.script("msb", FAKE_MSB);
        h.script("systemd-run", FAKE_SYSTEMD_RUN);
        h.script("busctl", FAKE_BUSCTL);
        h.script("systemctl", FAKE_SYSTEMCTL);
        h
    }

    /// Written by a child process, so no test holds it open for writing
    /// when another forks ("Text file busy").
    fn script(&self, name: &str, body: &str) {
        let p = self.dir.join(name);
        let ok = std::process::Command::new("sh")
            .args([
                "-c",
                "printf '#!/bin/sh\\n%s\\n' \"$1\" > \"$2\" && chmod 755 \"$2\"",
            ])
            .args(["sh", body])
            .arg(&p)
            .status()
            .unwrap()
            .success();
        assert!(ok);
    }

    fn bin(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    fn msb(&self, units: Units) -> MsbCli {
        MsbCli::with_bin(self.bin("msb")).with_units(units)
    }

    fn units(&self) -> Units {
        Units::systemd(
            self.bin("systemd-run"),
            self.bin("systemctl"),
            self.bin("busctl"),
            self.bin("journalctl"),
        )
    }

    fn log(&self, name: &str) -> String {
        std::fs::read_to_string(self.dir.join(format!("{name}.log"))).unwrap_or_default()
    }

    fn vm_pid(&self, sandbox: &str) -> u32 {
        read_pid(&self.dir.join("vm").join(format!("{sandbox}.pid")))
    }

    /// The unit `pid` belongs to.
    fn unit_of(&self, pid: u32) -> Option<String> {
        if let Ok(u) = std::fs::read_to_string(self.dir.join("cg").join(pid.to_string())) {
            return Some(u.trim().to_owned());
        }
        let env = std::fs::read(format!("/proc/{pid}/environ")).ok()?;
        let unit = env
            .split(|b| *b == 0)
            .find_map(|kv| kv.strip_prefix(b"FAKE_UNIT="))
            .map(|v| String::from_utf8_lossy(v).into_owned())
            .filter(|v| !v.is_empty());
        Some(unit.unwrap_or_else(|| "dined.service".into()))
    }

    /// Every process of this fake host that belongs to `unit` dies, as when
    /// systemd stops it or the OOM killer takes the unit down.
    fn kill_unit(&self, unit: &str) {
        let me = self.dir.to_string_lossy().into_owned();
        for e in std::fs::read_dir("/proc").unwrap().flatten() {
            let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else {
                continue;
            };
            let cmd = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
            if !String::from_utf8_lossy(&cmd).contains(&me) {
                continue;
            }
            if self.unit_of(pid).as_deref() == Some(unit) {
                let _ = std::process::Command::new("kill")
                    .args(["-9", &pid.to_string()])
                    .status();
            }
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.kill_everything();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Host {
    fn kill_everything(&self) {
        let _ = std::process::Command::new("pkill")
            .args(["-9", "-f", &self.dir.to_string_lossy()])
            .status();
    }
}

fn read_pid(p: &Path) -> u32 {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(pid) = std::fs::read_to_string(p)
            .ok()
            .and_then(|s| s.trim().parse().ok())
        {
            return pid;
        }
        assert!(Instant::now() < deadline, "no pid in {}", p.display());
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn alive(pid: u32) -> bool {
    // A killed child of an exited parent may linger as a zombie briefly.
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| {
        !s.rsplit(')')
            .next()
            .unwrap_or("")
            .trim_start()
            .starts_with('Z')
    })
}

fn wait_dead(pid: u32) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    while alive(pid) {
        if Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

#[tokio::test]
async fn a_vm_boots_in_its_own_unit_and_outlives_dineds() {
    let h = Host::new("boot");
    h.msb(h.units()).start("dine-aaaa1111", 4096).await.unwrap();
    let vm = h.vm_pid("dine-aaaa1111");
    let unit = h.unit_of(vm).unwrap();
    assert!(
        unit.starts_with("dine-aaaa1111-") && unit.ends_with(".scope"),
        "{unit}"
    );
    let run = h.log("systemd-run");
    assert!(run.contains("--slice=dine-sandboxes.slice"), "{run}");
    assert!(
        run.contains(&format!("-p MemoryMax={}M", 4096 + 512)),
        "{run}"
    );

    h.kill_unit("dined.service");
    std::thread::sleep(Duration::from_millis(200));
    assert!(alive(vm), "the VM died with dined.service");
}

/// Memory that grows live must fit the unit, or the kernel would kill the
/// VM for using what it was just given.
#[tokio::test]
async fn a_live_memory_change_moves_the_units_limit() {
    let h = Host::new("resize");
    h.msb(h.units()).start("dine-dddd4444", 2048).await.unwrap();
    let unit = h.unit_of(h.vm_pid("dine-dddd4444")).unwrap();
    h.units().set_memory("dine-dddd4444", 8192).await.unwrap();
    let ctl = h.log("systemctl");
    assert!(
        ctl.contains(&format!(
            "set-property --runtime {unit} MemoryMax={}M MemoryHigh={}M",
            8192 + 512,
            8192 + 384
        )),
        "{ctl}"
    );
}

/// The model the other tests rest on: without its own unit a VM is in
/// dined.service and dies with it, as on the host where this was seen.
#[tokio::test]
async fn without_a_unit_a_vm_dies_with_dined() {
    let h = Host::new("inline");
    h.msb(Units::Inline)
        .start("dine-bbbb2222", 4096)
        .await
        .unwrap();
    let vm = h.vm_pid("dine-bbbb2222");
    h.kill_unit("dined.service");
    assert!(wait_dead(vm));
}

/// A VM started before sandboxes had units of their own sits in
/// dined.service. Adopting it moves it to a scope of its own, running.
#[tokio::test]
async fn a_vm_in_dineds_unit_is_adopted_without_a_restart() {
    let h = Host::new("adopt");
    h.msb(Units::Inline)
        .start("dine-cccc3333", 2048)
        .await
        .unwrap();
    let vm = h.vm_pid("dine-cccc3333");
    assert_eq!(h.unit_of(vm).as_deref(), Some("dined.service"));

    let moved = h.units().adopt("dine-cccc3333", 2048).await.unwrap();
    assert!(moved, "nothing adopted");
    let unit = h.unit_of(vm).unwrap();
    assert!(unit.starts_with("dine-cccc3333-"), "{unit}");
    let call = h.log("busctl");
    assert!(call.contains("Slice s dine-sandboxes.slice"), "{call}");
    assert!(
        call.contains(&format!("MemoryMax t {}", (2048u64 + 512) << 20)),
        "{call}"
    );

    h.kill_unit("dined.service");
    std::thread::sleep(Duration::from_millis(200));
    assert!(alive(vm), "the adopted VM died with dined.service");
    let boots = h
        .log("msb")
        .lines()
        .filter(|l| l.starts_with("msb start") || l.starts_with("msb modify"))
        .count();
    assert_eq!(boots, 1, "only the first start: {}", h.log("msb"));
}

/// A real dined on this fake host, the way systemd runs it: in dined.service.
struct Dined<'a> {
    host: &'a Host,
    home: PathBuf,
    child: Option<std::process::Child>,
    env: Vec<(String, String)>,
}

impl<'a> Dined<'a> {
    fn start(host: &'a Host) -> Dined<'a> {
        Dined::start_with(host, vec![])
    }

    fn start_with(host: &'a Host, env: Vec<(String, String)>) -> Dined<'a> {
        let home = host.dir.join("home");
        // A fleet of its own already, so dined never waits to reach a relay.
        let data = home.join("data");
        std::fs::create_dir_all(&data).unwrap();
        let key = crate::common::machine_key(&home);
        let fleet = dine::fleet::Fleet::genesis(&key, "test", "https://relay.example.com", 1);
        std::fs::write(data.join("fleet.json"), serde_json::to_vec(&fleet).unwrap()).unwrap();
        let mut d = Dined {
            host,
            home,
            child: None,
            env,
        };
        d.spawn();
        d
    }

    fn spawn(&mut self) {
        let _ = std::fs::remove_file(self.home.join("dined.sock"));
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.home.join("dined.log"))
            .unwrap();
        let h = self.host;
        let child = std::process::Command::new(env!("CARGO_BIN_EXE_dine"))
            .arg("daemon")
            .env("DINE_HOME", &self.home)
            .env("DINE_BACKEND", "msb")
            .env("DINE_MSB", h.bin("msb"))
            .env("DINE_GUEST", h.bin("msb"))
            .env("DINE_SANDBOX_UNITS", "systemd")
            .env("DINE_SYSTEMD_RUN", h.bin("systemd-run"))
            .env("DINE_BUSCTL", h.bin("busctl"))
            .env("DINE_SYSTEMCTL", h.bin("systemctl"))
            .env_remove("FAKE_UNIT")
            .envs(self.env.iter().cloned())
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .unwrap();
        self.child = Some(child);
        let deadline = Instant::now() + Duration::from_secs(20);
        while !self.home.join("dined.sock").exists() {
            assert!(
                Instant::now() < deadline,
                "dined did not start: {}",
                self.log()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.home.join("dined.log")).unwrap_or_default()
    }

    /// kill -9 dined, then what systemd does to its unit (an OOM kill, a
    /// stop with `OOMPolicy=stop`): everything left in dined.service dies.
    fn kill_unit(&mut self) {
        let mut c = self.child.take().unwrap();
        c.kill().unwrap();
        c.wait().unwrap();
        self.host.kill_unit("dined.service");
    }

    async fn request(&self, r: dine_proto::Request) -> dine_proto::Response {
        dine::client::Client::connect(&self.home.join("dined.sock"))
            .await
            .unwrap()
            .request(&r)
            .await
            .unwrap()
    }

    async fn state(&self, ws: &dine_proto::WorkspaceId) -> SandboxState {
        let c = dine::client::Client::connect(&self.home.join("dined.sock"))
            .await
            .unwrap();
        match c.request(&dine_proto::Request::List).await.unwrap() {
            dine_proto::Response::Workspaces { workspaces, .. } => {
                workspaces.iter().find(|w| &w.id == ws).unwrap().state
            }
            other => panic!("{other:?}"),
        }
    }
}

impl Drop for Dined<'_> {
    fn drop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// A sandbox with one agent, running as an earlier dined left it: its VM
/// booted from dined.service, its agent's session running in the VM, and
/// its record saying `state`.
async fn running_sandbox(h: &Host, state: SandboxState) -> (Workspace, u32) {
    sized_sandbox(h, state, 1024).await
}

async fn sized_sandbox(h: &Host, state: SandboxState, memory_mib: u32) -> (Workspace, u32) {
    let id = dine::model::random_workspace_id();
    let name = id.sandbox_name();
    let msb = h.msb(Units::Inline);
    msb.start(&name, memory_mib).await.unwrap();
    let w = Workspace {
        bare: None,
        reads_untrusted: false,
        id: id.clone(),
        name: "work".into(),
        group: None,
        state,
        detail: None,
        projects: vec![],
        agents: vec![Agent {
            index: 0,
            harness: dine_proto::Harness::from_cli("sh"),
            prompt: None,
            name: None,
            session_id: dine::model::random_uuid(),
            cwd: "/workspace".into(),
            status: AgentStatus::Working,
            since: None,
            stopped: false,
            started_by: None,
            launched: true,
            crashes: vec![],
            note: None,
            stalled_since: None,
            stalled_why: None,
            unseen_since: None,
            model: None,
            instructions: None,
            effort: None,
            inbox: Vec::new(),
            ended_by_pause: Vec::new(),
            prompt_hook_seen: false,
            proof_config: 0,
            turns: Default::default(),
        }],
        policy: Policy {
            memory_mib,
            ..Policy::default()
        },
        place: Default::default(),
        pending_policy: false,
        recovery: None,
        browser: false,
        chrome: vec![],
        signin: None,
        parent: None,
        owner: None,
        net_addr: None,
        next_agent: 1,
        fresh_vm: false,
        unprepared: vec![],
        unplaced: vec![],
        unresumed: None,
        no_delegate: false,
        new_rules_since: None,
        new_rules_wait: None,
        delegate: 0,
        orchestrator: false,
        oom: None,
        oom_seen: None,
        leftover: None,
        paused: None,
        proofs: vec![],
        grant_notices: vec![],
        granted: Default::default(),
        born: None,
        crashes: vec![],
    };
    let agent = w.agent_id(&w.agents[0]).to_string();
    msb.exec_detached(
        &name,
        As::Agent,
        "/workspace",
        &["dine-guest", "session", "run", &agent, "--", "sh"].map(String::from),
    )
    .await
    .unwrap();
    let store = dine::store::Store::open(h.dir.join("home/data/workspaces")).unwrap();
    store.save(&w).unwrap();
    (w, h.vm_pid(&name))
}

async fn session_alive(h: &Host, w: &Workspace) -> bool {
    let agent = w.agent_id(&w.agents[0]).to_string();
    h.msb(Units::Inline)
        .exec(
            &w.id.sandbox_name(),
            As::Agent,
            &["dine-guest", "session", "alive", &agent],
        )
        .await
        .is_ok()
}

/// What dined asked msb to do that boots, restarts or resumes anything.
fn boots(log: &[String]) -> Vec<String> {
    log.iter()
        .filter(|l| {
            let w: Vec<&str> = l.split_whitespace().collect();
            matches!(
                w.get(1),
                Some(&("start" | "restore" | "modify" | "cp" | "stop" | "rm"))
            ) || (w.get(1) == Some(&"exec") && w.contains(&"-d"))
        })
        .cloned()
        .collect()
}

async fn wait_until(what: &str, d: &Dined<'_>, mut f: impl AsyncFnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !f().await {
        assert!(Instant::now() < deadline, "never {what}\n{}", d.log());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The incident: dined.service stopped (OOM, crash, deploy) with VMs in it.
/// Now dined moves every VM to a unit of its own when it starts, so kill -9
/// of dined and of everything in its unit leaves VMs and agents running,
/// and the dined that comes back watches them without resuming anything.
#[tokio::test]
async fn kill_9_of_dined_and_its_unit_leaves_sandboxes_and_agents_running() {
    let h = Host::new("kill9");
    let (running, vm1) = running_sandbox(&h, SandboxState::Running).await;
    // dined stopped halfway through a restart that had already brought the
    // agent back: the VM runs and so does the agent.
    let (restarting, vm2) = running_sandbox(&h, SandboxState::Restarting).await;
    let before = h.log("msb").lines().count();

    let mut d = Dined::start(&h);
    wait_until("adopted both VMs", &d, async || {
        h.unit_of(vm1).is_some_and(|u| u != "dined.service")
            && h.unit_of(vm2).is_some_and(|u| u != "dined.service")
    })
    .await;
    wait_until("running", &d, async || {
        d.state(&restarting.id).await == SandboxState::Running
    })
    .await;
    d.kill_unit();
    std::thread::sleep(Duration::from_millis(300));
    assert!(alive(vm1) && alive(vm2), "a VM died with dined.service");
    for w in [&running, &restarting] {
        assert!(session_alive(&h, w).await, "agent of {} interrupted", w.id);
    }

    d.spawn();
    for w in [&running, &restarting] {
        wait_until("running again", &d, async || {
            d.state(&w.id).await == SandboxState::Running
        })
        .await;
    }
    std::thread::sleep(Duration::from_millis(500));
    let after: Vec<String> = h
        .log("msb")
        .lines()
        .skip(before)
        .map(str::to_owned)
        .collect();
    let touched = boots(&after);
    assert!(
        touched.is_empty(),
        "dined touched running sandboxes: {touched:#?}\n{}",
        d.log()
    );
    assert!(alive(vm1) && alive(vm2));
    for w in [&running, &restarting] {
        assert!(session_alive(&h, w).await, "agent of {} interrupted", w.id);
    }
}

/// Sandboxes never hold more memory than the host can back: a new one past
/// that is refused with the numbers, and nothing boots.
#[tokio::test]
async fn a_sandbox_the_host_cannot_back_is_refused_before_anything_boots() {
    let h = Host::new("admit");
    // Holds far more than any host here has.
    let (_, _) = sized_sandbox(&h, SandboxState::Running, 64 * 1024 * 1024).await;
    let d = Dined::start(&h);
    let before = h.log("msb").lines().count();
    let c = dine::client::Client::connect(&d.home.join("dined.sock"))
        .await
        .unwrap();
    let reply = c
        .request(&dine_proto::Request::New {
            projects: vec![],
            agent: dine_proto::AgentSpec {
                harness: dine_proto::Harness::from_cli("sh"),
                prompt: None,
            },
            credentials: Some(vec![]),
            files: vec![],
            network: None,
            delegate: 0,
            browser_profiles: vec![],
            bare: None,
            tune: Default::default(),
        })
        .await;
    let text = match reply {
        Ok(dine_proto::Response::Error { message }) => message,
        Err(e) => format!("{e:#}"),
        Ok(other) => panic!("started: {other:?}"),
    };
    assert!(text.contains("cannot back"), "{text}");
    std::thread::sleep(Duration::from_millis(300));
    let after: Vec<String> = h
        .log("msb")
        .lines()
        .skip(before)
        .map(str::to_owned)
        .collect();
    assert!(boots(&after).is_empty(), "{after:#?}");
}

/// Starting a stopped sandbox is refused the same way when the running
/// ones leave no room for it.
#[tokio::test]
async fn starting_a_sandbox_the_host_cannot_back_is_refused() {
    let h = Host::new("admit-start");
    let (_, _) = sized_sandbox(&h, SandboxState::Running, 64 * 1024 * 1024).await;
    let (stopped, vm) = sized_sandbox(&h, SandboxState::Stopped, 1024).await;
    h.msb(Units::Inline)
        .stop(&stopped.id.sandbox_name())
        .await
        .ok();
    let _ = std::process::Command::new("kill")
        .arg(vm.to_string())
        .status();
    let d = Dined::start(&h);
    let before = h.log("msb").lines().count();
    let c = dine::client::Client::connect(&d.home.join("dined.sock"))
        .await
        .unwrap();
    let reply = c
        .request(&dine_proto::Request::Start {
            workspace: stopped.id.clone(),
        })
        .await;
    let text = match reply {
        Ok(dine_proto::Response::Error { message }) => message,
        Err(e) => format!("{e:#}"),
        Ok(other) => panic!("started: {other:?}"),
    };
    assert!(text.contains("cannot back"), "{text}");
    std::thread::sleep(Duration::from_millis(300));
    let after: Vec<String> = h
        .log("msb")
        .lines()
        .skip(before)
        .map(str::to_owned)
        .collect();
    assert!(boots(&after).is_empty(), "{after:#?}");
    assert_eq!(d.state(&stopped.id).await, SandboxState::Stopped);
}

/// The OOM killer taking one sandbox's unit (its limit is its own size)
/// leaves the other sandboxes, their agents and dined running.
#[tokio::test]
async fn an_oom_kill_of_one_sandbox_leaves_the_others_and_dined_alone() {
    let h = Host::new("oom");
    let (big, vm1) = sized_sandbox(&h, SandboxState::Running, 2048).await;
    let (small, vm2) = sized_sandbox(&h, SandboxState::Running, 1024).await;
    let d = Dined::start(&h);
    wait_until("adopted both VMs", &d, async || {
        h.unit_of(vm1).is_some_and(|u| u != "dined.service")
            && h.unit_of(vm2).is_some_and(|u| u != "dined.service")
    })
    .await;
    let calls = h.log("busctl");
    for (w, mib) in [(&big, 2048u64), (&small, 1024)] {
        let line = calls
            .lines()
            .find(|l| l.contains(&w.id.sandbox_name()))
            .unwrap_or_else(|| panic!("{calls}"));
        assert!(
            line.contains(&format!("MemoryMax t {}", (mib + 512) << 20)),
            "{line}"
        );
    }

    h.kill_unit(&h.unit_of(vm1).unwrap());
    assert!(wait_dead(vm1));
    std::thread::sleep(Duration::from_millis(300));
    assert!(alive(vm2), "the other sandbox died too");
    assert!(session_alive(&h, &small).await);
    assert!(
        d.child.as_ref().is_some_and(|c| alive(c.id())),
        "dined died"
    );
    assert_eq!(d.state(&small.id).await, SandboxState::Running);
}

/// A cgroup tree standing in for /sys/fs/cgroup: each sandbox's unit in
/// dine's slice, with `mib` of working set (and some cache that does not
/// count).
fn fake_cgroups(h: &Host, sandboxes: &[(&Workspace, u32)]) -> PathBuf {
    booted_cgroups(h, sandboxes, 1764240000000)
}

/// `fake_cgroups`, each sandbox's scope made at `booted_ms` (milliseconds
/// since the epoch, as in its name).
fn booted_cgroups(h: &Host, sandboxes: &[(&Workspace, u32)], booted_ms: u128) -> PathBuf {
    let root = h.dir.join("cgroup");
    for (w, mib) in sandboxes {
        // As systemd lays it out: a dash in a slice's name nests it in
        // the slice named by what comes before.
        let unit = root
            .join("dine.slice")
            .join(dine::units::SLICE)
            .join(format!("{}-{booted_ms}-0.scope", w.id.sandbox_name()));
        std::fs::create_dir_all(&unit).unwrap();
        let cache = 300u64 << 20;
        std::fs::write(
            unit.join("memory.current"),
            ((u64::from(*mib) << 20) + cache).to_string(),
        )
        .unwrap();
        std::fs::write(
            unit.join("memory.stat"),
            format!("anon 1\ninactive_file {cache}\n"),
        )
        .unwrap();
    }
    root
}

/// The sandboxes' slice as systemd places it for a user manager: dined
/// runs in its own unit, and `dine-sandboxes.slice` sits in `dine.slice`
/// beside it.
#[test]
fn the_sandbox_slice_is_found_nested_in_its_parent_slice() {
    let h = Host::new("nested-slice");
    let root = h.dir.join("cgroup");
    let user = root.join("user.slice/user-1002.slice/user@1002.service");
    let slice = user.join("dine.slice/dine-sandboxes.slice");
    std::fs::create_dir_all(slice.join("dine-abc-1764240000000-0.scope")).unwrap();
    std::fs::create_dir_all(user.join("app.slice/dined.service")).unwrap();
    let own = "0::/user.slice/user-1002.slice/user@1002.service/app.slice/dined.service\n";
    assert_eq!(dine::memory::slice_dir(&root, own), Some(slice));
}

/// The kernel's OOM killer, and systemd-oomd, take a sandbox before dined
/// or the relay: dined under systemd protects its own unit's memory and the
/// relay's (`MemoryMin`, `ManagedOOMPreference=avoid`), and every process in
/// a sandbox's scope (its VM) gets a higher OOM score than theirs.
#[tokio::test]
async fn dined_and_the_relay_are_protected_and_sandboxes_are_killed_first() {
    let h = Host::new("protect");
    let (w, _) = sized_sandbox(&h, SandboxState::Running, 1024).await;
    let root = fake_cgroups(&h, &[(&w, 64)]);
    let mut vm = std::process::Command::new("sleep")
        .arg("60")
        .spawn()
        .unwrap();
    let scope = std::fs::read_dir(root.join("dine.slice").join(dine::units::SLICE))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    std::fs::write(scope.join("cgroup.procs"), format!("{}\n", vm.id())).unwrap();
    // The stand-in VM starts at the kernel's default score, not at the one
    // it took from the test runner (a CI runner may run its jobs at 500).
    std::fs::write(format!("/proc/{}/oom_score_adj", vm.id()), "0")
        .expect("setting the stand-in VM's OOM score to the default 0");
    let score = || {
        std::fs::read_to_string(format!("/proc/{}/oom_score_adj", vm.id()))
            .unwrap()
            .trim()
            .parse::<i32>()
            .unwrap()
    };
    assert_eq!(score(), 0);
    let d = Dined::start_with(
        &h,
        vec![
            (
                "DINE_CGROUP_ROOT".into(),
                root.to_string_lossy().into_owned(),
            ),
            (
                "INVOCATION_ID".into(),
                "0123456789abcdef0123456789abcdef".into(),
            ),
        ],
    );
    wait_until("the VM's OOM score raised", &d, async || {
        score() == dine::memory::SANDBOX_OOM_SCORE_ADJ
    })
    .await;
    let protected = |unit: &str| {
        h.log("systemctl").lines().any(|l| {
            l.contains("set-property --runtime")
                && l.contains(unit)
                && l.contains("MemoryMin=")
                && l.contains("ManagedOOMPreference=avoid")
        })
    };
    wait_until("dined and the relay protected", &d, async || {
        protected("dined.service") && protected("dine-relay.service")
    })
    .await;
    vm.kill().unwrap();
    let _ = vm.wait();
}

/// What `List` says of this machine's memory as a whole.
async fn machine_memory(d: &Dined<'_>) -> Option<dine_proto::MachineMemory> {
    match d.request(dine_proto::Request::List).await {
        dine_proto::Response::Workspaces { memory, .. } => memory,
        other => panic!("{other:?}"),
    }
}

/// `memory.pressure` of the cgroup holding dined and every sandbox, as the
/// kernel writes it, with these 10-second averages.
fn psi(root: &Path, some: f32, full: f32) {
    std::fs::write(
        root.join("memory.pressure"),
        format!(
            "some avg10={some:.2} avg60=0.00 avg300=0.00 total=1\nfull avg10={full:.2} avg60=0.00 avg300=0.00 total=1\n"
        ),
    )
    .unwrap();
}

/// The kernel reports tasks stalling for memory (PSI): dined warns first,
/// in `dine ls` and the app, then, as stalls grow, refuses to boot another
/// sandbox until they ease. `dine ls` shows what sandboxes hold and use
/// against what the machine gives them.
#[tokio::test]
async fn memory_pressure_warns_then_refuses_new_sandboxes_until_it_eases() {
    let h = Host::new("pressure");
    let (running, _) = sized_sandbox(&h, SandboxState::Running, 1024).await;
    let (stopped, vm) = sized_sandbox(&h, SandboxState::Stopped, 512).await;
    stop_vm(&h, &stopped, vm).await;
    let root = fake_cgroups(&h, &[(&running, 64)]);
    psi(&root, 0.0, 0.0);
    let d = Dined::start_with(
        &h,
        vec![
            (
                "DINE_CGROUP_ROOT".into(),
                root.to_string_lossy().into_owned(),
            ),
            ("DINE_MEMORY_CAP".into(), "16384M".into()),
            ("DINE_MEMORY_RESERVE".into(), "1024M".into()),
            ("DINE_MEMORY_WARMUP".into(), "0s".into()),
        ],
    );
    use dine_proto::MemoryPressure;
    wait_until("measured", &d, async || {
        machine_memory(&d)
            .await
            .is_some_and(|m| m.used_mib == 64 && m.pressure == MemoryPressure::Ok)
    })
    .await;
    let m = machine_memory(&d).await.unwrap();
    assert_eq!(
        (m.available_mib, m.cap_mib, m.reserve_mib),
        (15360, 16384, 1024)
    );
    assert_eq!(m.held_mib, dine::memory::reserved(u32::MAX, Some(64)));
    let ls = || {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_dine"))
            .arg("ls")
            .env("DINE_HOME", &d.home)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let text = ls();
    assert!(
        text.contains("of the 15 GB this machine gives them"),
        "{text}"
    );
    // Neither warning (the temp directory's name, on the Disk line, says
    // "pressure" too).
    assert!(!text.contains("getting tight"), "{text}");
    assert!(!text.contains("memory pressure"), "{text}");
    // Some tasks stall now and then: a warning, nothing refused.
    psi(&root, 25.0, 0.0);
    wait_until("tight", &d, async || {
        machine_memory(&d)
            .await
            .is_some_and(|m| m.pressure == MemoryPressure::Tight)
    })
    .await;
    let text = ls();
    assert!(text.contains("Memory is getting tight"), "{text}");
    // Every task stalls a tenth of the time: no sandbox boots.
    psi(&root, 60.0, 40.0);
    wait_until("under pressure", &d, async || {
        machine_memory(&d)
            .await
            .is_some_and(|m| m.pressure == MemoryPressure::High)
    })
    .await;
    assert!(ls().contains("under memory pressure"));
    let start = || {
        d.request(dine_proto::Request::Start {
            workspace: stopped.id.clone(),
        })
    };
    match start().await {
        dine_proto::Response::Error { message } => {
            assert!(message.contains("under memory pressure"), "{message}")
        }
        other => panic!("started under pressure: {other:?}"),
    }
    // Stalls ease: it starts.
    psi(&root, 0.0, 0.0);
    wait_until("eased", &d, async || {
        machine_memory(&d)
            .await
            .is_some_and(|m| m.pressure == MemoryPressure::Ok)
    })
    .await;
    assert_eq!(start().await, dine_proto::Response::Ok, "{}", d.log());
}

/// dined restarts (a deploy) while sandboxes run: one booted an hour ago
/// counts by its working set at once, as its VM has run for longer than
/// the warmup; one booted just now still counts at its full limit.
#[tokio::test]
async fn after_a_dined_restart_a_sandbox_booted_long_ago_counts_by_its_working_set() {
    let h = Host::new("warm");
    let (old, _) = sized_sandbox(&h, SandboxState::Running, 2048).await;
    let (new, _) = sized_sandbox(&h, SandboxState::Running, 2048).await;
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let root = booted_cgroups(&h, &[(&old, 64)], now_ms - 3_600_000);
    booted_cgroups(&h, &[(&new, 64)], now_ms);
    let d = Dined::start_with(
        &h,
        vec![
            (
                "DINE_CGROUP_ROOT".into(),
                root.to_string_lossy().into_owned(),
            ),
            ("DINE_MEMORY_CAP".into(), "16384M".into()),
        ],
    );
    let limit = dine::admission::Budget::cost(2048);
    let memory =
        async |id: &dine_proto::WorkspaceId| match d.request(dine_proto::Request::List).await {
            dine_proto::Response::Workspaces { workspaces, .. } => workspaces
                .into_iter()
                .find(|w| &w.id == id)
                .and_then(|w| w.memory),
            other => panic!("{other:?}"),
        };
    wait_until("measured", &d, async || {
        memory(&new.id)
            .await
            .is_some_and(|m| m.used_mib == Some(64))
            && memory(&old.id)
                .await
                .is_some_and(|m| m.used_mib == Some(64))
    })
    .await;
    let old_m = memory(&old.id).await.unwrap();
    assert_eq!(old_m.reserved_mib, dine::memory::reserved(limit, Some(64)));
    assert_eq!(memory(&new.id).await.unwrap().reserved_mib, limit);
}

/// More sandboxes run than fit at their full sizes, yet together they use
/// little: a new sandbox is admitted by what they really hold, each shows
/// its reserved, used and limit memory, and a sandbox that does not fit
/// even so is refused naming every holder.
#[tokio::test]
async fn a_host_with_more_sandboxes_than_fit_at_full_size_admits_by_working_set() {
    let h = Host::new("overcommit");
    let reserve = 1024;
    // Counted as a 16 GiB host whatever this one has: its stand-in VMs use
    // no memory, and the cgroups it reads are fakes.
    let cap = 16384;
    let available = cap - reserve;
    let n = 10;
    // Each sized so that the ten at full size pass what the host backs.
    let size = available / n;
    let used = 64;
    let mut ws = vec![];
    for _ in 0..n {
        ws.push(sized_sandbox(&h, SandboxState::Running, size).await.0);
    }
    assert!(n * dine::admission::Budget::cost(size) > available);
    let (small, vm) = sized_sandbox(&h, SandboxState::Stopped, 512).await;
    stop_vm(&h, &small, vm).await;
    let (big, vm) = sized_sandbox(&h, SandboxState::Stopped, available).await;
    stop_vm(&h, &big, vm).await;
    let root = fake_cgroups(&h, &ws.iter().map(|w| (w, used)).collect::<Vec<_>>());
    let d = Dined::start_with(
        &h,
        vec![
            (
                "DINE_CGROUP_ROOT".into(),
                root.to_string_lossy().into_owned(),
            ),
            ("DINE_MEMORY_RESERVE".into(), format!("{reserve}M")),
            ("DINE_MEMORY_CAP".into(), format!("{cap}M")),
            ("DINE_MEMORY_WARMUP".into(), "0s".into()),
        ],
    );
    // Measured: each reports its working set, less the cache.
    wait_until("measured", &d, async || {
        let list = match d.request(dine_proto::Request::List).await {
            dine_proto::Response::Workspaces { workspaces, .. } => workspaces,
            other => panic!("{other:?}"),
        };
        list.iter()
            .filter(|w| ws.iter().any(|x| x.id == w.id))
            .all(|w| {
                w.memory.is_some_and(|m| {
                    m.used_mib == Some(used)
                        && m.limit_mib == dine::admission::Budget::cost(size)
                        && m.reserved_mib < m.limit_mib
                })
            })
    })
    .await;
    // A stopped sandbox of 512 MiB starts next to them.
    let reply = d
        .request(dine_proto::Request::Start {
            workspace: small.id.clone(),
        })
        .await;
    assert_eq!(reply, dine_proto::Response::Ok, "{}", d.log());
    // One as big as the whole host does not, and the refusal says who holds what.
    let text = match d
        .request(dine_proto::Request::Start {
            workspace: big.id.clone(),
        })
        .await
    {
        dine_proto::Response::Error { message } => message,
        other => panic!("started: {other:?}"),
    };
    assert!(text.contains("cannot back"), "{text}");
    for w in &ws {
        assert!(
            text.contains(&w.id.to_string()),
            "{} not named: {text}",
            w.id
        );
    }
    // `dine ls` shows every sandbox with what it holds, uses and may use,
    // and what the machine's sandboxes hold and use in all.
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_dine"))
        .arg("ls")
        .env("DINE_HOME", &d.home)
        .output()
        .unwrap();
    let ls = String::from_utf8_lossy(&out.stdout);
    let header = ls.lines().next().unwrap_or("");
    for col in ["HELD", "USED", "LIMIT"] {
        assert!(header.contains(col), "no {col}: {ls}");
    }
    for w in &ws {
        let line = ls
            .lines()
            .find(|l| l.contains(&w.id.to_string()))
            .unwrap_or_else(|| panic!("{} not listed: {ls}", w.id));
        assert!(line.contains("64 MB"), "{line}");
    }
    assert!(
        ls.lines()
            .any(|l| l.starts_with("Memory:") && l.contains("hold") && l.contains("use")),
        "{ls}"
    );
}

/// Stops a sandbox's VM the way it is after a clean stop.
async fn stop_vm(h: &Host, w: &Workspace, vm: u32) {
    h.msb(Units::Inline).stop(&w.id.sandbox_name()).await.ok();
    let _ = std::process::Command::new("kill")
        .arg(vm.to_string())
        .status();
    assert!(wait_dead(vm));
}

/// A `systemd-run` stand-in that notes each call and makes the scope.
fn probe_counting_systemd(dir: &Path) -> Units {
    std::fs::create_dir_all(dir).unwrap();
    let run = dir.join("systemd-run");
    std::fs::write(
        &run,
        "#!/bin/sh\necho called >> \"$(dirname \"$0\")/calls\"\n",
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o755)).unwrap();
    Units::systemd(&run, "systemctl", "busctl", "journalctl")
}

#[test]
fn a_mac_runs_sandboxes_as_dineds_children_without_probing_systemd() {
    use dine::sandbox::Host;
    let dir = std::env::temp_dir().join(format!("dine-units-mac-{}", std::process::id()));
    let calls = || {
        std::fs::read_to_string(dir.join("calls"))
            .unwrap_or_default()
            .lines()
            .count()
    };

    let mac = Units::for_host(Host::MacOs, None, probe_counting_systemd(&dir));
    assert!(matches!(mac, Units::Inline), "{mac:?}");
    assert_eq!(calls(), 0, "macOS has no systemd to probe");

    // Linux still probes, and keeps systemd when a scope can be made.
    let linux = Units::for_host(
        Host::Linux { kvm: true },
        None,
        probe_counting_systemd(&dir),
    );
    assert!(matches!(linux, Units::Systemd { .. }), "{linux:?}");
    assert_eq!(calls(), 1);
    std::fs::remove_dir_all(&dir).ok();
}
