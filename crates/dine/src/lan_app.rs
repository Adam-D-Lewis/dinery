//! `dine lan-app on`: the web app on this machine's private network
//! address, for a phone on the same Wi-Fi with no domain, proxy or second
//! machine (docs/self-hosting.md). dined serves it, so it keeps working
//! with no terminal open, and keeps the owner's switch in its data
//! directory across restarts. Only the app's files and `config.json` are
//! served (`app::respond`), on an address `lan::choose_addr` picked:
//! private or tailnet, never public.

use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

/// The port, the same as `dine app`'s on 127.0.0.1.
pub const PORT: u16 = 7433;
/// Present while the owner has it on.
const SWITCH: &str = "lan-app";

/// What `dine lan-app on` says each time, beside the address.
pub const WARNING: &str = "The page comes over plain HTTP. Anyone who can change traffic on this network can serve your phone a different page, which then acts with the phone's device key and controls every agent of your fleet. Use it only on a network you trust, or over a tailnet. Turn it off with `dine lan-app off`.";

/// The `config.json` the app gets: the fleet's machines and relay, made
/// fresh for each request.
pub type Config = Arc<dyn Fn() -> crate::app::FleetConfig + Send + Sync>;

pub struct LanApp {
    switch: PathBuf,
    addr: Option<Ipv4Addr>,
    port: u16,
    /// The address being served, and the task serving it.
    running: Mutex<Option<(String, JoinHandle<()>)>>,
}

impl LanApp {
    /// `addr` is `lan::choose_addr`'s; `None` when the machine has none.
    pub fn new(data: &Path, addr: Option<Ipv4Addr>, port: u16) -> Self {
        LanApp {
            switch: data.join(SWITCH),
            addr,
            port,
            running: Mutex::default(),
        }
    }

    /// The address the app is served at, while it is.
    pub fn url(&self) -> Option<String> {
        self.running
            .lock()
            .unwrap()
            .as_ref()
            .map(|(u, _)| u.clone())
    }

    /// Turns it on or off, for good: the next dined does the same.
    pub async fn set(&self, on: bool, config: Config) -> anyhow::Result<Option<String>> {
        if !on {
            match std::fs::remove_file(&self.switch) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
            let running = self.running.lock().unwrap().take();
            if let Some((_, task)) = running {
                task.abort();
                // Closed by the time this returns.
                let _ = task.await;
            }
            return Ok(None);
        }
        let url = self.start(config).await?;
        std::fs::write(&self.switch, "on\n")?;
        Ok(Some(url))
    }

    /// At dined's start: serves again when the owner left it on.
    pub async fn resume(&self, config: Config) -> anyhow::Result<Option<String>> {
        if !self.switch.exists() {
            return Ok(None);
        }
        self.start(config).await.map(Some)
    }

    async fn start(&self, config: Config) -> anyhow::Result<String> {
        if let Some(url) = self.url() {
            return Ok(url);
        }
        let Some(ip) = self.addr else {
            anyhow::bail!(
                "this machine has no private network address to serve on; set DINE_LAN_ADDR to its private or tailnet IPv4 address"
            );
        };
        let listener = TcpListener::bind((ip, self.port))
            .await
            .map_err(|e| anyhow::anyhow!("cannot listen on {ip}:{}: {e}", self.port))?;
        let url = format!("http://{}/", listener.local_addr()?);
        // Anyone on the network reaches it: a cap on connections, and on
        // connections from one address, before a byte is read, and a
        // deadline on the request head, so idle ones hold nothing for long.
        let gate =
            crate::accept::Gate::new(crate::app::MAX_CONNECTIONS, crate::app::MAX_PER_SOURCE);
        let task = tokio::spawn(async move {
            loop {
                let (conn, from) = match listener.accept().await {
                    Ok(c) => c,
                    Err(e) => {
                        crate::accept::after_error("the home-network app", &e).await;
                        continue;
                    }
                };
                // Never the internet, even routed to this private address.
                if !crate::exposure::answers(ip.into(), from.ip()) {
                    continue;
                }
                let Some(pass) = gate.admit(from.ip()) else {
                    continue;
                };
                let config = config.clone();
                tokio::spawn(async move {
                    let _pass = pass;
                    let _ = crate::app::respond(conn, |_| config()).await;
                });
            }
        });
        *self.running.lock().unwrap() = Some((url.clone(), task));
        Ok(url)
    }
}

impl Drop for LanApp {
    fn drop(&mut self) {
        if let Some((_, task)) = self.running.get_mut().unwrap().take() {
            task.abort();
        }
    }
}
