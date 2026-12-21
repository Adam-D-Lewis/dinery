//! What an agent inside a sandbox may do with `dine`: the sandboxes it may
//! reach and how deep and wide its tree of children may grow. The requests
//! themselves (`SandboxRequest`) cannot name anything else.

use dine_proto::delegate::{
    Caller, MAX_DEPTH, MAX_LIVE_CHILDREN, MAX_ORCH_LIVE_CHILDREN, OFF, Parent, SandboxRequest,
};
use dine_proto::{SandboxState, WorkspaceId};

/// Whether the sandbox `c` may see and talk to sandbox `id` on machine
/// `here`, whose record names `parent`: itself, or a child it started.
/// Grandchildren belong to the child that started them.
pub fn may_reach(c: &Caller, here: &str, id: &WorkspaceId, parent: Option<&Parent>) -> bool {
    let itself = here == c.machine && *id == c.workspace;
    itself || is_child(c, parent)
}

/// Whether a sandbox whose record names `parent` is a child `c` started.
pub fn is_child(c: &Caller, parent: Option<&Parent>) -> bool {
    parent.is_some_and(|p| p.machine == c.machine && p.agent.workspace == c.workspace)
}

/// Where a new child sits: its depth, and the levels its own agents may start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Child {
    pub depth: u8,
    pub delegate: u8,
}

/// Whether dined answers `req` from the sandbox `c`: starting, listing,
/// reading and prompting agents only when its owner allowed its agents to
/// start agents; notifications and documents always.
pub fn admit(c: &Caller, req: &SandboxRequest) -> Result<(), String> {
    let delegating = match req {
        SandboxRequest::New { .. }
        | SandboxRequest::Models
        | SandboxRequest::SetModel { .. }
        | SandboxRequest::List
        | SandboxRequest::AddAgent { .. }
        | SandboxRequest::Show { .. }
        | SandboxRequest::Send { .. } => true,
        SandboxRequest::Notify { .. }
        | SandboxRequest::ArtifactPublish { .. }
        | SandboxRequest::ArtifactBegin { .. }
        | SandboxRequest::ArtifactPiece { .. }
        | SandboxRequest::ArtifactFinish { .. }
        | SandboxRequest::ArtifactList
        | SandboxRequest::Call { .. }
        | SandboxRequest::CallGet { .. }
        | SandboxRequest::CallList => false,
        SandboxRequest::Say { .. }
        | SandboxRequest::Ask { .. }
        | SandboxRequest::Pause { .. }
        | SandboxRequest::Stop { .. }
        | SandboxRequest::Start { .. }
        | SandboxRequest::StopAgent { .. }
        | SandboxRequest::Interrupt { .. } => {
            return match c.orchestrator {
                true => Ok(()),
                false => Err("only your owner's orchestrator may do that".into()),
            };
        }
    };
    match !delegating || c.delegate > OFF {
        true => Ok(()),
        false => Err(NOT_ALLOWED.into()),
    }
}

const NOT_ALLOWED: &str = "the owner did not allow agents in this sandbox to start other agents; they can turn on \"Allow agents to start other agents\" in its Sandbox settings";

/// The new child of `c`, or why it may not have one. A child may start
/// agents only when its parent was allowed more than one level.
pub fn child_of(c: &Caller, live_children: usize) -> Result<Child, String> {
    if c.delegate == OFF {
        return Err(NOT_ALLOWED.into());
    }
    if c.depth >= MAX_DEPTH {
        return Err(format!(
            "this sandbox is at delegation depth {} and the limit is {MAX_DEPTH}: do the work here instead of starting another agent",
            c.depth
        ));
    }
    let most = match c.orchestrator {
        true => MAX_ORCH_LIVE_CHILDREN,
        false => MAX_LIVE_CHILDREN,
    };
    if live_children >= most {
        return Err(format!(
            "this sandbox already has {live_children} children running and the limit is {most}: wait for one to finish (see dine ls), or ask the owner to remove finished ones"
        ));
    }
    Ok(Child {
        depth: c.depth + 1,
        delegate: c.delegate - 1,
    })
}

/// Whether an owner may allow a sandbox at `depth` to start `level`
/// levels of agents: no further than the depth limit.
pub fn check_level(depth: u8, level: u8) -> Result<(), String> {
    let most = MAX_DEPTH.saturating_sub(depth);
    match level <= most {
        true => Ok(()),
        false => Err(format!(
            "a sandbox at delegation depth {depth} may allow at most {most} levels of agents below it"
        )),
    }
}

/// Whether a child in state `s` counts against its parent's limit.
pub fn is_live(s: SandboxState) -> bool {
    matches!(
        s,
        SandboxState::Creating | SandboxState::Running | SandboxState::Restarting
    )
}

/// `may_reach`, or for an orchestrator, any sandbox of its owner.
pub fn may_reach_as(
    c: &Caller,
    here: &str,
    id: &WorkspaceId,
    parent: Option<&Parent>,
    owner: Option<&str>,
    users: &std::collections::BTreeMap<String, dine_proto::profile::Role>,
) -> bool {
    if may_reach(c, here, id, parent) {
        return true;
    }
    if !c.orchestrator {
        return false;
    }
    // What the person who started it owns: their own, and for an owner-role
    // person also the fleet owner's. Started by a device, it is the fleet
    // owner's: theirs only, never a person's. A viewer changes nothing.
    match &c.owner {
        None => owner.is_none(),
        Some(email) => {
            let viewer = dine_proto::profile::normalize_email(email)
                .ok()
                .and_then(|e| users.get(&e).copied())
                == Some(dine_proto::profile::Role::Viewer);
            !viewer && dine_proto::profile::owns(users, email, owner)
        }
    }
}

/// Whether `c` may type into an agent with status `s`.
pub fn may_send(
    c: &Caller,
    s: dine_proto::AgentStatus,
    harness: &dine_proto::Harness,
) -> Result<(), String> {
    may_run(c, harness)?;
    if c.orchestrator && s == dine_proto::AgentStatus::NeedsInput {
        return Err("that agent waits for input (a permission prompt or a question): what you type could answer it, so ask the owner with dine ask --answer instead".into());
    }
    Ok(())
}

/// Whether `c` may start an agent running `harness`.
/// A command line runs whatever it is given with the sandbox's
/// credentials, so an orchestrator uses agent presets only.
pub fn may_run(c: &Caller, harness: &dine_proto::Harness) -> Result<(), String> {
    match (c.orchestrator, harness) {
        (true, dine_proto::Harness::Command { .. }) => Err(
            "an orchestrator starts and talks to agent presets only (claude, codex, pi, ...), never a command line".into(),
        ),
        _ => Ok(()),
    }
}

/// Whether another machine's word about its sandbox `c` holds, given the
/// fleet's control plane.
/// Orchestrators are started on the control plane only, so a caller that
/// says it is one counts only when that machine says so.
pub fn trusted_from(c: &Caller, control_plane: Option<&str>) -> Result<(), String> {
    match !c.orchestrator || control_plane == Some(c.machine.as_str()) {
        true => Ok(()),
        false => Err("only the control plane speaks for an orchestrator".into()),
    }
}
