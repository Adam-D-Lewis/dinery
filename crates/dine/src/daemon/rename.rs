//! Names an owner gives an agent, and the group its sandbox is listed in
//! (`Request::RenameAgent`, `Request::RenameGroup`). Only the record
//! changes: renaming starts, stops and types into nothing.

use super::Daemon;
use dine_proto::{AgentId, Response, WorkspaceId, given_name};

impl Daemon {
    /// Names agent `agent` `name`, or clears its name when `name` is blank.
    pub(super) fn rename_agent(
        &self,
        agent: &AgentId,
        name: Option<&str>,
    ) -> anyhow::Result<Response> {
        let name = given_name(name).map_err(anyhow::Error::msg)?;
        let w = self.require(&agent.workspace)?;
        anyhow::ensure!(
            w.agents.iter().any(|a| a.index == agent.index),
            "no agent {agent}"
        );
        self.update(&agent.workspace, |w| {
            if let Some(a) = w.agents.iter_mut().find(|a| a.index == agent.index) {
                a.name = name;
            }
        });
        Ok(Response::Ok)
    }

    /// Names the group sandbox `workspace` is listed in `name`, or clears
    /// it when `name` is blank. Its project folders keep their names.
    pub(super) fn rename_group(
        &self,
        workspace: &WorkspaceId,
        name: Option<&str>,
    ) -> anyhow::Result<Response> {
        let name = given_name(name).map_err(anyhow::Error::msg)?;
        self.update(workspace, |w| w.group = name)
            .ok_or_else(|| anyhow::anyhow!("no workspace {workspace}"))?;
        Ok(Response::Ok)
    }
}
