//! SSH keys: fleet credentials whose private key stays on the control
//! plane. A sandbox granted one gets an agent socket; dined signs only for
//! logins to the key's hosts.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::net::IpAddr;
use std::str::FromStr;

/// The most hosts one key takes.
pub const MAX_SSH_HOSTS: usize = 64;

/// Where an SSH key may be used: `[user@]host[:port]`, the host a name
/// (`*.lab.example.com` for its subdomains), an address or a CIDR range.
/// Port 22 unless given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshHost {
    pub user: Option<String>,
    pub target: Target,
    pub port: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Name(String),
    Ip(IpAddr),
    Net(IpAddr, u8),
}

impl FromStr for SshHost {
    type Err = String;

    fn from_str(s: &str) -> Result<SshHost, String> {
        let bad = || {
            format!(
                "{s:?} is not an SSH host: use [user@]host[:port], the host a name such as lab.example.com, an address or a range such as 10.0.0.0/24"
            )
        };
        let t = s.trim();
        let (user, rest) = match t.split_once('@') {
            Some((u, r)) => {
                let ok = !u.is_empty()
                    && u.len() <= 32
                    && u.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                    && !u.starts_with('-');
                if !ok {
                    return Err(bad());
                }
                (Some(u.to_owned()), r)
            }
            None => (None, t),
        };
        // [v6]:port, v6 alone (more than one colon), or name/v4[:port].
        let (host, port) = if let Some(r) = rest.strip_prefix('[') {
            let (h, after) = r.split_once(']').ok_or_else(bad)?;
            let port = match after {
                "" => None,
                p => Some(p.strip_prefix(':').ok_or_else(bad)?),
            };
            (h, port)
        } else if rest.matches(':').count() > 1 {
            (rest, None)
        } else {
            match rest.split_once(':') {
                Some((h, p)) => (h, Some(p)),
                None => (rest, None),
            }
        };
        let port = match port {
            None => 22,
            Some(p) => p.parse::<u16>().ok().filter(|p| *p > 0).ok_or_else(bad)?,
        };
        let host = host.to_ascii_lowercase();
        let target = if let Some((ip, bits)) = host.split_once('/') {
            let ip: IpAddr = ip.parse().map_err(|_| bad())?;
            let max = if ip.is_ipv4() { 32 } else { 128 };
            let bits: u8 = bits
                .parse()
                .ok()
                .filter(|b| *b <= max && !bits.starts_with('+'))
                .ok_or_else(bad)?;
            Target::Net(ip, bits)
        } else if let Ok(ip) = host.parse::<IpAddr>() {
            Target::Ip(ip)
        } else if crate::valid_domain(&host)
            && !(host.starts_with("*.") && host.matches('.').count() < 2)
        {
            Target::Name(host)
        } else {
            return Err(bad());
        };
        Ok(SshHost { user, target, port })
    }
}

impl fmt::Display for SshHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(u) = &self.user {
            write!(f, "{u}@")?;
        }
        let v6 = matches!(self.target, Target::Ip(IpAddr::V6(_)));
        match &self.target {
            Target::Name(n) => write!(f, "{n}")?,
            Target::Ip(ip) if v6 && self.port != 22 => write!(f, "[{ip}]")?,
            Target::Ip(ip) => write!(f, "{ip}")?,
            Target::Net(ip, bits) => write!(f, "{ip}/{bits}")?,
        }
        if self.port != 22 {
            write!(f, ":{}", self.port)?;
        }
        Ok(())
    }
}

impl SshHost {
    /// Whether a login as `user` to `host` (a name or an address) on
    /// `port` is one this entry allows.
    pub fn matches(&self, user: &str, host: &str, port: u16) -> bool {
        if port != self.port || self.user.as_deref().is_some_and(|u| u != user) {
            return false;
        }
        let host = host.trim_start_matches('[').trim_end_matches(']');
        match &self.target {
            Target::Name(n) => {
                let host = host.to_ascii_lowercase();
                match n.strip_prefix("*.") {
                    Some(zone) => host.ends_with(&format!(".{zone}")),
                    None => host == *n,
                }
            }
            Target::Ip(ip) => host.parse::<IpAddr>().is_ok_and(|h| h == *ip),
            Target::Net(net, bits) => host
                .parse::<IpAddr>()
                .is_ok_and(|h| in_range(h, *net, *bits)),
        }
    }

    /// Whether a login as any user this entry allows reaches `host` on
    /// `port` through it.
    pub fn matches_host(&self, host: &str, port: u16) -> bool {
        self.matches(self.user.as_deref().unwrap_or("any"), host, port)
    }

    /// The one host a login can name, when this entry is not a range or a
    /// wildcard: what can be scanned for its host key.
    pub fn concrete(&self) -> Option<String> {
        match &self.target {
            Target::Name(n) if !n.starts_with("*.") => Some(n.clone()),
            Target::Ip(ip) => Some(ip.to_string()),
            _ => None,
        }
    }
}

fn in_range(h: IpAddr, net: IpAddr, bits: u8) -> bool {
    match (h, net) {
        (IpAddr::V4(h), IpAddr::V4(n)) => {
            let mask = u32::MAX.checked_shl(32 - u32::from(bits)).unwrap_or(0);
            u32::from(h) & mask == u32::from(n) & mask
        }
        (IpAddr::V6(h), IpAddr::V6(n)) => {
            let mask = u128::MAX.checked_shl(128 - u32::from(bits)).unwrap_or(0);
            u128::from(h) & mask == u128::from(n) & mask
        }
        _ => false,
    }
}

/// A key's hosts as kept: each checked and written one way, each once, in
/// the order given.
pub fn ssh_hosts(hosts: &[String]) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    for h in hosts {
        let h = h.parse::<SshHost>()?.to_string();
        if !out.contains(&h) {
            out.push(h);
        }
    }
    if out.len() > MAX_SSH_HOSTS {
        return Err(format!("an SSH key takes at most {MAX_SSH_HOSTS} hosts"));
    }
    Ok(out)
}

/// What clients see of an SSH key: never the private key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SshKeyInfo {
    /// What people call it ("Lab").
    #[serde(default)]
    pub label: String,
    /// The public key, one `authorized_keys` line.
    pub public: String,
    /// `SHA256:...`, as `ssh-keygen -l` prints it.
    pub fingerprint: String,
    /// Where it may be used ([`SshHost`]).
    pub hosts: Vec<String>,
    /// The host keys pinned for its hosts.
    #[serde(default)]
    pub known_hosts: Vec<KnownHost>,
}

/// One host's key, pinned for a key's hosts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct KnownHost {
    /// The name or address a login names.
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
    /// `ssh-ed25519 AAAA...`, as in `known_hosts`.
    pub key: String,
    /// The machine that read it from the host, or `None` when it was pasted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// When it was pinned, in Unix seconds.
    #[serde(default)]
    pub at: u64,
}

fn default_port() -> u16 {
    22
}

/// What the sandbox's `ssh` sends up the SSH relay (`dine-guest
/// ssh-relay`, held open by dined): never anything secret, only what was
/// asked and the command's input. `conn` numbers the sandbox's logins.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum SshUp {
    /// `ssh`'s own arguments, and whether its stdin is a terminal.
    Open {
        conn: u32,
        args: Vec<String>,
        #[serde(default)]
        tty: bool,
    },
    /// Base64 of input bytes.
    Stdin { conn: u32, data: String },
    /// No more input.
    Eof { conn: u32 },
    /// The `ssh` went away.
    Close { conn: u32 },
}

/// What dined sends back down: the remote command's output, then its exit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum SshDown {
    Stdout { conn: u32, data: String },
    Stderr { conn: u32, data: String },
    Exit { conn: u32, code: i32 },
}

impl SshUp {
    pub fn conn(&self) -> u32 {
        match self {
            SshUp::Open { conn, .. }
            | SshUp::Stdin { conn, .. }
            | SshUp::Eof { conn }
            | SshUp::Close { conn } => *conn,
        }
    }
}

impl SshDown {
    pub fn conn(&self) -> u32 {
        match self {
            SshDown::Stdout { conn, .. }
            | SshDown::Stderr { conn, .. }
            | SshDown::Exit { conn, .. } => *conn,
        }
    }
}

/// One signature dined made, or refused, for a sandbox's login.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SshUse {
    pub at_ms: u64,
    /// The SSH key's credential id.
    pub key: String,
    pub workspace: String,
    /// The machine that made the login.
    pub machine: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// Why it was refused; `None`: signed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused: Option<String>,
}
