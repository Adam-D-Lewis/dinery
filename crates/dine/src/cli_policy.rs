//! `dine cred`, `dine net`, `dine mount`, `dine unmount` and `dine set`:
//! change what a running sandbox may do, from outside it.

use clap::Subcommand;
use dine::paths::Paths;
use dine_proto::{Network, PolicyChange, Request, Response, SandboxState, WorkspaceId};
use std::io::{IsTerminal, Read};
use std::time::Duration;

#[derive(Subcommand)]
pub enum CredCmd {
    /// Store a token on this machine. Reads it from stdin; it never enters a sandbox.
    ///
    /// Presets set the variable, hosts and headers: github, anthropic,
    /// claude (a `claude setup-token` token), openai, and one for each
    /// agent preset that signs in with a key. A name like github-work uses
    /// the github preset.
    Add {
        name: String,
        #[arg(long)]
        preset: Option<String>,
        /// Variable the sandbox sees, holding a placeholder.
        #[arg(long)]
        env: Option<String>,
        /// Host the real value may be sent to. Repeat for more.
        #[arg(long = "host")]
        hosts: Vec<String>,
        /// Request header the real value may go in. Repeat for more. Without
        /// one, the preset's headers, else Authorization; never any header.
        #[arg(long = "header")]
        headers: Vec<String>,
        /// Keep the value already stored under NAME: change only where it goes.
        #[arg(long)]
        keep_value: bool,
    },
    /// Store the Google sign-in of the gws CLI (googleworkspace/cli) as an
    /// OAuth credential. Reads gws's saved credentials on this computer
    /// (credentials.enc with .encryption_key, or credentials.json) and sends
    /// them to dined, which keeps the refresh token and client secret and
    /// refreshes the access token itself. A sandbox gets only a placeholder
    /// for the access token in GOOGLE_WORKSPACE_CLI_TOKEN, which gws reads,
    /// and the token goes only to --host in the Authorization header.
    /// Nothing secret is printed. Sign gws in with read-only scopes (such as
    /// gmail.readonly) for agents that read untrusted email.
    ImportGws {
        /// gws's config directory, like ~/.config/gws.
        dir: std::path::PathBuf,
        #[arg(long, default_value = "google")]
        name: String,
        /// Host the access token may be sent to. Repeat for more. Default:
        /// gmail.googleapis.com and www.googleapis.com.
        #[arg(long = "host")]
        hosts: Vec<String>,
        /// Variable the sandbox sees, holding the placeholder.
        #[arg(long, default_value = "GOOGLE_WORKSPACE_CLI_TOKEN")]
        env: String,
    },
    /// Replace a stored token's value, as when it expires or is rotated.
    /// Reads the new value from stdin. Everything else stays: its variable,
    /// hosts, headers, name, tags, default and every sandbox's grant; those
    /// sandboxes send the new value from their next connection on, with no
    /// restart. Connected accounts sign in again in the app instead.
    Update {
        name: String,
    },
    /// List stored credentials (names, variables and hosts, never values).
    Ls,
    Rm {
        name: String,
    },
    /// Whether new agents get a credential when none are chosen (`dine new`
    /// without --cred, schedules, agents started from inside a sandbox).
    Default {
        name: String,
        #[arg(value_enum)]
        on: OnOff,
    },
    /// Sets a credential's tags (work, personal, finance: lowercase words of
    /// letters, digits, - and _), replacing the ones it had. No tags clears
    /// them. Kept with the credential on the control plane; the app filters
    /// by them and the command bar reads them.
    Tag {
        name: String,
        tags: Vec<String>,
    },
    /// Gives a credential a name of your own ("aws-personal"), shown
    /// instead of its id in the app and `dine cred ls`. Its id does not
    /// change. An empty name ("") goes back to its own words.
    Rename {
        name: String,
        new: String,
    },
    /// Give a sandbox a placeholder for a credential. Restarts it.
    /// --ask instead gives it nothing of the credential: its agents ask
    /// you to approve each use (dine mail send), and no restart is needed.
    Grant {
        workspace: WorkspaceId,
        name: String,
        /// Ask me before each use (email: Google with Gmail send access).
        #[arg(long)]
        ask: bool,
    },
    /// Take a credential away from a sandbox. Restarts it.
    Revoke {
        workspace: WorkspaceId,
        name: String,
    },
}

#[derive(Clone, Copy, clap::ValueEnum)]
pub enum OnOff {
    On,
    Off,
}

#[derive(Subcommand)]
pub enum NetCmd {
    /// Let the sandbox reach a host (a name, *.suffix, IP or CIDR).
    Allow {
        workspace: WorkspaceId,
        host: String,
    },
    /// Block a host.
    Deny {
        workspace: WorkspaceId,
        host: String,
    },
    /// Block everything except these hosts.
    Only {
        workspace: WorkspaceId,
        hosts: Vec<String>,
    },
    /// Back to the default: the public internet, no private networks.
    Reset { workspace: WorkspaceId },
    /// Show the sandbox's network rules.
    Show { workspace: WorkspaceId },
    /// The network your new agents get when `dine new` (or a schedule)
    /// chooses none. Without flags, shows it.
    Default {
        #[command(flatten)]
        net: NetArgs,
        /// Back to the public internet.
        #[arg(long, conflicts_with_all = ["net", "allow", "deny"])]
        reset: bool,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum NetPreset {
    /// The public internet, minus --deny hosts, plus --allow addresses on your network.
    Open,
    /// Only common dev hosts (package registries, GitHub, model APIs), plus --allow hosts.
    Dev,
    /// Only the --allow hosts.
    Only,
    /// No hosts at all.
    None,
}

/// Which hosts a new sandbox can reach. The hosts of its credentials are
/// always reachable.
#[derive(clap::Args, Default)]
pub struct NetArgs {
    /// open (the public internet), dev, only or none. Default: your
    /// default (`dine net default`), else open.
    #[arg(long, value_enum)]
    pub net: Option<NetPreset>,
    /// A host the sandbox may reach: a name, *.suffix, IP or CIDR (an
    /// address on your network, like 10.0.0.20). Repeat for more.
    #[arg(long = "allow", value_name = "HOST")]
    pub allow: Vec<String>,
    /// A host to block on the open internet. Repeat for more.
    #[arg(long = "deny", value_name = "HOST")]
    pub deny: Vec<String>,
}

impl NetArgs {
    /// The network the flags choose; `None` without any, for the default.
    /// dined checks the hosts.
    pub fn network(&self) -> anyhow::Result<Option<Network>> {
        let preset = match (self.net, self.allow.is_empty() && self.deny.is_empty()) {
            (None, true) => return Ok(None),
            (None, false) => NetPreset::Open,
            (Some(p), _) => p,
        };
        if preset != NetPreset::Open && !self.deny.is_empty() {
            anyhow::bail!(
                "--deny needs --net open: with a list of hosts, everything else is blocked already"
            );
        }
        if preset == NetPreset::None && !self.allow.is_empty() {
            anyhow::bail!("--net none takes no --allow hosts; use --net only");
        }
        let mut allow = match preset {
            NetPreset::Dev => dine::presets::dev_hosts(),
            _ => Vec::new(),
        };
        for h in &self.allow {
            if !allow.contains(h) {
                allow.push(h.clone());
            }
        }
        Ok(Some(Network {
            allowlist: preset != NetPreset::Open,
            allow,
            deny: self.deny.clone(),
        }))
    }
}

/// The network in one line, as `dine net show` and `dine net default` print it.
pub fn describe(n: &Network) -> String {
    match (n.allowlist, n.allow.is_empty(), n.deny.is_empty()) {
        (false, true, true) => "public internet; private networks blocked (the default)".into(),
        (true, true, _) => "no network: only the hosts of the agent's credentials".into(),
        (true, false, _) => format!(
            "only: {} (and the hosts of the agent's credentials)",
            n.allow.join(", ")
        ),
        _ => format!(
            "public internet{}{}",
            fmt_list(" plus ", &n.allow),
            fmt_list(", except ", &n.deny)
        ),
    }
}

#[derive(Subcommand)]
pub enum ProjectCmd {
    /// Clone a repository (https://...) or make an empty project, in a running sandbox.
    Add {
        workspace: WorkspaceId,
        source: String,
    },
    /// Delete a project's directory from a running sandbox.
    Rm {
        workspace: WorkspaceId,
        name: String,
    },
}

pub async fn project(paths: &Paths, cmd: ProjectCmd) -> anyhow::Result<()> {
    match cmd {
        ProjectCmd::Add { workspace, source } => {
            let source = if source.starts_with("https://") {
                dine_proto::ProjectSource::Git {
                    url: source,
                    branch: None,
                }
            } else {
                dine_proto::ProjectSource::Empty { name: source }
            };
            ok(request(paths, Request::AddProject { workspace, source }).await?)
        }
        ProjectCmd::Rm { workspace, name } => {
            ok(request(paths, Request::RemoveProject { workspace, name }).await?)
        }
    }
}

/// Google's OAuth token endpoint, where dined refreshes gws's sign-in.
const GOOGLE_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";

/// What a stored OAuth credential's scopes allow, in a sentence.
fn scope_note(scopes: &[String]) -> String {
    use dine_proto::agents::{read_only_scope, short_scope};
    let short: Vec<&str> = scopes.iter().map(|s| short_scope(s)).collect();
    let writes: Vec<&str> = scopes
        .iter()
        .filter(|s| !read_only_scope(s))
        .map(|s| short_scope(s))
        .collect();
    match (short.is_empty(), writes.is_empty()) {
        (true, _) => "Google did not say which scopes it has.".into(),
        (false, true) => format!("scopes: {} (read-only)", short.join(", ")),
        (false, false) => format!(
            "scopes: {}. {} can change or send things: an agent that reads untrusted email should get a read-only token (sign gws in with only gmail.readonly).",
            short.join(", "),
            writes.join(", ")
        ),
    }
}

pub async fn cred(paths: &Paths, cmd: CredCmd) -> anyhow::Result<()> {
    match cmd {
        add @ CredCmd::Add { .. } => {
            let req = add_request(add, |name, env| {
                read_secret(&format!(
                    "Paste the value for {name} ({env}), then press Enter: "
                ))
            })?;
            let Request::CredAdd {
                name, env, hosts, ..
            } = &req
            else {
                unreachable!()
            };
            let said = format!(
                "stored {name}: sandboxes see ${env} as a placeholder; the real value goes only to {}",
                hosts.join(", ")
            );
            ok(request(paths, req).await?)?;
            println!("{said}");
        }
        CredCmd::ImportGws {
            dir,
            name,
            hosts,
            env,
        } => {
            let u = dine::gws_import::read_gws(&dir)?;
            let hosts = match hosts.is_empty() {
                true => dine_proto::agents::GOOGLE_API_HOSTS
                    .iter()
                    .map(|h| h.to_string())
                    .collect(),
                false => hosts,
            };
            ok(request(
                paths,
                Request::CredAddOauth {
                    name: name.clone(),
                    env: env.clone(),
                    hosts: hosts.clone(),
                    client_id: u.client_id,
                    client_secret: u.client_secret,
                    refresh_token: u.refresh_token,
                    token_url: GOOGLE_TOKEN_URL.into(),
                },
            )
            .await?)?;
            let scopes = match request(paths, Request::CredList).await? {
                Response::Credentials { credentials } => credentials
                    .into_iter()
                    .find(|c| c.name == name)
                    .and_then(|c| c.oauth)
                    .map(|o| o.scopes)
                    .unwrap_or_default(),
                _ => Vec::new(),
            };
            println!(
                "stored {name}: dine refreshes its access token on this machine; sandboxes see ${env} as a placeholder that becomes the token only in the Authorization header to {}",
                hosts.join(", ")
            );
            println!("{}", scope_note(&scopes));
        }
        CredCmd::Ls => match request(paths, Request::CredList).await? {
            Response::Credentials { credentials } if credentials.is_empty() => {
                println!("No credentials. Add one with: dine cred add github")
            }
            Response::Credentials { credentials } => {
                // The id last and dim: commands take it, people read the account.
                let dim = |s: &str| match std::io::IsTerminal::is_terminal(&std::io::stdout()) {
                    true => format!("\x1b[2m{s}\x1b[0m"),
                    false => s.to_owned(),
                };
                println!(
                    "{:<40} {:<20} {:<26} {:<8} {:<40} {}",
                    "CREDENTIAL",
                    "TAGS",
                    "VARIABLE",
                    "DEFAULT",
                    "HOSTS",
                    dim("ID")
                );
                for c in credentials {
                    let default = if c.grant_by_default { "on" } else { "off" };
                    let tags = match c.tags.is_empty() {
                        true => "-".to_owned(),
                        false => c.tags.join(","),
                    };
                    println!(
                        "{:<40} {:<20} {:<26} {:<8} {:<40} {}",
                        dine::identity::label(&c),
                        tags,
                        c.env,
                        default,
                        c.hosts.join(","),
                        dim(&c.name)
                    );
                }
            }
            other => ok(other)?,
        },
        CredCmd::Update { name } => {
            let value = read_secret(&format!(
                "Paste the new value for {name}, then press Enter: "
            ))?;
            ok(request(
                paths,
                Request::CredSetValue {
                    name: name.clone(),
                    value: dine_proto::control::Secret(value),
                },
            )
            .await?)?;
            println!(
                "replaced the value of {name}; sandboxes holding it send the new one from now on"
            );
        }
        CredCmd::Rm { name } => ok(request(paths, Request::CredRemove { name }).await?)?,
        CredCmd::Default { name, on } => {
            let on = matches!(on, OnOff::On);
            ok(request(
                paths,
                Request::CredDefault {
                    name: name.clone(),
                    on,
                },
            )
            .await?)?;
            println!(
                "new agents {} {name} unless their credentials are chosen",
                if on { "get" } else { "do not get" }
            );
        }
        CredCmd::Tag { name, tags } => {
            ok(request(
                paths,
                Request::CredTags {
                    name: name.clone(),
                    tags,
                },
            )
            .await?)?;
            println!("tagged {name}; dine cred ls shows its tags");
        }
        CredCmd::Rename { name, new } => {
            let label = Some(new).filter(|l| !l.trim().is_empty());
            let said = match &label {
                Some(l) => format!("{name} is now shown as {}", l.trim()),
                None => format!("{name} is shown by its own words again"),
            };
            ok(request(
                paths,
                Request::CredRename {
                    name: name.clone(),
                    label,
                },
            )
            .await?)?;
            println!("{said}");
        }
        CredCmd::Grant {
            workspace,
            name,
            ask: false,
        } => change(paths, workspace, PolicyChange::Grant { credential: name }).await?,
        CredCmd::Grant {
            workspace,
            name,
            ask: true,
        } => {
            change(
                paths,
                workspace,
                PolicyChange::GrantAsk { credential: name },
            )
            .await?
        }
        CredCmd::Revoke { workspace, name } => {
            change(paths, workspace, PolicyChange::Revoke { credential: name }).await?
        }
    }
    Ok(())
}

pub async fn net(paths: &Paths, cmd: NetCmd) -> anyhow::Result<()> {
    match cmd {
        NetCmd::Allow { workspace, host } => {
            change(paths, workspace, PolicyChange::NetAllow { host }).await
        }
        NetCmd::Deny { workspace, host } => {
            change(paths, workspace, PolicyChange::NetDeny { host }).await
        }
        NetCmd::Only { workspace, hosts } => {
            change(paths, workspace, PolicyChange::NetOnly { hosts }).await
        }
        NetCmd::Reset { workspace } => change(paths, workspace, PolicyChange::NetReset).await,
        NetCmd::Show { workspace } => {
            let w = workspace_info(paths, &workspace).await?;
            println!("{}", describe(&w.policy.network));
            Ok(())
        }
        NetCmd::Default { net, reset } => {
            let network = net.network()?;
            // A change answers with the profile it made.
            let req = match network.is_some() || reset {
                true => Request::NetDefaultSet { network },
                false => Request::ProfileGet,
            };
            match request(paths, req).await? {
                Response::Profile { profile, .. } => {
                    println!("{}", describe(&profile.network_for(None)))
                }
                other => ok(other)?,
            }
            Ok(())
        }
    }
}

fn fmt_list(prefix: &str, v: &[String]) -> String {
    if v.is_empty() {
        String::new()
    } else {
        format!("{prefix}{}", v.join(", "))
    }
}

/// Parses sizes like 512M, 2G or 2048.
pub fn parse_mib(s: &str) -> anyhow::Result<u32> {
    let s = s.trim().to_ascii_uppercase();
    let (n, mult) = match s.strip_suffix('G') {
        Some(n) => (n, 1024),
        None => (s.strip_suffix('M').unwrap_or(&s), 1),
    };
    Ok(n.parse::<u32>()
        .map_err(|_| anyhow::anyhow!("{s} is not a size like 512M or 2G"))?
        * mult)
}

async fn request(paths: &Paths, req: Request) -> anyhow::Result<Response> {
    dine::device_key::send(paths, &req).await
}

fn ok(r: Response) -> anyhow::Result<()> {
    match r {
        Response::Ok => Ok(()),
        Response::Error { message } => anyhow::bail!(message),
        other => anyhow::bail!("unexpected reply {other:?}"),
    }
}

async fn workspace_info(
    paths: &Paths,
    id: &WorkspaceId,
) -> anyhow::Result<dine_proto::WorkspaceInfo> {
    match request(paths, Request::List).await? {
        Response::Workspaces { workspaces, .. } => workspaces
            .into_iter()
            .find(|w| &w.id == id)
            .ok_or_else(|| anyhow::anyhow!("no workspace {id}")),
        other => anyhow::bail!("unexpected reply {other:?}"),
    }
}

/// Sends a policy change, then follows the restart until the agents run again.
pub async fn change(
    paths: &Paths,
    workspace: WorkspaceId,
    change: PolicyChange,
) -> anyhow::Result<()> {
    let before = workspace_info(paths, &workspace).await?;
    let asks = matches!(change, PolicyChange::GrantAsk { .. });
    ok(request(
        paths,
        Request::UpdatePolicy {
            workspace: workspace.clone(),
            change,
        },
    )
    .await?)?;
    let after = workspace_info(paths, &workspace).await?;
    if after.policy == before.policy {
        println!("nothing to change");
        return Ok(());
    }
    // Only what is granted with approval changed: nothing in the VM did.
    let in_vm = |p: &dine_proto::Policy| dine_proto::Policy {
        ask: Vec::new(),
        ..p.clone()
    };
    if in_vm(&after.policy) == in_vm(&before.policy) {
        match asks {
            true => println!("done; its agents ask you before each use, and it keeps running"),
            false => println!("done; it keeps running"),
        }
        return Ok(());
    }
    if before.state == SandboxState::Stopped {
        println!("saved; {workspace} picks it up when it starts");
        return Ok(());
    }
    follow_restart(paths, &workspace).await
}

/// Waits for a restart dined has begun until the agents run again,
/// printing each step.
pub async fn follow_restart(paths: &Paths, workspace: &WorkspaceId) -> anyhow::Result<()> {
    let (mut last, mut restarted) = (None, false);
    loop {
        let w = workspace_info(paths, workspace).await?;
        match w.state {
            SandboxState::Restarting => restarted = true,
            SandboxState::Running if restarted => {
                println!("{workspace} restarted with the change; agents resumed");
                return Ok(());
            }
            SandboxState::Failed => anyhow::bail!(
                "{workspace} failed to restart: {}",
                w.detail.unwrap_or_default()
            ),
            _ => {}
        }
        if w.detail != last {
            if let Some(d) = &w.detail {
                eprintln!("  {d}");
            }
            last = w.detail;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The request `dine cred add` sends: a preset (named, or the first part of
/// NAME) fills what the flags leave out. `read`, given the name and
/// variable, gives the value, unless --keep-value keeps the stored one.
fn add_request(
    add: CredCmd,
    read: impl FnOnce(&str, &str) -> anyhow::Result<String>,
) -> anyhow::Result<Request> {
    let CredCmd::Add {
        name,
        preset,
        env,
        hosts,
        headers,
        keep_value,
    } = add
    else {
        anyhow::bail!("not cred add")
    };
    let preset_name = preset.unwrap_or_else(|| name.split('-').next().unwrap_or("").to_owned());
    let p = dine::presets::credential(&preset_name);
    let env = env.or(p.map(|p| p.env.to_string())).ok_or_else(|| {
        let names: Vec<&str> = dine::presets::CREDENTIALS.iter().map(|c| c.name).collect();
        anyhow::anyhow!(
            "name a variable with --env, or use --preset {}",
            names.join("|")
        )
    })?;
    let from_preset = |f: fn(&dine::presets::CredentialPreset) -> &'static [&'static str]| {
        p.map(|p| f(p).iter().map(|s| s.to_string()).collect())
            .unwrap_or_default()
    };
    let hosts = if hosts.is_empty() {
        from_preset(|p| p.hosts)
    } else {
        hosts
    };
    let headers = if headers.is_empty() {
        from_preset(|p| p.headers)
    } else {
        headers
    };
    let value = if keep_value {
        None
    } else {
        Some(read(&name, &env)?)
    };
    Ok(Request::CredAdd {
        name,
        env,
        hosts,
        value,
        headers,
    })
}

/// Reads one line from stdin without echoing it when stdin is a terminal.
pub fn read_secret(prompt: &str) -> anyhow::Result<String> {
    let stdin = std::io::stdin();
    let mut value = String::new();
    if stdin.is_terminal() {
        eprint!("{prompt}");
        let orig = rustix::termios::tcgetattr(&stdin)?;
        let mut quiet = orig.clone();
        quiet.local_modes.remove(rustix::termios::LocalModes::ECHO);
        rustix::termios::tcsetattr(&stdin, rustix::termios::OptionalActions::Now, &quiet)?;
        let read = stdin.read_line(&mut value);
        rustix::termios::tcsetattr(&stdin, rustix::termios::OptionalActions::Now, &orig)?;
        eprintln!();
        read?;
    } else {
        stdin.lock().take(64 * 1024).read_to_string(&mut value)?;
    }
    Ok(value.trim().to_owned())
}

/// Whether a new sandbox's agents may start agents with `dine` inside it.
/// Off unless asked for.
#[derive(clap::Args, Debug, Default)]
pub struct DelegateArgs {
    /// Allow the sandbox's agents to start other agents, each in a new
    /// sandbox, with `dine new` inside it (off by default).
    #[arg(long)]
    pub allow_delegate: bool,
    /// Also allow those agents to start their own (implies --allow-delegate).
    #[arg(long)]
    pub allow_grandchildren: bool,
}

/// `--bare`: none of the owner's agent profile (see docs/bare.md).
#[derive(clap::Args, Debug, Clone, Default)]
pub struct BareArgs {
    /// Start a bare agent: none of your agent profile (instructions,
    /// skills, memory, plugins, MCP servers, git identity), no credentials
    /// or network unless chosen, no delegation, its output untrusted.
    #[arg(long)]
    pub bare: bool,
    /// Let a bare agent send you notifications with `dine notify`.
    #[arg(long, requires = "bare")]
    pub bare_notify: bool,
}

impl BareArgs {
    /// What `Request::New` takes.
    pub fn bare(&self) -> Option<dine_proto::bare::Bare> {
        self.bare.then_some(dine_proto::bare::Bare {
            notify: self.bare_notify,
        })
    }
}

impl DelegateArgs {
    /// The level `Request::New` takes: 0 none, 1 children, 2 grandchildren.
    pub fn level(&self) -> u8 {
        match (self.allow_delegate, self.allow_grandchildren) {
            (_, true) => 2,
            (true, false) => 1,
            (false, false) => 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Cli {
        #[command(subcommand)]
        cmd: CredCmd,
    }

    /// `dine cred add` sends what the app's form sends for the same
    /// credential: both read the same cases.
    #[test]
    fn cred_add_sends_what_the_app_sends() {
        let cases: serde_json::Value =
            serde_json::from_str(include_str!("../../../web/src/cred-add-cases.json")).unwrap();
        for case in cases["requests"].as_array().unwrap() {
            let args: Vec<&str> = case["cli"]
                .as_array()
                .unwrap()
                .iter()
                .map(|a| a.as_str().unwrap())
                .collect();
            let cli = Cli::try_parse_from(["cred", "add"].iter().chain(&args)).unwrap();
            let value = case["form"]["value"].as_str().unwrap();
            let req = add_request(cli.cmd, |_, _| Ok(value.to_owned())).unwrap();
            assert_eq!(
                serde_json::to_value(&req).unwrap(),
                case["request"],
                "dine cred add {args:?}"
            );
        }
    }

    #[derive(Parser)]
    struct NetCli {
        #[command(flatten)]
        net: NetArgs,
    }

    fn net_cases() -> serde_json::Value {
        serde_json::from_str(include_str!("../../../web/src/net-cases.json")).unwrap()
    }

    fn parse_net(args: &[serde_json::Value]) -> anyhow::Result<Option<dine_proto::Network>> {
        let args = args.iter().map(|a| a.as_str().unwrap());
        NetCli::try_parse_from(std::iter::once("new").chain(args))?
            .net
            .network()
    }

    /// `dine new --net ...` sends the network the app's Network section
    /// sends for the same choice: both read the same cases.
    #[test]
    fn net_flags_send_what_the_app_sends() {
        let dev: Vec<serde_json::Value> = dine::presets::dev_hosts()
            .into_iter()
            .map(serde_json::Value::String)
            .collect();
        for case in net_cases()["requests"].as_array().unwrap() {
            let mut want = case["network"].clone();
            let allow: Vec<serde_json::Value> = want["allow"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|h| {
                    if h == "@dev" {
                        dev.clone()
                    } else {
                        vec![h.clone()]
                    }
                })
                .collect();
            want["allow"] = allow.into();
            let got = parse_net(case["cli"].as_array().unwrap()).unwrap();
            assert_eq!(serde_json::to_value(&got).unwrap(), want, "{}", case["cli"]);
        }
    }

    #[test]
    fn net_flags_the_app_cannot_express_are_refused() {
        for case in net_cases()["refused"].as_array().unwrap() {
            assert!(
                parse_net(case["cli"].as_array().unwrap()).is_err(),
                "{}",
                case["cli"]
            );
        }
    }

    #[test]
    fn without_net_flags_the_default_network_is_used() {
        assert_eq!(parse_net(&[]).unwrap(), None);
    }
}
