//! SSH for sandboxes, brokered by dined. The sandbox's `ssh` sends only a
//! destination and a command; dined picks the granted key whose hosts name
//! that destination and makes the connection itself, on the host, with
//! OpenSSH's `ssh` fed by an agent socket only it can reach (`ssh_agent`)
//! and the host keys pinned for the key. The command's stdin, stdout and
//! stderr are the only bytes that cross into the sandbox: the private key,
//! every signature and the session's own keys stay in dined's processes.
//!
//! What passes is deliberately small (`Invocation::parse`): no `-o`
//! options that run or forward anything, no port or agent forwarding, no
//! config files, identities or jump hosts.

use crate::ssh_agent::{Grant, Session as AgentSession, Use, answer};
use crate::ssh_key::{PrivateKey, parse_public_line};
use crate::vault::Credential;
use dine_proto::ssh::{KnownHost, SshHost};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// What the sandbox asked `ssh` for.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Invocation {
    pub user: Option<String>,
    pub host: String,
    pub port: Option<u16>,
    /// `-t`: a terminal on the remote side.
    pub tty: bool,
    /// `-n`: no stdin.
    pub no_stdin: bool,
    pub command: Vec<String>,
}

/// `-o` options taken and ignored: dined sets every option itself.
const HARMLESS_OPTIONS: &[&str] = &[
    "sendenv",
    "serveraliveinterval",
    "serveralivecountmax",
    "connecttimeout",
    "batchmode",
    "stricthostkeychecking",
    "loglevel",
    "compression",
];

impl Invocation {
    /// Reads `ssh`'s arguments, refusing every option that is not a
    /// destination, port, user, terminal or one of the harmless `-o`s.
    pub fn parse(args: &[String]) -> Result<Invocation, String> {
        let refuse = |a: &str| {
            Err(format!(
                "dine's ssh does not take {a}: it logs in with the sandbox's granted SSH keys, without forwarding, config files, identities or jump hosts. Use: ssh [-p port] [-t] user@host [command]"
            ))
        };
        let (mut user, mut port, mut tty, mut no_stdin) = (None, None, false, false);
        let mut it = args.iter().peekable();
        let mut dest = None;
        while let Some(a) = it.next() {
            if a == "--" {
                dest = it.next();
                break;
            }
            let Some(opts) = a.strip_prefix('-').filter(|o| !o.is_empty()) else {
                dest = Some(a);
                break;
            };
            for (i, c) in opts.char_indices() {
                match c {
                    'p' | 'l' | 'o' => {
                        let rest = &opts[i + 1..];
                        let v = match rest {
                            "" => it
                                .next()
                                .cloned()
                                .ok_or_else(|| format!("-{c} needs a value"))?,
                            r => r.to_owned(),
                        };
                        match c {
                            'p' => {
                                port = Some(
                                    v.parse::<u16>()
                                        .ok()
                                        .filter(|p| *p > 0)
                                        .ok_or_else(|| format!("{v:?} is not a port"))?,
                                )
                            }
                            'l' => user = Some(v),
                            _ => {
                                let name = v
                                    .split(['=', ' '])
                                    .next()
                                    .unwrap_or("")
                                    .to_ascii_lowercase();
                                if !HARMLESS_OPTIONS.contains(&name.as_str()) {
                                    return refuse(&format!("-o {v}"));
                                }
                            }
                        }
                        break;
                    }
                    't' => tty = true,
                    'n' => no_stdin = true,
                    'T' | 'q' | '4' | '6' | 'x' | 'a' | 'C' | 'v' | 'k' => {}
                    _ => return refuse(&format!("-{c}")),
                }
            }
        }
        let dest = dest.ok_or("ssh needs a destination: ssh user@host [command]")?;
        if dest.starts_with('-') {
            return refuse(dest);
        }
        let (u, host) = match dest.rsplit_once('@') {
            Some((u, h)) => (Some(u.to_owned()), h),
            None => (None, dest.as_str()),
        };
        if let Some(u) = u {
            user = Some(u);
        }
        let parsed: SshHost = match &user {
            Some(u) => format!("{u}@{host}").parse()?,
            None => host.parse()?,
        };
        let v6 = host.parse::<std::net::Ipv6Addr>().is_ok();
        let host = parsed
            .concrete()
            .filter(|_| parsed.port == 22 && (v6 || !host.contains(':')))
            .ok_or_else(|| format!("{host:?} is not one host: name it, with -p for a port"))?;
        Ok(Invocation {
            user,
            host,
            port,
            tty,
            no_stdin,
            command: it.cloned().collect(),
        })
    }
}

/// Where a login goes, and with which key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub credential: String,
    pub user: String,
    pub host: String,
    pub port: u16,
}

/// The granted key (among `keys`, the sandbox's SSH key credentials) whose
/// hosts allow this login, and as whom.
pub fn route(inv: &Invocation, keys: &[Credential]) -> Result<Target, String> {
    let port = inv.port.unwrap_or(22);
    let mut wants_user = false;
    for c in keys {
        let Some(k) = &c.ssh else { continue };
        for h in k.hosts.iter().filter_map(|h| h.parse::<SshHost>().ok()) {
            let Some(user) = inv.user.clone().or_else(|| h.user.clone()) else {
                wants_user |= h.matches("", &inv.host, port);
                continue;
            };
            if h.matches(&user, &inv.host, port) {
                return Ok(Target {
                    credential: c.name.clone(),
                    user,
                    host: inv.host.clone(),
                    port,
                });
            }
        }
    }
    let at = match (&inv.user, port) {
        (Some(u), 22) => format!("{u}@{}", inv.host),
        (Some(u), p) => format!("{u}@{}:{p}", inv.host),
        (None, 22) => inv.host.clone(),
        (None, p) => format!("{}:{p}", inv.host),
    };
    if wants_user {
        return Err(format!(
            "name the user to log in to {at} as: ssh user@{}",
            inv.host
        ));
    }
    Err(format!(
        "no SSH key granted to this sandbox may log in to {at}; see each key's hosts in Settings > Credentials"
    ))
}

/// The host keys `host` offers on `port`, read from this machine with
/// `ssh-keyscan` (Ed25519 and ECDSA P-256), as `type base64` lines.
pub async fn scan(host: &str, port: u16) -> Result<Vec<String>, String> {
    let checked: SshHost = host.parse()?;
    let host = checked.concrete().ok_or("only one host can be scanned")?;
    let out = tokio::process::Command::new(tool("DINE_SSH_KEYSCAN", "ssh-keyscan"))
        .args([
            "-T",
            "5",
            "-t",
            "ed25519,ecdsa",
            "-p",
            &port.to_string(),
            "--",
            &host,
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .await
        .map_err(|e| format!("ssh-keyscan: {e}"))?;
    let mut keys: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            let (_, kind, b64) = (f.next()?, f.next()?, f.next()?);
            let line = format!("{kind} {b64}");
            parse_public_line(&line).map(|_| line)
        })
        .collect();
    keys.sort_by_key(|k| !k.starts_with("ssh-ed25519"));
    keys.dedup();
    if keys.is_empty() {
        return Err(format!(
            "{host} did not answer with an Ed25519 or ECDSA host key on port {port} from this machine"
        ));
    }
    Ok(keys)
}

fn tool(var: &str, default: &str) -> PathBuf {
    std::env::var_os(var).map_or_else(|| default.into(), PathBuf::from)
}

/// Runs brokered logins, each with its own agent socket and known_hosts
/// file in `dir` (made 0700), removed when the login ends.
pub struct Broker {
    dir: PathBuf,
}

/// One running login: its command's streams, and its end.
pub struct Login {
    pub stdin: Option<tokio::process::ChildStdin>,
    pub stdout: Option<tokio::process::ChildStdout>,
    pub stderr: Option<tokio::process::ChildStderr>,
    child: tokio::process::Child,
    agent: tokio::task::JoinHandle<()>,
    uses: Arc<Mutex<Vec<Use>>>,
    files: Vec<PathBuf>,
}

/// How a login ended: the remote command's exit code (255 when ssh
/// itself failed), and the signatures it asked for.
#[derive(Debug, Clone)]
pub struct Ended {
    pub code: i32,
    pub refused: Option<String>,
    pub uses: Vec<Use>,
}

impl Login {
    /// Waits for the connection to end.
    pub async fn exit(&mut self) {
        let _ = self.child.wait().await;
    }

    /// Kills the connection.
    pub fn kill(&mut self) {
        let _ = self.child.start_kill();
    }

    pub async fn wait(mut self) -> std::io::Result<Ended> {
        let st = self.child.wait().await?;
        Ok(self.finish(st.code().unwrap_or(255)))
    }

    fn finish(&mut self, code: i32) -> Ended {
        self.agent.abort();
        for f in &self.files {
            let _ = std::fs::remove_file(f);
        }
        let uses = std::mem::take(&mut *self.uses.lock().unwrap());
        Ended {
            code,
            refused: uses.iter().rev().find_map(|u| u.refused.clone()),
            uses,
        }
    }
}

impl Drop for Login {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
        self.agent.abort();
        for f in &self.files {
            let _ = std::fs::remove_file(f);
        }
    }
}

impl Broker {
    pub fn new(dir: PathBuf) -> Broker {
        Broker { dir }
    }

    fn private_dir(&self) -> std::io::Result<&Path> {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.dir)?;
        std::fs::set_permissions(&self.dir, std::fs::Permissions::from_mode(0o700))?;
        Ok(&self.dir)
    }

    /// Starts the login `target` with SSH key credential `cred`, which must
    /// have a pinned host key for the target.
    pub async fn start(
        &self,
        target: &Target,
        cred: &Credential,
        inv: &Invocation,
    ) -> anyhow::Result<Login> {
        let k = cred
            .ssh
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("{} is not an SSH key", cred.name))?;
        let pinned: Vec<&KnownHost> = k
            .known_hosts
            .iter()
            .filter(|h| h.host == target.host && h.port == target.port)
            .collect();
        if pinned.is_empty() {
            anyhow::bail!("no host key is pinned for {}:{}", target.host, target.port);
        }
        let dir = self.private_dir()?;
        let mut tag = [0u8; 12];
        getrandom::fill(&mut tag)?;
        let tag = data_encoding::HEXLOWER.encode(&tag);
        let sock = dir.join(format!("{tag}.agent"));
        let known = dir.join(format!("{tag}.known"));
        let entry = match target.port {
            22 => target.host.clone(),
            p => format!("[{}]:{p}", target.host),
        };
        let lines: String = pinned
            .iter()
            .map(|h| format!("{entry} {}\n", h.key))
            .collect();
        std::fs::write(&known, lines)?;
        let listener = tokio::net::UnixListener::bind(&sock)?;
        let grant = Arc::new(vec![Grant {
            credential: cred.name.clone(),
            key: PrivateKey::from_value(&cred.value)?,
            hosts: k.hosts.iter().filter_map(|h| h.parse().ok()).collect(),
            known_hosts: pinned.into_iter().cloned().collect(),
        }]);
        let uses: Arc<Mutex<Vec<Use>>> = Arc::default();
        let agent = tokio::spawn(serve_agent(listener, grant, uses.clone()));
        let opt = |o: String| ["-o".to_string(), o];
        let mut cmd = tokio::process::Command::new(tool("DINE_SSH", "ssh"));
        cmd.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", dir)
            .arg("-F")
            .arg("/dev/null");
        for o in [
            "BatchMode=yes".to_string(),
            "StrictHostKeyChecking=yes".into(),
            format!("UserKnownHostsFile={}", known.display()),
            "GlobalKnownHostsFile=/dev/null".into(),
            "UpdateHostKeys=no".into(),
            format!("IdentityAgent={}", sock.display()),
            "IdentityFile=none".into(),
            "ForwardAgent=no".into(),
            "ForwardX11=no".into(),
            "ClearAllForwardings=yes".into(),
            "PermitLocalCommand=no".into(),
            "ProxyCommand=none".into(),
            "ControlMaster=no".into(),
            "ControlPath=none".into(),
            // No `~C` command line: OpenSSH before 9.2 adds forwards through it.
            "EscapeChar=none".into(),
            "ConnectTimeout=15".into(),
            "ServerAliveInterval=30".into(),
        ] {
            cmd.args(opt(o));
        }
        cmd.args(["-p", &target.port.to_string(), "-l", &target.user])
            .arg(if inv.tty { "-tt" } else { "-T" })
            .arg("--")
            .arg(&target.host)
            .args(&inv.command)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = cmd.spawn()?;
        Ok(Login {
            stdin: child.stdin.take(),
            stdout: child.stdout.take(),
            stderr: child.stderr.take(),
            child,
            agent,
            uses,
            files: vec![sock, known],
        })
    }
}

/// The agent for one login: only that login's ssh connects to it.
async fn serve_agent(
    l: tokio::net::UnixListener,
    grants: Arc<Vec<Grant>>,
    uses: Arc<Mutex<Vec<Use>>>,
) {
    loop {
        let mut c = match l.accept().await {
            Ok((c, _)) => c,
            Err(e) => {
                crate::accept::after_error("an SSH agent", &e).await;
                continue;
            }
        };
        let (grants, uses) = (grants.clone(), uses.clone());
        tokio::spawn(async move {
            let mut s = AgentSession::default();
            loop {
                let mut len = [0u8; 4];
                if c.read_exact(&mut len).await.is_err() {
                    return;
                }
                let len = u32::from_be_bytes(len) as usize;
                if len > 256 * 1024 {
                    return;
                }
                let mut msg = vec![0u8; len];
                if c.read_exact(&mut msg).await.is_err() {
                    return;
                }
                let (reply, used) = answer(&mut s, &grants, &msg);
                if let Some(u) = used {
                    uses.lock().unwrap().push(u);
                }
                let mut out = (reply.len() as u32).to_be_bytes().to_vec();
                out.extend(reply);
                if c.write_all(&out).await.is_err() {
                    return;
                }
            }
        });
    }
}
