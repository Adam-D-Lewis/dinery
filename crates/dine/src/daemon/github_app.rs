//! Connecting GitHub as the fleet's GitHub App (`crate::github_app`), on
//! the control plane: the owner makes the app once from dine's manifest,
//! installs it on accounts, and each installation is a connection whose
//! token the control plane mints from the app's key, before it expires,
//! through the same loop that refreshes every OAuth token.

use super::{Daemon, now};
use crate::authz::Principal;
use crate::github_app::{self as gh, App};
use crate::oauth::Refresh;
use crate::vault::{Connection, Credential};
use dine_proto::Response;
use std::sync::Arc;

impl Daemon {
    /// The fleet's app, if the owner made it.
    pub(super) fn github_app(&self) -> Option<App> {
        let s = self.db.as_ref()?.secret_get(gh::APP_SECRET).ok()??;
        serde_json::from_str(&s)
            .map_err(|e| tracing::error!("reading the GitHub App: {e}"))
            .ok()
    }

    /// `Request::GithubAppBegin`.
    pub(super) fn github_app_begin(
        &self,
        redirect_uri: &str,
        org: Option<&str>,
        p: &Principal,
    ) -> anyhow::Result<Response> {
        if let Some(app) = self.github_app() {
            return Ok(Response::ConnectStart {
                url: gh::install_url(&app.slug),
            });
        }
        if self.db.is_none() {
            anyhow::bail!("the GitHub App is kept on the fleet's control plane");
        }
        if !dine_proto::connectors::valid_redirect_uri(redirect_uri) {
            anyhow::bail!(
                "the app's address must be https:// and end in {}",
                dine_proto::connectors::CALLBACK_PATH
            );
        }
        let org = org.map(str::trim).filter(|o| !o.is_empty());
        let state = self.connector.begin_manifest(p.clone(), now())?;
        let action = gh::create_action(org, &state)?;
        // GitHub App names are unique on GitHub: a random tail keeps two
        // fleets (or a second try) from colliding.
        let mut tail = [0u8; 3];
        getrandom::fill(&mut tail).map_err(|e| anyhow::anyhow!("no randomness: {e}"))?;
        let name = format!("dine {}", data_encoding::HEXLOWER.encode(&tail));
        tracing::info!(org = org.unwrap_or("(personal)"), "github app begin");
        Ok(Response::GithubAppForm {
            action,
            manifest: gh::manifest(redirect_uri, &name),
        })
    }

    /// GitHub made the app from the manifest and sent `code`: keep the
    /// app, sealed, and send the browser on to install it.
    pub(super) async fn github_app_made(&self, code: &str) -> anyhow::Result<Response> {
        let app = gh::convert(&self.oauth_http, &gh::api(), code).await?;
        let db = self.db.as_ref().ok_or_else(|| {
            anyhow::anyhow!("the GitHub App is kept on the fleet's control plane")
        })?;
        db.secret_put(gh::APP_SECRET, &serde_json::to_string(&app)?)?;
        tracing::info!(slug = %app.slug, owner = %app.owner, "github app made");
        Ok(Response::ConnectStart {
            url: gh::install_url(&app.slug),
        })
    }

    /// `Request::GithubInstalled`: the connection for installation `id`.
    /// Installing again updates the connection it made before (never a
    /// copy `github_limits` made), which keeps the limits its owner set.
    pub(super) async fn github_installed(
        self: &Arc<Self>,
        id: u64,
        p: &Principal,
    ) -> anyhow::Result<Response> {
        let app = self
            .github_app()
            .ok_or_else(|| anyhow::anyhow!("there is no GitHub App yet; connect GitHub first"))?;
        let api = gh::api();
        let at = gh::installation(&self.oauth_http, &api, &app, id, now()).await?;
        let preset = crate::presets::CREDENTIALS
            .iter()
            .find(|c| c.name == "github")
            .expect("the github preset");
        let scope = self.scope_of(p);
        let prefix = scope.stored_name("").map_err(anyhow::Error::msg)?;
        let base = crate::connect::vault_name("github", &at.account, "app", &prefix);
        let c = Credential {
            name: base.clone(),
            env: preset.env.into(),
            hosts: preset.hosts.iter().map(|h| h.to_string()).collect(),
            headers: preset.headers.iter().map(|h| h.to_string()).collect(),
            grant_by_default: Some(false),
            oauth: Some(gh::installation_refresh(&api, &app.client_id, &app.pem, id)),
            connection: Some(Connection {
                provider: "github".into(),
                account: at.account.clone(),
                ..Default::default()
            }),
            ..Default::default()
        };
        let name = self
            .github_store(|existing| {
                // The connection it lands on: its limits are the token's.
                let originals: Vec<Credential> = existing
                    .iter()
                    .filter(|e| !e.oauth.as_ref().is_some_and(|o| o.github_copy))
                    .cloned()
                    .collect();
                let mut new = crate::connect::place(&originals, c.clone(), &prefix);
                match existing.iter().find(|e| e.name == new.name) {
                    Some(was) if was.oauth.as_ref().is_some_and(|o| o.github_copy) => {
                        new.name = crate::connect::numbered(existing, &base);
                        Ok((new, None))
                    }
                    Some(was) => Ok((with_limits_of(new, was), Some(was.value.clone()))),
                    None => Ok((new, None)),
                }
            })
            .await?;
        tracing::info!(installation = id, account = %at.account, "connected {name}");
        self.github_connected(&name, &scope)
    }

    /// `Request::GithubLimits`: what connection `name`'s tokens may reach,
    /// changed in place or (`copy`) on a second connection beside it.
    pub(super) async fn github_limits(
        self: &Arc<Self>,
        name: &str,
        repositories: &[String],
        workflows: bool,
        copy: Option<String>,
        p: &Principal,
    ) -> anyhow::Result<Response> {
        let was = self.visible_connection(name, p)?;
        let account = match (&was.oauth, &was.connection) {
            (Some(o), Some(conn)) if o.github_installation.is_some() => conn.account.clone(),
            _ => anyhow::bail!("{name} is not a connection of the fleet's GitHub App"),
        };
        let repositories =
            gh::repository_names(&account, repositories).map_err(anyhow::Error::msg)?;
        let label = match copy {
            None => None,
            Some(l) => {
                let l = l.trim().to_owned();
                if l.is_empty() || l.chars().count() > 80 || l.chars().any(char::is_control) {
                    anyhow::bail!("a connection's name is at most 80 characters on one line");
                }
                Some(l)
            }
        };
        // A copy is kept beside its source, under the same person's prefix.
        let prefix = match crate::scope::is_tagged(name) {
            true => &name[..11],
            false => "",
        };
        let base = crate::connect::vault_name("github", &account, "app", prefix);
        let name = self
            .github_store(|existing| {
                // Read again under the lock: it may have changed or gone.
                let stored = existing
                    .iter()
                    .find(|e| e.name == name)
                    .ok_or_else(|| anyhow::anyhow!("no connection named {name}"))?;
                let mut c = stored.clone();
                let o = c.oauth.as_mut().expect("a GitHub App connection");
                o.github_repositories = repositories.clone();
                o.github_workflows = workflows;
                match &label {
                    None => Ok((c, Some(stored.value.clone()))),
                    Some(l) => {
                        o.github_copy = true;
                        c.name = crate::connect::numbered(existing, &base);
                        c.connection.as_mut().expect("a connection").label = Some(l.clone());
                        c.grant_by_default = Some(false);
                        Ok((c, None))
                    }
                }
            })
            .await?;
        tracing::info!("set the limits of {name}'s GitHub tokens");
        self.github_connected(&name, &self.scope_of(p))
    }

    /// Mints a GitHub App connection's token with its limits and keeps it.
    /// `plan` says, from the stored credentials, which connection it is
    /// (with the limits it will have) and which token it held before. It is
    /// asked under the refresh lock, so no token minted meanwhile with other
    /// limits lands on it, and again just before the new token is kept,
    /// which must land the same way. The token held before is then revoked.
    /// Returns the name it is kept under.
    async fn github_store(
        self: &Arc<Self>,
        plan: impl Fn(&[Credential]) -> anyhow::Result<(Credential, Option<String>)>,
    ) -> anyhow::Result<String> {
        let one = self.oauth_refreshing.lock().await;
        let (c, _) = plan(&self.vault.list()?)?;
        let mut refresh = c.oauth.clone().expect("a GitHub App connection");
        let fresh = crate::oauth::refresh(&self.oauth_http, &refresh, now())
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        refresh.expires = fresh.expires;
        refresh.renewed = Some(now());
        refresh.error = None;
        refresh.refused = false;
        let token = fresh.access_token;
        let kept = {
            let _turn = self.connecting.lock().unwrap();
            plan(&self.vault.list()?).and_then(|(mut c, replaced)| {
                let o = c.oauth.as_mut().expect("a GitHub App connection");
                if o.github_repositories != refresh.github_repositories
                    || o.github_workflows != refresh.github_workflows
                    || o.github_installation != refresh.github_installation
                {
                    anyhow::bail!("the connection changed meanwhile; try again");
                }
                *o = Refresh {
                    github_copy: o.github_copy,
                    ..refresh.clone()
                };
                c.value = token.clone();
                c.stored = Some(now());
                let name = c.name.clone();
                self.vault.add(c)?;
                Ok((name, replaced))
            })
        };
        drop(one);
        let (name, replaced) = match kept {
            Ok(k) => k,
            Err(e) => {
                // Never kept: it reaches nothing from now on.
                let _ = gh::revoke(&self.oauth_http, &token).await;
                return Err(e);
            }
        };
        self.oauth_wake.notify_one();
        if let Some(old) = replaced.filter(|t| !t.is_empty() && *t != token)
            && let Err(e) = gh::revoke(&self.oauth_http, &old).await
        {
            tracing::warn!("revoking {name}'s token minted before its new limits: {e:#}");
        }
        Ok(name)
    }

    fn github_connected(
        &self,
        name: &str,
        scope: &crate::scope::Scope,
    ) -> anyhow::Result<Response> {
        let c = self.vault.list()?.into_iter().find(|c| c.name == name);
        let info = c
            .map(|c| self.cred_info(c, scope))
            .ok_or_else(|| anyhow::anyhow!("the connection was not stored"))?;
        Ok(Response::Connected {
            credential: Box::new(info),
        })
    }
}

/// `new`, landing on connection `was`, with `was`'s token limits.
fn with_limits_of(mut new: Credential, was: &Credential) -> Credential {
    if let (Some(n), Some(w)) = (new.oauth.as_mut(), was.oauth.as_ref()) {
        n.github_repositories = w.github_repositories.clone();
        n.github_workflows = w.github_workflows;
    }
    new
}
