//! `dine-guest health ID...`: what dined's watchdog needs to tell a live
//! agent from a stalled or vanished one, and to see the kernel's OOM kills.
//! `dine-guest session reap ID`: ends what a session whose server is gone
//! left running, so the id can start again without two harnesses on one
//! conversation.

use dine_proto::AttachHello;
use dine_proto::health::{GuestHealth, OomKill, SessionHealth};
use dine_proto::term::{TermDecoder, TermFrame};
use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

/// The OOM kills in kernel log records (`/dev/kmsg` lines:
/// `prio,seq,usec,flags;message`), oldest first.
pub fn oom_kills(records: &str) -> Vec<OomKill> {
    records
        .lines()
        .filter_map(|line| {
            let (head, msg) = line.split_once(';')?;
            let seq = head.split(',').nth(1)?.parse().ok()?;
            let rest = msg.split_once("Killed process ")?.1;
            let (pid, rest) = rest.split_once(" (")?;
            let name = rest.rsplit_once(')')?.0;
            Some(OomKill {
                seq,
                pid: pid.parse().ok()?,
                name: name.to_owned(),
            })
        })
        .collect()
}

/// CPU time, in ms, of every process in session `sid` (as `/proc` shows
/// them under `proc`), counting the children each has reaped.
pub fn session_cpu_ms(proc: &Path, sid: i32, ticks_per_sec: u64) -> u64 {
    let Ok(dir) = std::fs::read_dir(proc) else {
        return 0;
    };
    let ticks: u64 = dir
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| n.parse::<u32>().is_ok())
        })
        .filter_map(|e| std::fs::read_to_string(e.path().join("stat")).ok())
        .filter_map(|stat| {
            // Fields after the command name, which may hold spaces and parens.
            let f: Vec<&str> = stat.rsplit_once(')')?.1.split_whitespace().collect();
            // state ppid pgrp session ... utime(11) stime cutime cstime
            (f.get(3)?.parse::<i32>().ok()? == sid).then(|| {
                f[11..15]
                    .iter()
                    .filter_map(|v| v.parse::<u64>().ok())
                    .sum::<u64>()
            })
        })
        .sum();
    ticks * 1000 / ticks_per_sec.max(1)
}

/// Everything the guest kernel's log still holds, as records.
fn kernel_log() -> String {
    use std::os::unix::fs::OpenOptionsExt;
    let Ok(mut f) = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32)
        .open("/dev/kmsg")
    else {
        return String::new();
    };
    let (mut out, mut buf) = (String::new(), vec![0u8; 8192]);
    // One record per read. Records overwritten while reading fail with
    // EPIPE once; the end fails with EAGAIN.
    for _ in 0..100_000 {
        match f.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                out.push_str(&String::from_utf8_lossy(&buf[..n]));
                if !out.ends_with('\n') {
                    out.push('\n');
                }
            }
            Err(e) if e.raw_os_error() == Some(rustix::io::Errno::PIPE.raw_os_error()) => {}
            Err(_) => break,
        }
    }
    out
}

/// Asks a session's server how it is.
fn probe(id: &str) -> Option<dine_proto::health::Probe> {
    let mut sock = UnixStream::connect(crate::session::socket_path(id)).ok()?;
    let hello = AttachHello {
        interactive: false,
        cols: 0,
        rows: 0,
        activity: false,
        proofs: false,
        from: None,
    };
    sock.write_all(&TermFrame::Hello(hello).encode()).ok()?;
    sock.write_all(&TermFrame::Probe.encode()).ok()?;
    sock.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    let (mut dec, mut buf) = (TermDecoder::default(), [0u8; 4096]);
    loop {
        while let Some(f) = dec.next_frame().ok()? {
            if let TermFrame::Probed(p) = f {
                return Some(p);
            }
        }
        match sock.read(&mut buf) {
            Ok(0) | Err(_) => return None,
            Ok(n) => dec.push(&buf[..n]),
        }
    }
}

/// One process of the guest, as `/proc` shows it.
struct Proc {
    pid: i32,
    ppid: i32,
    cmd: String,
    /// CPU time used, its reaped children's included, in clock ticks.
    ticks: u64,
}

/// Every live process carrying `DINE_SESSION=<id>`: what session `id`
/// started, wherever it moved since (another process group or session,
/// reparented to init).
fn session_procs(proc: &Path, id: &str) -> Vec<Proc> {
    let mark = format!("DINE_SESSION={id}");
    let me = std::process::id() as i32;
    let Ok(dir) = std::fs::read_dir(proc) else {
        return Vec::new();
    };
    dir.flatten()
        .filter_map(|e| {
            let pid: i32 = e.file_name().to_str()?.parse().ok()?;
            if pid == me {
                return None;
            }
            let env = std::fs::read(e.path().join("environ")).ok()?;
            if !env.split(|b| *b == 0).any(|kv| kv == mark.as_bytes()) {
                return None;
            }
            let stat = std::fs::read_to_string(e.path().join("stat")).ok()?;
            let f: Vec<&str> = stat.rsplit_once(')')?.1.split_whitespace().collect();
            // A zombie has ended; it waits only to be reaped.
            if f.first() == Some(&"Z") {
                return None;
            }
            let ppid = f.get(1)?.parse().ok()?;
            // utime stime cutime cstime
            let ticks = f
                .get(11..15)?
                .iter()
                .filter_map(|v| v.parse::<u64>().ok())
                .sum();
            let cmd = std::fs::read(e.path().join("cmdline"))
                .ok()?
                .split(|b| *b == 0)
                .filter(|a| !a.is_empty())
                .map(|a| String::from_utf8_lossy(a).into_owned())
                .collect::<Vec<_>>()
                .join(" ");
            Some(Proc {
                pid,
                ppid,
                cmd,
                ticks,
            })
        })
        .collect()
}

/// What identifies each MCP server the agent's harness starts: the first
/// argument of its configured command (the package or script), or the
/// command's own name when it has none. Read from Claude Code's
/// `~/.claude.json` (every `mcpServers`, its own and each project's),
/// Google Antigravity's `~/.gemini/config/mcp_config.json` and Codex's
/// `~/.codex/config.toml`.
fn mcp_marks() -> Vec<String> {
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    let mut marks = Vec::new();
    fn walk(v: &serde_json::Value, marks: &mut Vec<String>) {
        match v {
            serde_json::Value::Object(o) => {
                for (k, v) in o {
                    if k == "mcpServers"
                        && let Some(servers) = v.as_object()
                    {
                        for s in servers.values() {
                            let arg = s["args"]
                                .as_array()
                                .and_then(|a| a.first())
                                .and_then(|a| a.as_str());
                            let cmd = s["command"].as_str();
                            if let Some(m) = arg.or(cmd) {
                                marks.push(m.to_owned());
                            }
                        }
                    } else {
                        walk(v, marks);
                    }
                }
            }
            serde_json::Value::Array(a) => a.iter().for_each(|v| walk(v, marks)),
            _ => {}
        }
    }
    // Claude Code's, and Google Antigravity's (agy starts the servers of
    // its own config as soon as it starts), in the same shape.
    for config in [".claude.json", ".gemini/config/mcp_config.json"] {
        if let Ok(t) = std::fs::read_to_string(home.join(config))
            && let Ok(v) = serde_json::from_str::<serde_json::Value>(&t)
        {
            walk(&v, &mut marks);
        }
    }
    // Codex: `command = "x"` and `args = ["y", ...]` under [mcp_servers.*].
    if let Ok(t) = std::fs::read_to_string(home.join(".codex/config.toml")) {
        let (mut in_mcp, mut cmd) = (false, None::<String>);
        let quoted = |s: &str| s.split('"').nth(1).map(str::to_owned);
        for l in t.lines().map(str::trim) {
            if l.starts_with('[') {
                if let Some(c) = cmd.take() {
                    marks.push(c);
                }
                in_mcp = l.starts_with("[mcp_servers.");
            } else if in_mcp && l.starts_with("command") {
                cmd = quoted(l);
            } else if in_mcp
                && l.starts_with("args")
                && let Some(a) = quoted(l)
            {
                cmd = Some(a);
            }
        }
        if let Some(c) = cmd {
            marks.push(c);
        }
    }
    marks.retain(|m| !m.is_empty());
    marks
}

/// The work session `id`'s program `program` left running (or runs as a
/// tool): every process of the session but the program and its MCP servers
/// (each child of the program whose processes run a configured server, with
/// everything below it).
pub struct Busy {
    /// Each process, as "pid command line".
    pub procs: Vec<String>,
    /// The CPU time they used so far.
    pub cpu_ms: u64,
    /// The bytes they wrote so far (`wchar`: files, pipes, terminals).
    pub io: u64,
}

pub fn busy_work(proc: &Path, id: &str, program: i32, ticks_per_sec: u64) -> Busy {
    let procs = session_procs(proc, id);
    let marks = mcp_marks();
    let below = |root: i32| -> Vec<i32> {
        let mut out = vec![root];
        let mut i = 0;
        while i < out.len() {
            let p = out[i];
            out.extend(procs.iter().filter(|x| x.ppid == p).map(|x| x.pid));
            i += 1;
        }
        out
    };
    let mut spared = vec![program];
    // A harness starts an MCP server itself; a shell under it is a command
    // it runs (Claude Code's Bash tool), whatever runs inside.
    let shell = |cmd: &str| {
        let argv0 = cmd.split(' ').next().unwrap_or("");
        matches!(
            argv0.rsplit('/').next().unwrap_or(""),
            "sh" | "bash" | "zsh" | "dash" | "fish" | "-sh" | "-bash" | "-zsh"
        )
    };
    for child in procs.iter().filter(|p| p.ppid == program && !shell(&p.cmd)) {
        let tree = below(child.pid);
        let serves = procs
            .iter()
            .filter(|p| tree.contains(&p.pid))
            .any(|p| marks.iter().any(|m| p.cmd.contains(m.as_str())));
        if serves {
            spared.extend(tree);
        }
    }
    let work: Vec<&Proc> = procs.iter().filter(|p| !spared.contains(&p.pid)).collect();
    let ticks: u64 = work.iter().map(|p| p.ticks).sum();
    Busy {
        procs: work
            .iter()
            .map(|p| format!("{} {}", p.pid, p.cmd))
            .collect(),
        cpu_ms: ticks * 1000 / ticks_per_sec.max(1),
        io: work.iter().map(|p| written(proc, p.pid)).sum(),
    }
}

/// What process `pid` wrote so far, from its `io` (`wchar`); 0 unreadable.
fn written(proc: &Path, pid: i32) -> u64 {
    std::fs::read_to_string(proc.join(pid.to_string()).join("io"))
        .ok()
        .and_then(|io| {
            io.lines()
                .find_map(|l| l.strip_prefix("wchar:"))
                .and_then(|v| v.trim().parse().ok())
        })
        .unwrap_or(0)
}

/// This program's build: the SHA-256 of the binary it was started from,
/// hex, read once. A binary replaced on disk since does not change it.
pub fn own_build() -> Option<String> {
    use sha2::Digest;
    static BUILD: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    BUILD
        .get_or_init(|| {
            let bytes = std::fs::read("/proc/self/exe").ok()?;
            Some(
                sha2::Sha256::digest(bytes)
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect(),
            )
        })
        .clone()
}

pub fn health(ids: &[&str]) -> GuestHealth {
    // USER_HZ, the unit of /proc times: 100 on every Linux architecture
    // dine runs on, whatever the kernel's own tick.
    let ticks = 100;
    let sessions = ids
        .iter()
        .map(|id| {
            let h = match probe(id) {
                // An older server drops the probe it does not know.
                None if crate::session::alive(id) => SessionHealth {
                    server: true,
                    ..SessionHealth::default()
                },
                None => SessionHealth::default(),
                Some(p) => {
                    let busy = p
                        .pid
                        .map(|pid| busy_work(Path::new("/proc"), id, pid, ticks));
                    SessionHealth {
                        server: true,
                        pid: p.pid,
                        exit: p.exit,
                        quiet_ms: Some(p.quiet_ms),
                        cpu_ms: p
                            .pid
                            .map(|pid| session_cpu_ms(Path::new("/proc"), pid, ticks)),
                        guest: p.guest,
                        busy_cpu_ms: busy.as_ref().map(|b| b.cpu_ms),
                        busy_io: busy.as_ref().map(|b| b.io),
                        busy: busy.map(|b| b.procs),
                    }
                }
            };
            (id.to_string(), h)
        })
        .collect();
    GuestHealth {
        boot: std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
            .unwrap_or_default()
            .trim()
            .to_owned(),
        oom_kills: oom_kills(&kernel_log()),
        sessions,
        guest: own_build(),
    }
}

/// SIGKILLs every process started in session `id` (they carry
/// `DINE_SESSION=id`) and removes its socket. Refuses while its server
/// answers: that one is ended with `session kill` and `session end`.
pub fn reap(id: &str) -> io::Result<()> {
    if crate::session::alive(id) {
        return Err(io::Error::other(format!("session {id} is running")));
    }
    let me = std::process::id().to_string();
    let mark = format!("DINE_SESSION={id}");
    for e in std::fs::read_dir("/proc")?.flatten() {
        let name = e.file_name();
        let Some(pid) = name.to_str().filter(|n| *n != me) else {
            continue;
        };
        let Ok(pid) = pid.parse::<i32>() else {
            continue;
        };
        let env = std::fs::read(e.path().join("environ")).unwrap_or_default();
        if env.split(|b| *b == 0).any(|kv| kv == mark.as_bytes())
            && let Some(p) = rustix::process::Pid::from_raw(pid)
        {
            let _ = rustix::process::kill_process(p, rustix::process::Signal::KILL);
        }
    }
    match std::fs::remove_file(crate::session::socket_path(id)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}
