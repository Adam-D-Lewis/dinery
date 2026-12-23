//! Connecting an account at a data provider: OAuth 2.0's authorization
//! code flow (RFC 6749 section 4.1) with PKCE (RFC 7636, S256) and a state.
//! dined makes the state and verifier and keeps them; the browser only
//! carries the provider's code back to the app, and dined exchanges it with
//! the verifier and the owner's client secret, so no token reaches the
//! browser. The result is one vault credential that dined refreshes like
//! any OAuth credential (`oauth`).

use crate::authz::Principal;
use crate::oauth::{Fresh, Refresh, token_request};
use crate::vault::{Connection, Credential};
use dine_proto::connectors::Provider;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Mutex;

/// How long a person has on the provider's consent screen.
pub const FLOW_SECS: u64 = 10 * 60;
/// The most flows in progress at once; the oldest goes first.
const MAX_FLOWS: usize = 64;

/// One of the owner's OAuth clients for a provider, kept on the machine.
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Client {
    /// dine's name for it, unique within its provider. Empty in what an
    /// older dine stored (`ClientList` reads it as the default).
    #[serde(default)]
    pub id: String,
    /// The person's name for it: "Personal", "Work".
    #[serde(default)]
    pub label: String,
    pub client_id: String,
    pub client_secret: String,
    pub redirect_uri: String,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("id", &self.id)
            .field("label", &self.label)
            .field("client_id", &dine_proto::masked(&self.client_id))
            .field("redirect_uri", &self.redirect_uri)
            .finish_non_exhaustive()
    }
}

/// What starting a connection needs.
pub struct Begin<'a> {
    pub provider: &'a Provider,
    pub client: &'a Client,
    /// The catalogue's short names.
    pub scopes: Vec<String>,
    /// The app's callback the browser will come back to.
    pub redirect_uri: String,
    /// Who starts it: only they may finish it.
    pub by: Principal,
    /// Signing an existing connection in again: its vault name and account.
    pub reconnect: Option<(String, String)>,
    /// For a new connection, the account the person means: the provider's sign-in hint.
    pub account: Option<String>,
}

/// The OAuth client a sign-in went through, to name it when it fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Via {
    pub provider_id: String,
    pub provider: String,
    pub label: String,
    pub client_id: String,
}

/// A flow waiting for the provider's answer. Never leaves dined.
struct Pending {
    provider: Provider,
    client: Client,
    verifier: String,
    by: Principal,
    reconnect: Option<(String, String)>,
    started: u64,
}

impl Pending {
    fn via(&self) -> Via {
        Via {
            provider_id: self.provider.id.clone(),
            provider: self.provider.name.clone(),
            label: self.client.label.clone(),
            client_id: self.client.client_id.clone(),
        }
    }
}

/// The flows in progress, and the HTTP client that finishes them.
pub struct Connector {
    http: reqwest::Client,
    flows: Mutex<HashMap<String, Pending>>,
    /// GitHub App manifests posted to GitHub, by state: who began each and when.
    manifests: Mutex<HashMap<String, (Principal, u64)>>,
    /// One-time consents (`begin_once`), by state.
    once: Mutex<HashMap<String, Once>>,
}

/// A consent asked for once, to set something up with the access token
/// it gives, which is then revoked: never stored, never refreshed.
struct Once {
    client: Client,
    token_url: String,
    revoke_url: Option<String>,
    scopes: Vec<String>,
    verifier: String,
    by: Principal,
    started: u64,
    /// What the consent is for: the caller's own id.
    purpose: String,
}

/// What a one-time consent gave: the short-lived access token, and what it
/// was for. Never kept.
pub struct OnceToken {
    pub access_token: String,
    pub purpose: String,
}

impl std::fmt::Debug for OnceToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OnceToken")
            .field("purpose", &self.purpose)
            .finish_non_exhaustive()
    }
}

/// What a one-time consent asks of `auth_url`.
pub struct OnceBegin<'a> {
    pub auth_url: &'a str,
    pub token_url: &'a str,
    /// Where a token the consent gave but this cannot use is revoked.
    pub revoke_url: Option<&'a str>,
    pub client: &'a Client,
    /// Full scope strings, all of which must be granted.
    pub scopes: Vec<String>,
    /// Extra parameters for the provider (`prompt=consent`).
    pub params: Vec<(&'a str, &'a str)>,
    pub by: Principal,
    pub purpose: String,
}

fn random_b64(bytes: usize) -> anyhow::Result<String> {
    let mut b = vec![0u8; bytes];
    getrandom::fill(&mut b).map_err(|e| anyhow::anyhow!("no randomness: {e}"))?;
    Ok(data_encoding::BASE64URL_NOPAD.encode(&b))
}

impl Connector {
    pub fn new(http: reqwest::Client) -> Connector {
        Connector {
            http,
            flows: Mutex::default(),
            manifests: Mutex::default(),
            once: Mutex::default(),
        }
    }

    /// Starts a one-time consent (authorization code with PKCE and a
    /// state) and returns the address to send the browser to. The token
    /// it gives comes back from `finish_once` and is never stored.
    pub fn begin_once(&self, b: OnceBegin<'_>, now: u64) -> anyhow::Result<String> {
        let state = random_b64(32)?;
        let verifier = random_b64(32)?;
        let challenge = data_encoding::BASE64URL_NOPAD.encode(&Sha256::digest(verifier.as_bytes()));
        let mut q = form_urlencoded::Serializer::new(String::new());
        q.append_pair("response_type", "code")
            .append_pair("client_id", &b.client.client_id)
            .append_pair("redirect_uri", &b.client.redirect_uri)
            .append_pair("scope", &b.scopes.join(" "))
            .append_pair("state", &state)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256");
        for (k, v) in &b.params {
            q.append_pair(k, v);
        }
        let url = format!("{}?{}", b.auth_url, q.finish());
        let mut once = self.once.lock().unwrap();
        once.retain(|_, p| now < p.started + FLOW_SECS);
        if once.len() >= MAX_FLOWS {
            anyhow::bail!(
                "too many connections are being set up at once; try again in a few minutes"
            );
        }
        once.insert(
            state,
            Once {
                client: b.client.clone(),
                token_url: b.token_url.to_owned(),
                revoke_url: b.revoke_url.map(str::to_owned),
                scopes: b.scopes,
                verifier,
                by: b.by,
                started: now,
                purpose: b.purpose,
            },
        );
        Ok(url)
    }

    /// Whether `state` is a one-time consent; if so it is used up, and its
    /// code is exchanged for the access token: only for whoever began it,
    /// within `FLOW_SECS`, and only when every scope asked for was granted.
    pub async fn finish_once(
        &self,
        state: &str,
        code: &str,
        by: &Principal,
        now: u64,
    ) -> Option<(String, anyhow::Result<OnceToken>)> {
        // Someone else's state is left for its owner to finish.
        let p = {
            let mut once = self.once.lock().unwrap();
            if !once.get(state).is_some_and(|p| &p.by == by) {
                return None;
            }
            once.remove(state)?
        };
        let purpose = p.purpose.clone();
        Some((purpose, self.exchange_once(p, code, now).await))
    }

    /// Forgets one-time consent `state` (the provider said no); its purpose.
    pub fn cancel_once(&self, state: &str, by: &Principal) -> Option<String> {
        let mut once = self.once.lock().unwrap();
        if !once.get(state).is_some_and(|p| &p.by == by) {
            return None;
        }
        once.remove(state).map(|p| p.purpose)
    }

    async fn exchange_once(&self, p: Once, code: &str, now: u64) -> anyhow::Result<OnceToken> {
        if now >= p.started + FLOW_SECS {
            anyhow::bail!("the consent took longer than 10 minutes; start again");
        }
        let body = form_urlencoded::Serializer::new(String::new())
            .append_pair("grant_type", "authorization_code")
            .append_pair("code", code)
            .append_pair("redirect_uri", &p.client.redirect_uri)
            .append_pair("client_id", &p.client.client_id)
            .append_pair("client_secret", &p.client.client_secret)
            .append_pair("code_verifier", &p.verifier)
            .finish();
        let fresh = token_request(&self.http, &p.token_url, body, now)
            .await
            .map_err(|e| anyhow::anyhow!("the sign-in was not accepted: {e}"))?;
        // Google lists what was granted; a provider that does not grants all.
        if !fresh.scopes.is_empty()
            && let Some(m) = p.scopes.iter().find(|s| !fresh.scopes.contains(s))
        {
            // Of no use, so not left alive.
            if let Some(url) = &p.revoke_url
                && let Err(e) =
                    revoke(&self.http, url, &fresh.access_token, "access_token", None).await
            {
                tracing::warn!("revoking a consent's token it could not use: {e:#}");
            }
            anyhow::bail!(
                "the consent did not allow {m}, which this needs; start again and allow it"
            );
        }
        Ok(OnceToken {
            access_token: fresh.access_token,
            purpose: p.purpose,
        })
    }

    /// Starts making a GitHub App from its manifest and returns the state
    /// GitHub sends back with the code. GitHub allows an hour; dine, as
    /// for any sign-in, `FLOW_SECS`.
    pub fn begin_manifest(&self, by: Principal, now: u64) -> anyhow::Result<String> {
        let state = random_b64(32)?;
        let mut m = self.manifests.lock().unwrap();
        m.retain(|_, (_, started)| now < *started + FLOW_SECS);
        if m.len() >= MAX_FLOWS {
            anyhow::bail!(
                "too many GitHub Apps are being made at once; try again in a few minutes"
            );
        }
        m.insert(state.clone(), (by, now));
        Ok(state)
    }

    /// Whether `state` is a manifest flow; if so it is used up, and it
    /// must have been begun by `by` within `FLOW_SECS`.
    pub fn take_manifest(
        &self,
        state: &str,
        by: &Principal,
        now: u64,
    ) -> Option<anyhow::Result<()>> {
        let (who, started) = self.manifests.lock().unwrap().remove(state)?;
        Some(if &who != by {
            Err(anyhow::anyhow!(
                "this GitHub App was started by someone else; start again"
            ))
        } else if now >= started + FLOW_SECS {
            Err(anyhow::anyhow!(
                "making the GitHub App took longer than 10 minutes; start again"
            ))
        } else {
            Ok(())
        })
    }

    /// Starts a flow and returns the provider address to send the browser
    /// to. `now` is Unix seconds.
    pub fn begin(&self, b: Begin<'_>, now: u64) -> anyhow::Result<String> {
        if b.redirect_uri != b.client.redirect_uri {
            anyhow::bail!(
                "this app's address ({}) is not the redirect URI set for the {} client ({}); set the client again from this address",
                b.redirect_uri,
                b.provider.name,
                b.client.redirect_uri
            );
        }
        let scopes = b
            .provider
            .request_scopes(&b.scopes)
            .map_err(anyhow::Error::msg)?;
        let state = random_b64(32)?;
        let verifier = random_b64(32)?;
        let challenge = data_encoding::BASE64URL_NOPAD.encode(&Sha256::digest(verifier.as_bytes()));
        let mut q = form_urlencoded::Serializer::new(String::new());
        q.append_pair("response_type", "code")
            .append_pair("client_id", &b.client.client_id)
            .append_pair("redirect_uri", &b.client.redirect_uri)
            .append_pair("scope", &scopes.join(" "))
            .append_pair("state", &state)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256");
        // A new connection may pick another account; a reconnect starts on its own.
        let mut params = b.provider.auth_params.clone();
        match (&b.reconnect, &b.provider.identity.hint_param) {
            (Some((_, account)), Some(hint)) => {
                params.insert(hint.clone(), account.clone());
            }
            (Some(_), None) => {}
            (None, hint) => {
                params.extend(b.provider.new_account_params.clone());
                if let (Some(account), Some(hint)) = (&b.account, hint) {
                    params.insert(hint.clone(), account.clone());
                }
            }
        }
        for (k, v) in &params {
            q.append_pair(k, v);
        }
        let url = format!("{}?{}", b.provider.auth_url, q.finish());
        // Which client a sign-in used, for when the provider turns it down (never the secret).
        tracing::info!(
            provider = %b.provider.id,
            client = %b.client.label,
            client_id = %dine_proto::masked(&b.client.client_id),
            reconnect = b.reconnect.is_some(),
            "connect begin"
        );
        let mut flows = self.flows.lock().unwrap();
        flows.retain(|_, p| now < p.started + FLOW_SECS);
        if flows.len() >= MAX_FLOWS
            && let Some(oldest) = flows
                .iter()
                .min_by_key(|(_, p)| p.started)
                .map(|(k, _)| k.clone())
        {
            flows.remove(&oldest);
        }
        flows.insert(
            state,
            Pending {
                provider: b.provider.clone(),
                client: b.client.clone(),
                verifier,
                by: b.by,
                reconnect: b.reconnect,
                started: now,
            },
        );
        Ok(url)
    }

    /// Takes flow `state`: once, only for whoever began it, within
    /// `FLOW_SECS`. Any attempt uses it up, so a leaked state is tried once.
    fn take(&self, state: &str, by: &Principal, now: u64) -> anyhow::Result<Pending> {
        let Some(p) = self.flows.lock().unwrap().remove(state) else {
            anyhow::bail!(
                "this connection is not one this machine started, or it was finished already; start again"
            );
        };
        if &p.by != by {
            anyhow::bail!("this connection was started by someone else; start again");
        }
        if now >= p.started + FLOW_SECS {
            anyhow::bail!("this connection took longer than 10 minutes; start again");
        }
        Ok(p)
    }

    /// Forgets flow `state`, when the provider refused with `error` (`access_denied`),
    /// and says which client it went through.
    pub fn cancel(&self, state: &str, by: &Principal, error: &str) -> Option<Via> {
        let mut flows = self.flows.lock().unwrap();
        if !flows.get(state).is_some_and(|p| &p.by == by) {
            return None;
        }
        let p = flows.remove(state)?;
        tracing::warn!(
            provider = %p.provider.id,
            client = %p.client.label,
            client_id = %dine_proto::masked(&p.client.client_id),
            outcome = %error,
            "connect finish"
        );
        Some(p.via())
    }

    /// Exchanges the provider's `code` for flow `state` and returns the
    /// credential to store: named for the account and the scopes granted
    /// (a new one still goes through `place`), or the reconnected one's name.
    pub async fn finish(
        &self,
        state: &str,
        code: &str,
        by: &Principal,
        now: u64,
    ) -> anyhow::Result<Finished> {
        let p = self.take(state, by, now)?;
        let done = self.exchange(&p, code, now).await;
        match &done {
            Ok(f) => tracing::info!(
                provider = %p.provider.id,
                client = %p.client.label,
                client_id = %dine_proto::masked(&p.client.client_id),
                outcome = "connected",
                name = %f.credential.name,
                "connect finish"
            ),
            Err(e) => tracing::warn!(
                provider = %p.provider.id,
                client = %p.client.label,
                client_id = %dine_proto::masked(&p.client.client_id),
                outcome = %e,
                "connect finish"
            ),
        }
        done
    }

    async fn exchange(&self, p: &Pending, code: &str, now: u64) -> anyhow::Result<Finished> {
        let body = form_urlencoded::Serializer::new(String::new())
            .append_pair("grant_type", "authorization_code")
            .append_pair("code", code)
            .append_pair("redirect_uri", &p.client.redirect_uri)
            .append_pair("client_id", &p.client.client_id)
            .append_pair("client_secret", &p.client.client_secret)
            .append_pair("code_verifier", &p.verifier)
            .finish();
        let fresh = token_request(&self.http, &p.provider.token_url, body, now)
            .await
            .map_err(|e| anyhow::anyhow!("{} did not accept the sign-in: {e}", p.provider.name))?;
        let refresh_token = fresh.refresh_token.clone().ok_or_else(|| {
            anyhow::anyhow!(
                "{} sent no refresh token, so the machine could not keep the connection; remove this app's access in your {} account settings and connect again",
                p.provider.name,
                p.provider.name
            )
        })?;
        if p.provider.scope_ids(&fresh.scopes).is_empty() {
            anyhow::bail!(
                "you allowed none of the access asked for on {}'s consent screen; connect again and tick what the agent needs",
                p.provider.name
            );
        }
        let (account, avatar) = self.account(&p.provider, &fresh.access_token).await?;
        let name = match &p.reconnect {
            Some((name, was)) if was != &account => anyhow::bail!(
                "you signed in as {account}, but this connection is {was}; reconnect with {was}"
            ),
            Some((name, _)) => name.clone(),
            None => base_name(
                &p.provider,
                &account,
                &fresh.scopes,
                &crate::scope::Scope::of(&p.by)
                    .stored_name("")
                    .map_err(anyhow::Error::msg)?,
            ),
        };
        Ok(Finished {
            reconnect: p.reconnect.is_some(),
            credential: credential(
                &p.provider,
                &p.client,
                name,
                account,
                avatar,
                refresh_token,
                fresh,
            ),
        })
    }

    /// Whose account the access token is, and its picture when the
    /// provider gives one, from the provider's identity endpoint.
    async fn account(
        &self,
        p: &Provider,
        access_token: &str,
    ) -> anyhow::Result<(String, Option<String>)> {
        let failed = || anyhow::anyhow!("could not find out which {} account this is", p.name);
        let r = self
            .http
            .get(&p.identity.url)
            .bearer_auth(access_token)
            .timeout(std::time::Duration::from_secs(20))
            .send()
            .await
            .map_err(|_| failed())?;
        if !r.status().is_success() {
            return Err(failed());
        }
        let bytes = crate::avatar::capped(r, 64 * 1024)
            .await
            .ok_or_else(failed)?;
        let v: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| failed())?;
        // A field starting with `/` is a JSON pointer (Cloudflare's
        // `/result/email`); anything else is a top-level key.
        let at = |f: &str| match f.starts_with('/') {
            true => v.pointer(f),
            false => v.get(f),
        };
        let account = at(&p.identity.field)
            .and_then(|a| a.as_str())
            .map(str::trim)
            .filter(|a| !a.is_empty() && a.len() <= 254 && !a.contains(['\n', '\r', '\0']))
            .map(str::to_owned)
            .ok_or_else(failed)?;
        // Never guaranteed; an account without one shows its initial.
        let url = p
            .identity
            .picture
            .as_ref()
            .and_then(|f| at(f))
            .and_then(|u| u.as_str())
            .filter(|u| u.starts_with("https://"));
        let avatar = match url {
            Some(u) => crate::avatar::picture(&self.http, &crate::avatar::sized(u)).await,
            None => None,
        };
        Ok((account, avatar))
    }
}

/// What `Connector::finish` got: the credential to store, and whether it
/// signs an existing connection in again (stored under its name as it is)
/// or is new (placed with `place`).
#[derive(Debug)]
pub struct Finished {
    pub credential: Credential,
    pub reconnect: bool,
}

/// Lower-case letters and digits, every other run of characters one `-`.
fn slug(s: &str) -> String {
    let mut out = String::new();
    for c in s.to_lowercase().chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            out.push(c);
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_owned()
}

/// The vault name a new connection of `account` with `scopes` (catalogue
/// ids) at `p` starts from, after `prefix` (a person's own, or none):
/// `google-alice-example-com-gmail-read`. Within the vault's 40
/// characters, the account part is shortened first.
pub fn base_name(p: &Provider, account: &str, scopes: &[String], prefix: &str) -> String {
    let access = p
        .scope_ids(scopes)
        .iter()
        .map(|id| slug(&id.replace(".readonly", ".read")))
        .collect::<Vec<_>>()
        .join("-");
    vault_name(&p.id, account, &access, prefix)
}

/// `{prefix}{provider}-{account}-{access}` within the vault's 40
/// characters, the account part shortened first.
pub(crate) fn vault_name(provider: &str, account: &str, access: &str, prefix: &str) -> String {
    let room = 40usize.saturating_sub(prefix.len());
    let mut who = slug(account);
    let fixed = provider.len() + access.len() + 2;
    if fixed + who.len() > room {
        who.truncate(room.saturating_sub(fixed).max(4));
        who = who.trim_end_matches('-').to_owned();
    }
    let mut name = format!("{provider}-{who}-{access}");
    name.truncate(room);
    format!("{prefix}{}", name.trim_end_matches('-'))
}

/// The catalogue scopes a credential holds, sorted, to compare connections.
fn access_of(c: &Credential) -> Vec<String> {
    if let Some(scope) = c.connection.as_ref().and_then(|x| x.token_scope.clone()) {
        return vec![scope];
    }
    let (Some(conn), Some(o)) = (&c.connection, &c.oauth) else {
        return Vec::new();
    };
    let mut ids = dine_proto::connectors::provider(&conn.provider)
        .map(|p| p.scope_ids(&o.scopes))
        .unwrap_or_default();
    ids.sort();
    ids
}

/// `new` in place of connection `was`: under its name, keeping the name its
/// person gave it, and its picture when the provider sent none this time.
pub fn carry(was: &Credential, mut new: Credential) -> Credential {
    new.name = was.name.clone();
    if let (Some(w), Some(n)) = (&was.connection, new.connection.as_mut()) {
        n.label = w.label.clone();
        if n.avatar.is_none() {
            n.avatar = w.avatar.clone();
        }
    }
    new
}

/// Where a new connection goes among `existing` credentials: onto the
/// connection under `prefix` of the same provider, account and access,
/// which it updates in place (its name and the name its person gave it are
/// kept); otherwise under its own name, numbered when that is taken. A
/// credential that is another one is never replaced.
pub fn place(existing: &[Credential], mut new: Credential, prefix: &str) -> Credential {
    let Some(conn) = new.connection.clone() else {
        return new;
    };
    let same = existing.iter().find(|c| {
        c.name.starts_with(prefix)
            && (prefix.is_empty() == !crate::scope::is_tagged(&c.name))
            && c.connection.as_ref().is_some_and(|x| {
                x.provider == conn.provider
                    && x.account.eq_ignore_ascii_case(&conn.account)
                    // Another token of the same account is a connection of its own.
                    && (x.token_id.is_none() || conn.token_id.is_none() || x.token_id == conn.token_id)
            })
            && access_of(c) == access_of(&new)
    });
    if let Some(c) = same {
        return carry(c, new);
    }
    if existing.iter().any(|c| c.name == new.name) {
        new.name = numbered(existing, &new.name);
    }
    new
}

/// `base` numbered from 2 (`base-2`, `base-3`, ...), the first no
/// credential among `existing` has, within the vault's 40 characters.
pub fn numbered(existing: &[Credential], base: &str) -> String {
    let taken = |n: &str| existing.iter().any(|c| c.name == n);
    (2..)
        .map(|n| {
            let tail = format!("-{n}");
            let mut head = base.to_owned();
            head.truncate(40 - tail.len());
            format!("{}{tail}", head.trim_end_matches('-'))
        })
        .find(|n| !taken(n))
        .expect("a free name")
}

fn credential(
    p: &Provider,
    c: &Client,
    name: String,
    account: String,
    avatar: Option<String>,
    refresh_token: String,
    fresh: Fresh,
) -> Credential {
    Credential {
        name,
        env: p.env.clone(),
        hosts: p.hosts_for(&fresh.scopes),
        value: fresh.access_token,
        headers: vec![p.header.clone()],
        connection: Some(Connection {
            provider: p.id.clone(),
            account,
            avatar,
            client: Some(c.id.clone()),
            ..Default::default()
        }),
        oauth: Some(Refresh {
            token_url: p.token_url.clone(),
            client_id: c.client_id.clone(),
            client_secret: c.client_secret.clone(),
            refresh_token,
            scopes: fresh.scopes,
            expires: fresh.expires,
            error: None,
            refused: false,
            renewed: Some(crate::daemon::now()),
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// Whether connection `c` came through `client` of `provider`: as it
/// recorded, or, stored before connections recorded their client, by the
/// client ID its refresh uses.
pub fn uses(c: &Credential, provider: &str, client: &Client) -> bool {
    let Some(conn) = c.connection.as_ref().filter(|x| x.provider == provider) else {
        return false;
    };
    match &conn.client {
        Some(id) => *id == client.id,
        None => c
            .oauth
            .as_ref()
            .is_some_and(|o| o.client_id == client.client_id),
    }
}

/// Revokes `token` at `url` (RFC 7009), a token of kind `hint`
/// (`refresh_token`, `access_token`), authenticating as `client` (id,
/// secret) when given, as a confidential client must. Only a 400
/// `invalid_token` (the provider no longer knows it) counts as already
/// revoked; any other refusal leaves the token possibly working.
pub async fn revoke(
    http: &reqwest::Client,
    url: &str,
    token: &str,
    hint: &str,
    client: Option<(&str, &str)>,
) -> anyhow::Result<()> {
    let body = {
        let mut f = form_urlencoded::Serializer::new(String::new());
        f.append_pair("token", token)
            .append_pair("token_type_hint", hint);
        if let Some((id, secret)) = client {
            f.append_pair("client_id", id);
            // A public client (ChatGPT for Codex) has none to send.
            if !secret.is_empty() {
                f.append_pair("client_secret", secret);
            }
        }
        f.finish()
    };
    let r = http
        .post(url)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(body)
        .timeout(std::time::Duration::from_secs(20))
        .send()
        .await
        .map_err(|_| anyhow::anyhow!("the provider could not be reached to revoke the token"))?;
    let status = r.status().as_u16();
    if (200..=299).contains(&status) {
        return Ok(());
    }
    let body = crate::avatar::capped(r, 16 * 1024)
        .await
        .unwrap_or_default();
    let error = serde_json::from_slice::<serde_json::Value>(&body)
        .ok()
        .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_owned))
        .filter(|e| e.len() <= 64 && e.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
    match (status, error.as_deref()) {
        (400, Some("invalid_token")) => Ok(()),
        (s, Some(e)) => {
            anyhow::bail!("the provider answered HTTP {s} ({e}) when asked to revoke the token")
        }
        (s, None) => anyhow::bail!("the provider answered HTTP {s} when asked to revoke the token"),
    }
}

/// A provider's OAuth clients, the first the default. Reads the single
/// client an older dine kept per provider as a list of it alone, labelled
/// `Default`, so nothing set before is lost.
#[derive(Clone, Default, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(transparent)]
pub struct ClientList(pub Vec<Client>);

impl<'de> serde::Deserialize<'de> for ClientList {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(serde::Deserialize)]
        #[serde(untagged)]
        enum Stored {
            Many(Vec<Client>),
            One(Client),
        }
        let mut list = match Stored::deserialize(d)? {
            Stored::Many(v) => v,
            Stored::One(c) => vec![c],
        };
        for c in list.iter_mut().filter(|c| c.id.is_empty()) {
            c.id = DEFAULT_ID.into();
            if c.label.is_empty() {
                c.label = DEFAULT_LABEL.into();
            }
        }
        Ok(ClientList(list))
    }
}

/// What `ClientList::merge` did with a client.
pub enum Merged {
    /// It is in the list: it was already, or was added.
    Kept,
    /// Its client ID is in the list with another secret or redirect URI.
    Clash(Client),
}

impl ClientList {
    /// Whether it has `c`: the same client ID, secret and redirect URI.
    pub fn holds(&self, c: &Client) -> bool {
        self.0.iter().any(|h| {
            h.client_id == c.client_id
                && h.client_secret == c.client_secret
                && h.redirect_uri == c.redirect_uri
        })
    }

    /// Takes in `c`, from machine `from`: a client ID not in the list is
    /// added after the others, under a label and id of its own.
    pub fn merge(&mut self, mut c: Client, from: &str) -> Merged {
        if self.holds(&c) {
            return Merged::Kept;
        }
        if self.0.iter().any(|h| h.client_id == c.client_id) {
            return Merged::Clash(c);
        }
        if self
            .0
            .iter()
            .any(|h| h.label.eq_ignore_ascii_case(&c.label))
        {
            c.label = format!("{} ({from})", c.label);
        }
        c.id = fresh_id(&self.0, &c.id);
        self.0.push(c);
        Merged::Kept
    }
}

/// `base`, or `base-2`, `base-3`..., whichever no client in `list` has.
fn fresh_id(list: &[Client], base: &str) -> String {
    let base = match slug(base) {
        s if s.is_empty() => "client".to_owned(),
        s => s,
    };
    let mut id = base.clone();
    for n in 2.. {
        if !list.iter().any(|c| c.id == id) {
            break;
        }
        id = format!("{base}-{n}");
    }
    id
}

/// Every provider's clients, by provider id.
pub type ClientSets = HashMap<String, ClientList>;

const DEFAULT_ID: &str = "default";
const DEFAULT_LABEL: &str = "Default";

/// The owners' OAuth clients, several per provider, sealed in the control
/// plane's database. A worker has none.
pub struct Clients {
    db: Option<std::sync::Arc<crate::state::Db>>,
}

/// Their name among the database's secrets.
pub const CLIENTS_SECRET: &str = "connector-clients";

fn ok_value(v: &str) -> bool {
    !v.is_empty() && v.len() <= 1024 && !v.chars().any(char::is_whitespace)
}

impl Clients {
    pub fn on(db: std::sync::Arc<crate::state::Db>) -> Clients {
        Clients { db: Some(db) }
    }

    pub fn elsewhere() -> Clients {
        Clients { db: None }
    }

    pub fn all(&self) -> ClientSets {
        let Some(db) = &self.db else {
            return HashMap::new();
        };
        match db.secret_get(CLIENTS_SECRET) {
            Ok(Some(s)) => serde_json::from_str(&s).unwrap_or_else(|e| {
                tracing::error!("reading the connector clients: {e}");
                HashMap::new()
            }),
            Ok(None) => HashMap::new(),
            Err(e) => {
                tracing::error!("reading the connector clients: {e}");
                HashMap::new()
            }
        }
    }

    /// `provider`'s clients, the default first.
    pub fn list(&self, provider: &str) -> Vec<Client> {
        self.all().remove(provider).map(|l| l.0).unwrap_or_default()
    }

    /// Client `id` of `provider`, or its default when `id` is `None`.
    pub fn get(&self, provider: &str, id: Option<&str>) -> Option<Client> {
        let mut list = self.list(provider).into_iter();
        match id {
            None => list.next(),
            Some(id) => list.find(|c| c.id == id),
        }
    }

    /// Adds a client to `provider` under `label` (only the first may go
    /// without one: it is `Default`) and returns it with its new id.
    pub fn add(
        &self,
        provider: &Provider,
        label: Option<String>,
        client_id: String,
        client_secret: String,
        redirect_uri: String,
    ) -> anyhow::Result<Client> {
        let mut all = self.all();
        let list = &mut all.entry(provider.id.clone()).or_default().0;
        let label = match label.map(|l| l.trim().to_owned()) {
            Some(l) => l,
            None if list.is_empty() => DEFAULT_LABEL.to_owned(),
            None => anyhow::bail!(
                "{} has a client already: give this one a label, e.g. Work",
                provider.name
            ),
        };
        check_label(list, &label, None)?;
        check(&client_id, &client_secret, &redirect_uri)?;
        let c = Client {
            id: fresh_id(list, &label),
            label,
            client_id,
            client_secret,
            redirect_uri,
        };
        list.push(c.clone());
        self.save(&all)?;
        Ok(c)
    }

    /// Sets client `id` of `provider` again; `secret` `None` keeps its own.
    pub fn update(
        &self,
        provider: &str,
        id: &str,
        client_id: String,
        secret: Option<String>,
        redirect_uri: String,
    ) -> anyhow::Result<()> {
        let mut all = self.all();
        let c = find_mut(&mut all, provider, id)?;
        let secret = secret.unwrap_or_else(|| c.client_secret.clone());
        check(&client_id, &secret, &redirect_uri)?;
        c.client_id = client_id;
        c.client_secret = secret;
        c.redirect_uri = redirect_uri;
        self.save(&all)
    }

    pub fn rename(&self, provider: &str, id: &str, label: &str) -> anyhow::Result<()> {
        let mut all = self.all();
        let label = label.trim().to_owned();
        check_label(
            all.get(provider).map(|l| l.0.as_slice()).unwrap_or(&[]),
            &label,
            Some(id),
        )?;
        find_mut(&mut all, provider, id)?.label = label;
        self.save(&all)
    }

    pub fn remove(&self, provider: &str, id: &str) -> anyhow::Result<()> {
        let mut all = self.all();
        find_mut(&mut all, provider, id)?;
        if let Some(l) = all.get_mut(provider) {
            l.0.retain(|c| c.id != id);
            if l.0.is_empty() {
                all.remove(provider);
            }
        }
        self.save(&all)
    }

    /// dine's own client `name` (`Provider::builtin_client`), once taken.
    pub fn builtin(&self, name: &str) -> Option<Client> {
        let db = self.db.as_ref()?;
        let s = db.secret_get(&format!("builtin-client-{name}")).ok()??;
        serde_json::from_str(&s).ok()
    }

    /// Keeps dine's own client `name`, sealed like the owner's clients.
    pub fn set_builtin(&self, name: &str, c: &Client) -> anyhow::Result<()> {
        let db = self
            .db
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("connectors are kept on the fleet's control plane"))?;
        db.secret_put(
            &format!("builtin-client-{name}"),
            &serde_json::to_string(c)?,
        )?;
        Ok(())
    }

    fn save(&self, all: &ClientSets) -> anyhow::Result<()> {
        let db = self
            .db
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("connectors are kept on the fleet's control plane"))?;
        db.secret_put(CLIENTS_SECRET, &serde_json::to_string(all)?)?;
        Ok(())
    }
}

fn find_mut<'a>(
    all: &'a mut ClientSets,
    provider: &str,
    id: &str,
) -> anyhow::Result<&'a mut Client> {
    all.get_mut(provider)
        .and_then(|l| l.0.iter_mut().find(|c| c.id == id))
        .ok_or_else(|| anyhow::anyhow!("{provider} has no OAuth client {id}"))
}

fn check(client_id: &str, secret: &str, redirect_uri: &str) -> anyhow::Result<()> {
    if !ok_value(client_id) {
        anyhow::bail!("the client ID is empty or has spaces");
    }
    if !ok_value(secret) {
        anyhow::bail!("the client secret is empty or has spaces");
    }
    if !dine_proto::connectors::valid_redirect_uri(redirect_uri) {
        anyhow::bail!(
            "the redirect URI must be this app's https:// address ending in {}",
            dine_proto::connectors::CALLBACK_PATH
        );
    }
    Ok(())
}

/// A label is 1 to 40 characters on one line, unlike the other clients'.
fn check_label(list: &[Client], label: &str, except: Option<&str>) -> anyhow::Result<()> {
    if label.is_empty() || label.chars().count() > 40 || label.chars().any(char::is_control) {
        anyhow::bail!("a client's label is 1 to 40 characters on one line");
    }
    if let Some(c) = list
        .iter()
        .find(|c| Some(c.id.as_str()) != except && c.label.eq_ignore_ascii_case(label))
    {
        anyhow::bail!("there is a client labelled {} already", c.label);
    }
    Ok(())
}

/// A connection to API token provider `p` with `token`, which its owner
/// made in the service with `scope`. When the service can say whose token
/// it is, dined asks it first: a refused token, or one whose scope is not
/// the one picked, is not kept, so the access shown in dine is the token's
/// own. Cloudflare is asked whether the token is active and what it
/// reaches (`cloudflare::reach`). `label` is the name its person gives
/// it. The name starts after `prefix` (a person's own, or none) and is
/// placed among existing credentials by `place`.
pub async fn token_connection(
    http: &reqwest::Client,
    p: &dine_proto::connectors::TokenProvider,
    token: &str,
    scope: &str,
    label: Option<&str>,
    prefix: &str,
    now: u64,
) -> anyhow::Result<Credential> {
    let token = token.trim();
    if token.is_empty() || token.len() > 4096 || !token.bytes().all(|b| b.is_ascii_graphic()) {
        anyhow::bail!("paste the {} token: one line, no spaces", p.name);
    }
    let Some(picked) = p.scope(scope) else {
        anyhow::bail!("{} has no token scope {scope}", p.name);
    };
    let label = label.map(str::trim).filter(|l| !l.is_empty());
    if label.is_some_and(|l| l.chars().count() > 80 || l.contains(char::is_control)) {
        anyhow::bail!("a connection's name is at most 80 characters on one line");
    }
    let reach = match p.id.as_str() {
        "cloudflare" => crate::cloudflare::reach(http, p, token, now).await?,
        // Whose token it is, which Slack says only to its own method.
        "slack" => {
            let (team, words) = crate::slack::whose(http, token).await?;
            crate::cloudflare::Reach {
                accounts: vec![dine_proto::connectors::Reached {
                    id: team,
                    name: words,
                    account: None,
                }],
                ..Default::default()
            }
        }
        // The account, and the numbers it can send texts from: the first is
        // the one texts go from.
        "twilio" => {
            let (sid, name, numbers) = crate::twilio::whose(http, token).await?;
            crate::cloudflare::Reach {
                accounts: vec![dine_proto::connectors::Reached {
                    id: sid,
                    name,
                    account: None,
                }],
                zones: numbers
                    .into_iter()
                    .map(|n| dine_proto::connectors::Reached {
                        id: n,
                        name: "SMS".into(),
                        account: None,
                    })
                    .collect(),
                ..Default::default()
            }
        }
        _ => Default::default(),
    };
    let account = match &p.check {
        None => label
            .map(str::to_owned)
            .or_else(|| reach.accounts.first().map(|a| a.name.clone()))
            .unwrap_or_else(|| p.name.clone()),
        Some(check) => {
            let r = http
                .get(&check.url)
                .header(&p.header, p.format.replace("{token}", token))
                .timeout(std::time::Duration::from_secs(20))
                .send()
                .await
                .map_err(|_| {
                    anyhow::anyhow!(
                        "{} could not be reached from this machine to check the token",
                        p.name
                    )
                })?;
            match r.status().as_u16() {
                200..=299 => {}
                401 | 403 => anyhow::bail!(
                    "{} refused the token: it may be revoked, expired or mistyped",
                    p.name
                ),
                404 => anyhow::bail!(
                    "{} does not accept API tokens at this address yet: update it",
                    p.name
                ),
                s => anyhow::bail!("{} answered HTTP {s} when asked about the token", p.name),
            }
            let v: serde_json::Value = r
                .bytes()
                .await
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok())
                .ok_or_else(|| anyhow::anyhow!("{} did not say whose token it is", p.name))?;
            let field = |ptr: &str| v.pointer(ptr).and_then(|x| x.as_str()).map(str::to_owned);
            let said = field(&check.scope_pointer).unwrap_or_default();
            if said != picked.id {
                let words = p.scope(&said).map_or(said.as_str(), |s| s.label.as_str());
                anyhow::bail!(
                    "this token is {words} in {}, not {}: make a token with the access you want",
                    p.name,
                    picked.label
                );
            }
            field(&check.account_pointer)
                .map(|a| a.trim().to_owned())
                .filter(|a| {
                    !a.is_empty() && a.chars().count() <= 80 && !a.contains(char::is_control)
                })
                .unwrap_or_else(|| p.name.clone())
        }
    };
    Ok(Credential {
        name: vault_name(&p.id, &account, &slug(&picked.id), prefix),
        env: p.env.clone(),
        hosts: p.hosts.clone(),
        value: token.to_owned(),
        headers: vec![p.header.clone()],
        grant_by_default: Some(false),
        stored: Some(now),
        connection: Some(Connection {
            provider: p.id.clone(),
            account,
            label: label.map(str::to_owned),
            token_scope: Some(picked.id.clone()),
            token_id: reach.token_id,
            accounts: reach.accounts,
            zones: reach.zones,
            expires: reach.expires,
            ..Default::default()
        }),
        ..Default::default()
    })
}

/// `when` as people read it: `2027-06-01 00:00 UTC`.
pub fn date(when: u64) -> String {
    i64::try_from(when)
        .ok()
        .and_then(|s| jiff::Timestamp::from_second(s).ok())
        .map(|t| t.strftime("%Y-%m-%d %H:%M UTC").to_string())
        .unwrap_or_else(|| "an unknown date".into())
}

/// The skills a sandbox granted `granted` (credential names) gets:
/// `dine-connectors`, listing every granted credential but an agent's own
/// sign-in (what it is, where it goes, the variable holding its placeholder
/// and how to send it), and one per token connection, `dine-<provider>`,
/// with the service's rules and endpoints. `described`: per token provider,
/// the endpoints its own API description lists (`openapi_endpoints`), when
/// the machine could read it; else the catalogue's. Never a secret.
pub fn agent_skills(
    granted: &[String],
    vault: &[Credential],
    described: &std::collections::BTreeMap<String, Vec<String>>,
) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut entries: Vec<(String, String)> = Vec::new();
    let sign_in: Vec<&str> = crate::presets::sign_in_envs().collect();
    // The kinds an account was listed of so far: the first of each is
    // the default its tools use when none is named.
    let mut kinds: Vec<&str> = Vec::new();
    for c in granted
        .iter()
        .filter_map(|n| vault.iter().find(|c| &c.name == n))
    {
        if sign_in.contains(&c.env.as_str()) {
            continue;
        }
        let kind = match &c.cloud {
            Some(spec) => spec.provider(),
            None => c.env.as_str(),
        };
        let first = !kinds.contains(&kind);
        kinds.push(kind);
        let (title, body) = connector_entry(c, first);
        entries.push((title, body));
        let Some(conn) = &c.connection else { continue };
        let (Some(scope), Some(p)) = (
            &conn.token_scope,
            dine_proto::connectors::token_provider(&conn.provider),
        ) else {
            continue;
        };
        let name = format!("dine-{}", p.id);
        if out.iter().any(|(n, _)| *n == name) {
            continue;
        }
        let access = p.capabilities(scope)[0].words();
        let endpoints = described
            .get(&p.id)
            .filter(|e| !e.is_empty())
            .unwrap_or(&p.endpoints);
        let (whence, list) = match described.get(&p.id).is_some_and(|e| !e.is_empty()) {
            true => ("as its API description says", endpoints),
            false if p.api_description.is_some() => {
                ("the main ones; the API description has the rest", endpoints)
            }
            false => ("the main ones", endpoints),
        };
        let mut body = format!(
            "---\nname: {name}\ndescription: Use {} through its API ({access}) at {}. Use when a task needs the owner's {} data.\n---\n\n{}",
            p.name,
            p.base_url,
            p.name,
            p.instructions_for(scope, &c.env)
        );
        if !list.is_empty() {
            body.push_str(&format!("\n## Endpoints ({whence})\n\n"));
            for e in list {
                body.push_str(&format!("- {e}\n"));
            }
        }
        out.push((name, body));
    }
    if !entries.is_empty() {
        let names: Vec<&str> = entries.iter().map(|(t, _)| t.as_str()).collect();
        let mut body = format!(
            "---\nname: dine-connectors\ndescription: The accounts and services the owner gave this sandbox: {}. Read it before any task that needs the owner's data, accounts or services, and use these instead of asking for keys.\n---\n\n# What this sandbox was given\n\nEach variable below holds a placeholder, not the secret. The machine swaps in the real value only in the header named and only for the hosts listed, so send it exactly as shown. Never print, echo, log or write a variable or a header holding it, and never send it anywhere else. Ask the owner in dine for anything not listed here.\n",
            names.join(", ")
        );
        for (title, entry) in &entries {
            body.push_str(&format!("\n## {title}\n\n{entry}"));
        }
        out.insert(0, ("dine-connectors".into(), body));
    }
    out
}

/// One credential in `dine-connectors`: a title, then what it is and how
/// an agent uses it.
fn connector_entry(c: &Credential, first: bool) -> (String, String) {
    if let Some(k) = &c.ssh {
        let hosts = match k.hosts.is_empty() {
            true => "no hosts yet: it logs in nowhere".to_owned(),
            false => k.hosts.join(", "),
        };
        let e = format!(
            "- Logs in over SSH to: {hosts} ([user@]host[:port]; a range like 10.0.0.0/24 means any address in it).\n\
             - Use `ssh user@host` normally, for example `ssh -p 2222 git@nas.example.com uptime`, and git over SSH (`git clone git@host:team/repo.git`). There is no SSH variable: the key is not in this sandbox and never will be. dine makes the login on its host and relays the command's input and output.\n\
             - So `ssh` here takes only a destination, `-p`, `-l`, `-t` and a command: no port forwarding (`-L`, `-R`, `-D`), agent forwarding (`-A`), jump hosts (`-J`), identity files (`-i`) or `-o` options, and no scp or sftp.\n\
             - A host outside the list is refused. The first login to a host pins its host key; if a host's key changes, logins to it are refused until the owner pins it again.\n\
             - Every signature is logged, with this sandbox and the host, for the owner to see.\n"
        );
        return (format!("SSH key {}", k.label), e);
    }
    if let Some(d) = &c.db {
        let name = match crate::scope::is_tagged(&c.name) {
            true => &c.name[11..],
            false => c.name.as_str(),
        };
        let var = crate::vault::db_url_var(name);
        let mut guard =
            match d.read_only {
                true => "read-only: only SELECT, SHOW and EXPLAIN run; anything else is refused"
                    .to_owned(),
                false => "agents may write, so be careful and ask the owner before changing data"
                    .to_owned(),
            };
        if let Some(ms) = d.statement_timeout_ms {
            guard.push_str(&format!(
                "; a statement is cancelled after {} s",
                ms.div_ceil(1000)
            ));
        }
        let e = format!(
            "- The Postgres database `{}` as `{}` ({guard}).\n- Connect with `psql \"${var}\"`, or give `${var}` to any Postgres client or library; `$DATABASE_URL` and libpq's `PG*` variables name the first database granted. They are in `/etc/profile.d/dine-databases.sh`, which login shells read.\n- The URL points at dined on 127.0.0.1:7484, which logs in to the database itself; its password is a placeholder that works only from this sandbox. Never print it or write it into a file you share.\n- Every session is in this sandbox's audit log, which the owner sees.\n",
            d.database, d.user,
        );
        return (format!("Postgres {name}"), e);
    }
    if let Some(p) = &c.plugin {
        let name = plain_name(&c.name);
        let e = format!(
            "- A login served by dine's `{}` credential plug-in, through dined.\n- Its URL is in a variable named after it (`*_URL_{}`), in `/etc/profile.d/dine-plugins.sh`, which login shells read; give it to the service's client or library.\n- The URL points at 127.0.0.1 in this sandbox. The plug-in on the host logs in to the service itself; the password in the URL is a placeholder that works only from this sandbox. Never print it or write it into a file you share.\n- The plug-in decides who you are and what you reach; commands that would change that are refused and end the session. Every session is in this sandbox's audit log, which the owner sees.\n",
            p.plugin,
            name.to_ascii_uppercase().replace('-', "_"),
        );
        return (format!("{} {name}", p.plugin), e);
    }
    if let Some(spec) = &c.cloud {
        return cloud_entry(&plain_name(&c.name), spec, first);
    }
    if let Some(k) = &c.kube {
        let ns = match k.namespaces.as_slice() {
            [] => "every namespace".to_owned(),
            n => format!("namespaces {} only", n.join(", ")),
        };
        let what = match k.read_only {
            true => format!(
                "{ns}, read-only (get, list, watch; no exec, attach, port-forward or proxy)"
            ),
            false => ns,
        };
        let context = match crate::scope::is_tagged(&c.name) {
            true => &c.name[11..],
            false => c.name.as_str(),
        };
        let e = format!(
            "- The Kubernetes cluster at {} (context `{}` in the owner's kubeconfig): {what}.\n- `kubectl`, `helm` and client libraries just work: `~/.kube/config` (else `~/.kube/dine-config`) has the context `{context}`, so `kubectl --context {context} get pods`. It points at dined on 127.0.0.1:7480, which logs in to the cluster itself; its token is a placeholder that works only from this sandbox.\n- Secrets cannot be read through it, and service account tokens and certificate requests are refused: create Secrets, do not read them back.\n- Every request is in this sandbox's audit log, which the owner sees.\n",
            k.server, k.context,
        );
        return (format!("Kubernetes {}", k.context), e);
    }
    let var = format!("`${}`", c.env);
    let hosts = c.hosts.join(", ");
    let header = |example: &str| match c.headers.as_slice() {
        [] => format!("- Send it in the header the service expects, for example `{example}`.\n"),
        hs => format!(
            "- Send it only in the `{}` header, for example `{example}`.\n",
            hs.join("` or `")
        ),
    };
    let conn = c.connection.as_ref();
    if let Some(p) = conn
        .and_then(|k| k.token_scope.as_ref().map(|s| (k, s)))
        .and_then(|(k, s)| dine_proto::connectors::token_provider(&k.provider).map(|p| (p, s)))
    {
        let (p, scope) = p;
        if let (Some(k), "cloudflare") = (conn, p.id.as_str()) {
            let who = k.label.as_deref().unwrap_or(&k.account);
            return (
                format!("{} · {who}", p.name),
                crate::cloudflare::entry(c, k, p, first),
            );
        }
        let example = format!(
            "{}: {}",
            p.header,
            p.format.replace("{token}", &format!("${}", c.env))
        );
        let mut e = format!(
            "- {}, {}.\n- Base URL: {}\n- Token: {var} ({}).\n- Send it only in the `{}` header: `{example}`.\n",
            p.name,
            p.capabilities(scope)[0]
                .words()
                .split(": ")
                .nth(1)
                .unwrap_or(""),
            p.base_url,
            conn.map_or("", |k| k.account.as_str()),
            p.header,
        );
        if let Some(d) = &p.api_description {
            e.push_str(&format!(
                "- API description: {d} (read it with the same header).\n"
            ));
        }
        e.push_str(&format!(
            "- How to use it, its rules and its endpoints: the `dine-{}` skill.\n",
            p.id
        ));
        return (
            format!(
                "{} ({})",
                p.name,
                p.capabilities(scope)[0]
                    .words()
                    .split(": ")
                    .nth(1)
                    .unwrap_or("")
            ),
            e,
        );
    }
    if c.env == "GOOGLE_WORKSPACE_CLI_TOKEN" || conn.is_some_and(|k| k.provider == "google") {
        let scopes: Vec<String> = c
            .oauth
            .as_ref()
            .map(|o| o.scopes.clone())
            .unwrap_or_default();
        let access = dine_proto::connectors::provider("google")
            .map(|p| p.describe(&scopes))
            .filter(|a| !a.is_empty());
        let account = conn
            .map(|k| k.account.clone())
            .or_else(|| c.identity.as_ref().and_then(|i| i.email.clone()));
        let who = account
            .as_ref()
            .map_or_else(String::new, |a| format!(" · {a}"));
        let what = [account.clone(), access.clone()]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(", ");
        let what = if what.is_empty() {
            what
        } else {
            format!(" ({what})")
        };
        let own = match crate::policy::account_var(c) {
            Some(v) => format!(
                "- Its own variable is `${v}`: `GOOGLE_WORKSPACE_CLI_TOKEN=\"${v}\" gws gmail users getProfile --params '{{\"userId\":\"me\"}}'` uses this account.{}\n",
                match first {
                    true => " It is the default: plain `gws` uses it.",
                    false => "",
                }
            ),
            None => String::new(),
        };
        let e = format!(
            "- A Google account{what}, reached through Google's APIs at {hosts}.\n{own}- Use the `gws` CLI, which reads {var} itself: `gws <service> <resource> <method>`. `gws gmail --help` lists Gmail's resources and methods, and `gws schema gmail.users.messages.list` shows a method's parameters, which go in `--params` as JSON.\n- With curl: `curl -H \"Authorization: Bearer ${}\" https://gmail.googleapis.com/gmail/v1/users/me/profile`.\n- Only what its scopes allow works; anything else answers 403.\n",
            c.env
        );
        return (format!("Google{who}"), e);
    }
    if c.hosts
        .iter()
        .any(|h| h == "github.com" || h == "api.github.com")
    {
        let e = format!(
            "- A GitHub token, for {hosts}.\n- `gh` reads {var} itself: `gh repo view OWNER/REPO`, `gh pr list`, `gh pr create --draft`, `gh api repos/OWNER/REPO`.\n- `git` over https to github.com uses it through a credential helper already set up: clone, fetch and push work as is.\n- It can do only what the token's own permissions allow.\n"
        );
        return ("GitHub".into(), e);
    }
    let e = format!(
        "- A credential named `{}`, for {hosts}.\n- Its value: {var}.\n{}",
        c.name,
        header(&format!("Authorization: Bearer ${}", c.env))
    );
    (c.name.clone(), e)
}

/// One line per operation of an OpenAPI document in block-style YAML, as
/// services write them: `GET /path: summary`. Read line by line (paths at
/// two spaces, methods at four, `summary` at six, folded or quoted), so no
/// YAML library is needed; anything else in the document is skipped.
pub fn openapi_endpoints(yaml: &str) -> Vec<String> {
    const METHODS: [&str; 7] = ["get", "put", "post", "delete", "patch", "head", "options"];
    let mut out = Vec::new();
    let (mut in_paths, mut path, mut method): (bool, Option<&str>, Option<&str>) =
        (false, None, None);
    let mut lines = yaml.lines().peekable();
    while let Some(line) = lines.next() {
        let indent = line.len() - line.trim_start().len();
        let text = line.trim();
        if text.is_empty() || text.starts_with('#') {
            continue;
        }
        if indent == 0 {
            in_paths = text == "paths:";
            continue;
        }
        if !in_paths {
            continue;
        }
        match indent {
            2 => (path, method) = (text.strip_suffix(':'), None),
            4 => method = text.strip_suffix(':').filter(|m| METHODS.contains(m)),
            6 => {
                let (Some(p), Some(m), Some(v)) = (path, method, text.strip_prefix("summary:"))
                else {
                    continue;
                };
                let v = v.trim();
                let summary = if matches!(v, ">" | ">-" | "|" | "|-") {
                    let mut parts = Vec::new();
                    while let Some(next) = lines.peek() {
                        let ni = next.len() - next.trim_start().len();
                        if next.trim().is_empty() || ni <= 6 {
                            break;
                        }
                        parts.push(next.trim());
                        lines.next();
                    }
                    parts.join(" ")
                } else {
                    v.trim_matches(['"', '\'']).to_owned()
                };
                out.push(format!(
                    "{} {}: {summary}",
                    m.to_ascii_uppercase(),
                    p.trim_matches(['"', '\''])
                ));
            }
            _ => {}
        }
    }
    out
}

/// Where `c`'s service describes its API, when its token may be sent
/// there: a host and header `c` itself lists, as when it was connected, so
/// a definition changed since never sends the token anywhere else.
fn description_for<'a>(
    c: &Credential,
    p: &'a dine_proto::connectors::TokenProvider,
) -> Option<&'a str> {
    let url = p.api_description.as_deref()?;
    let parsed = reqwest::Url::parse(url)
        .ok()
        .filter(|u| u.scheme() == "https")?;
    let host = parsed.host_str()?;
    let listed = c.hosts.iter().any(|h| h.eq_ignore_ascii_case(host))
        && c.headers.iter().any(|h| h.eq_ignore_ascii_case(&p.header));
    listed.then_some(url)
}

/// The endpoints each granted token connection's service describes itself,
/// read with its token from `api_description` (`openapi_endpoints`). A
/// service that does not answer in a few seconds is left out: its skill
/// lists the catalogue's endpoints instead.
pub async fn described_endpoints(
    http: &reqwest::Client,
    granted: &[String],
    vault: &[Credential],
) -> std::collections::BTreeMap<String, Vec<String>> {
    let mut out = std::collections::BTreeMap::new();
    for c in vault.iter().filter(|c| granted.contains(&c.name)) {
        let Some(p) = c
            .connection
            .as_ref()
            .filter(|k| k.token_scope.is_some())
            .and_then(|k| dine_proto::connectors::token_provider(&k.provider))
        else {
            continue;
        };
        let Some(url) = description_for(c, p) else {
            continue;
        };
        if out.contains_key(&p.id) {
            continue;
        }
        let got = async {
            let r = http
                .get(url)
                .header(&p.header, p.format.replace("{token}", &c.value))
                .timeout(std::time::Duration::from_secs(5))
                .send()
                .await?
                .error_for_status()?;
            r.text().await
        }
        .await;
        match got {
            Ok(text) => {
                let e = openapi_endpoints(&text);
                if !e.is_empty() {
                    out.insert(p.id.clone(), e);
                }
            }
            Err(e) => tracing::info!("reading {}'s API description: {e}", p.name),
        }
    }
    out
}

/// A cloud account in `dine-connectors`: what it is, and that the cloud's
/// own tools work as they are, through dined.
/// A vault name as people know it: a person's private prefix left off.
fn plain_name(name: &str) -> String {
    match crate::scope::is_tagged(name) {
        true => name[11..].to_owned(),
        false => name.to_owned(),
    }
}

/// `name` is the account's name without a private prefix; `first`, whether
/// it is the default account of its cloud in the sandbox.
fn cloud_entry(name: &str, spec: &dine_proto::cloud::CloudSpec, first: bool) -> (String, String) {
    use dine_proto::cloud::CloudSpec;
    let any = |l: &[String], what: &str| match l.is_empty() {
        true => format!("any {what}"),
        false => l.join(", "),
    };
    let audit = "- Every request is in this sandbox's audit log, which the owner sees.\n";
    let default = match first {
        true => " It is the default, used when none is named.",
        false => "",
    };
    match spec {
        CloudSpec::Aws {
            role_arn,
            services,
            regions,
            ..
        } => {
            let account = spec
                .account()
                .map_or("An AWS account".to_owned(), |a| format!("AWS account {a}"));
            // The profile names a region only so tools that need one have it.
            let every = match regions.is_empty() {
                true => {
                    " It works in every region: the profile's region (us-east-1) is only a fallback, so pass `--region` (or set `AWS_REGION`) for any other."
                }
                false => "",
            };
            let who = role_arn
                .as_deref()
                .map_or(String::new(), |r| format!(" as role {r}"));
            let e = format!(
                "- {account}{who}: services {}, regions {}.{every}\n- The `aws` CLI and SDKs (boto3, AWS SDK v3, Go v2) just work: `~/.aws/config` and `~/.aws/credentials` hold keys made for this sandbox and send every call to dined on 127.0.0.1:7481, which signs it with real, short-lived credentials. Those keys are placeholders: they work only here.\n- Its profile is `{name}`: `aws --profile {name} sts get-caller-identity`, or `AWS_PROFILE={name}` for SDKs.{default}\n- Not possible through dine: presigned URLs made here, STS AssumeRole or GetSessionToken, creating access keys, reading Secrets Manager values, ECR login tokens. Other calls work within the limits above.\n{audit}",
                any(services, "service"),
                any(regions, "region"),
            );
            (format!("AWS {name}"), e)
        }
        CloudSpec::Gcp {
            project_id,
            client_email,
            federation,
            ..
        } => {
            let deploy = match federation.as_ref().and_then(|f| f.act_as.as_ref()) {
                Some(r) => format!(
                    "\n- Deploy Cloud Run services as {r} (`gcloud run deploy --service-account {r} ...`): it is the only service account this account may act as, and it holds no roles."
                ),
                None => String::new(),
            };
            let e = format!(
                "- Google Cloud project {project_id}, as service account {client_email}.{deploy}\n- `gcloud`, `gsutil`, `bq` and Google's client libraries just work: a metadata server on 127.0.0.1:7482 (`GCE_METADATA_HOST`) gives them a placeholder token, which this machine swaps for a real one only on requests to *.googleapis.com.\n- Its gcloud configuration is `{name}`: `gcloud --configuration {name} projects describe {project_id}`, or `CLOUDSDK_ACTIVE_CONFIG_NAME={name}`. Client libraries take it by email, for example Python's `google.auth.compute_engine.Credentials(service_account_email=\"{client_email}\")`.{default}\n- Not possible through dine: identity tokens and signed URLs made here, service account keys.\n{audit}"
            );
            (format!("Google Cloud {name}"), e)
        }
        CloudSpec::Azure { client_id, .. } => {
            let account = spec.account().unwrap_or_default();
            let e = format!(
                "- Azure subscription {account}, as service principal {client_id}.\n- Azure SDKs with DefaultAzureCredential or ManagedIdentityCredential just work: a managed identity endpoint on 127.0.0.1:7483 (`IDENTITY_ENDPOINT`) gives them a placeholder token, which this machine swaps for a real one only on requests to Azure's own hosts.\n- Pick it by its client id: `AZURE_CLIENT_ID={client_id}` for DefaultAzureCredential, or `ManagedIdentityCredential(client_id=\"{client_id}\")`.{default}\n- `az login --identity` may fail: it reads the token itself, and gets a placeholder. Use the SDKs, or `az rest` once signed in.\n- Not possible through dine: storage account keys, SAS tokens.\n{audit}"
            );
            (format!("Azure {name}"), e)
        }
    }
}

/// A service's address for dined's own calls: `default`, or `var` from
/// dined's environment (tests' stand-ins), which no sandbox reaches. A
/// release build takes only an https:// one there, so a stray setting
/// never sends a credential in the clear.
pub fn api_base(var: &str, default: &str) -> String {
    match std::env::var(var) {
        Ok(v) if cfg!(debug_assertions) || v.starts_with("https://") => v,
        _ => default.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_definition_changed_after_connecting_never_sends_the_token_elsewhere() {
        let (mut list, _) = dine_proto::connectors::parse_token_providers(include_str!(
            "../../dine-proto/tests/fixtures/token-providers.json"
        ))
        .unwrap();
        let p = list.remove(0);
        let c = Credential {
            hosts: vec!["wiki.example.com".into()],
            headers: vec!["Authorization".into()],
            ..Default::default()
        };
        assert_eq!(
            description_for(&c, &p),
            Some("https://wiki.example.com/api/v1/openapi.yaml")
        );
        let mut moved = p.clone();
        moved.hosts = vec!["elsewhere.example.com".into()];
        moved.api_description = Some("https://elsewhere.example.com/openapi.yaml".into());
        assert_eq!(description_for(&c, &moved), None);
        let mut header = p.clone();
        header.header = "X-Api-Key".into();
        assert_eq!(description_for(&c, &header), None);
    }
}
