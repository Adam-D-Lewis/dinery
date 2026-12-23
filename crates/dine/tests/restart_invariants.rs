//! A dined restart (every deploy is one) never disturbs a running agent.
//! A real dined drives the stand-in `msb` of `common::fake` with its
//! agents: one mid-turn, one idle, one waiting for input, one whose
//! sandbox holds a cloud credential behind its service ports, the owner's
//! orchestrator, a stopped agent beside the idle one and a paused sandbox.
//! dined is restarted again and again, every way it goes down, and
//! upgraded to builds that make other secret rules or ship another
//! dine-guest. After each, every agent must be as it was
//! (`assert_undisturbed`): the same program (pid) with the same status,
//! never started, ended, reaped or killed, no note, not stalled, no crash
//! counted, its terminal showing everything its program printed, in order,
//! and its service ports answering; the stopped agent still stopped and
//! the paused sandbox still paused, neither started.

use crate::common;
use common::fake::{WIDGET, World};
use common::fleet::{Fleet, fleet_env};
use dine_proto::{AgentId, AgentStatus, Request, Response, SandboxState};
use http_body_util::Full;
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The GCP account the credentialed sandbox is granted.
const PROJECT: &str = "demo-project";
const EMAIL: &str = "agents@demo-project.iam.gserviceaccount.com";
/// The guest port of the GCP metadata server.
const GCP_PORT: u16 = 7482;

/// What an agent is doing while dined restarts under it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Doing {
    Working,
    Idle,
    NeedsInput,
    /// Idle, in the sandbox granted a GCP account.
    Credentialed,
    /// The owner's orchestrator (`ChatStart`), idle.
    Orchestrator,
}

impl Doing {
    fn status(self) -> AgentStatus {
        match self {
            Doing::Working => AgentStatus::Working,
            Doing::NeedsInput => AgentStatus::NeedsInput,
            Doing::Idle | Doing::Credentialed | Doing::Orchestrator => AgentStatus::Idle,
        }
    }

    /// What its session reports, in the stand-in's `<session>.status`.
    fn reported(self) -> Option<&'static str> {
        match self {
            Doing::Working => Some("working"),
            Doing::NeedsInput => Some("needs_input"),
            Doing::Idle | Doing::Credentialed | Doing::Orchestrator => None,
        }
    }
}

struct Agent {
    id: AgentId,
    doing: Doing,
    /// Every line its program printed so far.
    printed: Vec<String>,
}

/// A dined with the agents.
struct Crew {
    host: Host,
    agents: Vec<Agent>,
    /// A second agent in the idle agent's sandbox, stopped (`StopAgent`)
    /// while its sandbox runs: it must stay stopped.
    stopped: Option<AgentId>,
    /// An agent whose sandbox is paused (`Pause`): it must stay paused.
    paused: Option<AgentId>,
    /// Where the credentialed sandbox's metadata server answers.
    gcp_at: u16,
}

/// Where the agents' dined runs.
#[allow(clippy::large_enum_variant)] // one per test
enum Host {
    /// A machine on its own, its dined socket-activated as systemd runs it.
    Solo(World),
    /// The worker of a fleet: its credentials live on the control plane.
    Worker(Fleet),
}

/// As each agent was seen, and what had happened so far.
#[derive(Debug, Clone, PartialEq)]
struct Snapshot {
    /// Per agent: its program's pid and its status.
    agents: Vec<(AgentId, u32, AgentStatus)>,
    /// Every launch, end, reap or kill of one of them, and every boot of
    /// their VMs, from the stand-in's event log.
    disturbances: Vec<String>,
    /// The crash times saved in each workspace record and its agents.
    crashes: Vec<(String, Vec<u64>)>,
}

fn session(w: &World, id: &AgentId, ext: &str) -> PathBuf {
    w.guest(id).join(format!("run/sessions/{id}{ext}"))
}

fn env() -> Vec<(String, String)> {
    vec![
        ("DINE_WATCHDOG_MS".into(), "150".into()),
        ("DINE_RECOVERY_BACKOFF_MS".into(), "50".into()),
        (
            "DINE_TEST_GUEST".into(),
            common::guest_bin().display().to_string(),
        ),
        ("DINE_SANDBOX_MEMORY".into(), "256M".into()),
        // The stand-in VMs use no memory: a small host (a CI runner) still
        // takes every sandbox these tests make.
        ("DINE_MEMORY_CAP".into(), "65536M".into()),
    ]
}

impl Crew {
    /// The agents on a machine of their own.
    async fn start() -> Crew {
        Crew::start_with(Vec::new()).await
    }

    /// The agents on a machine of their own, its dined also given `extra`.
    async fn start_with(extra: Vec<(String, String)>) -> Crew {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let clouds = fake_gcp().await;
        let mut env = env();
        env.extend(extra);
        env.push(("DINE_GCP_RESOURCE_MANAGER".into(), clouds.clone()));
        Crew::on(Host::Solo(World::start_activated_with(env)), &clouds).await
    }

    /// The agents on the worker of a fleet, its dined also given `extra`.
    async fn start_on_worker(extra: Vec<(String, String)>) -> Crew {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let clouds = fake_gcp().await;
        let mut env = env();
        env.extend(extra);
        env.push(("DINE_GCP_RESOURCE_MANAGER".into(), clouds.clone()));
        // A relay nothing listens on: the machines reach each other only at
        // the addresses in the peers file, so emptying it cuts them off.
        // On n0's relays, which these endpoints would otherwise use, the
        // control plane could still reach the worker.
        env.push(("DINE_RELAY".into(), "http://127.0.0.1:9".into()));
        let f = fleet_env(env, |_| {}, |_| {});
        Crew::on(Host::Worker(f), &clouds).await
    }

    async fn on(host: Host, clouds: &str) -> Crew {
        let mut crew = Crew {
            host,
            agents: Vec::new(),
            stopped: None,
            paused: None,
            gcp_at: free_port(),
        };
        let w = crew.w();
        // Credentials are added where the fleet keeps them: a worker's own
        // command line changes nothing on the control plane.
        let keeper = match &crew.host {
            Host::Solo(w) => w,
            Host::Worker(f) => &f.cp,
        };
        keeper.add_credential();
        add_gcp(&keeper.d, clouds);
        std::fs::write(
            w.msb.join(format!("port-{GCP_PORT}")),
            crew.gcp_at.to_string(),
        )
        .unwrap();
        let mut agents = Vec::new();
        // The orchestrator is the owner's own, asked for on a machine of
        // their own.
        let orchestrator = matches!(crew.host, Host::Solo(_)).then_some(Doing::Orchestrator);
        for doing in [
            Doing::Working,
            Doing::Idle,
            Doing::NeedsInput,
            Doing::Credentialed,
        ]
        .into_iter()
        .chain(orchestrator)
        {
            if doing == Doing::Orchestrator {
                let id = match w
                    .d
                    .request(Request::ChatStart {
                        harness: dine_proto::Harness::Claude,
                        credential: None,
                    })
                    .await
                {
                    Response::Created { agent, .. } => agent,
                    other => panic!("{other:?}\n{}", w.d.log()),
                };
                w.wait_running(&id).await;
                agents.push(Agent {
                    id,
                    doing,
                    printed: Vec::new(),
                });
                continue;
            }
            let mut args = vec![WIDGET, "--agent", "claude", "--cred", "anthropic"];
            if doing == Doing::Credentialed {
                args.extend(["--cred", "gcp-demo-project"]);
            }
            let prompt = format!("{doing:?}");
            args.push(&prompt);
            // On a worker, a device of the fleet asks: its own socket grants nothing.
            let id = match &crew.host {
                Host::Solo(w) => w.d.new_agent(&args),
                Host::Worker(f) => common::device::new_on_worker(f, &args).await,
            };
            w.wait_running(&id).await;
            if let Some(s) = doing.reported() {
                std::fs::write(session(w, &id, ".status"), s).unwrap();
            }
            agents.push(Agent {
                id,
                doing,
                printed: Vec::new(),
            });
        }
        // A second agent beside the idle one, stopped.
        let idle = &agents.iter().find(|a| a.doing == Doing::Idle).unwrap().id;
        let r =
            w.d.request(Request::AddAgent {
                workspace: idle.workspace.clone(),
                agent: dine_proto::AgentSpec {
                    harness: dine_proto::Harness::Claude,
                    prompt: Some("Stopped".into()),
                },
            })
            .await;
        let Response::Created { agent: stopped, .. } = r else {
            panic!("{r:?}\n{}", w.d.log())
        };
        let r =
            w.d.request(Request::StopAgent {
                agent: stopped.clone(),
            })
            .await;
        assert!(matches!(r, Response::Ok), "{r:?}");
        let deadline = Instant::now() + Duration::from_secs(20);
        while !matches!(
            w.d.agent(&stopped).await.1.status,
            AgentStatus::Exited { .. }
        ) {
            assert!(Instant::now() < deadline, "never stopped\n{}", w.d.log());
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        // A sandbox of its own, paused.
        let args = [WIDGET, "--agent", "claude", "--cred", "anthropic", "Paused"];
        let paused = match &crew.host {
            Host::Solo(w) => w.d.new_agent(&args),
            Host::Worker(f) => common::device::new_on_worker(f, &args).await,
        };
        // Its agent's program started: dined refuses to pause an agent
        // that is starting.
        w.d.wait_started(&paused).await;
        let r =
            w.d.request(Request::Pause {
                workspace: paused.workspace.clone(),
            })
            .await;
        assert!(matches!(r, Response::Ok), "{r:?}\n{}", w.d.log());
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let (ws, _) = w.d.agent(&paused).await;
            if ws.state == SandboxState::Stopped && ws.paused.is_some() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "never paused: {ws:?}\n{}",
                w.d.log()
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        crew.agents = agents;
        crew.stopped = Some(stopped);
        crew.paused = Some(paused);
        crew.settled().await;
        crew
    }

    fn w(&self) -> &World {
        match &self.host {
            Host::Solo(w) => w,
            Host::Worker(f) => &f.worker,
        }
    }

    fn w_mut(&mut self) -> &mut World {
        match &mut self.host {
            Host::Solo(w) => w,
            Host::Worker(f) => &mut f.worker,
        }
    }

    /// How dined lists agent `id`. A request to an activated dined that is
    /// down waits in its socket, so one unanswered for long is a failure.
    async fn listed(&self, id: &AgentId) -> (dine_proto::WorkspaceInfo, dine_proto::AgentInfo) {
        tokio::time::timeout(Duration::from_secs(15), self.w().d.agent(id))
            .await
            .unwrap_or_else(|_| panic!("dined does not answer\n{}", self.w().d.log()))
    }

    fn fleet(&self) -> &Fleet {
        match &self.host {
            Host::Worker(f) => f,
            Host::Solo(_) => panic!("not a fleet"),
        }
    }

    /// Each agent's program prints a line saying `when`.
    fn print(&mut self, when: &str) {
        let outs: Vec<PathBuf> = (self.agents.iter())
            .map(|a| session(self.w(), &a.id, ".out"))
            .collect();
        for (a, out) in self.agents.iter_mut().zip(outs) {
            let line = format!("{:?} {when}", a.doing);
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(out)
                .unwrap();
            f.write_all(format!("{line}\r\n").as_bytes()).unwrap();
            a.printed.push(line);
        }
    }

    /// Waits until dined shows every agent with its program's pid and the
    /// status its session reports; returns how it shows them.
    async fn settled(&self) -> Snapshot {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let mut agents = Vec::new();
            for a in &self.agents {
                let (ws, info) = self.listed(&a.id).await;
                if let (SandboxState::Running, Some(pid), true) =
                    (ws.state, info.pid, info.status == a.doing.status())
                {
                    agents.push((a.id.clone(), pid, info.status));
                }
            }
            if agents.len() == self.agents.len() {
                return Snapshot {
                    agents,
                    disturbances: self.disturbances(),
                    crashes: crashes(&self.w().d.home, &self.workspaces()),
                };
            }
            assert!(
                Instant::now() < deadline,
                "the agents never settled: {:?}\n{}",
                self.w().d.workspaces().await,
                self.w().d.log()
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    fn workspaces(&self) -> Vec<String> {
        self.agents
            .iter()
            .map(|a| a.id.workspace.to_string())
            .collect()
    }

    fn disturbances(&self) -> Vec<String> {
        let sandboxes: Vec<String> = (self.agents.iter().map(|a| &a.id))
            .chain(&self.paused)
            .map(|id| id.workspace.sandbox_name())
            .collect();
        self.w()
            .events()
            .into_iter()
            .filter(|e| {
                let mut words = e.split_whitespace();
                let (Some(what), Some(who)) = (words.next(), words.next()) else {
                    return false;
                };
                let agent = (self.agents.iter().map(|a| &a.id))
                    .chain(&self.stopped)
                    .chain(&self.paused)
                    .any(|id| id.to_string() == who);
                let vm = sandboxes.iter().any(|s| s == who);
                match what {
                    "launch" | "end" | "reap" | "kill" => agent,
                    "start" | "restore" => vm,
                    "modify" => vm && e.contains("--restart"),
                    _ => false,
                }
            })
            .collect()
    }

    /// The invariant of the suite: after a restart, everything is as it
    /// was in `before`. dined may take a moment to look at the sandboxes
    /// again, but from its first answer it never shows anything else.
    async fn assert_undisturbed(&self, before: &Snapshot) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while self.assert_shown_as(before).await < self.agents.len() {
            assert!(
                Instant::now() < deadline,
                "no pid listed after the restart\n{}",
                self.w().d.log()
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        self.assert_nothing_happened(before);
        for a in &self.agents {
            self.assert_terminal(a).await;
        }
        self.assert_services().await;
    }

    /// For `long`, while dined cannot do all it does (no disk, no control
    /// plane), it shows each agent as in `before`, and nothing happens to
    /// any of them. It may not know their pids meanwhile.
    async fn assert_kept_for(&self, before: &Snapshot, long: Duration) {
        let until = Instant::now() + long;
        while Instant::now() < until {
            self.assert_shown_as(before).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        self.assert_nothing_happened(before);
    }

    /// dined shows every agent as in `before`, its sandbox running, with no
    /// note, not stalled, and its pid, when listed, the same. Returns how
    /// many pids are listed.
    async fn assert_shown_as(&self, before: &Snapshot) -> usize {
        let log = || self.w().d.log();
        let mut pids = 0;
        for (a, (id, pid, status)) in self.agents.iter().zip(&before.agents) {
            let (ws, info) = self.listed(id).await;
            assert_eq!(
                ws.state,
                SandboxState::Running,
                "{:?}: {:?}\n{}",
                a.doing,
                ws.detail,
                log()
            );
            assert_eq!(info.status, *status, "{:?}\n{}", a.doing, log());
            assert_eq!(info.note, None, "{:?}\n{}", a.doing, log());
            assert_eq!(info.stalled_since, None, "{:?}", a.doing);
            assert!(
                info.pid.is_none_or(|p| p == *pid),
                "{:?} runs another program: pid {:?}, was {pid}\n{}",
                a.doing,
                info.pid,
                log()
            );
            pids += usize::from(info.pid.is_some());
        }
        if let Some(id) = &self.paused {
            let (ws, _) = self.listed(id).await;
            assert!(
                ws.state == SandboxState::Stopped && ws.paused.is_some(),
                "the paused sandbox: {ws:?}\n{}",
                log()
            );
        }
        if let Some(id) = &self.stopped {
            let (_, info) = self.listed(id).await;
            assert!(
                info.stopped && matches!(info.status, AgentStatus::Exited { .. }),
                "the stopped agent: {info:?}\n{}",
                log()
            );
        }
        pids
    }

    /// No agent or VM was started, ended or killed, and no crash counted.
    fn assert_nothing_happened(&self, before: &Snapshot) {
        assert_eq!(
            self.disturbances(),
            before.disturbances,
            "an agent or its VM was started, ended or killed\n{}",
            self.w().d.log()
        );
        assert_eq!(
            crashes(&self.w().d.home, &self.workspaces()),
            before.crashes,
            "a crash counted"
        );
    }

    /// A terminal attached to the agent shows all its program printed, in order.
    async fn assert_terminal(&self, a: &Agent) {
        let Some(last) = a.printed.last() else { return };
        let mut t = self.w().d.attach(&a.id).await;
        t.until(last).await;
        let mut at = 0;
        for line in &a.printed {
            let found = t.screen[at..].find(line.as_str());
            assert!(
                found.is_some(),
                "{:?} lost {line:?}: {:?}",
                a.doing,
                t.screen
            );
            at += found.unwrap() + line.len();
        }
    }

    /// This dined's watchdog, a few passes in, has started no agent again
    /// and found none stalled.
    async fn assert_watchdog_idle(&self) {
        let mut c = self.w().d.client().await;
        let s = c.raw(&Request::Watch { usage: true }).await.unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        let stats = loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let ev: dine_proto::Event = tokio::time::timeout(left, dine::wire::read_frame(&mut *s))
                .await
                .expect("no watchdog stats")
                .unwrap();
            if let dine_proto::Event::Usage { usage } = ev
                && let Some(w) = usage.watchdog.filter(|w| w.passes > 3)
            {
                break w;
            }
        };
        assert_eq!(
            (stats.recoveries, stats.stalls),
            (0, 0),
            "{stats:?}\n{}",
            self.w().d.log()
        );
    }

    /// The credentialed sandbox's metadata server answers its first call.
    async fn assert_services(&self) {
        let r = reqwest::Client::new()
            .get(format!(
                "http://127.0.0.1:{}/computeMetadata/v1/instance/service-accounts/default/email",
                self.gcp_at
            ))
            .header("Metadata-Flavor", "Google")
            .timeout(Duration::from_secs(40))
            .send()
            .await
            .unwrap_or_else(|e| panic!("the metadata server: {e}\n{}", self.w().d.log()));
        let status = r.status();
        let body = r.text().await.unwrap_or_default();
        assert_eq!((status.as_u16(), body.as_str()), (200, EMAIL));
    }
}

/// The crash times saved in the record of each of `workspaces`, its own
/// and its agents'.
fn crashes(home: &Path, workspaces: &[String]) -> Vec<(String, Vec<u64>)> {
    let times = |v: &serde_json::Value| -> Vec<u64> {
        v["crashes"]
            .as_array()
            .map(|a| a.iter().filter_map(|t| t.as_u64()).collect())
            .unwrap_or_default()
    };
    let mut out = Vec::new();
    for ws in workspaces {
        let file = home
            .join("data")
            .join("workspaces")
            .join(format!("{ws}.json"));
        let w: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap())
            .unwrap_or_else(|e| panic!("{}: {e}", file.display()));
        out.push((ws.clone(), times(&w)));
        for (n, a) in w["agents"].as_array().into_iter().flatten().enumerate() {
            out.push((format!("{ws} agent {n}"), times(a)));
        }
    }
    out
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// GCP's token endpoint and Resource Manager, on one loopback server.
async fn fake_gcp() -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((c, _)) = l.accept().await {
            tokio::spawn(async move {
                let svc = hyper::service::service_fn(|req: hyper::Request<_>| async move {
                    let _: &hyper::body::Incoming = req.body();
                    let body = match req.uri().path().starts_with("/v1/projects/") {
                        true => r#"{"projectNumber":"123456789012"}"#.to_owned(),
                        false => r#"{"access_token":"ya29.minted-for-tests","expires_in":3600,"token_type":"Bearer"}"#.to_owned(),
                    };
                    Ok::<_, std::convert::Infallible>(
                        hyper::Response::builder()
                            .header("content-type", "application/json")
                            .body(Full::new(Bytes::from(body)))
                            .unwrap(),
                    )
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(c), svc)
                    .await;
            });
        }
    });
    url
}

/// Adds the GCP account `gcp-demo-project`, its tokens minted at `clouds`.
fn add_gcp(d: &common::Dine, clouds: &str) {
    let pem = d.home.join("sa.pem");
    let ok = std::process::Command::new("openssl")
        .args(["genpkey", "-algorithm", "RSA", "-out"])
        .arg(&pem)
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap()
        .success();
    assert!(ok, "openssl genpkey");
    let key = d.home.join("sa.json");
    std::fs::write(
        &key,
        serde_json::json!({
            "type": "service_account", "project_id": PROJECT, "private_key_id": "k1",
            "private_key": std::fs::read_to_string(&pem).unwrap(),
            "client_email": EMAIL,
            "token_uri": format!("{clouds}/token"),
        })
        .to_string(),
    )
    .unwrap();
    d.cli(&[
        "cloud",
        "add",
        "gcp",
        "--key-file",
        &key.display().to_string(),
    ]);
}

/// How dined goes down and comes back.
#[derive(Clone, Copy, Debug)]
enum Restart {
    /// SIGTERM, as systemd stops it on a deploy, then started again.
    Graceful,
    /// SIGKILL, as the OOM killer or a crash ends it.
    Killed,
    /// SIGKILL with requests in flight: every agent's terminal attached
    /// and a new sandbox being created (held in its clone).
    KilledMidRequest,
    /// SIGTERM, then requests made while no dined runs: they wait in the
    /// listening socket (systemd's) and the next dined answers them.
    Handover,
}

const KINDS: [Restart; 4] = [
    Restart::Graceful,
    Restart::Killed,
    Restart::KilledMidRequest,
    Restart::Handover,
];

impl Crew {
    /// Restarts dined `how`; returns any sandbox it was creating meanwhile.
    async fn restart(&mut self, how: Restart) -> Option<AgentId> {
        let w = match &mut self.host {
            Host::Solo(w) => w,
            Host::Worker(f) => &mut f.worker,
        };
        match how {
            Restart::Graceful => {
                tokio::task::block_in_place(|| w.d.restart());
            }
            Restart::Killed => w.d.crash_and_restart(),
            Restart::KilledMidRequest => {
                let mut terms = Vec::new();
                for a in &self.agents {
                    let mut t = w.d.attach(&a.id).await;
                    t.until(a.printed.last().unwrap()).await;
                    terms.push(t);
                }
                let new = tokio::task::block_in_place(|| w.new_held_at("clone"));
                w.d.crash();
                // The terminals' streams end with the dined serving them.
                for mut t in terms {
                    let ended = tokio::time::timeout(Duration::from_secs(10), async {
                        while let Ok(Some(_)) = t.t.next_output().await {}
                    });
                    assert!(ended.await.is_ok(), "a terminal outlived its dined");
                }
                w.release("clone");
                w.d.come_back();
                return Some(new);
            }
            Restart::Handover => {
                w.d.signal(rustix::process::Signal::TERM);
                self.print("while dined is down");
                let sock = self.w().d.home.join("dined.sock");
                let list = tokio::spawn({
                    let sock = sock.clone();
                    async move {
                        let c = dine::client::Client::connect(&sock).await?;
                        c.request(&Request::List).await
                    }
                });
                let a = &self.agents[0];
                let (id, line) = (a.id.clone(), a.printed.last().unwrap().clone());
                let attach = tokio::spawn(async move {
                    let c = dine::client::Client::connect(&sock).await.unwrap();
                    let t = c.attach(&id, true, 100, 30).await.unwrap();
                    let mut t = common::Term {
                        t,
                        screen: String::new(),
                    };
                    t.until(&line).await;
                });
                tokio::time::sleep(Duration::from_millis(300)).await;
                self.w_mut().d.come_back();
                let r = tokio::time::timeout(Duration::from_secs(10), list)
                    .await
                    .expect("a list made while dined was down was never answered")
                    .unwrap()
                    .unwrap_or_else(|e| panic!("{e}\n{}", self.w().d.log()));
                let Response::Workspaces { workspaces, .. } = r else {
                    panic!("{r:?}")
                };
                for a in &self.agents {
                    assert!(
                        workspaces
                            .iter()
                            .any(|w| w.agents.iter().any(|x| x.id == a.id)),
                        "{:?} is missing from {workspaces:?}",
                        a.doing
                    );
                }
                tokio::time::timeout(Duration::from_secs(20), attach)
                    .await
                    .expect("a terminal attached while dined was down never showed")
                    .unwrap();
            }
        }
        None
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn twenty_restarts_of_every_kind_leave_every_agent_undisturbed() {
    let mut c = Crew::start().await;
    c.print("before any restart");
    let before = c.settled().await;
    c.assert_undisturbed(&before).await;
    let mut created = Vec::new();
    for n in 0..20 {
        let how = KINDS[n % KINDS.len()];
        c.print(&format!("before restart {n} ({how:?})"));
        created.extend(c.restart(how).await);
        c.assert_undisturbed(&before).await;
    }
    // What the killed dineds were creating, the next one finished, once each.
    for id in &created {
        c.w().wait_running(id).await;
        let launches = c.w().launches();
        let mine: Vec<_> = launches
            .iter()
            .filter(|l| l.starts_with(&format!("launch {id} ")))
            .collect();
        assert_eq!(mine.len(), 1, "{launches:?}");
    }
    c.assert_watchdog_idle().await;
}

/// A secret rule this build of dine does not make: what a build that
/// generates other rules (an older or a newer one) left in msb.
const OTHER_BUILDS_RULE: &str = "S\tOTHER_BUILD_SECRET\t\texample.com\n";

/// dine is upgraded to a build that generates other secret rules than
/// the one that booted the agents' VMs: every VM runs with rules the new
/// dined would not make. It takes every VM over as it runs, all agents
/// idle long enough for any restart to find a safe moment, and no agent
/// is disturbed, then or on later watchdog passes. The new rules wait for
/// each sandbox's next boot.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_upgrade_that_makes_other_secret_rules_leaves_every_agent_undisturbed() {
    let mut c = Crew::start_with(vec![
        ("DINE_RULES_QUIET_MS".into(), "100".into()),
        ("DINE_RULES_DEADLINE_MS".into(), "100".into()),
    ])
    .await;
    c.print("before the upgrade");
    let before = c.settled().await;
    for a in &c.agents {
        let vm = c.w().msb.join("vms").join(a.id.workspace.sandbox_name());
        for f in ["saved", "active"] {
            let mut rules = std::fs::read_to_string(vm.join(f)).unwrap();
            rules.push_str(OTHER_BUILDS_RULE);
            std::fs::write(vm.join(f), rules).unwrap();
        }
    }
    for (n, how) in [Restart::Graceful, Restart::Killed].into_iter().enumerate() {
        c.print(&format!("after upgrade {n} ({how:?})"));
        c.restart(how).await;
        c.assert_undisturbed(&before).await;
        // Past many rule checks of the watchdog (every 20 passes).
        c.assert_kept_for(&before, Duration::from_secs(8)).await;
    }
    c.assert_undisturbed(&before).await;
    c.assert_watchdog_idle().await;
}

/// The SHA-256 of the file at `p`, hex: a build of dine-guest.
fn sha(p: &Path) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(std::fs::read(p).unwrap())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// dine is upgraded to a build that ships another dine-guest. The new
/// dined copies it into every running sandbox, and no agent's program is
/// ended or started again for it, idle or not, then or later: each keeps
/// its session until its program next starts.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_upgrade_that_ships_another_dine_guest_leaves_every_agent_undisturbed() {
    let guest = common::TempDir::new("dine-guest-shipped");
    let shipped = guest.0.join("dine-guest");
    std::fs::write(&shipped, "#!/bin/sh\n# build 1\n").unwrap();
    let mut c = Crew::start_with(vec![
        ("DINE_GUEST".into(), shipped.display().to_string()),
        ("DINE_GUEST_ROLLOUT_MS".into(), "200".into()),
    ])
    .await;
    c.print("before the upgrade");
    let before = c.settled().await;
    std::fs::write(&shipped, "#!/bin/sh\n# build 2\n").unwrap();
    let new = sha(&shipped);
    c.print("after the upgrade");
    c.restart(Restart::Graceful).await;
    // The new dine-guest reaches every sandbox.
    let deadline = Instant::now() + Duration::from_secs(30);
    for a in &c.agents {
        let installed = c.w().guest(&a.id).join("usr/local/bin/dine-guest");
        while !installed.exists() || sha(&installed) != new {
            assert!(
                Instant::now() < deadline,
                "never installed\n{}",
                c.w().d.log()
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    // Many rollout passes later, every agent runs the program it ran.
    c.assert_kept_for(&before, Duration::from_secs(6)).await;
    c.assert_undisturbed(&before).await;
    c.assert_watchdog_idle().await;
}

/// Directories made read-only, as a full disk refuses new files, until dropped.
struct DiskFull(Vec<PathBuf>);

impl DiskFull {
    fn fill(dirs: Vec<PathBuf>) -> DiskFull {
        let full = DiskFull(dirs);
        full.set(0o555);
        full
    }

    fn set(&self, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        for d in &self.0 {
            std::fs::set_permissions(d, std::fs::Permissions::from_mode(mode)).unwrap();
        }
    }
}

impl Drop for DiskFull {
    fn drop(&mut self) {
        self.set(0o755);
    }
}

/// The host's disk is full for about a minute, across dined restarts of
/// each kind: dined can neither save a workspace record or a checkpoint
/// nor make any file in its data directory.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_disk_full_for_a_minute_across_restarts_leaves_every_agent_undisturbed() {
    if rustix::process::geteuid().is_root() {
        eprintln!("skipped: root writes to read-only directories");
        return;
    }
    let mut c = Crew::start().await;
    c.print("before the disk fills");
    let before = c.settled().await;
    let data = c.w().d.home.join("data");
    std::fs::create_dir_all(data.join("checkpoints")).unwrap();
    let full = DiskFull::fill(vec![
        data.join("workspaces"),
        data.join("checkpoints"),
        data.clone(),
    ]);
    for (n, how) in [Restart::Graceful, Restart::Killed, Restart::Handover]
        .into_iter()
        .enumerate()
    {
        c.print(&format!(
            "while the disk is full, before restart {n} ({how:?})"
        ));
        c.restart(how).await;
        c.assert_kept_for(&before, Duration::from_secs(20)).await;
    }
    drop(full);
    c.assert_undisturbed(&before).await;
    c.print("after the disk had room again");
    c.restart(Restart::Killed).await;
    c.assert_undisturbed(&before).await;
    c.assert_watchdog_idle().await;
}

fn signal(pid: u32, s: rustix::process::Signal) {
    let pid = rustix::process::Pid::from_raw(pid as i32).unwrap();
    rustix::process::kill_process(pid, s).unwrap();
}

/// A control plane stopped (SIGSTOP), so it answers nothing, until dropped.
struct Stopped(u32);

impl Drop for Stopped {
    fn drop(&mut self) {
        signal(self.0, rustix::process::Signal::CONT);
    }
}

/// `dine cred ls` on the worker, which asks the control plane, in the
/// background: whether it succeeded, and when it was done.
fn ask_control_plane(c: &Crew) -> std::thread::JoinHandle<(bool, Instant)> {
    let home = c.w().d.home.clone();
    std::thread::spawn(move || {
        let ok = std::process::Command::new(common::BIN)
            .args(["cred", "ls"])
            .env("DINE_HOME", &home)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap()
            .status
            .success();
        (ok, Instant::now())
    })
}

/// The network to the control plane drops while the worker's dined
/// restarts, twice, and comes back: the worker's agents never notice.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restarts_while_the_control_plane_is_unreachable_leave_every_agent_undisturbed() {
    // Each request gives up on the unreachable control plane after 2 s, not 10.
    let mut c = Crew::start_on_worker(vec![("DINE_CP_CONNECT_MS".into(), "2000".into())]).await;
    c.print("before the network drops");
    let before = c.settled().await;
    std::fs::write(&c.fleet().peers, "").unwrap();
    for how in [Restart::Graceful, Restart::Killed] {
        c.print(&format!("while the control plane is unreachable ({how:?})"));
        c.restart(how).await;
        c.assert_kept_for(&before, Duration::from_secs(5)).await;
        // Its sandboxes' credentials are held again from what the worker
        // kept sealed, with no answer from the control plane.
        c.assert_services().await;
    }
    let (reached, _) = ask_control_plane(&c).join().unwrap();
    assert!(!reached, "the control plane was reachable all along");
    c.fleet().write_peers();
    c.assert_undisturbed(&before).await;
    c.assert_watchdog_idle().await;
}

/// The control plane answers nothing for a while (stopped) as the
/// worker's dined restarts, then answers late: nothing on the worker is
/// disturbed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restarts_while_the_control_plane_is_slow_leave_every_agent_undisturbed() {
    let mut c = Crew::start_on_worker(Vec::new()).await;
    c.print("before the control plane slows");
    let before = c.settled().await;
    let cp = c.fleet().cp.d.pid();
    signal(cp, rustix::process::Signal::STOP);
    let stopped = Stopped(cp);
    for how in [Restart::Graceful, Restart::Killed] {
        c.print(&format!("while the control plane is slow ({how:?})"));
        c.restart(how).await;
        c.fleet().write_peers();
        c.assert_kept_for(&before, Duration::from_secs(3)).await;
    }
    let asked = ask_control_plane(&c);
    c.assert_kept_for(&before, Duration::from_secs(3)).await;
    let resumed = Instant::now();
    drop(stopped);
    let (_, answered) = asked.join().unwrap();
    assert!(
        answered >= resumed,
        "the control plane answered while stopped"
    );
    c.assert_undisturbed(&before).await;
    c.assert_watchdog_idle().await;
}
