//! The access check a self-hosted iroh-relay asks before it lets an
//! endpoint use it (`access.http` in its config). iroh-relay 1.4.1 sends
//! `POST <url>` with the endpoint id in `X-Iroh-Endpoint-Id` (and, for
//! older servers, `X-Iroh-NodeId`), and admits the endpoint only on a
//! `200` whose body is exactly `true`. See docs/relay.md.
//!
//! The answer is read from the fleet log at every check, so a key revoked
//! anywhere in the fleet is refused from the moment the log reaches this
//! machine. Only current members get on, plus a key the owner at this
//! machine admitted by name for a while (`dine relay admit`), so a new
//! machine or device can enroll; never an unknown key. iroh-relay asks
//! only when a key connects, so dined remembers every key it let on and
//! restarts the relay as soon as one of them may no longer be on it: a
//! revoked key is dropped, not only refused next time
//! (docs/design/exposure.md#the-relay). It listens on loopback only: the
//! relay runs beside dined.

use crate::lan_open::{header, read_head};
use iroh::PublicKey;
use std::collections::HashSet;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};

/// The path the relay's config points at.
pub const PATH: &str = "/relay-access";

/// Whether a key may use the relay.
pub type Admits = Arc<dyn Fn(&PublicKey) -> bool + Send + Sync>;

/// The address to listen on, refused unless it is a loopback address.
pub fn listen_addr(addr: &str) -> anyhow::Result<SocketAddr> {
    let a: SocketAddr = addr.parse().map_err(|_| {
        anyhow::anyhow!("relay access: {addr:?} is not an address like 127.0.0.1:7436")
    })?;
    if !a.ip().is_loopback() {
        anyhow::bail!(
            "relay access: {a} is not a loopback address; it answers who is in the fleet, so it listens on 127.0.0.1 or [::1] only"
        );
    }
    Ok(a)
}

/// Who the relay may let on, and who it did.
pub struct Gate {
    admits: Admits,
    /// Keys answered "yes" since the relay last started, kept in `file`
    /// so a dined restart forgets none.
    answered: Mutex<HashSet<PublicKey>>,
    file: PathBuf,
}

impl Gate {
    /// `data` is dined's data directory.
    pub fn new(admits: Admits, data: &Path) -> Gate {
        let file = data.join("relay-answered");
        let answered = std::fs::read_to_string(&file)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.trim().parse().ok())
            .collect();
        Gate {
            admits,
            answered: Mutex::new(answered),
            file,
        }
    }

    fn allows(&self, key: &PublicKey) -> bool {
        if !(self.admits)(key) {
            return false;
        }
        let mut a = self.answered.lock().unwrap();
        if a.insert(*key) {
            self.save(&a);
        }
        true
    }

    fn save(&self, a: &HashSet<PublicKey>) {
        let text: String = a.iter().map(|k| format!("{k}\n")).collect();
        if let Err(e) = crate::fsutil::write_private(&self.file, text.as_bytes()) {
            tracing::warn!("keeping who is on the relay: {e:#}");
        }
    }

    /// Keys the relay let on that may no longer be on it.
    fn departed(&self) -> Vec<PublicKey> {
        let a = self.answered.lock().unwrap();
        a.iter().filter(|k| !(self.admits)(k)).copied().collect()
    }

    /// After a restart of the relay: every key must connect, and be asked
    /// about, again.
    fn forget_all(&self) {
        let mut a = self.answered.lock().unwrap();
        a.clear();
        self.save(&a);
    }
}

pub async fn serve(listener: TcpListener, gate: Arc<Gate>) {
    loop {
        let conn = match listener.accept().await {
            Ok((c, _)) => c,
            Err(e) => {
                crate::accept::after_error("the relay's access check", &e).await;
                continue;
            }
        };
        let gate = gate.clone();
        tokio::spawn(async move {
            let _ = tokio::time::timeout(Duration::from_secs(5), answer(conn, &gate)).await;
        });
    }
}

/// Every `every`, restarts the relay (`restart`) once a key it let on may
/// no longer be on it.
pub async fn drop_departed(
    gate: Arc<Gate>,
    every: Duration,
    restart: impl Fn() -> anyhow::Result<()>,
) {
    let mut tick = tokio::time::interval(every);
    loop {
        tick.tick().await;
        let gone = gate.departed();
        if gone.is_empty() {
            continue;
        }
        tracing::info!(
            "restarting the relay: {} key(s) on it may no longer be, such as {}",
            gone.len(),
            gone[0].fmt_short()
        );
        // Forgotten only once the relay restarted: a failed restart is
        // tried again at the next tick, never left with the key on it.
        match restart() {
            Ok(()) => gate.forget_all(),
            Err(e) => {
                tracing::warn!("could not restart the relay to drop them, trying again: {e:#}")
            }
        }
    }
}

async fn answer(mut conn: TcpStream, gate: &Gate) -> std::io::Result<()> {
    let allowed = match read_head(&mut conn).await {
        Ok(head) => asked(&head).is_some_and(|k| gate.allows(&k)),
        Err(_) => false,
    };
    let (status, body) = match allowed {
        true => ("200 OK", "true"),
        false => ("403 Forbidden", "false"),
    };
    let reply = format!(
        "HTTP/1.1 {status}\r\ncontent-type: text/plain\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    conn.write_all(reply.as_bytes()).await?;
    conn.shutdown().await
}

/// The one endpoint id a POST to [`PATH`] asks about.
fn asked(head: &[u8]) -> Option<PublicKey> {
    let Ok(text) = std::str::from_utf8(head) else {
        return None;
    };
    let mut line = text.lines().next().unwrap_or("").split(' ');
    let request = (line.next(), line.next(), line.next(), line.next());
    if !matches!(
        request,
        (
            Some("POST"),
            Some(PATH),
            Some("HTTP/1.1" | "HTTP/1.0"),
            None
        )
    ) {
        return None;
    }
    let key = header(head, "x-iroh-endpoint-id").and_then(|v| v.parse::<PublicKey>().ok())?;
    // The older header, when sent, must name the same key.
    let older = header(head, "x-iroh-nodeid");
    if older.is_some_and(|o| o.parse::<PublicKey>().ok() != Some(key)) {
        return None;
    }
    Some(key)
}

/// Keys the owner at this machine let onto the relay by name, each until
/// a time (`dine relay admit`): one line `<key> <until, ms since 1970>`
/// each, in dined's data directory. So a new machine (`dine join`) or
/// device can reach the fleet through its own relay before it is a member.
pub fn admitted_file(data: &Path) -> PathBuf {
    data.join("relay-admit")
}

/// Whether the owner admitted `key` until after `now` (ms).
pub fn owner_admitted(data: &Path, key: &PublicKey, now: u64) -> bool {
    std::fs::read_to_string(admitted_file(data))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_once(' '))
        .any(|(k, until)| {
            k.parse::<PublicKey>().ok() == Some(*key)
                && until.trim().parse().is_ok_and(|u: u64| now < u)
        })
}

/// `dine relay admit`: lets `key` onto this host's relay for `minutes`.
pub fn admit(data: &Path, key: &PublicKey, minutes: u64, now: u64) -> anyhow::Result<()> {
    let file = admitted_file(data);
    let mut text: String = std::fs::read_to_string(&file)
        .unwrap_or_default()
        .lines()
        .filter(|l| {
            l.split_once(' ').is_some_and(|(k, until)| {
                k.parse::<PublicKey>().ok() != Some(*key)
                    && until.trim().parse().is_ok_and(|u: u64| now < u)
            })
        })
        .map(|l| format!("{l}\n"))
        .collect();
    text.push_str(&format!("{key} {}\n", now + minutes * 60_000));
    crate::fsutil::write_private(&file, text.as_bytes())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A restart that fails forgets nobody: the departed key is dropped by
    /// the next restart that works, never left on the relay for good.
    #[tokio::test(start_paused = true)]
    async fn a_failed_restart_is_tried_again_until_the_departed_key_is_dropped() {
        let dir = std::env::temp_dir().join(format!("dine-relay-gate-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let gone = iroh::SecretKey::generate().public();
        let member = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let m = member.clone();
        let gate = Arc::new(Gate::new(
            Arc::new(move |_| m.load(std::sync::atomic::Ordering::SeqCst)),
            &dir,
        ));
        assert!(gate.allows(&gone));
        member.store(false, std::sync::atomic::Ordering::SeqCst);
        let tries = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let t = tries.clone();
        let task = tokio::spawn(drop_departed(
            gate.clone(),
            Duration::from_secs(2),
            move || match t.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
                0 => anyhow::bail!("systemctl failed"),
                _ => Ok(()),
            },
        ));
        tokio::time::sleep(Duration::from_secs(7)).await;
        task.abort();
        assert_eq!(
            tries.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "tried again after a failure, then not again"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_admitted_key_is_let_on_until_its_time_only() {
        let dir = std::env::temp_dir().join(format!("dine-relay-admit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (k, other) = (
            iroh::SecretKey::generate().public(),
            iroh::SecretKey::generate().public(),
        );
        admit(&dir, &k, 10, 1_000).unwrap();
        assert!(owner_admitted(&dir, &k, 1_000 + 9 * 60_000));
        assert!(!owner_admitted(&dir, &k, 1_000 + 10 * 60_000));
        assert!(!owner_admitted(&dir, &other, 1_000));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
