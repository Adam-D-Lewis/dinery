//! `dine handoff`: this clone's work and Claude Code conversation, carried
//! into a new sandbox whose agent resumes it. The same pack as `dine pull`
//! (`dine::work_pack`), made here, run in the sandbox by dined.

use dine::paths::Paths;
use dine::work_pack::{self, Pack};
use dine_proto::{AgentId, AgentSpec, Harness, ProjectSource, Request, Response, Resume};
use std::path::{Path, PathBuf};

/// Which conversation goes.
pub enum Session {
    /// The clone's newest, if it has one.
    Newest,
    Id(String),
    None,
}

pub async fn handoff(
    paths: &Paths,
    dir: &Path,
    session: Session,
    prompt: Option<String>,
    credentials: Option<Vec<String>>,
    github: Option<dine_proto::github_access::Ask>,
    yes: bool,
) -> anyhow::Result<AgentId> {
    let top = git(dir, &["rev-parse", "--show-toplevel"])
        .map_err(|_| anyhow::anyhow!("{} is not in a git repository", dir.display()))?;
    let top = PathBuf::from(top).canonicalize()?;
    let abs = top
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("{} is not UTF-8", top.display()))?
        .to_owned();
    let tmp = private_dir()?;
    let made = make(&top, &abs, session, &tmp).and_then(|(file, sid)| {
        confirm(&top, sid.as_deref(), yes)?;
        Ok((file, sid))
    });
    let uploaded = match &made {
        Ok((file, _)) => Some(crate::cli_files::upload(paths, file).await),
        Err(_) => None,
    };
    let _ = std::fs::remove_dir_all(&tmp);
    let (_, sid) = made?;
    let pack = uploaded.expect("made")?;
    match &sid {
        Some(s) => eprintln!("resuming Claude Code session {s}"),
        None => eprintln!("no Claude Code session goes with it: the agent starts a new one"),
    }
    let name = project_name(&top);
    let req = Request::New {
        projects: vec![ProjectSource::Empty { name }],
        agent: AgentSpec {
            harness: Harness::Claude,
            prompt,
        },
        credentials,
        files: Vec::new(),
        network: None,
        delegate: 0,
        browser_profiles: Vec::new(),
        bare: None,
        tune: dine_proto::StartTune {
            resume: Some(Resume {
                pack,
                session: sid,
                from: None,
                github: git(&top, &["remote", "get-url", "origin"])
                    .ok()
                    .and_then(|o| dine::projects::github_origin(&o)),
            }),
            github,
            ..Default::default()
        },
    };
    match dine::device_key::send(paths, &req).await? {
        Response::Created { agent, notes } => {
            notes.iter().for_each(|n| eprintln!("{n}"));
            Ok(agent)
        }
        Response::Error { message } => anyhow::bail!(message),
        other => anyhow::bail!("unexpected reply {other:?}"),
    }
}

/// Writes the pack into `tmp`; its path, and the session it holds.
fn make(
    top: &Path,
    abs: &str,
    session: Session,
    tmp: &Path,
) -> anyhow::Result<(PathBuf, Option<String>)> {
    let bundle = tmp.join("work.bundle");
    work_pack::snapshot(top, &bundle, false, &work_pack::Haves::None)?;
    let folder = claude_home()?
        .join("projects")
        .join(work_pack::claude_project_dir(abs)?);
    let sid = match session {
        Session::None => None,
        Session::Id(s) => {
            anyhow::ensure!(
                work_pack::session_id(&s) && folder.join(format!("{s}.jsonl")).is_file(),
                "no Claude Code session {s} in {}",
                folder.display()
            );
            Some(s)
        }
        Session::Newest => newest(&folder),
    };
    let mut sessions = Vec::new();
    let known = env_secrets();
    if let Some(s) = &sid {
        for (path, body) in session_files(&folder, s)? {
            let body = work_pack::session_file(&path, &body, abs, &known);
            sessions.push((path, body));
        }
    }
    let out = tmp.join("resume.sh");
    Pack {
        label: "handoff".into(),
        project: project_name(top),
        origin: git(top, &["remote", "get-url", "origin"]).ok(),
        bundle,
        sessions,
    }
    .write(&out)?;
    Ok((out, sid))
}

/// Claude Code's folder: `$CLAUDE_CONFIG_DIR`, else `~/.claude`.
fn claude_home() -> anyhow::Result<PathBuf> {
    if let Some(d) = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty()) {
        return Ok(PathBuf::from(d));
    }
    let home = std::env::var_os("HOME").ok_or_else(|| anyhow::anyhow!("HOME is not set"))?;
    Ok(PathBuf::from(home).join(".claude"))
}

/// The id of the session in `folder` written last.
fn newest(folder: &Path) -> Option<String> {
    std::fs::read_dir(folder)
        .ok()?
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let id = name.strip_suffix(".jsonl")?.to_owned();
            let meta = e.metadata().ok()?;
            (work_pack::session_id(&id) && meta.is_file()).then_some((meta.modified().ok()?, id))
        })
        .max()
        .map(|(_, id)| id)
}

/// `<id>.jsonl` and the regular files under `<id>/`, as paths under the
/// session folder. Links are left out.
fn session_files(folder: &Path, id: &str) -> anyhow::Result<Vec<(String, Vec<u8>)>> {
    let mut out = vec![(
        format!("{id}.jsonl"),
        std::fs::read(folder.join(format!("{id}.jsonl")))?,
    )];
    let mut dirs = vec![(folder.join(id), id.to_owned())];
    while let Some((dir, rel)) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in entries.flatten() {
            let Ok(name) = e.file_name().into_string() else {
                continue;
            };
            let path = format!("{rel}/{name}");
            let kind = e.file_type()?;
            if kind.is_dir() && path.matches('/').count() < 4 {
                dirs.push((e.path(), path));
            } else if kind.is_file() && work_pack::session_path(&path) {
                out.push((path, std::fs::read(e.path())?));
            }
        }
    }
    Ok(out)
}

/// The new project's folder name: the clone's, made a plain name.
fn project_name(top: &Path) -> String {
    work_pack::project_name(
        top.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("project"),
    )
}

fn git(dir: &Path, args: &[&str]) -> anyhow::Result<String> {
    let o = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()?;
    anyhow::ensure!(o.status.success(), "git {}", args.join(" "));
    Ok(String::from_utf8_lossy(&o.stdout).trim().to_owned())
}

/// This computer's secrets dine can know of: the values of environment
/// variables whose names say they hold one.
fn env_secrets() -> Vec<Vec<u8>> {
    const SAY: &[&str] = &[
        "TOKEN",
        "SECRET",
        "KEY",
        "PASS",
        "AUTH",
        "PAT",
        "CREDENTIAL",
        "COOKIE",
        "SESSION",
    ];
    std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .filter(|(k, v)| {
            let k = k.to_ascii_uppercase();
            v.len() >= 8 && SAY.iter().any(|s| k.contains(s))
        })
        .map(|(_, v)| v.into_bytes())
        .collect()
}

/// Says what leaves this computer and asks, unless `yes`.
fn confirm(top: &Path, sid: Option<&str>, yes: bool) -> anyhow::Result<()> {
    let branch = git(top, &["symbolic-ref", "-q", "--short", "HEAD"])
        .unwrap_or_else(|_| "a detached HEAD".into());
    let changed = git(top, &["status", "--porcelain"]).unwrap_or_default();
    eprintln!("Going to a new sandbox, scrubbed of secrets dine recognizes:");
    eprintln!(
        "  {} on {branch}, with these uncommitted and untracked files:",
        top.display()
    );
    for l in changed.lines().take(50) {
        eprintln!("    {l}");
    }
    if changed.lines().count() > 50 {
        eprintln!("    ... and {} more", changed.lines().count() - 50);
    }
    match sid {
        Some(s) => eprintln!("  the Claude Code conversation {s}"),
        None => eprintln!("  no conversation"),
    }
    if yes {
        return Ok(());
    }
    use std::io::{BufRead, IsTerminal};
    anyhow::ensure!(
        std::io::stdin().is_terminal(),
        "add --yes to send it without being asked"
    );
    eprint!("Send it? [y/N] ");
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer)?;
    anyhow::ensure!(
        matches!(answer.trim(), "y" | "Y" | "yes"),
        "nothing was sent"
    );
    Ok(())
}

/// A new folder only this user may enter, for the pack.
fn private_dir() -> anyhow::Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    let mut r = [0u8; 8];
    getrandom::fill(&mut r).map_err(|e| anyhow::anyhow!("random: {e}"))?;
    let dir = std::env::temp_dir().join(format!(
        "dine-handoff-{}",
        data_encoding::HEXLOWER.encode(&r)
    ));
    std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
    Ok(dir)
}
