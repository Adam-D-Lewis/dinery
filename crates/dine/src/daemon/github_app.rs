//! Connecting GitHub as the fleet's GitHub App (`crate::github_app`), on
//! the control plane: the owner makes the app once from dine's manifest,
//! installs it on accounts, and each installation is a connection whose
//! token the control plane mints from the app's key, before it expires,
//! through the same loop that refreshes every OAuth token.

use super::{Daemon, now};
use crate::authz::Principal;
use crate::github_app::{self as gh, App};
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
        let mut refresh = gh::installation_refresh(&api, &app.client_id, &app.pem, id);
        let fresh = crate::oauth::refresh(&self.oauth_http, &refresh, now())
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        refresh.expires = fresh.expires;
        refresh.renewed = Some(now());
        let preset = crate::presets::CREDENTIALS
            .iter()
            .find(|c| c.name == "github")
            .expect("the github preset");
        let scope = self.scope_of(p);
        let prefix = scope.stored_name("").map_err(anyhow::Error::msg)?;
        let c = Credential {
            name: crate::connect::vault_name("github", &at.account, "app", &prefix),
            env: preset.env.into(),
            hosts: preset.hosts.iter().map(|h| h.to_string()).collect(),
            headers: preset.headers.iter().map(|h| h.to_string()).collect(),
            value: fresh.access_token,
            grant_by_default: Some(false),
            stored: Some(now()),
            oauth: Some(refresh),
            connection: Some(Connection {
                provider: "github".into(),
                account: at.account.clone(),
                ..Default::default()
            }),
            ..Default::default()
        };
        let name = {
            let _turn = self.connecting.lock().unwrap();
            let existing = self.vault.list()?;
            let c = crate::connect::place(&existing, c, &prefix);
            let name = c.name.clone();
            self.vault.add(c)?;
            name
        };
        self.oauth_wake.notify_one();
        tracing::info!(installation = id, account = %at.account, "connected {name}");
        let c = self.vault.list()?.into_iter().find(|c| c.name == name);
        let info = c
            .map(|c| self.cred_info(c, &scope))
            .ok_or_else(|| anyhow::anyhow!("the connection was not stored"))?;
        Ok(Response::Connected {
            credential: Box::new(info),
        })
    }
}
