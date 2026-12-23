//! Codex on a person's ChatGPT plan, through OpenAI's "Sign in with
//! ChatGPT" token sharing for open-source apps (a preview:
//! <https://developers.openai.com/siwc/token-sharing-open-source>).
//!
//! The first sign-in registers a client of the person's own
//! (`client_id=dynamic_agent_client`); OpenAI returns its issued client id
//! on the callback, bound to that person and workspace, and dined keeps it
//! with the connection for every refresh and later sign-in. It is a public
//! client: no secret, PKCE (S256) instead. OpenAI redirects only to a
//! loopback address (`REDIRECT`), which on a machine without a browser
//! reaches nothing: the person pastes the address their browser lands on,
//! and dined, which holds the PKCE verifier, exchanges the code. The access
//! token is for `https://api.openai.com/v1` only (the `resource`); a sandbox
//! gets a placeholder for it, which msb's proxy swaps for the token only in
//! the Authorization header of calls to `API_HOST`, and Codex is pointed at
//! it as a model provider (`presets::CODEX_SCRIPT`). dined renews it itself.

use crate::authz::Principal;
use crate::vault::{Connection, Credential};
use std::collections::HashMap;
use std::sync::Mutex;

/// OpenAI's sign-in server.
pub const ISSUER: &str = "https://auth.openai.com";

/// What the access token is for (RFC 8707), sent on the sign-in, the code
/// exchange and every refresh.
pub const RESOURCE: &str = "https://api.openai.com/v1";

/// Where Codex spends the access token.
pub const API_HOST: &str = "api.openai.com";

/// The client a first sign-in registers through; never kept.
pub const REGISTRATION_CLIENT: &str = "dynamic_agent_client";

/// The app's name, shown to the person when they approve; the same on
/// every machine.
pub const AGENT_NAME: &str = "dinery";

/// The scope that lets the token use the person's ChatGPT plan.
pub const PLAN_SCOPE: &str = "chatgpt.tokens.use.direct";

/// Every scope asked for: who the person is, and use of their plan.
const SCOPE: &str = "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";

/// The loopback address OpenAI sends the browser back to. Only the port may
/// differ between sign-ins; one fixed port keeps it simple.
pub const REDIRECT: &str = "http://127.0.0.1:1455/auth/callback";

/// `ISSUER`, or in debug builds a stand-in a test names in
/// `DINE_TEST_CODEX_ISSUER`, so no test calls OpenAI.
pub fn issuer() -> String {
    match std::env::var("DINE_TEST_CODEX_ISSUER") {
        Ok(v) if cfg!(debug_assertions) && !v.is_empty() => v.trim_end_matches('/').to_owned(),
        _ => ISSUER.to_owned(),
    }
}

/// The token endpoint under `issuer`.
pub fn token_url(issuer: &str) -> String {
    format!("{issuer}/api/accounts/oauth/token")
}

fn http_err(what: &str, e: reqwest::Error) -> anyhow::Error {
    // Never the request: it would carry a code or a token.
    anyhow::anyhow!(match e.is_timeout() {
        true => format!("{what}: OpenAI did not answer in time"),
        false => format!("{what}: OpenAI could not be reached"),
    })
}

fn random() -> anyhow::Result<String> {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).map_err(|e| anyhow::anyhow!("no randomness: {e}"))?;
    Ok(data_encoding::BASE64URL_NOPAD.encode(&b))
}

/// One sign-in's fresh `state`, OIDC `nonce` and PKCE verifier.
pub struct Attempt {
    pub state: String,
    pub nonce: String,
    pub verifier: String,
}

impl Attempt {
    pub fn new() -> anyhow::Result<Attempt> {
        Ok(Attempt {
            state: random()?,
            nonce: random()?,
            verifier: random()?,
        })
    }

    /// The PKCE S256 challenge for `verifier` (RFC 7636).
    pub fn challenge(&self) -> String {
        use sha2::Digest;
        data_encoding::BASE64URL_NOPAD.encode(&sha2::Sha256::digest(self.verifier.as_bytes()))
    }
}

/// A sign-in again with a connection's own issued client.
pub struct Reconnect {
    pub client_id: String,
    /// The account's email, to preselect it.
    pub login_hint: Option<String>,
}

/// The page that signs the person in: a new registration, or `again` with
/// a connection's own client. `host_id` names this machine to OpenAI.
pub fn authorize_url(
    issuer: &str,
    a: &Attempt,
    host_id: &str,
    again: Option<&Reconnect>,
) -> String {
    let mut q = form_urlencoded::Serializer::new(String::new());
    match again {
        None => q
            .append_pair("client_id", REGISTRATION_CLIENT)
            .append_pair("agent_name_hint", AGENT_NAME),
        Some(r) => q.append_pair("client_id", &r.client_id),
    };
    if let Some(hint) = again.and_then(|r| r.login_hint.as_deref()) {
        q.append_pair("login_hint", hint);
    }
    q.append_pair("ext_agent_host_id", host_id)
        .append_pair("response_type", "code")
        .append_pair("redirect_uri", REDIRECT)
        .append_pair("scope", SCOPE)
        .append_pair("resource", RESOURCE)
        .append_pair("state", &a.state)
        .append_pair("nonce", &a.nonce)
        .append_pair("code_challenge_method", "S256")
        .append_pair("code_challenge", &a.challenge());
    format!("{issuer}/api/accounts/authorize?{}", q.finish())
}

/// What OpenAI sent the browser back with.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Callback {
    pub state: String,
    pub code: Option<String>,
    /// The issued client, on a new registration.
    pub client_id: Option<String>,
    /// OpenAI's error code (`access_denied` when the person declined).
    pub error: Option<String>,
}

/// Reads the address the browser landed on, pasted whole or as its query.
pub fn parse_callback(pasted: &str) -> anyhow::Result<Callback> {
    let pasted = pasted.trim();
    let query = pasted.split_once('?').map_or(pasted, |(_, q)| q);
    let query = query.split('#').next().unwrap_or("");
    let mut cb = Callback::default();
    for (k, v) in form_urlencoded::parse(query.as_bytes()) {
        let v = Some(v.into_owned()).filter(|v| !v.is_empty() && v.len() <= 4096);
        match k.as_ref() {
            "state" => cb.state = v.unwrap_or_default(),
            "code" => cb.code = v,
            "client_id" => cb.client_id = v,
            // OpenAI's error code only: never its free text.
            "error" => {
                cb.error = v
                    .filter(|e| {
                        e.len() <= 64 && e.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                    })
                    .or(Some("an_error".into()))
            }
            _ => {}
        }
    }
    if cb.state.is_empty() {
        anyhow::bail!(
            "that is not the address OpenAI sent the browser back to (it starts with {REDIRECT}?code=...)"
        );
    }
    Ok(cb)
}

/// The tokens OpenAI hands out for a sign-in.
pub struct Tokens {
    pub access_token: String,
    pub refresh_token: String,
    pub id_token: String,
    /// When the access token expires, Unix seconds.
    pub expires: u64,
    pub scopes: Vec<String>,
}

/// Who signed in, from the id_token.
#[derive(Debug, PartialEq, Eq)]
pub struct Identity {
    pub subject: String,
    pub email: Option<String>,
}

/// Checks the claims of an id_token the token endpoint returned (issuer,
/// audience the issued client, expiry, the attempt's nonce) and says who it
/// names. Its signature is not checked: it came straight from OpenAI's
/// token endpoint over TLS, which OpenID Connect Core (3.1.3.7, rule 6)
/// allows in place of the signature.
pub fn check_id_token(
    jwt: &str,
    issuer: &str,
    client_id: &str,
    nonce: &str,
    now: u64,
) -> anyhow::Result<Identity> {
    let bad = || anyhow::anyhow!("OpenAI's id_token is not one for this sign-in; start again");
    let mut parts = jwt.split('.');
    let (Some(_), Some(payload), Some(_), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(bad());
    };
    let raw = data_encoding::BASE64URL_NOPAD
        .decode(payload.as_bytes())
        .map_err(|_| bad())?;
    let v: serde_json::Value = serde_json::from_slice(&raw).map_err(|_| bad())?;
    let text = |k: &str| v.get(k).and_then(|x| x.as_str());
    let audience = match v.get("aud") {
        Some(serde_json::Value::String(a)) => a == client_id,
        Some(serde_json::Value::Array(all)) => all.iter().any(|a| a.as_str() == Some(client_id)),
        _ => false,
    };
    let fresh = v
        .get("exp")
        .and_then(|e| e.as_u64())
        .is_some_and(|e| e > now);
    let subject = text("sub").filter(|s| !s.is_empty()).ok_or_else(bad)?;
    if text("iss") != Some(issuer) || !audience || !fresh || text("nonce") != Some(nonce) {
        return Err(bad());
    }
    Ok(Identity {
        subject: subject.to_owned(),
        email: text("email").filter(|e| e.contains('@')).map(str::to_owned),
    })
}

/// Exchanges a sign-in's code for its tokens at OpenAI's token endpoint:
/// form-encoded, the issued client, the PKCE verifier, the same redirect and
/// resource, no secret.
pub async fn exchange(
    http: &reqwest::Client,
    issuer: &str,
    client_id: &str,
    code: &str,
    verifier: &str,
    now: u64,
) -> anyhow::Result<Tokens> {
    let body = form_urlencoded::Serializer::new(String::new())
        .append_pair("grant_type", "authorization_code")
        .append_pair("client_id", client_id)
        .append_pair("code", code)
        .append_pair("code_verifier", verifier)
        .append_pair("redirect_uri", REDIRECT)
        .append_pair("resource", RESOURCE)
        .finish();
    let r = http
        .post(token_url(issuer))
        .header("content-type", "application/x-www-form-urlencoded")
        .header("accept", "application/json")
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
            "OpenAI did not accept the sign-in (HTTP {}); start again",
            status.as_u16()
        );
    }
    #[derive(serde::Deserialize)]
    struct Answer {
        access_token: Option<String>,
        refresh_token: Option<String>,
        id_token: Option<String>,
        expires_in: Option<u64>,
        #[serde(default)]
        scope: Option<String>,
    }
    let t: Answer = serde_json::from_slice(&bytes)
        .map_err(|_| anyhow::anyhow!("OpenAI's token answer was not the expected JSON"))?;
    let want = |o: Option<String>, what: &str| {
        o.filter(|v| !v.is_empty() && !v.contains(['\n', '\r', '\0']) && v.len() <= 8192)
            .ok_or_else(|| anyhow::anyhow!("OpenAI's answer held no {what}"))
    };
    let refresh_token = want(t.refresh_token, "refresh token")?;
    // A refresh token in an answer that is not a whole sign-in is revoked,
    // not left live at OpenAI with nobody holding it.
    let rest = want(t.access_token, "access token")
        .and_then(|a| want(t.id_token, "id_token").map(|i| (a, i)));
    let (access_token, id_token) = match rest {
        Ok(both) => both,
        Err(e) => {
            if let Err(r) = revoke(http, client_id, &refresh_token).await {
                tracing::warn!("revoking a ChatGPT sign-in OpenAI did not finish: {r:#}");
            }
            return Err(e);
        }
    };
    Ok(Tokens {
        access_token,
        refresh_token,
        id_token,
        expires: now + t.expires_in.unwrap_or(3600).min(24 * 3600),
        scopes: t
            .scope
            .unwrap_or_default()
            .split_whitespace()
            .map(str::to_owned)
            .collect(),
    })
}

/// The vault credential for a finished sign-in: the access token as its
/// value (a sandbox gets a placeholder, for `API_HOST` only), the refresh
/// token and issued client held by dined, renewed for `RESOURCE`.
pub fn credential(
    name: String,
    tokens: Tokens,
    account: &str,
    client_id: &str,
    now: u64,
) -> Credential {
    Credential {
        name,
        env: "CODEX_CHATGPT_OAUTH_TOKEN".into(),
        hosts: vec![API_HOST.into()],
        value: tokens.access_token,
        headers: vec!["Authorization".into()],
        connection: Some(Connection {
            provider: "chatgpt".into(),
            account: account.to_owned(),
            // Each registration is bound to one workspace, so two of one
            // email (a personal and a team workspace) are two connections,
            // never one over the other (`connect::place`).
            token_id: Some(client_id.to_owned()),
            ..Default::default()
        }),
        oauth: Some(crate::oauth::Refresh {
            token_url: token_url(&issuer()),
            client_id: client_id.to_owned(),
            // A public client: no secret (`oauth::refresh` sends none).
            client_secret: String::new(),
            refresh_token: tokens.refresh_token,
            scopes: tokens.scopes,
            expires: tokens.expires,
            renewed: Some(now),
            resource: Some(RESOURCE.into()),
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// Revokes a connection's refresh token at OpenAI (RFC 7009, the issued
/// client, no secret). A token OpenAI no longer knows counts as revoked.
pub async fn revoke(
    http: &reqwest::Client,
    client_id: &str,
    refresh_token: &str,
) -> anyhow::Result<()> {
    crate::connect::revoke(
        http,
        &format!("{}/api/accounts/oauth/revoke", issuer()),
        refresh_token,
        "refresh_token",
        Some((client_id, "")),
    )
    .await
}

/// This machine's `ext_agent_host_id`: an opaque `urn:uuid:` made once and
/// kept in `dir`, so every sign-in from here names the same host. Not a
/// credential: it only tells OpenAI's usage pages which machine is which.
pub fn host_id(dir: &std::path::Path) -> anyhow::Result<String> {
    // One at a time: two first sign-ins would each make one.
    static MAKING: Mutex<()> = Mutex::new(());
    let _one = MAKING.lock().unwrap_or_else(|e| e.into_inner());
    let path = dir.join("chatgpt-host-id");
    if let Ok(s) = std::fs::read_to_string(&path) {
        let s = s.trim();
        if s.starts_with("urn:uuid:") && s.len() == 45 {
            return Ok(s.to_owned());
        }
    }
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).map_err(|e| anyhow::anyhow!("no randomness: {e}"))?;
    // UUID version 4, variant 1 (RFC 9562).
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = data_encoding::HEXLOWER.encode(&b);
    let id = format!(
        "urn:uuid:{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    );
    let tmp = dir.join("chatgpt-host-id.tmp");
    std::fs::write(&tmp, format!("{id}\n"))?;
    std::fs::rename(&tmp, &path)?;
    Ok(id)
}

/// A sign-in waiting for the browser's return. Never leaves dined.
struct Pending {
    nonce: String,
    verifier: String,
    by: Principal,
    started: u64,
    /// Signing a connection in again: its name and issued client.
    again: Option<(String, String)>,
}

/// How long the person has to approve.
pub const FLOW_SECS: u64 = 15 * 60;
/// Sign-ins in progress on the machine at once.
const MAX_FLOWS: usize = 32;
/// Sign-ins one person may have in progress at once.
const MAX_FLOWS_EACH: usize = 4;

/// Makes room in `flows` for one more sign-in by `by`, or says why there is
/// none: finished time goes first, then `by`'s own oldest past
/// `MAX_FLOWS_EACH`; another person's is never dropped.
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

/// A sign-in whose code OpenAI exchanged: the tokens, the issued client,
/// the attempt's nonce (for the id_token) and, signed in again, the
/// connection's name. Its refresh token is live at OpenAI: whoever takes it
/// stores it or revokes it.
pub struct Done {
    pub tokens: Tokens,
    pub client_id: String,
    pub nonce: String,
    pub reconnect: Option<String>,
}

/// The ChatGPT sign-ins in progress, by their `state`.
#[derive(Default)]
pub struct Flows {
    flows: Mutex<HashMap<String, Pending>>,
}

impl Flows {
    /// Starts a sign-in by `by` from this machine (`host_id`), a new
    /// registration or `again` a connection's (its name and client), and
    /// returns OpenAI's page to open.
    pub fn begin(
        &self,
        by: Principal,
        host_id: &str,
        again: Option<(String, Reconnect)>,
        now: u64,
    ) -> anyhow::Result<String> {
        let a = Attempt::new()?;
        let url = authorize_url(&issuer(), &a, host_id, again.as_ref().map(|(_, r)| r));
        let mut flows = self.flows.lock().unwrap();
        make_room(&mut flows, &by, now)?;
        flows.insert(
            a.state,
            Pending {
                nonce: a.nonce,
                verifier: a.verifier,
                by,
                started: now,
                again: again.map(|(name, r)| (name, r.client_id)),
            },
        );
        Ok(url)
    }

    /// Finishes a sign-in from the address the browser landed on: only by
    /// whoever began it, within `FLOW_SECS`, and once (it is taken out
    /// before anything else, so a replayed address does nothing).
    pub async fn finish(
        &self,
        http: &reqwest::Client,
        pasted: &str,
        by: &Principal,
        now: u64,
    ) -> anyhow::Result<Done> {
        let cb = parse_callback(pasted)?;
        let p = {
            let mut flows = self.flows.lock().unwrap();
            match flows.get(&cb.state) {
                Some(p) if &p.by != by => {
                    anyhow::bail!("this sign-in was started by someone else; start again")
                }
                Some(_) => flows.remove(&cb.state).expect("just found"),
                None => anyhow::bail!(
                    "this sign-in is not one this machine started, or it is finished; start again"
                ),
            }
        };
        if now >= p.started + FLOW_SECS {
            anyhow::bail!("this sign-in took longer than 15 minutes; start again");
        }
        if let Some(e) = &cb.error {
            match e.as_str() {
                "access_denied" => anyhow::bail!("the sign-in was declined at OpenAI"),
                e => anyhow::bail!("OpenAI refused the sign-in ({e}); start again"),
            }
        }
        let code = cb
            .code
            .ok_or_else(|| anyhow::anyhow!("that address holds no sign-in code"))?;
        let client_id = match (&p.again, cb.client_id) {
            (Some((_, mine)), Some(theirs)) if mine != &theirs => {
                anyhow::bail!("OpenAI returned another client than this connection's; start again")
            }
            (Some((_, mine)), _) => mine.clone(),
            (None, Some(issued)) if issued != REGISTRATION_CLIENT => issued,
            (None, _) => anyhow::bail!(
                "OpenAI returned no client for this sign-in: its registration is not complete; start again"
            ),
        };
        let tokens = exchange(http, &issuer(), &client_id, &code, &p.verifier, now).await?;
        Ok(Done {
            tokens,
            client_id,
            nonce: p.nonce,
            reconnect: p.again.map(|(name, _)| name),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attempt() -> Attempt {
        Attempt {
            state: "st-1".into(),
            nonce: "nonce-1".into(),
            verifier: "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk".into(),
        }
    }

    fn query(url: &str) -> HashMap<String, String> {
        let q = url.split_once('?').unwrap().1;
        form_urlencoded::parse(q.as_bytes()).into_owned().collect()
    }

    #[test]
    fn the_pkce_challenge_is_s256_of_the_verifier() {
        // RFC 7636 appendix B.
        assert_eq!(
            attempt().challenge(),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn a_first_sign_in_registers_a_client_of_the_persons_own() {
        let url = authorize_url("https://auth.example", &attempt(), "urn:uuid:h-1", None);
        assert!(
            url.starts_with("https://auth.example/api/accounts/authorize?"),
            "{url}"
        );
        let q = query(&url);
        let want = [
            ("client_id", "dynamic_agent_client"),
            ("agent_name_hint", "dinery"),
            ("ext_agent_host_id", "urn:uuid:h-1"),
            ("response_type", "code"),
            ("redirect_uri", "http://127.0.0.1:1455/auth/callback"),
            (
                "scope",
                "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct",
            ),
            ("resource", "https://api.openai.com/v1"),
            ("state", "st-1"),
            ("nonce", "nonce-1"),
            ("code_challenge_method", "S256"),
            (
                "code_challenge",
                "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM",
            ),
        ];
        for (k, v) in want {
            assert_eq!(q.get(k).map(String::as_str), Some(v), "{k}: {url}");
        }
        assert_eq!(q.len(), want.len(), "{q:?}");
        assert!(!url.contains("dBjftJeZ"), "the verifier stays in dined");
    }

    #[test]
    fn a_sign_in_again_uses_the_connections_own_client() {
        let again = Reconnect {
            client_id: "oaiapp_1".into(),
            login_hint: Some("alice@example.com".into()),
        };
        let q = query(&authorize_url(
            "https://auth.example",
            &attempt(),
            "urn:uuid:h-1",
            Some(&again),
        ));
        assert_eq!(q["client_id"], "oaiapp_1");
        assert_eq!(q["login_hint"], "alice@example.com");
        assert!(!q.contains_key("agent_name_hint"), "{q:?}");
        assert_eq!(q["ext_agent_host_id"], "urn:uuid:h-1");
    }

    #[test]
    fn the_callback_is_read_from_the_pasted_address_or_its_query() {
        let whole = "http://127.0.0.1:1455/auth/callback?code=c-1&scope=openid+email&state=st-1&client_id=oaiapp_1";
        let want = Callback {
            state: "st-1".into(),
            code: Some("c-1".into()),
            client_id: Some("oaiapp_1".into()),
            error: None,
        };
        assert_eq!(parse_callback(whole).unwrap(), want);
        assert_eq!(parse_callback(&format!("  {whole}\n")).unwrap(), want);
        assert_eq!(
            parse_callback("code=c-1&state=st-1&client_id=oaiapp_1").unwrap(),
            want
        );
        let declined = parse_callback("?error=access_denied&state=st-1").unwrap();
        assert_eq!(declined.error.as_deref(), Some("access_denied"));
        assert!(parse_callback("http://127.0.0.1:1455/auth/callback?code=c-1").is_err());
        assert!(parse_callback("").is_err());
    }

    fn jwt(claims: &serde_json::Value) -> String {
        let b64 = |b: &[u8]| data_encoding::BASE64URL_NOPAD.encode(b);
        format!(
            "{}.{}.{}",
            b64(br#"{"alg":"RS256"}"#),
            b64(claims.to_string().as_bytes()),
            b64(b"sig")
        )
    }

    #[test]
    fn an_id_token_names_its_person_only_for_this_client_and_attempt() {
        let good = serde_json::json!({
            "iss": "https://auth.example", "aud": "oaiapp_1", "exp": 2000,
            "nonce": "nonce-1", "sub": "user-1", "email": "alice@example.com",
        });
        let check = |claims: &serde_json::Value| {
            check_id_token(
                &jwt(claims),
                "https://auth.example",
                "oaiapp_1",
                "nonce-1",
                1000,
            )
        };
        assert_eq!(
            check(&good).unwrap(),
            Identity {
                subject: "user-1".into(),
                email: Some("alice@example.com".into())
            }
        );
        let mut listed = good.clone();
        listed["aud"] = serde_json::json!(["other", "oaiapp_1"]);
        assert!(check(&listed).is_ok());
        for (field, bad) in [
            ("iss", serde_json::json!("https://evil.example")),
            ("aud", serde_json::json!("oaiapp_2")),
            ("exp", serde_json::json!(999)),
            ("nonce", serde_json::json!("nonce-2")),
            ("sub", serde_json::json!("")),
        ] {
            let mut c = good.clone();
            c[field] = bad;
            assert!(check(&c).is_err(), "{field} accepted");
        }
        assert!(
            check_id_token(
                "not-a-jwt",
                "https://auth.example",
                "oaiapp_1",
                "nonce-1",
                1000
            )
            .is_err()
        );
    }

    fn who(name: &str) -> Principal {
        Principal::User {
            email: format!("{name}@example.com"),
            role: dine_proto::profile::Role::Member,
        }
    }

    fn back(url: &str, extra: &str) -> String {
        let q = query(url);
        format!("{REDIRECT}?state={}{extra}", q["state"])
    }

    /// What `finish` refuses before it asks OpenAI anything: a sign-in begun
    /// by someone else (left for them), one past its 15 minutes, one OpenAI
    /// declined, and a new registration OpenAI returned no client for.
    #[tokio::test]
    async fn a_sign_in_is_finished_only_by_whoever_began_it_in_time_and_approved() {
        let http = crate::push::http_client().unwrap();
        let flows = Flows::default();
        let url = flows.begin(who("alice"), "urn:uuid:h", None, 100).unwrap();
        let e = flows
            .finish(
                &http,
                &back(&url, "&code=c&client_id=oaiapp_1"),
                &who("bob"),
                101,
            )
            .await
            .err()
            .unwrap();
        assert!(e.to_string().contains("someone else"), "{e}");
        for (extra, now, want) in [
            ("&code=c&client_id=oaiapp_1", 100 + FLOW_SECS, "15 minutes"),
            ("&error=access_denied", 101, "declined"),
            ("&error=<script>", 101, "an_error"),
            ("&code=c", 101, "no client"),
            ("&code=c&client_id=dynamic_agent_client", 101, "no client"),
        ] {
            let url = flows.begin(who("alice"), "urn:uuid:h", None, 100).unwrap();
            let e = flows
                .finish(&http, &back(&url, extra), &who("alice"), now)
                .await
                .err()
                .unwrap()
                .to_string();
            assert!(e.contains(want), "{extra}: {e}");
            // Refused once, it is gone: no second try with the same state.
            let again = flows
                .finish(&http, &back(&url, extra), &who("alice"), now)
                .await;
            assert!(again.err().unwrap().to_string().contains("start again"));
        }
    }

    #[test]
    fn one_persons_sign_ins_never_push_out_anothers() {
        let p = |by: &str, started: u64| Pending {
            nonce: String::new(),
            verifier: String::new(),
            by: who(by),
            started,
            again: None,
        };
        let mut flows = HashMap::new();
        flows.insert("owner".to_owned(), p("owner", 100));
        for i in 0..10u64 {
            make_room(&mut flows, &who("member"), 200 + i).unwrap();
            flows.insert(format!("m{i}"), p("member", 200 + i));
        }
        assert!(flows.contains_key("owner"));
        assert_eq!(
            flows.keys().filter(|k| k.starts_with('m')).count(),
            MAX_FLOWS_EACH
        );
        let mut full: HashMap<String, Pending> = (0..MAX_FLOWS)
            .map(|i| (format!("f{i}"), p(&format!("p{i}"), 300)))
            .collect();
        assert!(make_room(&mut full, &who("late"), 301).is_err());
        assert!(make_room(&mut full, &who("late"), 300 + FLOW_SECS).is_ok());
    }

    #[test]
    fn the_host_id_is_made_once_and_kept() {
        let dir = std::env::temp_dir().join(format!("dine-host-id-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = host_id(&dir).unwrap();
        assert!(a.starts_with("urn:uuid:") && a.len() == 45, "{a}");
        assert_eq!(&a[23..24], "4", "a version 4 UUID: {a}");
        assert_eq!(host_id(&dir).unwrap(), a);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Sign-ins begun at once on a new machine all name it the same.
    #[test]
    fn sign_ins_begun_at_once_get_one_host_id() {
        let dir = std::env::temp_dir().join(format!("dine-host-id-race-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ids: Vec<String> = std::thread::scope(|s| {
            let all: Vec<_> = (0..16).map(|_| s.spawn(|| host_id(&dir))).collect();
            all.into_iter()
                .map(|t| t.join().unwrap().unwrap())
                .collect()
        });
        std::fs::remove_dir_all(&dir).ok();
        assert!(ids.iter().all(|i| i == &ids[0]), "{ids:?}");
    }
}
