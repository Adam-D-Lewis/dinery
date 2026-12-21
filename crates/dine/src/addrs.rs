//! The addresses no sandbox may reach on its own, whatever its network
//! setting, in one place for every backend: what is not the public
//! internet, the cloud host services that sit at ordinary-looking
//! addresses (Azure's WireServer is a public IPv4 address), and the
//! machine's own addresses. msb's rules (`policy::restore_args`), the
//! gVisor firewall (`gvisor::firewall_rules`) and the egress proxy
//! (`egress`) all take them from here.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// An address range: an address and how many leading bits are fixed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cidr {
    pub addr: IpAddr,
    pub bits: u8,
}

impl Cidr {
    /// `a.b.c.d`, `a.b.c.d/n`, an IPv6 address, or one with `/n`. An IPv6
    /// form of an IPv4 address (`::ffff:a.b.c.d`) stays IPv6, so it falls
    /// in the IPv4-embedding ranges every check refuses.
    pub fn parse(s: &str) -> Option<Cidr> {
        let (ip, bits) = match s.split_once('/') {
            Some((ip, bits)) if !bits.starts_with('+') => (ip, Some(bits.parse::<u8>().ok()?)),
            Some(_) => return None,
            None => (s, None),
        };
        let addr: IpAddr = ip.parse().ok()?;
        let max = if addr.is_ipv4() { 32 } else { 128 };
        let bits = bits.unwrap_or(max);
        (bits <= max).then_some(Cidr { addr, bits })
    }

    fn host(addr: IpAddr) -> Cidr {
        Cidr {
            addr,
            bits: if addr.is_ipv4() { 32 } else { 128 },
        }
    }

    /// First and last address, as numbers of the family's width.
    fn span(&self) -> (u128, u128) {
        let (n, width) = match self.addr {
            IpAddr::V4(v4) => (u128::from(u32::from(v4)), 32),
            IpAddr::V6(v6) => (u128::from(v6), 128),
        };
        let free = width - u32::from(self.bits);
        let mask = if free == 0 {
            0
        } else if free >= 128 {
            u128::MAX
        } else {
            (1u128 << free) - 1
        };
        (n & !mask, n | mask)
    }

    pub fn contains(&self, ip: IpAddr) -> bool {
        self.overlaps(&Cidr::host(ip))
    }

    /// Whether the two share any address (never across families).
    pub fn overlaps(&self, other: &Cidr) -> bool {
        if self.addr.is_ipv4() != other.addr.is_ipv4() {
            return false;
        }
        let ((a, b), (c, d)) = (self.span(), other.span());
        a <= d && c <= b
    }

    /// As an msb rule names it: IPv6 in brackets, a single address bare.
    pub fn rule(&self) -> String {
        let single = self.bits == if self.addr.is_ipv4() { 32 } else { 128 };
        match (self.addr, single) {
            (IpAddr::V4(v4), true) => v4.to_string(),
            (IpAddr::V4(v4), false) => format!("{v4}/{}", self.bits),
            (IpAddr::V6(v6), true) => format!("[{v6}]"),
            (IpAddr::V6(v6), false) => format!("[{v6}/{}]", self.bits),
        }
    }
}

fn cidrs(list: &[&str]) -> Vec<Cidr> {
    list.iter()
        .map(|c| Cidr::parse(c).expect("a valid range"))
        .collect()
}

/// Services a cloud provider runs for the machine itself, reachable from
/// it: instance metadata (169.254.169.254, and AWS's and GCP's IPv6
/// forms), ECS task credentials (169.254.170.2), Alibaba's metadata
/// (100.100.100.200), Oracle's (192.0.0.192) and Azure's WireServer
/// (168.63.129.16, a public address that serves extension settings).
/// Answers from any of them may carry the machine's own credentials.
pub const HOST_SERVICES: &[&str] = &[
    "169.254.169.254/32",
    "169.254.170.2/32",
    "168.63.129.16/32",
    "100.100.100.200/32",
    "192.0.0.192/32",
    "fd00:ec2::254/128",
    "fd20:ce::254/128",
];

/// IPv4 ranges that are never a destination on the internet or the LAN:
/// this network, shared address space (CGNAT, tailnets), loopback,
/// link-local, protocol assignments, benchmarking (gVisor's own links),
/// multicast and reserved.
const NEVER_V4: &[&str] = &[
    "0.0.0.0/8",
    "100.64.0.0/10",
    "127.0.0.0/8",
    "169.254.0.0/16",
    "192.0.0.0/24",
    "198.18.0.0/15",
    "224.0.0.0/4",
    "240.0.0.0/4",
];

/// IPv6 ranges that are never one: unspecified, loopback and the forms
/// that carry an IPv4 address (compatible, mapped, NAT64, 6to4), discard,
/// link-local, site-local and multicast.
const NEVER_V6: &[&str] = &[
    "::/96",
    "::ffff:0:0/96",
    "64:ff9b::/96",
    "64:ff9b:1::/48",
    "100::/64",
    "2002::/16",
    "fe80::/10",
    "fec0::/10",
    "ff00::/8",
];

/// Private networks: RFC 1918 and IPv6 unique local addresses.
const PRIVATE: &[&str] = &["10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "fc00::/7"];

/// The widest private range a person may open a sandbox to: a /24 of
/// IPv4 (256 addresses), and the same count of IPv6.
const WIDEST_PRIVATE: (u8, u8) = (24, 120);

/// What an IP or CIDR in a sandbox's allow list is.
#[derive(Debug, PartialEq, Eq)]
pub enum Target {
    /// Entirely on the internet: reachable on every port.
    Public,
    /// A few addresses on a private network: reachable on TCP 443 only,
    /// as the machine's LAN hosts are.
    Private,
}

/// Whether a sandbox may be opened to `c`, and as what. Refused: anything
/// touching a range that is never a destination, a host service, or more
/// of a private network than [`WIDEST_PRIVATE`], or a range that mixes
/// private and public addresses.
pub fn allow_target(c: &Cidr) -> Result<Target, String> {
    let never = match c.addr {
        IpAddr::V4(_) => NEVER_V4,
        IpAddr::V6(_) => NEVER_V6,
    };
    if let Some(n) = cidrs(never).iter().find(|n| n.overlaps(c)) {
        return Err(format!(
            "{} includes {}, which is never on the internet or your network (loopback, link-local, shared or reserved addresses)",
            c.rule(),
            n.rule()
        ));
    }
    if let Some(s) = cidrs(HOST_SERVICES).iter().find(|s| s.overlaps(c)) {
        return Err(format!(
            "{} includes {}, a cloud provider's service for the machine itself (metadata, credentials)",
            c.rule(),
            s.rule()
        ));
    }
    let private = cidrs(PRIVATE);
    match private.iter().find(|p| p.overlaps(c)) {
        None => Ok(Target::Public),
        Some(p) => {
            let widest = match c.addr {
                IpAddr::V4(_) => WIDEST_PRIVATE.0,
                IpAddr::V6(_) => WIDEST_PRIVATE.1,
            };
            let inside = p.bits <= c.bits;
            if !inside {
                Err(format!(
                    "{} mixes the internet with private network {}: name the public range and the private addresses separately",
                    c.rule(),
                    p.rule()
                ))
            } else if c.bits < widest {
                Err(format!(
                    "{} is too much of a private network: a sandbox may reach a few addresses on it (at most a /{widest}), each on TCP 443",
                    c.rule()
                ))
            } else {
                Ok(Target::Private)
            }
        }
    }
}

/// Whether `ip` is a host service of [`HOST_SERVICES`].
pub fn host_service(ip: IpAddr) -> bool {
    cidrs(HOST_SERVICES).iter().any(|s| s.contains(ip))
}

/// The IPv4 host services, for the gVisor firewall (IPv4 only).
pub fn host_services_v4() -> Vec<Cidr> {
    cidrs(HOST_SERVICES)
        .into_iter()
        .filter(|c| c.addr.is_ipv4())
        .collect()
}

/// The machine's own addresses, and the on-link prefixes of its global
/// IPv6 addresses (where the LAN's devices have global addresses too).
/// Loopback and link-local are left out: no backend ever reaches them.
/// Read from the kernel each time, so a sandbox booted after an address
/// change gets the new one.
pub fn own() -> Vec<Cidr> {
    let mut out: Vec<Cidr> = Vec::new();
    for (ip, prefix) in interface_addresses() {
        if ip.is_loopback() || ip.is_unspecified() || link_local(ip) {
            continue;
        }
        let mut add = |c: Cidr| {
            if !out.contains(&c) {
                out.push(c)
            }
        };
        add(Cidr::host(ip));
        // A global IPv6 address's subnet, never wider than a /48 (a short
        // or missing mask would otherwise cover the internet).
        if let (IpAddr::V6(v6), Some(bits)) = (ip, prefix)
            && global_v6(v6)
            && (48..128).contains(&bits)
        {
            let net = Cidr { addr: ip, bits };
            add(Cidr {
                addr: IpAddr::V6(Ipv6Addr::from(net.span().0)),
                bits,
            });
        }
    }
    out
}

fn link_local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_link_local(),
        IpAddr::V6(v6) => (v6.segments()[0] & 0xffc0) == 0xfe80,
    }
}

/// An IPv6 address msb counts as public: not private, link-local,
/// multicast or embedding IPv4.
fn global_v6(v6: Ipv6Addr) -> bool {
    let c = Cidr::host(IpAddr::V6(v6));
    !cidrs(NEVER_V6)
        .iter()
        .chain(cidrs(PRIVATE).iter())
        .any(|n| n.overlaps(&c))
}

/// Every address on the machine's interfaces with its prefix length.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(unsafe_code)]
fn interface_addresses() -> Vec<(IpAddr, Option<u8>)> {
    let mut out = Vec::new();
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills `head` with a list freed below; each entry
    // is read only while the list lives, and sockaddrs are read as the
    // family their sa_family names.
    unsafe {
        if libc::getifaddrs(&mut head) != 0 {
            tracing::warn!(
                "cannot list the machine's addresses: {}",
                std::io::Error::last_os_error()
            );
            return out;
        }
        let mut cur = head;
        while !cur.is_null() {
            let ifa = &*cur;
            if let Some(ip) = sockaddr_ip(ifa.ifa_addr) {
                let prefix = sockaddr_ip(ifa.ifa_netmask).map(|m| match m {
                    IpAddr::V4(v4) => u32::from(v4).count_ones() as u8,
                    IpAddr::V6(v6) => u128::from(v6).count_ones() as u8,
                });
                out.push((ip, prefix));
            }
            cur = ifa.ifa_next;
        }
        libc::freeifaddrs(head);
    }
    out
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn interface_addresses() -> Vec<(IpAddr, Option<u8>)> {
    Vec::new()
}

/// # Safety
/// `sa` is null or points to a sockaddr of the family it names.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(unsafe_code)]
unsafe fn sockaddr_ip(sa: *const libc::sockaddr) -> Option<IpAddr> {
    if sa.is_null() {
        return None;
    }
    // SAFETY: the caller's promise; the cast matches sa_family.
    unsafe {
        match i32::from((*sa).sa_family) {
            libc::AF_INET => {
                let sin = &*(sa as *const libc::sockaddr_in);
                Some(IpAddr::V4(Ipv4Addr::from(u32::from_be(
                    sin.sin_addr.s_addr,
                ))))
            }
            libc::AF_INET6 => {
                let sin6 = &*(sa as *const libc::sockaddr_in6);
                Some(IpAddr::V6(Ipv6Addr::from(sin6.sin6_addr.s6_addr)))
            }
            _ => None,
        }
    }
}
