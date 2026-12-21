//! How every listener of dined takes connections: an accept error never
//! ends the listener and never makes it spin, and a listener anyone on a
//! network can reach holds at most so many connections at once, and so
//! many from one address, before a byte is read.
//!
//! Without this, idle connections to one port took every file descriptor
//! of dined, three accept loops then spun a core each on the error, and the
//! Unix socket's loop ended dined on it (security review NET-2, NET-3).

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// How long a listener waits after running out of descriptors or memory
/// before it accepts again: long enough not to spin, short enough to serve
/// again at once when they free.
pub const BACKOFF: Duration = Duration::from_millis(100);

/// Whether `e` means the process or the system ran out of something an
/// accept needs: it lasts until connections close, so waiting helps and
/// retrying at once only spins.
pub fn is_exhaustion(e: &std::io::Error) -> bool {
    matches!(
        e.raw_os_error(),
        Some(libc_errno::EMFILE | libc_errno::ENFILE | libc_errno::ENOBUFS | libc_errno::ENOMEM)
    )
}

mod libc_errno {
    pub const ENOMEM: i32 = rustix::io::Errno::NOMEM.raw_os_error();
    pub const ENFILE: i32 = rustix::io::Errno::NFILE.raw_os_error();
    pub const EMFILE: i32 = rustix::io::Errno::MFILE.raw_os_error();
    pub const ENOBUFS: i32 = rustix::io::Errno::NOBUFS.raw_os_error();
}

/// After an accept on listener `what` failed with `e`: waits when that
/// helps (`is_exhaustion`), logging it at most once a minute; any other
/// error (a connection reset before it was taken) is skipped at once. The
/// caller then accepts again: no error ends a listener.
pub async fn after_error(what: &str, e: &std::io::Error) {
    static LOGGED: AtomicU64 = AtomicU64::new(0);
    if !is_exhaustion(e) {
        tracing::debug!("{what}: a connection failed before it was taken: {e}");
        return;
    }
    let now = crate::daemon::now();
    let last = LOGGED.load(Ordering::Relaxed);
    if now >= last + 60
        && LOGGED
            .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
    {
        tracing::warn!("{what}: cannot take connections ({e}); waiting until some close");
    }
    tokio::time::sleep(BACKOFF).await;
}

/// Raises this process's limit of open files to the most it may have, so
/// many connections at once do not run it out before the limits below
/// apply. A failure is logged: the lower limit still works, if sooner.
pub fn raise_fd_limit() {
    use rustix::process::{Resource, getrlimit, setrlimit};
    let mut l = getrlimit(Resource::Nofile);
    if l.current == l.maximum {
        return;
    }
    l.current = l.maximum;
    if let Err(e) = setrlimit(Resource::Nofile, l) {
        tracing::warn!("cannot raise the open file limit: {e}");
    }
}

/// The address connections from one place count against: an IPv4
/// address, or an IPv6 address's /64, which one host or network usually
/// has whole, so changing addresses within it gets nothing more.
pub fn source(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => {
            let mut b = v6.octets();
            b[8..].fill(0);
            IpAddr::V6(b.into())
        }
        v4 => v4,
    }
}

/// At most `total` connections at once, and `per_source` from one source
/// (`source`). Taken at accept, before anything is read, and given back
/// when the `Pass` is dropped.
pub struct Gate {
    total: Arc<Semaphore>,
    per_source: usize,
    from: Mutex<HashMap<IpAddr, usize>>,
}

/// One connection's place in a `Gate`.
pub struct Pass {
    _permit: OwnedSemaphorePermit,
    gate: Arc<Gate>,
    source: IpAddr,
}

impl Gate {
    pub fn new(total: usize, per_source: usize) -> Arc<Gate> {
        Arc::new(Gate {
            total: Arc::new(Semaphore::new(total)),
            per_source,
            from: Mutex::new(HashMap::new()),
        })
    }

    /// A place for a connection from `ip`, or none: the caller closes it.
    pub fn admit(self: &Arc<Self>, ip: IpAddr) -> Option<Pass> {
        let source = source(ip);
        let mut from = self.from.lock().unwrap();
        let n = from.entry(source).or_default();
        if *n >= self.per_source {
            return None;
        }
        let permit = self.total.clone().try_acquire_owned().ok()?;
        *n += 1;
        Some(Pass {
            _permit: permit,
            gate: self.clone(),
            source,
        })
    }
}

impl Drop for Pass {
    fn drop(&mut self) {
        let mut from = self.gate.from.lock().unwrap();
        if let Some(n) = from.get_mut(&self.source) {
            *n -= 1;
            if *n == 0 {
                from.remove(&self.source);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_source_gets_its_share_and_gives_it_back() {
        let g = Gate::new(4, 2);
        let a: IpAddr = "10.0.0.1".parse().unwrap();
        let b: IpAddr = "10.0.0.2".parse().unwrap();
        let (p1, p2) = (g.admit(a).unwrap(), g.admit(a).unwrap());
        assert!(g.admit(a).is_none(), "a third from one source");
        let (_q1, _q2) = (g.admit(b).unwrap(), g.admit(b).unwrap());
        assert!(
            g.admit("10.0.0.3".parse().unwrap()).is_none(),
            "past the total"
        );
        drop(p1);
        assert!(g.admit(a).is_some(), "a place given back is taken again");
        drop(p2);
    }

    #[test]
    fn an_ipv6_network_counts_as_one_source() {
        let g = Gate::new(10, 1);
        assert!(g.admit("2001:db8::1".parse().unwrap()).is_some_and(|p| {
            // Held while another address of the same /64 asks.
            let other = g.admit("2001:db8::2".parse().unwrap()).is_none();
            drop(p);
            other
        }));
        let mapped: IpAddr = "::ffff:192.0.2.7".parse().unwrap();
        assert_eq!(source(mapped), "192.0.2.7".parse::<IpAddr>().unwrap());
    }

    #[test]
    fn running_out_of_descriptors_waits_and_a_reset_does_not() {
        let emfile = std::io::Error::from_raw_os_error(libc_errno::EMFILE);
        let reset = std::io::Error::from(std::io::ErrorKind::ConnectionAborted);
        assert!(is_exhaustion(&emfile));
        assert!(!is_exhaustion(&reset));
    }
}
