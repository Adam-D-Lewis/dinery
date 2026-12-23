//! `dine schedule`: an agent that starts on its own, once or on a cron, in
//! a new sandbox each run. See docs/schedules.md.

use clap::Subcommand;
use dine::client::Client;
use dine::paths::Paths;
use dine::schedule_time::{local_to_unix, local_zone, unix_to_local, zone_ok};
use dine_proto::schedule::{DEFAULT_IDLE_WAIT_SECS, Keep, Run, Schedule, Size, Target, When};
use dine_proto::{Harness, Request, Response};
use std::collections::BTreeMap;

#[derive(Subcommand)]
pub enum ScheduleCmd {
    /// Schedule an agent: each run boots a new sandbox of the --repo
    /// repositories, like `dine new`, and starts the agent there with PROMPT.
    Add(Box<AddArgs>),
    /// List the fleet's schedules with their next time and last result.
    Ls,
    /// Delete a schedule.
    Rm {
        id: String,
    },
    /// Stop a schedule from firing until it is resumed.
    Pause {
        id: String,
    },
    Resume {
        id: String,
    },
    /// Run it once now, besides its times.
    RunNow {
        id: String,
    },
}

#[derive(clap::Args)]
pub struct AddArgs {
    /// What the agent should do. With --custom, optional: the custom agent's own prompt.
    #[arg(required_unless_present = "custom")]
    prompt: Option<String>,
    /// Start a custom agent (`dine agents ls`) with exactly its settings;
    /// then only the prompt, times, name and --keep are the schedule's.
    #[arg(long, conflicts_with_all = ["agent", "repo", "credentials", "no_creds", "cpus", "memory", "machine", "github", "github_repo", "github_all_repos"])]
    custom: Option<String>,
    /// Once, at a local time like "2026-11-24 09:00".
    #[arg(long, conflicts_with = "cron", required_unless_present = "cron")]
    at: Option<String>,
    /// Repeatedly, as cron: minute hour day month weekday. "0 9 * * 1-5" is weekdays at 9:00.
    #[arg(long)]
    cron: Option<String>,
    /// A preset id (claude, codex, see `dine presets`), or any command line.
    #[arg(long, short, required_unless_present = "custom")]
    agent: Option<String>,
    #[arg(long)]
    name: Option<String>,
    /// Your time zone, like Europe/Lisbon. Default: this computer's.
    #[arg(long)]
    tz: Option<String>,
    /// Where each run boots: a machine (name or id), or "any" (the
    /// default) for the one with the most free memory at the time.
    #[arg(long)]
    machine: Option<String>,
    /// A repository to clone into each run's sandbox (https://...). Repeat for more; none is an empty project.
    #[arg(long)]
    repo: Vec<String>,
    /// Finished runs whose sandboxes are kept: a number, or "all". Default 0: each sandbox is deleted when its run finishes (its output is kept in the run).
    #[arg(long)]
    keep: Option<String>,
    /// Give each run's sandbox only this stored credential. Repeat for more. Without it, the machine's defaults.
    #[arg(long = "cred", conflicts_with = "no_creds")]
    credentials: Vec<String>,
    /// Give each run's sandbox no credentials.
    #[arg(long)]
    no_creds: bool,
    #[command(flatten)]
    github: crate::cli_connect::GithubArgs,
    #[command(flatten)]
    delegate: crate::cli_policy::DelegateArgs,
    #[command(flatten)]
    bare: crate::cli_policy::BareArgs,
    /// Your Chrome profile of this name, for each run, in a Chrome of its
    /// own signed in to its sites (`dine browser profile ls`). Repeat for
    /// several.
    #[arg(long = "browser-profile")]
    browser_profiles: Vec<String>,
    /// CPUs for each run's sandbox. Default: what `dine new` gives.
    #[arg(long)]
    cpus: Option<u32>,
    /// Memory for each run's sandbox, like 2G or 512M.
    #[arg(long)]
    memory: Option<String>,
    /// Start a run even while the last one is still going. Without it, such a run is skipped.
    #[arg(long)]
    overlap: bool,
    /// Which hosts each run's sandbox can reach. Without these, the owner's default when the run starts.
    #[command(flatten)]
    net: crate::cli_policy::NetArgs,
}

impl AddArgs {
    /// What each run does, from the flags. --machine is still a name or id
    /// here; `run` looks it up.
    fn target(&self) -> anyhow::Result<Target> {
        let keep = match self.keep.as_deref() {
            None | Some("0") => Keep::Delete,
            Some("all") => Keep::All,
            Some(n) => Keep::Last {
                n: n.parse()
                    .map_err(|_| anyhow::anyhow!("--keep takes a number or \"all\", not {n:?}"))?,
            },
        };
        let memory_mib = self
            .memory
            .as_deref()
            .map(crate::cli_policy::parse_mib)
            .transpose()?;
        let size = (self.cpus.is_some() || memory_mib.is_some()).then_some(Size {
            cpus: self.cpus,
            memory_mib,
        });
        Ok(Target {
            repos: self.repo.clone(),
            harness: self
                .agent
                .as_deref()
                .map_or(Harness::Claude, Harness::from_cli),
            prompt: self.prompt.clone().unwrap_or_default(),
            credentials: match (self.no_creds, self.credentials.is_empty()) {
                (true, _) => Some(Vec::new()),
                (false, true) => None,
                (false, false) => Some(self.credentials.clone()),
            },
            machine: self.machine.clone().filter(|m| m != "any"),
            size,
            keep,
            network: self.net.network()?,
            agent_def: self.custom.clone(),
            delegate: self.delegate.level(),
            browser_profiles: self.browser_profiles.clone(),
            bare: self.bare.bare(),
            github: self.github.ask(),
        })
    }
}

pub async fn run(paths: &Paths, cmd: ScheduleCmd) -> anyhow::Result<()> {
    match cmd {
        ScheduleCmd::Add(a) => {
            let mut target = a.target()?;
            target.github = crate::cli_connect::github_ask(paths, target.github).await?;
            let AddArgs {
                at,
                cron,
                name,
                tz,
                overlap,
                ..
            } = *a;
            let tz = tz.unwrap_or_else(local_zone);
            if !zone_ok(&tz) {
                anyhow::bail!("{tz:?} is not a time zone name like Europe/Lisbon");
            }
            let when = match (at, cron) {
                (Some(at), _) => When::At {
                    at: local_to_unix(&at, &tz)?,
                },
                (None, Some(expr)) => When::Cron { expr },
                (None, None) => anyhow::bail!("say when: --at or --cron"),
            };
            // Runs on, and is started by, the machine chosen; "any" is started here.
            if let Some(m) = &mut target.machine {
                *m = machine_id(paths, Some(m.clone())).await?;
            }
            let machine = match &target.machine {
                Some(m) => m.clone(),
                None => machine_id(paths, None).await?,
            };
            let mut id = [0u8; 4];
            getrandom::fill(&mut id)?;
            let schedule = Schedule {
                id: data_encoding::HEXLOWER.encode(&id),
                name: name.unwrap_or_default(),
                machine,
                target,
                when,
                tz,
                paused: false,
                idle_wait_secs: DEFAULT_IDLE_WAIT_SECS,
                created_ms: 0,
                updated_ms: 0,
                deleted: false,
                owner: None,
                overlap,
                files: vec![],
                shared: Vec::new(),
                lend_credentials: false,
                auto_nudge: false,
            };
            let sid = schedule.id.clone();
            ask(
                paths,
                Request::ScheduleSave {
                    schedule: Box::new(schedule),
                },
            )
            .await?;
            println!("{sid}");
        }
        ScheduleCmd::Ls => match ask(paths, Request::ScheduleList).await? {
            Response::Schedules {
                schedules,
                runs,
                next,
            } => print_table(&schedules, &runs, &next),
            other => anyhow::bail!("unexpected reply {other:?}"),
        },
        ScheduleCmd::Rm { id } => {
            ask(paths, Request::ScheduleDelete { id }).await?;
        }
        ScheduleCmd::Pause { id } => {
            ask(paths, Request::SchedulePause { id, paused: true }).await?;
        }
        ScheduleCmd::Resume { id } => {
            ask(paths, Request::SchedulePause { id, paused: false }).await?;
        }
        ScheduleCmd::RunNow { id } => {
            ask(paths, Request::ScheduleRunNow { id }).await?;
        }
    }
    Ok(())
}

/// The id of `wanted` among the fleet's machines, or of this machine.
pub async fn machine_id(paths: &Paths, wanted: Option<String>) -> anyhow::Result<String> {
    let Response::Fleet { machines, .. } = ask(paths, Request::Fleet).await? else {
        anyhow::bail!("unexpected reply to Fleet");
    };
    match wanted {
        None => Ok(machines.first().map(|m| m.id.clone()).unwrap_or_default()),
        Some(w) => machines
            .into_iter()
            .find(|m| m.id == w || m.name.eq_ignore_ascii_case(&w))
            .map(|m| m.id)
            .ok_or_else(|| anyhow::anyhow!("no machine {w:?} in this fleet (see dine fleet)")),
    }
}

async fn ask(paths: &Paths, req: Request) -> anyhow::Result<Response> {
    match Client::connect(&paths.socket).await?.request(&req).await? {
        Response::Error { message } => anyhow::bail!(message),
        r => Ok(r),
    }
}

fn what(s: &Schedule) -> String {
    match &s.when {
        When::At { at } => format!("once {}", unix_to_local(*at, &s.tz)),
        When::Cron { expr } => format!("cron {expr} ({})", s.tz),
    }
}

fn print_table(schedules: &[Schedule], runs: &[Run], next: &BTreeMap<String, Option<u64>>) {
    if schedules.is_empty() {
        println!(
            "No schedules. Add one: dine schedule add --repo <url> --cron \"0 9 * * 1-5\" --agent claude \"prompt\""
        );
        return;
    }
    println!(
        "{:<9} {:<18} {:<30} {:<22} {:<30} TARGET",
        "ID", "NAME", "WHEN", "NEXT", "LAST"
    );
    for s in schedules {
        let next = match (s.paused, next.get(&s.id).copied().flatten()) {
            (true, _) => "paused".to_owned(),
            (false, Some(t)) => unix_to_local(t, &s.tz),
            (false, None) => "-".into(),
        };
        let last = runs
            .iter()
            .filter(|r| r.schedule == s.id)
            .max_by_key(|r| r.created_ms)
            .map_or("-".to_owned(), |r| {
                format!(
                    "{:?} {}",
                    r.status,
                    unix_to_local(r.created_ms / 1000, &s.tz)
                )
            });
        let target = target_line(&s.target);
        println!(
            "{:<9} {:<18} {:<30} {:<22} {:<30} {target}",
            s.id,
            s.name.chars().take(18).collect::<String>(),
            what(s),
            next,
            last
        );
    }
}

/// What each run does, in a few words: "Claude Code on example/app · new
/// sandbox, deleted after".
fn target_line(t: &Target) -> String {
    let agent = match &t.harness {
        Harness::Command { line } => line.clone(),
        h => h
            .preset_id()
            .map(|id| dine::presets::find(id).map_or(id, |p| p.name).to_owned())
            .unwrap_or_default(),
    };
    let short = |u: &str| {
        let u = u.trim_end_matches('/').trim_end_matches(".git");
        let mut parts = u.rsplit('/');
        match (parts.next(), parts.next()) {
            (Some(name), Some(owner)) => format!("{owner}/{name}"),
            _ => u.to_owned(),
        }
    };
    let code = match &t.repos[..] {
        [] => "an empty project".to_owned(),
        [one] => short(one),
        [a, b] => format!("{}, {}", short(a), short(b)),
        many => format!("{} repositories", many.len()),
    };
    let on = t
        .machine
        .as_ref()
        .map_or(String::new(), |m| format!(" on {m}"));
    let keep = match t.keep {
        Keep::Delete => "deleted after".to_owned(),
        Keep::Last { n } => format!("last {n} kept"),
        Keep::All => "all kept".to_owned(),
    };
    format!("{agent} on {code} · new sandbox{on}, {keep}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use dine_proto::schedule::{Keep, Size};

    #[derive(Parser)]
    struct Cli {
        #[command(subcommand)]
        cmd: ScheduleCmd,
    }

    fn add(args: &[&str]) -> Result<Target, String> {
        let cli = Cli::try_parse_from(["schedule", "add"].iter().chain(args))
            .map_err(|e| e.to_string())?;
        let ScheduleCmd::Add(a) = cli.cmd else {
            panic!("not add")
        };
        a.target().map_err(|e| e.to_string())
    }

    #[test]
    fn add_takes_repos_machine_keep_credentials_and_size() {
        let t = add(&[
            "--repo",
            "https://github.com/example/a",
            "--repo",
            "https://github.com/example/b",
            "--machine",
            "m1",
            "--keep",
            "3",
            "--cred",
            "github",
            "--cpus",
            "2",
            "--memory",
            "2G",
            "--net",
            "only",
            "--allow",
            "example.com",
            "--agent",
            "claude",
            "--cron",
            "0 9 * * *",
            "run the tests",
        ])
        .unwrap();
        assert_eq!(
            t,
            Target {
                repos: vec![
                    "https://github.com/example/a".into(),
                    "https://github.com/example/b".into()
                ],
                harness: Harness::Claude,
                prompt: "run the tests".into(),
                credentials: Some(vec!["github".into()]),
                machine: Some("m1".into()),
                size: Some(Size {
                    cpus: Some(2),
                    memory_mib: Some(2048)
                }),
                keep: Keep::Last { n: 3 },
                network: Some(dine_proto::Network {
                    allowlist: true,
                    allow: vec!["example.com".into()],
                    deny: vec![],
                }),
                agent_def: None,
                delegate: 0,
                browser_profiles: vec![],
                bare: None,
                github: None,
            }
        );
    }

    #[test]
    fn a_runs_agents_may_start_agents_only_when_the_schedule_says_so() {
        let level = |flags: &[&str]| {
            let mut args = vec!["--agent", "c", "--cron", "* * * * *"];
            args.extend(flags);
            args.push("p");
            add(&args).map(|t| t.delegate)
        };
        assert_eq!(level(&[]), Ok(0));
        assert_eq!(level(&["--allow-delegate"]), Ok(1));
        assert_eq!(level(&["--allow-grandchildren"]), Ok(2));
    }

    #[test]
    fn add_takes_what_runs_may_do_on_github_as_new_does() {
        let github = |flags: &[&str]| {
            let mut args = vec!["--agent", "c", "--cron", "* * * * *"];
            args.extend(flags);
            args.push("p");
            add(&args).map(|t| t.github)
        };
        assert_eq!(github(&[]), Ok(None));
        assert_eq!(github(&["--cred", "github"]), Ok(None));
        let read = github(&["--github", "read", "--github-repo", "example/lib"]);
        let read = read.unwrap().unwrap();
        assert_eq!(read.access, dine_proto::github_access::Access::Read);
        assert_eq!(read.repos, ["example/lib"]);
        assert!(github(&["--github-all-repos"]).unwrap().unwrap().all_repos);
        assert!(github(&["--github", "read", "--no-creds"]).is_err());
        // A custom agent brings its own.
        assert!(add(&["--custom", "x", "--cron", "* * * * *", "--github", "read"]).is_err());
    }

    #[test]
    fn add_defaults_to_any_machine_deleting_the_sandbox_and_the_machines_credentials() {
        let Target {
            repos,
            credentials,
            machine,
            size,
            keep,
            network,
            ..
        } = add(&["--agent", "codex", "--at", "2030-01-01 09:00", "hi"]).unwrap();
        assert!(repos.is_empty() && credentials.is_none() && machine.is_none() && size.is_none());
        assert_eq!(network, None, "each run gets its owner's default network");
        assert_eq!(keep, Keep::Delete);
        let keep_of = |k: &str| {
            add(&["--keep", k, "--agent", "c", "--cron", "* * * * *", "p"]).map(|t| t.keep)
        };
        assert_eq!(keep_of("all"), Ok(Keep::All));
        assert_eq!(keep_of("0"), Ok(Keep::Delete));
        assert!(keep_of("some").is_err());
        let any = add(&[
            "--machine",
            "any",
            "--agent",
            "c",
            "--cron",
            "* * * * *",
            "p",
        ]);
        assert!(matches!(any, Ok(Target { machine: None, .. })));
        assert!(matches!(
            add(&["--no-creds", "--agent", "c", "--cron", "* * * * *", "p"]),
            Ok(Target { credentials: Some(c), .. }) if c.is_empty()
        ));
    }

    #[test]
    fn add_needs_an_agent_and_takes_no_existing_agent_or_workspace() {
        assert!(add(&["--cron", "* * * * *", "p"]).is_err());
        // The old forms, an agent or a workspace before the prompt, are gone.
        assert!(add(&["abcd1234", "--agent", "claude", "--cron", "* * * * *", "p"]).is_err());
        assert!(add(&["abcd1234.1", "--cron", "* * * * *", "p"]).is_err());
        assert!(add(&["--new-sandbox", "--agent", "c", "--cron", "* * * * *", "p"]).is_err());
    }

    #[test]
    fn a_schedule_lists_as_its_agent_code_and_sandbox_rule() {
        let t = add(&[
            "--repo",
            "https://github.com/example/app.git",
            "--agent",
            "claude",
            "--cron",
            "0 9 * * *",
            "p",
        ])
        .unwrap();
        assert_eq!(
            target_line(&t),
            "Claude Code on example/app · new sandbox, deleted after"
        );
        let t = Target {
            repos: vec![],
            harness: Harness::Preset { id: "pi".into() },
            machine: Some("m1".into()),
            keep: Keep::Last { n: 3 },
            ..t
        };
        assert_eq!(
            target_line(&t),
            "Pi on an empty project · new sandbox on m1, last 3 kept"
        );
    }
}
