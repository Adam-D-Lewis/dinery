use dine_guest::bridge::OnEof;
use dine_guest::{answer, bridge, ports, session, valid_session_id};
use dine_proto::AgentStatus;
use std::net::TcpStream;
use std::os::unix::net::UnixStream;
use std::process::ExitCode;

const USAGE: &str = "usage:
  dine-guest session run <id> -- <command>...
  dine-guest session attach <id>
  dine-guest session alive <id>
  dine-guest session kill <id>   (returns once the program has exited)
  dine-guest session end <id>    (frees the id of a program that has exited)
  dine-guest session screen <id> (everything the program printed, as plain text)
  dine-guest session reap <id>   (ends what a session whose server is gone left running)
  dine-guest health <id>...      (the sessions' liveness and the kernel's OOM kills, JSON)
  dine-guest session answer <id> claude|codex|pi <harness-session> <since-ms>
                                 (the agent's last answer, Markdown, from its own transcript)
  dine-guest hook working|idle|needs_input|claude-notification
  dine-guest hook claude-prompt  (Claude Code's UserPromptSubmit: working, on the prompt it took)
  dine-guest hook prompt NAME /json/pointer [/pointer=value]  (a prompt-submit hook: the prompt at that pointer in its stdin)
  dine-guest hook gemini-prompt  (Gemini CLI's BeforeAgent: the prompt as typed, from its logs.json)
  dine-guest hook pi-idle    (Pi's turn ended: done or waiting, from its session file)
  dine-guest hook codex-notify <json>  (Codex's notify program: keeps the turn's last message)
  dine-guest connect <port>
  dine-guest ports           (each listening port and what it serves, JSON)
  dine-guest profile have    (hash of each file the profile wrote, JSON on stdout)
  dine-guest profile apply   (profile and missing contents, JSON on stdin, written into $HOME)
  dine-guest claude-trust <dir>...
  dine-guest profile collect (memory changed since then, JSON on stdout)
  dine-guest git changes <dir> <name>
  dine-guest git diff <dir> <path>
  dine-guest git branches
  dine-guest git unpushed <root> (commits and changes in the repos under <root> on no remote, JSON)
  dine-guest dns             (detached: the sandbox's resolver on 127.0.0.53 while its traffic is logged)
  dine-guest uplink          (dined holds it open: the socket `dine` in the sandbox talks to)
  dine-guest services <port>... (dined holds it open: each port on 127.0.0.1 carried up to dined)
  dine-guest services keep <port>... (detached: holds the ports across dined restarts)
  dine-guest services ready [<port>...] | attach (dined's pipe to the keeper)
  dine-guest ssh-relay       (dined holds it open: the socket the sandbox's ssh talks to)
  ssh ...                    (as /usr/local/bin/ssh: a login dined makes with a granted SSH key)
  dine-guest guide [--no-delegate] [--no-notify] [--orchestrator] [--sandbox ID --preview-domain DOMAIN] (write the guides into $HOME as skills; the delegation one only without --no-delegate, the notification one only without --no-notify, the orchestration one only with --orchestrator; the previews one names https://<port>-ID.DOMAIN/ when given)
  dine ...                   (as /usr/local/bin/dine: see dine help)";

fn main() -> ExitCode {
    let argv0 = std::env::args().next().unwrap_or_default();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    // Installed as /usr/local/bin/dine, a link to dine-guest.
    if std::path::Path::new(&argv0).file_name() == Some(std::ffi::OsStr::new("dine")) {
        return dine_guest::cli::main(&args);
    }
    // Installed as /usr/local/bin/ssh while the sandbox has SSH keys: dined
    // makes the connection.
    if std::path::Path::new(&argv0).file_name() == Some(std::ffi::OsStr::new("ssh")) {
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        return ExitCode::from(dine_guest::ssh::shim(&args).clamp(0, 255) as u8);
    }
    let result = match args.as_slice() {
        ["dine", rest @ ..] => return dine_guest::cli::main(rest),
        ["uplink"] => dine_guest::uplink::serve(),
        ["dns"] => dine_guest::dns::serve(),
        ["services", "attach"] => dine_guest::services::attach(),
        ["services", "ready", ports @ ..] => {
            let ports: Vec<String> = ports.iter().map(|p| p.to_string()).collect();
            match dine_guest::services::ready(&ports) {
                true => Ok(()),
                false => return ExitCode::FAILURE,
            }
        }
        ["services", "keep", ports @ ..] if !ports.is_empty() => {
            let Some(listen) = service_ports(ports) else {
                return usage();
            };
            let ports: Vec<String> = ports.iter().map(|p| p.to_string()).collect();
            dine_guest::services::keep(&ports, listen)
        }
        ["services", ports @ ..] if !ports.is_empty() => {
            let Some(ports) = service_ports(ports) else {
                return usage();
            };
            ports
                .into_iter()
                .map(|(p, at)| std::net::TcpListener::bind(("127.0.0.1", at)).map(|l| (p, l)))
                .collect::<std::io::Result<Vec<_>>>()
                .and_then(|ls| dine_guest::services::serve(ls, std::io::stdin(), std::io::stdout()))
        }
        ["ssh-relay"] => dine_guest::ssh::relay(),
        ["guide", flags @ ..] => match guide_flags(flags) {
            Some((delegate, notify, orchestrator, previews)) => std::env::var_os("HOME")
                .ok_or_else(|| std::io::Error::other("HOME is not set"))
                .and_then(|h| {
                    dine_guest::guide::install(
                        std::path::Path::new(&h),
                        delegate,
                        notify,
                        orchestrator,
                        previews.as_ref(),
                    )
                }),
            None => return usage(),
        },
        ["session", "run", id, "--", cmd @ ..] if valid_session_id(id) && !cmd.is_empty() => {
            let argv: Vec<String> = cmd.iter().map(|s| s.to_string()).collect();
            session::run(id, &argv).map(|_| ())
        }
        ["session", "attach", id] if valid_session_id(id) => {
            UnixStream::connect(session::socket_path(id))
                .and_then(|s| bridge::stdio(s, OnEof::Shutdown))
        }
        ["session", "kill", id] if valid_session_id(id) => session::kill(id),
        ["session", "reap", id] if valid_session_id(id) => dine_guest::health::reap(id),
        ["health", ids @ ..] if ids.iter().all(|id| valid_session_id(id)) => {
            serde_json::to_writer(std::io::stdout(), &dine_guest::health::health(ids))
                .map_err(std::io::Error::other)
        }
        ["session", "end", id] if valid_session_id(id) => session::end(id),
        ["session", "screen", id] if valid_session_id(id) => {
            session::screen(id).map(|text| println!("{text}"))
        }
        ["session", "answer", id, source, harness_session, since] if valid_session_id(id) => {
            let (Some(source), Ok(since)) = (answer::Source::parse(source), since.parse()) else {
                return usage();
            };
            std::env::var_os("HOME")
                .ok_or_else(|| std::io::Error::other("HOME is not set"))
                .and_then(|h| {
                    let home = std::path::Path::new(&h);
                    answer::find(
                        home,
                        &dine_guest::run_dir(),
                        source,
                        id,
                        harness_session,
                        since,
                    )
                })
                .map(|a| print!("{}", a.unwrap_or_default()))
        }
        ["hook", "codex-notify", json] => session::codex_notify(json),
        ["session", "alive", id] if valid_session_id(id) => {
            return if session::alive(id) {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            };
        }
        // Claude Code's Notification hook: needs input only for a question.
        ["hook", "claude-notification"] => {
            let mut input = String::new();
            let _ = std::io::Read::read_to_string(&mut std::io::stdin(), &mut input);
            match dine_guest::claude::notification_needs_input(&input) {
                true => session::hook(AgentStatus::NeedsInput),
                false => Ok(()),
            }
        }
        // Claude Code's UserPromptSubmit hook: working, on the prompt in
        // the hook's JSON, which tells dined it took a message.
        // A prompt-submit hook never fails its agent: run outside a
        // session (the owner's own run of an agent whose hook dine put in
        // /etc) it does nothing.
        ["hook", "claude-prompt"] => {
            let input = hook_input();
            let _ = session::submitted(dine_guest::prompt::at(&input, "/prompt").as_deref());
            Ok(())
        }
        // Gemini CLI's BeforeAgent hook: the prompt as typed (`gemini`).
        ["hook", "gemini-prompt"] => {
            if let Some(p) = dine_guest::gemini::prompt(&hook_input()) {
                let _ = session::prompt_only("gemini", &p);
            }
            Ok(())
        }
        // Any agent's prompt-submit hook, extension or plugin, named `by`:
        // the prompt at that JSON pointer in what it hands on stdin, which
        // tells dined it took a message, when each `/pointer=value` holds.
        // No status: its other hooks, or its output, say it.
        ["hook", "prompt", by, pointer, conds @ ..] if pointer.starts_with('/') => {
            let input = hook_input();
            if conds.iter().all(|c| dine_guest::prompt::holds(&input, c))
                && let Some(p) = dine_guest::prompt::at(&input, pointer)
            {
                let _ = session::prompt_only(by, &p);
            }
            Ok(())
        }
        // Any other form (a config from another build): it fails no one,
        // as an agent may take a failed prompt hook as blocking the prompt.
        // It still reads what it was handed: gone before the agent wrote
        // it, it failed the agent's write ("Broken pipe").
        ["hook", "prompt", ..] => {
            let _ = hook_input();
            Ok(())
        }
        // Every harness's turn-end hook: done, waiting for the person, or
        // waiting for its own background work, from what it gives on stdin.
        ["hook", "idle"] => session::hook(dine_guest::turn_end::status(&hook_input())),
        // Pi's, from the extension dine gives it: its turn's last message
        // is in its session file for the folder it runs in.
        ["hook", "pi-idle"] => {
            let turn = std::env::var_os("HOME").zip(std::env::current_dir().ok());
            let status = turn.and_then(|(home, cwd)| {
                dine_guest::turn_end::pi(std::path::Path::new(&home), &cwd)
            });
            session::hook(status.unwrap_or(AgentStatus::Idle))
        }
        ["hook", status] => match parse_status(status) {
            Some(s) => session::hook(s),
            None => return usage(),
        },
        ["connect", port] => match port.parse::<u16>() {
            Ok(p) => TcpStream::connect(("127.0.0.1", p))
                .or_else(|_| TcpStream::connect(("::1", p)))
                .and_then(|s| bridge::stdio(s, OnEof::KeepOpen)),
            Err(_) => return usage(),
        },
        ["profile", "apply"] => apply_profile(),
        ["claude-trust", dirs @ ..] if !dirs.is_empty() => {
            let home =
                std::env::var_os("HOME").ok_or_else(|| std::io::Error::other("HOME is not set"));
            home.and_then(|h| dine_guest::claude::trust(std::path::Path::new(&h), dirs))
        }
        ["profile", "have"] => std::env::var_os("HOME")
            .ok_or_else(|| std::io::Error::other("HOME is not set"))
            .and_then(|h| dine_guest::profile::have(std::path::Path::new(&h)))
            .map(|h| println!("{}", serde_json::to_string(&h).expect("serializes"))),
        ["profile", "collect"] => std::env::var_os("HOME")
            .ok_or_else(|| std::io::Error::other("HOME is not set"))
            .and_then(|h| dine_guest::profile::collect(std::path::Path::new(&h)))
            .map(|l| println!("{}", serde_json::to_string(&l).expect("serializes"))),
        ["git", "changes", dir, name] => dine_guest::git::changes(std::path::Path::new(dir), name)
            .map(|c| println!("{}", serde_json::to_string(&c).expect("serializes"))),
        ["git", "diff", dir, path] => {
            dine_guest::git::diff(std::path::Path::new(dir), path).map(|d| print!("{d}"))
        }
        ["git", "branches"] => {
            let b = dine_guest::git::branches(std::path::Path::new("/workspace"));
            println!("{}", serde_json::to_string(&b).expect("serializes"));
            Ok(())
        }
        ["git", "unpushed", root] => {
            let r = dine_guest::git::unpushed(std::path::Path::new(root));
            println!("{}", serde_json::to_string(&r).expect("serializes"));
            Ok(())
        }
        ["ports"] => {
            println!(
                "{}",
                serde_json::to_string(&ports::report()).expect("serializes")
            );
            Ok(())
        }
        _ => return usage(),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("dine-guest: {e}");
            ExitCode::from(1)
        }
    }
}

/// What a hook was given on stdin: nothing from a terminal, and nothing
/// from a harness that leaves its stdin open, past a second.
fn hook_input() -> String {
    use std::io::IsTerminal;
    if std::io::stdin().is_terminal() {
        return String::new();
    }
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut input = String::new();
        let _ = std::io::Read::read_to_string(
            &mut std::io::Read::take(std::io::stdin(), 1 << 20),
            &mut input,
        );
        let _ = tx.send(input);
    });
    rx.recv_timeout(std::time::Duration::from_secs(1))
        .unwrap_or_default()
}

fn parse_status(s: &str) -> Option<AgentStatus> {
    match s {
        "working" => Some(AgentStatus::Working),
        "idle" => Some(AgentStatus::Idle),
        "needs_input" => Some(AgentStatus::NeedsInput),
        _ => None,
    }
}

fn usage() -> ExitCode {
    eprintln!("{USAGE}");
    ExitCode::from(2)
}

fn apply_profile() -> std::io::Result<()> {
    let home = std::env::var_os("HOME").ok_or_else(|| std::io::Error::other("HOME is not set"))?;
    let stdin = std::io::BufReader::new(std::io::stdin().lock());
    dine_guest::profile::apply_delivery(std::path::Path::new(&home), stdin)
}

/// Service ports as dined names them; `PORT=AT` listens on AT for PORT's
/// service (tests run several).
fn service_ports(ports: &[&str]) -> Option<Vec<(u16, u16)>> {
    ports
        .iter()
        .map(|p| match p.split_once('=') {
            Some((p, at)) => Some((p.parse().ok()?, at.parse().ok()?)),
            None => p.parse().ok().map(|p| (p, p)),
        })
        .collect()
}

/// `guide`'s flags: `--no-delegate`, `--no-notify`, and `--sandbox <id>`
/// with `--preview-domain <domain>` (both or neither). `None` for anything else.
fn guide_flags(flags: &[&str]) -> Option<(bool, bool, bool, Option<dine_guest::guide::Previews>)> {
    let (mut delegate, mut notify, mut orchestrator) = (true, true, false);
    let (mut sandbox, mut domain) = (None, None);
    let mut it = flags.iter();
    while let Some(f) = it.next() {
        match *f {
            "--no-delegate" => delegate = false,
            "--no-notify" => notify = false,
            "--orchestrator" => orchestrator = true,
            "--sandbox" => sandbox = Some(*it.next()?),
            "--preview-domain" => domain = Some(*it.next()?),
            _ => return None,
        }
    }
    let previews = match (sandbox, domain) {
        (None, None) => None,
        (Some(s), Some(d)) => Some(dine_guest::guide::Previews::new(s, d)?),
        _ => return None,
    };
    Some((delegate, notify, orchestrator, previews))
}
