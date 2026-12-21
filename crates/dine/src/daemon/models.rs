//! The model catalogue as a person sees it (docs/design/models.md).

use super::Daemon;
use crate::authz::Principal;
use dine_proto::Response;
use dine_proto::models::{ProviderInfo, ProviderSource};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// How long a provider's reachability is trusted, and how long one try takes.
const REACH_FOR: Duration = Duration::from_secs(60);
const REACH_TRY: Duration = Duration::from_secs(3);

/// Why a base URL cannot be reached from this machine (none: it can), by
/// URL, with when it was looked at.
type Reach = Mutex<HashMap<String, (Instant, Option<String>)>>;

fn reach_cache() -> &'static Reach {
    static CACHE: OnceLock<Reach> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// Why this machine (`me`) cannot reach `url`: its name does not resolve
/// here (a host on another network), or nothing answers on its port. None
/// when it can.
async fn unreachable(url: &str, me: &str) -> Option<String> {
    if let Some((at, why)) = reach_cache().lock().unwrap().get(url)
        && at.elapsed() < REACH_FOR
    {
        return why.clone();
    }
    let why = match (crate::models::url_host(url), crate::models::url_port(url)) {
        (Some(host), Some(port)) => {
            let found =
                tokio::time::timeout(REACH_TRY, tokio::net::lookup_host((host.as_str(), port)))
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .and_then(|mut a| a.next());
            match found {
                None => Some(format!("{host} does not resolve on this machine ({me})")),
                Some(addr) => {
                    match tokio::time::timeout(REACH_TRY, tokio::net::TcpStream::connect(addr))
                        .await
                    {
                        Ok(Ok(_)) => None,
                        _ => Some(format!(
                            "nothing answers at {host}:{port} from this machine ({me})"
                        )),
                    }
                }
            }
        }
        _ => Some(format!("{url} is not an http(s) address")),
    };
    reach_cache()
        .lock()
        .unwrap()
        .insert(url.to_owned(), (Instant::now(), why.clone()));
    why
}

impl Daemon {
    /// Every provider and model, with the asker's credentials that fit.
    pub(super) async fn models(&self, p: &Principal) -> anyhow::Result<Response> {
        let mine = self.mine(p).await?;
        let s = self.machine_settings();
        let mut providers = crate::models::catalogue(s.pi_models.as_deref(), &mine);
        for p in &mut providers {
            p.unavailable = self.provider_unreachable(p).await;
        }
        Ok(Response::Models {
            providers,
            default_model: s.pi_default_model,
        })
    }

    /// Why this machine cannot reach `p`. Only the owner's own providers
    /// (a server on their network) are tried; dine's built-in ones are
    /// public services.
    async fn provider_unreachable(&self, p: &ProviderInfo) -> Option<String> {
        match p.source {
            ProviderSource::Builtin => None,
            ProviderSource::Added | ProviderSource::PiModels => {
                unreachable(&p.base_url, &self.name()).await
            }
        }
    }

    /// Refuses `model` when its provider cannot be reached from here, with
    /// why, before anything starts on it.
    pub(super) async fn check_reachable(&self, model: &str) -> anyhow::Result<()> {
        let cat = crate::models::catalogue(self.machine_settings().pi_models.as_deref(), &[]);
        if let Some(p) = crate::models::find(&cat, model)
            && let Some(why) = self.provider_unreachable(p).await
        {
            anyhow::bail!("{model} cannot be used from here: {why}");
        }
        Ok(())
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
        self.check_reachable(model).await?;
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

/// The most of a provider's model list dined reads.
const MAX_LIST_BYTES: usize = 2 * 1024 * 1024;

impl Daemon {
    /// `Request::ProviderSave`: one of the owner's providers, kept in the
    /// fleet's Pi models.json with everything else in it.
    pub(super) async fn provider_save(
        self: &std::sync::Arc<Self>,
        p: &Principal,
        d: dine_proto::models::ProviderDraft,
    ) -> anyhow::Result<Response> {
        crate::models::check_draft(&d).map_err(anyhow::Error::msg)?;
        if let Some(env) = &d.env {
            let mine = self.mine(p).await?;
            crate::models::key_for(env, &d.base_url, &mine).map_err(anyhow::Error::msg)?;
        }
        let mut s = self.machine_settings();
        s.pi_models = Some(
            crate::models::with_provider(s.pi_models.as_deref(), &d).map_err(anyhow::Error::msg)?,
        );
        self.set_machine_settings(s, p).await
    }

    /// `Request::ProviderDelete`.
    pub(super) async fn provider_delete(
        self: &std::sync::Arc<Self>,
        p: &Principal,
        id: &str,
    ) -> anyhow::Result<Response> {
        let mut s = self.machine_settings();
        s.pi_models = crate::models::without_provider(
            s.pi_models.as_deref(),
            id,
            s.pi_default_model.as_deref(),
        )
        .map_err(anyhow::Error::msg)?;
        self.set_machine_settings(s, p).await
    }

    /// `Request::ProviderModels`: `GET {base_url}/models`, with the stored
    /// credential holding `env` only when the base URL is on its hosts.
    pub(super) async fn provider_models(
        &self,
        p: &Principal,
        base_url: &str,
        env: Option<&str>,
    ) -> anyhow::Result<Response> {
        let base = base_url.trim().trim_end_matches('/');
        let ok = (base.starts_with("https://") || base.starts_with("http://"))
            && crate::models::url_host(base).is_some();
        anyhow::ensure!(ok, "{base} is not an http:// or https:// base URL");
        let client = crate::push::http_client()?;
        let mut req = client.get(format!("{base}/models"));
        if let Some(env) = env {
            let mine = self.mine(p).await?;
            let c = crate::models::key_for(env, base, &mine).map_err(anyhow::Error::msg)?;
            let header = c.headers.first().map_or("Authorization", String::as_str);
            req = match header.eq_ignore_ascii_case("authorization") {
                true => req.bearer_auth(&c.value),
                false => req.header(header, &c.value),
            };
        }
        let r = req
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("{base}/models did not answer: {e}"))?;
        anyhow::ensure!(
            r.status().is_success(),
            "{base}/models answered {}",
            r.status()
        );
        anyhow::ensure!(
            r.content_length()
                .is_none_or(|n| n as usize <= MAX_LIST_BYTES),
            "{base}/models sent more than 2 MB"
        );
        let body = r.bytes().await?;
        anyhow::ensure!(
            body.len() <= MAX_LIST_BYTES,
            "{base}/models sent more than 2 MB"
        );
        Ok(Response::ProviderModels {
            models: crate::models::listed_models(&body).map_err(anyhow::Error::msg)?,
        })
    }
}
