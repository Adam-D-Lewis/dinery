//! Settings > Connectors on the machine: the owner's OAuth client per
//! provider, connecting an account (`crate::connect`), and what a
//! connection looks like to clients. A connection is a vault credential,
//! so grants, defaults, custom agents and Access pickers treat it like any
//! other; removing one revokes its token at the provider first.

use super::{Daemon, now};
use crate::authz::Principal;
use crate::connect::Begin;
use crate::vault::Credential;
use dine_proto::connectors::{
    ClientInfo, ConnectionInfo, ProviderStatus, provider, providers, token_provider,
    token_providers,
};
use dine_proto::{Request, Response};
use std::sync::Arc;

fn known(id: &str) -> anyhow::Result<&'static dine_proto::connectors::Provider> {
    provider(id).ok_or_else(|| anyhow::anyhow!("no connector named {id}"))
}

impl Daemon {
    /// The providers, each with its clients and, for each client, the
    /// accounts connected through it that `p` may see.
    pub(super) fn connector_list(&self, p: &Principal) -> anyhow::Result<Response> {
        let clients = self.connector_clients.all();
        let scope = self.scope_of(p);
        let vault: Vec<Credential> = self
            .vault
            .list()?
            .into_iter()
            .filter(|c| scope.sees(&c.name))
            .collect();
        Ok(Response::Connectors {
            providers: providers()
                .iter()
                .map(|p| ProviderStatus {
                    provider: p.clone(),
                    clients: clients
                        .get(&p.id)
                        .map(|l| l.0.as_slice())
                        .unwrap_or_default()
                        .iter()
                        .map(|c| ClientInfo {
                            id: c.id.clone(),
                            label: c.label.clone(),
                            client_id: c.client_id.clone(),
                            redirect_uri: c.redirect_uri.clone(),
                            accounts: accounts(&vault, &p.id, c),
                        })
                        .collect(),
                })
                .collect(),
            token_providers: token_providers().into_iter().cloned().collect(),
            github_app: self.github_app().map(|a| a.info()),
        })
    }

    /// Keeps a pasted API token as a connection of `p`, after its service
    /// confirms it (`connect::token_connection`). A service on the home
    /// network gets its hosts added to the machine's LAN hosts, which
    /// only sandboxes granted a connection to it may reach (`policy`).
    /// `label` names the connection, `tags` tag it.
    pub(super) async fn token_connect(
        &self,
        id: &str,
        scope: &str,
        token: &str,
        label: Option<&str>,
        tags: &[String],
        p: &Principal,
    ) -> anyhow::Result<Response> {
        let mut provider = token_provider(id)
            .ok_or_else(|| anyhow::anyhow!("no connector named {id}"))?
            .clone();
        if provider.scope(scope).is_none() {
            anyhow::bail!("{} has no token scope {scope}", provider.name);
        }
        let tags = dine_proto::cred_tags(tags).map_err(anyhow::Error::msg)?;
        let label = label.map(str::trim).filter(|l| !l.is_empty());
        // For tests: a stand-in for Cloudflare's API, set in dined's own
        // environment, which no sandbox reaches.
        if provider.id == "cloudflare"
            && let Ok(base) = std::env::var("DINE_CLOUDFLARE_API")
        {
            provider.base_url = base;
        }
        let provider = &provider;
        let missing: Vec<String> = match provider.lan {
            true => {
                let have = self.machine_settings().lan_hosts;
                provider
                    .hosts
                    .iter()
                    .filter(|h| !have.contains(h))
                    .cloned()
                    .collect()
            }
            false => Vec::new(),
        };
        let owner = crate::authz::authorize(
            p,
            &dine_proto::Request::MachineSettingsSet {
                settings: Default::default(),
            },
            now(),
        );
        if !missing.is_empty() && !owner {
            anyhow::bail!(
                "{} is on this machine's home network: the owner connects it first, which lets sandboxes granted it reach {}",
                provider.name,
                missing.join(", ")
            );
        }
        let scope_of = self.scope_of(p);
        let prefix = scope_of.stored_name("").map_err(anyhow::Error::msg)?;
        let c = crate::connect::token_connection(
            &self.oauth_http,
            provider,
            token,
            scope,
            label,
            &prefix,
            now(),
        )
        .await?;
        if !missing.is_empty() {
            let mut s = self.machine_settings();
            s.lan_hosts.extend(missing);
            self.keep_machine_settings(s)?;
        }
        let name = {
            let _turn = self.connecting.lock().unwrap();
            let mut c = crate::connect::place(&self.vault.list()?, c, &prefix);
            // Onto an existing connection, a name given now replaces its old one.
            if let (Some(l), Some(conn)) = (label, c.connection.as_mut()) {
                conn.label = Some(l.to_owned());
            }
            c.tags = tags;
            let name = c.name.clone();
            self.vault.add(c)?;
            name
        };
        tracing::info!("connected {name}");
        let c = self.vault.list()?.into_iter().find(|c| c.name == name);
        let info = c
            .map(|c| self.cred_info(c, &scope_of))
            .ok_or_else(|| anyhow::anyhow!("the connection was not stored"))?;
        Ok(Response::Connected {
            credential: Box::new(info),
        })
    }

    /// Sets client `client` of provider `id`; with none, the one with
    /// `client_id`, or a new one under `label`.
    pub(super) fn connector_client_set(
        &self,
        id: &str,
        client: Option<String>,
        label: Option<String>,
        client_id: String,
        secret: Option<String>,
        redirect_uri: String,
    ) -> anyhow::Result<Response> {
        let provider = known(id)?;
        let client_id = client_id.trim().to_owned();
        let secret = secret.map(|s| s.trim().to_owned());
        let have = match client {
            Some(c) => Some(
                self.connector_clients
                    .get(id, Some(&c))
                    .ok_or_else(|| anyhow::anyhow!("{} has no OAuth client {c}", provider.name))?,
            ),
            None => self
                .connector_clients
                .list(id)
                .into_iter()
                .find(|c| c.client_id == client_id),
        };
        match have {
            Some(c) => {
                self.connector_clients
                    .update(id, &c.id, client_id, secret, redirect_uri)?;
                if let Some(l) = label {
                    self.connector_clients.rename(id, &c.id, &l)?;
                }
            }
            None => {
                let secret = secret.ok_or_else(|| anyhow::anyhow!("paste the client secret"))?;
                self.connector_clients
                    .add(provider, label, client_id, secret, redirect_uri)?;
            }
        }
        Ok(Response::Ok)
    }

    pub(super) fn connector_client_rename(
        &self,
        id: &str,
        client: &str,
        label: &str,
    ) -> anyhow::Result<Response> {
        known(id)?;
        self.connector_clients.rename(id, client, label)?;
        Ok(Response::Ok)
    }

    /// Removes client `client` of provider `id` (none: its default),
    /// unless a connection still refreshes through it.
    pub(super) fn connector_client_remove(
        &self,
        id: &str,
        client: Option<&str>,
    ) -> anyhow::Result<Response> {
        let provider = known(id)?;
        let Some(c) = self.connector_clients.get(id, client) else {
            anyhow::bail!("{} has no such OAuth client", provider.name);
        };
        let using = accounts(&self.vault.list()?, id, &c);
        if !using.is_empty() {
            anyhow::bail!(
                "the {} client {} still connects {}: disconnect them, or connect them again through another client, first",
                provider.name,
                c.label,
                using.join(", ")
            );
        }
        self.connector_clients.remove(id, &c.id)?;
        Ok(Response::Ok)
    }

    /// `req` is a `Request::ConnectBegin`.
    pub(super) async fn connect_begin(
        &self,
        req: Request,
        p: &Principal,
    ) -> anyhow::Result<Response> {
        let Request::ConnectBegin {
            provider: id,
            client,
            scopes,
            redirect_uri,
            reconnect,
            account,
        } = req
        else {
            anyhow::bail!("not a connect request");
        };
        let id = id.as_str();
        let provider = known(id)?;
        // ChatGPT is signed in through OpenAI's token sharing, with a client
        // each person registers: it has a request pair of its own.
        if provider.token_sharing {
            anyhow::bail!(
                "{} signs in with `dine connect {}`, or Connect in the app",
                provider.name,
                provider.id
            );
        }
        let account = account
            .map(|a| a.trim().to_owned())
            .filter(|a| !a.is_empty());
        if let Some(a) = &account
            && (a.len() > 254
                || !a.contains('@')
                || a.chars().any(|c| c.is_whitespace() || c.is_control()))
        {
            anyhow::bail!("{a:?} is not an account address, such as alice@example.com");
        }
        let none = || {
            anyhow::anyhow!(
                "no {} OAuth client is set on this machine; the owner sets it in Settings > Connectors",
                provider.name
            )
        };
        // dine's own client: its redirect is the provider's page showing
        // the code, which the person pastes back (`ConnectFinish`).
        if let Some(name) = &provider.builtin_client {
            let client = self.builtin_client(name).await?;
            let reconnect = match reconnect {
                None => None,
                Some(name) => {
                    let c = self.visible_connection(&name, p)?;
                    match &c.connection {
                        Some(conn) if conn.provider == provider.id => {
                            Some((c.name.clone(), conn.account.clone()))
                        }
                        _ => anyhow::bail!("{name} is not a {} connection", provider.name),
                    }
                }
            };
            let all = provider.presets.iter().flat_map(|x| x.scopes.clone());
            let url = self.connector.begin(
                Begin {
                    provider,
                    client: &client,
                    scopes: if scopes.is_empty() {
                        all.collect()
                    } else {
                        scopes
                    },
                    redirect_uri: client.redirect_uri.clone(),
                    by: p.clone(),
                    reconnect,
                    account,
                },
                now(),
            )?;
            return Ok(Response::ConnectStart { url });
        }
        let (scopes, reconnect, client) = match reconnect {
            None => {
                let c = match &client {
                    Some(c) => self.connector_clients.get(id, Some(c)).ok_or_else(|| {
                        anyhow::anyhow!("{} has no OAuth client {c}", provider.name)
                    })?,
                    None => self.connector_clients.get(id, None).ok_or_else(none)?,
                };
                (scopes, None, c)
            }
            Some(name) => {
                let c = self.visible_connection(&name, p)?;
                let (Some(conn), Some(o)) = (&c.connection, &c.oauth) else {
                    anyhow::bail!("{name} is not a connection");
                };
                if conn.provider != provider.id {
                    anyhow::bail!("{name} is not a {} connection", provider.name);
                }
                // Signed in again through the client it came from, while it is set.
                let own = self
                    .connector_clients
                    .list(id)
                    .into_iter()
                    .find(|x| crate::connect::uses(&c, id, x));
                let client = match own {
                    Some(x) => x,
                    None => self.connector_clients.get(id, None).ok_or_else(none)?,
                };
                (
                    provider.scope_ids(&o.scopes),
                    Some((c.name.clone(), conn.account.clone())),
                    client,
                )
            }
        };
        let url = self.connector.begin(
            Begin {
                provider,
                client: &client,
                scopes,
                redirect_uri,
                by: p.clone(),
                reconnect,
                account,
            },
            now(),
        )?;
        Ok(Response::ConnectStart { url })
    }

    /// dine's own client `name`: kept once taken, else taken now.
    async fn builtin_client(&self, name: &str) -> anyhow::Result<crate::connect::Client> {
        if let Some(c) = self.connector_clients.builtin(name) {
            return Ok(c);
        }
        if name != "antigravity" {
            anyhow::bail!("dine has no built-in client {name}");
        }
        let archive = crate::antigravity::Archive::pinned()?;
        let secret = crate::antigravity::secret(&archive).await?;
        let c = crate::connect::Client {
            id: name.to_owned(),
            label: "Google Antigravity".into(),
            client_id: crate::antigravity::CLIENT_ID.into(),
            client_secret: secret,
            redirect_uri: crate::antigravity::REDIRECT_URI.into(),
        };
        self.connector_clients.set_builtin(name, &c)?;
        tracing::info!("took Google Antigravity's OAuth client from the pinned agy archive");
        Ok(c)
    }

    pub(super) async fn connect_finish(
        self: &Arc<Self>,
        state: &str,
        code: Option<String>,
        error: Option<String>,
        p: &Principal,
    ) -> anyhow::Result<Response> {
        let code = match (code, error) {
            (_, Some(e)) => {
                // The provider's error code only: never its free text.
                let e =
                    if e.len() <= 64 && e.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                        e
                    } else {
                        "an error".to_owned()
                    };
                if state.starts_with(super::azure_connect::STATE_PREFIX) {
                    return self.azure_connect_refused(state, &e, p);
                }
                if let Some(id) = self.connector.cancel_once(state, p) {
                    self.gcp_connect_refused(&id, &e);
                    anyhow::bail!("Google's consent was not given ({e}); nothing was made");
                }
                let via = self.connector.cancel(state, p, &e);
                anyhow::bail!(refusal(&e, via.as_ref()))
            }
            (Some(c), None) if !c.is_empty() && c.len() <= 4096 => c,
            _ => anyhow::bail!("the provider sent no code back"),
        };
        if state.starts_with(super::azure_connect::STATE_PREFIX) {
            return self.azure_connect_code(state, &code, p).await;
        }
        if let Some((id, token)) = self.connector.finish_once(state, &code, p, now()).await {
            return self.gcp_connect_run(&id, token);
        }
        if let Some(ours) = self.connector.take_manifest(state, p, now()) {
            ours?;
            return self.github_app_made(&code).await;
        }
        let done = self.connector.finish(state, &code, p, now()).await?;
        let scope = self.scope_of(p);
        let name = {
            // One at a time, so two connections never take the same free name.
            let _turn = self.connecting.lock().unwrap();
            let existing = self.vault.list()?;
            let c = match done.reconnect {
                true => match existing.iter().find(|c| c.name == done.credential.name) {
                    Some(was) => crate::connect::carry(was, done.credential),
                    None => anyhow::bail!("the connection was removed meanwhile; connect it again"),
                },
                false => crate::connect::place(
                    &existing,
                    done.credential,
                    &scope.stored_name("").map_err(anyhow::Error::msg)?,
                ),
            };
            let name = c.name.clone();
            self.vault.add(c)?;
            name
        };
        self.oauth_wake.notify_one();
        tracing::info!("connected {name}");
        let c = self.vault.list()?.into_iter().find(|c| c.name == name);
        // agy never asks about data use (its onboarding is recorded as
        // done), so the machine gives Google the answer agy gives when the
        // box is left unticked: no.
        if let Some(c) = c.as_ref().filter(|c| {
            c.connection
                .as_ref()
                .is_some_and(|x| x.provider == "antigravity")
        }) && let Err(e) = crate::antigravity::refuse_data_use(
            &self.oauth_http,
            &crate::antigravity::cloud_code(),
            &c.value,
        )
        .await
        {
            tracing::warn!("telling Google that {name} shares no Antigravity data: {e:#}");
        }
        let info = c
            .map(|c| self.cred_info(c, &scope))
            .ok_or_else(|| anyhow::anyhow!("the connection was not stored"))?;
        Ok(Response::Connected {
            credential: Box::new(info),
        })
    }

    /// Starts signing Codex in with a ChatGPT plan (OpenAI's token
    /// sharing): a new registration, or `reconnect`, a ChatGPT connection
    /// of the asker's, again with its own issued client. Replies with
    /// OpenAI's page to open.
    pub(super) async fn chatgpt_connect_begin(
        &self,
        p: &Principal,
        reconnect: Option<String>,
    ) -> anyhow::Result<Response> {
        let again = match reconnect {
            None => None,
            Some(name) => {
                let c = self.visible_connection(&name, p)?;
                let (Some(conn), Some(o)) = (&c.connection, &c.oauth) else {
                    anyhow::bail!("{name} is not a ChatGPT connection");
                };
                if conn.provider != "chatgpt" {
                    anyhow::bail!("{name} is not a ChatGPT connection");
                }
                let again = crate::codex::Reconnect {
                    client_id: o.client_id.clone(),
                    login_hint: conn.account.contains('@').then(|| conn.account.clone()),
                };
                Some((c.name, again))
            }
        };
        let host_id = crate::codex::host_id(&self.data_dir)?;
        let url = self.codex.begin(p.clone(), &host_id, again, now())?;
        Ok(Response::ConnectStart { url })
    }

    /// Finishes a ChatGPT sign-in from the address OpenAI sent the browser
    /// back to: exchanges its code, checks the grant, and stores the
    /// connection (named for its account). A sign-in that cannot be stored
    /// has its new refresh token revoked, so none is left live at OpenAI.
    pub(super) async fn chatgpt_connect_finish(
        self: &Arc<Self>,
        callback: &str,
        p: &Principal,
    ) -> anyhow::Result<Response> {
        let done = self
            .codex
            .finish(&self.oauth_http, callback, p, now())
            .await?;
        let (client_id, refresh) = (done.client_id.clone(), done.tokens.refresh_token.clone());
        let scope = self.scope_of(p);
        let name = match self.chatgpt_store(done, &scope) {
            Ok(name) => name,
            Err(e) => {
                if let Err(r) = crate::codex::revoke(&self.oauth_http, &client_id, &refresh).await {
                    tracing::warn!("revoking a ChatGPT sign-in that was not stored: {r:#}");
                }
                return Err(e);
            }
        };
        self.oauth_wake.notify_one();
        tracing::info!("connected {name}");
        let info = self
            .vault
            .list()?
            .into_iter()
            .find(|c| c.name == name)
            .map(|c| self.cred_info(c, &scope))
            .ok_or_else(|| anyhow::anyhow!("the connection was not stored"))?;
        Ok(Response::Connected {
            credential: Box::new(info),
        })
    }

    /// Stores a finished ChatGPT sign-in as a credential of `scope`'s and
    /// returns its name: only one that may use the ChatGPT plan, whose
    /// id_token is for this sign-in, and, signed in again, for the same
    /// account.
    fn chatgpt_store(
        &self,
        done: crate::codex::Done,
        scope: &crate::scope::Scope,
    ) -> anyhow::Result<String> {
        if !done
            .tokens
            .scopes
            .iter()
            .any(|s| s == crate::codex::PLAN_SCOPE)
        {
            anyhow::bail!(
                "OpenAI did not allow this sign-in to use the ChatGPT plan; sign in again and allow it"
            );
        }
        let id = crate::codex::check_id_token(
            &done.tokens.id_token,
            &crate::codex::issuer(),
            &done.client_id,
            &done.nonce,
            now(),
        )?;
        let account = id.email.clone().unwrap_or_else(|| id.subject.clone());
        let provider = known("chatgpt")?;
        let prefix = scope.stored_name("").map_err(anyhow::Error::msg)?;
        let base = crate::connect::base_name(provider, &account, &done.tokens.scopes, &prefix);
        let cred = crate::codex::credential(base, done.tokens, &account, &done.client_id, now());
        // One at a time, so two connections never take the same free name.
        let _turn = self.connecting.lock().unwrap();
        let existing = self.vault.list()?;
        let c = match &done.reconnect {
            Some(name) => {
                // Only the connection this began for: one that took its name
                // meanwhile has another client.
                let Some(was) = existing.iter().find(|c| {
                    &c.name == name
                        && c.connection
                            .as_ref()
                            .is_some_and(|x| x.provider == "chatgpt")
                        && c.oauth
                            .as_ref()
                            .is_some_and(|o| o.client_id == done.client_id)
                }) else {
                    anyhow::bail!("the connection was removed meanwhile; connect it again");
                };
                let same = was
                    .connection
                    .as_ref()
                    .is_some_and(|x| x.account.eq_ignore_ascii_case(&account));
                if !same {
                    anyhow::bail!(
                        "that sign-in is for {account}, not {name}'s account; nothing was changed"
                    );
                }
                crate::connect::carry(was, cred)
            }
            None => crate::connect::place(&existing, cred, &prefix),
        };
        let name = c.name.clone();
        self.vault.add(c)?;
        Ok(name)
    }

    /// Names connection `name` as its person likes ("Work mail"); `None`
    /// goes back to the provider's words. Its id, which workflows and
    /// sandboxes hold, does not change.
    pub(super) fn connection_rename(
        &self,
        name: &str,
        label: Option<String>,
        p: &Principal,
    ) -> anyhow::Result<Response> {
        let label = label.map(|l| l.trim().to_owned()).filter(|l| !l.is_empty());
        if label
            .as_ref()
            .is_some_and(|l| l.chars().count() > 80 || l.chars().any(char::is_control))
        {
            anyhow::bail!("a connection's name is at most 80 characters on one line");
        }
        let _turn = self.connecting.lock().unwrap();
        let mut c = self.visible_connection(name, p)?;
        if let Some(conn) = c.connection.as_mut() {
            conn.label = label;
        }
        // The stored credential itself, only its shown name changed.
        self.vault.add(c)?;
        Ok(Response::Ok)
    }

    pub(super) fn visible_connection(
        &self,
        name: &str,
        p: &Principal,
    ) -> anyhow::Result<Credential> {
        let missing = || anyhow::anyhow!("no connection named {name}");
        if !self.scope_of(p).sees(name) {
            return Err(missing());
        }
        self.vault
            .list()?
            .into_iter()
            .find(|c| c.name == name && c.connection.is_some())
            .ok_or_else(missing)
    }

    /// Revokes a connection's refresh token at its provider, before it is
    /// deleted. Anything else is left alone: a token imported from gws
    /// belongs to gws's own sign-in elsewhere.
    pub(super) async fn revoke_connection(&self, c: &Credential) -> anyhow::Result<()> {
        let (Some(conn), Some(o)) = (&c.connection, &c.oauth) else {
            return Ok(());
        };
        // A GitHub App connection has no refresh token: its token, which
        // would work for up to an hour more, is revoked. GitHub not
        // answering keeps nothing: the app's key, not the token, makes more.
        if o.github_installation.is_some() {
            if let Err(e) = crate::github_app::revoke(&self.oauth_http, &c.value).await {
                tracing::warn!(
                    "revoking {}'s token: {e:#}; it expires within the hour",
                    c.name
                );
            }
            return Ok(());
        }
        // OpenAI's sign-in server, a stand-in's in tests.
        if conn.provider == "chatgpt" {
            return crate::codex::revoke(&self.oauth_http, &o.client_id, &o.refresh_token)
                .await
                .map_err(|e| anyhow::anyhow!("{e}; nothing was removed, try again"));
        }
        let Some(url) = provider(&conn.provider).and_then(|p| p.revoke_url.as_deref()) else {
            return Ok(());
        };
        let client =
            Some((o.client_id.as_str(), o.client_secret.as_str())).filter(|(id, _)| !id.is_empty());
        crate::connect::revoke(
            &self.oauth_http,
            url,
            &o.refresh_token,
            "refresh_token",
            client,
        )
        .await
        .map_err(|e| anyhow::anyhow!("{e}; nothing was removed, try again"))
    }
}

/// The accounts of `vault` connected through `client` of `provider`.
fn accounts(vault: &[Credential], provider: &str, client: &crate::connect::Client) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for c in vault
        .iter()
        .filter(|c| crate::connect::uses(c, provider, client))
    {
        let a = &c.connection.as_ref().expect("uses checks it").account;
        if !out.contains(a) {
            out.push(a.clone());
        }
    }
    out
}

/// What clients see of a connection.
pub(super) fn connection_info(c: &Credential) -> Option<ConnectionInfo> {
    let conn = c.connection.as_ref()?;
    if let Some(scope) = &conn.token_scope {
        let p = token_provider(&conn.provider)?;
        let access = p.scope(scope).map_or(scope.clone(), |s| s.label.clone());
        return Some(ConnectionInfo {
            provider: p.id.clone(),
            account: conn.account.clone(),
            label: match &conn.label {
                // Named after its label (a Cloudflare token): said once.
                Some(l) if *l == conn.account => format!("{} · {l}", p.name),
                Some(l) => format!("{} · {} · {l}", p.name, conn.account),
                None => p.connection_name(&conn.account, scope),
            },
            named: conn.label.clone(),
            access,
            avatar: None,
            scopes: vec![scope.clone()],
            capabilities: p.capabilities(scope),
            needs_reconnect: false,
            accounts: conn.accounts.clone(),
            zones: conn.zones.clone(),
            expires: conn.expires,
            github: None,
        });
    }
    if let Some(o) = c.oauth.as_ref().filter(|o| o.github_installation.is_some()) {
        let limits = crate::github_limit::Limits::of(o);
        return Some(ConnectionInfo {
            provider: "github".into(),
            account: conn.account.clone(),
            label: match &conn.label {
                Some(l) => format!("GitHub · {} · {l}", conn.account),
                None if o.github_part_of.is_some() => {
                    format!(
                        "GitHub · {}",
                        crate::github_limit::title(&conn.account, &limits)
                    )
                }
                None => format!("GitHub · {}", conn.account),
            },
            named: conn.label.clone(),
            access: crate::github_app::access(o),
            avatar: conn.avatar.clone(),
            scopes: Vec::new(),
            capabilities: Vec::new(),
            needs_reconnect: o.refused,
            accounts: Vec::new(),
            zones: Vec::new(),
            expires: None,
            github: Some(dine_proto::github_access::Reach {
                repos: limits.full_names(&conn.account),
                permissions: limits.permissions,
                part_of: o.github_part_of.clone(),
                exact: crate::github_limit::is_exact(c),
            }),
        });
    }
    let scopes = c
        .oauth
        .as_ref()
        .map(|o| o.scopes.clone())
        .unwrap_or_default();
    let p = provider(&conn.provider)?;
    Some(ConnectionInfo {
        provider: p.id.clone(),
        account: conn.account.clone(),
        label: match &conn.label {
            Some(l) => format!("{} · {} · {l}", p.name, conn.account),
            None => p.connection_name(&conn.account, &scopes),
        },
        named: conn.label.clone(),
        access: p.describe(&scopes),
        avatar: conn.avatar.clone(),
        scopes: p.scope_ids(&scopes),
        capabilities: p.capabilities(&scopes),
        needs_reconnect: c.oauth.as_ref().is_some_and(|o| o.refused),
        accounts: Vec::new(),
        zones: Vec::new(),
        expires: None,
        github: None,
    })
}

/// Why a sign-in came back refused, in plain words, naming the OAuth client it
/// went through: with several clients, that is the first thing to know.
fn refusal(error: &str, via: Option<&crate::connect::Via>) -> String {
    let Some(v) = via else {
        return match error {
            "access_denied" => "The sign-in was refused (access_denied): it was cancelled, or the provider did not allow this account.".to_owned(),
            e => format!("The provider refused the connection ({e})."),
        };
    };
    let through = format!(
        "through the {} OAuth client (client id ending {})",
        v.label,
        dine_proto::masked(&v.client_id)
    );
    match error {
        "access_denied" if v.provider_id == "google" => format!(
            "Google answered access_denied {through}. Either the sign-in was cancelled on Google's page, or Google blocked the account. \
             The usual causes: the client's Google Cloud project is in Testing and this account is not one of its test users \
             (add it under Audience, or publish the app), or the account's Workspace allows only its own Internal apps \
             (connect it through an OAuth client made in that Workspace)."
        ),
        "access_denied" => format!(
            "{} answered access_denied {through}: the sign-in was cancelled, or {} did not allow this account.",
            v.provider, v.provider
        ),
        e => format!("{} refused the connection {through} ({e}).", v.provider),
    }
}
