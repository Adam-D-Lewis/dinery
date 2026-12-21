//! A real iroh-relay, the build dine pins (`dine relay fetch`, its SHA-256
//! checked), for tests that go through a relay as devices do.
//!
//! The relay runs in dev mode (plain HTTP on loopback) with `access.http`
//! pointed at a dined, under a stand-in for `systemctl --user` that does
//! what systemd would: `restart dine-relay.service` stops it and starts it
//! again on the same port.

use iroh::endpoint::{Connection, presets};
use iroh::{Endpoint, RelayMode, RelayUrl, SecretKey};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The pinned iroh-relay: `DINE_TEST_IROH_RELAY`, else fetched once into
/// the target directory by `dine relay fetch` (checked against its pin).
pub fn relay_bin() -> PathBuf {
    if let Some(b) = std::env::var_os("DINE_TEST_IROH_RELAY") {
        return b.into();
    }
    static FETCHED: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _once = FETCHED.lock().unwrap_or_else(|e| e.into_inner());
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/iroh-relay-for-tests");
    let bin = dir.join("iroh-relay");
    if !bin.exists() {
        std::fs::create_dir_all(&dir).unwrap();
        let out = std::process::Command::new(super::BIN)
            .args(["relay", "fetch"])
            .arg(&dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "fetching the pinned iroh-relay (or set DINE_TEST_IROH_RELAY): {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    bin
}

pub fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

pub struct Relay {
    pub url: RelayUrl,
    pub port: u16,
    pub dir: super::TempDir,
}

impl Relay {
    /// A relay on a port of its own that asks `access` (an address like
    /// 127.0.0.1:7436) who may use it.
    pub fn start(access: &str) -> Relay {
        let dir = super::TempDir::new("dine-test-relay");
        let port = free_port();
        std::fs::write(
            dir.join("relay.toml"),
            format!(
                "http_bind_addr = \"127.0.0.1:{port}\"\nenable_metrics = false\n[access.http]\nurl = \"http://{access}/relay-access\"\n"
            ),
        )
        .unwrap();
        let d = dir.display();
        std::fs::write(
            dir.join("start.sh"),
            format!(
                "#!/bin/sh\n\"{}\" --dev --config-path {d}/relay.toml >>{d}/relay.log 2>&1 &\necho $! >{d}/pid\n",
                relay_bin().display()
            ),
        )
        .unwrap();
        std::fs::write(
            dir.join("systemctl"),
            format!(
                "#!/bin/sh\necho \"$*\" >>{d}/calls\ncase \"$*\" in *\"restart dine-relay.service\"*)\n  p=$(cat {d}/pid); kill $p; while kill -0 $p 2>/dev/null; do sleep 0.05; done; sh {d}/start.sh ;;\nesac\nexit 0\n"
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        for f in ["start.sh", "systemctl"] {
            std::fs::set_permissions(dir.join(f), std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert!(
            std::process::Command::new("sh")
                .arg(dir.join("start.sh"))
                .status()
                .unwrap()
                .success()
        );
        let r = Relay {
            url: format!("http://127.0.0.1:{port}").parse().unwrap(),
            port,
            dir,
        };
        r.wait_up();
        r
    }

    fn wait_up(&self) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while std::net::TcpStream::connect(("127.0.0.1", self.port)).is_err() {
            assert!(
                Instant::now() < deadline,
                "the relay did not start:\n{}",
                self.log()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// The stand-in `systemctl` for dined (`DINE_SYSTEMCTL`).
    pub fn systemctl(&self) -> PathBuf {
        self.dir.join("systemctl")
    }

    /// How often dined restarted the relay.
    pub fn restarts(&self) -> usize {
        std::fs::read_to_string(self.dir.join("calls"))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.contains("restart dine-relay.service"))
            .count()
    }

    pub fn log(&self) -> String {
        std::fs::read_to_string(self.dir.join("relay.log")).unwrap_or_default()
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        if let Some(pid) = std::fs::read_to_string(self.dir.join("pid"))
            .ok()
            .and_then(|p| p.trim().parse().ok())
            .and_then(rustix::process::Pid::from_raw)
        {
            let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
        }
    }
}

/// An endpoint that reaches others only through `relay`, never directly,
/// as a browser does: every packet it sends passes the relay.
pub async fn endpoint(key: SecretKey, relay: &RelayUrl, alpns: &[&[u8]]) -> Endpoint {
    Endpoint::builder(presets::Empty)
        .crypto_provider(dine_tls::provider())
        .secret_key(key)
        .relay_mode(RelayMode::custom([relay.clone()]))
        .clear_ip_transports()
        .alpns(alpns.iter().map(|a| a.to_vec()).collect())
        .bind()
        .await
        .unwrap()
}

/// Whether `ep` gets onto its relay within a few seconds.
pub async fn on_relay(ep: &Endpoint) -> bool {
    tokio::time::timeout(Duration::from_secs(8), ep.online())
        .await
        .is_ok()
}

/// Connects `ep` to `to` through `relay` only.
pub async fn dial(
    ep: &Endpoint,
    to: iroh::EndpointId,
    relay: &RelayUrl,
    alpn: &[u8],
) -> anyhow::Result<Connection> {
    let addr = iroh::EndpointAddr::new(to).with_relay_url(relay.clone());
    Ok(tokio::time::timeout(Duration::from_secs(15), ep.connect(addr, alpn)).await??)
}
