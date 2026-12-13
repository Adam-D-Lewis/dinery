//! Connect Google Cloud in one consent, on the control plane, with no key
//! made or kept at Google:
//!
//! 1. Connect: the owner picks the project and what agents may do (every
//!    role is listed before Google is opened). dined makes this
//!    connection's signing key and answers with Google's consent page,
//!    asking only cloud-platform, once, through the owner's Google OAuth
//!    client.
//! 2. Google sends the browser back with a code. dined exchanges it for
//!    an hour's access token, kept sealed only while it works so a restart
//!    can still revoke it, and makes the project's pool, provider, service
//!    accounts and role bindings with it (`crate::gcp_setup`), then
//!    revokes it.
//! 3. dined asks Google for a token the keyless way (again for a while, as
//!    IAM takes minutes to apply a new binding) and keeps the account.
//!
//! From then on the account mints like any GCP account, through
//! `crate::gcp::federated_mint`. Removing it drops dine's signing key, so
//! the pool trusts nothing dine still holds; what was made stays in the
//! project, listed with the commands that remove it.

use super::{Daemon, now};
use crate::authz::Principal;
use crate::gcp_setup::{Made, Plan};
use crate::oidc_issuer::SigningKey;
use crate::vault::{CloudState, Credential, Minted};
use dine_proto::Response;
use dine_proto::cloud::CloudSpec;
use sha2::Digest;
use std::sync::Arc;

/// Connections begun, sealed among the control plane's secrets: each
/// holds its signing key from the start.
const PENDING: &str = "gcp-connect-pending";
/// The most kept at once; the oldest finished one goes first, and a
/// connection still waiting or working is never dropped.
const MAX_PENDING: usize = 8;
/// How long a finished one is kept for its card to say how it went.
const KEEP_SECS: u64 = 2 * 3600;
/// How long Google may refuse the new binding before the connection fails:
/// Google documents IAM changes taking up to 7 minutes.
const VERIFY_SECS: u64 = 8 * 60;
const CLOUD_PLATFORM: &str = "https://www.googleapis.com/auth/cloud-platform";

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Pending {
    id: String,
    /// This connection's signing key (`SigningKey::to_value`), until it is
    /// in the vault or the connection failed: then it is dropped here.
    key: String,
    /// Who began it: a hash, as only they may follow it.
    #[serde(default)]
    by: String,
    /// Google's one-time token while the project is set up, so a restart
    /// can still revoke it; dropped as soon as it is revoked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    token: Option<String>,
    plan: Plan,
    prefix: String,
    #[serde(default)]
    tags: Vec<String>,
    started: u64,
    /// `consent`, `working`, `connected` or `failed`.
    state: String,
    #[serde(default)]
    made: Made,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    credential: Option<String>,
}

/// Who `p` is, as kept with a connection.
fn whose(p: &Principal) -> String {
    data_encoding::HEXLOWER.encode(&sha2::Sha256::digest(format!("{p:?}").as_bytes()))
}

/// Whether `x` is old enough to drop: a consent not given in time, a
/// finished one after a while, and a setup that never ended (its task
/// died) long after any could have.
fn stale(x: &Pending, now: u64) -> bool {
    match x.state.as_str() {
        "consent" => now >= x.started + crate::connect::FLOW_SECS,
        "working" => now >= x.started + 4 * KEEP_SECS,
        _ => now >= x.started + KEEP_SECS,
    }
}

fn random_hex(bytes: usize) -> anyhow::Result<String> {
    let mut b = vec![0u8; bytes];
    getrandom::fill(&mut b).map_err(|e| anyhow::anyhow!("no randomness: {e}"))?;
    Ok(data_encoding::HEXLOWER.encode(&b))
}

/// The commands that remove what `x` made, once dine can no longer.
fn cleanup(x: &Pending) -> Vec<String> {
    match &x.made.federation {
        Some(f) => crate::gcp_setup::cleanup_commands(&x.plan.project_id, f, &x.plan.email()),
        None => Vec::new(),
    }
}

impl Daemon {
    fn gcp_db(&self) -> anyhow::Result<&Arc<crate::state::Db>> {
        self.db
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("cloud accounts are kept on the fleet's control plane"))
    }

    fn gcp_pending(&self) -> anyhow::Result<Vec<Pending>> {
        Ok(self
            .gcp_db()?
            .secret_get(PENDING)?
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default())
    }

    /// Changes connection `id` in the sealed list, one change at a time.
    /// A connection that ended keeps no key and no token, and old ones go.
    fn gcp_update(&self, id: &str, f: impl FnOnce(&mut Pending)) -> anyhow::Result<()> {
        let _turn = self.connecting.lock().unwrap();
        let mut list = self.gcp_pending()?;
        if let Some(x) = list.iter_mut().find(|x| x.id == id) {
            f(x);
        }
        for x in list
            .iter_mut()
            .filter(|x| matches!(x.state.as_str(), "connected" | "failed"))
        {
            x.key.clear();
        }
        list.retain(|x| !stale(x, now()));
        self.gcp_db()?
            .secret_put(PENDING, &serde_json::to_string(&list)?)?;
        Ok(())
    }

    /// `Request::GcpConnectBegin`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn gcp_connect_begin(
        &self,
        project_id: &str,
        preset: Option<&str>,
        roles: &[String],
        client: Option<&str>,
        redirect_uri: &str,
        tags: &[String],
        p: &Principal,
    ) -> anyhow::Result<Response> {
        let db = self.gcp_db()?;
        let short = random_hex(3)?;
        let plan = Plan::new(project_id, preset, roles, &short).map_err(anyhow::Error::msg)?;
        let tags = dine_proto::cred_tags(tags).map_err(anyhow::Error::msg)?;
        let google = dine_proto::connectors::provider("google")
            .ok_or_else(|| anyhow::anyhow!("this dine has no Google connector"))?;
        let c = self.connector_clients.get("google", client).ok_or_else(|| {
            anyhow::anyhow!(
                "Connect Google Cloud signs in once through your Google OAuth client: add one under Settings > Connectors > Google first"
            )
        })?;
        if c.redirect_uri != redirect_uri {
            anyhow::bail!(
                "this app's address ({redirect_uri}) is not the redirect URI set for the Google client ({}); set the client again from this address",
                c.redirect_uri
            );
        }
        let key = SigningKey::generate().map_err(anyhow::Error::msg)?;
        let id = random_hex(12)?;
        let e = crate::gcp::Endpoints::from_env();
        let url = self.connector.begin_once(
            crate::connect::OnceBegin {
                auth_url: &google.auth_url,
                token_url: &e.oauth_token,
                revoke_url: Some(&e.revoke),
                client: &c,
                scopes: vec![CLOUD_PLATFORM.into()],
                // Asked every time, and no refresh token: the token lives an hour.
                params: vec![("prompt", "consent"), ("access_type", "online")],
                by: p.clone(),
                purpose: id.clone(),
            },
            now(),
        )?;
        let prefix = self
            .scope_of(p)
            .stored_name("")
            .map_err(anyhow::Error::msg)?;
        let _turn = self.connecting.lock().unwrap();
        let mut list = self.gcp_pending()?;
        list.retain(|x| !stale(x, now()));
        while list.len() >= MAX_PENDING {
            let Some(i) = list
                .iter()
                .position(|x| !matches!(x.state.as_str(), "consent" | "working"))
            else {
                anyhow::bail!(
                    "{MAX_PENDING} Google Cloud connections are under way; finish one first"
                );
            };
            list.remove(i);
        }
        list.push(Pending {
            id: id.clone(),
            key: key.to_value(),
            by: whose(p),
            token: None,
            plan,
            prefix,
            tags,
            started: now(),
            state: "consent".into(),
            made: Made::default(),
            message: None,
            credential: None,
        });
        db.secret_put(PENDING, &serde_json::to_string(&list)?)?;
        tracing::info!(id = %id, project = %project_id, "gcp connect begin");
        Ok(Response::GcpConnectStart { id, url })
    }

    /// `Request::GcpConnectStatus`.
    pub(super) fn gcp_connect_status(&self, id: &str, p: &Principal) -> anyhow::Result<Response> {
        let x = self
            .gcp_pending()?
            .into_iter()
            .find(|x| x.id == id && x.by == whose(p))
            .ok_or_else(|| anyhow::anyhow!("no Connect Google Cloud {id}: start again"))?;
        let scope = self.scope_of(p);
        let credential = match &x.credential {
            Some(name) => self
                .vault
                .list()?
                .into_iter()
                .find(|c| &c.name == name)
                .map(|c| Box::new(self.cred_info(c, &scope))),
            None => None,
        };
        let expired = x.state == "consent" && now() >= x.started + crate::connect::FLOW_SECS;
        let (state, message) = match expired {
            true => (
                "failed".to_owned(),
                Some("Google's consent was not given within 10 minutes; start again".to_owned()),
            ),
            false => (x.state.clone(), x.message.clone()),
        };
        let cleanup = match state.as_str() {
            "failed" => cleanup(&x),
            _ => Vec::new(),
        };
        Ok(Response::CloudConnectState {
            state,
            message,
            steps: x.made.steps.clone(),
            cleanup,
            credential,
        })
    }

    /// On the control plane at startup: a setup a restart cut short
    /// cannot go on. It is marked failed with what it made, and Google's
    /// one-time token, kept sealed while it worked, is revoked.
    pub(super) fn gcp_connect_resume(self: &Arc<Self>) {
        if self.db.is_none() {
            return;
        }
        let cut: Vec<Pending> = match self.gcp_pending() {
            Ok(l) => l.into_iter().filter(|x| x.state == "working").collect(),
            Err(e) => return tracing::error!("reading Connect Google Cloud: {e:#}"),
        };
        for x in cut {
            let r = self.gcp_update(&x.id, |p| {
                p.state = "failed".into();
                p.message = Some(
                    "dine restarted while setting up the project: remove what was made, then connect again"
                        .into(),
                );
                p.token = None;
            });
            if let Err(e) = r {
                tracing::error!("recording how Connect Google Cloud went: {e:#}");
            }
            if let Some(t) = x.token {
                let d = self.clone();
                tokio::spawn(async move {
                    let e = crate::gcp::Endpoints::from_env();
                    if !crate::gcp_setup::revoke(&d.oauth_http, &e, &t).await {
                        tracing::warn!(
                            "Google did not confirm revoking a one-time token after a restart"
                        );
                    }
                });
            }
        }
    }

    /// The owner said no on Google's consent screen.
    pub(super) fn gcp_connect_refused(&self, id: &str, error: &str) {
        let r = self.gcp_update(id, |x| {
            x.state = "failed".into();
            x.message = Some(format!(
                "Google's consent was not given ({error}); nothing was made"
            ));
        });
        if let Err(e) = r {
            tracing::error!("recording how Connect Google Cloud went: {e:#}");
        }
    }

    /// Google's code was exchanged for the owner's one-time token: sets
    /// the project up in the background.
    pub(super) fn gcp_connect_run(
        self: &Arc<Self>,
        id: &str,
        token: anyhow::Result<crate::connect::OnceToken>,
    ) -> anyhow::Result<Response> {
        let token = match token {
            Ok(t) => t.access_token,
            Err(e) => {
                let why = format!("{e:#}");
                self.gcp_update(id, |x| {
                    x.state = "failed".into();
                    x.message = Some(format!("{why}; nothing was made"));
                })?;
                anyhow::bail!(why);
            }
        };
        let started = self.gcp_pending().and_then(|l| {
            let x = l
                .into_iter()
                .find(|x| x.id == id && x.state == "consent")
                .ok_or_else(|| {
                    anyhow::anyhow!("this Connect Google Cloud was finished already; start again")
                })?;
            self.gcp_update(id, |p| {
                p.state = "working".into();
                p.token = Some(token.clone());
            })?;
            Ok(x)
        });
        let x = match started {
            Ok(x) => x,
            Err(e) => {
                // Whatever went wrong, Google's token is not left alive.
                let d = self.clone();
                tokio::spawn(async move {
                    crate::gcp_setup::revoke(
                        &d.oauth_http,
                        &crate::gcp::Endpoints::from_env(),
                        &token,
                    )
                    .await
                });
                return Err(e);
            }
        };
        let d = self.clone();
        tokio::spawn(async move { d.gcp_setup(x, token).await });
        Ok(Response::CloudConnecting { id: id.to_owned() })
    }

    async fn gcp_setup(self: Arc<Self>, x: Pending, token: String) {
        let id = x.id.clone();
        let outcome = self.gcp_make(&x, &token).await;
        let (state, message, credential) = match outcome {
            Ok(name) => ("connected", None, Some(name)),
            Err(e) => {
                tracing::warn!(id = %id, "gcp connect failed: {e:#}");
                ("failed", Some(format!("{e:#}")), None)
            }
        };
        let r = self.gcp_update(&id, |p| {
            p.state = state.into();
            p.message = message;
            p.credential = credential;
        });
        if let Err(e) = r {
            tracing::error!("recording how Connect Google Cloud went: {e:#}");
        }
    }

    /// Makes the project's side with the owner's token, always revokes the
    /// token, then checks dine gets in with no key, and keeps the account.
    async fn gcp_make(self: &Arc<Self>, x: &Pending, token: &str) -> anyhow::Result<String> {
        let e = crate::gcp::Endpoints::from_env();
        let key = SigningKey::from_value(&x.key);
        let g = crate::gcp_setup::Google {
            http: &self.oauth_http,
            e: &e,
            token,
            project_id: &x.plan.project_id,
            patience: std::time::Duration::from_secs(180),
        };
        let d = self.clone();
        let id = x.id.clone();
        let progress = move |m: &Made| {
            let m = m.clone();
            if let Err(e) = d.gcp_update(&id, |p| p.made = m) {
                tracing::error!("recording Connect Google Cloud's progress: {e:#}");
            }
        };
        let (mut made, r) = match &key {
            Ok(k) => crate::gcp_setup::run(&g, &x.plan, &k.jwks(), &progress).await,
            Err(why) => (Made::default(), Err(why.clone())),
        };
        // Revoked whatever happened, and no longer kept.
        let revoked = crate::gcp_setup::revoke(&self.oauth_http, &e, token).await;
        made.steps.push(match revoked {
            true => "Revoked the one-time Google token".into(),
            false => "Google did not confirm revoking the one-time token; it ends within the hour by itself".into(),
        });
        let m = made.clone();
        if let Err(err) = self.gcp_update(&x.id, |p| {
            p.made = m;
            p.token = None;
        }) {
            tracing::error!("recording Connect Google Cloud's progress: {err:#}");
        }
        r.map_err(anyhow::Error::msg)?;
        let key = key.map_err(anyhow::Error::msg)?;
        let f = made
            .federation
            .clone()
            .ok_or_else(|| anyhow::anyhow!("the pool was not made"))?;
        let spec = CloudSpec::Gcp {
            project_id: x.plan.project_id.clone(),
            client_email: x.plan.email(),
            scopes: Vec::new(),
            federation: Some(f.clone()),
        };
        if let Some(why) = spec.problem() {
            anyhow::bail!(why);
        }
        let limit = std::env::var("DINE_GCP_VERIFY_SECS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(VERIFY_SECS);
        let until = now() + limit;
        let fresh = loop {
            match crate::gcp::federated_mint(
                &self.oauth_http,
                &e,
                &f,
                &key,
                &x.plan.email(),
                &[CLOUD_PLATFORM.into()],
                now(),
            )
            .await
            {
                Ok(t) => break t,
                Err(err) if now() >= until => anyhow::bail!(
                    "{err}. Google still refused dine {limit} seconds after the project was set up"
                ),
                Err(_) => tokio::time::sleep(std::time::Duration::from_secs(5.min(limit))).await,
            }
        };
        made.steps
            .push("Checked that dine gets a token with no key".into());
        progress(&made);
        let minted = Minted {
            key: "gcp".into(),
            token: fresh.access_token,
            expires: fresh.expires,
            hosts: vec!["*.googleapis.com".into()],
        };
        let _turn = self.connecting.lock().unwrap();
        let taken = self.vault.list()?;
        let base = format!("{}gcp-{}", x.prefix, x.plan.project_id);
        let name = match taken.iter().any(|c| c.name == base) {
            false => base,
            true => format!("{base}-{}", x.plan.short),
        };
        self.vault.add(Credential {
            name: name.clone(),
            env: crate::vault::cloud_env(&spec).into(),
            value: key.to_value(),
            grant_by_default: Some(false),
            cloud: Some(spec),
            stored: Some(now()),
            tags: x.tags.clone(),
            cloud_state: Some(CloudState {
                minted: vec![minted],
                project_number: Some(f.project_number.clone()),
                ..Default::default()
            }),
            ..Default::default()
        })?;
        tracing::info!(account = %name, "gcp connected through workload identity federation");
        Ok(name)
    }
}
