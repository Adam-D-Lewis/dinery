//! Turns a sandbox `Policy` into microsandbox flags. Every string that ends
//! up in a flag is validated here, because msb's rule and volume grammars
//! use commas and colons as separators.

use crate::vault::Credential;
use dine_proto::{Mount, Network, Policy, PolicyChange};
use std::net::IpAddr;

#[derive(Debug, thiserror::Error)]
pub enum PolicyError {
    #[error("{0:?} is not a host, wildcard (*.example.com), IP address or CIDR range")]
    BadHost(String),
    #[error("a sandbox cannot be opened to {0}")]
    NotReachable(String),
    #[error("cannot mount there: {0}")]
    BadMount(String),
    #[error("{0}")]
    BadResources(String),
    #[error(
        "{first} and {second} are both accounts for {env}, and a sandbox can use only one. Keep one of them."
    )]
    Conflict {
        env: String,
        first: String,
        second: String,
    },
    #[error("no credential named {0}; add it with `dine cred add`")]
    NoCredential(String),
    #[error("{0}")]
    Unenforceable(&'static str),
    #[error("{0} is the Fly.io token dined makes Sprites with; it is never given to a sandbox")]
    Reserved(String),
    #[error("{0}")]
    BadNetwork(&'static str),
    #[error(
        "{0} cannot be granted on this machine: its sandboxes run with gVisor, where dine's credential proxy takes only fixed credentials that go in a request header; SSH keys, clusters, databases, plug-ins, cloud accounts, OAuth sign-ins and Azure, Graph, Cloudflare and Antigravity tokens need a machine with KVM"
    )]
    NotOnGvisor(String),
}

/// What a backend cannot enforce yet, in its own words.
struct Unenforceable {
    /// None: credentials can be kept out of it.
    credentials: Option<&'static str>,
    mounts: &'static str,
    network: &'static str,
}

fn refuse_unenforceable(p: &Policy, why: &Unenforceable) -> Result<(), PolicyError> {
    let n = &p.network;
    if let (false, Some(why)) = (p.credentials.is_empty(), why.credentials) {
        return Err(PolicyError::Unenforceable(why));
    }
    if !p.mounts.is_empty() {
        return Err(PolicyError::Unenforceable(why.mounts));
    }
    if n.allowlist || !n.allow.is_empty() || !n.deny.is_empty() {
        return Err(PolicyError::Unenforceable(why.network));
    }
    Ok(())
}

/// What a gVisor sandbox cannot do yet. Without its credential proxy
/// (`creds`, `DINE_GVISOR_CREDS=1`: dine-net, docs/design/credential-proxy.md)
/// nothing swaps a placeholder for the real value, so a credential would
/// have to enter the sandbox, and dine never allows that. Which kinds of
/// credential the proxy takes is `net_secrets`'s to say. Host folders and
/// per-host network rules are not built for it yet.
pub fn gvisor_check(p: &Policy, creds: bool) -> Result<(), PolicyError> {
    refuse_unenforceable(
        p,
        &Unenforceable {
            credentials: (!creds).then_some("this machine runs sandboxes with gVisor (it has no KVM), which cannot keep credentials out of the sandbox yet; start the agent with no credentials (`--no-creds`, or switch them off in the app)"),
            mounts: "this machine runs sandboxes with gVisor (it has no KVM), which cannot mount host folders yet",
            network: "this machine runs sandboxes with gVisor (it has no KVM), which has no per-host network rules yet: sandboxes reach the public internet and never the host or private networks",
        },
    )
}

/// What a Sprite cannot do yet (docs/design/sprites.md): it runs on Fly's
/// hardware, which no proxy of dine's reaches to swap a placeholder, and
/// on another computer than any host folder.
pub fn sprite_check(p: &Policy) -> Result<(), PolicyError> {
    refuse_unenforceable(
        p,
        &Unenforceable {
            credentials: Some(
                "Sprites run on Fly.io, where dine cannot keep credentials out of the sandbox yet; start the agent with no credentials (`--no-creds`, or switch them off in the app)",
            ),
            mounts: "Sprites run on Fly.io, on another computer, so they cannot mount host folders",
            network: "Sprites run on Fly.io and have no per-host network rules yet: they reach the public internet",
        },
    )
}

/// The vault credential dined keeps for itself: the Fly.io token it makes
/// Sprites with. No sandbox is ever granted it, on any backend.
pub const FLY_CREDENTIAL: &str = "fly";

fn reserved(name: &str) -> bool {
    plain_name(name) == FLY_CREDENTIAL
}

/// What every backend refuses: a grant of a credential dined keeps for
/// itself.
pub fn fleet_check(p: &Policy) -> Result<(), PolicyError> {
    match p.credentials.iter().find(|c| reserved(c)) {
        Some(c) => Err(PolicyError::Reserved(plain_name(c))),
        None => Ok(()),
    }
}

pub use dine_proto::valid_domain;

fn valid_host(h: &str) -> bool {
    if let Some((ip, bits)) = h.split_once('/') {
        let Ok(ip) = ip.parse::<IpAddr>() else {
            return false;
        };
        let max = if ip.is_ipv4() { 32 } else { 128 };
        return bits.parse::<u8>().is_ok_and(|b| b <= max) && !bits.starts_with('+');
    }
    h.parse::<IpAddr>().is_ok() || valid_domain(h)
}

fn host(h: &str) -> Result<String, PolicyError> {
    let h = h.trim().to_ascii_lowercase();
    if valid_host(&h) && !(h.starts_with("*.") && h.matches('.').count() < 2) {
        Ok(h)
    } else {
        Err(PolicyError::BadHost(h))
    }
}

/// A host a sandbox may be opened to: a name, or an address or range that
/// [`crate::addrs::allow_target`] accepts (the internet, or a few
/// addresses on a private network). Never metadata, loopback, link-local,
/// shared address space or a whole network, for anyone: wider reach is
/// the machine's LAN hosts, which only the owner sets.
fn allowed_host(h: &str) -> Result<String, PolicyError> {
    let h = host(h)?;
    match crate::addrs::Cidr::parse(&h) {
        None => Ok(h),
        Some(c) => match crate::addrs::allow_target(&c) {
            Ok(_) => Ok(h),
            Err(why) => Err(PolicyError::NotReachable(why)),
        },
    }
}

/// Hosts checked and tidied (lowercase, once each). A blocked host is
/// meaningless to an allowlist, so the pair is refused rather than dropped.
fn checked_network(n: &Network) -> Result<Network, PolicyError> {
    let tidy = |hosts: &[String], check: fn(&str) -> Result<String, PolicyError>| {
        let mut out: Vec<String> = Vec::new();
        for h in hosts {
            let h = check(h)?;
            if !out.contains(&h) {
                out.push(h);
            }
        }
        Ok::<_, PolicyError>(out)
    };
    if n.allowlist && !n.deny.is_empty() {
        return Err(PolicyError::BadNetwork(
            "blocking hosts needs the open internet: with a list of hosts, everything else is blocked already",
        ));
    }
    Ok(Network {
        allowlist: n.allowlist,
        allow: tidy(&n.allow, allowed_host)?,
        deny: tidy(&n.deny, host)?,
    })
}

/// Guest paths a mount may not cover.
const SYSTEM: &[&str] = &[
    "/bin",
    "/boot",
    "/dev",
    "/etc",
    "/lib",
    "/lib64",
    "/proc",
    "/root",
    "/run",
    "/sbin",
    "/sys",
    "/usr",
    "/var",
    "/home/dine",
    "/tmp",
    "/opt",
];

fn clean_path(p: &str) -> bool {
    p.starts_with('/')
        && !p.contains([':', ',', '\n', '\0'])
        && !p.split('/').any(|c| c == ".." || c == ".")
        && !p.contains("//")
}

fn check_mount(m: &Mount) -> Result<(), PolicyError> {
    let bad = |why: &str| {
        Err(PolicyError::BadMount(format!(
            "{} -> {}: {why}",
            m.host, m.guest
        )))
    };
    if !clean_path(&m.host) || !clean_path(&m.guest) {
        return bad("paths must be absolute, without `..`, `:` or `,`");
    }
    if m.host == "/" {
        return bad("the host root is never mounted");
    }
    let guest = m.guest.trim_end_matches('/');
    if guest.is_empty()
        || SYSTEM
            .iter()
            .any(|s| guest == *s || guest.starts_with(&format!("{s}/")))
    {
        return bad("that guest path belongs to the system; use /mnt/... or /workspace/...");
    }
    Ok(())
}

/// Host folders no sandbox may see, in whole or in part.
#[derive(Debug, Clone, Default)]
pub struct Protected {
    /// Never mounted, nor anything inside them, nor any folder holding
    /// them: dine's own state, the database key, sandbox stores and the
    /// owner's credential stores.
    pub secrets: Vec<std::path::PathBuf>,
    /// Never mounted, nor anything inside them: the host's system paths.
    pub system: Vec<std::path::PathBuf>,
}

/// Where tools keep credentials, under a home folder.
const HOME_SECRETS: &[&str] = &[
    ".ssh",
    ".config",
    ".aws",
    ".azure",
    ".kube",
    ".gnupg",
    ".docker",
    ".netrc",
    ".git-credentials",
    ".password-store",
    ".local/share/keyrings",
    ".pki",
    ".mozilla",
    ".terraform.d",
    ".npmrc",
    ".pypirc",
    ".cargo/credentials.toml",
    ".claude",
    ".codex",
    ".gemini",
    ".minikube",
    ".oci",
    ".m2",
    ".gradle",
    ".gem",
    ".vault-token",
    ".boto",
    ".s3cfg",
    "Library",
    "snap",
    ".var/app",
];

/// The host's system paths.
const HOST_SYSTEM: &[&str] = &[
    "/bin", "/boot", "/dev", "/etc", "/lib", "/lib32", "/lib64", "/libx32", "/proc", "/root",
    "/run", "/sbin", "/sys", "/usr", "/var", "/snap", "/opt", "/System", "/Library", "/private",
];

impl Protected {
    /// For an owner whose home is `home`, with dine's own folders `own`
    /// (its data, the key's folder, the sandbox stores).
    pub fn for_home(home: &std::path::Path, own: &[std::path::PathBuf]) -> Protected {
        Protected {
            secrets: own
                .iter()
                .cloned()
                .chain(HOME_SECRETS.iter().map(|s| home.join(s)))
                .collect(),
            system: HOST_SYSTEM.iter().map(std::path::PathBuf::from).collect(),
        }
    }
}

/// Why host folder `real` (canonical) may not be mounted, if it may not.
/// On a Mac, whose disks ignore case, paths are compared ignoring case.
pub fn host_mount_refusal(real: &std::path::Path, p: &Protected) -> Option<String> {
    let fold = |p: &std::path::Path| -> std::path::PathBuf {
        match cfg!(target_os = "macos") {
            true => p.to_string_lossy().to_lowercase().into(),
            false => p.to_path_buf(),
        }
    };
    let real_f = fold(real);
    let real = real_f.as_path();
    if let Some(s) = p.secrets.iter().find(|s| {
        let s = fold(s);
        real.starts_with(&s) || s.starts_with(real)
    }) {
        return Some(format!(
            "{} is never mounted: it is, holds or sits inside {}, where dine or your tools keep secrets",
            real.display(),
            s.display()
        ));
    }
    if let Some(s) = p.system.iter().find(|s| real.starts_with(fold(s))) {
        return Some(format!(
            "{} is never mounted: it is part of the host's system ({})",
            real.display(),
            s.display()
        ));
    }
    None
}

pub fn apply(p: &Policy, change: &PolicyChange) -> Result<Policy, PolicyError> {
    let mut p = p.clone();
    match change {
        PolicyChange::NetAllow { host: h } => {
            let h = allowed_host(h)?;
            p.network.deny.retain(|d| d != &h);
            if !p.network.allow.contains(&h) {
                p.network.allow.push(h);
            }
        }
        PolicyChange::NetDeny { host: h } => {
            let h = host(h)?;
            p.network.allow.retain(|a| a != &h);
            if !p.network.deny.contains(&h) {
                p.network.deny.push(h);
            }
        }
        PolicyChange::NetOnly { hosts } => {
            p.network.allow = hosts
                .iter()
                .map(|h| allowed_host(h))
                .collect::<Result<_, _>>()?;
            p.network.deny.clear();
            p.network.allowlist = true;
        }
        PolicyChange::NetReset => p.network = Default::default(),
        PolicyChange::NetSet { network } => p.network = checked_network(network)?,
        PolicyChange::Grant { credential } => {
            if !p.credentials.contains(credential) {
                p.credentials.push(credential.clone());
            }
        }
        PolicyChange::Revoke { credential } => p.credentials.retain(|c| c != credential),
        PolicyChange::Mount {
            host,
            guest,
            read_only,
        } => {
            let m = Mount {
                host: host.clone(),
                guest: guest.trim_end_matches('/').to_owned(),
                read_only: *read_only,
            };
            check_mount(&m)?;
            p.mounts.retain(|x| x.guest != m.guest);
            p.mounts.push(m);
        }
        PolicyChange::Unmount { guest } => {
            p.mounts.retain(|x| x.guest != guest.trim_end_matches('/'))
        }
        PolicyChange::Resources { cpus, memory_mib } => {
            if let Some(c) = cpus {
                if !(1..=64).contains(c) {
                    return Err(PolicyError::BadResources(
                        "cpus must be between 1 and 64".into(),
                    ));
                }
                p.cpus = *c;
            }
            if let Some(m) = memory_mib {
                if !(256..=262_144).contains(m) {
                    return Err(PolicyError::BadResources(
                        "memory must be between 256 MiB and 256 GiB".into(),
                    ));
                }
                p.memory_mib = *m;
            }
        }
    }
    Ok(p)
}

/// The private addresses among a LAN host's DNS answers, each once. A
/// public answer needs no rule: it is part of the internet.
pub fn lan_addrs(resolved: impl IntoIterator<Item = IpAddr>) -> Vec<IpAddr> {
    let mut out: Vec<IpAddr> = Vec::new();
    for ip in resolved {
        let private = match ip {
            IpAddr::V4(v4) => v4.is_private(),
            IpAddr::V6(v6) => v6.is_unique_local(),
        };
        if private && !out.contains(&ip) {
            out.push(ip);
        }
    }
    out
}

/// What a sandbox may reach beyond its own rules, worked out when it boots.
#[derive(Debug, Default, Clone)]
pub struct Reach {
    /// The private addresses of the machine's LAN hosts
    /// (`MachineSettings::lan_hosts`): reachable on TCP 443 unless the user
    /// chose an allowlist.
    pub lan: Vec<IpAddr>,
    /// The addresses among `lan` of the LAN hosts this sandbox needs: one
    /// its allowlist names, or its agent's model server. Kept (on TCP 443)
    /// with an allowlist, where the rest of `lan` is not.
    pub listed_lan: Vec<IpAddr>,
    /// The hosts the sandbox's credentials go to (see [`credential_hosts`])
    /// and its agents' model servers: reachable with an allowlist too, so a
    /// granted credential and the chosen model work.
    pub credential_hosts: Vec<String>,
    /// LAN hosts of token connectors this sandbox is not granted (see
    /// [`withheld_hosts`]): denied by name, and their addresses left out of
    /// `lan` unless another LAN host shares them.
    pub withheld: Vec<String>,
    /// Where the sandbox's traffic is logged (`crate::egress`), when the
    /// network audit is on.
    pub audit: Option<NetAudit>,
    /// The machine's own addresses and global IPv6 subnets
    /// (`crate::addrs::own`): denied before anything is allowed, since msb
    /// dials a sandbox's connections from the host, where they would land
    /// on the host's own services.
    pub own: Vec<crate::addrs::Cidr>,
}

/// A sandbox's address at the egress proxy: msb dials all of its TCP and
/// UDP through it (docs/notes/net-audit.md).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetAudit {
    pub addr: std::net::Ipv4Addr,
    /// msb's config for the sandbox, naming the proxy
    /// (`crate::egress::msb_config`).
    pub msb_config: std::path::PathBuf,
    /// The roots msb trusts for its own HTTPS: the host's and the proxy's
    /// CA, so the proxy can read what msb sends with a swapped credential
    /// (`crate::egress::mitm`). None: it does not.
    pub roots: Option<std::path::PathBuf>,
}

/// The rules that keep traffic from leaving any way but through the
/// egress proxy: nothing to the host or its gateway (msb connects those
/// itself), no ping (msb relays it itself), no DNS but through the proxy
/// (msb resolves the rest itself, so the sandbox's own resolver at the
/// gateway is not allowed either: `allow@dns` is left out), and the one
/// address the sandbox's resolver asks through the proxy.
pub fn audit_rules() -> Vec<String> {
    let ([a, b, c, d], port) = dine_proto::netaudit::DNS_RELAY;
    vec![
        "deny@host".into(),
        "deny@any:icmpv4".into(),
        "deny@any:icmpv6".into(),
        "deny@any:udp:53".into(),
        "deny@any:tcp:53".into(),
        "deny@any:tcp:853".into(),
        format!("allow@{a}.{b}.{c}.{d}:tcp:{port}"),
    ]
}

impl NetAudit {
    /// Every variable `env` may set.
    pub const VARS: &[&str] = &["MSB_CONFIG_PATH", "SSL_CERT_FILE"];

    /// What msb's environment holds for the sandbox: its config.
    pub fn env(&self) -> Vec<(String, String)> {
        let mut env = vec![(
            "MSB_CONFIG_PATH".into(),
            self.msb_config.display().to_string(),
        )];
        if let Some(r) = &self.roots {
            env.push(("SSL_CERT_FILE".into(), r.display().to_string()));
        }
        env
    }
}

/// The machine's `lan_hosts` that a token connector on the home network
/// names (a bookkeeping app the owner added, say) and that are not among `needed`, the hosts of
/// the sandbox's granted credentials. Only a sandbox granted a connection
/// to such a service may reach it.
pub fn withheld_hosts(lan_hosts: &[String], needed: &[String]) -> Vec<String> {
    let connector = |h: &String| {
        dine_proto::connectors::token_providers()
            .iter()
            .any(|p| p.lan && p.hosts.iter().any(|x| x.eq_ignore_ascii_case(h)))
    };
    lan_hosts
        .iter()
        .filter(|h| connector(h) && !needed.iter().any(|n| n.eq_ignore_ascii_case(h)))
        .cloned()
        .collect()
}

/// Google's APIs that hand back a credential of their own: a service
/// account's access token or key (IAM Credentials, IAM), an STS exchange.
const GOOGLE_MINTING: &[&str] = &[
    "iamcredentials.googleapis.com",
    "iam.googleapis.com",
    "sts.googleapis.com",
];

/// The hosts a sandbox whose credentials go to `needed` is denied, so a
/// token it holds cannot mint it another: Google's minting APIs when it
/// holds a Google token.
pub fn minting_hosts(needed: &[String]) -> Vec<String> {
    let google = needed.iter().any(|h| {
        h.eq_ignore_ascii_case("*.googleapis.com")
            || h.to_ascii_lowercase().ends_with(".googleapis.com")
    });
    match google {
        true => GOOGLE_MINTING.iter().map(|h| h.to_string()).collect(),
        false => Vec::new(),
    }
}

/// The hosts of `granted` on a home network: those a token connector says
/// are, and those any machine lists among its LAN hosts
/// (`lan_lists`). Only a machine that lists one reaches it.
pub fn home_hosts<'a>(
    granted: &[Credential],
    lan_lists: impl IntoIterator<Item = &'a [String]>,
) -> Vec<String> {
    let lists: Vec<&[String]> = lan_lists.into_iter().collect();
    let listed = |h: &str| {
        lists
            .iter()
            .any(|l| l.iter().any(|x| x.eq_ignore_ascii_case(h)))
    };
    let mut out: Vec<String> = Vec::new();
    for c in granted {
        for h in &c.reached_hosts() {
            let home = !withheld_hosts(std::slice::from_ref(h), &[]).is_empty() || listed(h);
            if home && !out.iter().any(|x| x.eq_ignore_ascii_case(h)) {
                out.push(h.to_ascii_lowercase());
            }
        }
    }
    out
}

/// What a person calls credential `c`: its connector's name, else its own.
fn service_name(c: &Credential) -> String {
    c.connection
        .as_ref()
        .and_then(|k| {
            dine_proto::connectors::token_provider(&k.provider)
                .map(|p| p.name.clone())
                .or_else(|| dine_proto::connectors::provider(&k.provider).map(|p| p.name.clone()))
        })
        .unwrap_or_else(|| c.name.clone())
}

/// Why a sandbox on this machine, whose LAN hosts are `here`, could not
/// reach a credential in `granted`: the first one with a host on a home
/// network this machine is not on, and which machines of `fleet` (name,
/// LAN hosts) are. `None` when every one is reachable here.
pub fn unreachable(
    granted: &[Credential],
    here: &[String],
    fleet: &[(String, Vec<String>)],
) -> Option<String> {
    let has = |l: &[String], h: &str| l.iter().any(|x| x.eq_ignore_ascii_case(h));
    let lists = fleet.iter().map(|(_, l)| l.as_slice()).chain([here]);
    let lists: Vec<&[String]> = lists.collect();
    for c in granted {
        let missing: Vec<String> = home_hosts(std::slice::from_ref(c), lists.iter().copied())
            .into_iter()
            .filter(|h| !has(here, h))
            .collect();
        if missing.is_empty() {
            continue;
        }
        let what = service_name(c);
        let from: Vec<&str> = fleet
            .iter()
            .filter(|(_, l)| missing.iter().all(|h| has(l, h)))
            .map(|(n, _)| n.as_str())
            .collect();
        return Some(match from.as_slice() {
            [] => format!(
                "{what} is on a home network no machine of the fleet lists ({}): add it to the LAN hosts of the machine on that network, then start this agent there",
                missing.join(", ")
            ),
            names => {
                let names = names.join(" or ");
                format!(
                    "{what} is reachable only from {names}, on its home network: start this agent on {names}, or leave {what} out"
                )
            }
        });
    }
    None
}

/// The machine networks `granted` needs, each once: a database lives in one.
pub fn networks_needed(granted: &[Credential]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for n in granted
        .iter()
        .filter_map(|c| c.db.as_ref().map(|d| &d.network))
    {
        if !out.contains(n) {
            out.push(n.clone());
        }
    }
    out
}

/// Why a sandbox on this machine, on networks `here`, could not reach a
/// credential in `granted`: the first one that lives on a machine network
/// this machine is not on, and which machines of `fleet` (name, networks)
/// are. `None` when every one is reachable here.
pub fn off_network(
    granted: &[Credential],
    here: &[String],
    fleet: &[(String, Vec<String>)],
) -> Option<String> {
    for c in granted {
        let Some(d) = &c.db else { continue };
        if here.contains(&d.network) {
            continue;
        }
        let what = plain_name(&c.name);
        let from: Vec<&str> = fleet
            .iter()
            .filter(|(_, n)| n.contains(&d.network))
            .map(|(m, _)| m.as_str())
            .collect();
        return Some(match from.as_slice() {
            [] => format!(
                "{what} lives on network {}, and no machine of the fleet is on it: join a machine to it, then tell dine with dine machine set --network {}:wireguard:RANGE",
                d.network, d.network
            ),
            names => {
                let names = names.join(" or ");
                format!(
                    "{what} lives on network {}, which only {names} is on: start this agent on {names}, or leave {what} out",
                    d.network
                )
            }
        });
    }
    None
}

/// An address as an msb rule writes it.
fn rule_ip(ip: &IpAddr) -> String {
    match ip {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => format!("[{v6}]"),
    }
}

/// Flags for `msb restore`: resources, network rules, then mounts.
///
/// Every sandbox gets rules, the open internet too: msb's own default
/// ("public") counts the machine's own public addresses and Azure's
/// WireServer as the internet. First, before anything is allowed: the
/// sandbox's gateway (the host), the cloud host services
/// (`crate::addrs::HOST_SERVICES`) and the machine's own addresses
/// (`Reach::own`).
pub fn restore_args(p: &Policy, reach: &Reach) -> Vec<String> {
    let mut a = vec![
        "-c".into(),
        p.cpus.to_string(),
        "-m".into(),
        format!("{}M", p.memory_mib),
    ];
    let n = &p.network;
    let lan = if n.allowlist {
        &reach.listed_lan[..]
    } else {
        &reach.lan[..]
    };
    // On the open internet the credentials' hosts are reachable already.
    let creds: Vec<&String> = match n.allowlist {
        true => reach
            .credential_hosts
            .iter()
            .filter(|h| !n.allow.contains(h))
            .collect(),
        false => Vec::new(),
    };
    a.extend(["--net-default".to_string(), "deny".to_string()]);
    let mut rule = |r: String| a.extend(["--net-rule".into(), r]);
    match reach.audit {
        // They close the host already.
        Some(_) => audit_rules().into_iter().for_each(&mut rule),
        None => {
            rule("allow@dns".into());
            rule("deny@host".into());
        }
    }
    for c in crate::addrs::HOST_SERVICES
        .iter()
        .chain(crate::addrs::NEVER)
        // NAT64 is how an IPv6-only host reaches IPv4 sites; msb checks
        // such an address as the IPv4 address it carries, which the rules
        // here already cover.
        .filter(|c| !c.starts_with("64:ff9b:"))
        .filter_map(|c| crate::addrs::Cidr::parse(c))
        .chain(reach.own.iter().copied())
    {
        rule(format!("deny@{}", c.rule()));
    }
    n.deny
        .iter()
        .for_each(|h| rule(format!("deny@{}", msb_host(h))));
    reach
        .withheld
        .iter()
        .for_each(|h| rule(format!("deny@{}", msb_host(h))));
    // A private address is a LAN host: TCP 443 only.
    let https_only = |ip: &str, rule: &mut dyn FnMut(String)| {
        rule(format!("deny@{ip}:tcp:1-442"));
        rule(format!("deny@{ip}:tcp:444-65535"));
        rule(format!("allow@{ip}:tcp"));
    };
    // With the audit, the egress proxy keeps to the names: msb cannot
    // once DNS goes through the proxy (it matches names by what its
    // own resolver answered). Its IP rules stay.
    if reach.audit.is_none() {
        for h in n.allow.iter().chain(creds.iter().copied()) {
            match crate::addrs::Cidr::parse(h) {
                None => rule(format!("allow@{h}")),
                // Checked when set; a policy stored before is checked here.
                Some(c) => match crate::addrs::allow_target(&c) {
                    Ok(crate::addrs::Target::Public) => rule(format!("allow@{}", c.rule())),
                    Ok(crate::addrs::Target::Private) => https_only(&c.rule(), &mut rule),
                    Err(why) => tracing::warn!("left out of a sandbox's network: {why}"),
                },
            }
        }
    }
    // msb drops a DNS answer with a private address unless a rule
    // without ports allows that address, so the allow has none and the
    // other TCP ports are denied before it.
    for ip in lan {
        https_only(&rule_ip(ip), &mut rule);
    }
    if !n.allowlist || reach.audit.is_some() {
        rule("allow@public".into());
    }
    for m in &p.mounts {
        let ro = if m.read_only { ":ro" } else { "" };
        a.extend(["-v".into(), format!("{}:{}{ro}", m.host, m.guest)]);
    }
    a
}

/// A host as an msb rule names it: an IPv6 address or range in brackets.
fn msb_host(h: &str) -> String {
    match crate::addrs::Cidr::parse(h) {
        Some(c) => c.rule(),
        None => h.to_string(),
    }
}

/// The hosts the sandbox's granted credentials go to, each once, in the
/// order granted. A credential missing from `vault` adds none.
pub fn credential_hosts(p: &Policy, vault: &[Credential]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for c in p
        .credentials
        .iter()
        .filter_map(|name| vault.iter().find(|c| &c.name == name))
    {
        for h in &c.hosts {
            if !out.contains(h) {
                out.push(h.clone());
            }
        }
    }
    out
}

/// What dine-net (microsandbox's engine, run by dine for a gVisor sandbox:
/// docs/design/credential-proxy.md) swaps in, and the guest's variables.
pub struct NetSecrets {
    pub secrets: Vec<NetSecret>,
    /// (guest variable, placeholder or plain value), as msb's `--env`.
    pub env: Vec<(String, String)>,
}

/// One secret rule as dine-net takes it (`dine_net::Secret`): msb's rule
/// with its value.
#[derive(Clone, serde::Serialize)]
pub struct NetSecret {
    pub name: String,
    pub placeholder: String,
    pub value: String,
    pub hosts: Vec<String>,
    pub headers: Vec<String>,
    pub passthrough: Vec<String>,
}

// Hold real values, which are never printed.
impl std::fmt::Debug for NetSecrets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<&str> = self.secrets.iter().map(|s| s.name.as_str()).collect();
        write!(f, "NetSecrets({names:?})")
    }
}

/// Whether dine-net can serve credential `c`: a value in a header, for
/// hosts dine's API guard does not stand in for, that does not change
/// while the sandbox runs (an OAuth access token is refreshed into running
/// sandboxes, which only msb takes live yet).
pub fn net_serves(c: &Credential) -> bool {
    !c.brokered() && c.oauth.is_none() && !c.hosts.iter().any(|h| crate::api_guard::guarded(h))
}

/// The rules msb would get for a sandbox with policy `p`, for dine-net
/// instead, entry for entry. A credential dine-net cannot serve is refused:
/// one used through dined's own proxies (SSH keys, clusters, databases,
/// plug-ins, cloud accounts) or meant for a host dine's API guard stands in
/// for, since gVisor sandboxes have no services pipe to them yet.
pub fn net_secrets(p: &Policy, vault: &[Credential]) -> Result<NetSecrets, PolicyError> {
    for name in &p.credentials {
        // Granted, but its value is not here (`require_held`).
        let Some(c) = vault.iter().find(|c| &c.name == name) else {
            continue;
        };
        if !net_serves(c) {
            return Err(PolicyError::NotOnGvisor(plain_name(&c.name)));
        }
    }
    let (rules, env) = generate_all(p, vault)?;
    let secrets = rules
        .secrets
        .iter()
        .map(|r| {
            let value = env
                .iter()
                .find(|(n, _)| *n == r.name)
                .map(|(_, v)| v.clone())
                .unwrap_or_default();
            NetSecret {
                name: r.name.clone(),
                placeholder: placeholder(&r.name),
                value,
                hosts: r.hosts.clone(),
                headers: r.headers.clone(),
                passthrough: r.passthrough.clone(),
            }
        })
        .collect();
    Ok(NetSecrets {
        secrets,
        env: rules.env,
    })
}

/// Real credential values, as (variable, value), for msb's environment.
pub type SecretEnv = Vec<(String, String)>;

/// Refuses granting any of `names` that `vault` (the values this grant
/// would get) does not have: checked when a grant is made, never later.
pub fn require_held(names: &[String], vault: &[Credential]) -> Result<(), PolicyError> {
    match names.iter().find(|n| !vault.iter().any(|c| &c.name == *n)) {
        Some(n) => Err(PolicyError::NoCredential(n.clone())),
        None => Ok(()),
    }
}

/// Flags for `msb modify`: for each granted variable a secret under its own
/// name ([`secret_name`]) bound to the credential's hosts, and `--env` giving
/// the variable that secret's placeholder. Plus the real values for msb's
/// environment, under both names: sandboxes made before secrets had their
/// own names read the variable's.
pub fn secret_args(
    p: &Policy,
    vault: &[Credential],
) -> Result<(Vec<String>, SecretEnv), PolicyError> {
    let (rules, env) = generate(p, vault)?;
    Ok((rules.args(), env))
}

/// What msb needs to run programs in a sandbox with policy `p`: the real
/// values for its own environment, and the variables each program gets
/// (`SecretRules::env`).
pub fn msb_env(
    p: &Policy,
    vault: &[Credential],
) -> Result<(SecretEnv, Vec<(String, String)>), PolicyError> {
    let (rules, env) = generate(p, vault)?;
    Ok((env, rules.env))
}

/// The secret rules dine gives a sandbox with policy `p` today.
pub fn secret_rules(p: &Policy, vault: &[Credential]) -> Result<SecretRules, PolicyError> {
    generate(p, vault).map(|(rules, _)| rules)
}

/// The rules msb gets: every secret's, less the hosts dine's API guard
/// stands in for (`crate::api_guard`), where msb puts no real value. A
/// secret left with no host is dropped; its variable keeps its placeholder.
fn generate(p: &Policy, vault: &[Credential]) -> Result<(SecretRules, SecretEnv), PolicyError> {
    let (mut rules, env) = generate_all(p, vault)?;
    for s in &mut rules.secrets {
        s.hosts.retain(|h| !crate::api_guard::guarded(h));
    }
    rules.secrets.retain(|s| !s.hosts.is_empty());
    Ok((rules, env))
}

/// A credential msb swaps in for a sandbox: its name as its owner knows
/// it, the hosts, and the value that reaches them.
pub struct Swapped {
    pub credential: String,
    pub hosts: Vec<String>,
    pub value: String,
}

/// What msb swaps in for a sandbox with policy `p`, by credential: for the
/// audit log, which names the credential a request carried.
pub fn swapped(p: &Policy, vault: &[Credential]) -> Result<Vec<Swapped>, PolicyError> {
    let (rules, env) = generate(p, vault)?;
    let mut out = Vec::new();
    for s in &rules.secrets {
        let Some((_, v)) = env.iter().find(|(n, _)| *n == s.name) else {
            continue;
        };
        let Some(c) = owner_of(p, vault, v) else {
            continue;
        };
        out.push(Swapped {
            credential: plain_name(&c.name),
            hosts: s.hosts.clone(),
            value: if minted_by(c, v) {
                v.clone()
            } else {
                c.value.clone()
            },
        });
    }
    Ok(out)
}

fn minted_by(c: &Credential, v: &str) -> bool {
    c.cloud_state
        .as_ref()
        .is_some_and(|st| st.minted.iter().any(|m| m.token == v))
}

/// The granted credential a secret's value `v` is of: its own value, a
/// token it minted, or (a split secret) the rest of its value.
fn owner_of<'a>(p: &Policy, vault: &'a [Credential], v: &str) -> Option<&'a Credential> {
    let granted = || {
        p.credentials
            .iter()
            .filter_map(|n| vault.iter().find(|c| &c.name == n))
    };
    granted()
        .find(|c| c.value == v || minted_by(c, v))
        .or_else(|| granted().find(|c| !v.is_empty() && c.value.ends_with(v)))
}

/// What dine's API guard puts in for a sandbox with policy `p`: each
/// secret's real value, on calls to each guarded host it is for.
pub fn guard_swaps(
    p: &Policy,
    vault: &[Credential],
) -> Result<Vec<crate::api_guard::Swap>, PolicyError> {
    let (rules, env) = generate_all(p, vault)?;
    // The guarded hosts the guest sends to the guard: those a secret names.
    let sent: std::collections::BTreeSet<String> = rules
        .secrets
        .iter()
        .flat_map(|s| &s.hosts)
        .filter(|h| crate::api_guard::guarded(h))
        .map(|h| h.to_ascii_lowercase())
        .collect();
    let mut out = Vec::new();
    for s in &rules.secrets {
        let Some((_, real)) = env.iter().find(|(n, _)| *n == s.name) else {
            continue;
        };
        let owner = owner_of(p, vault, real);
        let credential = owner.map(|c| plain_name(&c.name)).unwrap_or_default();
        // The credential's own kind of variable, from the secret's own
        // variable (never a lookup by value), for where it may go.
        let kind = env
            .iter()
            .map(|(var, _)| var)
            .find(|var| secret_name(var) == s.name)
            .map(|var| var_kind(var, vault))
            .unwrap_or_default();
        // Its own guarded hosts, and those its wildcards (a GCP account's
        // `*.googleapis.com`) cover among the hosts sent to the guard: msb
        // never sees calls to those.
        let hosts: Vec<&String> = sent
            .iter()
            .filter(|g| {
                s.hosts.iter().any(|h| {
                    h.eq_ignore_ascii_case(g)
                        || h.strip_prefix('*').is_some_and(|dot| {
                            dot.starts_with('.') && g.ends_with(&dot.to_ascii_lowercase())
                        })
                })
            })
            .collect();
        for h in hosts {
            out.push(crate::api_guard::Swap {
                credential: credential.clone(),
                host: h.clone(),
                placeholder: placeholder(&s.name),
                real: real.clone(),
                // Never empty (presets and saved credentials name theirs);
                // Authorization if a rule somehow named none.
                headers: match s.headers.is_empty() {
                    true => vec!["Authorization".into()],
                    false => s.headers.clone(),
                },
                paths: crate::api_guard::credential_paths(&kind, h, owner),
            });
        }
    }
    Ok(out)
}

/// The variable kind `var` is of: an account's own variable
/// (`ANTIGRAVITY_OAUTH_TOKEN_WORK`) is of its credential's variable.
fn var_kind(var: &str, vault: &[Credential]) -> String {
    vault
        .iter()
        .find(|c| c.env == var || account_var(c).as_deref() == Some(var))
        .map_or_else(|| var.to_owned(), |c| c.env.clone())
}

fn generate_all(p: &Policy, vault: &[Credential]) -> Result<(SecretRules, SecretEnv), PolicyError> {
    let mut rules = SecretRules::default();
    let mut env: Vec<(String, String)> = Vec::new();
    let mut taken: std::collections::HashMap<&str, &str> = Default::default();
    // The connected accounts granted so far, which may share a variable.
    let mut accounts: Vec<&str> = Vec::new();
    // The clouds an account was granted of so far: the first of each also
    // gets the cloud's plain variables.
    let mut clouds: Vec<&str> = Vec::new();
    for name in &p.credentials {
        // A grant outlives a moment its value is not here (a control plane
        // just taken over, a credential being replaced): the sandbox runs
        // without it and keeps the grant (docs/design/grants.md). Whether
        // it exists is checked once, when it is granted (`require_held`).
        let Some(c) = vault.iter().find(|c| &c.name == name) else {
            continue;
        };
        // A cloud account's tokens, minted on the control plane, go
        // through msb; the account's own secret never does.
        if let Some(spec) = &c.cloud {
            let first = !clouds.contains(&crate::vault::cloud_env(spec));
            clouds.push(crate::vault::cloud_env(spec));
            cloud_rules(c, first, &mut rules, &mut env);
            continue;
        }
        // An SSH key or a cluster is used through dined, never msb.
        if c.brokered() {
            continue;
        }
        let account = account_var(c);
        let first = match taken.get(c.env.as_str()) {
            None => true,
            // Accounts of one provider share it: each has its own variable.
            Some(other) if account.is_some() && accounts.contains(other) => false,
            Some(other) => {
                return Err(PolicyError::Conflict {
                    env: c.env.clone(),
                    first: plain_name(other),
                    second: plain_name(&c.name),
                });
            }
        };
        if first {
            taken.insert(c.env.as_str(), c.name.as_str());
        }
        let mut secret = |var: String, value: &str| {
            let name = secret_name(&var);
            rules.secrets.push(SecretRule {
                name: name.clone(),
                hosts: c.hosts.clone(),
                headers: swap_headers(c),
                // A placeholder is not the secret, so it may reach any host
                // as it is: msb otherwise answers 403 to every request that
                // carries it outside its hosts, and an agent's conversation,
                // sent to its model each turn, holds whatever placeholders it
                // ever read.
                passthrough: vec!["*".into()],
                other: false,
            });
            rules.env.push((var.clone(), placeholder(&name)));
            env.push((name, value.to_owned()));
            env.push((var, value.to_owned()));
        };
        if let Some(var) = account {
            accounts.push(c.name.as_str());
            let name = secret_name(&var);
            secret(var, &c.value);
            // The provider's own variable, which its tools read, holds the
            // first account's placeholder.
            if first {
                rules.env.push((c.env.clone(), placeholder(&name)));
            }
            // A Cloudflare token of exactly one account: its id, as it is.
            if let Some(id) = crate::cloudflare::single_account(c) {
                let var = format!("{}_{}", crate::cloudflare::ACCOUNT_ENV, var_suffix(&c.name));
                rules.env.push((var, id.to_owned()));
                if first {
                    rules
                        .env
                        .push((crate::cloudflare::ACCOUNT_ENV.into(), id.to_owned()));
                }
            }
            // A ChatGPT (Codex) connection: the id_token, unsigned, and the
            // account id, for the boot step to write into `~/.codex/auth.json`.
            // Codex reads only the claims; a real (signed) id_token would be
            // a credential (`crate::codex::unsigned`), so it is unsigned here
            // too. Neither value is then a secret, so they go in plain, like
            // the Cloudflare account id above. The first account's are the
            // ones Codex reads from the plain variables.
            if first && let Some(conn) = c.connection.as_ref().filter(|x| x.provider == "chatgpt") {
                if let Some(id_token) = &conn.id_token {
                    rules.env.push((
                        "CODEX_CHATGPT_ID_TOKEN".into(),
                        crate::codex::unsigned(id_token),
                    ));
                }
                if let Some(aid) = &conn.account_id {
                    rules
                        .env
                        .push(("CODEX_CHATGPT_ACCOUNT_ID".into(), aid.clone()));
                }
            }
            continue;
        }
        secret(c.env.clone(), &c.value);
        let split = crate::presets::SPLIT_SECRETS
            .iter()
            .find(|(var, _)| *var == c.env)
            .and_then(|(_, prefix)| c.value.strip_prefix(prefix));
        if let Some(rest) = split {
            secret(format!("REST_OF_{}", c.env), rest);
        }
    }
    Ok((rules, env))
}

/// Flags for `msb modify` that give a running sandbox minted token `m` of
/// cloud account `credential` its new value, live (see `rotate_args`).
/// None when every host of `m` is one dine's API guard stands in for.
pub fn rotate_minted_args(credential: &str, m: &crate::vault::Minted) -> Vec<String> {
    let hosts = unguarded(&m.hosts);
    if hosts.is_empty() {
        return Vec::new();
    }
    vec![
        "--secret".into(),
        format!(
            "{}@{}",
            secret_name(&minted_var(credential, &m.key)),
            hosts.join(",")
        ),
    ]
}

/// `hosts` less those dine's API guard stands in for.
fn unguarded(hosts: &[String]) -> Vec<String> {
    hosts
        .iter()
        .filter(|h| !crate::api_guard::guarded(h))
        .cloned()
        .collect()
}

/// The variable a sandbox reads token `key` of the first account of its
/// cloud from: Terraform and some tools read `GOOGLE_OAUTH_ACCESS_TOKEN`.
fn minted_plain_var(key: &str) -> String {
    match key {
        "gcp" => "GOOGLE_OAUTH_ACCESS_TOKEN".into(),
        k => format!("AZURE_TOKEN_{}", k.to_ascii_uppercase()),
    }
}

/// The variable holding the placeholder for token `key` of cloud account
/// `credential`, one per account: `GOOGLE_OAUTH_ACCESS_TOKEN_GCP_DEMO`.
pub fn minted_var(credential: &str, key: &str) -> String {
    format!("{}_{}", minted_plain_var(key), var_suffix(credential))
}

/// A credential's name as a variable's suffix: `gcp-demo` is `GCP_DEMO`.
pub fn var_suffix(credential: &str) -> String {
    plain_name(credential)
        .chars()
        .map(|c| match c.is_ascii_alphanumeric() {
            true => c.to_ascii_uppercase(),
            false => '_',
        })
        .collect()
}

/// What a sandbox gets for token `key` of cloud account `credential`: a
/// placeholder of its own.
pub fn minted_placeholder(credential: &str, key: &str) -> String {
    placeholder(&secret_name(&minted_var(credential, key)))
}

/// The value of `IDENTITY_HEADER` for Azure account `credential`. It only
/// keeps other web content from asking the endpoint (as App Service's
/// does), so it need not be secret from the sandbox.
pub fn azure_identity_header(credential: &str) -> String {
    use sha2::Digest;
    let hash = sha2::Sha256::digest(format!("dine azure identity {credential}").as_bytes());
    hash[..16].iter().map(|b| format!("{b:02x}")).collect()
}

/// A cloud account's msb secrets (its minted tokens), each under a name
/// of its own, and the variables that point the cloud's tools at dined in
/// the sandbox. The `first` account of its cloud also gets the cloud's
/// plain variables (`GOOGLE_OAUTH_ACCESS_TOKEN`), holding its placeholders.
fn cloud_rules(c: &Credential, first: bool, rules: &mut SecretRules, env: &mut SecretEnv) {
    let minted = c
        .cloud_state
        .as_ref()
        .map(|s| s.minted.as_slice())
        .unwrap_or_default();
    for m in minted.iter().filter(|m| !m.hosts.is_empty()) {
        let var = minted_var(&c.name, &m.key);
        let name = secret_name(&var);
        rules.secrets.push(SecretRule {
            name: name.clone(),
            hosts: m.hosts.clone(),
            headers: vec!["Authorization".into()],
            passthrough: vec!["*".into()],
            other: false,
        });
        rules.env.push((var, placeholder(&name)));
        if first {
            rules
                .env
                .push((minted_plain_var(&m.key), placeholder(&name)));
        }
        env.push((name, m.token.clone()));
    }
    if !first {
        return;
    }
    let at = |port: u16| format!("127.0.0.1:{port}");
    match &c.cloud {
        Some(dine_proto::cloud::CloudSpec::Gcp { project_id, .. }) => {
            let host = at(dine_proto::mux::GCP_PORT);
            for var in ["GCE_METADATA_HOST", "GCE_METADATA_IP", "GCE_METADATA_ROOT"] {
                rules.env.push((var.into(), host.clone()));
            }
            rules
                .env
                .push(("GOOGLE_CLOUD_PROJECT".into(), project_id.clone()));
            // gcloud's configuration per account names its project.
            rules
                .env
                .push(("CLOUDSDK_ACTIVE_CONFIG_NAME".into(), plain_name(&c.name)));
        }
        Some(dine_proto::cloud::CloudSpec::Azure { .. }) => {
            rules
                .env
                .extend(crate::azure::guest_env(&azure_identity_header(&c.name)));
        }
        _ => {}
    }
}

/// A sandbox's msb secrets and the guest variables holding their
/// placeholders: what dine generates ([`secret_rules`]) or what msb holds
/// (`MsbCli::secret_rules`). msb keeps the rules a sandbox was made with, so
/// dine compares the two and changes what differs.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct SecretRules {
    pub secrets: Vec<SecretRule>,
    /// (guest variable, value): a placeholder, or a plain value dine sets
    /// (a project, an account id). What msb holds lists every variable,
    /// its own too (the image's `PATH`).
    pub env: Vec<(String, String)>,
}

fn is_placeholder(value: &str) -> bool {
    value.starts_with("$MSB_")
}

/// A variable holding a plain value that only dine sets, so dine removes
/// it when it no longer applies.
fn dine_plain(var: &str) -> bool {
    let a = crate::cloudflare::ACCOUNT_ENV;
    var == a || var.strip_prefix(a).is_some_and(|r| r.starts_with('_'))
}

/// One msb secret: where its value goes, in which headers, and where its
/// placeholder may go unchanged.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
pub struct SecretRule {
    pub name: String,
    pub hosts: Vec<String>,
    /// Header fields the value is put in; empty: every header.
    pub headers: Vec<String>,
    /// Hosts the placeholder may reach unchanged; `*` is any host.
    pub passthrough: Vec<String>,
    /// Anything dine never asks for: no header substitution, or
    /// substitution in queries or bodies.
    pub other: bool,
}

// Holds placeholders, which are never printed.
impl std::fmt::Debug for SecretRules {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SecretRules({})", self.fingerprint())
    }
}

impl SecretRules {
    /// The same for the same secrets and placeholders whatever their order
    /// or letter case. Plain variables are left out: what msb holds has
    /// variables of its own beside them ([`SecretRules::holds`]).
    pub fn fingerprint(&self) -> String {
        use sha2::Digest;
        let lower = |v: &[String]| {
            let mut v: Vec<String> = v.iter().map(|x| x.to_ascii_lowercase()).collect();
            v.sort();
            v.dedup();
            v
        };
        let mut secrets: Vec<SecretRule> = self
            .secrets
            .iter()
            .map(|s| SecretRule {
                name: s.name.clone(),
                hosts: lower(&s.hosts),
                headers: lower(&s.headers),
                passthrough: lower(&s.passthrough),
                other: s.other,
            })
            .collect();
        secrets.sort();
        let mut env: Vec<_> = self
            .env
            .iter()
            .filter(|(_, v)| is_placeholder(v))
            .cloned()
            .collect();
        env.sort();
        let text = serde_json::to_vec(&(secrets, env)).expect("plain data");
        let hash = sha2::Sha256::digest(&text);
        hash.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Flags that set every rule: each secret's whole rule, so msb keeps
    /// none of an older one, and each variable's placeholder.
    pub fn args(&self) -> Vec<String> {
        let mut args = Vec::new();
        for s in &self.secrets {
            let headers = match s.headers.as_slice() {
                [] => "*".to_owned(),
                h => format!("[{}]", h.join(",")),
            };
            let passthrough = match s.passthrough.as_slice() {
                [] => String::new(),
                [one] => format!(",passthrough={one}"),
                many => format!(",passthrough=[{}]", many.join(",")),
            };
            args.extend([
                "--secret".into(),
                format!(
                    "{}:headers={headers}{passthrough}@{}",
                    s.name,
                    s.hosts.join(",")
                ),
            ]);
        }
        for (var, value) in &self.env {
            args.extend(["--env".into(), format!("{var}={value}")]);
        }
        args
    }

    /// Whether `held` (what msb holds) has these rules: the same secrets
    /// and placeholders, each plain variable with its value, and no plain
    /// variable of dine's that these rules do not set.
    pub fn holds(&self, held: &SecretRules) -> bool {
        let plain = |r: &SecretRules| -> Vec<(String, String)> {
            r.env
                .iter()
                .filter(|(_, v)| !is_placeholder(v))
                .cloned()
                .collect()
        };
        let (want, have) = (plain(self), plain(held));
        self.fingerprint() == held.fingerprint()
            && want.iter().all(|x| have.contains(x))
            && have
                .iter()
                .filter(|(k, _)| dine_plain(k))
                .all(|(k, _)| want.iter().any(|(w, _)| w == k))
    }

    /// Flags for `msb modify` that turn `held` into these rules, or `None`
    /// when it has them already: every rule, and the removal of secrets,
    /// placeholder variables and dine's plain variables these rules do not
    /// have. msb's own variables are left alone.
    pub fn sync_args(&self, held: &SecretRules) -> Option<Vec<String>> {
        if self.holds(held) {
            return None;
        }
        let mut args = self.args();
        for s in held
            .secrets
            .iter()
            .filter(|h| !self.secrets.iter().any(|s| s.name == h.name))
        {
            args.extend(["--secret-rm".into(), s.name.clone()]);
        }
        for (var, _) in held.env.iter().filter(|(v, value)| {
            (is_placeholder(value) || dine_plain(v)) && !self.env.iter().any(|(w, _)| w == v)
        }) {
            args.extend(["--env-rm".into(), var.clone()]);
        }
        Some(args)
    }
}

/// msb's placeholder for secret `name`.
pub fn placeholder(name: &str) -> String {
    format!("$MSB_{name}")
}

/// Flags for `msb modify` that give a running sandbox a new value for
/// credential `c`, live: each secret's name and hosts only, so msb keeps
/// its placeholder and where it substitutes it, and rotates the value it
/// reads from its environment (`secret_args` puts it there). A split
/// secret (`presets::SPLIT_SECRETS`) rotates its rest too, as `generate`
/// gives it.
pub fn rotate_args(c: &Credential) -> Vec<String> {
    let hosts = unguarded(&c.hosts);
    if hosts.is_empty() {
        return Vec::new();
    }
    let mut vars = vec![account_var(c).unwrap_or_else(|| c.env.clone())];
    let split = crate::presets::SPLIT_SECRETS
        .iter()
        .any(|(var, prefix)| *var == c.env && c.value.starts_with(prefix));
    if split && account_var(c).is_none() {
        vars.push(format!("REST_OF_{}", c.env));
    }
    vars.iter()
        .flat_map(|v| {
            [
                "--secret".to_owned(),
                format!("{}@{}", secret_name(v), hosts.join(",")),
            ]
        })
        .collect()
}

/// For an account connected to a provider (Settings > Connectors, or an
/// imported OAuth sign-in), the variable of its own a sandbox holds its
/// placeholder in, so several accounts of one provider can share a
/// sandbox: `GOOGLE_WORKSPACE_CLI_TOKEN_WORK_MAIL`. None for the rest.
pub fn account_var(c: &Credential) -> Option<String> {
    let split = crate::presets::SPLIT_SECRETS
        .iter()
        .any(|(var, _)| *var == c.env);
    (!split && (c.connection.is_some() || c.oauth.is_some()))
        .then(|| format!("{}_{}", c.env, var_suffix(&c.name)))
}

/// The msb secret behind a sandbox variable. msb's placeholder is
/// `$MSB_<name>` and msb swaps placeholders in one after another as plain
/// text, so one that contained another (`GH_TOKEN` in `GH_TOKEN_X`) was
/// partly rewritten by the other secret. Every name here has the same
/// length, and two different strings of one length never contain each
/// other. Derived from the variable, so it stays the same across rebuilds;
/// `DINE_` is refused for stored credentials, so no variable has one.
fn secret_name(var: &str) -> String {
    use sha2::Digest;
    let hash = sha2::Sha256::digest(var.as_bytes());
    let hex: String = hash[..8].iter().map(|b| format!("{b:02x}")).collect();
    format!("DINE_SECRET_{hex}")
}

/// A vault name as its owner knows it: a person's private prefix left off.
fn plain_name(vault_name: &str) -> String {
    if crate::scope::is_tagged(vault_name) {
        vault_name[11..].to_owned()
    } else {
        vault_name.to_owned()
    }
}

/// What a new sandbox gets when its creator does not choose, and what was
/// left out so the creator can be told.
#[derive(Debug, PartialEq, Eq)]
pub struct DefaultCredentials {
    pub granted: Vec<String>,
    /// One plain sentence per variable that had several accounts, and one
    /// when the agent's own sign-in is left out.
    pub notes: Vec<String>,
}

/// The stored credentials set to be granted by default (see
/// `Credential::granted_by_default`); nothing else reaches the sandbox. Two
/// accounts for the same variable cannot share a sandbox, so for each
/// variable the account named like its preset (`claude` for
/// `CLAUDE_CODE_OAUTH_TOKEN`) wins, else the first by name. `sign_in` is the
/// `CREDENTIALS` preset the agent signs in with: when an account of it is
/// stored but none is on, the notes say so.
/// `sign_ins` are the credential kinds the agent signs in with, preferred
/// first (`presets::sign_ins`); empty for a command line. A preset agent
/// never gets another agent's sign-in by default.
pub fn default_credentials(vault: &[Credential], sign_ins: &[&str]) -> DefaultCredentials {
    let kinds: Vec<&crate::presets::CredentialPreset> = sign_ins
        .iter()
        .filter_map(|k| crate::presets::credential(k))
        .collect();
    let own = |env: &str| kinds.iter().any(|k| k.env == env);
    let others: Vec<&str> = match kinds.is_empty() {
        true => Vec::new(),
        false => crate::presets::sign_in_envs().filter(|e| !own(e)).collect(),
    };
    let mut by_env: std::collections::BTreeMap<&str, Vec<&Credential>> = Default::default();
    for c in vault.iter().filter(|c| {
        c.granted_by_default() && !others.contains(&c.env.as_str()) && !reserved(&c.name)
    }) {
        by_env.entry(&c.env).or_default().push(c);
    }
    // A sign-in that is a connection (made to sign this agent in) is
    // chosen when none of the agent's sign-ins is on by default; never one
    // that reaches more than the model (the ChatGPT apps), which is given
    // only when chosen.
    if !kinds.iter().any(|k| by_env.contains_key(k.env))
        && let Some(c) = kinds.iter().find_map(|k| {
            vault
                .iter()
                .filter(|c| {
                    c.env == k.env
                        && c.connection
                            .as_ref()
                            .is_some_and(|x| !x.reaches_chatgpt_apps())
                })
                .min_by_key(|c| plain_name(&c.name))
        })
    {
        by_env.entry(&c.env).or_default().push(c);
    }
    let (mut granted, mut notes) = (Vec::new(), Vec::new());
    if !kinds.iter().any(|k| by_env.contains_key(k.env))
        && let Some(off) = kinds.iter().find_map(|kind| {
            vault
                .iter()
                .filter(|c| c.env == kind.env)
                .map(|c| plain_name(&c.name))
                .min_by_key(|n| (n != kind.name, n.clone()))
        })
    {
        notes.push(format!(
            "The agent signs in with {off}, which new agents do not get by default; it may not sign in. Grant it with --cred {off}, or turn it on with: dine cred default {off} on"
        ));
    }
    for (env, mut accounts) in by_env {
        accounts.sort_by_key(|c| plain_name(&c.name));
        let kind = crate::presets::CREDENTIALS.iter().find(|p| p.env == env);
        let at = kind
            .and_then(|k| accounts.iter().position(|c| plain_name(&c.name) == k.name))
            .unwrap_or(0);
        let chosen = accounts.remove(at);
        granted.push(chosen.name.clone());
        if !accounts.is_empty() {
            let left: Vec<String> = accounts.iter().map(|c| plain_name(&c.name)).collect();
            notes.push(format!(
                "Gave the agent {} for {env}; {} {} left out. Choose with --cred.",
                plain_name(&chosen.name),
                left.join(", "),
                if left.len() == 1 { "was" } else { "were" },
            ));
        }
    }
    granted.sort();
    DefaultCredentials { granted, notes }
}

/// Of what `default_credentials` gives an agent that signs in with
/// `sign_ins`, the credential it signs in to its own model with, alone.
pub fn sign_in_credentials(vault: &[Credential], sign_ins: &[&str]) -> Vec<String> {
    let envs: Vec<&str> = sign_ins
        .iter()
        .filter_map(|k| crate::presets::credential(k))
        .map(|k| k.env)
        .collect();
    default_credentials(vault, sign_ins)
        .granted
        .into_iter()
        .filter(|name| {
            vault
                .iter()
                .any(|c| &c.name == name && envs.contains(&c.env.as_str()))
        })
        .collect()
}

/// Which of `names`, held as `held` says, are more than a model sign-in:
/// any credential but one with a preset's sign-in variable that reaches
/// only that preset's hosts and nothing past its model there (not a ChatGPT
/// connection that reaches the account's apps). A name `held` lacks counts too.
pub fn powers(names: &[String], held: &[Credential]) -> Vec<String> {
    let sign_in_only = |c: &Credential| {
        !c.connection
            .as_ref()
            .is_some_and(crate::vault::Connection::reaches_chatgpt_apps)
            && crate::presets::CREDENTIALS.iter().any(|p| {
                crate::presets::sign_in_envs().any(|e| e == p.env)
                    && p.env == c.env
                    && !c.hosts.is_empty()
                    && c.hosts.iter().all(|h| p.hosts.contains(&h.as_str()))
            })
    };
    names
        .iter()
        .filter(|n| !held.iter().any(|c| &c.name == *n && sign_in_only(c)))
        .cloned()
        .collect()
}

/// The headers `c`'s real value may be swapped into: its own, else its
/// kind's, else Authorization. Never any header: GitHub, among others,
/// quotes a bad header's value back in its answer, so a value swapped into
/// any header the agent names could come back to the sandbox.
fn swap_headers(c: &crate::vault::Credential) -> Vec<String> {
    if !c.headers.is_empty() {
        return c.headers.clone();
    }
    crate::presets::CREDENTIALS
        .iter()
        .find(|p| p.env == c.env && !p.headers.is_empty())
        .map(|p| p.headers.iter().map(|h| h.to_string()).collect())
        .unwrap_or_else(|| vec!["Authorization".to_owned()])
}
