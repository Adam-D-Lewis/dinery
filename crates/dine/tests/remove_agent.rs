//! Removing one agent from a sandbox that keeps running.

use dine::model::{Agent, Workspace};
use dine_proto::{AgentStatus, Harness, Policy, SHELL_LINE, SandboxState};

fn agent(index: u32, harness: Harness, by: Option<&str>) -> Agent {
    Agent {
        index,
        harness,
        prompt: None,
        name: None,
        session_id: format!("s{index}"),
        cwd: "/workspace".into(),
        status: AgentStatus::Starting,
        since: None,
        stopped: false,
        started_by: by.map(str::to_owned),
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
    }
}

fn shell(index: u32) -> Agent {
    agent(
        index,
        Harness::Command {
            line: SHELL_LINE.into(),
        },
        None,
    )
}

fn workspace(agents: Vec<Agent>) -> Workspace {
    Workspace {
        id: "abcd1234".parse().unwrap(),
        name: "w".into(),
        group: None,
        state: SandboxState::Running,
        detail: None,
        projects: vec![],
        agents,
        policy: Policy::default(),
        place: Default::default(),
        pending_policy: false,
        recovery: None,
        browser: false,
        chrome: vec![],
        signin: None,
        parent: None,
        owner: None,
        net_addr: None,
        next_agent: 0,
        fresh_vm: false,
        unprepared: vec![],
        unplaced: vec![],
        unresumed: None,
        no_delegate: false,
        new_rules_since: None,
        new_rules_wait: None,
        delegate: 0,
        orchestrator: false,
        bare: None,
        reads_untrusted: false,
        oom: None,
        oom_seen: None,
        leftover: None,
        paused: None,
        proofs: vec![],
        grant_notices: vec![],
        granted: Default::default(),
        born: None,
        crashes: vec![],
    }
}

fn indexes(w: &Workspace) -> Vec<u32> {
    w.agents.iter().map(|a| a.index).collect()
}

#[test]
fn removing_one_of_several_agents_keeps_the_others() {
    let mut w = workspace(vec![
        agent(0, Harness::Claude, None),
        agent(1, Harness::Claude, None),
        agent(2, Harness::Claude, None),
    ]);
    assert_eq!(w.remove_agent(1).unwrap().index, 1);
    assert_eq!(indexes(&w), [0, 2]);
}

#[test]
fn the_last_agent_is_not_removed_alone_because_that_deletes_the_sandbox() {
    let mut w = workspace(vec![agent(0, Harness::Claude, None)]);
    assert!(w.remove_agent(0).is_err());
    // Shells are not agents: with only shells left the sandbox would hold no agent.
    let mut w = workspace(vec![agent(0, Harness::Claude, None), shell(1)]);
    assert!(w.remove_agent(0).is_err());
    assert_eq!(indexes(&w), [0, 1]);
    // A shell goes on its own while an agent stays.
    assert!(w.remove_agent(1).is_ok());
    assert_eq!(indexes(&w), [0]);
}

#[test]
fn an_unknown_agent_is_an_error() {
    let mut w = workspace(vec![
        agent(0, Harness::Claude, None),
        agent(1, Harness::Claude, None),
    ]);
    assert!(w.remove_agent(7).is_err());
}

#[test]
fn the_sandbox_keeps_its_owner_when_the_first_agent_goes() {
    let mut w = workspace(vec![
        agent(0, Harness::Claude, Some("alice@example.com")),
        agent(1, Harness::Claude, Some("bob@example.com")),
    ]);
    w.remove_agent(0).unwrap();
    assert_eq!(w.owner(), Some("alice@example.com"));
    // Started from a device, with no person: it stays nobody's.
    let mut w = workspace(vec![
        agent(0, Harness::Claude, None),
        agent(1, Harness::Claude, Some("bob@example.com")),
    ]);
    w.remove_agent(0).unwrap();
    assert_eq!(w.owner(), None);
}

#[test]
fn a_removed_agents_id_is_never_given_to_a_later_one() {
    let mut w = workspace(vec![
        agent(0, Harness::Claude, None),
        agent(1, Harness::Claude, None),
    ]);
    w.remove_agent(1).unwrap();
    assert_eq!(w.next_agent_index(), 2);
}

#[test]
fn older_records_without_the_new_fields_still_load() {
    let mut v = serde_json::to_value(workspace(vec![agent(
        0,
        Harness::Claude,
        Some("alice@example.com"),
    )]))
    .unwrap();
    let o = v.as_object_mut().unwrap();
    o.remove("owner");
    o.remove("next_agent");
    let w: Workspace = serde_json::from_value(v).unwrap();
    assert_eq!(w.owner(), Some("alice@example.com"));
    assert_eq!(w.next_agent_index(), 1);
}
