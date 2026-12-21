//! The egress proxy: every connection a sandbox opens to the outside and
//! every DNS question it asks passes here, and each is written to the
//! network audit log (`crate::netlog`, docs/notes/net-audit.md).
//!
//! msb dials each sandbox's outbound TCP and UDP through this proxy
//! (`--proxy socks5://...`) and sends its DNS here (`--dns-nameserver`),
//! each sandbox to an address of its own in 127.77.0.0/16, so the
//! address a connection arrives on says which sandbox it is: nothing the
//! sandbox sends can change that. dined lists the sandboxes and their
//! addresses in `netaudit/registry.json`; this binds each.
//!
//! It runs as its own process (`dine egress`), started by dined and
//! outliving dined's restarts as the VMs do, so a deploy cuts no
//! connection. A newer build takes over the addresses alongside it
//! (`SO_REUSEPORT`); the older one then stops taking connections and
//! leaves once its last one ends.

pub mod dns;
pub mod mitm;
pub mod peek;
pub mod process;

pub use process::{enabled, enabled_on_gvisor, ignored};

use crate::netlog::{self, Writer, now_ms};
use dine_proto::netaudit::{App, Event, HostFrom, Phase, Proto, Record};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};

/// The SOCKS5 port on each sandbox's address.
pub const SOCKS_PORT: u16 = 7454;
/// On a gVisor machine: the port a sandbox's TCP is redirected to on the
/// host end of its link (`gvisor::firewall_rules`).
pub const TRANSPARENT_PORT: u16 = 7455;
/// On a gVisor machine: where a sandbox's DNS is redirected to.
pub const DNS_PORT: u16 = 7453;

/// Where a gVisor sandbox's redirected connection may not go: what its
/// firewall drops when nothing is redirected (the host's networks, every
/// range that is not the public internet and the cloud host services), and
/// the machine's own addresses, which the proxy dialing for it would reach
/// as the host itself. Redirected packets reach the host instead of being
/// forwarded, so the proxy checks this itself.
pub fn refused_for_gvisor(ip: IpAddr) -> bool {
    if crate::addrs::host_service(ip) || crate::addrs::own().iter().any(|c| c.contains(ip)) {
        return true;
    }
    match ip {
        IpAddr::V4(v4) => crate::gvisor::PRIVATE.iter().any(|cidr| {
            let (net, bits) = cidr.split_once('/').expect("a CIDR");
            let net: Ipv4Addr = net.parse().expect("an address");
            let bits: u32 = bits.parse().expect("a length");
            let mask = if bits == 0 {
                0
            } else {
                u32::MAX << (32 - bits)
            };
            u32::from(v4) & mask == u32::from(net) & mask
        }),
        // gVisor sandboxes have IPv4 only.
        IpAddr::V6(_) => true,
    }
}

/// Where the sandbox's DNS questions come, through the proxy
/// (`dine_proto::netaudit::DNS_RELAY`).
pub fn dns_relay() -> SocketAddr {
    let (ip, port) = dine_proto::netaudit::DNS_RELAY;
    SocketAddr::from((ip, port))
}
/// Where sandbox addresses come from: 127.77.0.0/16.
pub const NET: [u8; 2] = [127, 77];

/// How long a dial may take.
const DIAL: Duration = Duration::from_secs(30);
/// How long an older proxy waits for its last connections before leaving.
const DRAIN: Duration = Duration::from_secs(12 * 3600);
/// How long a UDP flow may be quiet before it counts as ended.
const UDP_IDLE: Duration = Duration::from_secs(60);
/// The most names remembered per sandbox for its addresses.
const NAMES: usize = 4096;
/// The most connections and UDP associations one sandbox holds open at
/// once: past it, more are refused (and logged), so one sandbox cannot
/// starve the rest of the proxy's descriptors.
const PER_SANDBOX: usize = 2048;
/// How long a client may take over its SOCKS greeting and request, and a
/// DNS-over-TCP connection may sit idle.
const HANDSHAKE: Duration = Duration::from_secs(10);
const DNS_IDLE: Duration = Duration::from_secs(30);

/// The first sandbox address not in `used`.
pub fn free_addr(used: &std::collections::HashSet<Ipv4Addr>) -> Option<Ipv4Addr> {
    (1..=u16::MAX - 1)
        .map(|n| Ipv4Addr::new(NET[0], NET[1], (n >> 8) as u8, n as u8))
        .find(|a| !used.contains(a))
}

/// msb's settings for sandbox `sandbox`: msb's own (from `base`, its
/// usual config file, if there is one) with this sandbox's proxy as the
/// default every outbound connection dials through. msb reads it, from
/// `MSB_CONFIG_PATH`, when it creates the sandbox; dined sets that on every
/// msb call for the sandbox.
pub fn msb_config(
    data: &Path,
    base: Option<&Path>,
    sandbox: &str,
    addr: Ipv4Addr,
) -> anyhow::Result<PathBuf> {
    let mut cfg: serde_json::Value = base
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .filter(serde_json::Value::is_object)
        .unwrap_or_else(|| serde_json::json!({}));
    cfg["sandbox_defaults"]["outbound_proxy"] = serde_json::json!({
        "protocol": "socks5",
        "address": SocketAddr::new(addr.into(), SOCKS_PORT).to_string(),
    });
    let dir = dir(data).join("msb");
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)?;
    }
    let path = dir.join(format!("{sandbox}.json"));
    let text = serde_json::to_vec_pretty(&cfg).expect("plain data");
    if std::fs::read(&path).ok().as_deref() != Some(&text[..]) {
        crate::fsutil::write_private(&path, &text)?;
    }
    Ok(path)
}

/// The host's trusted roots, PEM, from where Linux distributions keep them.
pub fn host_roots() -> Option<String> {
    [
        "/etc/ssl/certs/ca-certificates.crt",
        "/etc/pki/tls/certs/ca-bundle.crt",
        "/etc/ssl/ca-bundle.pem",
        "/etc/ssl/cert.pem",
    ]
    .iter()
    .find_map(|p| std::fs::read_to_string(p).ok())
    .filter(|t| t.contains("-----BEGIN CERTIFICATE-----"))
}

/// msb's usual config file: `MSB_CONFIG_PATH`, else `config.json` in its home.
pub fn msb_base_config() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("MSB_CONFIG_PATH") {
        return Some(p.into());
    }
    let home = std::env::var_os("MSB_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".microsandbox")))?;
    Some(home.join("config.json"))
}

/// What dined tells the proxy about one sandbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// The workspace id.
    pub sandbox: String,
    /// A person's email, or `owner`.
    pub owner: String,
    pub addr: Ipv4Addr,
    /// The hosts msb swaps a credential in for: their HTTPS is read
    /// (`mitm`). Empty when msb does not trust the proxy's CA.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mitm: Vec<String>,
    /// Each swapped credential: its name and its value's tag
    /// (`mitm::tag`), never the value.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub creds: Vec<CredTag>,
    /// With an allowlist, the only host names it may reach (each a name or
    /// `*.` and a suffix); None: any. The proxy keeps to these, since msb
    /// cannot once the sandbox's DNS goes through the proxy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow: Option<Vec<String>>,
    /// Names it may never reach (a name or its subdomains).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deny: Vec<String>,
    /// A gVisor sandbox: `addr` is the host end of its link, where its
    /// TCP and DNS are redirected, not a SOCKS address.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub transparent: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredTag {
    pub name: String,
    pub tag: String,
}

impl Entry {
    /// Why the sandbox may not reach `name` (None: no name known), if it
    /// may not.
    pub fn refuses(&self, name: Option<&str>) -> Option<String> {
        if let Some(n) = name
            && self
                .deny
                .iter()
                .any(|d| dine_proto::netaudit::host_matches(n, d))
        {
            return Some(format!("{n} is denied by the sandbox's network rules"));
        }
        match (&self.allow, name) {
            (None, _) => None,
            (Some(list), Some(n)) if mitm::wanted(n, list) => None,
            (Some(_), Some(n)) => Some(format!("{n} is not on the sandbox's allowlist")),
            (Some(_), None) => Some("no host name, and the sandbox has an allowlist".into()),
        }
    }

    /// (tag, name) of each credential.
    pub fn creds_by_tag(&self) -> Vec<(String, String)> {
        self.creds
            .iter()
            .map(|c| (c.tag.clone(), c.name.clone()))
            .collect()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Registry {
    pub sandboxes: Vec<Entry>,
}

/// The directory dined and the proxy share under the data directory.
pub fn dir(data: &Path) -> PathBuf {
    data.join("netaudit")
}

pub fn registry_path(data: &Path) -> PathBuf {
    dir(data).join("registry.json")
}

impl Registry {
    /// The registry, or None when it cannot be read: then the proxy keeps
    /// what it has rather than letting every sandbox go.
    pub fn load(data: &Path) -> Option<Registry> {
        match std::fs::read(registry_path(data)) {
            Ok(b) => serde_json::from_slice(&b).ok(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(Registry::default()),
            Err(_) => None,
        }
    }

    pub fn save(&self, data: &Path) -> std::io::Result<()> {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir(data))?;
        crate::fsutil::write_private(
            &registry_path(data),
            &serde_json::to_vec_pretty(self).expect("plain data"),
        )
    }

    /// The address for `sandbox`: the one it has, else the first free one.
    pub fn addr_for(&mut self, sandbox: &str, owner: &str) -> Ipv4Addr {
        if let Some(e) = self.sandboxes.iter_mut().find(|e| e.sandbox == sandbox) {
            e.owner = owner.to_string();
            return e.addr;
        }
        let used: std::collections::HashSet<Ipv4Addr> =
            self.sandboxes.iter().map(|e| e.addr).collect();
        let addr = free_addr(&used).expect("fewer than 65534 sandboxes");
        self.sandboxes.push(Entry {
            sandbox: sandbox.to_string(),
            owner: owner.to_string(),
            addr,
            mitm: Vec::new(),
            creds: Vec::new(),
            allow: None,
            deny: Vec::new(),
            transparent: false,
        });
        addr
    }
}

/// One sandbox's listeners and what the proxy knows for it.
struct Bound {
    /// What the registry says now; each connection reads it as it starts.
    entry: Arc<std::sync::RwLock<Entry>>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

/// The names a sandbox looked up, by the address DNS answered: what binds
/// an address to a name, so an allowlisted name opens only its own
/// addresses (not any address a connection claims, by SNI or Host, to be
/// for it).
#[derive(Default)]
struct Names {
    by_ip: HashMap<IpAddr, Vec<(String, Instant)>>,
    order: std::collections::VecDeque<IpAddr>,
}

/// How long an answer binds an address to a name: longer than resolvers
/// cache, so a client using its cached answer still gets through.
const NAME_LIFE: Duration = Duration::from_secs(3600);

impl Names {
    fn note(&mut self, name: &str, ips: &[IpAddr]) {
        let name = name.trim_end_matches('.').to_ascii_lowercase();
        let now = Instant::now();
        for ip in ips {
            let names = self.by_ip.entry(*ip).or_insert_with(|| {
                self.order.push_back(*ip);
                Vec::new()
            });
            names.retain(|(n, at)| *n != name && at.elapsed() < NAME_LIFE);
            names.push((name.clone(), now));
            // A few names per address (a CDN's): the oldest go first.
            if names.len() > 16 {
                names.remove(0);
            }
            while self.order.len() > NAMES {
                if let Some(old) = self.order.pop_front() {
                    self.by_ip.remove(&old);
                }
            }
        }
    }

    /// The name looked up last for `ip`, for the log.
    fn get(&self, ip: &IpAddr) -> Option<String> {
        self.of(ip).pop()
    }

    /// Every name the sandbox's DNS answered `ip` for, still current.
    fn of(&self, ip: &IpAddr) -> Vec<String> {
        self.by_ip
            .get(ip)
            .map(|v| {
                v.iter()
                    .filter(|(_, at)| at.elapsed() < NAME_LIFE)
                    .map(|(n, _)| n.clone())
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// With an allowlist, why a connection to `dst` may not go on: the
/// address must be one the sandbox's own DNS answered for a name (`bound`:
/// those names; for a name the proxy resolved itself, that name), and a
/// name the connection gives (SNI or Host) must be one of them.
fn unbound(e: &Entry, dst: IpAddr, bound: &[String], given: Option<&str>) -> Option<String> {
    e.allow.as_ref()?;
    match given {
        Some(h) => {
            let h = h.trim_end_matches('.').to_ascii_lowercase();
            (!bound.contains(&h)).then(|| {
                format!("{h} was not looked up at {dst}: an allowlisted name opens only its own addresses")
            })
        }
        None => bound
            .is_empty()
            .then(|| format!("{dst} is no address the sandbox looked up, and it has an allowlist")),
    }
}

/// The proxy.
pub struct Egress {
    log: Writer,
    upstreams: Vec<SocketAddr>,
    /// The CA msb trusts for the hosts it swaps credentials in for; none:
    /// their HTTPS is relayed unread.
    keys: Option<Arc<mitm::Keys>>,
    /// The port msb ends the sandbox's TLS on (443; another in tests).
    mitm_port: std::sync::atomic::AtomicU16,
    bound: Mutex<HashMap<Ipv4Addr, Bound>>,
    next_id: AtomicU64,
    /// Connections and flows open now.
    open: Arc<AtomicUsize>,
}

/// Counts an open connection for as long as it is held.
struct OpenGuard(Arc<AtomicUsize>);

impl Drop for OpenGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Egress {
    pub fn new(
        log: Writer,
        upstreams: Vec<SocketAddr>,
        keys: Option<Arc<mitm::Keys>>,
    ) -> Arc<Egress> {
        Arc::new(Egress {
            log,
            upstreams,
            keys,
            mitm_port: std::sync::atomic::AtomicU16::new(443),
            bound: Mutex::default(),
            next_id: AtomicU64::new(now_ms() << 12),
            open: Arc::default(),
        })
    }

    /// Binds every sandbox of `reg` not bound yet, and lets go of those it
    /// no longer lists. A sandbox whose address cannot be bound now is
    /// tried again next time.
    pub fn apply(self: &Arc<Self>, reg: &Registry) {
        let mut bound = self.bound.lock().unwrap();
        bound.retain(|addr, b| {
            let keep = reg.sandboxes.iter().any(|e| e.addr == *addr);
            if !keep {
                b.tasks.iter().for_each(|t| t.abort());
            }
            keep
        });
        let mut seen = std::collections::HashSet::new();
        for e in &reg.sandboxes {
            // Two sandboxes on one address could not be told apart: neither
            // is served, so neither's traffic is put down as the other's.
            if reg.sandboxes.iter().filter(|o| o.addr == e.addr).count() > 1 {
                if seen.insert(e.addr) {
                    tracing::error!(addr = %e.addr, "two sandboxes listed on one address: serving neither");
                    if let Some(b) = bound.remove(&e.addr) {
                        b.tasks.iter().for_each(|t| t.abort());
                    }
                }
                continue;
            }
            if let Some(b) = bound.get_mut(&e.addr) {
                *b.entry.write().unwrap() = e.clone();
                continue;
            }
            match self.bind(e) {
                Ok(b) => {
                    bound.insert(e.addr, b);
                }
                Err(err) => tracing::warn!(addr = %e.addr, %err, "cannot listen for a sandbox yet"),
            }
        }
    }

    fn bind(self: &Arc<Self>, e: &Entry) -> std::io::Result<Bound> {
        if e.transparent {
            return self.bind_transparent(e);
        }
        let names: Arc<Mutex<Names>> = Arc::default();
        let socks = listen_tcp(SocketAddr::new(e.addr.into(), SOCKS_PORT))?;
        let mut tasks = Vec::new();
        let me = self.clone();
        let entry = Arc::new(std::sync::RwLock::new(e.clone()));
        let (shared, n) = (entry.clone(), names.clone());
        let held: Arc<AtomicUsize> = Arc::default();
        tasks.push(tokio::spawn(async move {
            loop {
                let s = match socks.accept().await {
                    Ok((s, _)) => s,
                    Err(err) => {
                        // Out of descriptors, say: the next try in a moment.
                        tracing::warn!(%err, "accepting a sandbox's connection");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    }
                };
                let (me, entry, n) = (me.clone(), shared.read().unwrap().clone(), n.clone());
                let held = held.clone();
                tokio::spawn(async move {
                    // Only msb, run by this user, may speak for a sandbox.
                    if !same_user(&s) {
                        tracing::warn!(peer = ?s.peer_addr().ok(), "refused a connection from another user");
                        return;
                    }
                    let Some(_slot) = Slot::take(&held) else {
                        me.blocked(&entry, None, None, "too many connections open at once");
                        return;
                    };
                    me.socks(s, entry, n).await
                });
            }
        }));
        Ok(Bound { entry, tasks })
    }

    /// A gVisor sandbox's listeners, on the host end of its link: its TCP,
    /// each connection's real destination read from the redirect, and its
    /// DNS.
    fn bind_transparent(self: &Arc<Self>, e: &Entry) -> std::io::Result<Bound> {
        let names: Arc<Mutex<Names>> = Arc::default();
        let entry = Arc::new(std::sync::RwLock::new(e.clone()));
        let tcp = listen_tcp(SocketAddr::new(e.addr.into(), TRANSPARENT_PORT))?;
        let dns_tcp = listen_tcp(SocketAddr::new(e.addr.into(), DNS_PORT))?;
        let dns_udp = Arc::new(bind_udp(SocketAddr::new(e.addr.into(), DNS_PORT))?);
        let mut tasks = Vec::new();
        let (me, shared, n) = (self.clone(), entry.clone(), names.clone());
        tasks.push(tokio::spawn(async move {
            loop {
                let Some(s) = accept(&tcp).await else {
                    continue;
                };
                let (me, e, n) = (me.clone(), shared.read().unwrap().clone(), n.clone());
                tokio::spawn(async move {
                    let _open = me.hold();
                    let Some(dst) = original_dst(&s) else {
                        return;
                    };
                    me.transparent(s, dst, e, n).await;
                });
            }
        }));
        let (me, shared, n) = (self.clone(), entry.clone(), names.clone());
        tasks.push(tokio::spawn(async move {
            loop {
                let Some(s) = accept(&dns_tcp).await else {
                    continue;
                };
                let (me, e, n) = (me.clone(), shared.read().unwrap().clone(), n.clone());
                tokio::spawn(async move {
                    let _open = me.hold();
                    me.dns_tcp(s, e, n).await
                });
            }
        }));
        let (me, shared, n) = (self.clone(), entry.clone(), names.clone());
        tasks.push(tokio::spawn(async move {
            let mut buf = vec![0u8; 65_535];
            loop {
                let Ok((len, from)) = dns_udp.recv_from(&mut buf).await else {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                };
                let q = buf[..len].to_vec();
                let (me, e, n, sock) = (
                    me.clone(),
                    shared.read().unwrap().clone(),
                    n.clone(),
                    dns_udp.clone(),
                );
                tokio::spawn(async move {
                    if let Some(a) = me.dns(&q, &e, &n).await {
                        let _ = sock.send_to(&a, from).await;
                    }
                });
            }
        }));
        Ok(Bound { entry, tasks })
    }

    /// One redirected connection of a gVisor sandbox to `dst`.
    async fn transparent(
        self: Arc<Self>,
        s: TcpStream,
        dst: SocketAddr,
        e: Entry,
        names: Arc<Mutex<Names>>,
    ) {
        if refused_for_gvisor(dst.ip()) {
            self.record(
                &e,
                now_ms(),
                Event::Blocked {
                    host: None,
                    dst_ip: Some(dst.ip().to_string()),
                    dst_port: Some(dst.port()),
                    method: None,
                    path: None,
                    credential: None,
                    reason: "not on the public internet".into(),
                    by: "egress".into(),
                },
            );
            return;
        }
        self.connect_as(s, Dst::Addr(dst), e, names, false).await;
    }

    /// Stops taking connections: every listener goes.
    pub fn stop_listening(&self) {
        for (_, b) in self.bound.lock().unwrap().drain() {
            b.tasks.iter().for_each(|t| t.abort());
        }
    }

    pub fn open_now(&self) -> usize {
        self.open.load(Ordering::Relaxed)
    }

    fn hold(&self) -> OpenGuard {
        self.open.fetch_add(1, Ordering::Relaxed);
        OpenGuard(self.open.clone())
    }

    fn blocked(&self, e: &Entry, host: Option<String>, dst: Option<SocketAddr>, why: &str) {
        self.record(
            e,
            now_ms(),
            Event::Blocked {
                host,
                dst_ip: dst.map(|d| d.ip().to_string()),
                dst_port: dst.map(|d| d.port()),
                method: None,
                path: None,
                credential: None,
                reason: why.to_string(),
                by: "egress".into(),
            },
        );
    }

    fn record(&self, e: &Entry, at_ms: u64, ev: Event) {
        self.log.log(Record {
            at_ms,
            sandbox: e.sandbox.clone(),
            owner: e.owner.clone(),
            ev,
        });
    }

    /// Answers one DNS question, noting it and its answer.
    /// Over UDP first, as resolvers expect; an answer cut short there
    /// (TC set) is asked again over TCP.
    async fn dns(&self, q: &[u8], e: &Entry, names: &Mutex<Names>) -> Option<Vec<u8>> {
        let start = Instant::now();
        let asked = dns::parse(q);
        if let Some(why) = e.refuses(asked.as_ref().map(|a| a.qname.as_str())) {
            self.blocked(e, asked.as_ref().map(|a| a.qname.clone()), None, &why);
            return dns::nxdomain(q);
        }
        let mut answer = dns::ask_udp(&self.upstreams, q).await;
        if answer.as_deref().is_some_and(dns::truncated) {
            answer = dns::ask_tcp(&self.upstreams, q).await.or(answer);
        }
        let got = answer.as_deref().and_then(dns::parse);
        if let Some(a) = &got {
            names.lock().unwrap().note(&a.qname, &a.addrs);
        }
        let (qname, qtype) = match (&asked, &got) {
            (Some(s), _) | (None, Some(s)) => (s.qname.clone(), s.qtype.clone()),
            (None, None) => ("?".into(), "?".into()),
        };
        self.record(
            e,
            now_ms(),
            Event::Dns {
                qname,
                qtype,
                rcode: match (&answer, &got) {
                    (None, _) => "timeout".into(),
                    (Some(_), Some(a)) => a.rcode.clone(),
                    (Some(_), None) => "unreadable".into(),
                },
                answers: got.map(|a| a.answers).unwrap_or_default(),
                dur_ms: start.elapsed().as_millis() as u64,
            },
        );
        answer.or_else(|| dns::servfail(q))
    }

    async fn dns_tcp(&self, mut s: TcpStream, e: Entry, names: Arc<Mutex<Names>>) {
        loop {
            let mut len = [0u8; 2];
            if !matches!(
                tokio::time::timeout(DNS_IDLE, s.read_exact(&mut len)).await,
                Ok(Ok(_))
            ) {
                return;
            }
            let mut q = vec![0u8; u16::from_be_bytes(len) as usize];
            if !matches!(
                tokio::time::timeout(HANDSHAKE, s.read_exact(&mut q)).await,
                Ok(Ok(_))
            ) {
                return;
            }
            let Some(a) = self.dns(&q, &e, &names).await else {
                return;
            };
            let mut out = (a.len() as u16).to_be_bytes().to_vec();
            out.extend_from_slice(&a);
            if s.write_all(&out).await.is_err() {
                return;
            }
        }
    }

    /// One SOCKS5 session: a CONNECT or a UDP ASSOCIATE.
    async fn socks(self: Arc<Self>, mut s: TcpStream, e: Entry, names: Arc<Mutex<Names>>) {
        let _open = self.hold();
        let _ = s.set_nodelay(true);
        let req = match tokio::time::timeout(HANDSHAKE, socks_handshake(&mut s))
            .await
            .unwrap_or_else(|_| Err(std::io::ErrorKind::TimedOut.into()))
        {
            Ok(r) => r,
            Err(err) => {
                tracing::warn!(%err, "a SOCKS handshake from msb failed");
                return;
            }
        };
        match req {
            SocksReq::Connect(Dst::Addr(a)) if a == dns_relay() => {
                // The sandbox's DNS (`dine-guest dns`): answered here.
                if s.write_all(&socks_reply(0, s.local_addr().ok()))
                    .await
                    .is_ok()
                {
                    self.dns_tcp(s, e, names).await;
                }
            }
            SocksReq::Connect(dst) => self.connect(s, dst, e, names).await,
            SocksReq::Udp => self.udp(s, e, names).await,
        }
    }

    async fn connect(
        self: Arc<Self>,
        client: TcpStream,
        dst: Dst,
        e: Entry,
        names: Arc<Mutex<Names>>,
    ) {
        self.connect_as(client, dst, e, names, true).await
    }

    /// A connection to `dst`: dialed, logged, relayed. `socks`: the client
    /// waits for a SOCKS5 reply (else it was redirected and expects none).
    async fn connect_as(
        self: Arc<Self>,
        mut client: TcpStream,
        dst: Dst,
        e: Entry,
        names: Arc<Mutex<Names>>,
        socks: bool,
    ) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let start_ms = now_ms();
        let start = Instant::now();
        let (target, socks_host) = match &dst {
            Dst::Addr(a) => (Ok(*a), None),
            Dst::Name(h, p) => (
                tokio::net::lookup_host((h.as_str(), *p))
                    .await
                    .and_then(|mut i| i.next().ok_or_else(|| std::io::ErrorKind::NotFound.into())),
                Some(h.clone()),
            ),
        };
        let dns_host = target
            .as_ref()
            .ok()
            .and_then(|a| names.lock().unwrap().get(&a.ip()));
        let (dst_ip, dst_port) = match (&target, &dst) {
            (Ok(a), _) => (a.ip().to_string(), a.port()),
            (Err(_), Dst::Name(_, p)) => (String::new(), *p),
            (Err(_), Dst::Addr(a)) => (a.ip().to_string(), a.port()),
        };
        let (host0, from0) = match (socks_host, dns_host) {
            (Some(h), _) => (Some(h), Some(HostFrom::Socks)),
            (None, Some(h)) => (Some(h), Some(HostFrom::Dns)),
            (None, None) => (None, None),
        };
        self.record(
            &e,
            start_ms,
            Event::Conn {
                id,
                phase: Phase::Open,
                proto: Proto::Tcp,
                dst_ip: dst_ip.clone(),
                dst_port,
                host: host0.clone(),
                host_from: from0,
                app: None,
                up: 0,
                down: 0,
                start_ms,
                dur_ms: 0,
                error: None,
            },
        );
        // With an allowlist, an address no lookup of the sandbox's gave:
        // no packet leaves for it.
        if let Dst::Addr(a) = &dst {
            let bound = names.lock().unwrap().of(&a.ip());
            if let Some(why) = unbound(&e, a.ip(), &bound, None) {
                if socks {
                    let _ = client.write_all(&socks_reply(2, None)).await;
                }
                self.blocked(&e, None, Some(*a), &why);
                return;
            }
        }
        // A name known before dialing that the sandbox may not reach: no
        // packet leaves for it.
        if let (Some(h), Some(why)) = (host0.as_deref(), e.refuses(host0.as_deref())) {
            if socks {
                let _ = client.write_all(&socks_reply(2, None)).await;
            }
            self.blocked(&e, Some(h.to_string()), target.as_ref().ok().copied(), &why);
            return;
        }
        let dialed = match target {
            Ok(a) => match tokio::time::timeout(DIAL, TcpStream::connect(a)).await {
                Ok(r) => r,
                Err(_) => Err(std::io::ErrorKind::TimedOut.into()),
            },
            Err(err) => Err(err),
        };
        let closed = |up, down, app, host: Option<String>, from, error| Event::Conn {
            id,
            phase: Phase::Close,
            proto: Proto::Tcp,
            dst_ip: dst_ip.clone(),
            dst_port,
            host,
            host_from: from,
            app,
            up,
            down,
            start_ms,
            dur_ms: start.elapsed().as_millis() as u64,
            error,
        };
        let upstream = match dialed {
            Ok(u) => u,
            Err(err) => {
                if socks {
                    let _ = client.write_all(&socks_reply(reply_code(&err), None)).await;
                }
                self.record(
                    &e,
                    now_ms(),
                    closed(
                        0,
                        0,
                        None,
                        host0,
                        from0,
                        Some(format!("dial: {}", err.kind())),
                    ),
                );
                return;
            }
        };
        let _ = upstream.set_nodelay(true);
        let bound = upstream.local_addr().ok();
        if socks && client.write_all(&socks_reply(0, bound)).await.is_err() {
            self.record(
                &e,
                now_ms(),
                closed(0, 0, None, host0, from0, Some("client left".into())),
            );
            return;
        }
        let (head, first) = first_bytes(&mut client, &upstream).await;
        let target_addr = upstream
            .peer_addr()
            .unwrap_or_else(|_| SocketAddr::from((Ipv4Addr::UNSPECIFIED, dst_port)));
        // The name the sandbox's first bytes give, else the one it looked up:
        // nothing it sent goes on to a name it may not reach.
        let named = match &first {
            peek::First::Tls { sni: Some(h) } | peek::First::Http { host: Some(h) } => {
                Some(h.clone())
            }
            _ => host0.clone(),
        };
        let given = match &first {
            peek::First::Tls { sni: Some(h) } | peek::First::Http { host: Some(h) } => {
                Some(h.as_str())
            }
            _ => None,
        };
        let bound = match &dst {
            Dst::Name(h, _) => vec![h.trim_end_matches('.').to_ascii_lowercase()],
            Dst::Addr(_) => names.lock().unwrap().of(&target_addr.ip()),
        };
        let refusal =
            unbound(&e, target_addr.ip(), &bound, given).or_else(|| e.refuses(named.as_deref()));
        if let Some(why) = refusal {
            self.blocked(&e, named, Some(target_addr), &why);
            self.record(
                &e,
                now_ms(),
                closed(0, 0, None, host0, from0, Some("refused".into())),
            );
            return;
        }
        let r = match (&first, &self.keys) {
            // msb ends the sandbox's TLS on 443 only; elsewhere the
            // sandbox's own TLS reaches here and must pass unread.
            (peek::First::Tls { sni: Some(h) }, Some(keys))
                if dst_port == self.mitm_port.load(Ordering::Relaxed)
                    && mitm::wanted(h, &e.mitm) =>
            {
                let (up, down) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
                let client = Counting::new(client, up.clone());
                let upstream = Counting::new(upstream, down.clone());
                let served = mitm::serve(
                    self.clone(),
                    e.clone(),
                    keys.clone(),
                    id,
                    h.clone(),
                    client,
                    head,
                    upstream,
                    target_addr,
                )
                .await;
                Relayed {
                    up: up.load(Ordering::Relaxed),
                    down: down.load(Ordering::Relaxed),
                    first: first.clone(),
                    error: served.err().map(|e| format!("{e:#}")),
                }
            }
            _ => relay(client, upstream, head, first).await,
        };
        let (app, host, from) = match &r.first {
            peek::First::Tls { sni: Some(h) } => {
                (Some(App::Tls), Some(h.clone()), Some(HostFrom::Sni))
            }
            peek::First::Tls { sni: None } => (Some(App::Tls), host0, from0),
            peek::First::Http { host: Some(h) } => {
                (Some(App::Http), Some(h.clone()), Some(HostFrom::Http))
            }
            peek::First::Http { host: None } => (Some(App::Http), host0, from0),
            peek::First::Other => (Some(App::Other), host0, from0),
            peek::First::More => (None, host0, from0),
        };
        self.record(&e, now_ms(), closed(r.up, r.down, app, host, from, r.error));
    }

    /// A UDP ASSOCIATE: datagrams from msb carry their destination in a
    /// SOCKS header; each destination is a flow, ended when it goes quiet
    /// or the association ends.
    async fn udp(self: Arc<Self>, mut control: TcpStream, e: Entry, names: Arc<Mutex<Names>>) {
        let relay = match UdpSocket::bind(SocketAddr::new(e.addr.into(), 0)).await {
            Ok(s) => s,
            Err(_) => {
                let _ = control.write_all(&socks_reply(1, None)).await;
                return;
            }
        };
        let out = match UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await {
            Ok(s) => s,
            Err(_) => {
                let _ = control.write_all(&socks_reply(1, None)).await;
                return;
            }
        };
        let out6 = UdpSocket::bind((std::net::Ipv6Addr::UNSPECIFIED, 0))
            .await
            .ok();
        if control
            .write_all(&socks_reply(0, relay.local_addr().ok()))
            .await
            .is_err()
        {
            return;
        }
        struct Flow {
            id: u64,
            start_ms: u64,
            start: Instant,
            last: Instant,
            up: u64,
            down: u64,
            host: Option<String>,
        }
        let mut flows: HashMap<SocketAddr, Flow> = HashMap::new();
        let mut refused: std::collections::HashSet<SocketAddr> = Default::default();
        let mut client: Option<SocketAddr> = None;
        let (mut b_in, mut b_out, mut b_out6) =
            (vec![0u8; 65_535], vec![0u8; 65_535], vec![0u8; 65_535]);
        let mut ctl = [0u8; 1];
        let mut tick = tokio::time::interval(Duration::from_secs(10));
        let end_flow = |me: &Egress, dst: SocketAddr, f: Flow| {
            me.record(
                &e,
                now_ms(),
                Event::Conn {
                    id: f.id,
                    phase: Phase::Close,
                    proto: Proto::Udp,
                    dst_ip: dst.ip().to_string(),
                    dst_port: dst.port(),
                    host: f.host.clone(),
                    host_from: f.host.as_ref().map(|_| HostFrom::Dns),
                    app: None,
                    up: f.up,
                    down: f.down,
                    start_ms: f.start_ms,
                    dur_ms: f.start.elapsed().as_millis() as u64,
                    error: None,
                },
            );
        };
        loop {
            tokio::select! {
                r = control.read(&mut ctl) => {
                    if matches!(r, Ok(0) | Err(_)) { break; }
                }
                r = relay.recv_from(&mut b_in) => {
                    let Ok((n, from)) = r else { break };
                    // Only the address that opened the association may use it.
                    match client {
                        Some(c) if c != from => continue,
                        Some(_) => {}
                        // The first datagram must come from this user's socket.
                        None if same_user_udp(from, relay.local_addr().ok()) => client = Some(from),
                        None => continue,
                    }
                    let Some((dst, payload)) = udp_unwrap(&b_in[..n]) else { continue };
                    let dst = match dst {
                        Dst::Addr(a) => a,
                        Dst::Name(h, p) => match tokio::net::lookup_host((h.as_str(), p)).await.ok().and_then(|mut i| i.next()) {
                            Some(a) => a,
                            None => continue,
                        },
                    };
                    if !flows.contains_key(&dst) {
                        let host = names.lock().unwrap().get(&dst.ip());
                        if let Some(why) = e.refuses(host.as_deref()) {
                            if refused.insert(dst) {
                                self.blocked(&e, host, Some(dst), &why);
                            }
                            continue;
                        }
                    }
                    let f = flows.entry(dst).or_insert_with(|| {
                        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
                        let host = names.lock().unwrap().get(&dst.ip());
                        let start_ms = now_ms();
                        self.record(&e, start_ms, Event::Conn {
                            id, phase: Phase::Open, proto: Proto::Udp,
                            dst_ip: dst.ip().to_string(), dst_port: dst.port(),
                            host: host.clone(), host_from: host.as_ref().map(|_| HostFrom::Dns),
                            app: None, up: 0, down: 0, start_ms, dur_ms: 0, error: None,
                        });
                        Flow { id, start_ms, start: Instant::now(), last: Instant::now(), up: 0, down: 0, host }
                    });
                    f.up += payload.len() as u64;
                    f.last = Instant::now();
                    let sock = match (dst, &out6) { (SocketAddr::V6(_), Some(s)) => s, _ => &out };
                    let _ = sock.send_to(payload, dst).await;
                }
                r = out.recv_from(&mut b_out) => {
                    let Ok((n, from)) = r else { continue };
                    if let (Some(f), Some(c)) = (flows.get_mut(&from), client) {
                        f.down += n as u64;
                        f.last = Instant::now();
                        let _ = relay.send_to(&udp_wrap(from, &b_out[..n]), c).await;
                    }
                }
                r = async { match &out6 { Some(s) => s.recv_from(&mut b_out6).await, None => std::future::pending().await } } => {
                    let Ok((n, from)) = r else { continue };
                    if let (Some(f), Some(c)) = (flows.get_mut(&from), client) {
                        f.down += n as u64;
                        f.last = Instant::now();
                        let _ = relay.send_to(&udp_wrap(from, &b_out6[..n]), c).await;
                    }
                }
                _ = tick.tick() => {
                    let quiet: Vec<SocketAddr> = flows.iter().filter(|(_, f)| f.last.elapsed() > UDP_IDLE).map(|(a, _)| *a).collect();
                    for a in quiet {
                        if let Some(f) = flows.remove(&a) { end_flow(&self, a, f); }
                    }
                }
            }
        }
        for (a, f) in flows.drain() {
            end_flow(&self, a, f);
        }
    }
}

/// A stream that counts the bytes read from it.
struct Counting<S> {
    inner: S,
    n: Arc<AtomicU64>,
}

impl<S> Counting<S> {
    fn new(inner: S, n: Arc<AtomicU64>) -> Self {
        Counting { inner, n }
    }
}

impl<S: tokio::io::AsyncRead + Unpin> tokio::io::AsyncRead for Counting<S> {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let r = std::pin::Pin::new(&mut self.inner).poll_read(cx, buf);
        let n = buf.filled().len() - before;
        self.n.fetch_add(n as u64, Ordering::Relaxed);
        r
    }
}

impl<S: tokio::io::AsyncWrite + Unpin> tokio::io::AsyncWrite for Counting<S> {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.inner).poll_write(cx, buf)
    }
    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// What a relay saw.
struct Relayed {
    up: u64,
    down: u64,
    first: peek::First,
    error: Option<String>,
}

/// The first bytes the sandbox sends, read until they say what they are
/// (`peek::first`), unless the host speaks first (SSH, SMTP): then none.
async fn first_bytes(client: &mut TcpStream, upstream: &TcpStream) -> (Vec<u8>, peek::First) {
    let mut head = Vec::new();
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        tokio::select! {
            biased;
            r = client.read(&mut buf) => match r {
                Ok(0) | Err(_) => return (head, peek::First::More),
                Ok(n) => {
                    head.extend_from_slice(&buf[..n]);
                    match peek::first(&head) {
                        peek::First::More if head.len() < peek::MAX => {}
                        first => return (head, first),
                    }
                }
            },
            _ = upstream.readable() => return (head, peek::First::More),
        }
    }
}

/// Copies both ways until both sides are done, counting bytes, `head`
/// (what the sandbox sent already) first. While `first` is not known yet,
/// it is read from what follows; nothing waits on that.
async fn relay(
    client: TcpStream,
    upstream: TcpStream,
    head: Vec<u8>,
    first: peek::First,
) -> Relayed {
    let (mut cr, mut cw) = client.into_split();
    let (mut ur, mut uw) = upstream.into_split();
    let up_task = async {
        let mut buf = vec![0u8; 64 * 1024];
        let mut first = first;
        let mut n_up = 0u64;
        let mut err = None;
        if !head.is_empty() {
            if let Err(e) = uw.write_all(&head).await {
                err = Some(format!("upstream: {}", e.kind()));
            }
            n_up += head.len() as u64;
        }
        let mut head = if first == peek::First::More {
            head
        } else {
            Vec::new()
        };
        while err.is_none() {
            match cr.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => {
                    if first == peek::First::More {
                        head.extend_from_slice(&buf[..n.min(peek::MAX.saturating_sub(head.len()))]);
                        first = match peek::first(&head) {
                            peek::First::More if head.len() >= peek::MAX => peek::First::Other,
                            f => f,
                        };
                        if first != peek::First::More {
                            head = Vec::new();
                        }
                    }
                    if let Err(e) = uw.write_all(&buf[..n]).await {
                        err = Some(format!("upstream: {}", e.kind()));
                        break;
                    }
                    n_up += n as u64;
                }
                Err(e) => {
                    err = Some(format!("sandbox: {}", e.kind()));
                    break;
                }
            }
        }
        let _ = uw.shutdown().await;
        (n_up, first, err)
    };
    let down_task = async {
        let mut buf = vec![0u8; 64 * 1024];
        let mut n_down = 0u64;
        let mut err = None;
        loop {
            match ur.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => {
                    if let Err(e) = cw.write_all(&buf[..n]).await {
                        err = Some(format!("sandbox: {}", e.kind()));
                        break;
                    }
                    n_down += n as u64;
                }
                Err(e) => {
                    err = Some(format!("upstream: {}", e.kind()));
                    break;
                }
            }
        }
        let _ = cw.shutdown().await;
        (n_down, err)
    };
    let ((up, first, e1), (down, e2)) = tokio::join!(up_task, down_task);
    Relayed {
        up,
        down,
        first,
        error: e1.or(e2),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Dst {
    Addr(SocketAddr),
    Name(String, u16),
}

enum SocksReq {
    Connect(Dst),
    Udp,
}

/// Reads a SOCKS5 greeting (no authentication: the address the sandbox's
/// msb dials is what names it) and request.
async fn socks_handshake(s: &mut TcpStream) -> std::io::Result<SocksReq> {
    use std::io::{Error, ErrorKind};
    let bad = |m: &str| Error::new(ErrorKind::InvalidData, m.to_string());
    let mut hdr = [0u8; 2];
    s.read_exact(&mut hdr).await?;
    if hdr[0] != 5 {
        return Err(bad("not socks5"));
    }
    let mut methods = vec![0u8; hdr[1] as usize];
    s.read_exact(&mut methods).await?;
    if !methods.contains(&0) {
        s.write_all(&[5, 0xff]).await?;
        return Err(bad("no acceptable method"));
    }
    s.write_all(&[5, 0]).await?;
    let mut req = [0u8; 4];
    s.read_exact(&mut req).await?;
    let dst = read_addr(s, req[3]).await?;
    match req[1] {
        1 => Ok(SocksReq::Connect(dst)),
        3 => Ok(SocksReq::Udp),
        _ => {
            s.write_all(&socks_reply(7, None)).await?;
            Err(bad("command not supported"))
        }
    }
}

async fn read_addr(s: &mut TcpStream, atyp: u8) -> std::io::Result<Dst> {
    let mut port = [0u8; 2];
    Ok(match atyp {
        1 => {
            let mut a = [0u8; 4];
            s.read_exact(&mut a).await?;
            s.read_exact(&mut port).await?;
            Dst::Addr(SocketAddr::new(
                Ipv4Addr::from(a).into(),
                u16::from_be_bytes(port),
            ))
        }
        4 => {
            let mut a = [0u8; 16];
            s.read_exact(&mut a).await?;
            s.read_exact(&mut port).await?;
            Dst::Addr(SocketAddr::new(
                std::net::Ipv6Addr::from(a).into(),
                u16::from_be_bytes(port),
            ))
        }
        3 => {
            let mut n = [0u8; 1];
            s.read_exact(&mut n).await?;
            let mut name = vec![0u8; n[0] as usize];
            s.read_exact(&mut name).await?;
            s.read_exact(&mut port).await?;
            Dst::Name(
                String::from_utf8_lossy(&name).into_owned(),
                u16::from_be_bytes(port),
            )
        }
        _ => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "address type",
            ));
        }
    })
}

/// A SOCKS5 reply with code `rep` and the bound address.
fn socks_reply(rep: u8, bound: Option<SocketAddr>) -> Vec<u8> {
    let mut r = vec![5, rep, 0];
    match bound {
        Some(SocketAddr::V6(a)) => {
            r.push(4);
            r.extend_from_slice(&a.ip().octets());
            r.extend_from_slice(&a.port().to_be_bytes());
        }
        Some(SocketAddr::V4(a)) => {
            r.push(1);
            r.extend_from_slice(&a.ip().octets());
            r.extend_from_slice(&a.port().to_be_bytes());
        }
        None => r.extend_from_slice(&[1, 0, 0, 0, 0, 0, 0]),
    }
    r
}

fn reply_code(e: &std::io::Error) -> u8 {
    use std::io::ErrorKind::*;
    match e.kind() {
        ConnectionRefused => 5,
        HostUnreachable => 4,
        NetworkUnreachable => 3,
        TimedOut => 4,
        _ => 1,
    }
}

/// A SOCKS5 UDP datagram's destination and payload.
fn udp_unwrap(d: &[u8]) -> Option<(Dst, &[u8])> {
    if d.len() < 4 || d[2] != 0 {
        return None; // fragments are not taken
    }
    let (dst, at) = match d[3] {
        1 if d.len() >= 10 => (
            Dst::Addr(SocketAddr::new(
                Ipv4Addr::new(d[4], d[5], d[6], d[7]).into(),
                u16::from_be_bytes([d[8], d[9]]),
            )),
            10,
        ),
        4 if d.len() >= 22 => {
            let mut a = [0u8; 16];
            a.copy_from_slice(&d[4..20]);
            (
                Dst::Addr(SocketAddr::new(
                    std::net::Ipv6Addr::from(a).into(),
                    u16::from_be_bytes([d[20], d[21]]),
                )),
                22,
            )
        }
        3 if d.len() >= 5 => {
            let n = d[4] as usize;
            let end = 5 + n;
            if d.len() < end + 2 {
                return None;
            }
            (
                Dst::Name(
                    String::from_utf8_lossy(&d[5..end]).into_owned(),
                    u16::from_be_bytes([d[end], d[end + 1]]),
                ),
                end + 2,
            )
        }
        _ => return None,
    };
    Some((dst, &d[at..]))
}

fn udp_wrap(from: SocketAddr, payload: &[u8]) -> Vec<u8> {
    let mut out = socks_reply(0, Some(from));
    out[0] = 0;
    out[1] = 0;
    out.extend_from_slice(payload);
    out
}

/// A TCP listener another process may share (`SO_REUSEPORT`), for the
/// handover to a newer proxy.
fn listen_tcp(addr: SocketAddr) -> std::io::Result<TcpListener> {
    use rustix::net::{AddressFamily, SocketType, sockopt};
    let fd = rustix::net::socket(AddressFamily::INET, SocketType::STREAM, None)?;
    sockopt::set_socket_reuseaddr(&fd, true)?;
    sockopt::set_socket_reuseport(&fd, true)?;
    rustix::net::bind(&fd, &addr)?;
    rustix::net::listen(&fd, 1024)?;
    let l = std::net::TcpListener::from(fd);
    l.set_nonblocking(true)?;
    TcpListener::from_std(l)
}

/// Where a connection the gVisor firewall redirected was going. gVisor,
/// and its redirect, exist on Linux only.
#[cfg(target_os = "linux")]
fn original_dst(s: &TcpStream) -> Option<SocketAddr> {
    rustix::net::sockopt::ip_original_dst(s)
        .ok()
        .map(SocketAddr::V4)
}

#[cfg(not(target_os = "linux"))]
fn original_dst(_: &TcpStream) -> Option<SocketAddr> {
    None
}

/// A sandbox's share of open connections, given back on drop.
struct Slot(Arc<AtomicUsize>);

impl Slot {
    fn take(held: &Arc<AtomicUsize>) -> Option<Slot> {
        let n = held.fetch_add(1, Ordering::Relaxed);
        let slot = Slot(held.clone());
        (n < PER_SANDBOX).then_some(slot)
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Whether the other end of `s`, a loopback connection, is a socket of
/// this process's user: the kernel's socket table says whose it is.
fn same_user(s: &TcpStream) -> bool {
    let (Ok(local), Ok(peer)) = (s.local_addr(), s.peer_addr()) else {
        return false;
    };
    let table = std::fs::read_to_string("/proc/net/tcp").unwrap_or_default();
    owner_of_socket(&table, peer, Some(local)) == Some(rustix::process::geteuid().as_raw())
}

/// The same for a UDP socket at `from` sending to `to`.
fn same_user_udp(from: SocketAddr, to: Option<SocketAddr>) -> bool {
    let table = std::fs::read_to_string("/proc/net/udp").unwrap_or_default();
    // A UDP socket that never connected has no remote address.
    owner_of_socket(&table, from, None)
        .or_else(|| to.and_then(|t| owner_of_socket(&table, from, Some(t))))
        == Some(rustix::process::geteuid().as_raw())
}

/// The uid owning the IPv4 socket at `local` (connected to `remote`, if
/// given) in a /proc/net/tcp or udp table.
fn owner_of_socket(table: &str, local: SocketAddr, remote: Option<SocketAddr>) -> Option<u32> {
    let hex = |a: SocketAddr| match a {
        SocketAddr::V4(v4) => Some(format!(
            "{:08X}:{:04X}",
            u32::from_le_bytes(v4.ip().octets()),
            v4.port()
        )),
        SocketAddr::V6(_) => None,
    };
    let want_local = hex(local)?;
    let want_remote = match remote {
        Some(r) => Some(hex(r)?),
        None => None,
    };
    table.lines().skip(1).find_map(|l| {
        let f: Vec<&str> = l.split_whitespace().collect();
        let (lo, re, uid) = (f.get(1)?, f.get(2)?, f.get(7)?);
        let remote_ok = match &want_remote {
            Some(r) => re == r,
            None => re.ends_with(":0000"),
        };
        (*lo == want_local && remote_ok)
            .then(|| uid.parse().ok())
            .flatten()
    })
}

/// The next connection on `l`; None after a moment when accepting fails
/// (out of descriptors, say), so the caller tries again.
async fn accept(l: &TcpListener) -> Option<TcpStream> {
    match l.accept().await {
        Ok((s, _)) => Some(s),
        Err(err) => {
            tracing::warn!(%err, "accepting a sandbox's connection");
            tokio::time::sleep(Duration::from_millis(100)).await;
            None
        }
    }
}

fn bind_udp(addr: SocketAddr) -> std::io::Result<UdpSocket> {
    use rustix::net::{AddressFamily, SocketType, sockopt};
    let fd = rustix::net::socket(AddressFamily::INET, SocketType::DGRAM, None)?;
    sockopt::set_socket_reuseaddr(&fd, true)?;
    sockopt::set_socket_reuseport(&fd, true)?;
    rustix::net::bind(&fd, &addr)?;
    let s = std::net::UdpSocket::from(fd);
    s.set_nonblocking(true)?;
    UdpSocket::from_std(s)
}

/// `dine egress`: the proxy's process. Writes its pid and build where
/// dined finds them, follows the registry, and on SIGTERM stops taking
/// connections and leaves once the last one ends.
pub async fn run(data: &Path) -> anyhow::Result<()> {
    let d = dir(data);
    // Every sandbox's connections are this one process's descriptors.
    let lim = rustix::process::getrlimit(rustix::process::Resource::Nofile);
    let _ = rustix::process::setrlimit(
        rustix::process::Resource::Nofile,
        rustix::process::Rlimit {
            current: lim.maximum,
            maximum: lim.maximum,
        },
    );
    let conf = std::fs::read_to_string("/etc/resolv.conf").unwrap_or_default();
    let upstreams = dns::resolvers(&conf);
    if upstreams.is_empty() {
        tracing::error!("no resolver in /etc/resolv.conf: sandboxes' DNS questions will fail");
    }
    // dined hands the CA over on stdin, never on disk in the clear.
    let material: Option<mitm::Material> = {
        use std::io::Read;
        let mut text = String::new();
        let _ = std::io::stdin().take(1 << 20).read_to_string(&mut text);
        match text.trim() {
            "" => None,
            t => Some(serde_json::from_str(t)?),
        }
    };
    let keys = match &material {
        Some(m) => Some(Arc::new(mitm::Keys::new(m)?)),
        None => None,
    };
    let log = Writer::start(
        &data.join(netlog::DIR),
        "egress",
        netlog::Opts {
            key: material.as_ref().and_then(|m| m.log_key().ok()),
            ..netlog::Opts::default()
        },
    )?;
    if keys.is_none() {
        tracing::warn!("no CA handed over: HTTPS with swapped credentials is relayed unread");
    }
    let me = Egress::new(log.clone(), upstreams, keys);
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let mut tick = tokio::time::interval(Duration::from_millis(500));
    // Take every address alongside the proxy that runs now, then tell it
    // to leave: no moment without a listener.
    let older = process::running(data).filter(|p| *p != std::process::id());
    let reg = Registry::load(data).unwrap_or_default();
    me.apply(&reg);
    let mut last = Some(reg);
    crate::fsutil::write_private(
        &d.join("egress.pid"),
        std::process::id().to_string().as_bytes(),
    )?;
    if let Some(pid) = older {
        let pid = rustix::process::Pid::from_raw(pid as i32);
        if let Some(pid) = pid {
            let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
        }
    }
    loop {
        tokio::select! {
            _ = tick.tick() => {
                let Some(reg) = Registry::load(data) else { continue };
                if last.as_ref() != Some(&reg) || me.bound.lock().unwrap().len() < reg.sandboxes.len() {
                    me.apply(&reg);
                    last = Some(reg);
                }
            }
            _ = term.recv() => break,
        }
    }
    me.stop_listening();
    let until = Instant::now() + DRAIN;
    while me.open_now() > 0 && Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    log.close();
    Ok(())
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)] // stand-ins for third-party servers
mod tests;
