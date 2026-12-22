//! The deploy gate: what every sandbox and agent looked like before dined
//! restarted, compared with what the new dined reports after. A deploy
//! that disturbed a running agent fails its health check and is put back
//! (docs/deploy.md#the-deploy-gate). It asks dined through
//! `Client::local`, so no device key is involved.

use dine_proto::{AgentStatus, SandboxState, WorkspaceInfo};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::Duration;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub sandboxes: Vec<Sandbox>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sandbox {
    pub id: String,
    pub name: String,
    pub state: SandboxState,
    pub agents: Vec<Agent>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Agent {
    pub id: String,
    pub status: AgentStatus,
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub stopped: bool,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub stalled: bool,
    /// Its terminal attached and showed output.
    #[serde(default)]
    pub attaches: bool,
}

impl Sandbox {
    /// Its agents whose program runs, as far as dine knows: in a running
    /// sandbox, not exited, not stopped.
    pub fn running_agents(&self) -> impl Iterator<Item = &Agent> {
        self.agents.iter().filter(|a| {
            self.state == SandboxState::Running
                && !a.stopped
                && !matches!(a.status, AgentStatus::Exited { .. })
        })
    }
}

impl Snapshot {
    /// The running agents whose program's pid dined does not report yet.
    pub fn waiting_for_pids(&self) -> Vec<&str> {
        self.sandboxes
            .iter()
            .flat_map(Sandbox::running_agents)
            .filter(|a| a.pid.is_none())
            .map(|a| a.id.as_str())
            .collect()
    }

    /// What `Request::List` answered. No terminal checked yet.
    pub fn of(workspaces: &[WorkspaceInfo]) -> Snapshot {
        Snapshot {
            sandboxes: workspaces
                .iter()
                .map(|w| Sandbox {
                    id: w.id.as_str().to_owned(),
                    name: w.name.clone(),
                    state: w.state,
                    agents: w
                        .agents
                        .iter()
                        .map(|a| Agent {
                            id: a.id.to_string(),
                            status: a.status,
                            // An agent dined cannot see has no program it
                            // knows of: its pid is the last one it saw.
                            pid: a.pid.filter(|_| a.unseen_since.is_none()),
                            stopped: a.stopped,
                            note: a.note.clone(),
                            stalled: a.stalled_since.is_some(),
                            attaches: false,
                        })
                        .collect(),
                })
                .collect(),
        }
    }
}

/// What a restart disturbed, in plain lines; empty when nothing.
///
/// Only what dine can cause counts: a sandbox or agent gone, a sandbox in
/// another state, and, of an agent whose program ran, a new pid (or none
/// reported), shown exited, a new note, shown stalled, or a terminal that
/// attached before and no longer does. A status moving between starting,
/// working, idle and needs input is the program's own doing (it finished
/// or began a turn), so it is no difference.
pub fn differences(before: &Snapshot, after: &Snapshot) -> Vec<String> {
    let mut out = Vec::new();
    for s in &before.sandboxes {
        let Some(now) = after.sandboxes.iter().find(|n| n.id == s.id) else {
            out.push(format!("sandbox {} ({}) is gone", s.name, s.id));
            continue;
        };
        let started = matches!(s.state, SandboxState::Creating | SandboxState::Restarting)
            && now.state == SandboxState::Running;
        if now.state != s.state && !started {
            out.push(format!(
                "sandbox {} ({}) was {}, now {}",
                s.name,
                s.id,
                state_word(s.state),
                state_word(now.state)
            ));
        }
        for a in &s.agents {
            if !now.agents.iter().any(|n| n.id == a.id) {
                out.push(format!("agent {} is gone", a.id));
            }
        }
        for a in s.running_agents() {
            if let Some(n) = now.agents.iter().find(|n| n.id == a.id) {
                agent_differences(a, n, &mut out);
            }
        }
    }
    out
}

/// How agent `a`, whose program ran, differs in `n`.
fn agent_differences(a: &Agent, n: &Agent, out: &mut Vec<String>) {
    let id = &a.id;
    if let AgentStatus::Exited { .. } = n.status {
        out.push(format!(
            "agent {id} was {}, now {}",
            a.status.word(),
            n.status.word()
        ));
    }
    match (a.pid, n.pid) {
        (Some(p), Some(q)) if p != q => {
            out.push(format!("agent {id} runs another program: pid {p}, now {q}"))
        }
        (Some(p), None) => out.push(format!(
            "agent {id} no longer reports its program (pid {p})"
        )),
        _ => {}
    }
    if let (None, Some(note)) = (&a.note, &n.note) {
        out.push(format!("agent {id} has a new note: {note}"));
    }
    if !a.stalled && n.stalled {
        out.push(format!("agent {id} is shown stalled"));
    }
    if a.attaches && !n.attaches {
        out.push(format!("agent {id}'s terminal no longer attaches"));
    }
}

/// The longest a snapshot waits for dined to report each running agent's
/// pid: the watchdog fills it within one pass (15 s) after dined starts.
pub const PID_WAIT: Duration = Duration::from_secs(45);
/// The longest an agent's terminal has to show its scrollback.
pub const ATTACH_WAIT: Duration = Duration::from_secs(5);

/// What the dined on `socket` reports now: every sandbox and agent, once
/// each running agent's pid is known (or `pid_wait` is over), and which
/// running agents' terminals attach.
pub async fn take(socket: &Path, pid_wait: Duration) -> Result<Snapshot, String> {
    let deadline = tokio::time::Instant::now() + pid_wait;
    let mut snap = loop {
        let snap = Snapshot::of(&list(socket).await?);
        if snap.waiting_for_pids().is_empty() || tokio::time::Instant::now() >= deadline {
            break snap;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    };
    let mut checks = tokio::task::JoinSet::new();
    for (i, s) in snap.sandboxes.iter().enumerate() {
        for a in s.running_agents() {
            let j = s.agents.iter().position(|b| b.id == a.id).unwrap_or(0);
            let (socket, id) = (socket.to_path_buf(), a.id.clone());
            checks.spawn(async move { (i, j, attaches(&socket, &id).await) });
        }
    }
    while let Some(r) = checks.join_next().await {
        if let Ok((i, j, ok)) = r {
            snap.sandboxes[i].agents[j].attaches = ok;
        }
    }
    Ok(snap)
}

/// Compares what the dined on `socket` reports now with `before`: Err with
/// the differences, one per line.
pub async fn compare(socket: &Path, before: &Snapshot, pid_wait: Duration) -> Result<(), String> {
    let after = take(socket, pid_wait).await?;
    let d = differences(before, &after);
    match d.is_empty() {
        true => Ok(()),
        false => Err(d.join("\n")),
    }
}

async fn list(socket: &Path) -> Result<Vec<WorkspaceInfo>, String> {
    let c = crate::client::Client::local(socket)
        .await
        .map_err(|e| e.to_string())?;
    match c.request(&dine_proto::Request::List).await {
        Ok(dine_proto::Response::Workspaces { workspaces, .. }) => Ok(workspaces),
        Ok(other) => Err(format!("dined answered {other:?}")),
        Err(e) => Err(e.to_string()),
    }
}

/// Whether agent `id`'s terminal attaches end to end and draws within
/// `ATTACH_WAIT`: through dined and a new connection to its session in the
/// sandbox, as the app's and `dine attach`'s do, the session sends back
/// everything on its screen. As a viewer that asks for the screen, typing
/// nothing and resizing nothing: a viewer is sent no terminal output, and
/// an attach with a size would resize the terminal its people use.
async fn attaches(socket: &Path, id: &str) -> bool {
    let Ok(agent) = id.parse::<dine_proto::AgentId>() else {
        return false;
    };
    let drawn = async {
        let c = crate::client::Client::local(socket).await.ok()?;
        let mut t = c.attach(&agent, false, 0, 0).await.ok()?;
        t.send(dine_proto::term::TermFrame::ScreenRequest)
            .await
            .ok()?;
        loop {
            if let dine_proto::term::TermFrame::Screen(_) = t.next_frame().await.ok()?? {
                return Some(());
            }
        }
    };
    matches!(tokio::time::timeout(ATTACH_WAIT, drawn).await, Ok(Some(())))
}

fn state_word(s: SandboxState) -> &'static str {
    match s {
        SandboxState::Creating => "creating",
        SandboxState::Running => "running",
        SandboxState::Restarting => "restarting",
        SandboxState::Stopped => "stopped",
        SandboxState::Failed => "failed",
    }
}

/// How long the app open before a restart has to come back after it.
pub const APP_BACK: Duration = Duration::from_secs(90);

/// What the app's own path says of a restart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppCheck {
    /// No app was open before: nothing to check.
    Skip,
    /// The app is back through the sign-in proxy.
    Pass,
    /// Not back yet.
    Wait,
    /// It will not come back: put the old build back.
    Fail(String),
}

/// `before`: the old dined's LAN-open counts just before the restart;
/// `after`: the new one's since it started; `over`: `APP_BACK` has passed.
/// Browsers with the app open reconnect through the real sign-in proxy by
/// themselves, so an app that was open must come back.
pub fn app_check(
    before: Option<dine_proto::update::LanStats>,
    after: Option<dine_proto::update::LanStats>,
    over: bool,
) -> AppCheck {
    if before.is_none_or(|b| b.open == 0) {
        return AppCheck::Skip;
    }
    match after {
        Some(a) if a.accepted > 0 => AppCheck::Pass,
        Some(a) if a.refused > 0 => AppCheck::Fail(format!(
            "the app could not connect: the new dined refused {} of its WebSockets through the sign-in proxy and took none",
            a.refused
        )),
        _ if !over => AppCheck::Wait,
        Some(_) => AppCheck::Fail(format!(
            "the app was open before the restart and did not connect again within {} s",
            APP_BACK.as_secs()
        )),
        None => AppCheck::Fail("the new dined no longer serves the app (LAN-open is off)".into()),
    }
}

/// The LAN-open counts of the dined on `socket`, `None` if it reports none.
pub async fn lan_stats(socket: &Path) -> Option<dine_proto::update::LanStats> {
    let c = crate::client::Client::local(socket).await.ok()?;
    match c.request(&dine_proto::Request::UpdateStatus).await {
        Ok(dine_proto::Response::Update { status }) => status.lan,
        _ => None,
    }
}

/// Waits until the app open before the restart is back, or says why not.
pub async fn app_back(
    socket: &Path,
    before: Option<dine_proto::update::LanStats>,
) -> Result<(), String> {
    let wait = std::env::var("DINE_APP_BACK_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .map_or(APP_BACK, Duration::from_millis);
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        let over = tokio::time::Instant::now() >= deadline;
        match app_check(before, lan_stats(socket).await, over) {
            AppCheck::Skip | AppCheck::Pass => return Ok(()),
            AppCheck::Fail(why) => return Err(why),
            AppCheck::Wait => tokio::time::sleep(Duration::from_millis(500)).await,
        }
    }
}

/// The public repository a fresh sandbox clones to show the new build can
/// still make one: its clone needs DNS and HTTPS to github.com from inside
/// the sandbox, the way every new sandbox's first step does.
pub const SMOKE_REPO: &str = "https://github.com/octocat/Hello-World";

/// How long a fresh sandbox may take to be made and cloned.
const SMOKE_WAIT: Duration = Duration::from_secs(240);

/// Whether the dined on `socket` can make a new sandbox that clones
/// `SMOKE_REPO`: started, waited for until it runs or fails, then removed.
/// A build that cannot make one breaks every `dine new` on the machine
/// while every running agent looks fine, which no other check here sees.
/// Ok with a note when the machine has no room for one now (its
/// admission refused it), so a full machine still updates.
pub async fn fresh_sandbox(socket: &Path) -> Result<Option<String>, String> {
    use dine_proto::{AgentSpec, Harness, ProjectSource, Request, Response};
    let ask = |r: Request| async move {
        let c = crate::client::Client::local(socket)
            .await
            .map_err(|_| "dined is not answering on its socket".to_owned())?;
        c.request(&r).await.map_err(|e| e.to_string())
    };
    let made = ask(Request::New {
        bare: None,
        projects: vec![ProjectSource::Git {
            url: SMOKE_REPO.into(),
            branch: None,
        }],
        agent: AgentSpec {
            harness: Harness::Command {
                line: "sleep 3600".into(),
            },
            prompt: None,
        },
        credentials: Some(Vec::new()),
        files: Vec::new(),
        network: None,
        delegate: 0,
        browser_profiles: Vec::new(),
        tune: Default::default(),
    })
    .await?;
    let ws = match made {
        Response::Created { agent, .. } => agent.workspace,
        Response::Error { message } if refused_for_room(&message) => {
            return Ok(Some(format!("no new sandbox tried: {message}")));
        }
        Response::Error { message } => return Err(format!("a new sandbox was refused: {message}")),
        other => return Err(format!("a new sandbox: dined answered {other:?}")),
    };
    let deadline = tokio::time::Instant::now() + SMOKE_WAIT;
    let outcome = loop {
        let state = match ask(Request::List).await {
            Ok(Response::Workspaces { workspaces, .. }) => workspaces
                .into_iter()
                .find(|w| w.id == ws)
                .map(|w| (w.state, w.detail)),
            _ => None,
        };
        match state {
            Some((SandboxState::Running, _)) => break Ok(None),
            Some((SandboxState::Failed, detail)) => {
                break Err(format!(
                    "a new sandbox could not be made: {}",
                    detail.unwrap_or_else(|| "no reason given".into())
                ));
            }
            None => break Err("a new sandbox vanished while it was made".into()),
            _ => {}
        }
        if tokio::time::Instant::now() > deadline {
            break Err(format!(
                "a new sandbox was not ready within {} s",
                SMOKE_WAIT.as_secs()
            ));
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    };
    let _ = ask(Request::Remove {
        workspace: ws,
        force: true,
    })
    .await;
    outcome
}

/// Whether dined refused a new sandbox only for want of room.
fn refused_for_room(message: &str) -> bool {
    let m = message.to_ascii_lowercase();
    m.contains("memory") || m.contains("disk") || m.contains("room")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(id: &str, status: AgentStatus, pid: u32) -> Agent {
        Agent {
            id: id.into(),
            status,
            pid: Some(pid),
            stopped: false,
            note: None,
            stalled: false,
            attaches: true,
        }
    }

    fn one(agents: Vec<Agent>) -> Snapshot {
        Snapshot {
            sandboxes: vec![Sandbox {
                id: "abcd1234".into(),
                name: "widget".into(),
                state: SandboxState::Running,
                agents,
            }],
        }
    }

    #[test]
    fn an_agent_whose_program_kept_running_is_no_difference() {
        let before = one(vec![agent("abcd1234", AgentStatus::Working, 41)]);
        let after = before.clone();
        assert_eq!(differences(&before, &after), Vec::<String>::new());
    }

    #[test]
    fn a_running_agent_shown_exited_is_a_difference() {
        let before = one(vec![agent("abcd1234", AgentStatus::Working, 41)]);
        let after = one(vec![agent(
            "abcd1234",
            AgentStatus::Exited { code: -1 },
            41,
        )]);
        let d = differences(&before, &after);
        assert_eq!(d.len(), 1, "{d:?}");
        assert!(
            d[0].contains("abcd1234") && d[0].contains("exited (code -1)"),
            "{d:?}"
        );
    }

    #[test]
    fn a_turn_ending_or_starting_is_no_difference() {
        for (from, to) in [
            (AgentStatus::Working, AgentStatus::Idle),
            (AgentStatus::Idle, AgentStatus::Working),
            (AgentStatus::Starting, AgentStatus::Working),
            (AgentStatus::Working, AgentStatus::NeedsInput),
        ] {
            let before = one(vec![agent("abcd1234", from, 41)]);
            let after = one(vec![agent("abcd1234", to, 41)]);
            assert_eq!(differences(&before, &after), Vec::<String>::new());
        }
    }

    #[test]
    fn a_missing_agent_or_sandbox_is_a_difference() {
        let before = one(vec![
            agent("abcd1234", AgentStatus::Working, 41),
            agent("abcd1234.1", AgentStatus::Idle, 42),
        ]);
        let after = one(vec![agent("abcd1234", AgentStatus::Working, 41)]);
        let d = differences(&before, &after);
        assert_eq!(d.len(), 1, "{d:?}");
        assert!(d[0].contains("abcd1234.1"), "{d:?}");
        let d = differences(&before, &Snapshot::default());
        assert_eq!(d.len(), 1, "{d:?}");
        assert!(d[0].contains("widget"), "{d:?}");
    }

    #[test]
    fn a_new_pid_or_one_no_longer_reported_is_a_difference() {
        let before = one(vec![agent("abcd1234", AgentStatus::Working, 41)]);
        let d = differences(
            &before,
            &one(vec![agent("abcd1234", AgentStatus::Working, 77)]),
        );
        assert_eq!(d.len(), 1, "{d:?}");
        assert!(d[0].contains("41") && d[0].contains("77"), "{d:?}");
        let mut unknown = agent("abcd1234", AgentStatus::Working, 0);
        unknown.pid = None;
        let d = differences(&before, &one(vec![unknown.clone()]));
        assert_eq!(d.len(), 1, "{d:?}");
        // No pid before (an older dined) leaves nothing to compare.
        assert_eq!(
            differences(&one(vec![unknown]), &before),
            Vec::<String>::new()
        );
    }

    #[test]
    fn an_agent_dined_could_not_see_before_the_restart_has_no_program_to_lose() {
        let listed = |pid: Option<u32>, unseen: Option<u64>| {
            let ws: WorkspaceInfo = serde_json::from_value(serde_json::json!({
                "id": "abcd1234", "name": "widget", "state": "running",
                "detail": null, "projects": [],
                "agents": [{
                    "id": "abcd1234", "harness": {"kind": "claude"},
                    "prompt": null, "status": {"state": "working"},
                    "pid": pid, "unseen_since": unseen,
                }],
            }))
            .unwrap();
            Snapshot::of(&[ws])
        };
        // Its last pid is only what dined saw before it lost sight of it.
        let before = listed(Some(41), Some(1_000));
        let after = listed(None, Some(2_000));
        assert_eq!(differences(&before, &after), Vec::<String>::new());
        // One it could see still counts.
        assert_eq!(differences(&listed(Some(41), None), &after).len(), 1);
    }

    #[test]
    fn a_sandbox_that_changed_state_is_a_difference_but_one_that_finished_starting_is_not() {
        let before = one(vec![agent("abcd1234", AgentStatus::Working, 41)]);
        let mut after = before.clone();
        after.sandboxes[0].state = SandboxState::Stopped;
        let d = differences(&before, &after);
        assert_eq!(d.len(), 1, "{d:?}");
        assert!(d[0].contains("stopped"), "{d:?}");
        let mut creating = before.clone();
        creating.sandboxes[0].state = SandboxState::Creating;
        assert_eq!(differences(&creating, &before), Vec::<String>::new());
    }

    #[test]
    fn a_new_note_a_stall_or_a_terminal_that_no_longer_attaches_is_a_difference() {
        let before = one(vec![agent("abcd1234", AgentStatus::Working, 41)]);
        let mut noted = before.clone();
        noted.sandboxes[0].agents[0].note = Some("it kept crashing".into());
        let mut stalled = before.clone();
        stalled.sandboxes[0].agents[0].stalled = true;
        let mut detached = before.clone();
        detached.sandboxes[0].agents[0].attaches = false;
        for (after, word) in [
            (noted, "it kept crashing"),
            (stalled, "stalled"),
            (detached, "attach"),
        ] {
            let d = differences(&before, &after);
            assert_eq!(d.len(), 1, "{d:?}");
            assert!(d[0].contains(word), "{d:?}");
        }
        // A terminal that did not attach before proves nothing after.
        let mut never = before.clone();
        never.sandboxes[0].agents[0].attaches = false;
        assert_eq!(differences(&never, &never.clone()), Vec::<String>::new());
    }

    #[test]
    fn an_agent_stopped_or_exited_before_is_only_checked_for_being_there() {
        let mut stopped = agent("abcd1234", AgentStatus::Exited { code: 0 }, 41);
        stopped.stopped = true;
        let before = one(vec![stopped.clone()]);
        let mut after = stopped;
        after.pid = Some(99);
        after.attaches = false;
        after.note = Some("x".into());
        assert_eq!(
            differences(&before, &one(vec![after])),
            Vec::<String>::new()
        );
    }

    #[test]
    fn the_agents_of_a_sandbox_that_was_not_running_ran_no_program() {
        let mut before = one(vec![agent("abcd1234", AgentStatus::Working, 41)]);
        before.sandboxes[0].state = SandboxState::Stopped;
        let mut after = one(vec![agent(
            "abcd1234",
            AgentStatus::Exited { code: -1 },
            41,
        )]);
        after.sandboxes[0].state = SandboxState::Stopped;
        assert_eq!(differences(&before, &after), Vec::<String>::new());
        assert!(before.waiting_for_pids().is_empty());
    }

    #[test]
    fn a_snapshot_waits_for_the_pid_of_each_running_agent() {
        let mut no_pid = agent("abcd1234", AgentStatus::Working, 0);
        no_pid.pid = None;
        let mut exited = no_pid.clone();
        exited.id = "abcd1234.1".into();
        exited.status = AgentStatus::Exited { code: 0 };
        let s = one(vec![
            no_pid,
            exited,
            agent("abcd1234.2", AgentStatus::Idle, 7),
        ]);
        assert_eq!(s.waiting_for_pids(), ["abcd1234"]);
    }
}
