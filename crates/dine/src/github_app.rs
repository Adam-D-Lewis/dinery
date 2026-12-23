//! GitHub App connections. The control plane holds the app's private key
//! and mints an installation access token from it (an hour long) whenever
//! one is near expiry, so a connection never needs signing in again: the
//! key does not expire. The token goes into sandboxes as a placeholder
//! only, like every refreshed credential (`oauth`).
//!
//! GitHub's docs: "Generating a JSON Web Token (JWT) for a GitHub App" and
//! "Generating an installation access token for a GitHub App".

use crate::oauth::{Fresh, Refresh, RefreshError};
use rustls::pki_types::{PrivateKeyDer, pem::PemObject};

/// What a GitHub App connection's tokens allow, in words.
pub fn access(r: &Refresh) -> String {
    let repos = match r.github_repositories.as_slice() {
        [] => "The repositories the app is installed on".to_owned(),
        names => format!("Only {}", names.join(", ")),
    };
    if let Some(p) = &r.github_permissions {
        return format!("{repos}: {}", dine_proto::github_access::describe(p));
    }
    match r.github_workflows {
        true => format!(
            "{repos}: code, pull requests, issues and workflow files (a pushed workflow runs with the repository's Actions secrets)"
        ),
        false => format!("{repos}: code, pull requests, issues. Cannot change workflow files."),
    }
}

/// The repository names a connection on `account`'s installation is
/// limited to, from what the owner typed: `name` or `account/name`.
/// Sorted, each once. Nothing is asked of GitHub.
pub fn repository_names(account: &str, given: &[String]) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for g in given {
        let g = g.trim();
        let name = match g.split_once('/') {
            Some((owner, name)) if owner.eq_ignore_ascii_case(account) => name,
            Some(_) => {
                return Err(format!(
                    "{g} is not a repository of {account}, the account this app installation is on"
                ));
            }
            None => g,
        };
        if !dine_proto::github_access::repo_name(name) {
            return Err(format!("{g:?} is not a GitHub repository name"));
        }
        out.push(name.to_owned());
    }
    out.sort_by_key(|n| n.to_ascii_lowercase());
    out.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    let most = dine_proto::github_access::MAX_REPOS;
    if out.len() > most {
        return Err(format!(
            "GitHub limits a token to at most {most} repositories"
        ));
    }
    Ok(out)
}

/// Kept in place of a token that was given up before there was another: it
/// opens nothing.
pub const NO_TOKEN: &str = "no-token";

/// Revokes installation token `token` (`DELETE /installation/token`, as
/// the token itself), so a token minted before narrower limits stops
/// working at once instead of within the hour. Nothing secret is in an
/// error.
pub async fn revoke(http: &reqwest::Client, token: &str) -> anyhow::Result<()> {
    if token == NO_TOKEN {
        return Ok(());
    }
    let url = format!("{}/installation/token", api().trim_end_matches('/'));
    let r = github(http, reqwest::Method::DELETE, &url, token)
        .send()
        .await
        .map_err(|_| anyhow::anyhow!("GitHub could not be reached"))?;
    match r.status().as_u16() {
        // 401: it had expired or was revoked already.
        204 | 401 => Ok(()),
        s => anyhow::bail!("GitHub answered HTTP {s}"),
    }
}

/// GitHub's REST API.
pub const API: &str = "https://api.github.com";
/// A JWT's `iat` is set this far back, for clock drift (GitHub's advice).
const DRIFT_SECS: u64 = 60;
/// A JWT's life from `iat`: GitHub refuses more than 10 minutes.
const JWT_SECS: u64 = 9 * 60;

/// The private key in an [`installation_refresh`]'s `client_secret`.
fn pem_of(r: &Refresh) -> Result<String, RefreshError> {
    data_encoding::BASE64
        .decode(r.client_secret.as_bytes())
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
        .ok_or_else(|| RefreshError::Refused("the GitHub App's key is unreadable".into()))
}

/// The refresh credential of installation `installation` of the app with
/// client ID `client_id` and private key `pem`, on the API at `api`.
pub fn installation_refresh(api: &str, client_id: &str, pem: &str, installation: u64) -> Refresh {
    Refresh {
        token_url: format!(
            "{}/app/installations/{installation}/access_tokens",
            api.trim_end_matches('/')
        ),
        client_id: client_id.to_owned(),
        // On one line, as the vault keeps every secret.
        client_secret: data_encoding::BASE64.encode(pem.as_bytes()),
        refresh_token: installation.to_string(),
        github_installation: Some(installation),
        ..Default::default()
    }
}

/// The RSA key in a PEM GitHub gave (PKCS#1) or a PKCS#8 one. Nothing
/// secret is in an error.
fn key(pem: &str) -> Result<ring::signature::RsaKeyPair, String> {
    let bad = || "the GitHub App's private key is not a usable RSA key".to_owned();
    match PrivateKeyDer::from_pem_slice(pem.as_bytes()).map_err(|_| bad())? {
        PrivateKeyDer::Pkcs1(d) => ring::signature::RsaKeyPair::from_der(d.secret_pkcs1_der()),
        PrivateKeyDer::Pkcs8(d) => ring::signature::RsaKeyPair::from_pkcs8(d.secret_pkcs8_der()),
        _ => return Err(bad()),
    }
    .map_err(|_| bad())
}

/// The JWT that authenticates as the app (RS256, `iss` its client ID),
/// issued at `now` (Unix seconds).
pub fn app_jwt(pem: &str, client_id: &str, now: u64) -> Result<String, String> {
    let key = key(pem)?;
    let b64 = |b: &[u8]| data_encoding::BASE64URL_NOPAD.encode(b);
    let header = serde_json::json!({ "alg": "RS256", "typ": "JWT" });
    let iat = now.saturating_sub(DRIFT_SECS);
    let claims = serde_json::json!({ "iss": client_id, "iat": iat, "exp": iat + JWT_SECS });
    let signed = format!(
        "{}.{}",
        b64(header.to_string().as_bytes()),
        b64(claims.to_string().as_bytes())
    );
    let mut sig = vec![0; key.public().modulus_len()];
    key.sign(
        &ring::signature::RSA_PKCS1_SHA256,
        &ring::rand::SystemRandom::new(),
        signed.as_bytes(),
        &mut sig,
    )
    .map_err(|_| "could not sign as the GitHub App".to_owned())?;
    Ok(format!("{signed}.{}", b64(&sig)))
}

/// A request to GitHub's API as the app or an installation.
fn github(
    http: &reqwest::Client,
    method: reqwest::Method,
    url: &str,
    bearer: &str,
) -> reqwest::RequestBuilder {
    http.request(method, url)
        .bearer_auth(bearer)
        .header("accept", "application/vnd.github+json")
        .header("x-github-api-version", "2022-11-28")
        .header("user-agent", "dine")
        .timeout(std::time::Duration::from_secs(20))
}

#[derive(serde::Deserialize)]
struct TokenAnswer {
    token: String,
    expires_at: String,
}

/// What a token minted for `r` is asked for: `permissions`, on the
/// repositories `r` is limited to (none: all the installation's).
fn token_request(r: &Refresh, permissions: &serde_json::Value) -> serde_json::Value {
    let mut body = serde_json::json!({ "permissions": permissions });
    if !r.github_repositories.is_empty() {
        body["repositories"] = serde_json::json!(r.github_repositories);
    }
    body
}

#[derive(serde::Deserialize)]
struct Message {
    message: String,
}

#[derive(serde::Deserialize)]
struct Held {
    #[serde(default)]
    permissions: serde_json::Map<String, serde_json::Value>,
}

/// Of `asked`, what an installation holding `held` can be given: each
/// permission it holds, at the lower of the two levels.
fn within(
    asked: &serde_json::Value,
    held: &serde_json::Map<String, serde_json::Value>,
) -> serde_json::Value {
    let rank = |v: &serde_json::Value| match v.as_str() {
        Some("write") => 2,
        Some("read") => 1,
        _ => 0,
    };
    let mut out = serde_json::Map::new();
    for (k, v) in asked.as_object().into_iter().flatten() {
        if let Some(h) = held.get(k).filter(|h| rank(h) > 0) {
            out.insert(k.clone(), if rank(h) < rank(v) { h } else { v }.clone());
        }
    }
    serde_json::Value::Object(out)
}

/// The permissions installation `r` holds now (`GET /app/installations/{id}`).
async fn held(
    http: &reqwest::Client,
    r: &Refresh,
    jwt: &str,
) -> Option<serde_json::Map<String, serde_json::Value>> {
    let url = r.token_url.strip_suffix("/access_tokens")?;
    let answer = github(http, reqwest::Method::GET, url, jwt)
        .send()
        .await
        .ok()?;
    if !answer.status().is_success() {
        return None;
    }
    let bytes = crate::avatar::capped(answer, 64 * 1024).await?;
    serde_json::from_slice::<Held>(&bytes)
        .ok()
        .map(|h| h.permissions)
}

/// A new installation access token for `r` (an [`installation_refresh`]),
/// with only the permissions and repositories `r` allows, never all the
/// app holds. An installation whose owner took permissions off the app
/// gets a token with those it still holds. GitHub answers 401 for a key
/// it no longer knows (deleted or the app removed), 404 for an
/// installation that is gone, and 422 for limits it will not give (a
/// repository not in the installation): all are refused, so the owner is
/// told. Nothing secret is in an error.
pub async fn mint(http: &reqwest::Client, r: &Refresh, now: u64) -> Result<Fresh, RefreshError> {
    let jwt = app_jwt(&pem_of(r)?, &r.client_id, now).map_err(RefreshError::Refused)?;
    let mut permissions = asked(&crate::github_limit::Limits::of(r).permissions);
    let mut narrowed = false;
    let answer = loop {
        let answer = github(http, reqwest::Method::POST, &r.token_url, &jwt)
            .header("content-type", "application/json")
            .body(token_request(r, &permissions).to_string())
            .send()
            .await
            .map_err(|_| RefreshError::Failed("GitHub could not be reached".into()))?;
        if answer.status().as_u16() != 422 || narrowed {
            break answer;
        }
        narrowed = true;
        match held(http, r, &jwt).await.map(|h| within(&permissions, &h)) {
            Some(fewer) if fewer != permissions => permissions = fewer,
            _ => break answer,
        }
    };
    let status = answer.status().as_u16();
    match status {
        200..=299 => {}
        401 => {
            return Err(RefreshError::Refused(
                "GitHub does not accept the app's key: the app or its key was deleted".into(),
            ));
        }
        403 | 404 => {
            return Err(RefreshError::Refused(
                "GitHub has no such installation: the app was uninstalled or suspended".into(),
            ));
        }
        422 => {
            let why = crate::avatar::capped(answer, 64 * 1024)
                .await
                .and_then(|b| serde_json::from_slice::<Message>(&b).ok())
                .map(|m| {
                    m.message
                        .chars()
                        .filter(|c| !c.is_control())
                        .take(300)
                        .collect()
                })
                .unwrap_or_else(|| "no reason given".to_owned());
            if r.github_part_of.is_some() && !r.github_repositories.is_empty() {
                return Err(RefreshError::Refused(format!(
                    "GitHub would not give a token for {} ({why}): check that dine's GitHub App is installed there",
                    r.github_repositories.join(", ")
                )));
            }
            return Err(RefreshError::Refused(format!(
                "GitHub would not give a token with the connection's limits ({why}); change them with dine connect github limit"
            )));
        }
        _ => {
            return Err(RefreshError::Failed(format!(
                "GitHub answered HTTP {status}"
            )));
        }
    }
    let bytes = crate::avatar::capped(answer, 64 * 1024)
        .await
        .ok_or_else(|| RefreshError::Failed("GitHub's answer was cut off".into()))?;
    let t: TokenAnswer = serde_json::from_slice(&bytes)
        .map_err(|_| RefreshError::Failed("GitHub's answer was not the expected JSON".into()))?;
    let expires = t
        .expires_at
        .parse::<jiff::Timestamp>()
        .map(|t| t.as_second().max(0) as u64)
        .unwrap_or(now + 3600);
    Ok(Fresh {
        access_token: t.token,
        expires,
        scopes: Vec::new(),
        refresh_token: None,
    })
}

/// The fleet's GitHub App, as GitHub made it from dine's manifest. Kept
/// sealed on the control plane ([`APP_SECRET`]); only `info` leaves it.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct App {
    pub id: u64,
    pub slug: String,
    pub name: String,
    pub client_id: String,
    /// The app's private key, PEM. Never sent anywhere.
    pub pem: String,
    /// The account that owns the app.
    pub owner: String,
    pub html_url: String,
}

impl std::fmt::Debug for App {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("App")
            .field("id", &self.id)
            .field("slug", &self.slug)
            .field("owner", &self.owner)
            .finish_non_exhaustive()
    }
}

impl App {
    /// What a client may see of it.
    pub fn info(&self) -> dine_proto::connectors::GithubAppInfo {
        dine_proto::connectors::GithubAppInfo {
            slug: self.slug.clone(),
            name: self.name.clone(),
            owner: self.owner.clone(),
            html_url: self.html_url.clone(),
            install_url: install_url(&self.slug),
        }
    }
}

/// The app's name among the control plane's sealed secrets.
pub const APP_SECRET: &str = "github-app";

/// Where the owner installs the app on an account and picks its repositories.
pub fn install_url(slug: &str) -> String {
    format!("https://github.com/apps/{slug}/installations/new")
}

/// What GitHub's API is: [`API`], or `DINE_GITHUB_API` (tests).
pub fn api() -> String {
    std::env::var("DINE_GITHUB_API").unwrap_or_else(|_| API.into())
}

/// The permissions `p` as GitHub takes them. `metadata: read` is part of
/// every token.
fn asked(p: &dine_proto::github_access::Permissions) -> serde_json::Value {
    let mut out: serde_json::Map<_, _> = p
        .iter()
        .map(|(id, level)| (id.clone(), level.as_str().into()))
        .collect();
    out.insert("metadata".into(), "read".into());
    out.into()
}

/// The permissions a connection's token is minted with unless its owner
/// chose fewer: what agents do with a repository through git and gh
/// (clone, push, pull requests, issues, CI results), and workflow files
/// only with `workflows`. A token that may change workflow files can push
/// one that runs on GitHub's runners with the repository's Actions secrets,
/// so that is the owner's choice per connection.
pub fn token_permissions(workflows: bool) -> serde_json::Value {
    asked(&dine_proto::github_access::all(workflows))
}

/// The permissions the app asks for: the most a token may have, workflow
/// files included so an owner can allow them on a connection. Each token
/// asks for less ([`token_permissions`]).
fn permissions() -> serde_json::Value {
    token_permissions(true)
}

/// The manifest that makes the fleet's app ("Registering a GitHub App from
/// a manifest"): private, no webhook, back to `redirect` (the app's
/// /connectors/callback) both after it is made and after it is installed.
/// `name` must be unique on GitHub.
pub fn manifest(redirect: &str, name: &str) -> String {
    let home = reqwest::Url::parse(redirect)
        .map(|u| u.origin().ascii_serialization())
        .unwrap_or_else(|_| redirect.to_owned());
    serde_json::json!({
        "name": name,
        "url": home,
        "hook_attributes": { "url": home, "active": false },
        "redirect_url": redirect,
        "setup_url": redirect,
        "setup_on_update": false,
        "public": false,
        "request_oauth_on_install": false,
        "default_permissions": permissions(),
        "default_events": [],
    })
    .to_string()
}

/// Where the browser posts the manifest: a personal account's settings,
/// or organization `org`'s. `state` comes back with the code.
pub fn create_action(org: Option<&str>, state: &str) -> anyhow::Result<String> {
    let base = match org {
        None => "https://github.com/settings/apps/new".to_owned(),
        Some(o) => {
            let ok = !o.is_empty()
                && o.len() <= 39
                && o.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                && !o.starts_with('-');
            if !ok {
                anyhow::bail!("{o:?} is not a GitHub organization name");
            }
            format!("https://github.com/organizations/{o}/settings/apps/new")
        }
    };
    let q: String = form_urlencoded::Serializer::new(String::new())
        .append_pair("state", state)
        .finish();
    Ok(format!("{base}?{q}"))
}

#[derive(serde::Deserialize)]
struct Converted {
    id: u64,
    slug: String,
    name: String,
    client_id: String,
    pem: String,
    html_url: String,
    owner: Option<Login>,
}

#[derive(serde::Deserialize)]
struct Login {
    login: String,
}

/// Trades the code GitHub sent back for the app it made (`POST
/// /app-manifests/{code}/conversions`, which needs no authentication and
/// works once, within an hour). Nothing secret is in an error.
pub async fn convert(http: &reqwest::Client, api: &str, code: &str) -> anyhow::Result<App> {
    if code.is_empty()
        || code.len() > 256
        || !code
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        anyhow::bail!("GitHub sent back a code dine cannot use; create the app again");
    }
    let url = format!(
        "{}/app-manifests/{code}/conversions",
        api.trim_end_matches('/')
    );
    let r = http
        .post(&url)
        .header("accept", "application/vnd.github+json")
        .header("x-github-api-version", "2022-11-28")
        .header("user-agent", "dine")
        .timeout(std::time::Duration::from_secs(20))
        .send()
        .await
        .map_err(|_| anyhow::anyhow!("GitHub could not be reached; create the app again"))?;
    let status = r.status();
    if !status.is_success() {
        anyhow::bail!(
            "GitHub did not hand over the new app (HTTP {}): the code is used or more than an hour old; create the app again",
            status.as_u16()
        );
    }
    let bytes = crate::avatar::capped(r, 64 * 1024)
        .await
        .ok_or_else(|| anyhow::anyhow!("GitHub's answer was cut off"))?;
    let c: Converted = serde_json::from_slice(&bytes)
        .map_err(|_| anyhow::anyhow!("GitHub's answer was not an app"))?;
    key(&c.pem).map_err(anyhow::Error::msg)?;
    Ok(App {
        id: c.id,
        slug: c.slug,
        name: c.name,
        client_id: c.client_id,
        pem: c.pem,
        owner: c.owner.map(|o| o.login).unwrap_or_default(),
        html_url: c.html_url,
    })
}

/// The account an installation of the app is on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    pub account: String,
    pub account_id: u64,
}

#[derive(serde::Deserialize)]
struct Installation {
    account: Option<Account>,
}

#[derive(serde::Deserialize)]
struct Account {
    login: String,
    id: u64,
}

/// Asks GitHub, as `app`, which account installation `id` is on (`GET
/// /app/installations/{id}`). An installation of another app is not
/// found: GitHub answers only for the app's own, so an id sent back to
/// the setup URL cannot connect someone else's.
pub async fn installation(
    http: &reqwest::Client,
    api: &str,
    app: &App,
    id: u64,
    now: u64,
) -> anyhow::Result<Installed> {
    let jwt = app_jwt(&app.pem, &app.client_id, now).map_err(anyhow::Error::msg)?;
    let url = format!("{}/app/installations/{id}", api.trim_end_matches('/'));
    let r = github(http, reqwest::Method::GET, &url, &jwt)
        .send()
        .await
        .map_err(|_| anyhow::anyhow!("GitHub could not be reached"))?;
    match r.status().as_u16() {
        200 => {}
        404 => anyhow::bail!("{} has no installation {id}", app.name),
        401 => anyhow::bail!(
            "GitHub does not accept {}'s key: was the app deleted?",
            app.name
        ),
        s => anyhow::bail!("GitHub answered HTTP {s} about installation {id}"),
    }
    let bytes = crate::avatar::capped(r, 64 * 1024)
        .await
        .ok_or_else(|| anyhow::anyhow!("GitHub's answer was cut off"))?;
    let i: Installation = serde_json::from_slice(&bytes)
        .map_err(|_| anyhow::anyhow!("GitHub's answer was not an installation"))?;
    let a = i
        .account
        .ok_or_else(|| anyhow::anyhow!("installation {id} names no account"))?;
    Ok(Installed {
        account: a.login,
        account_id: a.id,
    })
}
