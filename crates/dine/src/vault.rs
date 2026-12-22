//! Real credentials, kept on the control plane only. A sandbox gets a placeholder,
//! and microsandbox's proxy swaps in the value for the credential's hosts.

use crate::policy::valid_domain;
use crate::state::{Db, DbError};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Credential {
    pub name: String,
    /// The variable the sandbox sees, holding a placeholder.
    pub env: String,
    /// Where the real value may go.
    pub hosts: Vec<String>,
    pub value: String,
    /// The request headers the real value may go in. Empty: any header.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<String>,
    /// Whether an agent started without a chosen list gets it. `None`: stored
    /// before this setting existed (see `granted_by_default`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_by_default: Option<bool>,
    /// Whose account it is, as last checked with the service, with the
    /// value stored now (a new value drops it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<dine_proto::CredIdentity>,
    /// When the value was last stored, in Unix seconds. `None`: stored
    /// before this was recorded; the file's time stands in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stored: Option<u64>,
    /// Set for an OAuth refresh credential: `value` is then its current
    /// access token, which dined refreshes from this before it expires.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth: Option<crate::oauth::Refresh>,
    /// Set for an account connected in Settings > Connectors (`connect`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection: Option<Connection>,
    /// Its person's tags (`dine_proto::cred_tags`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Set for an SSH key: `value` is then its private key
    /// (`ssh_key::PrivateKey::to_value`), which no sandbox ever gets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh: Option<SshKey>,
    /// Set for a Kubernetes cluster: `value` is then its token, or its
    /// client key as base64 of the PEM, which no sandbox ever gets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kube: Option<KubeCluster>,
    /// Set for a database: `value` is then its password, which no sandbox
    /// ever gets; a sandbox logs in to dined's proxy with a placeholder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub db: Option<Database>,
    /// Set for a credential a plug-in serves (`crate::cred_plugin`):
    /// `value` is then its secret fields as a JSON object, which only the
    /// plug-in ever gets; a sandbox logs in to it with a placeholder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<PluginCred>,
    /// Set for a cloud account: `value` is then the AWS secret access key,
    /// the GCP service account's JSON key as base64, or the Azure client
    /// secret, which no sandbox ever gets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud: Option<dine_proto::cloud::CloudSpec>,
    /// For a cloud account: what the control plane last minted from it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud_state: Option<CloudState>,
    /// A name of its person's own ("aws-personal"), shown instead of its
    /// id; requests keep using the id. A connection keeps its own in
    /// `connection.label`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// The short-lived tokens the control plane minted from a cloud account,
/// and how minting last went. Workers get these, never the account's secret.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CloudState {
    #[serde(default)]
    pub minted: Vec<Minted>,
    /// A GCP project's number, which gcloud asks the metadata server for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_number: Option<String>,
    /// Why the last minting failed, in plain words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The cloud refused the account's secret: it must be replaced.
    #[serde(default)]
    pub refused: bool,
}

/// One short-lived token: msb swaps it in, in the Authorization header,
/// for `hosts` only.
#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Minted {
    /// "gcp", or an Azure resource ("arm", "graph", ...).
    pub key: String,
    pub token: String,
    /// Unix seconds.
    pub expires: u64,
    pub hosts: Vec<String>,
}

impl std::fmt::Debug for Minted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Minted")
            .field("key", &self.key)
            .field("expires", &self.expires)
            .field("hosts", &self.hosts)
            .finish_non_exhaustive()
    }
}

/// What a credential is, which never changes under one name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Token,
    OAuth,
    Ssh,
    Kube,
    Db,
    Plugin,
    Cloud,
}

impl std::fmt::Display for Kind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Kind::Token => "a token",
            Kind::OAuth => "an OAuth sign-in",
            Kind::Ssh => "an SSH key",
            Kind::Kube => "a Kubernetes cluster",
            Kind::Db => "a database",
            Kind::Plugin => "a plug-in's credential",
            Kind::Cloud => "a cloud account",
        })
    }
}

impl Credential {
    pub fn kind(&self) -> Kind {
        match self {
            Credential { cloud: Some(_), .. } => Kind::Cloud,
            Credential { ssh: Some(_), .. } => Kind::Ssh,
            Credential { kube: Some(_), .. } => Kind::Kube,
            Credential { db: Some(_), .. } => Kind::Db,
            Credential {
                plugin: Some(_), ..
            } => Kind::Plugin,
            Credential { oauth: Some(_), .. } => Kind::OAuth,
            _ => Kind::Token,
        }
    }

    /// A value pasted in and sent in a header to its hosts, and nothing
    /// more: no account, key or connection behind it.
    pub fn is_plain_token(&self) -> bool {
        self.kind() == Kind::Token && self.connection.is_none() && !self.brokered()
    }
}

/// What a worker gets of `c` for a sandbox it runs: everything but a
/// cloud account's long-lived secret, of which it gets only what the
/// control plane minted (`cloud_state`).
pub fn for_worker(c: Credential) -> Credential {
    match c.cloud {
        Some(_) => Credential {
            value: String::new(),
            ..c
        },
        None => c,
    }
}

/// What a plug-in credential holds besides its secrets.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PluginCred {
    /// The plug-in that serves it.
    pub plugin: String,
    /// Its fields that are not secret.
    #[serde(default)]
    pub fields: std::collections::BTreeMap<String, String>,
}

/// The `env` of a plug-in credential: it names the kind, never a variable.
pub const PLUGIN_ENV: &str = "DINE_CRED_PLUGIN";

/// The most bytes of a plug-in credential's secrets, as JSON.
const MAX_PLUGIN_VALUE: usize = 64 * 1024;

/// The variable each cloud account names, one per provider in a sandbox.
pub fn cloud_env(spec: &dine_proto::cloud::CloudSpec) -> &'static str {
    match spec {
        dine_proto::cloud::CloudSpec::Aws { .. } => "AWS_ACCESS_KEY_ID",
        dine_proto::cloud::CloudSpec::Gcp { .. } => "GOOGLE_CLOUD_PROJECT",
        dine_proto::cloud::CloudSpec::Azure { .. } => "AZURE_CLIENT_ID",
    }
}

/// What a database credential holds besides its password.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Database {
    /// `postgres`, the only engine dine's proxy speaks.
    pub engine: String,
    pub host: String,
    pub port: u16,
    pub database: String,
    pub user: String,
    /// The machine network it is reached from.
    pub network: String,
    pub sslmode: crate::pg_proxy::SslMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_name: Option<String>,
    /// A CA to trust, PEM; else the public web roots.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca: Option<String>,
    pub read_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub statement_timeout_ms: Option<u64>,
}

/// The variable a database credential names: the sandbox's connection URL.
pub const DB_ENV: &str = "DATABASE_URL";

/// The sandbox variable holding database `name`'s URL (its name as people
/// know it, without a private prefix): `warehouse-eu` is
/// `DATABASE_URL_WAREHOUSE_EU`.
pub fn db_url_var(name: &str) -> String {
    let suffix: String = name
        .chars()
        .map(|c| match c.is_ascii_alphanumeric() {
            true => c.to_ascii_uppercase(),
            false => '_',
        })
        .collect();
    format!("{DB_ENV}_{suffix}")
}

/// The longest statement timeout a credential takes: a day.
pub const MAX_STATEMENT_TIMEOUT_MS: u64 = 24 * 3600 * 1000;

/// The largest CA a database takes: AWS RDS's global bundle, every
/// region's roots, is about 170 KiB.
pub const MAX_CA: usize = 1 << 20;

/// AWS RDS's global trust store, as AWS publishes it at
/// https://truststore.pki.rds.amazonaws.com/global/global-bundle.pem, and
/// its SHA-256 when it was taken (114 certificates, all Amazon RDS roots).
const RDS_CA: &str = include_str!("rds-global-bundle.pem");
const RDS_CA_SHA256: &str = "90a6f1a7978a1b1b096dca6c57511ca48d3b8cf052f8e704baf358f34ea2f21b";

/// The CA a database is checked against: `rds` (or none given for a
/// host under `.rds.amazonaws.com`) is AWS RDS's bundled trust store; any
/// other value is the PEM given; none is the public web roots.
pub fn database_ca(host: &str, ca: Option<String>) -> Result<Option<String>, String> {
    let rds = || {
        use sha2::Digest;
        let hash = sha2::Sha256::digest(RDS_CA.as_bytes());
        let hex: String = hash.iter().map(|b| format!("{b:02x}")).collect();
        match hex == RDS_CA_SHA256 {
            true => Ok(Some(RDS_CA.to_owned())),
            false => Err("the bundled AWS RDS CA does not match its SHA-256".to_owned()),
        }
    };
    match ca.filter(|c| !c.trim().is_empty()) {
        Some(c) if c.trim() == "rds" => rds(),
        Some(c) => Ok(Some(c)),
        None if host
            .trim()
            .to_ascii_lowercase()
            .ends_with(".rds.amazonaws.com") =>
        {
            rds()
        }
        None => Ok(None),
    }
}

/// Why dine cannot use database `d` safely, in plain words.
pub fn check_database(d: &Database) -> Result<(), String> {
    if !dine_proto::db::ENGINES.contains(&d.engine.as_str()) {
        return Err(format!(
            "{} is not supported yet: dine's database proxy speaks Postgres only",
            d.engine
        ));
    }
    let ip = d.host.parse::<std::net::IpAddr>().ok();
    if ip.is_none() && !valid_domain(&d.host) {
        return Err(format!("{:?} is not a host name or address", d.host));
    }
    if d.port == 0 {
        return Err("port 0 is not a port".into());
    }
    let word = |what: &str, v: &str| {
        if v.is_empty() || v.len() > 63 || v.contains(char::is_control) {
            Err(format!(
                "the {what} must be 1 to 63 characters, none of them control characters"
            ))
        } else {
            Ok(())
        }
    };
    word("database name", &d.database)?;
    word("user", &d.user)?;
    if dine_proto::network_name(&d.network).as_deref() != Some(d.network.as_str()) {
        return Err(format!(
            "{:?} is not a network name: use a-z, 0-9 and -, up to 32 characters, as in dine machine set --network",
            d.network
        ));
    }
    if d.sslmode == crate::pg_proxy::SslMode::Disable {
        let private = ip.is_some_and(|ip| {
            ip.is_loopback()
                || dine_proto::private_cidr(&format!(
                    "{ip}/{}",
                    if ip.is_ipv4() { 32 } else { 128 }
                ))
                .is_some()
        });
        if !private {
            return Err(format!(
                "sslmode disable sends the session in plain text, so it is only for a database at a private address on the machine's network; {} is not one: use verify-full or require",
                d.host
            ));
        }
    }
    if let Some(n) = &d.tls_name
        && !valid_domain(n)
    {
        return Err(format!("{n:?} is not a name a certificate can be for"));
    }
    if let Some(ca) = &d.ca {
        use rustls::pki_types::pem::PemObject;
        if ca.len() > MAX_CA {
            return Err(format!(
                "the CA file is {} KiB, over 1 MiB: give only the certificates the database needs",
                ca.len() / 1024
            ));
        }
        let certs = rustls::pki_types::CertificateDer::pem_slice_iter(ca.as_bytes()).count();
        if certs == 0 {
            return Err(
                "the CA file holds no PEM certificate (-----BEGIN CERTIFICATE-----)".into(),
            );
        }
    }
    if d.statement_timeout_ms
        .is_some_and(|t| t == 0 || t > MAX_STATEMENT_TIMEOUT_MS)
    {
        return Err("the statement timeout must be between 1 ms and a day".into());
    }
    Ok(())
}

/// What a Kubernetes cluster credential holds besides its token or key.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct KubeCluster {
    /// The kubeconfig context it came from.
    pub context: String,
    pub server: String,
    /// The server's CA, PEM. `None`: publicly trusted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca: Option<String>,
    /// The client certificate, PEM, when it logs in with one; else `value`
    /// is a bearer token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_cert: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// The only namespaces agents may use; empty: every one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub namespaces: Vec<String>,
    #[serde(default)]
    pub read_only: bool,
    /// For a managed cluster: how its plugin logs in, and the cloud account
    /// the control plane makes its token from (kept in `cloud_state`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud: Option<KubeCloud>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct KubeCloud {
    pub login: crate::kubeconfig::CloudLogin,
    /// The cloud account's vault name.
    pub account: String,
}

/// The variable a cluster credential names: the sandbox's kubeconfig.
pub const KUBE_ENV: &str = "KUBECONFIG";

/// What an SSH key credential holds besides its private key.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SshKey {
    pub label: String,
    /// The `authorized_keys` line.
    pub public: String,
    /// Where it may be used (`dine_proto::ssh::SshHost`).
    pub hosts: Vec<String>,
    /// The host keys pinned for its hosts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub known_hosts: Vec<dine_proto::ssh::KnownHost>,
}

/// The variable an SSH key credential names: the sandbox's agent socket.
pub const SSH_ENV: &str = "SSH_AUTH_SOCK";

/// Which provider and account a connected credential is.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Connection {
    pub provider: String,
    pub account: String,
    /// A name its person gave it, shown in place of the provider's words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The account's picture as a `data:` URL, so the browser asks no third party.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<String>,
    /// For an API token connection (`TokenProvider`): the token's scope,
    /// as the service reported it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_scope: Option<String>,
    /// For an OAuth connection: the id of the owner's client it came
    /// through. None in what an older dine stored: see `connect::uses`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
    /// For an API token connection: the service's id for the token, so
    /// the same token pasted again updates its connection and another
    /// token of the same account is a connection of its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_id: Option<String>,
    /// For a ChatGPT (Codex) device-code connection: the OpenAI id_token (a
    /// JWT) with its signature replaced (`crate::codex::unsigned`), which
    /// Codex parses locally for the account and plan, and the ChatGPT account
    /// id (a UUID) it routes with. A real, signed id_token would grant an API
    /// key by token exchange; this one grants nothing, so both go into the
    /// sandbox as plain values, written into `~/.codex/auth.json` by the boot
    /// step (`presets::CODEX_AUTH_FILE`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    /// For a ChatGPT (Codex) connection: whether it also reaches the apps
    /// and plugins connected to the ChatGPT account (`dine connect chatgpt
    /// --apps`). Without it the guard puts the access token only on Codex's
    /// own paths (`api_guard::credential_paths`). OpenAI grants every sign-in
    /// the same OAuth scopes, so this, not the scopes, says which it is
    /// (`crate::codex::catalogue_scopes`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub apps: bool,
    /// The accounts and zones the token reached when it was connected
    /// (Cloudflare), and when it expires, in Unix seconds.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accounts: Vec<dine_proto::connectors::Reached>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub zones: Vec<dine_proto::connectors::Reached>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires: Option<u64>,
}

impl Connection {
    /// Whether it reaches more than its agent's model: a ChatGPT connection
    /// made with `--apps` also reaches the apps and plugins connected to the
    /// ChatGPT account (mail, files). Its token then goes to any ChatGPT
    /// path (`api_guard::credential_paths`), an orchestrator asks before
    /// typing into a sandbox that holds it (`policy::powers`), and no agent
    /// gets it unless it is chosen for it.
    pub fn reaches_chatgpt_apps(&self) -> bool {
        self.provider == "chatgpt" && self.apps
    }
}

impl Credential {
    /// Whether dined uses it for the sandbox itself (an SSH key, a
    /// cluster): it is never an msb secret and has no account to check.
    pub fn brokered(&self) -> bool {
        self.ssh.is_some()
            || self.kube.is_some()
            || self.db.is_some()
            || self.cloud.is_some()
            || self.plugin.is_some()
    }

    /// A plug-in credential's secret fields.
    pub fn plugin_secrets(&self) -> Option<std::collections::BTreeMap<String, String>> {
        self.plugin.as_ref()?;
        serde_json::from_str(&self.value).ok()
    }

    /// The database dined's proxy logs in to, and its guard, for a database.
    pub fn db_upstream(&self) -> Option<(crate::pg_proxy::Upstream, crate::pg_proxy::Guard)> {
        let d = self.db.as_ref()?;
        Some((
            crate::pg_proxy::Upstream {
                host: d.host.clone(),
                port: d.port,
                database: d.database.clone(),
                user: d.user.clone(),
                password: self.value.clone(),
                tls: crate::pg_proxy::Tls {
                    mode: d.sslmode,
                    name: d.tls_name.clone(),
                    ca: d.ca.clone(),
                },
            },
            crate::pg_proxy::Guard {
                read_only: d.read_only,
                statement_timeout_ms: d.statement_timeout_ms,
            },
        ))
    }

    /// Every host its real value is used with: its hosts, a cluster's
    /// API server and an SSH key's hosts (each one host, not a range),
    /// which dined reaches itself.
    pub fn reached_hosts(&self) -> Vec<String> {
        let mut out = self.hosts.clone();
        out.extend(self.ssh.iter().flat_map(|k| {
            k.hosts
                .iter()
                .filter_map(|h| h.parse::<dine_proto::ssh::SshHost>().ok()?.concrete())
        }));
        let server = self.kube.as_ref().and_then(|k| {
            let rest = k.server.strip_prefix("https://")?;
            let authority = rest.split('/').next()?;
            let host = match authority.strip_prefix('[') {
                Some(v6) => v6.split(']').next()?,
                None => authority.split(':').next()?,
            };
            Some(host.to_ascii_lowercase())
        });
        out.extend(server);
        out
    }

    /// The upstream dined's Kubernetes proxy logs in to, for a cluster.
    pub fn kube_upstream(&self) -> Option<crate::kube_proxy::Upstream> {
        let k = self.kube.as_ref()?;
        let auth = match &k.client_cert {
            // A managed cluster's token, made by the control plane.
            None if k.cloud.is_some() => crate::kube_proxy::Auth::Bearer(
                self.cloud_state
                    .as_ref()?
                    .minted
                    .iter()
                    .find(|m| m.key == "kube")?
                    .token
                    .clone(),
            ),
            None => crate::kube_proxy::Auth::Bearer(self.value.clone()),
            Some(cert_pem) => crate::kube_proxy::Auth::ClientCert {
                cert_pem: cert_pem.clone(),
                key_pem: data_encoding::BASE64
                    .decode(self.value.as_bytes())
                    .ok()
                    .and_then(|b| String::from_utf8(b).ok())?,
            },
        };
        Some(crate::kube_proxy::Upstream {
            server: k.server.clone(),
            ca: k.ca.clone(),
            auth,
        })
    }

    /// Whether an agent started without a chosen list gets it. One stored
    /// before the setting existed stays on when it is an agent's own sign-in
    /// or GitHub, so agents keep working after an upgrade; anything else is off.
    pub fn granted_by_default(&self) -> bool {
        self.grant_by_default.unwrap_or_else(|| {
            self.env == "GH_TOKEN" || crate::presets::sign_in_envs().any(|e| e == self.env)
        })
    }
}

/// `c` as it works now: an OAuth connection reaches the hosts its
/// provider's catalogue gives its scopes today, so a host added to the
/// catalogue reaches connections made before.
fn current(mut c: Credential) -> Credential {
    let hosts = match (&c.connection, &c.oauth) {
        (Some(conn), Some(o)) => dine_proto::connectors::provider(&conn.provider)
            .map(|p| p.hosts_for(&o.scopes))
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    if !hosts.is_empty() {
        c.hosts = hosts;
    }
    c
}

impl std::fmt::Debug for Credential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credential")
            .field("name", &self.name)
            .field("env", &self.env)
            .field("hosts", &self.hosts)
            .field("headers", &self.headers)
            .field("grant_by_default", &self.grant_by_default)
            .field("identity", &self.identity.as_ref().map(|i| i.status))
            .field("oauth", &self.oauth)
            .field("connection", &self.connection)
            .field("ssh", &self.ssh)
            .field("kube", &self.kube.as_ref().map(|k| &k.server))
            .field("db", &self.db)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum VaultError {
    #[error("credential names use a-z, 0-9 and -, up to 40 characters: {0:?}")]
    BadName(String),
    #[error(
        "{0:?} is not an allowed variable name: use capitals ending in _TOKEN, _API_KEY, _KEY, _SECRET, _PASSWORD or _PAT"
    )]
    BadEnv(String),
    #[error("{0:?} is not a host name a credential can be sent to")]
    BadHost(String),
    #[error("{0:?} is not an HTTP header name")]
    BadHeader(String),
    #[error("an SSH key's hosts must be checked with dine_proto::ssh::ssh_hosts")]
    BadSshHosts,
    #[error("a credential needs at least one host")]
    NoHosts,
    #[error("the value is empty, too long, or contains a line break")]
    BadValue,
    #[error("no credential named {0}")]
    Missing(String),
    #[error(
        "{name} is {stored}, and a credential's kind never changes in place: remove it first to store {given} under that name"
    )]
    OtherKind {
        name: String,
        stored: Kind,
        given: Kind,
    },
    #[error(
        "{0} is {1}: only a plain token's stored value can be kept while what it is changes; store the new one with its own command"
    )]
    KeepsKind(String, Kind),
    #[error("a host key is a line like: ssh-ed25519 AAAA... (Ed25519 or ECDSA P-256)")]
    BadHostKey,
    #[error(
        "{0} has a different host key pinned already; if it changed on purpose, unpin it first (dine ssh-key unpin)"
    )]
    Pinned(String),
    #[error("{0} is not an SSH key")]
    NotSsh(String),
    #[error("{0} is not a Kubernetes cluster")]
    NotKube(String),
    #[error("{0} is not a database")]
    NotDb(String),
    #[error("{0} is not a pasted token: sign it in again where it was connected, or add it again")]
    NotToken(String),
    #[error("an OAuth token endpoint must be an https:// address")]
    BadTokenUrl,
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Db(#[from] DbError),
    #[error("credentials are kept on the fleet's control plane, not on this machine")]
    Elsewhere,
}

/// The real value is set in the environment of `msb` on the host, so a
/// credential's variable must look like a credential: it must end in one of
/// these, and must not start with a prefix that programs read as settings.
const SUFFIXES: &[&str] = &["_TOKEN", "_API_KEY", "_KEY", "_SECRET", "_PASSWORD", "_PAT"];
const FORBIDDEN_PREFIXES: &[&str] = &[
    "LD_", "DYLD_", "GCONV", "SSL_", "MSB_", "DINE_", "NODE_", "RUST_", "PYTHON", "MALLOC_",
    "GLIBC_",
];

/// A name is also a file name in the vault, so it is checked before any use.
fn check_name(name: &str) -> Result<(), VaultError> {
    let ok = !name.is_empty()
        && name.len() <= 40
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !name.starts_with('-');
    if ok {
        Ok(())
    } else {
        Err(VaultError::BadName(name.into()))
    }
}

pub fn check(c: &Credential) -> Result<(), VaultError> {
    check_name(&c.name)?;
    if let Some(k) = &c.ssh {
        return check_ssh(c, k);
    }
    if let Some(k) = &c.kube {
        return check_kube(c, k);
    }
    if let Some(spec) = &c.cloud {
        let ok = c.env == cloud_env(spec)
            && c.hosts.is_empty()
            && c.oauth.is_none()
            && spec.problem().is_none()
            && !c.value.is_empty()
            && c.value.len() <= 64 * 1024
            && !c.value.contains(['\n', '\r', '\0']);
        return if ok {
            Ok(())
        } else {
            Err(VaultError::BadValue)
        };
    }
    if let Some(p) = &c.plugin {
        return check_plugin(c, p);
    }
    if let Some(d) = &c.db {
        let ok = c.env == DB_ENV
            && c.hosts.is_empty()
            && c.oauth.is_none()
            && c.ssh.is_none()
            && c.kube.is_none()
            && check_database(d).is_ok()
            && !c.value.is_empty()
            && c.value.len() <= 4096
            && !c.value.contains(['\n', '\r', '\0']);
        return if ok {
            Ok(())
        } else {
            Err(VaultError::BadValue)
        };
    }
    let env_ok = !c.env.is_empty()
        && c.env.len() <= 64
        && c.env
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        && !c.env.as_bytes()[0].is_ascii_digit()
        && SUFFIXES
            .iter()
            .any(|s| c.env.ends_with(s) && c.env.len() > s.len())
        && !FORBIDDEN_PREFIXES.iter().any(|p| c.env.starts_with(p));
    if !env_ok {
        return Err(VaultError::BadEnv(c.env.clone()));
    }
    if c.hosts.is_empty() {
        return Err(VaultError::NoHosts);
    }
    if let Some(h) = c.hosts.iter().find(|h| !valid_domain(h)) {
        return Err(VaultError::BadHost(h.clone()));
    }
    // Names go inside msb's `headers=[...]` option, so no separators at all.
    let header_ok = |h: &String| {
        !h.is_empty()
            && h.len() <= 64
            && h.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    };
    if let Some(h) = c.headers.iter().find(|h| !header_ok(h)) {
        return Err(VaultError::BadHeader(h.clone()));
    }
    if c.value.is_empty() || c.value.len() > 16 * 1024 || c.value.contains(['\n', '\r', '\0']) {
        return Err(VaultError::BadValue);
    }
    if let Some(o) = &c.oauth {
        let host = o
            .token_url
            .strip_prefix("https://")
            .and_then(|r| r.split('/').next());
        // Plain http only to this machine itself (stand-ins in tests).
        let local = ["http://127.0.0.1:", "http://[::1]:", "http://localhost:"]
            .iter()
            .any(|p| o.token_url.starts_with(p));
        if !host.is_some_and(valid_domain) && !local {
            return Err(VaultError::BadTokenUrl);
        }
        let ok = |v: &str| !v.is_empty() && v.len() <= 4096 && !v.contains(['\n', '\r', '\0']);
        // A public OAuth client (device-code, e.g. ChatGPT for Codex) has no
        // secret, so an empty one is allowed; it is just never sent (oauth.rs).
        let secret_ok = |v: &str| v.len() <= 4096 && !v.contains(['\n', '\r', '\0']);
        if !ok(&o.client_id) || !secret_ok(&o.client_secret) || !ok(&o.refresh_token) {
            return Err(VaultError::BadValue);
        }
    }
    Ok(())
}

/// A plug-in credential's form: what its manifest says of it is checked
/// where the plug-in is installed (`Manifest::check_values`).
fn check_plugin(c: &Credential, p: &PluginCred) -> Result<(), VaultError> {
    use dine_proto::cred_plugin::{MAX_FIELD, MAX_FIELDS, MAX_SECRET};
    let name_ok = |k: &String| {
        (1..=32).contains(&k.len())
            && k.starts_with(|c: char| c.is_ascii_lowercase())
            && k.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    };
    let secrets = c.plugin_secrets();
    let ok = c.env == PLUGIN_ENV
        && c.hosts.is_empty()
        && c.headers.is_empty()
        && c.oauth.is_none()
        && c.ssh.is_none()
        && c.kube.is_none()
        && c.db.is_none()
        && c.cloud.is_none()
        && dine_proto::cred_plugin::check_name(&p.plugin).is_ok()
        && p.fields.len() <= MAX_FIELDS
        && p.fields
            .iter()
            .all(|(k, v)| name_ok(k) && v.len() <= MAX_FIELD && !v.contains(char::is_control))
        && c.value.len() <= MAX_PLUGIN_VALUE
        && !c.value.contains(['\n', '\r', '\0'])
        && secrets.as_ref().is_some_and(|s| {
            !s.is_empty()
                && s.len() <= MAX_FIELDS
                && s.iter().all(|(k, v)| {
                    name_ok(k)
                        && !p.fields.contains_key(k)
                        && !v.is_empty()
                        && v.len() <= MAX_SECRET
                })
        });
    match ok {
        true => Ok(()),
        false => Err(VaultError::BadValue),
    }
}

fn check_kube(c: &Credential, k: &KubeCluster) -> Result<(), VaultError> {
    let pem_ok = |s: &str| s.len() <= 64 * 1024 && !s.contains('\0');
    let server_ok = k
        .server
        .strip_prefix("https://")
        .and_then(|r| r.split(['/', ':']).next())
        .is_some_and(|h| h.parse::<std::net::IpAddr>().is_ok() || valid_domain(h))
        && !k.server.contains(char::is_whitespace);
    let ok = c.env == KUBE_ENV
        && c.hosts.is_empty()
        && c.oauth.is_none()
        && c.ssh.is_none()
        && server_ok
        && !k.context.is_empty()
        && k.context.len() <= 256
        && !k.context.contains(char::is_control)
        && k.ca.as_deref().is_none_or(pem_ok)
        && k.client_cert.as_deref().is_none_or(pem_ok)
        && k.namespace
            .as_deref()
            .is_none_or(dine_proto::kube::valid_namespace)
        && dine_proto::kube::namespaces(&k.namespaces).ok().as_ref() == Some(&k.namespaces)
        && !c.value.is_empty()
        && c.value.len() <= 64 * 1024
        && !c.value.contains(['\n', '\r', '\0']);
    if ok {
        Ok(())
    } else {
        Err(VaultError::BadValue)
    }
}

fn check_ssh(c: &Credential, k: &SshKey) -> Result<(), VaultError> {
    let key = crate::ssh_key::PrivateKey::from_value(&c.value).map_err(|_| VaultError::BadValue)?;
    let one_line = |s: &str| !s.contains(char::is_control) && s.len() <= 256;
    if c.env != SSH_ENV
        || !c.hosts.is_empty()
        || c.oauth.is_some()
        || !one_line(&k.label)
        || !k.public.starts_with(&key.public_line(""))
        || !one_line(&k.public)
    {
        return Err(VaultError::BadValue);
    }
    if dine_proto::ssh::ssh_hosts(&k.hosts).ok().as_ref() != Some(&k.hosts) {
        return Err(VaultError::BadSshHosts);
    }
    let pinned_ok = |h: &dine_proto::ssh::KnownHost| {
        crate::ssh_key::parse_public_line(&h.key).is_some()
            && h.port > 0
            && (h.host.parse::<std::net::IpAddr>().is_ok() || valid_domain(&h.host))
    };
    if k.known_hosts.len() > 256 || !k.known_hosts.iter().all(pinned_ok) {
        return Err(VaultError::BadValue);
    }
    Ok(())
}

/// The credentials in the control plane's database. A worker has none:
/// it asks the control plane for the ones each of its sandboxes is granted.
pub struct Vault {
    db: Option<Arc<Db>>,
    /// Names written or removed since `changes` last looked.
    changed: std::sync::Mutex<std::collections::BTreeSet<String>>,
    wake: tokio::sync::Notify,
}

impl Vault {
    pub fn on(db: Arc<Db>) -> Vault {
        Vault {
            db: Some(db),
            changed: Default::default(),
            wake: tokio::sync::Notify::new(),
        }
    }

    /// A worker's: every call says the credentials are elsewhere.
    pub fn elsewhere() -> Vault {
        Vault {
            db: None,
            changed: Default::default(),
            wake: tokio::sync::Notify::new(),
        }
    }

    /// Waits for credentials to be written or removed, and names them.
    pub async fn changes(&self) -> Vec<String> {
        loop {
            let names: Vec<String> = std::mem::take(&mut *self.changed.lock().unwrap())
                .into_iter()
                .collect();
            if !names.is_empty() {
                return names;
            }
            self.wake.notified().await;
        }
    }

    fn touched(&self, name: &str) {
        self.changed.lock().unwrap().insert(name.to_owned());
        self.wake.notify_one();
    }

    fn db(&self) -> Result<&Db, VaultError> {
        self.db.as_deref().ok_or(VaultError::Elsewhere)
    }

    /// Stores `c`. Unless it says otherwise, a new credential is not granted
    /// by default, and a new value for a stored one keeps its setting. The
    /// account found for the stored value is kept only if the value is the same.
    pub fn add(&self, mut c: Credential) -> Result<(), VaultError> {
        c.hosts = c.hosts.iter().map(|h| h.to_ascii_lowercase()).collect();
        check(&c)?;
        let before = self.get(&c.name).ok();
        // A credential's kind never changes in place: an account, a key or
        // a cluster stored under a name is never overwritten by a token of
        // another kind (or the other way round) without removing it first.
        if let Some(b) = &before
            && b.kind() != c.kind()
        {
            return Err(VaultError::OtherKind {
                name: c.name.clone(),
                stored: b.kind(),
                given: c.kind(),
            });
        }
        if c.grant_by_default.is_none() {
            c.grant_by_default = Some(before.as_ref().is_some_and(|b| b.granted_by_default()));
        }
        if c.tags.is_empty() {
            c.tags = before.as_ref().map(|b| b.tags.clone()).unwrap_or_default();
        }
        if c.label.is_none() {
            c.label = before.as_ref().and_then(|b| b.label.clone());
        }
        c.identity = before
            .filter(|b| b.value == c.value)
            .and_then(|b| b.identity);
        c.stored = Some(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
        );
        self.write(&c)
    }

    /// Replaces token credential `name`'s value in place: everything else
    /// stays. Whose it is is found again for the new value. Refused for a
    /// credential that signs in again instead of taking a pasted value.
    pub fn set_value(&self, name: &str, value: &str) -> Result<(), VaultError> {
        let mut c = self.get(name)?;
        if c.oauth.is_some() || c.connection.is_some() || c.brokered() {
            return Err(VaultError::NotToken(name.into()));
        }
        if c.value == value {
            return Ok(());
        }
        c.value = value.to_owned();
        c.identity = None;
        c.stored = Some(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
        );
        check(&c)?;
        self.write(&c)
    }

    /// Records whose `name` is, found with `value`. Ignored (false) when
    /// that is no longer the stored value, so a slow check cannot label a
    /// newer value with the old one's account.
    pub fn set_identity(
        &self,
        name: &str,
        value: &str,
        identity: dine_proto::CredIdentity,
    ) -> Result<bool, VaultError> {
        let mut c = self.get(name)?;
        if c.value != value {
            return Ok(false);
        }
        c.identity = Some(identity);
        self.write(&c)?;
        Ok(true)
    }

    /// Stores `c` with the value already stored under its name (its own is
    /// ignored), to change where a credential goes without pasting it again.
    /// Only a plain token: the stored secret of anything else (a cloud
    /// account, an SSH key, a cluster, a database, a plug-in's, an OAuth or
    /// connected credential) is never turned into a token sent to new hosts.
    pub fn add_keeping_value(&self, mut c: Credential) -> Result<(), VaultError> {
        let before = self.get(&c.name)?;
        if !before.is_plain_token() {
            return Err(VaultError::KeepsKind(c.name.clone(), before.kind()));
        }
        c.value = before.value;
        c.oauth = before.oauth;
        // Which account it is comes from the provider; only its name is the person's.
        c.connection = before.connection.map(|b| Connection {
            label: c.connection.as_ref().and_then(|n| n.label.clone()),
            ..b
        });
        self.add(c)
    }

    /// Records a refresh of OAuth credential `name`: the new access token,
    /// its expiry and scopes, and a rotated refresh token. Ignored (false)
    /// when the credential was replaced meanwhile (its refresh token is no
    /// longer `used`), so a slow refresh cannot overwrite a newer import.
    pub fn set_fresh(
        &self,
        name: &str,
        used: &str,
        fresh: crate::oauth::Fresh,
    ) -> Result<bool, VaultError> {
        let mut c = self.get(name)?;
        let Some(o) = c.oauth.as_mut().filter(|o| o.refresh_token == used) else {
            return Ok(false);
        };
        o.expires = fresh.expires;
        o.renewed = Some(crate::daemon::now());
        o.error = None;
        o.refused = false;
        if !fresh.scopes.is_empty() {
            o.scopes = fresh.scopes;
        }
        if let Some(r) = fresh.refresh_token {
            o.refresh_token = r;
        }
        c.value = fresh.access_token;
        check(&c)?;
        self.write(&c)?;
        Ok(true)
    }

    /// Records why refreshing OAuth credential `name` failed, and whether
    /// the service refused the refresh token, unless it was replaced
    /// meanwhile. Returns whether this is news: it was not refused before.
    pub fn set_refresh_error(
        &self,
        name: &str,
        used: &str,
        why: &str,
        refused: bool,
    ) -> Result<bool, VaultError> {
        let mut c = self.get(name)?;
        let Some(o) = c.oauth.as_mut().filter(|o| o.refresh_token == used) else {
            return Ok(false);
        };
        let news = refused && !o.refused;
        o.error = Some(why.to_owned());
        o.refused = refused;
        self.write(&c)?;
        Ok(news)
    }

    /// Sets whether agents started without a chosen list get `name`.
    pub fn set_default(&self, name: &str, on: bool) -> Result<(), VaultError> {
        let mut c = self.get(name)?;
        c.grant_by_default = Some(on);
        self.write(&c)
    }

    /// Replaces SSH key `name`'s hosts, as `dine_proto::ssh::ssh_hosts` keeps them.
    pub fn set_ssh_hosts(&self, name: &str, hosts: Vec<String>) -> Result<(), VaultError> {
        let mut c = self.get(name)?;
        let k = c
            .ssh
            .as_mut()
            .ok_or_else(|| VaultError::NotSsh(name.into()))?;
        k.hosts = hosts;
        check(&c)?;
        self.write(&c)
    }

    /// Replaces cluster `name`'s limits (namespaces as
    /// `dine_proto::kube::namespaces` keeps them).
    pub fn set_kube_limits(
        &self,
        name: &str,
        namespaces: Vec<String>,
        read_only: bool,
    ) -> Result<(), VaultError> {
        let mut c = self.get(name)?;
        let k = c
            .kube
            .as_mut()
            .ok_or_else(|| VaultError::NotKube(name.into()))?;
        k.namespaces = namespaces;
        k.read_only = read_only;
        check(&c)?;
        self.write(&c)
    }

    /// Replaces database `name`'s guard.
    pub fn set_db_guard(
        &self,
        name: &str,
        read_only: bool,
        statement_timeout_ms: Option<u64>,
    ) -> Result<(), VaultError> {
        let mut c = self.get(name)?;
        let d =
            c.db.as_mut()
                .ok_or_else(|| VaultError::NotDb(name.into()))?;
        d.read_only = read_only;
        d.statement_timeout_ms = statement_timeout_ms;
        check(&c)?;
        self.write(&c)
    }

    /// Pins `keys` for `host`:`port` of SSH key `name`, unless that host
    /// has pinned keys already. Returns whether it pinned them.
    pub fn pin(
        &self,
        name: &str,
        host: &str,
        port: u16,
        keys: &[String],
        from: Option<String>,
    ) -> Result<bool, VaultError> {
        let mut c = self.get(name)?;
        let k = c
            .ssh
            .as_mut()
            .ok_or_else(|| VaultError::NotSsh(name.into()))?;
        let host = host.to_ascii_lowercase();
        let pinned: Vec<&String> = k
            .known_hosts
            .iter()
            .filter(|h| h.host == host && h.port == port)
            .map(|h| &h.key)
            .collect();
        if keys.is_empty() {
            return Ok(false);
        }
        if !pinned.is_empty() {
            let same = keys.iter().all(|n| {
                pinned.iter().any(|p| {
                    p.split_whitespace()
                        .take(2)
                        .eq(n.split_whitespace().take(2))
                })
            });
            return match same {
                true => Ok(false),
                false => Err(VaultError::Pinned(format!("{host}:{port}"))),
            };
        }
        let at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let from = from.map(|f| f.chars().filter(|c| !c.is_control()).take(80).collect());
        for key in keys {
            let line = crate::ssh_key::parse_public_line(key)
                .and_then(|b| crate::ssh_key::public_line_of(&b))
                .ok_or(VaultError::BadHostKey)?;
            k.known_hosts.push(dine_proto::ssh::KnownHost {
                host: host.clone(),
                port,
                key: line,
                from: from.clone(),
                at,
            });
        }
        check(&c)?;
        self.write(&c)?;
        Ok(true)
    }

    /// Forgets the pinned keys of `host`:`port` of SSH key `name`.
    pub fn unpin(&self, name: &str, host: &str, port: u16) -> Result<(), VaultError> {
        let mut c = self.get(name)?;
        let k = c
            .ssh
            .as_mut()
            .ok_or_else(|| VaultError::NotSsh(name.into()))?;
        let host = host.to_ascii_lowercase();
        k.known_hosts
            .retain(|h| !(h.host == host && h.port == port));
        self.write(&c)
    }

    /// Records what the control plane minted from cloud account `name`,
    /// unless its secret was replaced meanwhile (it is no longer `used`).
    pub fn set_cloud_state(
        &self,
        name: &str,
        used: &str,
        state: CloudState,
    ) -> Result<bool, VaultError> {
        let mut c = self.get(name)?;
        let minted_for = c.cloud.is_some() || c.kube.as_ref().is_some_and(|k| k.cloud.is_some());
        if !minted_for || c.value != used {
            return Ok(false);
        }
        if c.cloud_state.as_ref() == Some(&state) {
            return Ok(true);
        }
        c.cloud_state = Some(state);
        self.write(&c)?;
        Ok(true)
    }

    /// Replaces `name`'s tags, as `dine_proto::cred_tags` keeps them.
    /// Names credential `name` as its person likes; `None` goes back to its
    /// own words. A connection's name is its connection's label.
    pub fn set_label(&self, name: &str, label: Option<String>) -> Result<(), VaultError> {
        let mut c = self.get(name)?;
        match c.connection.as_mut() {
            Some(conn) => conn.label = label,
            None => c.label = label,
        }
        self.write(&c)
    }

    pub fn set_tags(&self, name: &str, tags: Vec<String>) -> Result<(), VaultError> {
        let mut c = self.get(name)?;
        c.tags = tags;
        self.write(&c)
    }

    fn get(&self, name: &str) -> Result<Credential, VaultError> {
        check_name(name)?;
        self.db()?
            .credential_get(name)?
            .map(current)
            .ok_or_else(|| VaultError::Missing(name.into()))
    }

    fn write(&self, c: &Credential) -> Result<(), VaultError> {
        self.db()?.credential_put(c)?;
        self.touched(&c.name);
        Ok(())
    }

    /// When the credential was last stored, in Unix seconds (0 if unknown).
    pub fn added(&self, name: &str) -> u64 {
        self.get(name).ok().and_then(|c| c.stored).unwrap_or(0)
    }

    pub fn list(&self) -> Result<Vec<Credential>, VaultError> {
        Ok(self.db()?.credentials()?.into_iter().map(current).collect())
    }

    pub fn remove(&self, name: &str) -> Result<(), VaultError> {
        check_name(name)?;
        match self.db()?.credential_remove(name)? {
            true => {
                self.touched(name);
                Ok(())
            }
            false => Err(VaultError::Missing(name.into())),
        }
    }
}
