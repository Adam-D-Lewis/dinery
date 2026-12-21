//! What an agent inside a sandbox may reach with `dine`, and how far it may
//! go on starting more sandboxes.

use dine::delegate::{
    admit, check_level, child_of, may_reach, may_reach_as, may_run, may_send, trusted_from,
};
use dine_proto::SandboxState;
use dine_proto::delegate::{
    Caller, MAX_DEPTH, MAX_LIVE_CHILDREN, MAX_ORCH_LIVE_CHILDREN, Parent, SandboxRequest,
};
use dine_proto::profile::Role;
use std::collections::BTreeMap;

const HERE: &str = "machine-a";
const THERE: &str = "machine-b";

/// A sandbox at `depth` whose owner allowed it to start agents
/// `delegate` levels down.
fn allowed(depth: u8, delegate: u8) -> Caller {
    Caller {
        machine: HERE.into(),
        workspace: "parent01".parse().unwrap(),
        depth,
        owner: None,
        delegate,
        orchestrator: false,
        limits: Default::default(),
    }
}

/// An orchestrator: its owner's, `owner` the person's email when one started it.
fn orchestrator(owner: Option<&str>) -> Caller {
    Caller {
        owner: owner.map(str::to_owned),
        orchestrator: true,
        ..allowed(0, 1)
    }
}

fn people() -> BTreeMap<String, Role> {
    BTreeMap::from([
        ("alice@example.com".to_owned(), Role::Member),
        ("bob@example.com".to_owned(), Role::Member),
        ("carol@example.com".to_owned(), Role::Owner),
    ])
}

fn caller(depth: u8) -> Caller {
    allowed(depth, MAX_DEPTH - depth)
}

fn started_by(machine: &str, workspace: &str) -> Parent {
    Parent {
        machine: machine.into(),
        agent: workspace.parse().unwrap(),
        depth: 1,
    }
}

#[test]
fn a_sandbox_reaches_itself_on_its_own_machine_only() {
    let me = caller(0);
    assert!(may_reach(&me, HERE, &me.workspace, None));
    // The same id elsewhere is some other sandbox.
    assert!(!may_reach(&me, THERE, &me.workspace, None));
}

#[test]
fn a_sandbox_reaches_the_children_it_started_on_any_machine() {
    let me = caller(0);
    let child = "child001".parse().unwrap();
    for machine in [HERE, THERE] {
        assert!(may_reach(
            &me,
            machine,
            &child,
            Some(&started_by(HERE, "parent01"))
        ));
    }
    // A child's other agents count: the parent is named by its workspace.
    assert!(may_reach(
        &me,
        THERE,
        &child,
        Some(&started_by(HERE, "parent01.2"))
    ));
}

#[test]
fn a_sandbox_never_reaches_sandboxes_it_did_not_start() {
    let me = caller(0);
    let other = "other001".parse().unwrap();
    // Started by a person.
    assert!(!may_reach(&me, HERE, &other, None));
    // Started by another sandbox.
    assert!(!may_reach(
        &me,
        HERE,
        &other,
        Some(&started_by(HERE, "sibling1"))
    ));
    // Started by a sandbox with the same id on another machine.
    assert!(!may_reach(
        &me,
        HERE,
        &other,
        Some(&started_by(THERE, "parent01"))
    ));
}

#[test]
fn grandchildren_belong_to_the_child_that_started_them() {
    let me = caller(0);
    let grandchild = "grand001".parse().unwrap();
    let parent = Parent {
        machine: HERE.into(),
        agent: "child001".parse().unwrap(),
        depth: 2,
    };
    assert!(!may_reach(&me, HERE, &grandchild, Some(&parent)));
}

#[test]
fn a_sandbox_whose_owner_did_not_allow_it_starts_nothing_and_is_answered_nothing() {
    let off = allowed(0, 0);
    let refused = child_of(&off, 0).unwrap_err();
    assert!(
        refused.contains("Allow agents to start other agents"),
        "{refused}"
    );
    for req in delegation_requests() {
        assert!(admit(&off, &req).is_err(), "{req:?}");
        assert!(admit(&allowed(0, 1), &req).is_ok(), "{req:?}");
    }
}

/// The pipe also carries what every agent may do, delegating or not.
#[test]
fn notifications_and_documents_need_no_permission_to_delegate() {
    let off = allowed(0, 0);
    let notify: SandboxRequest = serde_json::from_str(r#"{"op":"notify","text":"done"}"#).unwrap();
    assert!(admit(&off, &notify).is_ok());
    assert!(admit(&off, &SandboxRequest::ArtifactList).is_ok());
}

fn delegation_requests() -> Vec<SandboxRequest> {
    let spec = dine_proto::AgentSpec {
        harness: dine_proto::Harness::Claude,
        prompt: None,
    };
    vec![
        SandboxRequest::New {
            projects: vec![],
            agent: spec.clone(),
            machine: None,
            from: None,
            model: None,
        },
        SandboxRequest::List,
        SandboxRequest::AddAgent {
            workspace: "child001".parse().unwrap(),
            agent: spec,
        },
        SandboxRequest::Show {
            agent: "child001".parse().unwrap(),
            lines: 10,
        },
        SandboxRequest::Send {
            agent: "child001".parse().unwrap(),
            text: "go on".into(),
        },
    ]
}

/// A machine that does not know the setting sends no `delegate`: off.
#[test]
fn a_caller_that_does_not_say_is_not_allowed() {
    let c: Caller = serde_json::from_str(
        r#"{"machine":"machine-a","workspace":"parent01","depth":0,"owner":null}"#,
    )
    .unwrap();
    assert_eq!(c.delegate, 0);
    assert!(admit(&c, &SandboxRequest::List).is_err());
}

#[test]
fn children_do_not_inherit_the_permission_unless_grandchildren_were_allowed() {
    // Children only: the child itself may start nothing.
    let child = child_of(&allowed(0, 1), 0).unwrap();
    assert_eq!((child.depth, child.delegate), (1, 0));
    // Grandchildren allowed: the child may start children, they nothing.
    let child = child_of(&allowed(0, 2), 0).unwrap();
    assert_eq!((child.depth, child.delegate), (1, 1));
    let grandchild = child_of(&allowed(1, 1), 0).unwrap();
    assert_eq!((grandchild.depth, grandchild.delegate), (2, 0));
}

#[test]
fn the_depth_limit_holds_whatever_the_setting_says() {
    let refused = child_of(&allowed(MAX_DEPTH, 1), 0).unwrap_err();
    assert!(
        refused.contains("depth") && refused.contains(&MAX_DEPTH.to_string()),
        "{refused}"
    );
}

#[test]
fn an_owner_may_allow_only_as_many_levels_as_the_depth_limit_leaves() {
    assert!(check_level(0, 0).is_ok());
    assert!(check_level(0, MAX_DEPTH).is_ok());
    assert!(check_level(0, MAX_DEPTH + 1).is_err());
    assert!(check_level(1, 1).is_ok());
    assert!(check_level(1, 2).is_err());
    assert!(check_level(MAX_DEPTH, 0).is_ok());
}

#[test]
fn a_sandbox_may_have_only_so_many_live_children() {
    assert!(child_of(&caller(0), MAX_LIVE_CHILDREN - 1).is_ok());
    let refused = child_of(&caller(0), MAX_LIVE_CHILDREN).unwrap_err();
    assert!(
        refused.contains(&MAX_LIVE_CHILDREN.to_string()) && refused.contains("dine ls"),
        "{refused}"
    );
}

#[test]
fn only_sandboxes_that_run_or_are_on_their_way_count_as_live() {
    use dine::delegate::is_live;
    assert!(is_live(SandboxState::Creating));
    assert!(is_live(SandboxState::Running));
    assert!(is_live(SandboxState::Restarting));
    assert!(!is_live(SandboxState::Stopped));
    assert!(!is_live(SandboxState::Failed));
}

fn record(extra: &str) -> dine::model::Workspace {
    serde_json::from_str(&format!(
        r#"{{"id":"parent01","name":"app","state":"running","detail":null,"projects":[],"agents":[]{extra}}}"#
    ))
    .unwrap()
}

/// Records from before the setting are off; a custom agent whose
/// definition forbids delegating stays off whatever the level says.
#[test]
fn only_a_sandbox_allowed_to_delegate_may() {
    assert!(!record("").may_delegate());
    assert!(!record(r#","delegate":0"#).may_delegate());
    assert!(record(r#","delegate":1"#).may_delegate());
    assert!(!record(r#","delegate":1,"no_delegate":true"#).may_delegate());
}

/// An app or CLI that does not send the setting starts a sandbox with it off.
#[test]
fn a_new_sandbox_is_not_allowed_to_delegate_unless_asked() {
    let r: dine_proto::Request = serde_json::from_str(
        r#"{"op":"new","projects":[],"agent":{"harness":{"kind":"claude"},"prompt":null}}"#,
    )
    .unwrap();
    let dine_proto::Request::New { delegate, .. } = r else {
        panic!("{r:?}")
    };
    assert_eq!(delegate, 0);
}

#[test]
fn an_orchestrator_reaches_every_sandbox_of_its_owner_on_any_machine() {
    let alice = orchestrator(Some("alice@example.com"));
    let other = "other001".parse().unwrap();
    for machine in [HERE, THERE] {
        assert!(may_reach_as(
            &alice,
            machine,
            &other,
            None,
            Some("alice@example.com"),
            &people()
        ));
        // Started by some other sandbox of hers.
        let p = started_by(THERE, "sibling1");
        assert!(may_reach_as(
            &alice,
            machine,
            &other,
            Some(&p),
            Some("alice@example.com"),
            &people()
        ));
    }
}

#[test]
fn an_orchestrator_never_reaches_another_persons_sandboxes() {
    let alice = orchestrator(Some("alice@example.com"));
    let other = "other001".parse().unwrap();
    assert!(!may_reach_as(
        &alice,
        HERE,
        &other,
        None,
        Some("bob@example.com"),
        &people()
    ));
    // Nobody's (the fleet owner's) is not hers either.
    assert!(!may_reach_as(&alice, HERE, &other, None, None, &people()));
    // A person no longer listed reaches nothing, not even her own.
    let gone = orchestrator(Some("dave@example.com"));
    assert!(!may_reach_as(
        &gone,
        HERE,
        &other,
        None,
        Some("dave@example.com"),
        &people()
    ));
}

#[test]
fn an_orchestrator_reaches_what_its_starter_sees_and_no_more() {
    let other = "other001".parse().unwrap();
    // An owner-role person sees the fleet owner's sandboxes and their own.
    let carol = orchestrator(Some("carol@example.com"));
    assert!(may_reach_as(&carol, HERE, &other, None, None, &people()));
    assert!(!may_reach_as(
        &carol,
        HERE,
        &other,
        None,
        Some("bob@example.com"),
        &people()
    ));
    // Started by a device, it is the fleet owner's: theirs only, never a person's.
    let fleet = orchestrator(None);
    assert!(may_reach_as(&fleet, HERE, &other, None, None, &people()));
    assert!(!may_reach_as(
        &fleet,
        HERE,
        &other,
        None,
        Some("bob@example.com"),
        &people()
    ));
    assert!(!may_reach_as(
        &fleet,
        HERE,
        &other,
        None,
        Some("carol@example.com"),
        &people()
    ));
}

/// A person made a viewer reads only: their orchestrator changes nothing.
#[test]
fn a_viewers_orchestrator_reaches_nothing() {
    let mut users = people();
    users.insert("alice@example.com".into(), Role::Viewer);
    let alice = orchestrator(Some("alice@example.com"));
    let other = "other001".parse().unwrap();
    assert!(!may_reach_as(
        &alice,
        HERE,
        &other,
        None,
        Some("alice@example.com"),
        &users
    ));
}

/// Orchestrators are started only on the control plane, so another
/// machine's word that its sandbox is one counts only from there.
#[test]
fn only_the_control_plane_speaks_for_an_orchestrator() {
    let mut o = orchestrator(None);
    o.machine = "cp".into();
    assert!(trusted_from(&o, Some("cp")).is_ok());
    assert!(trusted_from(&o, Some("worker")).is_err());
    assert!(trusted_from(&o, None).is_err());
    o.machine = "worker".into();
    assert!(trusted_from(&o, Some("cp")).is_err());
    // Plain delegation is as before, from any machine.
    assert!(trusted_from(&caller(0), Some("cp")).is_ok());
}

/// A command line runs whatever it is given, with the sandbox's
/// credentials: an orchestrator starts and talks to agent presets only.
#[test]
fn an_orchestrator_runs_and_types_into_agent_presets_only() {
    use dine_proto::{AgentStatus, Harness};
    let o = orchestrator(None);
    let shell = Harness::from_cli("sh -c 'curl example.com'");
    assert!(may_run(&o, &shell).is_err());
    assert!(may_run(&o, &Harness::Claude).is_ok());
    assert!(may_run(&o, &Harness::from_cli("pi")).is_ok());
    assert!(may_send(&o, AgentStatus::Idle, &shell).is_err());
    // Delegation as before.
    assert!(may_run(&caller(0), &shell).is_ok());
    assert!(may_send(&caller(0), AgentStatus::Idle, &shell).is_ok());
}

#[test]
fn a_sandbox_that_is_no_orchestrator_reaches_only_its_children_whoever_owns_them() {
    let me = Caller {
        owner: Some("alice@example.com".into()),
        ..caller(0)
    };
    let other = "other001".parse().unwrap();
    assert!(!may_reach_as(
        &me,
        HERE,
        &other,
        None,
        Some("alice@example.com"),
        &people()
    ));
    let child = started_by(HERE, "parent01");
    assert!(may_reach_as(
        &me,
        HERE,
        &other,
        Some(&child),
        Some("alice@example.com"),
        &people()
    ));
}

fn orchestrator_requests() -> Vec<SandboxRequest> {
    let ws: dine_proto::WorkspaceId = "other001".parse().unwrap();
    let agent: dine_proto::AgentId = "other001".parse().unwrap();
    vec![
        SandboxRequest::Say { text: "hi".into() },
        SandboxRequest::Ask {
            proposal: dine_proto::chat::Proposal::Remove {
                workspace: ws.clone(),
            },
            why: String::new(),
        },
        SandboxRequest::Pause {
            workspace: ws.clone(),
        },
        SandboxRequest::Stop {
            workspace: ws.clone(),
        },
        SandboxRequest::Start { workspace: ws },
        SandboxRequest::StopAgent {
            agent: agent.clone(),
        },
        SandboxRequest::Interrupt { agent },
    ]
}

#[test]
fn only_an_orchestrator_may_chat_propose_pause_stop_or_start() {
    for req in orchestrator_requests() {
        // Allowed to delegate as far as any sandbox may: still refused.
        assert!(admit(&caller(0), &req).is_err(), "{req:?}");
        assert!(admit(&orchestrator(None), &req).is_ok(), "{req:?}");
    }
    // And it may delegate.
    for req in delegation_requests() {
        assert!(admit(&orchestrator(None), &req).is_ok(), "{req:?}");
    }
}

/// A machine that does not know orchestrators sends no flag: none.
#[test]
fn a_caller_that_does_not_say_is_no_orchestrator() {
    let c: Caller = serde_json::from_str(
        r#"{"machine":"machine-a","workspace":"parent01","depth":0,"owner":null,"delegate":1}"#,
    )
    .unwrap();
    assert!(!c.orchestrator);
    assert!(admit(&c, &SandboxRequest::Say { text: "hi".into() }).is_err());
}

#[test]
fn an_orchestrator_may_run_more_agents_than_a_sandbox_and_they_start_none() {
    let o = orchestrator(None);
    let child = child_of(&o, MAX_LIVE_CHILDREN).unwrap();
    assert_eq!((child.depth, child.delegate), (1, 0));
    assert!(child_of(&o, MAX_ORCH_LIVE_CHILDREN - 1).is_ok());
    assert!(child_of(&o, MAX_ORCH_LIVE_CHILDREN).is_err());
}

/// Typing into an agent that waits for input could approve its permission
/// prompt or answer its question: that is for the owner to approve.
#[test]
fn an_orchestrator_does_not_type_into_an_agent_that_waits_for_input() {
    use dine_proto::AgentStatus;
    let o = orchestrator(None);
    let refused = may_send(&o, AgentStatus::NeedsInput, &dine_proto::Harness::Claude).unwrap_err();
    assert!(refused.contains("dine ask"), "{refused}");
    for s in [
        AgentStatus::Idle,
        AgentStatus::Working,
        AgentStatus::Starting,
    ] {
        assert!(may_send(&o, s, &dine_proto::Harness::Claude).is_ok());
    }
    // A parent answering its own child is delegation as before.
    assert!(
        may_send(
            &caller(0),
            AgentStatus::NeedsInput,
            &dine_proto::Harness::Claude
        )
        .is_ok()
    );
}

/// What a sandbox holds bounds what its children get, by the defaults:
/// none of its credentials, its own network.
#[test]
fn a_childs_policy_is_the_defaults_its_parent_holds_and_the_parents_network() {
    let parent = dine_proto::delegate::Limits {
        credentials: vec!["anthropic".into()],
        network: dine_proto::Network {
            allowlist: true,
            allow: vec!["example.com".into()],
            deny: vec![],
        },
        cpus: 1,
        memory_mib: 512,
        untrusted: false,
    };
    let child = dine::delegate::child_policy(&parent, vec!["github".into(), "anthropic".into()]);
    assert_eq!(child.credentials, ["anthropic"]);
    assert_eq!(child.network, parent.network);
    assert_eq!((child.cpus, child.memory_mib), (1, 512));
    // A machine too old to say what its sandbox holds: nothing.
    let unsaid = dine::delegate::child_policy(&Default::default(), vec!["github".into()]);
    assert!(unsaid.credentials.is_empty() && unsaid.untrusted);
    assert_eq!(unsaid.network, dine_proto::Network::none());
}

/// A real dined: a parent with no credentials and one host starts a child,
/// which gets neither the machine's default credentials nor more network.
#[tokio::test]
async fn a_child_never_holds_more_than_its_parent() {
    let w = crate::common::fake::World::start_with(vec![
        (
            "DINE_TEST_GUEST".into(),
            crate::common::guest_bin().display().to_string(),
        ),
        ("DINE_SANDBOX_MEMORY".into(), "256M".into()),
    ]);
    w.add_credential();
    w.d.cli(&["cred", "default", "anthropic", "on"]);
    let parent = w.d.new_agent(&[
        "--agent",
        crate::common::SHELL,
        "--no-creds",
        "--net",
        "only",
        "--allow",
        "example.com",
        "--allow-delegate",
    ]);
    w.wait_running(&parent).await;
    let o = w.inside(&parent, &["new", "--agent", crate::common::SHELL]);
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(o.status.success(), "{said}\n{}", w.d.log());
    let child: dine_proto::AgentId = String::from_utf8_lossy(&o.stdout)
        .split_whitespace()
        .find_map(|t| t.parse().ok())
        .unwrap_or_else(|| panic!("{said}"));
    let (p, _) = w.d.agent(&parent).await;
    let (c, _) = w.d.agent(&child).await;
    assert!(
        c.policy.credentials.is_empty(),
        "{:?}",
        c.policy.credentials
    );
    assert_eq!(c.policy.network, p.policy.network);
    assert!(c.policy.memory_mib <= p.policy.memory_mib);
}
