//! `dine connect`: a service connected with an API token pasted on stdin
//! (`dine connect cloudflare`), and the owner's OAuth clients that
//! accounts connect through (Settings > Connectors in the app).

use clap::{Parser, Subcommand};
use dine::client::Client;
use dine::paths::Paths;
use dine_proto::github_access::{Access, Ask};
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
    /// GitHub App connections (connect one in the app: Settings,
    /// Connectors, GitHub).
    Github {
        #[command(subcommand)]
        cmd: GithubCmd,
    },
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
}

fn parse_repo(s: &str) -> Result<String, String> {
    dine_proto::github_access::repo(s)
}

/// What a new agent may do on GitHub.
#[derive(clap::Args)]
pub struct GithubArgs {
    /// Give it GitHub, through the fleet's GitHub App, in the repositories
    /// it starts on: full, read, or a list like contents=write,issues=read
    /// (contents, pull_requests, issues, actions, checks, workflows).
    /// Without it, a GitHub App connection it gets by default or by --cred
    /// reaches those repositories, with all the connection may do.
    #[arg(long, value_name = "ACCESS", conflicts_with = "no_creds")]
    github: Option<Access>,
    /// Another repository it may use as well; repeat for more.
    #[arg(long, value_name = "OWNER/NAME", value_parser = parse_repo, conflicts_with = "no_creds")]
    github_repo: Vec<String>,
    /// Every repository its GitHub connection reaches, not only its own.
    #[arg(long, conflicts_with_all = ["no_creds", "github_repo"])]
    github_all_repos: bool,
}

impl GithubArgs {
    /// None when nothing was asked.
    pub fn ask(&self) -> Option<Ask> {
        let asked = self.github.is_some() || !self.github_repo.is_empty() || self.github_all_repos;
        asked.then(|| Ask {
            access: self.github.clone().unwrap_or_default(),
            repos: self.github_repo.clone(),
            all_repos: self.github_all_repos,
        })
    }
}

/// `ask`, checked with dined. One from before it would start the agent with
/// all of the connection and not say so: refused here instead.
pub async fn github_ask(paths: &Paths, ask: Option<Ask>) -> anyhow::Result<Option<Ask>> {
    let Some(ask) = ask else {
        return Ok(None);
    };
    let list = Client::connect(&paths.socket)
        .await?
        .request(&Request::CredList)
        .await?;
    if let Response::Credentials { credentials } = list
        && credentials
            .iter()
            .filter_map(|c| c.connection.as_ref())
            .any(|c| c.provider == "github" && c.github.is_none())
    {
        anyhow::bail!(
            "that machine's dine is too old to limit an agent's GitHub access: update it (dine update), then run this again"
        );
    }
    Ok(Some(ask))
}

#[derive(Subcommand)]
pub enum GithubCmd {
    /// Set what a GitHub App connection's tokens reach. Each run sets every
    /// limit: no --repo means every repository the app is installed on, no
    /// --workflows means workflow files cannot change, no --access means
    /// full access otherwise. A new agent gets the part of the connection
    /// that reaches its own repositories, by itself (dine new --github).
    Limit {
        /// The connection's id, as dine cred ls shows it.
        credential: String,
        /// Only this repository (NAME or OWNER/NAME); repeat for several.
        #[arg(long = "repo")]
        repositories: Vec<String>,
        /// Let its tokens change workflow files. A workflow an agent pushes
        /// then runs on GitHub with the repository's Actions secrets.
        #[arg(long)]
        workflows: bool,
        /// How much its tokens may do: full, read, or a list like
        /// contents=write,issues=read (contents, pull_requests, issues,
        /// actions, checks, workflows).
        #[arg(long, default_value = "full", hide_default_value = true)]
        access: Access,
        /// Keep the connection as it is and make a second one, named this,
        /// with these limits: grant it only to sandboxes that need them.
        #[arg(long = "as")]
        copy: Option<String>,
    },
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
        ConnectCmd::Github { cmd } => return github(paths, cmd).await,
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

/// `dine connect github limit`: sets a connection's limits, then says what
/// its tokens reach.
async fn github(paths: &Paths, cmd: GithubCmd) -> anyhow::Result<()> {
    let GithubCmd::Limit {
        credential,
        repositories,
        workflows,
        access,
        copy,
    } = cmd;
    let less = !access.is_full();
    let req = Request::GithubLimits {
        credential,
        repositories,
        workflows,
        access,
        copy,
    };
    let c = match Client::connect(&paths.socket).await?.request(&req).await? {
        Response::Connected { credential } => credential,
        Response::Error { message } => anyhow::bail!(message),
        other => anyhow::bail!("unexpected reply {other:?}"),
    };
    let Some(conn) = &c.connection else {
        anyhow::bail!("the machine kept no connection");
    };
    println!("{} ({})", conn.label, c.id);
    println!("{}", conn.access);
    // A control plane from before --access knows only the other limits.
    if less && conn.github.is_none() {
        anyhow::bail!(
            "the control plane is too old for --access: this connection has full access. Update it (dine update), then run this again"
        );
    }
    Ok(())
}

/// Connects an API token service with the token on stdin, then says what
/// the connection reaches: never the token.
async fn token(paths: &Paths, args: Vec<String>) -> anyhow::Result<()> {
    let a = TokenArgs::try_parse_from(std::iter::once("dine connect".to_owned()).chain(args))
        .unwrap_or_else(|e| e.exit());
    // ChatGPT (Codex) is not a token service: it signs in through OpenAI's
    // token sharing, driven here.
    if dine_proto::connectors::provider(&a.provider).is_some_and(|p| p.token_sharing) {
        return chatgpt_connect(paths).await;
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

/// Signs Codex in with a ChatGPT plan through OpenAI's Sign in with
/// ChatGPT token sharing: dined makes the sign-in and keeps its PKCE
/// verifier; the person approves in any browser, which OpenAI then sends to
/// a 127.0.0.1 address, and pastes that address here for dined to finish.
/// No token ever touches this process.
async fn chatgpt_connect(paths: &Paths) -> anyhow::Result<()> {
    let url = match Client::connect(&paths.socket)
        .await?
        .request(&Request::ChatgptConnectBegin { reconnect: None })
        .await?
    {
        Response::ConnectStart { url } => url,
        Response::Error { message } => anyhow::bail!(message),
        other => anyhow::bail!("unexpected reply {other:?}"),
    };
    println!("To run Codex on your ChatGPT plan (OpenAI's Sign in with ChatGPT, a preview):");
    println!("  1. Open this page in a browser signed in to your ChatGPT account, and approve:");
    println!("     {url}");
    println!(
        "  2. The browser then goes to an address starting with http://127.0.0.1:1455/auth/callback,"
    );
    println!("     which may show an error page. Copy that whole address from the address bar.");
    print!("  3. Paste it here: ");
    use std::io::Write;
    std::io::stdout().flush()?;
    let mut pasted = String::new();
    tokio::io::AsyncBufReadExt::read_line(
        &mut tokio::io::BufReader::new(tokio::io::stdin()),
        &mut pasted,
    )
    .await?;
    let credential = match Client::connect(&paths.socket)
        .await?
        .request(&Request::ChatgptConnectFinish {
            callback: pasted.trim().to_owned(),
        })
        .await?
    {
        Response::Connected { credential } => credential,
        Response::Error { message } => anyhow::bail!(message),
        other => anyhow::bail!("unexpected reply {other:?}"),
    };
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
    Ok(())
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
