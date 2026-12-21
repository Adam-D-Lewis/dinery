//! Listening sockets passed in by systemd socket activation (`dined.socket`,
//! see `sd_listen_fds(3)`). systemd keeps them open while dined restarts,
//! so a client that connects in between waits in the socket's backlog for
//! the next dined instead of being refused.
//!
//! `LISTEN_FDNAMES` names each one: `api` is the Unix socket of the CLI and
//! the app, `lan` the TCP port of `--lan-open`, `relay-access` the loopback
//! port where a relay's host answers the relay's access checks
//! (`dine-relay-access.socket`): held by systemd, so no other local user
//! can take it while dined restarts.

use std::net::TcpListener;
use std::os::fd::{AsFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixListener;
use std::sync::OnceLock;

/// The first fd systemd passes.
const FIRST: i32 = 3;

#[derive(Default)]
pub struct Passed {
    pub api: Option<UnixListener>,
    pub lan: Option<TcpListener>,
    pub relay_access: Option<TcpListener>,
}

impl Passed {
    /// Copies of the sockets for one run of dined, which may run again in
    /// the same process (`Stopped::RestartInPlace`).
    pub fn api(&self) -> std::io::Result<Option<UnixListener>> {
        self.api.as_ref().map(|l| l.try_clone()).transpose()
    }

    pub fn lan(&self) -> std::io::Result<Option<TcpListener>> {
        self.lan.as_ref().map(|l| l.try_clone()).transpose()
    }

    pub fn relay_access(&self) -> std::io::Result<Option<TcpListener>> {
        self.relay_access
            .as_ref()
            .map(|l| l.try_clone())
            .transpose()
    }
}

/// The sockets this process was given, read once.
pub fn passed() -> &'static Passed {
    static PASSED: OnceLock<Passed> = OnceLock::new();
    PASSED.get_or_init(|| {
        let var = |k| std::env::var(k).ok();
        let p = take(
            var("LISTEN_PID").as_deref(),
            var("LISTEN_FDS").as_deref(),
            var("LISTEN_FDNAMES").as_deref(),
            std::process::id(),
        );
        if p.api.is_some() || p.lan.is_some() || p.relay_access.is_some() {
            tracing::info!(
                "listening on sockets systemd passed: {}{}{}",
                if p.api.is_some() { "api " } else { "" },
                if p.lan.is_some() { "lan " } else { "" },
                if p.relay_access.is_some() {
                    "relay-access"
                } else {
                    ""
                }
            );
        }
        p
    })
}

/// The fds named `api` and `lan` among those passed to process `pid`.
/// Others are left alone.
fn take(pid: Option<&str>, fds: Option<&str>, names: Option<&str>, me: u32) -> Passed {
    let mut p = Passed::default();
    if pid.and_then(|p| p.parse::<u32>().ok()) != Some(me) {
        return p;
    }
    let n = fds.and_then(|n| n.parse::<i32>().ok()).unwrap_or(0);
    let names: Vec<&str> = names.unwrap_or("").split(':').collect();
    for i in 0..n.clamp(0, 64) {
        let fd = FIRST + i;
        match names.get(i as usize).copied() {
            Some("api") if p.api.is_none() => p.api = adopt(fd).map(UnixListener::from),
            Some("lan") if p.lan.is_none() => p.lan = adopt(fd).map(TcpListener::from),
            Some("relay-access") if p.relay_access.is_none() => {
                p.relay_access = adopt(fd).map(TcpListener::from)
            }
            _ => {}
        }
    }
    p
}

/// Takes ownership of a passed fd, kept from the programs dined starts.
fn adopt(fd: i32) -> Option<OwnedFd> {
    // SAFETY: systemd passed this fd open for this process (LISTEN_PID is
    // ours), it is adopted once (`passed` runs once), and nothing else in
    // dined refers to fds by number.
    #[allow(unsafe_code)]
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };
    let ok = rustix::io::fcntl_setfd(owned.as_fd(), rustix::io::FdFlags::CLOEXEC).is_ok();
    if !ok {
        // Not an open fd after all: never close what it may now be.
        std::mem::forget(owned);
        return None;
    }
    Some(owned)
}
