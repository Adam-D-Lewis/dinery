//! A test of its own network: the calling test runs again inside a fresh
//! user and network namespace (`unshare -rn`), where it may put any
//! address on the loopback interface, a public one included. So a test can
//! connect to a real dined from an address on the internet, or bind one,
//! with real sockets and no root on the host.
//!
//! Needs `unshare` (util-linux) and `ip` (iproute2), or `DINE_TEST_IP`
//! naming an `ip`; a missing one fails the test, never skips it.

use std::net::IpAddr;
use std::process::Command;

const INSIDE: &str = "DINE_TEST_IN_NETNS";

/// Runs the test `name` (its full path in the `it` binary, such as
/// `exposure::lan_open_takes_only_private_sources`) inside a network of its
/// own with `addrs` on its loopback interface. Returns true inside, where
/// the test goes on; outside it waits for the run inside, fails the test
/// if that failed, and returns false.
pub fn enter(name: &str, addrs: &[&str]) -> bool {
    if std::env::var_os(INSIDE).is_some() {
        let ip = std::env::var("DINE_TEST_IP").unwrap_or_else(|_| "ip".into());
        let run = |args: &[&str]| {
            let out = Command::new(&ip)
                .args(args)
                .output()
                .unwrap_or_else(|e| panic!("cannot run {ip} (iproute2; or set DINE_TEST_IP): {e}"));
            assert!(
                out.status.success(),
                "{ip} {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run(&["link", "set", "lo", "up"]);
        for a in addrs {
            let ip: IpAddr = a.parse().unwrap();
            let prefix = if ip.is_ipv4() { "/32" } else { "/128" };
            run(&["addr", "add", &format!("{a}{prefix}"), "dev", "lo"]);
        }
        return true;
    }
    let out = Command::new("unshare")
        .args(["-rn", "--"])
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture", "--test-threads=1"])
        .env(INSIDE, "1")
        .output()
        .expect("cannot run unshare (util-linux)");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.status.success() && text.contains("1 passed"),
        "{name} inside its own network namespace:\n{text}"
    );
    false
}
