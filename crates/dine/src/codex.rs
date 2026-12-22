//! Codex signed in with a person's ChatGPT subscription, through OpenAI's
//! OAuth **device-code** grant (`codex-rs/login/src/device_code_auth.rs`).
//!
//! Codex's interactive login spins up a localhost listener, which dine's
//! `connect` flow (a browser → app callback) cannot capture; the device-code
//! grant needs no listener, so it is the one dined drives: `dine connect
//! chatgpt` shows a URL and a code, the owner approves in any browser, and
//! dined polls until OpenAI issues the tokens.
//!
//! Codex is a **public** PKCE client: its client id is baked in and there is
//! no secret, so none of agy's secret-from-binary machinery is needed. dined
//! keeps the refresh token on the host and refreshes the short-lived access
//! token itself (`oauth`); a sandbox gets only a placeholder for it, swapped
//! toward `chatgpt.com` by the API guard (`api_guard`). The id_token, with
//! its signature replaced (`unsigned`), and the ChatGPT account id go into the
//! sandbox as plain values, from which the boot step writes
//! `~/.codex/auth.json` (`presets::CODEX_AUTH_FILE`). The real id_token is a
//! credential: Codex's own login trades one for an OpenAI API key at the
//! token endpoint (`obtain_api_key`, a token exchange). So dined keeps no real
//! one, and the guard refuses that trade besides (`api_guard::refused`).

use crate::authz::Principal;
use crate::vault::{Connection, Credential};
use std::collections::HashMap;
use std::sync::Mutex;

/// Codex's public OAuth client id (`codex-rs/login/src/auth/manager.rs`,
/// `CLIENT_ID`), the same at `rust-v0.169.0` as on `main`.
pub const CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";

/// The OpenAI auth issuer. Codex's device endpoints live under
/// `{issuer}/api/accounts`; the OAuth token endpoint is `{issuer}/oauth/token`.
pub const ISSUER: &str = "https://auth.openai.com";

/// Where the access token is spent: `https://chatgpt.com/backend-api/`
/// (`codex-rs/model-provider/src/chatgpt_base_url.rs`).
pub const API_HOST: &str = "chatgpt.com";

/// The host of the issuer, where Codex refreshes (the guard answers it).
pub const AUTH_HOST: &str = "auth.openai.com";

/// What Codex sends as its client when it signs in.
pub const ORIGINATOR: &str = "codex_cli_rs";

/// The scopes Codex's login asks for (`codex-rs/login/src/server.rs`).
pub const SCOPES: &str =
    "openid profile email offline_access api.connectors.read api.connectors.invoke";

/// How the dummy refresh token dine writes into the sandbox's `auth.json`
/// begins: the guard answers Codex's refresh of it itself (shared with agy,
/// `presets::AGY_DUMMY_REFRESH`).
pub use crate::presets::AGY_DUMMY_REFRESH as DUMMY_REFRESH;

/// `ISSUER`, or in debug builds a stand-in a test names in
/// `DINE_TEST_CODEX_ISSUER`, so no test calls OpenAI. The stand-in's device
/// and token endpoints sit under it exactly as OpenAI's do.
pub fn issuer() -> String {
    match std::env::var("DINE_TEST_CODEX_ISSUER") {
        Ok(v) if cfg!(debug_assertions) && !v.is_empty() => v,
        _ => ISSUER.to_owned(),
    }
}

fn http_err(what: &str, e: reqwest::Error) -> anyhow::Error {
    // Never the request: it would carry the client id or a code.
    anyhow::anyhow!(match e.is_timeout() {
        true => format!("{what}: OpenAI did not answer in time"),
        false => format!("{what}: OpenAI could not be reached"),
    })
}

/// What the device-code grant hands back to show the person.
#[derive(Debug, Clone)]
pub struct Device {
    /// The page the person opens to approve, e.g. `…/codex/device`.
    pub verification_url: String,
    /// The code the person enters there.
    pub user_code: String,
    /// dined's handle for the pending authorization.
    pub device_auth_id: String,
    /// How long to wait between polls, in seconds.
    pub interval: u64,
}

#[derive(serde::Deserialize)]
struct UserCodeResp {
    device_auth_id: String,
    #[serde(alias = "usercode")]
    user_code: String,
    #[serde(default, deserialize_with = "de_interval")]
    interval: u64,
}

/// Codex sends the interval as a string; parse it, defaulting to 5s, and
/// keep it in a sane range so a bad value cannot busy-loop or stall.
fn de_interval<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
    use serde::Deserialize;
    let v = serde_json::Value::deserialize(d)?;
    let n = match &v {
        serde_json::Value::String(s) => s.trim().parse::<u64>().unwrap_or(5),
        serde_json::Value::Number(n) => n.as_u64().unwrap_or(5),
        _ => 5,
    };
    Ok(n.clamp(1, 60))
}

/// Starts the device-code grant: `POST {issuer}/api/accounts/deviceauth/usercode`
/// with `{"client_id": …}`, and the page + code to show the person.
pub async fn request_device_code(http: &reqwest::Client, issuer: &str) -> anyhow::Result<Device> {
    let base = issuer.trim_end_matches('/');
    let url = format!("{base}/api/accounts/deviceauth/usercode");
    let r = http
        .post(&url)
        .header("content-type", "application/json")
        .header("originator", ORIGINATOR)
        .body(serde_json::json!({ "client_id": CLIENT_ID }).to_string())
        .timeout(std::time::Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| http_err("starting the ChatGPT sign-in", e))?;
    if r.status() == reqwest::StatusCode::NOT_FOUND {
        anyhow::bail!(
            "OpenAI did not offer device-code sign-in (HTTP 404); it may be off for this account"
        );
    }
    if !r.status().is_success() {
        anyhow::bail!(
            "OpenAI refused to start the sign-in (HTTP {})",
            r.status().as_u16()
        );
    }
    let body = crate::avatar::capped(r, 64 * 1024)
        .await
        .ok_or_else(|| anyhow::anyhow!("OpenAI's answer was too large"))?;
    let uc: UserCodeResp = serde_json::from_slice(&body)
        .map_err(|_| anyhow::anyhow!("OpenAI's sign-in answer was not the expected JSON"))?;
    Ok(Device {
        verification_url: format!("{base}/codex/device"),
        user_code: uc.user_code,
        device_auth_id: uc.device_auth_id,
        interval: uc.interval,
    })
}

/// One poll of the device-code token endpoint.
pub enum Poll {
    /// The person has not approved yet.
    Pending,
    /// They approved: the authorization code and its PKCE verifier.
    Ready {
        authorization_code: String,
        code_verifier: String,
    },
}

#[derive(serde::Deserialize)]
struct CodeResp {
    authorization_code: String,
    code_verifier: String,
}

/// Polls once: `POST {issuer}/api/accounts/deviceauth/token` with the handle
/// and code. 403/404 mean still pending; 2xx returns the authorization code
/// to exchange; anything else is an error.
pub async fn poll_device_code(
    http: &reqwest::Client,
    issuer: &str,
    device_auth_id: &str,
    user_code: &str,
) -> anyhow::Result<Poll> {
    let base = issuer.trim_end_matches('/');
    let url = format!("{base}/api/accounts/deviceauth/token");
    let r = http
        .post(&url)
        .header("content-type", "application/json")
        .header("originator", ORIGINATOR)
        .body(
            serde_json::json!({
                "device_auth_id": device_auth_id,
                "user_code": user_code,
            })
            .to_string(),
        )
        .timeout(std::time::Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| http_err("checking the ChatGPT sign-in", e))?;
    let status = r.status();
    if status == reqwest::StatusCode::FORBIDDEN || status == reqwest::StatusCode::NOT_FOUND {
        return Ok(Poll::Pending);
    }
    if !status.is_success() {
        anyhow::bail!("OpenAI refused the sign-in (HTTP {})", status.as_u16());
    }
    let body = crate::avatar::capped(r, 64 * 1024)
        .await
        .ok_or_else(|| anyhow::anyhow!("OpenAI's answer was too large"))?;
    let c: CodeResp = serde_json::from_slice(&body)
        .map_err(|_| anyhow::anyhow!("OpenAI's answer was not the expected JSON"))?;
    Ok(Poll::Ready {
        authorization_code: c.authorization_code,
        code_verifier: c.code_verifier,
    })
}

/// The tokens OpenAI's authorization-code exchange returns.
pub struct Tokens {
    pub id_token: String,
    pub access_token: String,
    pub refresh_token: String,
    /// When the access token expires, Unix seconds.
    pub expires: u64,
    pub scopes: Vec<String>,
}

#[derive(serde::Deserialize)]
struct TokenResp {
    id_token: Option<String>,
    access_token: Option<String>,
    refresh_token: Option<String>,
    expires_in: Option<u64>,
    #[serde(default)]
    scope: Option<String>,
}

/// Exchanges the device-code authorization code for tokens:
/// `POST {issuer}/oauth/token`, form-encoded, `grant_type=authorization_code`,
/// no client secret (public client). The redirect is OpenAI's own
/// `{issuer}/deviceauth/callback`, as Codex sends.
pub async fn exchange(
    http: &reqwest::Client,
    issuer: &str,
    authorization_code: &str,
    code_verifier: &str,
    now: u64,
) -> anyhow::Result<Tokens> {
    let base = issuer.trim_end_matches('/');
    let url = format!("{base}/oauth/token");
    let redirect = format!("{base}/deviceauth/callback");
    let body = form_urlencoded::Serializer::new(String::new())
        .append_pair("grant_type", "authorization_code")
        .append_pair("code", authorization_code)
        .append_pair("redirect_uri", &redirect)
        .append_pair("client_id", CLIENT_ID)
        .append_pair("code_verifier", code_verifier)
        .finish();
    let r = http
        .post(&url)
        .header("content-type", "application/x-www-form-urlencoded")
        .header("accept", "application/json")
        .header("originator", ORIGINATOR)
        .body(body)
        .timeout(std::time::Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| http_err("finishing the ChatGPT sign-in", e))?;
    let status = r.status();
    let bytes = crate::avatar::capped(r, 256 * 1024)
        .await
        .ok_or_else(|| anyhow::anyhow!("OpenAI's answer was too large"))?;
    if !status.is_success() {
        anyhow::bail!(
            "OpenAI did not accept the sign-in (HTTP {})",
            status.as_u16()
        );
    }
    let t: TokenResp = serde_json::from_slice(&bytes)
        .map_err(|_| anyhow::anyhow!("OpenAI's token answer was not the expected JSON"))?;
    let want = |o: Option<String>, what: &str| {
        o.filter(|v| !v.is_empty() && !v.contains(['\n', '\r', '\0']) && v.len() <= 8192)
            .ok_or_else(|| anyhow::anyhow!("OpenAI's answer held no {what}"))
    };
    Ok(Tokens {
        id_token: want(t.id_token, "id_token")?,
        access_token: want(t.access_token, "access token")?,
        refresh_token: want(t.refresh_token, "refresh token")?,
        expires: now + t.expires_in.unwrap_or(3600).min(24 * 3600),
        scopes: t
            .scope
            .map(|s| s.split_whitespace().map(str::to_owned).collect())
            .unwrap_or_else(|| SCOPES.split_whitespace().map(str::to_owned).collect()),
    })
}

/// What a real OpenAI id_token says, read from its JWT payload: the account
/// email and the ChatGPT account id, under `https://api.openai.com/auth`
/// (`codex-rs/login/src/token_data.rs`). Neither is a secret; dined keeps
/// both and puts them in the sandbox's `auth.json`.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct IdInfo {
    pub email: Option<String>,
    pub account_id: Option<String>,
}

/// Reads `IdInfo` from an id_token (JWT header.payload.signature), decoding
/// the base64url payload. A token that is not a well-formed JWT is an error.
pub fn parse_id_token(jwt: &str) -> anyhow::Result<IdInfo> {
    let mut parts = jwt.split('.');
    let (h, payload, sig) = (parts.next(), parts.next(), parts.next());
    let (Some(h), Some(payload), Some(sig)) = (h, payload, sig) else {
        anyhow::bail!("the id_token is not a JWT");
    };
    if h.is_empty() || payload.is_empty() || sig.is_empty() || parts.next().is_some() {
        anyhow::bail!("the id_token is not a JWT");
    }
    let raw = data_encoding::BASE64URL_NOPAD
        .decode(payload.as_bytes())
        .map_err(|_| anyhow::anyhow!("the id_token payload is not base64url"))?;
    let v: serde_json::Value = serde_json::from_slice(&raw)
        .map_err(|_| anyhow::anyhow!("the id_token payload is not JSON"))?;
    let auth = v.get("https://api.openai.com/auth");
    let account_id = auth
        .and_then(|a| a.get("chatgpt_account_id"))
        .and_then(|a| a.as_str())
        .map(str::to_owned);
    let email = v
        .get("email")
        .and_then(|e| e.as_str())
        .or_else(|| {
            v.get("https://api.openai.com/profile")
                .and_then(|p| p.get("email"))
                .and_then(|e| e.as_str())
        })
        .map(str::to_owned);
    Ok(IdInfo { email, account_id })
}

/// What stands in for an id_token's signature in the copy dined keeps.
pub const UNSIGNED: &str = "dine-unsigned";

/// An id_token with its header and claims as they are and its signature
/// replaced by `UNSIGNED`. Codex reads only the claims: at `rust-v0.169.0`
/// its `decode_jwt_payload` never checks the signature, and its normal use
/// sends the id_token nowhere. OpenAI refuses it, though, so it cannot be
/// traded for an API key at the token endpoint (`obtain_api_key`, a token
/// exchange), from the sandbox or by anyone it leaks to.
pub fn unsigned(jwt: &str) -> String {
    let mut parts = jwt.splitn(3, '.');
    let (header, claims) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    format!("{header}.{claims}.{UNSIGNED}")
}

/// The catalogue scopes (`connectors.json`, provider `chatgpt`) a ChatGPT
/// connection holds: `codex` always, and `apps` when it also reaches the
/// apps and plugins connected to the ChatGPT account. OpenAI grants every
/// sign-in the same OAuth scopes, so these come from the connection's own
/// choice (`Connection::apps`), not from what OpenAI said.
pub fn catalogue_scopes(apps: bool) -> Vec<String> {
    match apps {
        true => vec!["codex".into(), "apps".into()],
        false => vec!["codex".into()],
    }
}

/// The vault credential for a finished ChatGPT sign-in: the access token as
/// its value (a sandbox gets a placeholder), the refresh token held by dined
/// (`oauth`), and the id_token (`unsigned`: the real one is not kept) and
/// account id carried on the connection for `auth.json`. `account` is the
/// email, or the account id, or "ChatGPT". `apps`: whether it also reaches
/// the ChatGPT account's apps (`Connection::apps`).
pub fn credential(name: String, tokens: Tokens, id: IdInfo, apps: bool, now: u64) -> Credential {
    let account = id
        .email
        .clone()
        .or_else(|| id.account_id.clone())
        .unwrap_or_else(|| "ChatGPT".into());
    Credential {
        name,
        env: "CODEX_CHATGPT_OAUTH_TOKEN".into(),
        hosts: vec![API_HOST.into(), AUTH_HOST.into()],
        value: tokens.access_token,
        headers: vec!["Authorization".into()],
        connection: Some(Connection {
            provider: "chatgpt".into(),
            account,
            id_token: Some(unsigned(&tokens.id_token)),
            account_id: id.account_id,
            apps,
            ..Default::default()
        }),
        oauth: Some(crate::oauth::Refresh {
            token_url: format!("{}/oauth/token", issuer().trim_end_matches('/')),
            client_id: CLIENT_ID.into(),
            // Public client: no secret (oauth::refresh omits it when empty).
            client_secret: String::new(),
            refresh_token: tokens.refresh_token,
            scopes: tokens.scopes,
            expires: tokens.expires,
            renewed: Some(now),
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// A device-code sign-in waiting for the person to approve. Never leaves dined.
struct Pending {
    device_auth_id: String,
    user_code: String,
    interval: u64,
    by: Principal,
    started: u64,
    /// When OpenAI was last asked about it (`started` until then).
    asked: u64,
    /// Chosen when it began (`--apps`), so no poll can change it.
    apps: bool,
}

impl Pending {
    /// Whether OpenAI may be asked about this sign-in at `now`: at most once
    /// per its interval, however often a client polls. Asking marks it.
    fn due(&mut self, now: u64) -> bool {
        if now < self.asked.saturating_add(self.interval) {
            return false;
        }
        self.asked = now;
        true
    }
}

/// How long the person has to approve, as OpenAI allows (15 minutes).
pub const FLOW_SECS: u64 = 15 * 60;
/// Sign-ins in progress on the machine at once.
const MAX_FLOWS: usize = 32;
/// Sign-ins one person may have in progress at once.
const MAX_FLOWS_EACH: usize = 4;

/// Makes room in `flows` for one more sign-in by `by`, or says why there is
/// none. Finished time goes first, then `by`'s own oldest past
/// `MAX_FLOWS_EACH`; another person's is never dropped, so a machine full of
/// others' sign-ins refuses instead.
fn make_room(flows: &mut HashMap<String, Pending>, by: &Principal, now: u64) -> anyhow::Result<()> {
    flows.retain(|_, p| now < p.started + FLOW_SECS);
    let mut own: Vec<(u64, String)> = flows
        .iter()
        .filter(|(_, p)| &p.by == by)
        .map(|(k, p)| (p.started, k.clone()))
        .collect();
    own.sort();
    while own.len() >= MAX_FLOWS_EACH {
        let (_, oldest) = own.remove(0);
        flows.remove(&oldest);
    }
    if flows.len() >= MAX_FLOWS {
        anyhow::bail!(
            "too many ChatGPT sign-ins are in progress on this machine; try again in a few minutes"
        );
    }
    Ok(())
}

/// What begins a sign-in gives the CLI to show and to poll with.
pub struct Started {
    pub state: String,
    pub verification_url: String,
    pub user_code: String,
    pub interval: u64,
}

/// What one poll found.
pub enum Progress {
    /// Not approved yet; poll again after the interval.
    Pending,
    /// Approved and exchanged: the tokens, and whether the connection also
    /// reaches the account's ChatGPT apps. Their refresh token is live at
    /// OpenAI: whoever takes them stores them or revokes it.
    Done { tokens: Tokens, apps: bool },
}

/// The ChatGPT device-code sign-ins in progress, keyed by an opaque state.
#[derive(Default)]
pub struct DeviceFlows {
    flows: Mutex<HashMap<String, Pending>>,
}

impl DeviceFlows {
    pub fn new() -> DeviceFlows {
        DeviceFlows::default()
    }

    fn random_state() -> anyhow::Result<String> {
        let mut b = [0u8; 24];
        getrandom::fill(&mut b).map_err(|e| anyhow::anyhow!("no randomness: {e}"))?;
        Ok(data_encoding::BASE64URL_NOPAD.encode(&b))
    }

    /// Starts a sign-in: asks OpenAI for a user code and keeps the handle,
    /// and whether the connection it makes also reaches the ChatGPT apps.
    pub async fn begin(
        &self,
        http: &reqwest::Client,
        by: Principal,
        apps: bool,
        now: u64,
    ) -> anyhow::Result<Started> {
        // Room is made before OpenAI is asked, and again after, since others
        // may have begun meanwhile.
        make_room(&mut self.flows.lock().unwrap(), &by, now)?;
        let dc = request_device_code(http, &issuer()).await?;
        let state = Self::random_state()?;
        let mut flows = self.flows.lock().unwrap();
        make_room(&mut flows, &by, now)?;
        flows.insert(
            state.clone(),
            Pending {
                device_auth_id: dc.device_auth_id,
                user_code: dc.user_code.clone(),
                interval: dc.interval,
                by,
                started: now,
                asked: now,
                apps,
            },
        );
        Ok(Started {
            state,
            verification_url: dc.verification_url,
            user_code: dc.user_code,
            interval: dc.interval,
        })
    }

    /// Polls a sign-in once. `Pending` leaves it in progress; `Done` takes it
    /// out, having exchanged the code for tokens. Only whoever began it, and
    /// only within `FLOW_SECS`, may poll it.
    pub async fn poll(
        &self,
        http: &reqwest::Client,
        state: &str,
        by: &Principal,
        now: u64,
    ) -> anyhow::Result<Progress> {
        let (device_auth_id, user_code, apps) = {
            let mut flows = self.flows.lock().unwrap();
            let p = flows.get_mut(state).ok_or_else(|| {
                anyhow::anyhow!(
                    "this sign-in is not one this machine started, or it is finished; start again"
                )
            })?;
            if &p.by != by {
                anyhow::bail!("this sign-in was started by someone else; start again");
            }
            if now >= p.started + FLOW_SECS {
                anyhow::bail!("this sign-in took longer than 15 minutes; start again");
            }
            if !p.due(now) {
                return Ok(Progress::Pending);
            }
            (p.device_auth_id.clone(), p.user_code.clone(), p.apps)
        };
        match poll_device_code(http, &issuer(), &device_auth_id, &user_code).await? {
            Poll::Pending => Ok(Progress::Pending),
            Poll::Ready {
                authorization_code,
                code_verifier,
            } => {
                // Taken out before the exchange, so two polls that overlap
                // exchange the code once: a code used twice may make OpenAI
                // revoke what it gave for it. A replayed state does nothing.
                if self.flows.lock().unwrap().remove(state).is_none() {
                    anyhow::bail!("this sign-in is being finished already");
                }
                let tokens =
                    exchange(http, &issuer(), &authorization_code, &code_verifier, now).await?;
                Ok(Progress::Done { tokens, apps })
            }
        }
    }

    /// How long a poll should wait before the next, for `state`.
    pub fn interval(&self, state: &str) -> u64 {
        self.flows
            .lock()
            .unwrap()
            .get(state)
            .map_or(5, |p| p.interval)
    }
}

/// Revokes a ChatGPT connection's refresh token at OpenAI, as `codex
/// logout` does: a JSON body with Codex's client id (OpenAI refuses the
/// form RFC 7009 describes, as `invalid_client`). A token OpenAI no longer
/// knows counts as revoked.
pub async fn revoke(http: &reqwest::Client, refresh_token: &str) -> anyhow::Result<()> {
    let url = format!("{}/oauth/revoke", issuer().trim_end_matches('/'));
    let r = http
        .post(&url)
        .header("content-type", "application/json")
        .body(
            serde_json::json!({
                "token": refresh_token,
                "token_type_hint": "refresh_token",
                "client_id": CLIENT_ID,
            })
            .to_string(),
        )
        .timeout(std::time::Duration::from_secs(20))
        .send()
        .await
        .map_err(|_| anyhow::anyhow!("OpenAI could not be reached to revoke the token"))?;
    let status = r.status().as_u16();
    let body = crate::avatar::capped(r, 16 * 1024)
        .await
        .unwrap_or_default();
    revoked(status, &body)
}

/// What OpenAI's answer to a revoke means: done, or why not. It answers a
/// token it does not know with 401 `invalid_refresh_token` (seen live).
fn revoked(status: u16, body: &[u8]) -> anyhow::Result<()> {
    if (200..=299).contains(&status) {
        return Ok(());
    }
    let code = serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|v| {
            v.pointer("/error/code")
                .or_else(|| v.get("error"))
                .and_then(|e| e.as_str())
                .map(str::to_owned)
        })
        .filter(|e| e.len() <= 64 && e.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
    match (status, code.as_deref()) {
        (400 | 401, Some("invalid_refresh_token" | "invalid_token")) => Ok(()),
        (s, Some(e)) => {
            anyhow::bail!("OpenAI answered HTTP {s} ({e}) when asked to revoke the token")
        }
        (s, None) => anyhow::bail!("OpenAI answered HTTP {s} when asked to revoke the token"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn who(name: &str) -> Principal {
        Principal::User {
            email: format!("{name}@example.com"),
            role: dine_proto::profile::Role::Member,
        }
    }

    fn pending(by: &str, started: u64) -> Pending {
        Pending {
            device_auth_id: "d".into(),
            user_code: "U".into(),
            interval: 5,
            by: who(by),
            started,
            asked: started,
            apps: false,
        }
    }

    #[test]
    fn one_persons_sign_ins_never_push_out_anothers() {
        let mut flows = HashMap::new();
        flows.insert("owner".to_owned(), pending("owner", 100));
        // Someone else begins many: only their own oldest make way.
        for i in 0..10u64 {
            make_room(&mut flows, &who("member"), 200 + i).unwrap();
            flows.insert(format!("m{i}"), pending("member", 200 + i));
        }
        assert!(
            flows.contains_key("owner"),
            "the owner's sign-in was pushed out"
        );
        let theirs = flows.keys().filter(|k| k.starts_with('m')).count();
        assert_eq!(theirs, MAX_FLOWS_EACH);
        assert!(flows.contains_key("m9") && !flows.contains_key("m0"));
        // A machine full of others' sign-ins refuses a new one.
        let mut full: HashMap<String, Pending> = (0..MAX_FLOWS)
            .map(|i| (format!("f{i}"), pending(&format!("p{i}"), 300)))
            .collect();
        assert!(make_room(&mut full, &who("late"), 301).is_err());
        assert_eq!(full.len(), MAX_FLOWS);
        // Their time past, they make room.
        assert!(make_room(&mut full, &who("late"), 300 + FLOW_SECS).is_ok());
        assert!(full.is_empty());
    }

    #[test]
    fn openai_is_asked_at_most_once_per_interval() {
        let mut p = pending("owner", 100);
        assert!(!p.due(100) && !p.due(104), "asked before the interval");
        assert!(p.due(105));
        assert!(!p.due(105) && !p.due(109));
        assert!(p.due(111));
    }

    #[test]
    fn a_revoke_is_done_when_openai_takes_it_or_no_longer_knows_the_token() {
        assert!(revoked(200, b"{}").is_ok());
        // As OpenAI answered a junk token (live).
        let unknown = br#"{"error":{"message":"Could not validate your refresh token.","type":"invalid_request_error","param":null,"code":"invalid_refresh_token"}}"#;
        assert!(revoked(401, unknown).is_ok());
        let e = revoked(400, br#"{"error":"invalid_client"}"#)
            .unwrap_err()
            .to_string();
        assert!(e.contains("invalid_client"), "{e}");
        assert!(revoked(503, b"busy").is_err());
    }

    fn jwt(payload: &serde_json::Value) -> String {
        let b64 = |b: &[u8]| data_encoding::BASE64URL_NOPAD.encode(b);
        format!(
            "{}.{}.{}",
            b64(br#"{"alg":"RS256"}"#),
            b64(payload.to_string().as_bytes()),
            b64(b"signature")
        )
    }

    #[test]
    fn id_token_yields_the_email_and_account_id() {
        let tok = jwt(&serde_json::json!({
            "email": "alice@example.com",
            "https://api.openai.com/auth": { "chatgpt_account_id": "acct-123", "chatgpt_plan_type": "pro" }
        }));
        let info = parse_id_token(&tok).unwrap();
        assert_eq!(info.email.as_deref(), Some("alice@example.com"));
        assert_eq!(info.account_id.as_deref(), Some("acct-123"));
    }

    #[test]
    fn id_token_email_may_be_under_the_profile_claim() {
        let tok = jwt(&serde_json::json!({
            "https://api.openai.com/profile": { "email": "bob@example.com" },
            "https://api.openai.com/auth": { "chatgpt_account_id": "acct-9" }
        }));
        let info = parse_id_token(&tok).unwrap();
        assert_eq!(info.email.as_deref(), Some("bob@example.com"));
        assert_eq!(info.account_id.as_deref(), Some("acct-9"));
    }

    #[test]
    fn a_non_jwt_id_token_is_refused() {
        assert!(parse_id_token("not-a-jwt").is_err());
        assert!(parse_id_token("a.b").is_err());
        assert!(parse_id_token("a..c").is_err());
    }

    #[test]
    fn the_credential_holds_a_placeholder_free_refresh_and_carries_the_id_token() {
        let tokens = Tokens {
            id_token: "id.tok.en".into(),
            access_token: "access-xyz".into(),
            refresh_token: "refresh-xyz".into(),
            expires: 4_000_000_000,
            scopes: vec!["openid".into()],
        };
        let id = IdInfo {
            email: Some("alice@example.com".into()),
            account_id: Some("acct-123".into()),
        };
        let c = credential("chatgpt-alice".into(), tokens, id, false, 1000);
        assert_eq!(c.env, "CODEX_CHATGPT_OAUTH_TOKEN");
        assert_eq!(c.hosts, vec!["chatgpt.com", "auth.openai.com"]);
        assert_eq!(c.value, "access-xyz");
        let o = c.oauth.unwrap();
        assert!(o.client_secret.is_empty(), "public client: no secret");
        assert_eq!(o.client_id, CLIENT_ID);
        assert_eq!(o.refresh_token, "refresh-xyz");
        let conn = c.connection.unwrap();
        assert_eq!(conn.provider, "chatgpt");
        assert_eq!(conn.account, "alice@example.com");
        assert_eq!(
            conn.id_token.as_deref(),
            Some("id.tok.dine-unsigned"),
            "the real id_token's signature is not kept"
        );
        assert_eq!(conn.account_id.as_deref(), Some("acct-123"));
    }

    #[test]
    fn a_connection_says_whether_it_reaches_the_chatgpt_apps() {
        let tokens = || Tokens {
            id_token: "id.tok.en".into(),
            access_token: "a".into(),
            refresh_token: "r".into(),
            expires: 4_000_000_000,
            scopes: vec!["openid".into()],
        };
        let codex = credential("c".into(), tokens(), IdInfo::default(), false, 1);
        let apps = credential("c".into(), tokens(), IdInfo::default(), true, 1);
        assert!(!codex.connection.unwrap().apps, "Codex only by default");
        assert!(apps.connection.unwrap().apps);
        assert_eq!(catalogue_scopes(false), ["codex"]);
        assert_eq!(catalogue_scopes(true), ["codex", "apps"]);
    }

    #[test]
    fn an_unsigned_id_token_keeps_its_claims_and_loses_its_signature() {
        let real = jwt(&serde_json::json!({
            "email": "alice@example.com",
            "https://api.openai.com/auth": { "chatgpt_account_id": "acct-123" }
        }));
        let sig = real.rsplit('.').next().unwrap().to_owned();
        let u = unsigned(&real);
        assert!(!u.contains(&sig), "the signature is gone: {u}");
        assert!(u.ends_with(".dine-unsigned"), "{u}");
        // Codex reads the same claims from it.
        assert_eq!(parse_id_token(&u).unwrap(), parse_id_token(&real).unwrap());
        // Already unsigned stays as it is.
        assert_eq!(unsigned(&u), u);
    }
}
