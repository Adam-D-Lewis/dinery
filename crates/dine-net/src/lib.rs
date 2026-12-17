//! microsandbox's network engine for one gVisor sandbox
//! (docs/design/credential-proxy.md). dined hands it the settings on
//! stdin and an `AF_PACKET` socket on the sandbox namespace's `dnet`
//! link; it moves frames between that socket and the engine, which swaps
//! placeholders for real values exactly as it does for msb's VMs.

use microsandbox_network::config::NetworkConfig;
use serde::Deserialize;

/// What dined hands over on stdin. Holds real values: never printed.
#[derive(Deserialize)]
pub struct Settings {
    /// The credentials the sandbox may use, as dine gives msb.
    pub secrets: Vec<Secret>,
    /// The CA the sandbox trusts, PEM: the engine signs with it.
    pub ca_cert: String,
    pub ca_key: String,
    /// Where the guest's DNS questions go: public servers, never the
    /// host's own resolver (none if empty: the engine's default).
    #[serde(default)]
    pub nameservers: Vec<std::net::IpAddr>,
}

/// One secret rule: as `dine::policy::SecretRule`, with its value.
#[derive(Deserialize)]
pub struct Secret {
    /// The secret's name (`DINE_SECRET_<hash>`).
    pub name: String,
    /// What the sandbox holds instead of the value.
    pub placeholder: String,
    pub value: String,
    /// Where the value may go: names, or `*.` and a suffix.
    pub hosts: Vec<String>,
    /// The only headers the value goes in.
    pub headers: Vec<String>,
    /// Where the placeholder may go unchanged; `*` is anywhere.
    pub passthrough: Vec<String>,
}

/// The engine's settings for `s`, the CA read from `ca_cert` and `ca_key`.
pub fn engine_config(
    s: &Settings,
    ca_cert: &std::path::Path,
    ca_key: &std::path::Path,
) -> Result<NetworkConfig, String> {
    use microsandbox_types::{HostPattern, SecretEntry, SecretSubstitution};
    let mut c = NetworkConfig::default();
    // With no secret there is nothing to swap: TLS passes through unread,
    // as for an msb sandbox with no credential.
    if !s.secrets.is_empty() {
        c.tls.enabled = true;
        c.tls.intercept_ca.cert_path = Some(ca_cert.to_path_buf());
        c.tls.intercept_ca.key_path = Some(ca_key.to_path_buf());
    }
    for x in &s.secrets {
        // A value in every header could be echoed back to the sandbox by
        // a service that reflects one; a value for any host is no rule.
        if x.headers.is_empty() {
            return Err(format!(
                "secret {} names no header to put its value in",
                x.name
            ));
        }
        if x.hosts.is_empty() {
            return Err(format!("secret {} names no host", x.name));
        }
        if x.hosts
            .iter()
            .any(|h| HostPattern::parse(h) == HostPattern::Any)
        {
            return Err(format!("secret {} would go to any host", x.name));
        }
        c.secrets.secrets.push(SecretEntry {
            env_var: x.name.clone(),
            value: x.value.clone().into(),
            source: None,
            placeholder: x.placeholder.clone(),
            allowed_hosts: x.hosts.iter().map(|h| HostPattern::parse(h)).collect(),
            substitution: SecretSubstitution {
                headers: true,
                header_fields: x.headers.clone(),
                query: false,
                body: false,
            },
            passthrough_hosts: x
                .passthrough
                .iter()
                .map(|h| HostPattern::parse(h))
                .collect(),
            violation_action: None,
            require_tls_identity: true,
        });
    }
    // The guest's DNS to public servers only (a host's own resolver can
    // answer names of its private networks), and bounds on what one guest
    // can make its engine hold open (msb's own multi-tenant caps).
    let mut b = microsandbox_network::builder::NetworkBuilder::from_config(c)
        .max_tcp_connections(MAX_CONNECTIONS)
        .max_udp_connections(MAX_CONNECTIONS);
    if !s.nameservers.is_empty() {
        let servers: Vec<std::net::SocketAddr> = s
            .nameservers
            .iter()
            .map(|ip| std::net::SocketAddr::new(*ip, 53))
            .collect();
        b = b.dns(|d| d.nameservers(servers));
    }
    b.build().map_err(|e| format!("settings: {e}"))
}

/// The most TCP connections, and UDP flows, one guest keeps open at once.
const MAX_CONNECTIONS: usize = 1024;

/// Where the sandbox's side is, as dined configures `eth0` from it.
#[derive(serde::Serialize, Debug)]
pub struct Guest {
    pub mac: String,
    pub address: std::net::Ipv4Addr,
    pub prefix: u8,
    pub gateway: std::net::Ipv4Addr,
}

/// The size of the virtio-net header the engine's frames carry.
const HDR: usize = 12;

/// A file only this process can read, holding `bytes`, never on disk:
/// the engine takes its CA by path, so it gets `/proc/self/fd/N`.
fn memory_file(name: &str, bytes: &[u8]) -> std::io::Result<(std::fs::File, std::path::PathBuf)> {
    use std::io::Write;
    use std::os::fd::{AsRawFd, FromRawFd};
    let cname = std::ffi::CString::new(name).expect("no NUL");
    // SAFETY: a plain syscall; the descriptor it returns is owned below.
    let fd = unsafe { libc::memfd_create(cname.as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `fd` is a new descriptor no one else owns.
    let mut f = unsafe { std::fs::File::from_raw_fd(fd) };
    f.write_all(bytes)?;
    let path = std::path::PathBuf::from(format!("/proc/self/fd/{}", f.as_raw_fd()));
    Ok((f, path))
}

/// Runs the engine for `settings`, its guest's frames on `packet` (an
/// `AF_PACKET` socket dined opened on the sandbox's `dnet` link). Prints
/// the guest's addresses as one JSON line on stdout, then moves frames
/// until the socket fails.
pub fn run(settings: Settings, packet: std::os::fd::RawFd) -> Result<(), String> {
    use microsandbox_network::network::SmoltcpNetwork;
    // ring, as the engine names for its upstream TLS (tls/state.rs), with
    // dine's post-quantum key exchange first.
    let _ = std::sync::Arc::unwrap_or_clone(dine_tls::provider()).install_default();
    let (_cert, cert_path) =
        memory_file("dine-net-ca", settings.ca_cert.as_bytes()).map_err(|e| format!("CA: {e}"))?;
    let (_key, key_path) = memory_file("dine-net-ca-key", settings.ca_key.as_bytes())
        .map_err(|e| format!("CA key: {e}"))?;
    let config = engine_config(&settings, &cert_path, &key_path)?;
    drop(settings);
    let resolved = config
        .resolve(&microsandbox_network::config::EnvNetworkSecretResolver)
        .map_err(|e| format!("settings: {e}"))?;
    let rt = tokio::runtime::Runtime::new().map_err(|e| format!("runtime: {e}"))?;
    let mut net = SmoltcpNetwork::new(
        resolved,
        0,
        microsandbox_types::DeploymentProfile::SingleTenant,
    )
    .map_err(|e| format!("engine: {e}"))?;
    let b = net.guest_bootstrap_network();
    let v4 = b.ipv4.ok_or("the engine gave the guest no IPv4 address")?;
    let guest = Guest {
        mac: b
            .mac
            .iter()
            .map(|x| format!("{x:02x}"))
            .collect::<Vec<_>>()
            .join(":"),
        address: v4.address,
        prefix: v4.prefix_len,
        gateway: v4.gateway,
    };
    net.start(rt.handle().clone())
        .map_err(|e| format!("engine: {e}"))?;
    let mut backend = net.take_backend();
    // The frames it sends itself are not the guest's.
    let on: libc::c_int = 1;
    // SAFETY: setsockopt with a valid int option on a socket we hold.
    unsafe {
        libc::setsockopt(
            packet,
            libc::SOL_PACKET,
            libc::PACKET_IGNORE_OUTGOING,
            (&on as *const libc::c_int).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        );
    }
    println!("{}", serde_json::to_string(&guest).expect("plain data"));
    use std::io::Write;
    let _ = std::io::stdout().flush();
    // dined reads that one line and lets go of the pipe: nothing more may
    // be written to it.
    if let Ok(null) = std::fs::File::options().write(true).open("/dev/null") {
        use std::os::fd::AsRawFd;
        // SAFETY: replaces descriptor 1 with /dev/null.
        unsafe { libc::dup2(null.as_raw_fd(), 1) };
    }
    let wake = backend.raw_socket_fd();
    let mut buf = vec![0u8; 65536 + HDR];
    loop {
        let mut fds = [
            libc::pollfd {
                fd: packet,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: wake,
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: two valid pollfds.
        let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, 1000) };
        if n < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return Err(format!("poll: {}", std::io::Error::last_os_error()));
        }
        if fds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            return Err("the sandbox's link is gone".into());
        }
        // The guest's frames, to the engine.
        loop {
            // SAFETY: reads into our own buffer past the header room.
            let n = unsafe {
                libc::recv(
                    packet,
                    buf[HDR..].as_mut_ptr().cast(),
                    buf.len() - HDR,
                    libc::MSG_DONTWAIT,
                )
            };
            if n <= 0 {
                break;
            }
            buf[..HDR].fill(0);
            let _ = backend.write_frame(HDR, &mut buf[..HDR + n as usize]);
        }
        // The engine's frames, to the guest.
        while let Ok(n) = backend.read_frame(&mut buf) {
            if n > HDR {
                // SAFETY: sends from our own buffer.
                unsafe { libc::send(packet, buf[HDR..n].as_ptr().cast(), n - HDR, 0) };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use microsandbox_types::HostPattern;
    use std::path::Path;

    fn github() -> Secret {
        Secret {
            name: "DINE_SECRET_0011223344556677".into(),
            placeholder: "$MSB_DINE_SECRET_0011223344556677".into(),
            value: "ghp_alicerealvalue".into(),
            hosts: vec!["api.github.com".into(), "*.githubusercontent.com".into()],
            headers: vec!["Authorization".into()],
            passthrough: vec!["*".into()],
        }
    }

    fn settings(secrets: Vec<Secret>) -> Settings {
        Settings {
            secrets,
            ca_cert: String::new(),
            ca_key: String::new(),
            nameservers: Vec::new(),
        }
    }

    #[test]
    fn a_secret_goes_to_its_hosts_in_its_headers_only() {
        let c = engine_config(&settings(vec![github()]), Path::new("/c"), Path::new("/k")).unwrap();
        let e = &c.secrets.secrets[0];
        assert_eq!(e.env_var, "DINE_SECRET_0011223344556677");
        assert_eq!(e.placeholder, "$MSB_DINE_SECRET_0011223344556677");
        assert_eq!(&*e.value, "ghp_alicerealvalue");
        assert_eq!(
            e.allowed_hosts,
            vec![
                HostPattern::Exact("api.github.com".into()),
                HostPattern::Wildcard("*.githubusercontent.com".into())
            ]
        );
        assert!(e.substitution.headers);
        assert_eq!(
            e.substitution.header_fields,
            vec!["Authorization".to_string()]
        );
        assert!(!e.substitution.query && !e.substitution.body);
        assert_eq!(e.passthrough_hosts, vec![HostPattern::Any]);
        assert!(e.require_tls_identity);
        assert!(c.tls.enabled, "the engine ends TLS to swap");
        assert_eq!(
            c.tls.intercept_ca.cert_path.as_deref(),
            Some(Path::new("/c"))
        );
        assert_eq!(
            c.tls.intercept_ca.key_path.as_deref(),
            Some(Path::new("/k"))
        );
    }

    #[test]
    fn a_value_for_every_header_or_any_host_is_refused() {
        let cfg = |s: Secret| engine_config(&settings(vec![s]), Path::new("/c"), Path::new("/k"));
        let err = cfg(Secret {
            headers: vec![],
            ..github()
        })
        .err()
        .unwrap();
        assert!(err.contains("names no header"), "{err}");
        let err = cfg(Secret {
            hosts: vec!["*".into()],
            ..github()
        })
        .err()
        .unwrap();
        assert!(err.contains("any host"), "{err}");
        let err = cfg(Secret {
            hosts: vec![],
            ..github()
        })
        .err()
        .unwrap();
        assert!(err.contains("no host"), "{err}");
    }

    #[test]
    fn with_no_secret_it_ends_no_tls_and_needs_no_ca() {
        let c = engine_config(&settings(vec![]), Path::new("/c"), Path::new("/k")).unwrap();
        assert!(!c.tls.enabled);
        assert_eq!(c.tls.intercept_ca.cert_path, None);
    }

    #[test]
    fn dns_goes_to_the_given_servers_and_connections_are_capped() {
        let s = Settings {
            nameservers: vec!["192.0.2.53".parse().unwrap()],
            ..settings(vec![github()])
        };
        let c = engine_config(&s, Path::new("/c"), Path::new("/k")).unwrap();
        assert_eq!(c.dns.nameservers.len(), 1);
        assert!(format!("{:?}", c.dns.nameservers).contains("192.0.2.53"));
        assert!(c.max_tcp_connections.is_some() && c.max_udp_connections.is_some());
    }
}
