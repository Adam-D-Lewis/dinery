//! The model catalogue as a person sees it (docs/design/models.md).

use super::Daemon;
use crate::authz::Principal;
use dine_proto::Response;

impl Daemon {
    /// Every provider and model, with the asker's credentials that fit.
    pub(super) async fn models(&self, p: &Principal) -> anyhow::Result<Response> {
        let mine = self.mine(p).await?;
        let s = self.machine_settings();
        Ok(Response::Models {
            providers: crate::models::catalogue(s.pi_models.as_deref(), &mine),
            default_model: s.pi_default_model,
        })
    }
}

impl Daemon {
    /// `Request::SetModel`: checks the model as a start does, grants its
    /// credential when asked to by name, and restarts the agent on its own
    /// session with the new model.
    pub(super) async fn set_model(
        self: &std::sync::Arc<Self>,
        p: &Principal,
        agent: &dine_proto::AgentId,
        model: &str,
        grant: Option<String>,
    ) -> anyhow::Result<Response> {
        let model = model.trim();
        anyhow::ensure!(!model.is_empty(), "name a model: provider/model");
        let w = self.require(&agent.workspace)?;
        let a = w
            .agents
            .iter()
            .find(|a| a.index == agent.index)
            .ok_or_else(|| anyhow::anyhow!("{} has no agent {agent}", w.id))?;
        let Some(harness) = a.harness.preset_id() else {
            anyhow::bail!("{agent} runs a command line, which takes no model");
        };
        let tune = crate::harness::Tune {
            model: Some(model),
            ..a.tune()
        };
        crate::harness::check(&a.harness, None, &tune)?;
        let mine = self.mine(p).await?;
        let cat = crate::models::catalogue(self.machine_settings().pi_models.as_deref(), &[]);
        let mut needed = None;
        if let Some(provider) = crate::models::find(&cat, model) {
            crate::models::check_harness(provider, harness, model)?;
            needed = crate::models::credential_for(provider, model, &w.policy.credentials, &mine)?;
        }
        if let Some(c) = &needed
            && grant.as_deref() != Some(c.as_str())
        {
            anyhow::bail!(
                "{model} needs credential {c}, which this sandbox does not hold; `dine model set {agent} {model} --grant {c}` grants it (the sandbox restarts to take it)"
            );
        }
        match needed {
            Some(c) => {
                // Saved first, so the restart the grant brings starts it on the
                // new model; put back when the grant is refused.
                let before = a.model.clone();
                self.set_agent_model(agent, Some(model));
                let change = dine_proto::PolicyChange::Grant { credential: c };
                if let Err(e) = self.update_policy_as(p, &agent.workspace, change).await {
                    self.set_agent_model(agent, before.as_deref());
                    return Err(e);
                }
            }
            None => self.relaunch_on_model(agent, model).await?,
        }
        Ok(Response::Ok)
    }

    fn set_agent_model(&self, agent: &dine_proto::AgentId, model: Option<&str>) {
        self.update(&agent.workspace, |w| {
            if let Some(a) = w.agents.iter_mut().find(|a| a.index == agent.index) {
                a.model = model.map(str::to_owned);
            }
        });
    }

    /// The stored credentials `p` may see and use.
    async fn mine(&self, p: &Principal) -> anyhow::Result<Vec<crate::vault::Credential>> {
        let known = self.known_credentials().await?;
        let signer = match p {
            Principal::Owner => self.signer(),
            _ => None,
        };
        let scope = self.scope_of(signer.as_ref().unwrap_or(p));
        Ok(known.into_iter().filter(|c| scope.sees(&c.name)).collect())
    }
}
