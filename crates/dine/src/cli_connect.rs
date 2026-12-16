//! `dine connect`: a service connected with an API token pasted on stdin
//! (`dine connect cloudflare`), and the owner's OAuth clients that
//! accounts connect through (Settings > Connectors in the app).

use clap::{Parser, Subcommand};
use dine::client::Client;
use dine::paths::Paths;
use dine_proto::{Request, Response};
use std::io::Read;

#[derive(Subcommand)]
pub enum ConnectCmd {
    /// The OAuth clients accounts connect through, several per provider.
    Client {
        #[command(subcommand)]
        cmd: ClientCmd,
    },
    /// API token services of your own (token-providers.json in the data
    /// directory): add, list or remove one.
    Provider {
        #[command(subcommand)]
        cmd: ProviderCmd,
    },
    /// Where dine's CloudFormation template for Connect AWS is hosted, in
    /// S3 (scripts/publish-aws-template.sh uploads it and runs this). The
    /// machine checks the hosted file is exactly dine's template.
    AwsTemplate { url: String },
    /// Connect an Azure account in one Microsoft sign-in, with no client
    /// secret: pick a subscription or resource group and a role, shown in
    /// full before it is given. --remove disconnects one.
    Azure(crate::cli_azure::ConnectArgs),
    /// The fleet's Entra app that Connect Azure goes through, set once.
    AzureApp {
        #[command(subcommand)]
        cmd: crate::cli_azure::AppCmd,
    },
    /// Connect a Google Cloud project with no key: one consent, after which
    /// dine reaches it through workload identity federation.
    Gcp(crate::cli_gcp_connect::GcpArgs),
    /// `dine connect PROVIDER [--label NAME] [--tag TAG ...] [--scope S]`:
    /// connects an API token service (cloudflare, or one the owner added in
    /// token-providers.json) with a token read from stdin (one line), never
    /// an argument.
    #[command(external_subcommand)]
    Token(Vec<String>),
}

/// `dine connect PROVIDER ...`, parsed once clap has taken the provider.
#[derive(Parser)]
#[command(name = "dine connect")]
struct TokenArgs {
    /// An API token service: cloudflare, or one the owner added (docs/connectors.md).
    provider: String,
    /// Your name for the connection, e.g. Deploys.
    #[arg(long)]
    label: Option<String>,
    /// A tag for it; repeat for several.
    #[arg(long = "tag")]
    tags: Vec<String>,
    /// The access the token was made with, for a service that has several
    /// (for example read or read_write). Default: the service's own.
    #[arg(long)]
    scope: Option<String>,
    /// ChatGPT (Codex) only: also let Codex use the apps and plugins
    /// connected to the ChatGPT account (Gmail, Drive and the like), every
    /// one of them, from every sandbox the connection is granted to. Without
    /// it the connection reaches only Codex's own paths on chatgpt.com.
    #[arg(long)]
    apps: bool,
}

// Parsed once per run: the size of one variant does not matter.
#[allow(clippy::large_enum_variant)]
#[derive(Subcommand)]
pub enum ProviderCmd {
    /// Add a service, or put a new definition in place of the one with its
    /// name. Its token is connected after with `dine connect ID`.
    Add {
        /// a-z, 0-9 and -, e.g. wiki. Not needed with --from.
        #[arg(required_unless_present = "from")]
        id: Option<String>,
        /// A whole definition, shaped as in docs/connectors.md: one service,
        /// or a file of them ({"token_providers": [...]}). - reads stdin.
        #[arg(long, conflicts_with_all = ["id", "hosts", "header", "format", "name", "env", "base_url", "lan", "docs", "api_description"])]
        from: Option<String>,
        /// Where the token may go; repeat for several.
        #[arg(long = "host", required_unless_present = "from")]
        hosts: Vec<String>,
        /// The one request header the token goes in.
        #[arg(long, default_value = "Authorization")]
        header: String,
        /// The header's value, with {token} where the token goes.
        #[arg(long, default_value = "Bearer {token}")]
        format: String,
        /// Default: the id, capitalised.
        #[arg(long)]
        name: Option<String>,
        /// The variable sandboxes get, holding a placeholder. Default: ID_TOKEN.
        #[arg(long)]
        env: Option<String>,
        /// What agents are told to call. Default: https:// and the first host.
        #[arg(long)]
        base_url: Option<String>,
        /// The hosts are on this machine's home network: reachable only by
        /// sandboxes granted the connection.
        #[arg(long)]
        lan: bool,
        #[arg(long)]
        docs: Option<String>,
        /// Where the service serves its OpenAPI description, on one of the hosts.
        #[arg(long)]
        api_description: Option<String>,
        /// Put it in place of the service of that name.
        #[arg(long)]
        replace: bool,
        /// Let a home-network service stop being one: every sandbox on the
        /// machine may then reach its hosts.
        #[arg(long)]
        force: bool,
    },
    /// The services this machine's owner added.
    Ls,
    /// Remove a service. Its connections stay until removed in the app.
    Rm {
        id: String,
        /// Needed for a home-network service: every sandbox on the machine
        /// may then reach its hosts.
        #[arg(long)]
        force: bool,
    },
}

#[derive(Subcommand)]
pub enum ClientCmd {
    /// Add an OAuth client, or set the one with this client ID again. The
    /// client secret is read from stdin (one line), never an argument.
    Add {
        /// e.g. google
        provider: String,
        /// Your name for it, e.g. Personal or Work. Only the first client
        /// may go without one: it is the default.
        #[arg(long)]
        label: Option<String>,
        #[arg(long)]
        client_id: String,
        /// The app's address ending in /connectors/callback, as registered
        /// with the client.
        #[arg(long)]
        redirect_uri: String,
    },
    /// List the OAuth clients and the accounts connected through each.
    Ls {
        /// Only this provider's.
        provider: Option<String>,
    },
    /// Remove an OAuth client no connection uses.
    Rm {
        provider: String,
        /// Its id, as `dine connect client ls` shows it.
        client: String,
    },
}

pub async fn run(paths: &Paths, cmd: ConnectCmd) -> anyhow::Result<()> {
    let cmd = match cmd {
        ConnectCmd::Client { cmd } => cmd,
        ConnectCmd::Token(args) => return token(paths, args).await,
        ConnectCmd::Gcp(a) => return crate::cli_gcp_connect::run(paths, a).await,
        ConnectCmd::Provider { cmd } => return provider(paths, cmd),
        ConnectCmd::Azure(a) => return crate::cli_azure::connect(paths, a).await,
        ConnectCmd::AzureApp { cmd } => return crate::cli_azure::app(paths, cmd).await,
        ConnectCmd::AwsTemplate { url } => {
            return match Client::connect(&paths.socket)
                .await?
                .request(&Request::AwsTemplateSet { url: url.clone() })
                .await?
            {
                Response::Ok => {
                    println!("Connect AWS now links to {url}");
                    Ok(())
                }
                Response::Error { message } => anyhow::bail!(message),
                other => anyhow::bail!("unexpected reply {other:?}"),
            };
        }
    };
    let req = match cmd {
        ClientCmd::Add {
            provider,
            label,
            client_id,
            redirect_uri,
        } => {
            let mut s = String::new();
            std::io::stdin().read_to_string(&mut s)?;
            let secret = s.trim().to_owned();
            if secret.is_empty() {
                anyhow::bail!("pipe the client secret to stdin, e.g. from a password manager");
            }
            Request::ConnectorClientSet {
                provider,
                client: None,
                label,
                client_id,
                client_secret: Some(secret),
                redirect_uri,
            }
        }
        ClientCmd::Ls { provider } => {
            let r = Client::connect(&paths.socket)
                .await?
                .request(&Request::ConnectorList)
                .await?;
            let providers = match r {
                Response::Connectors { providers, .. } => providers,
                Response::Error { message } => anyhow::bail!(message),
                other => anyhow::bail!("unexpected reply {other:?}"),
            };
            let rows: Vec<[String; 5]> = providers
                .iter()
                .filter(|p| provider.as_ref().is_none_or(|w| *w == p.provider.id))
                .flat_map(|p| {
                    p.clients.iter().map(|c| {
                        [
                            p.provider.id.clone(),
                            c.id.clone(),
                            c.label.clone(),
                            dine_proto::masked(&c.client_id),
                            match c.accounts.len() {
                                0 => "-".to_owned(),
                                _ => c.accounts.join(", "),
                            },
                        ]
                    })
                })
                .collect();
            if rows.is_empty() {
                println!(
                    "No OAuth clients: add one with dine connect client add PROVIDER --client-id ID --redirect-uri URI"
                );
                return Ok(());
            }
            table(&rows);
            return Ok(());
        }
        ClientCmd::Rm { provider, client } => Request::ConnectorClientRemove {
            provider,
            client: Some(client),
        },
    };
    match Client::connect(&paths.socket).await?.request(&req).await? {
        Response::Ok => Ok(()),
        Response::Error { message } => anyhow::bail!(message),
        other => anyhow::bail!("unexpected reply {other:?}"),
    }
}

/// Changes the machine's token-providers.json, which dined reads when it starts.
fn provider(paths: &Paths, cmd: ProviderCmd) -> anyhow::Result<()> {
    use dine::token_providers as tp;
    let restart = "restart dined to offer it: systemctl --user restart dined";
    match cmd {
        ProviderCmd::Ls => {
            let list = tp::list(&paths.data).map_err(anyhow::Error::msg)?;
            if list.is_empty() {
                println!(
                    "No services of your own: add one with dine connect provider add ID --host HOST"
                );
            }
            for p in list {
                let lan = if p.lan { "  (home network)" } else { "" };
                println!(
                    "{}  {}  {}  {}{lan}",
                    p.id,
                    p.name,
                    p.hosts.join(","),
                    p.header
                );
            }
        }
        ProviderCmd::Rm { id, force } => {
            let change = tp::Change {
                replace: false,
                force,
            };
            tp::remove(&paths.data, &id, change).map_err(anyhow::Error::msg)?;
            println!("Removed {id}; {restart}");
        }
        ProviderCmd::Add {
            id,
            from,
            hosts,
            header,
            format,
            name,
            env,
            base_url,
            lan,
            docs,
            api_description,
            replace,
            force,
        } => {
            let list = match from {
                Some(from) => from_file(&from)?,
                None => vec![
                    tp::Simple {
                        id: id.unwrap_or_default(),
                        name,
                        hosts,
                        header,
                        format,
                        env,
                        base_url,
                        lan,
                        docs,
                        api_description,
                    }
                    .provider(),
                ],
            };
            let ids: Vec<String> = list.iter().map(|p| p.id.clone()).collect();
            let change = tp::Change { replace, force };
            let replaced = tp::add(&paths.data, list, change).map_err(anyhow::Error::msg)?;
            for (id, r) in ids.iter().zip(replaced) {
                let done = if r { "Replaced" } else { "Added" };
                println!("{done} {id}; {restart}, then connect its token with dine connect {id}");
            }
        }
    }
    Ok(())
}

/// The services in `from` (- for stdin): one, or {"token_providers": [...]}.
fn from_file(from: &str) -> anyhow::Result<Vec<dine_proto::connectors::TokenProvider>> {
    let text = match from {
        "-" => {
            let mut s = String::new();
            std::io::stdin().read_to_string(&mut s)?;
            s
        }
        f => std::fs::read_to_string(f).map_err(|e| anyhow::anyhow!("{f}: {e}"))?,
    };
    let v: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| anyhow::anyhow!("{from}: {e}"))?;
    let list = match v.get("token_providers") {
        Some(l) => l.as_array().cloned().unwrap_or_default(),
        None => vec![v],
    };
    if list.is_empty() {
        anyhow::bail!("{from}: no service in it");
    }
    list.into_iter()
        .map(|e| serde_json::from_value(e).map_err(|e| anyhow::anyhow!("{from}: {e}")))
        .collect()
}

/// Connects an API token service with the token on stdin, then says what
/// the connection reaches: never the token.
async fn token(paths: &Paths, args: Vec<String>) -> anyhow::Result<()> {
    let a = TokenArgs::try_parse_from(std::iter::once("dine connect".to_owned()).chain(args))
        .unwrap_or_else(|e| e.exit());
    // A device-code OAuth provider (ChatGPT for Codex) is not a token
    // service: it signs in with a URL and a code, driven here.
    if dine_proto::connectors::provider(&a.provider).is_some_and(|p| p.device_code) {
        return device_code_connect(paths, a.apps).await;
    }
    if a.apps {
        anyhow::bail!("--apps is for `dine connect chatgpt` only");
    }
    // The services the machine's owner added, as dined reads them.
    for why in dine::token_providers::load(&paths.data) {
        eprintln!("dine: left out: {why}");
    }
    let Some(p) = dine_proto::connectors::token_provider(&a.provider) else {
        let known: Vec<&str> = dine_proto::connectors::token_providers()
            .iter()
            .map(|p| p.id.as_str())
            .collect();
        anyhow::bail!(
            "no API token service named {}: connect one of {}, or an OAuth client with dine connect client",
            a.provider,
            known.join(", ")
        );
    };
    let mut s = String::new();
    std::io::stdin().read_to_string(&mut s)?;
    let token = s.trim().to_owned();
    if token.is_empty() {
        anyhow::bail!(
            "pipe the {} token to stdin, e.g. from a password manager; it is never an argument",
            p.name
        );
    }
    let req = Request::TokenConnect {
        provider: p.id.clone(),
        scope: a.scope.unwrap_or_else(|| p.default_scope.clone()),
        token,
        label: a.label,
        tags: a.tags,
    };
    let c = match Client::connect(&paths.socket).await?.request(&req).await? {
        Response::Connected { credential } => credential,
        Response::Error { message } => anyhow::bail!(message),
        other => anyhow::bail!("unexpected reply {other:?}"),
    };
    let Some(conn) = &c.connection else {
        anyhow::bail!("the machine kept no connection");
    };
    println!("Connected {} ({})", conn.label, c.id);
    let list = |l: &[dine_proto::connectors::Reached]| match l {
        [] => "none it may list".to_owned(),
        l => l
            .iter()
            .map(|r| format!("{} ({})", r.name, r.id))
            .collect::<Vec<_>>()
            .join(", "),
    };
    if p.id == "cloudflare" {
        println!("Accounts: {}", list(&conn.accounts));
        println!("Zones: {}", list(&conn.zones));
    }
    match conn.expires {
        Some(t) => println!("Expires: {}", dine::connect::date(t)),
        None if p.id == "cloudflare" => println!("Expires: never (no end date)"),
        None => {}
    }
    if !c.tags.is_empty() {
        println!("Tags: {}", c.tags.join(", "));
    }
    Ok(())
}

/// Signs Codex in with a ChatGPT subscription through OpenAI's OAuth
/// device-code grant: dined shows a URL and a code, the owner approves in any
/// browser, and this polls dined until the connection is stored. No token
/// ever touches this process; dined keeps the refresh token on the host.
async fn device_code_connect(paths: &Paths, apps: bool) -> anyhow::Result<()> {
    let (state, interval) = match Client::connect(&paths.socket)
        .await?
        .request(&Request::ChatgptConnectBegin { apps })
        .await?
    {
        Response::ChatgptDeviceCode {
            state,
            verification_url,
            user_code,
            interval,
        } => {
            println!("To sign Codex in with your ChatGPT subscription:");
            match apps {
                true => println!(
                    "(This connection also reaches every app and plugin connected to your ChatGPT account, from every sandbox it is granted to.)"
                ),
                false => println!(
                    "(Codex only. Add --apps to also reach the apps and plugins connected to your ChatGPT account.)"
                ),
            }
            println!("  1. Open {verification_url} in a browser signed in to your account.");
            println!("  2. Enter this code: {user_code}");
            println!("Waiting for you to approve (up to 15 minutes)...");
            (state, interval.clamp(1, 60))
        }
        Response::Error { message } => anyhow::bail!(message),
        other => anyhow::bail!("unexpected reply {other:?}"),
    };
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(interval)).await;
        match Client::connect(&paths.socket)
            .await?
            .request(&Request::ChatgptConnectPoll {
                state: state.clone(),
            })
            .await?
        {
            Response::ChatgptPending => continue,
            Response::Connected { credential } => {
                let label = credential
                    .connection
                    .as_ref()
                    .map(|c| c.label.clone())
                    .unwrap_or_else(|| credential.id.clone());
                println!("Connected {label} ({})", credential.id);
                println!(
                    "Start Codex with it: dine new <project> --agent codex --cred {}",
                    credential.id
                );
                return Ok(());
            }
            Response::Error { message } => anyhow::bail!(message),
            other => anyhow::bail!("unexpected reply {other:?}"),
        }
    }
}

/// `rows` under a header, in columns as wide as their widest cell.
fn table(rows: &[[String; 5]]) {
    let head = ["PROVIDER", "ID", "LABEL", "CLIENT ID", "ACCOUNTS"].map(str::to_owned);
    let all: Vec<&[String; 5]> = std::iter::once(&head).chain(rows).collect();
    let width = |i: usize| all.iter().map(|r| r[i].chars().count()).max().unwrap_or(0);
    let w: Vec<usize> = (0..4).map(width).collect();
    for r in all {
        println!(
            "{:<a$}  {:<b$}  {:<c$}  {:<d$}  {}",
            r[0],
            r[1],
            r[2],
            r[3],
            r[4],
            a = w[0],
            b = w[1],
            c = w[2],
            d = w[3]
        );
    }
}
