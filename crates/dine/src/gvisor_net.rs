//! A gVisor sandbox's network when it may hold credentials
//! (`DINE_GVISOR_CREDS=1`, docs/design/credential-proxy.md): its namespace
//! has no link to the host, only a veth pair inside it, `eth0` for gVisor
//! and `dnet` for dine-net, which runs microsandbox's network engine on
//! `dnet`'s frames and swaps placeholders for real values as msb does.
//!
//! dined opens the `AF_PACKET` socket on `dnet` (it is root; the socket
//! stays in the sandbox's namespace) and starts dine-net as an
//! unprivileged user with that socket and, on its stdin, the secrets and
//! the CA. dine-net prints where the guest is (its MAC, address and
//! gateway), and dined sets `eth0` to it.

use std::os::fd::{AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};

/// The CA a machine's gVisor sandboxes trust for dine-net, PEM. Made once
/// by dined and kept sealed; its key goes only to dine-net, on its stdin.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Ca {
    pub cert_pem: String,
    pub key_pem: String,
}

impl std::fmt::Debug for Ca {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Ca { .. }")
    }
}

impl Ca {
    /// A new CA, for 10 years, that may sign end certificates only.
    pub fn make() -> anyhow::Result<Ca> {
        use rcgen::{BasicConstraints, CertificateParams, IsCa, KeyUsagePurpose};
        let key = rcgen::KeyPair::generate()?;
        let mut ca = CertificateParams::new(Vec::<String>::new())?;
        ca.distinguished_name
            .push(rcgen::DnType::CommonName, "dine-net sandbox CA");
        ca.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        ca.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        ca.not_before = rcgen::date_time_ymd(2026, 1, 1);
        ca.not_after = rcgen::date_time_ymd(2036, 1, 1);
        let cert = ca.self_signed(&key)?;
        Ok(Ca {
            cert_pem: pem("CERTIFICATE", cert.der()),
            key_pem: pem("PRIVATE KEY", &key.serialize_der()),
        })
    }
}

/// `der` as PEM, under `label`.
fn pem(label: &str, der: &[u8]) -> String {
    let b64 = data_encoding::BASE64.encode(der);
    let mut out = format!("-----BEGIN {label}-----\n");
    for line in b64.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(line).expect("base64"));
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out
}

/// What one sandbox's network is made from: dine-net's secret rules (real
/// values among them) and CA, and what the guest is given.
pub struct NetPlan {
    secrets: Vec<crate::policy::NetSecret>,
    ca: Option<Ca>,
    /// The guest's variables: placeholders and plain values.
    pub env: Vec<(String, String)>,
    /// The CA's certificate, which the guest trusts.
    pub ca_cert: String,
}

impl std::fmt::Debug for NetPlan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let vars: Vec<&str> = self.env.iter().map(|(k, _)| k.as_str()).collect();
        write!(f, "NetPlan({vars:?})")
    }
}

impl NetPlan {
    pub fn new(secrets: crate::policy::NetSecrets, ca: &Ca) -> NetPlan {
        NetPlan {
            secrets: secrets.secrets,
            ca: Some(ca.clone()),
            env: secrets.env,
            ca_cert: ca.cert_pem.clone(),
        }
    }

    /// A network with no credential: what the base image is built with.
    pub fn empty() -> NetPlan {
        NetPlan {
            secrets: Vec::new(),
            ca: None,
            env: Vec::new(),
            ca_cert: String::new(),
        }
    }

    /// dine-net's stdin (`dine_net::Settings`), JSON, its DNS going to
    /// `nameservers`.
    fn settings(&self, nameservers: &[std::net::Ipv4Addr]) -> Vec<u8> {
        #[derive(serde::Serialize)]
        struct Settings<'a> {
            secrets: &'a [crate::policy::NetSecret],
            ca_cert: &'a str,
            ca_key: &'a str,
            nameservers: &'a [std::net::Ipv4Addr],
        }
        let (cert, key) = self
            .ca
            .as_ref()
            .map_or(("", ""), |c| (c.cert_pem.as_str(), c.key_pem.as_str()));
        serde_json::to_vec(&Settings {
            secrets: &self.secrets,
            ca_cert: cert,
            ca_key: key,
            nameservers,
        })
        .expect("plain data")
    }

    /// Every variable a command in the sandbox gets beside its own: the
    /// placeholders, and the CA bundle (which holds this CA) for tools
    /// that do not read the system's on their own.
    pub fn guest_env(&self) -> Vec<String> {
        let mut out: Vec<String> = self.env.iter().map(|(k, v)| format!("{k}={v}")).collect();
        out.push(format!("SSL_CERT_FILE={GUEST_BUNDLE}"));
        out.push(format!("NODE_EXTRA_CA_CERTS={GUEST_BUNDLE}"));
        out
    }
}

/// The system CA bundle in the base image (Debian's).
pub const GUEST_BUNDLE: &str = "/etc/ssl/certs/ca-certificates.crt";
/// Where the guest keeps dine-net's CA, for `update-ca-certificates`.
pub const GUEST_CA: &str = "/usr/local/share/ca-certificates/dine-net.crt";

/// Run as root in the guest with the CA's certificate on stdin: puts it
/// at `GUEST_CA` and into the system bundle.
pub const TRUST_CA: [&str; 5] = [
    "sh",
    "-c",
    "mkdir -p \"${1%/*}\" && cat > \"$1\" && update-ca-certificates >/dev/null",
    "sh",
    GUEST_CA,
];

/// Where the guest is, as dine-net printed it.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct Guest {
    pub mac: String,
    pub address: std::net::Ipv4Addr,
    pub prefix: u8,
    pub gateway: std::net::Ipv4Addr,
}

/// The dine-net program: `DINE_NET`, else beside this dine.
pub fn bin() -> PathBuf {
    std::env::var_os("DINE_NET")
        .map(PathBuf::from)
        .or_else(|| Some(std::env::current_exe().ok()?.with_file_name("dine-net")))
        .unwrap_or_else(|| "dine-net".into())
}

/// The user dine-net runs as: `DINE_NET_USER` (`uid:gid`), else nobody.
fn user() -> (u32, u32) {
    std::env::var("DINE_NET_USER")
        .ok()
        .and_then(|v| {
            let (u, g) = v.split_once(':')?;
            Some((u.parse().ok()?, g.parse().ok()?))
        })
        .unwrap_or((65534, 65534))
}

const PID_FILE: &str = "dine-net.pid";

/// The namespace the guest's own network lives in, beside `sandbox`'s
/// (where dine-net runs, with the sandbox's link to the host).
pub fn guest_ns(sandbox: &str) -> String {
    format!("{sandbox}-g")
}

/// Gives a sandbox its network. `engine_ns` is the namespace with its link
/// to the host, made already (`Gvisor::net_up`: the host's firewall drops
/// what it sends to the host itself and to private ranges). This makes
/// `guest_ns`, whose only link is `eth0`, paired with `dnet` in
/// `engine_ns`; starts dine-net in `engine_ns` on `dnet`'s frames, its DNS
/// to `nameservers`; and sets `eth0` where dine-net says. `dir` is the
/// sandbox's directory (pid file and log).
pub async fn up(
    engine_ns: &str,
    guest_ns: &str,
    dir: &Path,
    plan: &NetPlan,
    nameservers: &[std::net::Ipv4Addr],
    ip: impl AsyncFn(&[&str]) -> anyhow::Result<String>,
) -> anyhow::Result<Guest> {
    let engine_path = Path::new("/run/netns").join(engine_ns);
    down(dir, &engine_path);
    let _ = ip(&["netns", "delete", guest_ns]).await;
    ip(&["netns", "add", guest_ns]).await?;
    ip(&[
        "-n", engine_ns, "link", "add", "dnet", "type", "veth", "peer", "name", "eth0", "netns",
        guest_ns,
    ])
    .await?;
    ip(&["-n", engine_ns, "link", "set", "dnet", "up"]).await?;
    ip(&["-n", guest_ns, "link", "set", "lo", "up"]).await?;
    let sock = packet_socket(&engine_path, "dnet")?;
    let guest = start(dir, plan, sock, nameservers, &engine_path).await?;
    let (cidr, gateway) = (
        format!("{}/{}", guest.address, guest.prefix),
        guest.gateway.to_string(),
    );
    for args in [
        ["link", "set", "eth0", "address", guest.mac.as_str()].as_slice(),
        &["addr", "add", &cidr, "dev", "eth0"],
        &["link", "set", "eth0", "up"],
        &["route", "add", "default", "via", &gateway],
    ] {
        let mut a = vec!["-n", guest_ns];
        a.extend_from_slice(args);
        if let Err(e) = ip(&a).await {
            down(dir, &engine_path);
            return Err(e);
        }
    }
    Ok(guest)
}

/// Ends sandbox `dir`'s dine-net, if it runs: the process its pid file
/// names, only if it is in network namespace `engine_ns` (a pid can be
/// another process's by now), or, with that namespace gone, only if it is
/// a dine-net.
pub fn down(dir: &Path, engine_ns: &Path) {
    use std::os::unix::fs::MetadataExt;
    let Some(pid) = std::fs::read_to_string(dir.join(PID_FILE))
        .ok()
        .and_then(|p| p.trim().parse::<i32>().ok())
    else {
        return;
    };
    let its_ns = std::fs::metadata(format!("/proc/{pid}/ns/net")).map(|m| (m.dev(), m.ino()));
    let ours = match (std::fs::metadata(engine_ns), its_ns) {
        (Ok(ns), Ok(its)) => (ns.dev(), ns.ino()) == its,
        (Err(_), Ok(_)) => std::fs::read(format!("/proc/{pid}/cmdline"))
            .ok()
            .and_then(|c| {
                let prog = c.split(|b| *b == 0).next()?.to_vec();
                Some(Path::new(std::ffi::OsStr::from_bytes(&prog)).file_name()? == "dine-net")
            })
            .unwrap_or(false),
        (_, Err(_)) => false,
    };
    if ours && let Some(pid) = rustix::process::Pid::from_raw(pid) {
        let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
    }
    let _ = std::fs::remove_file(dir.join(PID_FILE));
}

use std::os::unix::ffi::OsStrExt;

/// gVisor runs on Linux only.
#[cfg(not(target_os = "linux"))]
fn packet_socket(_: &Path, _: &str) -> anyhow::Result<OwnedFd> {
    anyhow::bail!("dine-net runs on Linux only")
}

/// An `AF_PACKET` socket on link `link` of namespace `netns`, made from a
/// thread that joins the namespace; the socket stays in it.
#[cfg(target_os = "linux")]
fn packet_socket(netns: &Path, link: &str) -> anyhow::Result<OwnedFd> {
    use std::os::fd::FromRawFd;
    let ns = std::fs::File::open(netns)?;
    let link = std::ffi::CString::new(link)?;
    #[allow(unsafe_code)]
    std::thread::spawn(move || -> anyhow::Result<OwnedFd> {
        // SAFETY: plain syscalls on descriptors this thread holds; the
        // thread joins the namespace and ends without touching anything else.
        unsafe {
            if libc::setns(ns.as_raw_fd(), libc::CLONE_NEWNET) != 0 {
                anyhow::bail!(
                    "joining the sandbox's network: {}",
                    std::io::Error::last_os_error()
                );
            }
            let proto = (libc::ETH_P_ALL as u16).to_be() as i32;
            let fd = libc::socket(libc::AF_PACKET, libc::SOCK_RAW | libc::SOCK_CLOEXEC, proto);
            if fd < 0 {
                anyhow::bail!("a packet socket: {}", std::io::Error::last_os_error());
            }
            let sock = OwnedFd::from_raw_fd(fd);
            let index = libc::if_nametoindex(link.as_ptr());
            if index == 0 {
                anyhow::bail!("no link {link:?} in the sandbox's network");
            }
            let mut addr: libc::sockaddr_ll = std::mem::zeroed();
            addr.sll_family = libc::AF_PACKET as u16;
            addr.sll_protocol = libc::ETH_P_ALL as u16;
            addr.sll_protocol = addr.sll_protocol.to_be();
            addr.sll_ifindex = index as i32;
            if libc::bind(
                fd,
                (&addr as *const libc::sockaddr_ll).cast(),
                std::mem::size_of::<libc::sockaddr_ll>() as u32,
            ) != 0
            {
                anyhow::bail!("binding to {link:?}: {}", std::io::Error::last_os_error());
            }
            Ok(sock)
        }
    })
    .join()
    .map_err(|_| anyhow::anyhow!("the thread opening the packet socket panicked"))?
}

/// The descriptor dine-net finds its socket on.
const NET_FD: i32 = 3;

/// Starts dine-net on `sock` for `plan`, inside network namespace
/// `engine_ns` (its own connections leave from there, through the host's
/// firewall), in its own session so it outlives dined, and reads where the
/// guest is.
async fn start(
    dir: &Path,
    plan: &NetPlan,
    sock: OwnedFd,
    nameservers: &[std::net::Ipv4Addr],
    engine_ns: &Path,
) -> anyhow::Result<Guest> {
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("dine-net.log"))?;
    let settings = plan.settings(nameservers);
    let ns = std::fs::File::open(engine_ns)?;
    let pid_file = dir.join(PID_FILE);
    // A thread of its own joins the namespace and starts dine-net from
    // there, so the child is born in it; the thread then ends.
    let started = tokio::task::spawn_blocking(move || {
        std::thread::spawn(move || spawn_in(&ns, sock, log, &settings, &pid_file))
            .join()
            .map_err(|_| anyhow::anyhow!("the thread starting dine-net panicked"))?
    })
    .await?;
    let line = match started {
        Ok(line) => line,
        Err(e) => {
            down(dir, engine_ns);
            let tail = std::fs::read_to_string(dir.join("dine-net.log")).unwrap_or_default();
            let tail: String = tail.lines().rev().take(5).collect::<Vec<_>>().join(" | ");
            anyhow::bail!("dine-net did not start: {e:#}: {tail}");
        }
    };
    serde_json::from_str(line.trim()).map_err(|e| {
        down(dir, engine_ns);
        anyhow::anyhow!("dine-net said {line:?}: {e}")
    })
}

#[cfg(not(target_os = "linux"))]
fn spawn_in(
    _: &std::fs::File,
    _: OwnedFd,
    _: std::fs::File,
    _: &[u8],
    _: &Path,
) -> anyhow::Result<String> {
    anyhow::bail!("dine-net runs on Linux only")
}

/// On a thread of its own: joins `ns`, starts dine-net there with `sock` as
/// `NET_FD` and `settings` on its stdin, and returns the line it prints.
#[cfg(target_os = "linux")]
fn spawn_in(
    ns: &std::fs::File,
    sock: OwnedFd,
    log: std::fs::File,
    settings: &[u8],
    pid_file: &Path,
) -> anyhow::Result<String> {
    use std::io::{BufRead, Write};
    use std::os::unix::process::CommandExt;
    #[allow(unsafe_code)]
    // SAFETY: setns on this thread only, which ends after the spawn.
    if unsafe { libc::setns(ns.as_raw_fd(), libc::CLONE_NEWNET) } != 0 {
        anyhow::bail!(
            "joining dine-net's network: {}",
            std::io::Error::last_os_error()
        );
    }
    let (uid, gid) = user();
    let raw = sock.as_raw_fd();
    let mut cmd = std::process::Command::new(bin());
    cmd.args(["--fd", &NET_FD.to_string()])
        .env_clear()
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(log)
        .uid(uid)
        .gid(gid);
    // SAFETY: only async-signal-safe calls between fork and exec.
    #[allow(unsafe_code)]
    unsafe {
        cmd.pre_exec(move || {
            // At NET_FD already, dup2 would leave it close-on-exec.
            let ok = libc::setsid() >= 0
                && match raw == NET_FD {
                    true => libc::fcntl(raw, libc::F_SETFD, 0) == 0,
                    false => libc::dup2(raw, NET_FD) >= 0,
                };
            if !ok {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| anyhow::anyhow!("starting {}: {e}", bin().display()))?;
    drop(sock);
    crate::fsutil::write_private(pid_file, child.id().to_string().as_bytes())?;
    let mut stdin = child.stdin.take().expect("piped");
    stdin.write_all(settings)?;
    drop(stdin);
    let stdout = child.stdout.take().expect("piped");
    let mut fds = [libc::pollfd {
        fd: stdout.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    }];
    #[allow(unsafe_code)]
    // SAFETY: one valid pollfd.
    let ready = unsafe { libc::poll(fds.as_mut_ptr(), 1, 20_000) };
    let mut line = String::new();
    if ready > 0 {
        let _ = std::io::BufReader::new(stdout).read_line(&mut line);
    }
    if line.is_empty() {
        let _ = child.kill();
        let _ = child.wait();
        anyhow::bail!("it printed nothing within 20 s");
    }
    // Reaped when it ends, so it never lingers as a zombie of dined.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(line)
}
