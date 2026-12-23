//! Connectors: accounts at a data provider (Google first) connected with
//! OAuth 2.0. Each provider is one definition in `connectors.json`: its
//! endpoints, its scopes in plain words with the API hosts each needs, the
//! variable and header a sandbox gets, and how the account is named. Adding
//! a provider is adding a definition there.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::OnceLock;

/// One data provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Provider {
    /// `a-z`, `0-9` and `-`; also starts the vault names of its connections.
    pub id: String,
    pub name: String,
    /// The app's logo for it.
    pub icon: String,
    /// It signs an agent program in to its model (Google Antigravity), so
    /// it needs no read-only preset: there is no read-only way to use a model.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sign_in: bool,
    /// dine's own client for it, not one the owner makes: `antigravity`
    /// (agy's, `dine::antigravity`). Its redirect is the provider's page
    /// that shows the code, which the person pastes back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub builtin_client: Option<String>,
    /// Signs in through OpenAI's Sign in with ChatGPT token sharing, with a
    /// client each person registers on their first sign-in (`dine::codex`),
    /// not through an OAuth client of the owner's: its own request pair
    /// (`ChatgptConnectBegin`, `ChatgptConnectFinish`), not `ConnectBegin`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub token_sharing: bool,
    pub auth_url: String,
    pub token_url: String,
    /// Where a disconnect revokes the refresh token (RFC 7009).
    #[serde(default)]
    pub revoke_url: Option<String>,
    /// Added to the authorization request, e.g. Google's `access_type=offline`.
    #[serde(default)]
    pub auth_params: BTreeMap<String, String>,
    /// Added on top for a new connection, e.g. Google's account chooser
    /// (`prompt=select_account consent`), so another account can be picked.
    #[serde(default)]
    pub new_account_params: BTreeMap<String, String>,
    /// Empty, and unused, for a `token_sharing` provider: its id_token names
    /// the account.
    #[serde(default)]
    pub identity: Identity,
    /// The variable a sandbox gets, holding a placeholder for the access token.
    pub env: String,
    /// The one request header the token may go in.
    pub header: String,
    /// How to make the provider's OAuth client.
    pub docs: String,
    pub scopes: Vec<ScopeDef>,
    pub presets: Vec<Preset>,
    /// The preset chosen when the picker opens: a read-only one.
    pub default_preset: String,
}

/// How dined finds whose account a connection is: a GET with the new access
/// token, and the JSON field naming the account.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub url: String,
    /// Requested with every connection so `url` answers.
    pub scopes: Vec<String>,
    /// The account's name in the answer: a top-level key (`email`), or a
    /// JSON pointer (`/result/email`).
    pub field: String,
    /// The field holding the account's picture address, if the provider has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picture: Option<String>,
    /// The authorization parameter that names the account to sign in again
    /// with (Google: `login_hint`), for a reconnect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint_param: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeDef {
    /// Short name, e.g. `gmail.readonly`.
    pub id: String,
    /// What the provider calls it, e.g. its full URL.
    pub scope: String,
    /// The product it reaches, e.g. "Gmail".
    pub service: String,
    pub description: String,
    pub read_only: bool,
    /// The API hosts an agent needs for it.
    pub hosts: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preset {
    pub id: String,
    pub label: String,
    pub scopes: Vec<String>,
}

#[derive(Deserialize)]
struct Catalogue {
    providers: Vec<Provider>,
}

/// Every built-in provider.
pub fn providers() -> &'static [Provider] {
    static ALL: OnceLock<Vec<Provider>> = OnceLock::new();
    ALL.get_or_init(|| {
        serde_json::from_str::<Catalogue>(include_str!("connectors.json"))
            .expect("connectors.json is valid (tests/connectors.rs)")
            .providers
    })
}

pub fn provider(id: &str) -> Option<&'static Provider> {
    providers().iter().find(|p| p.id == id)
}

fn slug(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 20
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// The host of an `https://` address, if it is one with a valid host.
fn https_host(url: &str) -> Option<&str> {
    let host = url.strip_prefix("https://")?.split(['/', '?']).next()?;
    crate::valid_domain(host).then_some(host)
}

impl Provider {
    /// What is wrong with the definition, in words; empty when it is valid.
    pub fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        if !slug(&self.id) {
            out.push(format!("id {:?} must be a-z, 0-9 and -", self.id));
        }
        let urls = [
            ("auth_url", Some(&self.auth_url)),
            ("token_url", Some(&self.token_url)),
            ("revoke_url", self.revoke_url.as_ref()),
            (
                "identity.url",
                (!self.token_sharing).then_some(&self.identity.url),
            ),
        ];
        for (what, url) in urls {
            if let Some(u) = url
                && https_host(u).is_none()
            {
                out.push(format!("{what} {u:?} must be an https:// address"));
            }
        }
        let env_ok = !self.env.is_empty()
            && self
                .env
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
        if !env_ok {
            out.push(format!("env {:?} must be capitals, digits and _", self.env));
        }
        if self.header.is_empty()
            || !self
                .header
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            out.push(format!("header {:?} is not a header name", self.header));
        }
        if self.token_sharing && self.identity != Identity::default() {
            out.push(
                "a token-sharing provider names its account from the id_token: no identity".into(),
            );
        }
        if !self.token_sharing && self.identity.field.is_empty() {
            out.push("identity.field is empty".into());
        }
        let blank = |f: &Option<String>| f.as_ref().is_some_and(|x| x.is_empty());
        if blank(&self.identity.picture) || blank(&self.identity.hint_param) {
            out.push("identity.picture and identity.hint_param must not be empty".into());
        }
        if let Some(s) = self
            .identity
            .scopes
            .iter()
            .find(|s| !crate::agents::read_only_scope(s))
        {
            out.push(format!("identity scope {s} must only read"));
        }
        let mut ids = std::collections::BTreeSet::new();
        for s in &self.scopes {
            if !ids.insert(&s.id) {
                out.push(format!("scope {} is listed twice", s.id));
            }
            if s.hosts.is_empty() {
                out.push(format!("scope {} names no hosts", s.id));
            }
            for h in s.hosts.iter().filter(|h| !crate::valid_domain(h)) {
                out.push(format!("scope {}: {h:?} is not a host name", s.id));
            }
            if s.read_only != crate::agents::read_only_scope(&s.scope) {
                out.push(format!(
                    "scope {} is marked read_only={} but its name reads as {}",
                    s.id,
                    s.read_only,
                    if s.read_only { "writing" } else { "read-only" }
                ));
            }
            if s.service.is_empty() || s.description.is_empty() {
                out.push(format!("scope {} needs a service and a description", s.id));
            }
        }
        for p in &self.presets {
            for s in p.scopes.iter().filter(|s| !ids.contains(s)) {
                out.push(format!("preset {} names unknown scope {s}", p.id));
            }
        }
        match self.presets.iter().find(|p| p.id == self.default_preset) {
            None => out.push(format!(
                "default_preset {} is not a preset",
                self.default_preset
            )),
            Some(p)
                if !self.sign_in
                    && !p
                        .scopes
                        .iter()
                        .all(|s| self.scope(s).is_some_and(|d| d.read_only)) =>
            {
                out.push(format!("default_preset {} must be read-only", p.id))
            }
            Some(_) => {}
        }
        out
    }

    /// A scope of the catalogue, by short name or by the provider's name for it.
    pub fn scope(&self, id_or_scope: &str) -> Option<&ScopeDef> {
        self.scopes
            .iter()
            .find(|s| s.id == id_or_scope || s.scope == id_or_scope)
    }
}

/// What a connection allows in one service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capability {
    pub service: String,
    pub read_only: bool,
}

impl Capability {
    /// "Gmail: read-only".
    pub fn words(&self) -> String {
        format!("{}: {}", self.service, self.access())
    }

    fn access(&self) -> &'static str {
        if self.read_only {
            "read-only"
        } else {
            "read and write"
        }
    }
}

impl Provider {
    /// The catalogue's scopes among `granted` (short names or the
    /// provider's), in catalogue order; sign-in scopes are not among them.
    fn known<'a>(&'a self, granted: &[String]) -> Vec<&'a ScopeDef> {
        self.scopes
            .iter()
            .filter(|s| granted.iter().any(|g| *g == s.id || *g == s.scope))
            .collect()
    }

    /// The hosts an agent needs for `granted`, sorted.
    pub fn hosts_for(&self, granted: &[String]) -> Vec<String> {
        let hosts: std::collections::BTreeSet<&String> =
            self.known(granted).iter().flat_map(|s| &s.hosts).collect();
        hosts.into_iter().cloned().collect()
    }

    /// Per service, in catalogue order: read-only unless a granted scope writes.
    pub fn capabilities(&self, granted: &[String]) -> Vec<Capability> {
        let mut out: Vec<Capability> = Vec::new();
        for s in self.known(granted) {
            match out.iter_mut().find(|c| c.service == s.service) {
                Some(c) => c.read_only &= s.read_only,
                None => out.push(Capability {
                    service: s.service.clone(),
                    read_only: s.read_only,
                }),
            }
        }
        out
    }

    /// The short names of the catalogue's scopes among `granted`.
    pub fn scope_ids(&self, granted: &[String]) -> Vec<String> {
        self.known(granted).iter().map(|s| s.id.clone()).collect()
    }

    /// A preset's label when `granted` is exactly its scopes, else what
    /// each service allows: "Gmail read-only, Drive read and write".
    pub fn describe(&self, granted: &[String]) -> String {
        let mut ids = self.scope_ids(granted);
        ids.sort();
        let preset = self.presets.iter().find(|p| {
            let mut s = p.scopes.clone();
            s.sort();
            s == ids
        });
        match preset {
            Some(p) => p.label.clone(),
            None => self
                .capabilities(granted)
                .iter()
                .map(|c| format!("{} {}", c.service, c.access()))
                .collect::<Vec<_>>()
                .join(", "),
        }
    }

    /// "Google · alice@example.com · Gmail read-only".
    pub fn connection_name(&self, account: &str, granted: &[String]) -> String {
        format!("{} · {account} · {}", self.name, self.describe(granted))
    }

    /// The scopes to ask for: `ids` (short names) as the provider names
    /// them, then the identity's. Unknown ids are refused.
    pub fn request_scopes(&self, ids: &[String]) -> Result<Vec<String>, String> {
        if ids.is_empty() {
            return Err("choose at least one scope".into());
        }
        let mut out = Vec::new();
        for id in ids {
            let s = self
                .scopes
                .iter()
                .find(|s| &s.id == id)
                .ok_or_else(|| format!("{} has no scope {id}", self.name))?;
            if !out.contains(&s.scope) {
                out.push(s.scope.clone());
            }
        }
        out.extend(self.identity.scopes.iter().cloned());
        Ok(out)
    }
}

/// A provider as a machine offers it: its definition, and the OAuth
/// clients the owner set there, the default first (never their secrets).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderStatus {
    pub provider: Provider,
    #[serde(default)]
    pub clients: Vec<ClientInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientInfo {
    /// dine's name for it, unique within its provider.
    pub id: String,
    /// The owner's name for it: "Personal", "Work".
    pub label: String,
    pub client_id: String,
    /// The redirect URI registered with the client: the app's
    /// `/connectors/callback`. A connection must come back to exactly it.
    pub redirect_uri: String,
    /// The accounts connected through it.
    #[serde(default)]
    pub accounts: Vec<String>,
}

/// What clients see of a connected account: never a token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionInfo {
    pub provider: String,
    /// The account, e.g. an email.
    pub account: String,
    /// "Google · alice@example.com · Gmail read-only", or with the name its
    /// person gave it in place of the last part.
    pub label: String,
    /// The name its person gave it, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub named: Option<String>,
    /// What it allows in the provider's words: "Gmail read-only".
    #[serde(default)]
    pub access: String,
    /// The account's picture as a `data:` URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<String>,
    /// The catalogue's short names of the granted scopes.
    pub scopes: Vec<String>,
    pub capabilities: Vec<Capability>,
    /// The provider refused the refresh token: connect again.
    #[serde(default)]
    pub needs_reconnect: bool,
    /// For a token that reaches accounts of its service (Cloudflare): the
    /// accounts it reached when it was connected.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accounts: Vec<Reached>,
    /// And the zones (domains), each with its account's id.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub zones: Vec<Reached>,
    /// When the token stops working, in Unix seconds, if it has an end date.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires: Option<u64>,
    /// For a GitHub App connection: which repositories, and what its tokens
    /// may do there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github: Option<crate::github_access::Reach>,
}

/// An account or zone a token reaches, by its service's id and name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reached {
    pub id: String,
    pub name: String,
    /// For a zone: the id of the account it belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
}

/// Where the app's OAuth redirect comes back to.
pub const CALLBACK_PATH: &str = "/connectors/callback";

/// Whether `uri` may be a connection's redirect URI: the app's callback on
/// an https:// origin (or http on loopback, for development), with nothing
/// after the path.
pub fn valid_redirect_uri(uri: &str) -> bool {
    let rest = if let Some(r) = uri.strip_prefix("https://") {
        r
    } else if let Some(r) = uri.strip_prefix("http://") {
        let host = r.split(['/', ':']).next().unwrap_or("");
        if !matches!(host, "localhost" | "127.0.0.1") {
            return false;
        }
        r
    } else {
        return false;
    };
    let Some((authority, path)) = rest.split_once('/') else {
        return false;
    };
    let host = authority.rsplit_once(':').map_or(authority, |(h, port)| {
        if port.bytes().all(|b| b.is_ascii_digit()) && !port.is_empty() {
            h
        } else {
            ""
        }
    });
    let host_ok = crate::valid_domain(host) || matches!(host, "localhost" | "127.0.0.1");
    host_ok && format!("/{path}") == CALLBACK_PATH
}

/// A service connected with an API token its owner makes in the service
/// itself and pastes into dine, rather than with OAuth.
/// The token stays on the machine; a sandbox granted it holds only a
/// placeholder in `env`, swapped for the token in `header` for `hosts` only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenProvider {
    /// `a-z`, `0-9` and `-`; also starts the vault names of its connections.
    pub id: String,
    pub name: String,
    /// A Lucide icon name, e.g. `book-open`.
    pub icon: String,
    /// What agents are told to call, e.g. `https://wiki.example.com`.
    pub base_url: String,
    /// Where the token may go.
    pub hosts: Vec<String>,
    /// The hosts are on the machine's home network: connecting adds them to
    /// its LAN hosts, reachable only by sandboxes granted the connection.
    #[serde(default)]
    pub lan: bool,
    /// Granted only with approval (`Policy::ask`): its token is never
    /// given to a sandbox, not even as a placeholder (Twilio, whose
    /// credentials go in a header only dined can make).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ask_only: bool,
    /// The variable a sandbox gets, holding a placeholder for the token.
    pub env: String,
    /// The one request header the token may go in.
    pub header: String,
    /// The header's value, with `{token}` where the token goes.
    pub format: String,
    /// How dined confirms a pasted token before keeping it, if the service
    /// can say whose token it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<TokenCheck>,
    pub scopes: Vec<TokenScope>,
    /// The scope chosen when the form opens: a read-only one.
    pub default_scope: String,
    /// How to make a token in the service, in plain words.
    pub token_help: String,
    /// The service's page where tokens are made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_page: Option<String>,
    /// For a service whose tokens carry their own permissions (Cloudflare):
    /// the ones to give a token made for agents.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub permissions: Vec<TokenPermission>,
    /// The service's API description, for people.
    pub docs: String,
    /// Where the service serves its own API description (OpenAPI), read
    /// with the token by the machine that boots a sandbox granted it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_description: Option<String>,
    /// The endpoints agents are told of when the description cannot be
    /// read, one line each: `GET /path: what it answers`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub endpoints: Vec<String>,
    /// What a sandbox granted a connection is told, as a skill: Markdown
    /// with `{name}`, `{base_url}`, `{env}`, `{header}`, `{format}`,
    /// `{access}` and `{scope_description}` filled in.
    pub instructions: String,
}

/// A GET to `url` with the token; the JSON answer names the token and its
/// scope at JSON pointers (RFC 6901).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenCheck {
    pub url: String,
    pub account_pointer: String,
    pub scope_pointer: String,
}

/// One permission a token should carry, as the service's token form names
/// it: Cloudflare's "Account / Workers Scripts / Edit".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenPermission {
    /// What it applies to: "Account" or "Zone".
    pub group: String,
    /// e.g. "Workers Scripts".
    pub name: String,
    /// "Edit" or "Read".
    pub access: String,
    /// The service's key for it in a link that opens its token page with the
    /// permissions filled in (Cloudflare's `permissionGroupKeys`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Needed only for some work; the rest are needed for any.
    #[serde(default)]
    pub optional: bool,
    /// What agents do with it, in plain words.
    pub why: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenScope {
    /// The service's own name for it, e.g. `read`.
    pub id: String,
    pub label: String,
    pub description: String,
    pub read_only: bool,
}

#[derive(Deserialize)]
struct TokenCatalogue {
    token_providers: Vec<TokenProvider>,
}

fn built_in_token_providers() -> &'static [TokenProvider] {
    static ALL: OnceLock<Vec<TokenProvider>> = OnceLock::new();
    ALL.get_or_init(|| {
        serde_json::from_str::<TokenCatalogue>(include_str!("connectors.json"))
            .expect("connectors.json is valid (tests/token_connectors.rs)")
            .token_providers
    })
}

/// The services an owner added on this machine ([`add_token_providers`]).
static ADDED: std::sync::RwLock<Vec<&'static TokenProvider>> = std::sync::RwLock::new(Vec::new());

/// Every token provider: the built-in ones, then those the owner added.
pub fn token_providers() -> Vec<&'static TokenProvider> {
    let added = ADDED.read().unwrap_or_else(|e| e.into_inner());
    built_in_token_providers()
        .iter()
        .chain(added.iter().copied())
        .collect()
}

pub fn token_provider(id: &str) -> Option<&'static TokenProvider> {
    token_providers().into_iter().find(|p| p.id == id)
}

/// The definitions in a token providers file: `{"token_providers": [...]}`,
/// each entry shaped as in the built-in catalogue (`connectors.json`). An
/// entry that is not a definition is left out with why; a file that is not
/// such a list is refused.
pub fn parse_token_providers(text: &str) -> Result<(Vec<TokenProvider>, Vec<String>), String> {
    #[derive(Deserialize)]
    struct File {
        token_providers: Vec<serde_json::Value>,
    }
    let file: File = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let mut kept = Vec::new();
    let mut why = Vec::new();
    for (n, v) in file.token_providers.into_iter().enumerate() {
        let id = v
            .get("id")
            .and_then(|i| i.as_str())
            .unwrap_or("?")
            .to_owned();
        match serde_json::from_value::<TokenProvider>(v) {
            Ok(p) => kept.push(p),
            Err(e) => why.push(format!("entry {} ({id}): {e}", n + 1)),
        }
    }
    Ok((kept, why))
}

/// Names an added service may not take: those of the skills dine writes
/// into sandboxes itself (`dine-<name>`).
const RESERVED: &[&str] = &[
    "connectors",
    "ssh",
    "notify",
    "artifact",
    "call",
    "delegate",
    "tmp",
    "browser",
];

/// Whether `id` is taken by a built-in service, an OAuth provider or a
/// skill dine writes into sandboxes, so an owner's own service may not use it.
pub fn token_provider_name_taken(id: &str) -> bool {
    RESERVED.contains(&id)
        || provider(id).is_some()
        || built_in_token_providers().iter().any(|p| p.id == id)
}

/// Adds services of the owner's own, for this process. Each must be valid
/// and use a name no other service has; one already added with the same
/// definition is left as it is. Returns why each refused one was refused.
pub fn add_token_providers(list: Vec<TokenProvider>) -> Vec<String> {
    let mut added = ADDED.write().unwrap_or_else(|e| e.into_inner());
    let mut refused = Vec::new();
    for p in list {
        if RESERVED.contains(&p.id.as_str()) || provider(&p.id).is_some() {
            refused.push(format!(
                "{}: another service is already named {}",
                p.id, p.id
            ));
            continue;
        }
        let have = built_in_token_providers()
            .iter()
            .chain(added.iter().copied())
            .find(|x| x.id == p.id);
        match have {
            Some(x) if *x == p && added.iter().any(|a| std::ptr::eq(*a, x)) => continue,
            Some(_) => {
                refused.push(format!(
                    "{}: another service is already named {}",
                    p.id, p.id
                ));
                continue;
            }
            None => {}
        }
        let problems = p.problems();
        if !problems.is_empty() {
            refused.extend(problems.iter().map(|why| format!("{}: {why}", p.id)));
            continue;
        }
        added.push(Box::leak(Box::new(p)));
    }
    refused
}

const PLACEHOLDERS: [&str; 7] = [
    "{name}",
    "{base_url}",
    "{env}",
    "{header}",
    "{format}",
    "{access}",
    "{scope_description}",
];

impl TokenProvider {
    /// What is wrong with the definition, in words; empty when it is valid.
    pub fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        if !slug(&self.id) {
            out.push(format!("id {:?} must be a-z, 0-9 and -", self.id));
        }
        if self.name.is_empty() || self.icon.is_empty() {
            out.push("name and icon must not be empty".into());
        }
        if self.hosts.is_empty() {
            out.push("hosts is empty".into());
        }
        for h in self.hosts.iter().filter(|h| !crate::valid_domain(h)) {
            out.push(format!("{h:?} is not a host name"));
        }
        let on_hosts =
            |url: &str| https_host(url).is_some_and(|h| self.hosts.iter().any(|x| x == h));
        if !on_hosts(&self.base_url) {
            out.push(format!(
                "base_url {:?} must be https:// on one of hosts",
                self.base_url
            ));
        }
        if let Some(u) = self.api_description.as_ref().filter(|u| !on_hosts(u)) {
            out.push(format!(
                "api_description {u:?} must be https:// on one of hosts"
            ));
        }
        if let Some(u) = self.token_page.as_ref().filter(|u| https_host(u).is_none()) {
            out.push(format!("token_page {u:?} must be an https:// address"));
        }
        for x in &self.permissions {
            if [&x.group, &x.name, &x.access, &x.why]
                .iter()
                .any(|f| f.is_empty())
            {
                out.push(format!(
                    "permission {:?} needs a group, a name, an access and why",
                    x.name
                ));
            }
        }
        if let Some(c) = &self.check {
            if !on_hosts(&c.url) {
                out.push(format!(
                    "check.url {:?} must be https:// on one of hosts",
                    c.url
                ));
            }
            if !c.account_pointer.starts_with('/') || !c.scope_pointer.starts_with('/') {
                out.push("check pointers must be JSON pointers starting with /".into());
            }
        }
        let env_ok = !self.env.is_empty()
            && self
                .env
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
            && ["_TOKEN", "_API_KEY", "_KEY"]
                .iter()
                .any(|s| self.env.ends_with(s));
        if !env_ok {
            out.push(format!(
                "env {:?} must be capitals ending in _TOKEN or _KEY",
                self.env
            ));
        }
        if self.header.is_empty()
            || !self
                .header
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            out.push(format!("header {:?} is not a header name", self.header));
        }
        if self.format.matches("{token}").count() != 1 {
            out.push(format!("format {:?} must hold {{token}} once", self.format));
        }
        let mut ids = std::collections::BTreeSet::new();
        for s in &self.scopes {
            if !slug_scope(&s.id) || !ids.insert(&s.id) {
                out.push(format!(
                    "scope {:?} is listed twice or is not a-z, 0-9, _ and -",
                    s.id
                ));
            }
            if s.label.is_empty() || s.description.is_empty() {
                out.push(format!("scope {} needs a label and a description", s.id));
            }
        }
        match self.scope(&self.default_scope) {
            None => out.push(format!(
                "default_scope {} is not a scope",
                self.default_scope
            )),
            // A service whose every scope writes (its tokens carry their
            // own permissions) has no read-only one to recommend.
            Some(s) if !s.read_only && self.scopes.iter().any(|x| x.read_only) => {
                out.push(format!("default_scope {} must be read-only", s.id))
            }
            Some(_) => {}
        }
        let mut rest = self.instructions.clone();
        for p in PLACEHOLDERS {
            rest = rest.replace(p, "");
        }
        if self.instructions.trim().is_empty() || rest.contains(['{', '}']) {
            out.push("instructions must be set and use only the known placeholders".into());
        }
        out
    }

    pub fn scope(&self, id: &str) -> Option<&TokenScope> {
        self.scopes.iter().find(|s| s.id == id)
    }

    /// What a connection with `scope` allows; an unknown scope allows
    /// nothing and is described as writing, so it is never shown as safer.
    pub fn capabilities(&self, scope: &str) -> Vec<Capability> {
        vec![Capability {
            service: self.name.clone(),
            read_only: self.scope(scope).is_some_and(|s| s.read_only),
        }]
    }

    /// "Wiki · laptop agent · Read-only".
    pub fn connection_name(&self, account: &str, scope: &str) -> String {
        let label = self.scope(scope).map_or(scope, |s| s.label.as_str());
        format!("{} · {account} · {label}", self.name)
    }

    /// The skill a sandbox granted a connection with `scope` gets, its
    /// token in variable `env`.
    pub fn instructions_for(&self, scope: &str, env: &str) -> String {
        let cap = &self.capabilities(scope)[0];
        let description = self.scope(scope).map_or("", |s| s.description.as_str());
        self.instructions
            .replace("{name}", &self.name)
            .replace("{base_url}", &self.base_url)
            .replace("{env}", env)
            .replace("{header}", &self.header)
            .replace(
                "{format}",
                &self.format.replace("{token}", &format!("${env}")),
            )
            .replace("{access}", cap.access())
            .replace("{scope_description}", description)
    }
}

fn slug_scope(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 32
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// The fleet's GitHub App, as clients see it: never its key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubAppInfo {
    pub slug: String,
    pub name: String,
    /// The account that owns it.
    pub owner: String,
    pub html_url: String,
    /// Where it is installed on another account.
    pub install_url: String,
}
