//! One credential of each kind dine gives agents, with real-looking values
//! made fresh for each test, and the values that must never be inside a
//! sandbox granted it: `no_secrets_inside.rs` (stand-in msb) and
//! `e2e_no_secrets.rs` (real microVMs) search for them.

use dine::vault::{Connection, Credential};

pub fn random(prefix: &str) -> String {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).unwrap();
    let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{prefix}{hex}")
}

/// Every credential kind, by the name the tests use for it.
pub const CASES: &[&str] = &[
    "github",
    "anthropic",
    "claude",
    "openai",
    "gemini",
    "amp",
    "copilot",
    "cursor",
    "grafana",
    "huggingface",
    "fireworks",
    "openrouter",
    "cloudflare",
    "google",
    "antigravity",
    "chatgpt",
    "cloudflare-oauth",
    "wiki",
    "cloudflare-connection",
    "slack",
    // Granted only with approval: never inside a sandbox at all.
    "twilio",
    "custom",
    "ssh",
    "kubernetes",
    "kubernetes-cert",
    "aws",
    "gcp",
    "azure",
    "postgres",
    // One per plug-in in plugins/ (`no_secrets_inside` checks each has one).
    "plugin-redis",
    "plugin-redis-py",
];

fn preset(name: &str, value: String) -> Credential {
    let p = dine::presets::CREDENTIALS
        .iter()
        .find(|p| p.name == name)
        .unwrap_or_else(|| panic!("no credential preset {name}"));
    Credential {
        // The test sandbox signs in with "anthropic": its value is replaced.
        name: match name {
            "anthropic" | "claude" => name.into(),
            _ => format!("{name}-scan"),
        },
        env: p.env.into(),
        hosts: p.hosts.iter().map(|h| h.to_string()).collect(),
        headers: p.headers.iter().map(|h| h.to_string()).collect(),
        value,
        ..Default::default()
    }
}

/// Case `name`'s credential and every value of it that must stay outside.
pub fn case(name: &str) -> (Credential, Vec<String>) {
    let prefix = match name {
        "github" => "ghp_",
        "anthropic" => "sk-ant-api03-",
        "openai" => "sk-proj-",
        "gemini" => "AIza",
        "amp" => "sgamp_",
        "copilot" => "github_pat_",
        "cursor" => "key_",
        "grafana" => "glc_",
        "huggingface" => "hf_",
        "fireworks" => "fw_",
        "openrouter" => "sk-or-v1-",
        _ => "",
    };
    match name {
        // A Claude subscription token is split: the sandbox gets the public
        // prefix and a placeholder for the rest, which stays outside too.
        "claude" => {
            let rest = random("");
            let c = preset("claude", format!("sk-ant-oat01-{rest}"));
            let v = c.value.clone();
            (c, vec![v, rest])
        }
        // dined holds the refresh token and client secret and refreshes the
        // short-lived access token itself: none of the three goes inside.
        "google" => {
            let (access, refresh, secret) = (random("ya29."), random("1//"), random("GOCSPX-"));
            let c = Credential {
                name: "google-scan".into(),
                env: "GOOGLE_WORKSPACE_CLI_TOKEN".into(),
                hosts: vec!["gmail.googleapis.com".into(), "www.googleapis.com".into()],
                headers: vec!["Authorization".into()],
                value: access.clone(),
                oauth: Some(dine::oauth::Refresh {
                    token_url: "https://oauth2.googleapis.com/token".into(),
                    client_id: "1234-abc.apps.googleusercontent.com".into(),
                    client_secret: secret.clone(),
                    refresh_token: refresh.clone(),
                    scopes: vec!["https://www.googleapis.com/auth/gmail.readonly".into()],
                    // Far ahead, so no test asks Google for a new one.
                    expires: 4_000_000_000,
                    ..Default::default()
                }),
                connection: Some(Connection {
                    provider: "google".into(),
                    account: "alice@example.com".into(),
                    ..Default::default()
                }),
                ..Default::default()
            };
            (c, vec![access, refresh, secret])
        }
        // A Google Antigravity connection: as Google's, with agy's client.
        "antigravity" => {
            let p = dine_proto::connectors::provider("antigravity").unwrap();
            let (access, refresh, secret) = (random("ya29."), random("1//"), random("GOCSPX-"));
            let scopes: Vec<String> = p.scopes.iter().map(|s| s.scope.clone()).collect();
            let c = Credential {
                name: "antigravity-scan".into(),
                env: p.env.clone(),
                hosts: p.hosts_for(&scopes),
                headers: vec![p.header.clone()],
                value: access.clone(),
                oauth: Some(dine::oauth::Refresh {
                    token_url: p.token_url.clone(),
                    client_id: dine::antigravity::CLIENT_ID.into(),
                    client_secret: secret.clone(),
                    refresh_token: refresh.clone(),
                    scopes,
                    expires: 4_000_000_000,
                    ..Default::default()
                }),
                connection: Some(Connection {
                    provider: p.id.clone(),
                    account: "alice@example.com".into(),
                    ..Default::default()
                }),
                ..Default::default()
            };
            (c, vec![access, refresh, secret])
        }
        // A ChatGPT (Codex) connection through OpenAI's token sharing: dined
        // holds the refresh token and its issued client, and the access
        // token goes toward api.openai.com only.
        "chatgpt" => {
            let p = dine_proto::connectors::provider("chatgpt").unwrap();
            let (access, refresh) = (random("at-chatgpt-access-"), random("rt-"));
            let scopes: Vec<String> = p.scopes.iter().map(|s| s.scope.clone()).collect();
            let c = Credential {
                name: "chatgpt-scan".into(),
                env: p.env.clone(),
                hosts: p.hosts_for(&scopes),
                headers: vec![p.header.clone()],
                value: access.clone(),
                oauth: Some(dine::oauth::Refresh {
                    token_url: p.token_url.clone(),
                    client_id: "oaiapp_scan".into(),
                    client_secret: String::new(),
                    refresh_token: refresh.clone(),
                    scopes,
                    expires: 4_000_000_000,
                    resource: Some(dine::codex::RESOURCE.into()),
                    ..Default::default()
                }),
                connection: Some(Connection {
                    provider: p.id.clone(),
                    account: "alice@example.com".into(),
                    ..Default::default()
                }),
                ..Default::default()
            };
            (c, vec![access, refresh])
        }
        "cloudflare-oauth" => {
            let p = dine_proto::connectors::provider("cloudflare").unwrap();
            let (access, refresh, secret) = (random("cfoa_"), random("cfor_"), random("cfcs_"));
            let scopes: Vec<String> = p.scopes.iter().map(|s| s.scope.clone()).collect();
            let c = Credential {
                name: "cloudflare-oauth-scan".into(),
                env: p.env.clone(),
                hosts: p.hosts_for(&scopes),
                headers: vec![p.header.clone()],
                value: access.clone(),
                oauth: Some(dine::oauth::Refresh {
                    token_url: p.token_url.clone(),
                    client_id: "cf-client-1".into(),
                    client_secret: secret.clone(),
                    refresh_token: refresh.clone(),
                    scopes,
                    expires: 4_000_000_000,
                    ..Default::default()
                }),
                connection: Some(Connection {
                    provider: p.id.clone(),
                    account: "alice@example.com".into(),
                    ..Default::default()
                }),
                ..Default::default()
            };
            (c, vec![access, refresh, secret])
        }
        "wiki" => {
            let p = super::wiki();
            let token = random("cb_");
            let c = Credential {
                name: "wiki-scan-read".into(),
                env: p.env.clone(),
                hosts: p.hosts.clone(),
                headers: vec![p.header.clone()],
                value: token.clone(),
                connection: Some(Connection {
                    provider: p.id.clone(),
                    account: "agents".into(),
                    token_scope: Some("read".into()),
                    ..Default::default()
                }),
                ..Default::default()
            };
            (c, vec![token])
        }
        "slack" => {
            let p = dine_proto::connectors::token_provider("slack").unwrap();
            let token = random("xoxb-");
            let c = Credential {
                name: "slack-scan-token".into(),
                env: p.env.clone(),
                hosts: p.hosts.clone(),
                headers: vec![p.header.clone()],
                value: token.clone(),
                connection: Some(Connection {
                    provider: p.id.clone(),
                    account: "Example · dine-bot".into(),
                    token_scope: Some("token".into()),
                    ..Default::default()
                }),
                ..Default::default()
            };
            (c, vec![token])
        }
        "twilio" => {
            let p = dine_proto::connectors::token_provider("twilio").unwrap();
            let secret = random("tw");
            let c = Credential {
                name: "twilio-scan-send".into(),
                env: p.env.clone(),
                hosts: p.hosts.clone(),
                headers: vec![p.header.clone()],
                value: format!("AC{}:{secret}", "0".repeat(32)),
                connection: Some(Connection {
                    provider: p.id.clone(),
                    account: "Example Ltd".into(),
                    token_scope: Some("send".into()),
                    zones: vec![dine_proto::connectors::Reached {
                        id: "+15005550006".into(),
                        name: "SMS".into(),
                        account: None,
                    }],
                    ..Default::default()
                }),
                ..Default::default()
            };
            (c, vec![secret])
        }
        // The account id beside it is no secret; the token is.
        "cloudflare-connection" => {
            let p = dine_proto::connectors::token_provider("cloudflare").unwrap();
            let token = random("cf_");
            let c = Credential {
                name: "cloudflare-scan-token".into(),
                env: p.env.clone(),
                hosts: p.hosts.clone(),
                headers: vec![p.header.clone()],
                value: token.clone(),
                connection: Some(Connection {
                    provider: p.id.clone(),
                    account: "Example Co".into(),
                    token_scope: Some("token".into()),
                    accounts: vec![dine_proto::connectors::Reached {
                        id: "acc1".into(),
                        name: "Example Co".into(),
                        account: None,
                    }],
                    ..Default::default()
                }),
                ..Default::default()
            };
            (c, vec![token])
        }
        // The private key stays in dined: no placeholder, nothing at all.
        // dined's proxy logs in to the cluster; the sandbox's kubeconfig
        // holds a placeholder of its own.
        // The control plane holds the account's secret and mints from it;
        // the sandbox gets placeholders, never the secret or what was minted.
        // Minted here ahead, far from expiry, so no test asks a real cloud.
        "aws" | "gcp" | "azure" => {
            use dine::vault::{CloudState, Minted};
            use dine_proto::cloud::CloudSpec;
            let (secret, minted) = (random(""), random("minted-"));
            let (spec, key, hosts, token) = match name {
                "aws" => (
                    CloudSpec::Aws {
                        access_key_id: "AKIAIOSFODNN7EXAMPLE".into(),
                        role_arn: None,
                        external_id: None,
                        session_policy: None,
                        services: vec![],
                        regions: vec![],
                        actions: Vec::new(),
                        roles_anywhere: None,
                    },
                    "aws",
                    vec![],
                    serde_json::json!({"access_key_id": "ASIASCANEXAMPLE", "secret_access_key": minted, "session_token": format!("{minted}-token")}).to_string(),
                ),
                "gcp" => (
                    CloudSpec::Gcp {
                        project_id: "demo-project".into(),
                        client_email: "a@demo-project.iam.gserviceaccount.com".into(),
                        scopes: vec![],
                        federation: None,
                    },
                    "gcp",
                    vec!["*.googleapis.com".to_string()],
                    minted.clone(),
                ),
                _ => (
                    CloudSpec::Azure {
                        tenant_id: "00000000-0000-0000-0000-000000000001".into(),
                        client_id: "00000000-0000-0000-0000-000000000002".into(),
                        subscription_id: None,
                        resources: vec![],
                        connect: None,
                    },
                    "arm",
                    vec!["management.azure.com".to_string()],
                    minted.clone(),
                ),
            };
            let c = Credential {
                name: format!("{name}-scan"),
                env: dine::vault::cloud_env(&spec).into(),
                value: secret.clone(),
                cloud: Some(spec),
                cloud_state: Some(CloudState {
                    minted: vec![Minted {
                        key: key.into(),
                        token,
                        expires: 4_000_000_000,
                        hosts,
                    }],
                    ..Default::default()
                }),
                ..Default::default()
            };
            (c, vec![secret, minted])
        }
        "kubernetes" | "kubernetes-cert" => {
            let secret = random("");
            let (value, client_cert, needles) = match name {
                "kubernetes" => (secret.clone(), None, vec![secret]),
                _ => {
                    let pem = format!(
                        "-----BEGIN EC PRIVATE KEY-----\n{secret}\n-----END EC PRIVATE KEY-----\n"
                    );
                    let b64 = data_encoding::BASE64.encode(pem.as_bytes());
                    let cert = "-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----\n";
                    (b64.clone(), Some(cert.to_owned()), vec![secret, b64])
                }
            };
            let c = Credential {
                name: format!("{name}-scan"),
                env: dine::vault::KUBE_ENV.into(),
                value,
                kube: Some(dine::vault::KubeCluster {
                    context: "scan".into(),
                    server: "https://kube.example.com:6443".into(),
                    client_cert,
                    ..Default::default()
                }),
                ..Default::default()
            };
            (c, needles)
        }
        "ssh" => {
            let key = dine::ssh_key::PrivateKey::generate();
            let value = key.to_value();
            let c = Credential {
                name: "ssh-scan".into(),
                env: dine::vault::SSH_ENV.into(),
                value: value.clone(),
                ssh: Some(dine::vault::SshKey {
                    label: "scan".into(),
                    public: key.public_line("scan"),
                    hosts: vec!["git@git.example.org".into()],
                    ..Default::default()
                }),
                ..Default::default()
            };
            let b64 = value.strip_prefix("ed25519:").unwrap().to_owned();
            (c, vec![value, b64, "PRIVATE KEY".into()])
        }
        // A database: dined's proxy logs in with the password; the sandbox
        // gets a URL with a placeholder.
        "postgres" => {
            let password = random("pg-");
            let c = Credential {
                name: "warehouse-scan".into(),
                env: dine::vault::DB_ENV.into(),
                value: password.clone(),
                db: Some(dine::vault::Database {
                    engine: "postgres".into(),
                    host: "10.20.0.1".into(),
                    port: 5432,
                    database: "analytics".into(),
                    user: "agents".into(),
                    network: "lab".into(),
                    sslmode: dine::pg_proxy::SslMode::Disable,
                    tls_name: None,
                    ca: None,
                    read_only: true,
                    statement_timeout_ms: None,
                }),
                ..Default::default()
            };
            (c, vec![password])
        }
        // A credential a plug-in serves: only the plug-in gets the
        // password; the sandbox gets a URL with a placeholder.
        "plugin-redis" | "plugin-redis-py" => {
            let password = random("rp-");
            let c = Credential {
                name: "cache-scan".into(),
                env: dine::vault::PLUGIN_ENV.into(),
                value: serde_json::json!({ "password": password }).to_string(),
                plugin: Some(dine::vault::PluginCred {
                    plugin: name["plugin-".len()..].into(),
                    fields: [
                        ("host".to_string(), "127.0.0.1".to_string()),
                        ("port".to_string(), "6379".to_string()),
                        ("user".to_string(), "agentuser".to_string()),
                    ]
                    .into(),
                }),
                ..Default::default()
            };
            (c, vec![password])
        }
        // Built here, so the case needs no credential preset.
        "cloudflare" => {
            let v = random("");
            let c = Credential {
                name: "cloudflare-scan".into(),
                env: "CLOUDFLARE_API_TOKEN".into(),
                hosts: vec!["api.cloudflare.com".into()],
                headers: vec!["Authorization".into()],
                value: v.clone(),
                ..Default::default()
            };
            (c, vec![v])
        }
        "custom" => {
            let v = random("");
            let c = Credential {
                name: "custom-scan".into(),
                env: "EXAMPLE_API_KEY".into(),
                hosts: vec!["api.example.com".into()],
                headers: vec!["X-Api-Key".into()],
                value: v.clone(),
                ..Default::default()
            };
            (c, vec![v])
        }
        _ => {
            let v = random(prefix);
            (preset(name, v.clone()), vec![v])
        }
    }
}

/// The hosts of `c` on a home network: the machine must list them for a
/// sandbox granted `c` to start there.
pub fn home_hosts(c: &Credential) -> Vec<String> {
    c.hosts
        .iter()
        .filter(|h| !dine::policy::withheld_hosts(std::slice::from_ref(h), &[]).is_empty())
        .cloned()
        .collect()
}

/// Puts the machine where `c` is reached: its home-network hosts among
/// the machine's LAN hosts, the network its database lives on among its
/// networks. Nothing when `c` needs neither.
pub async fn place_machine(d: &super::Dine, c: &Credential) {
    let hosts = home_hosts(c);
    let networks: Vec<dine_proto::MachineNetwork> =
        c.db.iter()
            .map(|db| dine_proto::MachineNetwork {
                name: db.network.clone(),
                kind: dine_proto::NetworkKind::Wireguard,
                cidrs: vec!["10.20.0.0/24".into()],
            })
            .collect();
    if hosts.is_empty() && networks.is_empty() {
        return;
    }
    let set = dine_proto::Request::MachineSettingsSet {
        settings: dine_proto::MachineSettings {
            lan_hosts: hosts,
            networks,
            ..Default::default()
        },
    };
    assert!(matches!(
        d.request(set).await,
        dine_proto::Response::MachineSettings { .. }
    ));
}

/// Searches a stream for needles, a chunk at a time, keeping the end of
/// each chunk so a needle split across two is found.
#[derive(Default)]
pub struct Scanner {
    tail: Vec<u8>,
    pub found: std::collections::BTreeSet<usize>,
}

impl Scanner {
    pub fn push(&mut self, chunk: &[u8], needles: &[String]) {
        let longest = needles.iter().map(String::len).max().unwrap_or(1);
        let mut buf = std::mem::take(&mut self.tail);
        buf.extend_from_slice(chunk);
        for (i, n) in needles.iter().enumerate() {
            if buf.windows(n.len()).any(|w| w == n.as_bytes()) {
                self.found.insert(i);
            }
        }
        let keep = buf.len().min(longest.saturating_sub(1));
        self.tail = buf[buf.len() - keep..].to_vec();
    }
}

/// The stand-in msb's own store of what its proxy swaps each placeholder
/// for (`vms/<name>/values`), outside every VM: holding the real values is
/// its job, so scans for leaks into a sandbox leave it out.
pub fn msb_store(p: &std::path::Path) -> bool {
    p.file_name().is_some_and(|n| n == "values")
        && p.parent()
            .and_then(|v| v.parent())
            .is_some_and(|v| v.ends_with("vms"))
}
