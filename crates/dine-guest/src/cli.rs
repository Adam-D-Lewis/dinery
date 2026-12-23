//! `dine` inside a sandbox: start agents in new sandboxes on the fleet,
//! list them, read what they show and send them follow-up prompts. Every
//! command is one request to dined through the uplink (`uplink.rs`).

use crate::uplink;
use dine_proto::delegate::{Delegate, SandboxRequest};
use dine_proto::{AgentId, AgentSpec, AgentStatus, Harness, ProjectSource, Response, WorkspaceId};
use std::process::ExitCode;
use std::time::{Duration, Instant};

pub const USAGE: &str = "dine inside a sandbox: delegate work to agents in new sandboxes.

  dine new [REPO...] [--agent claude] [--model PROVIDER/MODEL] [--machine ID|NAME] \"prompt\"
        start an agent in a new sandbox (the machine with the most free
        memory unless --machine); prints its id. --model starts it on that
        model, only if its credential is one of the owner's defaults
  dine models [FILTER]       the models agents can run, by provider, with the
                             credential each needs (FILTER: a provider or part
                             of a model's name lists those models)
  dine model set AGENT PROVIDER/MODEL
                             move this sandbox's agent, or one it started, to
                             another model, keeping its conversation
  dine ls                    this sandbox and the sandboxes it started
  dine show AGENT [--lines N] an agent's status and the end of its terminal
  dine wait AGENT [--timeout SECS]
                             wait until the agent stops working
  dine send AGENT \"text\"     a follow-up prompt, typed in once it is ready
  dine agent SANDBOX [--agent claude] \"prompt\"
                             another agent in this sandbox or one it started
  dine notify [--title T] [--email] [--push] \"message\"
                             tell your owner something (a message of - is
                             read from stdin); only when they asked for it
  dine artifact publish FILE [--title T]
                             keep a Markdown (.md) or HTML (.html) document
                             for your owner to open in the app; prints its page
  dine artifact list         the documents this sandbox published
  dine call --to NUMBER --business NAME --for NAME [--source URL] [--no-wait] \"goal\"
                             ask your owner to approve a phone call an AI voice
                             places for them; waits for it and prints the
                             outcome, the transcript and the recording link
  dine call show ID | dine call list
  dine mail send --to ADDRESS [--to ...] [--cc ADDRESS]... --subject S [--cred NAME] [--no-wait] \"body\"
                             ask your owner to approve one email (plain text; a
                             body of - is read from stdin), sent as their account
                             with a credential granted with approval; waits
  dine mail show ID          how an email asked for stands
  dine sms --to NUMBER [--cred NAME] [--no-wait] \"text\"
                             ask your owner to approve one text message, sent
                             from their Twilio number once they approve it
  dine sms show ID           how a text asked for stands
  dine slack post --channel ID|#NAME [--cred NAME] [--no-wait] \"text\"
                             ask your owner to approve one Slack message (plain
                             text; - reads stdin); posted once they approve

Only your owner's orchestrator (docs/design/orchestrator.md):
  dine ls [--json]           every sandbox of your owner, on every machine
  dine say \"text\"            a message in your owner's chat (- reads stdin)
  dine ask --remove SANDBOX | --grant CRED --to SANDBOX
          | --new [REPO...] [--agent A] [--model P/M] [--cred C]... [--machine M] \"prompt\"
          | --answer AGENT \"text\" | --send AGENT \"text\"   [--why \"reason\"]
                             ask the owner to approve it in the chat; prints
                             its id, and the owner's answer comes as a message
  dine pause|stop|start SANDBOX, dine kill|interrupt AGENT

new, ls, show, wait, send and agent work only where the sandbox's owner turned on
\"Allow agents to start other agents\"; notify, artifact, call, mail, slack and sms work everywhere.
REPO is an https:// git URL. --agent takes a preset id (claude, codex, ...)
or a command line. Children get those of the machine's default credentials
this sandbox holds too, and this sandbox's network. They cannot be removed from here: the owner
removes them in the app or with dine rm on the machine.";

pub fn main(args: &[&str]) -> ExitCode {
    match run(args) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("dine: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[&str]) -> Result<ExitCode, String> {
    let Some((cmd, rest)) = args.split_first() else {
        println!("{USAGE}");
        return Ok(ExitCode::SUCCESS);
    };
    let mut a = Args::parse(rest)?;
    match *cmd {
        "new" => {
            let agent = a.take("--agent")?;
            let machine = a.take("--machine")?;
            let model = a.take("--model")?;
            // With a model and no agent: the agent that runs that model.
            let agent = match (agent, &model) {
                (Some(a), _) => a,
                (None, Some(m)) => harness_for(m)?,
                (None, None) => "claude".into(),
            };
            let harness = Harness::from_cli(&agent);
            let (projects, prompt) = split_new_args(a.rest);
            let req = SandboxRequest::New {
                projects,
                agent: AgentSpec { harness, prompt },
                machine,
                from: std::env::var("DINE_SESSION").ok(),
                model,
            };
            created(ask(&req)?)
        }
        "agent" => {
            let harness = Harness::from_cli(&a.take("--agent")?.unwrap_or("claude".into()));
            let (workspace, prompt) = match a.rest.as_slice() {
                [ws] => (ws.clone(), None),
                [ws, prompt] => (ws.clone(), Some(prompt.clone())),
                _ => return Err("usage: dine agent SANDBOX [--agent claude] \"prompt\"".into()),
            };
            let workspace: WorkspaceId = workspace.parse().map_err(|e| format!("{e}"))?;
            let req = SandboxRequest::AddAgent {
                workspace,
                agent: AgentSpec { harness, prompt },
            };
            created(ask(&req)?)
        }
        "ls" => match ask(&SandboxRequest::List)? {
            Response::Delegates { delegates } if a.switch("--json") => {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&delegates).map_err(|e| e.to_string())?
                );
                Ok(ExitCode::SUCCESS)
            }
            Response::Delegates { mut delegates } => {
                // This sandbox first, then its children by id.
                delegates
                    .sort_by(|a, b| (a.parent.is_some(), &a.id).cmp(&(b.parent.is_some(), &b.id)));
                print_table(&delegates);
                Ok(ExitCode::SUCCESS)
            }
            other => unexpected(other),
        },
        "show" => {
            let lines = match a.take("--lines")? {
                Some(n) => n.parse().map_err(|_| "--lines takes a number")?,
                None => 60,
            };
            let agent = one_agent(&a.rest, "dine show AGENT [--lines N]")?;
            match ask(&SandboxRequest::Show { agent, lines })? {
                Response::Screen {
                    status,
                    text,
                    stalled,
                } => {
                    let state = dine_proto::screen_status(status, stalled.as_deref());
                    println!("status: {state}\n---\n{text}");
                    Ok(ExitCode::SUCCESS)
                }
                other => unexpected(other),
            }
        }
        "send" => {
            let (agent, text) = match a.rest.as_slice() {
                [agent, text] => (agent, text),
                _ => return Err("usage: dine send AGENT \"text\"".into()),
            };
            let agent: AgentId = agent.parse().map_err(|e| format!("{e}"))?;
            let req = SandboxRequest::Send {
                agent,
                text: text.clone(),
            };
            match ask(&req)? {
                Response::Ok => Ok(ExitCode::SUCCESS),
                other => unexpected(other),
            }
        }
        "wait" => {
            let timeout = match a.take("--timeout")? {
                Some(n) => Some(Duration::from_secs(
                    n.parse().map_err(|_| "--timeout takes seconds")?,
                )),
                None => None,
            };
            let agent = one_agent(&a.rest, "dine wait AGENT [--timeout SECS]")?;
            wait(&agent, timeout)
        }
        "notify" => {
            let title = a.take("--title")?;
            let usage = "usage: dine notify [--title T] [--email] [--push] \"message\" (- reads it from stdin)";
            let text = match a.rest.as_slice() {
                [t] if t == "-" => {
                    let mut t = String::new();
                    std::io::Read::read_to_string(&mut std::io::stdin(), &mut t)
                        .map_err(|e| format!("reading the message: {e}"))?;
                    t
                }
                [t] => t.clone(),
                _ => return Err(usage.into()),
            };
            let req = SandboxRequest::Notify {
                title,
                text,
                email: a.switch("--email"),
                push: a.switch("--push"),
                from: std::env::var("DINE_SESSION").ok(),
            };
            match ask(&req)? {
                Response::Notified { lines } => {
                    lines.iter().for_each(|l| println!("{l}"));
                    Ok(ExitCode::SUCCESS)
                }
                other => unexpected(other),
            }
        }
        "say" => {
            let text = match a.rest.as_slice() {
                [t] if t == "-" => read_stdin()?,
                [t] => t.clone(),
                _ => return Err("usage: dine say \"text\" (- reads it from stdin)".into()),
            };
            ok(ask(&SandboxRequest::Say { text })?)
        }
        "ask" => propose(a),
        "pause" | "stop" | "start" => {
            let workspace: WorkspaceId = match a.rest.as_slice() {
                [ws] => ws.parse().map_err(|e| format!("{e}"))?,
                _ => return Err(format!("usage: dine {cmd} SANDBOX")),
            };
            ok(ask(&match *cmd {
                "pause" => SandboxRequest::Pause { workspace },
                "stop" => SandboxRequest::Stop { workspace },
                _ => SandboxRequest::Start { workspace },
            })?)
        }
        "kill" | "interrupt" => {
            let agent = one_agent(&a.rest, &format!("dine {cmd} AGENT"))?;
            ok(ask(&match *cmd {
                "kill" => SandboxRequest::StopAgent { agent },
                _ => SandboxRequest::Interrupt { agent },
            })?)
        }
        "models" => models(a),
        "model" => match a.rest.as_slice() {
            [set, agent, model] if set == "set" => {
                let agent: AgentId = agent.parse().map_err(|e| format!("{e}"))?;
                let req = SandboxRequest::SetModel {
                    agent: agent.clone(),
                    model: model.clone(),
                };
                match ask(&req)? {
                    Response::Ok => {
                        println!("{agent} restarts on {model}, in the same conversation");
                        Ok(ExitCode::SUCCESS)
                    }
                    other => unexpected(other),
                }
            }
            _ => Err("usage: dine model set AGENT provider/model".into()),
        },
        "artifact" => artifact(a),
        "call" => call(a),
        "mail" => mail(a),
        "slack" => slack(a),
        "sms" => sms(a),
        "help" | "--help" | "-h" => {
            println!("{USAGE}");
            Ok(ExitCode::SUCCESS)
        }
        other => Err(format!("unknown command {other:?}\n\n{USAGE}")),
    }
}

/// The harness that runs `model` first, from the catalogue.
fn harness_for(model: &str) -> Result<String, String> {
    let Some((provider, _)) = dine_proto::models::split(model) else {
        return Err(format!(
            "{model} names no provider: give provider/model (see dine models), or choose the agent with --agent"
        ));
    };
    let Response::Models { providers, .. } = ask(&SandboxRequest::Models)? else {
        return Err("unexpected answer to models".into());
    };
    providers
        .iter()
        .find(|p| p.id == provider)
        .and_then(|p| p.harnesses.first().cloned())
        .ok_or_else(|| {
            format!("no provider {provider} (see dine models), or choose the agent with --agent")
        })
}

/// `dine models [FILTER]`: each provider, what its models need and run in,
/// and with a filter (a provider, or part of a model's name) the models as
/// `dine new --model` takes them.
fn models(a: Args) -> Result<ExitCode, String> {
    let filter = a.rest.first().map(|f| f.to_lowercase());
    let Response::Models {
        providers,
        default_model,
    } = ask(&SandboxRequest::Models)?
    else {
        return Err("unexpected answer to models".into());
    };
    for p in &providers {
        let whole = filter.as_deref().is_none_or(|f| p.id == f);
        let shown: Vec<_> = p
            .models
            .iter()
            .filter(|m| {
                whole
                    || filter
                        .as_deref()
                        .is_some_and(|f| m.id.to_lowercase().contains(f))
            })
            .collect();
        if shown.is_empty() && !whole {
            continue;
        }
        let needs = match (&p.env, p.credentials.as_slice()) {
            (None, _) => "no key needed".to_owned(),
            (Some(env), []) => format!("no credential holding {env}"),
            (Some(_), names) => format!("credential {}", names.join(" or ")),
        };
        println!(
            "{} ({}): {needs}; runs in {}",
            p.name,
            p.id,
            p.harnesses.join(", ")
        );
        if let Some(why) = &p.unavailable {
            println!("  unavailable: {why}");
        }
        match filter {
            None => println!(
                "  {} models; `dine models {}` lists them",
                p.models.len(),
                p.id
            ),
            Some(_) => shown
                .iter()
                .for_each(|m| println!("  {}/{}  {}", p.id, m.id, m.name)),
        }
    }
    if let Some(d) = default_model {
        println!("Default for Pi: {d}");
    }
    Ok(ExitCode::SUCCESS)
}

/// Flags with a value, switches, and the other arguments in order.
struct Args {
    flags: Vec<(String, String)>,
    switches: Vec<String>,
    rest: Vec<String>,
}

impl Args {
    fn parse(args: &[&str]) -> Result<Args, String> {
        let mut flags = Vec::new();
        let mut switches = Vec::new();
        let mut rest = Vec::new();
        let mut it = args.iter();
        while let Some(a) = it.next() {
            match *a {
                // The terminal is never attached from inside a sandbox.
                "--no-attach" => {}
                "--email" | "--push" | "--no-wait" | "--json" | "--new" => {
                    switches.push(a.to_string())
                }
                "--agent" | "-a" | "--machine" | "--lines" | "--timeout" | "--title" | "--to"
                | "--business" | "--for" | "--source" | "--why" | "--cred" | "--remove"
                | "--grant" | "--answer" | "--send" | "--model" | "--cc" | "--subject"
                | "--channel" => {
                    let v = it.next().ok_or_else(|| format!("{a} needs a value"))?;
                    let name = if *a == "-a" { "--agent" } else { a };
                    flags.push((name.to_owned(), v.to_string()));
                }
                f if f.starts_with("--") && f.len() > 2 => {
                    return Err(format!("unknown option {f}\n\n{USAGE}"));
                }
                other => rest.push(other.to_owned()),
            }
        }
        Ok(Args {
            flags,
            switches,
            rest,
        })
    }

    fn switch(&self, name: &str) -> bool {
        self.switches.iter().any(|s| s == name)
    }

    /// Every value of a flag that may be given more than once.
    fn take_all(&mut self, name: &str) -> Vec<String> {
        let mut found = Vec::new();
        self.flags.retain(|(n, v)| {
            let hit = n == name;
            if hit {
                found.push(v.clone());
            }
            !hit
        });
        found
    }

    fn take(&mut self, name: &str) -> Result<Option<String>, String> {
        let mut found: Vec<String> = Vec::new();
        self.flags.retain(|(n, v)| {
            let hit = n == name;
            if hit {
                found.push(v.clone());
            }
            !hit
        });
        match found.len() {
            0 => Ok(None),
            1 => Ok(found.pop()),
            _ => Err(format!("{name} is given more than once")),
        }
    }
}

/// `https://` arguments are repositories, the last other argument the
/// prompt, and any other a new empty project of that name.
fn split_new_args(mut args: Vec<String>) -> (Vec<ProjectSource>, Option<String>) {
    let prompt = match args.last() {
        Some(last) if !last.starts_with("https://") => args.pop(),
        _ => None,
    };
    let projects = args
        .into_iter()
        .map(|a| match a.starts_with("https://") {
            true => ProjectSource::Git {
                url: a,
                branch: None,
            },
            false => ProjectSource::Empty { name: a },
        })
        .collect();
    (projects, prompt)
}

fn one_agent(rest: &[String], usage: &str) -> Result<AgentId, String> {
    match rest {
        [a] => a.parse().map_err(|e| format!("{e}")),
        _ => Err(format!("usage: {usage}")),
    }
}

fn ask(req: &SandboxRequest) -> Result<Response, String> {
    let path = uplink::socket_path();
    match uplink::request(&path, req) {
        Ok(Response::Error { message }) => Err(message),
        Ok(r) => Ok(r),
        Err(e) => Err(format!(
            "cannot reach dined at {} ({e}). It opens this socket while the sandbox runs; a sandbox started by an older dined gets it after dined is updated and the sandbox restarts.",
            path.display()
        )),
    }
}

fn artifact(mut a: Args) -> Result<ExitCode, String> {
    let title = a.take("--title")?;
    match a
        .rest
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["publish", path] => {
            let r = publish(path, title)?;
            match r {
                Response::ArtifactPublished {
                    url, removed_links, ..
                } => {
                    if !removed_links.is_empty() {
                        let n = removed_links.len();
                        eprintln!(
                            "{path}: {n} {} lost their address when published, and {} as plain text. Only http, https and mailto links are kept: link to a web address, or publish the file itself (dine artifact publish FILE).",
                            if n == 1 { "link" } else { "links" },
                            if n == 1 { "it shows" } else { "they show" },
                        );
                        for l in &removed_links {
                            eprintln!("  {l}");
                        }
                    }
                    println!("{url}");
                    Ok(ExitCode::SUCCESS)
                }
                other => unexpected(other),
            }
        }
        ["list"] => match ask(&SandboxRequest::ArtifactList)? {
            Response::Artifacts { artifacts } => {
                for d in artifacts {
                    let kib = d.size as f64 / 1024.0;
                    println!("{}  {kib:>7.1} KiB  {}", d.id, d.title);
                }
                Ok(ExitCode::SUCCESS)
            }
            other => unexpected(other),
        },
        _ => Err("usage: dine artifact publish FILE [--title T] | dine artifact list".into()),
    }
}

/// Sends the file at `path`, then the images it refers to beside it, up in
/// pieces read one at a time, so a size is bound neither to a frame nor to
/// memory, and keeps them.
fn publish(path: &str, title: Option<String>) -> Result<Response, String> {
    let reading = |e: std::io::Error| format!("reading {path}: {e}");
    let size = std::fs::metadata(path).map_err(reading)?.len();
    let file = std::path::Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(path)
        .to_owned();
    let images = crate::bundle::images_of(std::path::Path::new(path))?;
    for gone in &images.missing {
        eprintln!("{path} refers to {gone}, which is not there; it will not show");
    }
    let files = images
        .found
        .iter()
        .map(|(name, _, size)| dine_proto::artifacts::FileDecl {
            path: name.clone(),
            size: *size,
        })
        .collect();
    let upload = match ask(&SandboxRequest::ArtifactBegin {
        file,
        size,
        title,
        from: std::env::var("DINE_SESSION").ok(),
        files,
    })? {
        Response::ArtifactUpload { upload } => upload,
        other => return Err(format!("unexpected reply {other:?}")),
    };
    let parts = std::iter::once((std::path::PathBuf::from(path), size))
        .chain(images.found.into_iter().map(|(_, at, size)| (at, size)));
    for (part, (at, size)) in parts.enumerate() {
        send_part(&upload, part as u32, &at, size)?;
    }
    ask(&SandboxRequest::ArtifactFinish { upload })
}

/// Sends the `size` bytes of the file at `at` as part `part` of `upload`.
fn send_part(upload: &str, part: u32, at: &std::path::Path, size: u64) -> Result<(), String> {
    use std::io::Read;
    let reading = |e: std::io::Error| format!("reading {}: {e}", at.display());
    let mut f = std::fs::File::open(at).map_err(reading)?;
    let mut buf = vec![0u8; dine_proto::artifacts::CHUNK.min(size as usize)];
    let mut offset = 0u64;
    while offset < size {
        let want = buf.len().min((size - offset) as usize);
        f.read_exact(&mut buf[..want]).map_err(reading)?;
        let piece = SandboxRequest::ArtifactPiece {
            upload: upload.to_owned(),
            part,
            offset,
            data: data_encoding::BASE64.encode(&buf[..want]),
        };
        match ask(&piece)? {
            Response::Ok => offset += want as u64,
            other => return Err(format!("unexpected reply {other:?}")),
        }
    }
    Ok(())
}

fn read_stdin() -> Result<String, String> {
    let mut t = String::new();
    std::io::Read::read_to_string(&mut std::io::stdin(), &mut t)
        .map_err(|e| format!("reading stdin: {e}"))?;
    Ok(t)
}

fn ok(r: Response) -> Result<ExitCode, String> {
    match r {
        Response::Ok => Ok(ExitCode::SUCCESS),
        other => unexpected(other),
    }
}

const ASK_USAGE: &str = "usage: dine ask --remove SANDBOX | --grant CRED --to SANDBOX | --new [REPO...] [--agent A] [--cred C]... [--machine M] \"prompt\" | --answer AGENT \"text\" | --send AGENT \"text\"   [--why \"reason\"]";

/// `dine ask`: one proposal for the owner to approve in the chat.
fn propose(mut a: Args) -> Result<ExitCode, String> {
    use dine_proto::chat::Proposal;
    let why = a.take("--why")?.unwrap_or_default();
    let remove = a.take("--remove")?;
    let grant = a.take("--grant")?;
    let to = a.take("--to")?;
    let answer = a.take("--answer")?;
    let send = a.take("--send")?;
    let new = a.switch("--new");
    let kinds = [
        remove.is_some(),
        grant.is_some(),
        answer.is_some(),
        send.is_some(),
        new,
    ];
    if kinds.iter().filter(|k| **k).count() != 1 {
        return Err(ASK_USAGE.into());
    }
    let ws = |s: &str| s.parse::<WorkspaceId>().map_err(|e| format!("{e}"));
    let proposal = if let Some(w) = remove {
        Proposal::Remove { workspace: ws(&w)? }
    } else if let Some(credential) = grant {
        let to = to.ok_or(ASK_USAGE)?;
        Proposal::Grant {
            workspace: ws(&to)?,
            credential,
        }
    } else if let Some(agent) = answer {
        let text = match a.rest.as_slice() {
            [t] => t.clone(),
            _ => return Err(ASK_USAGE.into()),
        };
        Proposal::Answer {
            agent: agent.parse().map_err(|e| format!("{e}"))?,
            text,
            screen: String::new(),
        }
    } else if let Some(agent) = send {
        let text = match a.rest.as_slice() {
            [t] => t.clone(),
            _ => return Err(ASK_USAGE.into()),
        };
        Proposal::Send {
            agent: agent.parse().map_err(|e| format!("{e}"))?,
            text,
            credentials: Vec::new(),
        }
    } else {
        let harness = Harness::from_cli(&a.take("--agent")?.unwrap_or("claude".into()));
        let credentials = a.take_all("--cred");
        let machine = a.take("--machine")?;
        let model = a.take("--model")?;
        let (projects, prompt) = split_new_args(std::mem::take(&mut a.rest));
        Proposal::New {
            projects,
            harness,
            prompt: prompt.ok_or(ASK_USAGE)?,
            credentials,
            machine,
            model,
        }
    };
    match ask(&SandboxRequest::Ask { proposal, why })? {
        Response::ChatAsked { id } => {
            println!("{id}");
            eprintln!("waiting for the owner in the chat; their answer comes to you as a message");
            Ok(ExitCode::SUCCESS)
        }
        other => unexpected(other),
    }
}

fn created(r: Response) -> Result<ExitCode, String> {
    match r {
        Response::Created { agent, notes } => {
            notes.iter().for_each(|n| eprintln!("{n}"));
            println!("{agent}");
            eprintln!("watch it with: dine wait {agent} && dine show {agent}");
            Ok(ExitCode::SUCCESS)
        }
        other => unexpected(other),
    }
}

fn unexpected(r: Response) -> Result<ExitCode, String> {
    Err(format!("unexpected reply {r:?}"))
}

/// Polls until the agent is idle, needs input or exited. A status that was
/// already there at the first look counts only after a grace period, so a
/// wait right after `dine send` does not take the old idle for the answer.
fn wait(agent: &AgentId, timeout: Option<Duration>) -> Result<ExitCode, String> {
    let poll = std::env::var("DINE_WAIT_POLL_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .map_or(Duration::from_secs(5), Duration::from_millis);
    let grace = poll * 6;
    let start = Instant::now();
    let mut first_since: Option<Option<u64>> = None;
    loop {
        let list = match ask(&SandboxRequest::List)? {
            Response::Delegates { delegates } => delegates,
            other => return unexpected(other),
        };
        let w = list
            .iter()
            .find(|d| d.id == agent.workspace)
            .ok_or_else(|| format!("no agent {agent} that this sandbox started"))?;
        if w.state == dine_proto::SandboxState::Failed {
            println!("failed: {}", w.detail.clone().unwrap_or_default());
            return Ok(ExitCode::FAILURE);
        }
        let a = w
            .agents
            .iter()
            .find(|a| a.id == *agent)
            .ok_or_else(|| format!("no agent {agent}"))?;
        let since = *first_since.get_or_insert(a.since);
        let settled = matches!(
            a.status,
            AgentStatus::Idle | AgentStatus::NeedsInput | AgentStatus::Exited { .. }
        ) || a.stopped;
        if settled && (a.since != since || start.elapsed() >= grace) {
            println!("{agent}: {}", a.state_word(w.state));
            return Ok(match a.status {
                AgentStatus::Exited { code } if code != 0 => ExitCode::FAILURE,
                _ => ExitCode::SUCCESS,
            });
        }
        if timeout.is_some_and(|t| start.elapsed() >= t) {
            println!("{agent}: still {}", a.state_word(w.state));
            return Ok(ExitCode::from(124));
        }
        std::thread::sleep(poll);
    }
}

fn print_table(list: &[Delegate]) {
    println!(
        "{:<12} {:<12} {:<10} {:<12} {:<18} {:<20} PROMPT",
        "AGENT", "STATUS", "SANDBOX", "MACHINE", "STARTED BY", "PROJECTS"
    );
    for w in list {
        let by = match &w.parent {
            None => "this sandbox".to_owned(),
            Some(p) => format!("child of {}", p.agent),
        };
        for a in &w.agents {
            let prompt: String = a
                .prompt
                .as_deref()
                .unwrap_or("")
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .take(60)
                .collect();
            println!(
                "{:<12} {:<12} {:<10} {:<12} {:<18} {:<20} {prompt}",
                a.id.to_string(),
                a.state_word(w.state),
                format!("{:?}", w.state).to_lowercase(),
                w.machine_name,
                by,
                w.projects.join(","),
            );
        }
    }
}

const CALL_USAGE: &str = "usage: dine call --to NUMBER --business NAME --for NAME [--source URL] [--no-wait] \"goal\"\n       dine call show ID\n       dine call list";

/// `dine call`: asks the owner to approve a call, then follows it.
fn call(mut a: Args) -> Result<ExitCode, String> {
    use dine_proto::calls::{Ask, Call};
    match a.rest.first().map(String::as_str) {
        Some("list") if a.rest.len() == 1 => {
            return match ask(&SandboxRequest::CallList)? {
                Response::Calls { calls, .. } => {
                    for c in &calls {
                        println!(
                            "{}  {:<17}  {}  {}",
                            c.id,
                            c.state.word(),
                            c.ask.to,
                            c.ask.business
                        );
                    }
                    Ok(ExitCode::SUCCESS)
                }
                other => unexpected(other),
            };
        }
        Some("show") if a.rest.len() == 2 => {
            let c = get_call(&a.rest[1])?;
            print_call(&c);
            return Ok(ExitCode::SUCCESS);
        }
        _ => {}
    }
    let (Some(to), Some(business), Some(on_behalf_of), [goal]) = (
        a.take("--to")?,
        a.take("--business")?,
        a.take("--for")?,
        a.rest.as_slice(),
    ) else {
        return Err(CALL_USAGE.into());
    };
    let req = SandboxRequest::Call {
        ask: Ask {
            to,
            business,
            on_behalf_of,
            goal: goal.clone(),
            source: a.take("--source")?,
        },
        from: std::env::var("DINE_SESSION").ok(),
    };
    let (call, url) = match ask(&req)? {
        Response::CallAsked { call, url } => (call, url),
        other => return unexpected(other),
    };
    println!(
        "Asked your user to approve the call to {} on {}. Show them the number; nothing dials until they approve it at {url}",
        call.ask.business, call.ask.to
    );
    println!("call id: {}", call.id);
    if a.switch("--no-wait") {
        return Ok(ExitCode::SUCCESS);
    }
    let every = std::env::var("DINE_CALL_POLL_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .map_or(Duration::from_secs(3), Duration::from_millis);
    let (mut state, mut said) = (call.state, 0);
    println!("status: {}", state.word());
    loop {
        std::thread::sleep(every);
        let c: Call = get_call(&call.id)?;
        if c.state != state {
            state = c.state;
            println!("status: {}", state.word());
        }
        for t in c.transcript.iter().skip(said) {
            println!("{}", turn_line(t));
        }
        said = said.max(c.transcript.len());
        if c.state.is_final() {
            println!("---");
            print_outcome(&c);
            return Ok(match c.state {
                dine_proto::calls::State::Ended => ExitCode::SUCCESS,
                _ => ExitCode::FAILURE,
            });
        }
    }
}

const MAIL_USAGE: &str = "usage: dine mail send --to ADDRESS [--to ...] [--cc ADDRESS]... --subject S [--cred NAME] [--no-wait] \"body\" (- reads it from stdin)\n       dine mail show ID";

/// `dine mail`: asks the owner to approve one email, which dined sends
/// once they do; then waits for how it went.
fn mail(mut a: Args) -> Result<ExitCode, String> {
    use dine_proto::approvals::Mail;
    match a.rest.first().map(String::as_str) {
        Some("show") if a.rest.len() == 2 => {
            let x = get_approval(&a.rest[1])?;
            print_approval(&x);
            return Ok(ExitCode::SUCCESS);
        }
        Some("send") if a.rest.len() == 2 => {}
        _ => return Err(MAIL_USAGE.into()),
    }
    let to = a.take_all("--to");
    let cc = a.take_all("--cc");
    let (false, Some(subject)) = (to.is_empty(), a.take("--subject")?) else {
        return Err(MAIL_USAGE.into());
    };
    // Line feeds only: a carriage return is refused, as it can hide text.
    let body = match a.rest[1].as_str() {
        "-" => read_stdin()?,
        b => b.to_owned(),
    }
    .replace("\r\n", "\n");
    let req = SandboxRequest::MailSend {
        mail: Mail {
            to,
            cc,
            subject,
            body,
        },
        credential: a.take("--cred")?,
        from: std::env::var("DINE_SESSION").ok(),
    };
    asked_and_wait(&a, &req)
}

const SMS_USAGE: &str = "usage: dine sms --to NUMBER [--cred NAME] [--no-wait] \"text\" (- reads it from stdin)\n       dine sms show ID";

/// `dine sms`: asks the owner to approve one text, which dined sends once
/// they do; then waits for how it went.
fn sms(mut a: Args) -> Result<ExitCode, String> {
    use dine_proto::approvals::{Action, Sms};
    match a.rest.first().map(String::as_str) {
        Some("show") if a.rest.len() == 2 => {
            print_approval(&get_approval(&a.rest[1])?);
            return Ok(ExitCode::SUCCESS);
        }
        _ => {}
    }
    let (Some(to), [text]) = (a.take("--to")?, a.rest.as_slice()) else {
        return Err(SMS_USAGE.into());
    };
    let text = match text.as_str() {
        "-" => read_stdin()?,
        t => t.to_owned(),
    }
    .replace("\r\n", "\n");
    let req = SandboxRequest::ApprovalAsk {
        action: Action::SmsSend(Sms { to, text }),
        credential: a.take("--cred")?,
        from: std::env::var("DINE_SESSION").ok(),
    };
    asked_and_wait(&a, &req)
}

const SLACK_USAGE: &str = "usage: dine slack post --channel ID|#NAME [--cred NAME] [--no-wait] \"text\" (- reads it from stdin)\n       dine slack show ID";

/// `dine slack post`: asks the owner to approve one message, which dined
/// posts once they do; then waits for how it went.
fn slack(mut a: Args) -> Result<ExitCode, String> {
    use dine_proto::approvals::{Action, SlackMessage};
    match a.rest.first().map(String::as_str) {
        Some("show") if a.rest.len() == 2 => {
            print_approval(&get_approval(&a.rest[1])?);
            return Ok(ExitCode::SUCCESS);
        }
        Some("post") if a.rest.len() == 2 => {}
        _ => return Err(SLACK_USAGE.into()),
    }
    let Some(channel) = a.take("--channel")? else {
        return Err(SLACK_USAGE.into());
    };
    let text = match a.rest[1].as_str() {
        "-" => read_stdin()?,
        t => t.to_owned(),
    }
    .replace("\r\n", "\n");
    let req = SandboxRequest::ApprovalAsk {
        action: Action::SlackPost(SlackMessage { channel, text }),
        credential: a.take("--cred")?,
        from: std::env::var("DINE_SESSION").ok(),
    };
    asked_and_wait(&a, &req)
}

/// Sends what the agent asks its owner to approve, says where they
/// approve it, and (without --no-wait) waits for how it went.
fn asked_and_wait(a: &Args, req: &SandboxRequest) -> Result<ExitCode, String> {
    use dine_proto::approvals::State;
    let (x, url) = match ask(req)? {
        Response::ApprovalAsked { approval, url } => (approval, url),
        other => return unexpected(other),
    };
    println!(
        "Asked your user to approve this ({}, as {}). Nothing is done until they approve it at {url}",
        x.action.title(),
        x.account
    );
    println!("approval id: {}", x.id);
    if a.switch("--no-wait") {
        return Ok(ExitCode::SUCCESS);
    }
    let every = std::env::var("DINE_CALL_POLL_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .map_or(Duration::from_secs(3), Duration::from_millis);
    let mut state = x.state;
    println!("status: {}", state.word());
    loop {
        std::thread::sleep(every);
        let now = get_approval(&x.id)?;
        if now.state != state {
            state = now.state;
            println!("status: {}", state.word());
        }
        if now.state.is_final() {
            print_approval(&now);
            return Ok(match now.state {
                State::Done => ExitCode::SUCCESS,
                _ => ExitCode::FAILURE,
            });
        }
    }
}

fn get_approval(id: &str) -> Result<dine_proto::approvals::Approval, String> {
    match ask(&SandboxRequest::ApprovalGet { id: id.to_owned() })? {
        Response::Approval { approval } => Ok(approval),
        other => Err(format!("unexpected answer from dined: {other:?}")),
    }
}

fn print_approval(x: &dine_proto::approvals::Approval) {
    use dine_proto::approvals::Action;
    println!("{} {}: {}", x.id, x.action.title(), x.state.word());
    println!("as: {}", x.account);
    match &x.action {
        Action::MailSend(m) => {
            println!("to: {}", m.to.join(", "));
            if !m.cc.is_empty() {
                println!("cc: {}", m.cc.join(", "));
            }
            println!("subject: {}", m.subject);
        }
        Action::SlackPost(m) => println!("channel: {}", m.channel),
        Action::SmsSend(m) => println!("to: {}", m.to),
    }
    if let Some(r) = &x.result {
        println!("done: {r}");
    }
    if let Some(e) = &x.error {
        println!("not done: {e}");
    }
}

fn get_call(id: &str) -> Result<dine_proto::calls::Call, String> {
    match ask(&SandboxRequest::CallGet { id: id.to_owned() })? {
        Response::Call { call } => Ok(call),
        other => Err(format!("unexpected answer from dined: {other:?}")),
    }
}

fn turn_line(t: &dine_proto::calls::Turn) -> String {
    let who = match t.who {
        dine_proto::calls::Speaker::Assistant => "Assistant",
        dine_proto::calls::Speaker::Callee => "Callee",
    };
    format!("{who}: {}", t.text)
}

fn print_call(c: &dine_proto::calls::Call) {
    println!(
        "call {} to {} on {}: {}",
        c.id,
        c.ask.business,
        c.ask.to,
        c.state.word()
    );
    println!("goal: {}", c.ask.goal);
    for t in &c.transcript {
        println!("{}", turn_line(t));
    }
    if c.state.is_final() {
        println!("---");
        print_outcome(c);
    }
}

fn print_outcome(c: &dine_proto::calls::Call) {
    println!("result: {}", c.state.word());
    if let Some(o) = &c.outcome {
        println!("achieved: {}", if o.achieved { "yes" } else { "no" });
        println!("summary: {}", o.summary);
        if let Some(t) = &o.confirmed_time {
            println!("confirmed time: {t}");
        }
        if let Some(r) = &o.reference {
            println!("reference: {r}");
        }
        if o.payment_requested {
            println!("payment requested: yes (no details were given; tell your user)");
        }
        if let Some(f) = &o.follow_up {
            println!("follow up: {f}");
        }
    }
    if let Some(r) = &c.ended_reason {
        println!("ended because: {r}");
    }
    if let Some(u) = &c.recording_url {
        println!("recording: {u}");
    }
    if let Some(m) = c.cost_milli_usd {
        println!("cost: ${:.2}", m as f64 / 1000.0);
    }
}
