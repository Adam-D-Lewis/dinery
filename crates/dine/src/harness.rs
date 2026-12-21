//! Command lines for each harness, from the preset table.

use crate::presets::{self, Preset, Prompt, Resume};
use dine_proto::Harness;

/// The ready preset a harness runs; `None` for a command line.
pub fn preset(h: &Harness) -> anyhow::Result<Option<&'static Preset>> {
    let Some(id) = h.preset_id() else {
        return Ok(None);
    };
    let p = presets::find(id).ok_or_else(|| anyhow::anyhow!("no agent preset named {id:?}"))?;
    if let Some(why) = p.not_ready_on(crate::sandbox::Arch::here()) {
        anyhow::bail!("{} cannot be started yet: {why}", p.name);
    }
    Ok(Some(p))
}

/// What a custom agent sets on top of its harness: the model it starts on,
/// instructions for its system prompt, and how hard it thinks.
#[derive(Debug, Clone, Copy, Default)]
pub struct Tune<'a> {
    pub model: Option<&'a str>,
    pub instructions: Option<&'a str>,
    /// `low`, `medium`, `high`, `xhigh` or `max` (not Codex). `None`: the
    /// harness's default, for Claude Code `high` (`effortLevel` in its
    /// managed settings).
    pub effort: Option<&'a str>,
}

/// The efforts every harness that takes one knows (`claude --help`,
/// `pi --help`, Codex's `model_reasoning_effort`); `max` is not Codex's.
pub const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// Where effort `e` goes for preset `id`: in front of the command, as
/// Claude Code's `CLAUDE_CODE_EFFORT_LEVEL` (it outranks settings and
/// holds through the resume script), or as flags.
fn effort_args(id: Option<&str>, e: &str) -> anyhow::Result<(Vec<String>, Vec<String>)> {
    if !EFFORTS.contains(&e) {
        anyhow::bail!("{e:?} is not an effort: {}", EFFORTS.join(", "));
    }
    Ok(match id {
        Some("claude") => (
            strings(&["env", &format!("CLAUDE_CODE_EFFORT_LEVEL={e}")]),
            vec![],
        ),
        Some("codex") if e != "max" => (
            vec![],
            strings(&["-c", &format!("model_reasoning_effort=\"{e}\"")]),
        ),
        Some("pi") => (vec![], strings(&["--thinking", e])),
        Some("codex") => anyhow::bail!("Codex has no effort max; use xhigh"),
        _ => anyhow::bail!(
            "this agent cannot be given an effort; only Claude Code, Codex and Pi can"
        ),
    })
}

/// The flags a preset takes a model and system-prompt text with, as each
/// CLI documents them (`claude --help`, `codex --help`, `pi --help`).
fn tune_flags(id: &str) -> (Option<&'static str>, Option<&'static str>) {
    match id {
        "claude" | "pi" => (Some("--model"), Some("--append-system-prompt")),
        "codex" => (Some("--model"), None),
        _ => (None, None),
    }
}

/// The flags for `t`, and the prompt with the instructions in front when
/// the harness has no system-prompt flag.
fn tuned(
    h: &Harness,
    prompt: Option<&str>,
    t: &Tune,
) -> anyhow::Result<(Vec<String>, Option<String>)> {
    let (model_flag, system_flag) = h.preset_id().map_or((None, None), tune_flags);
    let mut flags = Vec::new();
    if let Some(e) = t.effort {
        flags.extend(effort_args(h.preset_id(), e)?.1);
    }
    if let Some(m) = t.model {
        let Some(f) = model_flag else {
            anyhow::bail!("this agent cannot be given a model; only Claude Code, Codex and Pi can");
        };
        let m = crate::models::launch_model(h.preset_id(), m);
        flags.extend([f.to_owned(), m.to_owned()]);
    }
    let prompt = match (t.instructions, system_flag) {
        (Some(i), Some(f)) => {
            flags.extend([f.to_owned(), i.to_owned()]);
            prompt.map(str::to_owned)
        }
        (Some(i), None) => Some(match prompt {
            Some(p) => format!("{i}\n\n{p}"),
            None => i.to_owned(),
        }),
        (None, _) => prompt.map(str::to_owned),
    };
    Ok((flags, prompt))
}

pub fn launch_argv(
    h: &Harness,
    prompt: Option<&str>,
    session_id: &str,
) -> anyhow::Result<Vec<String>> {
    launch_argv_with(h, prompt, session_id, &Tune::default())
}

pub fn launch_argv_with(
    h: &Harness,
    prompt: Option<&str>,
    session_id: &str,
    tune: &Tune,
) -> anyhow::Result<Vec<String>> {
    let (flags, prompt) = tuned(h, prompt, tune)?;
    let prompt = prompt.as_deref();
    let Some(p) = preset(h)? else {
        let Harness::Command { line } = h else {
            unreachable!("only a command line has no preset")
        };
        let mut argv = command(line);
        argv.extend(prompt.map(str::to_owned));
        return Ok(argv);
    };
    let mut argv = env_prefix(h, tune)?;
    argv.extend(fill(p.launch, session_id));
    argv.extend(flags);
    if let Some(text) = prompt {
        match p.prompt {
            Prompt::DashDash => argv.push("--".into()),
            Prompt::Flag(f) => argv.push(f.into()),
            Prompt::Last => {}
            Prompt::Unsupported => anyhow::bail!(
                "{} cannot start with a prompt; start it without one and type the prompt into its terminal",
                p.name
            ),
        }
        argv.push(text.to_owned());
    }
    Ok(login(argv))
}

/// Refuses, before anything starts, an agent that could never launch.
pub fn check(h: &Harness, prompt: Option<&str>, tune: &Tune) -> anyhow::Result<()> {
    launch_argv_with(h, prompt, "check", tune).map(drop)
}

/// Restarts the agent's last session after a sandbox restart or reboot.
pub fn resume_argv(
    h: &Harness,
    session_id: &str,
    prompt: Option<&str>,
) -> anyhow::Result<Vec<String>> {
    resume_argv_with(h, session_id, prompt, &Tune::default())
}

/// The same, keeping the model and system prompt it started with.
pub fn resume_argv_with(
    h: &Harness,
    session_id: &str,
    prompt: Option<&str>,
    tune: &Tune,
) -> anyhow::Result<Vec<String>> {
    let Some(p) = preset(h)? else {
        // A command line starts over, as it always did, without a prompt.
        let (flags, _) = tuned(h, None, tune)?;
        debug_assert!(flags.is_empty(), "a command line takes no flags");
        return launch_argv(h, None, session_id);
    };
    let (flags, _) = tuned(h, None, tune)?;
    let mut argv = env_prefix(h, tune)?;
    argv.extend(match p.resume {
        Resume::Argv(a) => {
            let mut argv = fill(a, session_id);
            argv.extend(flags);
            argv
        }
        Resume::Script(s) => {
            let mut argv = strings(&["sh", "-c", s, "dine", session_id]);
            argv.extend(prompt.map(str::to_owned));
            argv
        }
        Resume::None => {
            let mut argv = fill(p.launch, session_id);
            argv.extend(flags);
            argv
        }
    });
    Ok(login(argv))
}

/// What goes in front of the agent's command: an environment variable
/// that tunes it, run through `env`.
fn env_prefix(h: &Harness, t: &Tune) -> anyhow::Result<Vec<String>> {
    match t.effort {
        Some(e) => Ok(effort_args(h.preset_id(), e)?.0),
        None => Ok(vec![]),
    }
}

fn fill(argv: &[&str], session_id: &str) -> Vec<String> {
    argv.iter()
        .map(|a| a.replace("{session}", session_id))
        .collect()
}

/// Runs `argv` from a login shell, as a command line runs, so the agent
/// gets the environment /etc/profile.d sets: the base image's Rust, Go and
/// mise shims on PATH. The process that execs it only has the image's PATH.
fn login(argv: Vec<String>) -> Vec<String> {
    let mut out = strings(&["sh", "-lc", "exec \"$@\"", "dine"]);
    out.extend(argv);
    out
}

/// The prompt goes in as `"$@"`, never into the shell text.
fn command(line: &str) -> Vec<String> {
    strings(&["sh", "-lc", &format!("exec {line} \"$@\""), "dine"])
}

fn strings(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}
