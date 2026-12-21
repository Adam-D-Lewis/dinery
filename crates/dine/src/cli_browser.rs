//! `dine browser profile`: the Chrome profiles an agent's Chrome can start
//! on, signed in to their sites (Settings > Browser profiles in the app).

use clap::Subcommand;
use data_encoding::BASE64;
use dine::chrome_profile::Archive;
use dine::paths::Paths;
use dine_proto::browser::{ChromeProfile, ProfileUse};
use dine_proto::{Request, Response};
use std::path::PathBuf;

#[derive(Subcommand)]
pub enum BrowserCmd {
    /// Chrome profiles: your sign-ins, for agents' Chrome.
    Profile {
        #[command(subcommand)]
        cmd: ProfileCmd,
    },
}

#[derive(Subcommand)]
pub enum ProfileCmd {
    /// List your Chrome profiles, the sites each is signed in to, and when
    /// an agent last used it.
    Ls,
    /// Make a Chrome profile. Opens Chrome in a sandbox of its own: sign in
    /// to sites from the app (Settings > Browser profiles), then press Enter
    /// here to keep it. With --from, takes a Chrome profile folder instead.
    New {
        name: String,
        /// A Chrome profile folder (the one holding Default, or Default
        /// itself): its cookies and local storage are taken.
        #[arg(long)]
        from: Option<PathBuf>,
    },
    /// Open a Chrome profile in a sandbox of its own to sign in to more
    /// sites, then press Enter here to keep it.
    Update { name: String },
    /// Rename a profile, or turn read-only on or off: a read-only profile
    /// keeps nothing an agent's Chrome changes.
    Set {
        name: String,
        #[arg(long)]
        rename: Option<String>,
        /// on or off.
        #[arg(long)]
        read_only: Option<String>,
    },
    /// Delete a Chrome profile. No agent's Chrome starts on it again.
    Rm { name: String },
}

async fn ask(paths: &Paths, req: &Request) -> anyhow::Result<Response> {
    match dine::device_key::send(paths, req).await? {
        Response::Error { message } => anyhow::bail!(message),
        r => Ok(r),
    }
}

pub async fn run(paths: &Paths, cmd: BrowserCmd) -> anyhow::Result<()> {
    let BrowserCmd::Profile { cmd } = cmd;
    match cmd {
        ProfileCmd::Ls => {
            let Response::ChromeProfiles { profiles, uses } =
                ask(paths, &Request::ChromeProfileList).await?
            else {
                anyhow::bail!("unexpected reply");
            };
            if profiles.is_empty() {
                println!("No Chrome profiles: make one with dine browser profile new NAME");
                return Ok(());
            }
            table(&profiles, &uses);
        }
        ProfileCmd::New {
            name,
            from: Some(dir),
        } => {
            let archive = Archive::from_dir(&dir)?;
            let r = ask(
                paths,
                &Request::ChromeProfileImport {
                    name,
                    archive: BASE64.encode(&archive.to_tar()),
                },
            )
            .await?;
            print_saved(r)?;
        }
        ProfileCmd::New { name, from: None } => sign_in(paths, name, false).await?,
        ProfileCmd::Update { name } => sign_in(paths, name, true).await?,
        ProfileCmd::Set {
            name,
            rename,
            read_only,
        } => {
            let read_only = match read_only.as_deref() {
                None => None,
                Some("on") => Some(true),
                Some("off") => Some(false),
                Some(o) => anyhow::bail!("--read-only takes on or off, not {o}"),
            };
            ask(
                paths,
                &Request::ChromeProfileSet {
                    profile: name,
                    rename,
                    read_only,
                },
            )
            .await?;
        }
        ProfileCmd::Rm { name } => {
            ask(paths, &Request::ChromeProfileRemove { profile: name }).await?;
        }
    }
    Ok(())
}

/// Opens a sign-in, waits for Enter, and keeps it; Ctrl-C or end of input
/// removes it, keeping nothing.
async fn sign_in(paths: &Paths, name: String, update: bool) -> anyhow::Result<()> {
    let Response::Created { agent, .. } = ask(
        paths,
        &Request::ChromeProfileSignIn {
            name: name.clone(),
            update,
        },
    )
    .await?
    else {
        anyhow::bail!("unexpected reply");
    };
    let ws = agent.workspace.clone();
    eprintln!(
        "Chrome for {name} is starting in sandbox {ws}. In the app, open Settings > Browser profiles \
         and sign in to your sites there. Press Enter here to keep them, or Ctrl-C to cancel."
    );
    let enter = tokio::task::spawn_blocking(|| {
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).map(|n| n > 0)
    });
    let keep = tokio::select! {
        r = enter => r.unwrap_or(Ok(false)).unwrap_or(false),
        _ = tokio::signal::ctrl_c() => false,
    };
    if !keep {
        ask(
            paths,
            &Request::Remove {
                workspace: ws,
                force: true,
            },
        )
        .await?;
        anyhow::bail!("cancelled: nothing kept");
    }
    print_saved(ask(paths, &Request::ChromeProfileSave { workspace: ws }).await?)
}

fn print_saved(r: Response) -> anyhow::Result<()> {
    let Response::ChromeProfileSaved { profile } = r else {
        anyhow::bail!("unexpected reply {r:?}");
    };
    println!("{}: signed in to {}", profile.name, sites(&profile));
    if profile.locked_cookies > 0 {
        println!(
            "{} of its {} cookies are sealed by the keychain of the computer they came from; \
             no sandbox can use them. Sign in to those sites with dine browser profile update {}.",
            profile.locked_cookies, profile.cookies, profile.name
        );
    }
    Ok(())
}

fn sites(p: &ChromeProfile) -> String {
    match p.sites.len() {
        0 => "no sites".into(),
        _ => p.sites.join(", "),
    }
}

/// When `ms` was, as a UTC date and time.
fn when(ms: u64) -> String {
    jiff::Timestamp::from_millisecond(ms as i64)
        .map(|t| t.strftime("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_else(|_| "-".into())
}

fn table(profiles: &[ChromeProfile], uses: &[ProfileUse]) {
    let head = ["NAME", "MODE", "LAST USED", "SITES"].map(str::to_owned);
    let rows: Vec<[String; 4]> = profiles
        .iter()
        .map(|p| {
            let last = uses.iter().find(|u| u.profile == p.id).map_or_else(
                || "never".into(),
                |u| format!("{} by {}", when(u.started_ms), u.agent),
            );
            [
                p.name.clone(),
                match p.read_only {
                    true => "read-only".into(),
                    false => "saves changes".into(),
                },
                last,
                sites(p),
            ]
        })
        .collect();
    let all: Vec<&[String; 4]> = std::iter::once(&head).chain(&rows).collect();
    let width = |i: usize| all.iter().map(|r| r[i].chars().count()).max().unwrap_or(0);
    let (a, b, c) = (width(0), width(1), width(2));
    for r in all {
        println!("{:<a$}  {:<b$}  {:<c$}  {}", r[0], r[1], r[2], r[3]);
    }
}
