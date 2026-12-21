//! Which addresses dine's own TCP ports may listen on and answer: only ones
//! that never route on the internet (docs/design/exposure.md). Every
//! listener outside iroh asks here, both when it binds and for each
//! connection, by the address the connection came from: never by a header,
//! which anyone can write.

use std::net::{IpAddr, SocketAddr};

/// Loopback, private (RFC 1918, RFC 4193 unique local) or link-local.
pub fn is_local(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(a) => a.is_loopback() || a.is_private() || a.is_link_local(),
        IpAddr::V6(a) => {
            let top = a.segments()[0];
            a.is_loopback() || top & 0xfe00 == 0xfc00 || top & 0xffc0 == 0xfe80
        }
    }
}

/// A tailnet's address (100.64.0.0/10, RFC 6598), which `DINE_LAN_ADDR`
/// may name for the home-network listeners.
fn is_tailnet(ip: IpAddr) -> bool {
    matches!(ip.to_canonical(), IpAddr::V4(a) if a.octets()[0] == 100 && a.octets()[1] & 0xc0 == 64)
}

/// Whether a listener bound to `listen` may answer a connection from
/// `peer`: a local peer always; a tailnet peer only on a listener the
/// owner put on the tailnet's own address.
pub fn answers(listen: IpAddr, peer: IpAddr) -> bool {
    is_local(peer) || (is_tailnet(listen) && is_tailnet(peer))
}

/// Refuses to listen on a public address. Every address (`0.0.0.0`,
/// `[::]`) is allowed: each connection is then checked with [`answers`].
pub fn check_listen(what: &str, addr: SocketAddr) -> anyhow::Result<()> {
    let ip = addr.ip().to_canonical();
    if ip.is_unspecified() || is_local(ip) || is_tailnet(ip) {
        return Ok(());
    }
    anyhow::bail!(
        "{what}: {addr} is a public address; dine listens only on private, link-local or loopback addresses (or on all of them, answering only those), never on the internet (docs/design/exposure.md)"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn local_is_loopback_private_and_link_local_only() {
        for a in [
            "127.0.0.1",
            "127.9.9.9",
            "10.0.0.1",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "169.254.1.1",
            "::1",
            "fd00::1",
            "fc00::1",
            "fe80::1",
            "::ffff:10.0.0.1",
            "::ffff:127.0.0.1",
        ] {
            assert!(is_local(ip(a)), "{a}");
        }
        for a in [
            "8.8.8.8",
            "172.32.0.1",
            "100.64.0.1",
            "192.0.2.1",
            "198.51.100.7",
            "0.0.0.0",
            "255.255.255.255",
            "2001:db8::1",
            "2a01:4f9::1",
            "::",
            "::ffff:8.8.8.8",
            "fec0::1",
        ] {
            assert!(!is_local(ip(a)), "{a}");
        }
    }

    #[test]
    fn a_tailnet_peer_is_answered_only_on_the_tailnet_address() {
        assert!(answers(ip("100.70.0.1"), ip("100.100.1.2")));
        assert!(!answers(ip("0.0.0.0"), ip("100.100.1.2")));
        assert!(!answers(ip("10.0.0.2"), ip("100.100.1.2")));
        assert!(!answers(ip("100.70.0.1"), ip("8.8.8.8")));
    }

    #[test]
    fn public_listen_addresses_are_refused() {
        for a in [
            "0.0.0.0:1",
            "[::]:1",
            "127.0.0.1:1",
            "10.1.2.3:1",
            "100.70.0.1:1",
        ] {
            assert!(check_listen("x", a.parse().unwrap()).is_ok(), "{a}");
        }
        for a in ["203.0.113.1:1", "[2001:db8::1]:1", "[::ffff:8.8.8.8]:1"] {
            assert!(check_listen("x", a.parse().unwrap()).is_err(), "{a}");
        }
    }
}
