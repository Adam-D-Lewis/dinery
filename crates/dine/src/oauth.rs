//! OAuth refresh credentials. dined keeps the refresh token and client
//! secret on the host and refreshes the short-lived access token itself;
//! a sandbox only gets a placeholder for the access token.

use serde::{Deserialize, Serialize};

/// Refresh this long before the access token expires.
pub const MARGIN_SECS: u64 = 10 * 60;

#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Refresh {
    pub token_url: String,
    pub client_id: String,
    pub client_secret: String,
    pub refresh_token: String,
    #[serde(default)]
    pub scopes: Vec<String>,
    #[serde(default)]
    pub expires: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The service refused the refresh token: only signing in again helps.
    #[serde(default)]
    pub refused: bool,
    /// Set for a GitHub App installation (`github_app`): `client_secret`
    /// is then the app's private key (base64 of its PEM), and a token is minted with it, not
    /// refreshed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_installation: Option<u64>,
    /// A GitHub App installation's tokens reach only these of its
    /// repositories (names, without the owner); none: all of them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub github_repositories: Vec<String>,
    /// A GitHub App installation's tokens may change workflow files. Off
    /// unless the owner turns it on: a pushed workflow runs with the
    /// repository's Actions secrets (docs/connectors.md#github).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub github_workflows: bool,
    /// The only permissions a GitHub App installation's tokens have; none:
    /// all but workflow files, and those too with `github_workflows`. Set
    /// and read together with both (`github_limit::Limits`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_permissions: Option<dine_proto::github_access::Permissions>,
    /// A second connection on a GitHub App installation, made from another
    /// with other limits: installing the app again never lands on it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub github_copy: bool,
    /// Such a second connection that dine made for new agents: the vault
    /// name of the one it is a part of. It never reaches more than that one
    /// (`github_limit`), and goes when no sandbox has held it for a while.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_part_of: Option<String>,
    /// When the access token was last renewed, Unix seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub renewed: Option<u64>,
    /// The resource the access token is for (RFC 8707), sent on every
    /// refresh when set: OpenAI's token sharing renews a token for
    /// `https://api.openai.com/v1` only when asked for it (`crate::codex`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
}

impl std::fmt::Debug for Refresh {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Refresh")
            .field("token_url", &self.token_url)
            .field("client_id", &self.client_id)
            .field("scopes", &self.scopes)
            .field("expires", &self.expires)
            .field("error", &self.error)
            .field("refused", &self.refused)
            .finish_non_exhaustive()
    }
}

impl Refresh {
    /// Whether the access token should be refreshed at `now` (Unix
    /// seconds): it expires within `MARGIN_SECS`, or there is none yet.
    pub fn due(&self, now: u64) -> bool {
        self.expires <= now + MARGIN_SECS
    }
}

/// A new access token.
pub struct Fresh {
    pub access_token: String,
    /// When it expires, Unix seconds.
    pub expires: u64,
    /// The scopes it carries, as the token endpoint said.
    pub scopes: Vec<String>,
    /// A new refresh token, when the service rotated it.
    pub refresh_token: Option<String>,
}

impl std::fmt::Debug for Fresh {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Fresh")
            .field("expires", &self.expires)
            .field("scopes", &self.scopes)
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
pub enum RefreshError {
    /// The service refused the refresh token or client (revoked, expired,
    /// wrong client): trying again will not help. Google's reason.
    Refused(String),
    /// No usable answer (network, a server error): try again later.
    Failed(String),
}

impl std::fmt::Display for RefreshError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RefreshError::Refused(why) => write!(f, "the token was refused: {why}"),
            RefreshError::Failed(why) => write!(f, "could not refresh the token: {why}"),
        }
    }
}

#[derive(Deserialize)]
struct TokenAnswer {
    access_token: Option<String>,
    expires_in: Option<u64>,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    refresh_token: Option<String>,
}

#[derive(Deserialize)]
struct TokenError {
    error: String,
    #[serde(default)]
    error_description: Option<String>,
}

/// Exchanges the refresh token for an access token (RFC 6749 section 6):
/// a form POST with the refresh token and client credentials in the body,
/// which is why a sandbox's header-only placeholders could never do this.
/// `now` is Unix seconds. Nothing secret is in an error.
pub async fn refresh(http: &reqwest::Client, r: &Refresh, now: u64) -> Result<Fresh, RefreshError> {
    if r.github_installation.is_some() {
        return crate::github_app::mint(http, r, now).await;
    }
    token_request(http, &r.token_url, refresh_form(r), now).await
}

/// The form of a refresh of `r`.
fn refresh_form(r: &Refresh) -> String {
    let mut form = form_urlencoded::Serializer::new(String::new());
    form.append_pair("grant_type", "refresh_token")
        .append_pair("refresh_token", &r.refresh_token)
        .append_pair("client_id", &r.client_id);
    // A public client (ChatGPT for Codex) has no secret: omit it rather
    // than send an empty one, which some token endpoints reject.
    if !r.client_secret.is_empty() {
        form.append_pair("client_secret", &r.client_secret);
    }
    if let Some(resource) = &r.resource {
        form.append_pair("resource", resource);
    }
    form.finish()
}

/// POSTs `body` (a form) to a token endpoint and reads the token it answers.
pub(crate) async fn token_request(
    http: &reqwest::Client,
    url: &str,
    body: String,
    now: u64,
) -> Result<Fresh, RefreshError> {
    let answer = http
        .post(url)
        .header("content-type", "application/x-www-form-urlencoded")
        .header("accept", "application/json")
        .body(body)
        .timeout(std::time::Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| {
            RefreshError::Failed(match e.is_timeout() {
                true => "the token endpoint did not answer in time".into(),
                false => "the token endpoint could not be reached".into(),
            })
        })?;
    let status = answer.status();
    // A token answer is small; a large one is not read whole.
    let bytes = crate::avatar::capped(answer, 256 * 1024)
        .await
        .ok_or_else(|| RefreshError::Failed("the answer was cut off or too large".into()))?;
    if status == reqwest::StatusCode::BAD_REQUEST || status == reqwest::StatusCode::UNAUTHORIZED {
        let why = match serde_json::from_slice::<TokenError>(&bytes) {
            Ok(e) => match e.error_description {
                Some(d) => format!("{} ({d})", e.error),
                None => e.error,
            },
            Err(_) => format!("HTTP {}", status.as_u16()),
        };
        return Err(RefreshError::Refused(why));
    }
    if !status.is_success() {
        return Err(RefreshError::Failed(format!(
            "the token endpoint answered HTTP {}",
            status.as_u16()
        )));
    }
    let t: TokenAnswer = serde_json::from_slice(&bytes)
        .map_err(|_| RefreshError::Failed("the answer was not the expected JSON".into()))?;
    let access_token = t
        .access_token
        .filter(|a| !a.is_empty() && !a.contains(['\n', '\r', '\0']) && a.len() <= 8192)
        .ok_or_else(|| RefreshError::Failed("the answer held no access token".into()))?;
    Ok(Fresh {
        access_token,
        expires: now + t.expires_in.unwrap_or(3600).min(24 * 3600),
        scopes: t
            .scope
            .map(|s| s.split_whitespace().map(str::to_owned).collect())
            .unwrap_or_default(),
        refresh_token: t.refresh_token.filter(|r| !r.is_empty()),
    })
}

#[cfg(test)]
mod form_tests {
    use super::*;

    fn fields(form: &str) -> Vec<(String, String)> {
        form_urlencoded::parse(form.as_bytes())
            .into_owned()
            .collect()
    }

    /// A public client's refresh names its client and no secret, and the
    /// resource its token is for when it has one.
    #[test]
    fn a_public_clients_refresh_names_its_resource_and_no_secret() {
        let r = Refresh {
            token_url: "https://auth.example/token".into(),
            client_id: "oaiapp_1".into(),
            refresh_token: "rt-1".into(),
            resource: Some("https://api.openai.com/v1".into()),
            ..Default::default()
        };
        assert_eq!(
            fields(&refresh_form(&r)),
            [
                ("grant_type".into(), "refresh_token".into()),
                ("refresh_token".into(), "rt-1".into()),
                ("client_id".into(), "oaiapp_1".into()),
                ("resource".into(), "https://api.openai.com/v1".into()),
            ]
        );
        let confidential = Refresh {
            client_secret: "s-1".into(),
            resource: None,
            ..r
        };
        let f = fields(&refresh_form(&confidential));
        assert!(f.contains(&("client_secret".into(), "s-1".into())));
        assert!(!f.iter().any(|(k, _)| k == "resource"), "{f:?}");
    }
}
