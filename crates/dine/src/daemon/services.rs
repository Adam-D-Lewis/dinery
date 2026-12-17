//! Host services for running sandboxes: dined holds `dine-guest services`
//! open in each sandbox granted a cluster, and serves what arrives on the
//! guest's 7480 with that sandbox's Kubernetes proxy. The sandbox holds
//! only a kubeconfig with placeholders made for it; every request lands in
//! its audit log, one JSON line each, under `audit/` in the data directory.

use super::Daemon;
use crate::kube_proxy::{self, Grant, Limits, Proxy};
use crate::model::Workspace;
use crate::pg_proxy;
use crate::sandbox::{As, Backend};
use crate::vault::Credential;
use crate::{aws_proxy, azure, gcp};
use dine_proto::WorkspaceId;
use dine_proto::audit::{Entry, MAX_AUDIT};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// An audit file past this is moved aside to `.1`, replacing the one there.
const AUDIT_ROTATE: u64 = 4 * 1024 * 1024;
/// Where dined keeps the key placeholders are made from.
const KEY_FILE: &str = "service-key";

pub(super) struct Held {
    task: tokio::task::JoinHandle<()>,
    servers: Arc<Servers>,
}

/// What a sandbox's services hold: its clusters, databases and cloud accounts.
#[derive(Default)]
struct Grants {
    kube: Vec<Grant>,
    db: Vec<pg_proxy::Grant>,
    aws: Vec<aws_proxy::Grant>,
    /// The GCP accounts, the first the metadata server's `default`.
    gcp: Vec<gcp::Identity>,
    /// The Azure accounts, the first the default, with the identity
    /// header their endpoint asks for.
    azure: Option<(Vec<azure::Grant>, String)>,
    /// Each Chrome profile's cookie proxy, on its guest port.
    cookies: Vec<(u16, Arc<crate::cookie_proxy::CookieProxy>)>,
    /// The tokens dine's API guard puts in (`crate::api_guard`).
    guard: Vec<crate::api_guard::Swap>,
    /// The credentials plug-ins serve (`crate::cred_plugin`), each on its
    /// plug-in's port.
    plugins: Vec<crate::cred_plugin::Grant>,
}

impl Grants {
    fn is_empty(&self) -> bool {
        self.ports().is_empty()
    }

    /// The guest ports to listen on: only those with a service behind them.
    fn ports(&self) -> Vec<u16> {
        use dine_proto::mux::*;
        [
            (KUBE_PORT, !self.kube.is_empty()),
            (DB_PORT, !self.db.is_empty()),
            (AWS_PORT, !self.aws.is_empty()),
            (GCP_PORT, !self.gcp.is_empty()),
            (AZURE_PORT, self.azure.is_some()),
        ]
        .into_iter()
        .filter_map(|(p, on)| on.then_some(p))
        .chain(self.cookies.iter().map(|(p, _)| *p))
        .chain((!self.guard.is_empty()).then_some(crate::api_guard::PORT))
        .chain(self.plugins.iter().filter_map(|g| g.port()))
        .collect()
    }
}

/// One sandbox's servers, one per kind of service, each logging to the
/// sandbox's audit log. Their grants change live; the pipe stays.
struct Servers {
    kube: Arc<Proxy>,
    db: Arc<pg_proxy::Proxy>,
    /// Each database's `user@host:port/db`, for its audit lines.
    db_targets: Arc<std::sync::Mutex<std::collections::HashMap<String, String>>>,
    aws: Arc<aws_proxy::Proxy>,
    gcp: Arc<gcp::MetadataServer>,
    /// Remade when the identity header changes (another Azure account).
    azure: std::sync::Mutex<Option<(String, Arc<azure::Endpoint>)>>,
    cookies: std::sync::Mutex<Vec<(u16, Arc<crate::cookie_proxy::CookieProxy>)>>,
    guard: Arc<crate::api_guard::Guard>,
    plugins: Arc<crate::cred_plugin::Host>,
    audit: PathBuf,
    ws: WorkspaceId,
    /// Who the sandbox belongs to, for the network audit log.
    owner: String,
    /// The guest ports; none known yet while attached to a keeper before
    /// the credentials are (a restarted worker).
    ports: std::sync::Mutex<Vec<u16>>,
    /// Why the grants are not known yet; calls wait for them meanwhile.
    loading: tokio::sync::watch::Sender<Option<String>>,
    /// Connections being served now.
    open: std::sync::atomic::AtomicUsize,
}

/// Counts a connection as open while it is served.
struct Open<'a>(&'a std::sync::atomic::AtomicUsize);
impl Drop for Open<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Servers {
    fn new(
        audit: PathBuf,
        ws: WorkspaceId,
        owner: String,
        ports: Vec<u16>,
        relay: aws_proxy::Relay,
    ) -> Servers {
        let log = |audit: &PathBuf, ws: &WorkspaceId| {
            let (file, ws, owner) = (audit.clone(), ws.clone(), owner.clone());
            move |e: Entry| {
                // The network audit log too, with every other call it made.
                super::netaudit::log_service(&ws, &owner, &e);
                if let Err(err) = append(&file, &e) {
                    tracing::warn!("the audit log of {ws}: {err}");
                }
            }
        };
        let guard = Arc::new(
            guard_for_tests().unwrap_or_else(|| crate::api_guard::Guard::new(None, Vec::new())),
        );
        {
            let (ws, owner) = (ws.clone(), owner.clone());
            guard.set_log(move |c| super::netaudit::log_call(&ws, &owner, c, "api-guard"));
        }
        let kube_log = log(&audit, &ws);
        let aws_log = log(&audit, &ws);
        let db_log = log(&audit, &ws);
        let plugin_log = log(&audit, &ws);
        let plugin_ws = ws.clone();
        let db_ws = ws.clone();
        let db_targets: Arc<std::sync::Mutex<std::collections::HashMap<String, String>>> =
            Arc::default();
        let targets = db_targets.clone();
        Servers {
            kube: Arc::new(Proxy::new(Box::new(move |u: kube_proxy::Use| {
                kube_log(u.entry())
            }))),
            aws: Arc::new(
                aws_proxy::Proxy::new(Box::new(move |u: aws_proxy::Use| aws_log(u.entry())))
                    .with_relay(relay),
            ),
            gcp: Arc::new(gcp::MetadataServer::new(Box::new(log(&audit, &ws)))),
            db: Arc::new(pg_proxy::Proxy::new(Box::new(
                move |s: pg_proxy::Session| {
                    let target = targets
                        .lock()
                        .unwrap()
                        .get(&s.credential)
                        .cloned()
                        .unwrap_or_default();
                    // Never the password: a session record holds none.
                    tracing::info!(
                        sandbox = %db_ws,
                        credential = %s.credential,
                        started_ms = s.started_ms,
                        ended_ms = s.ended_ms,
                        bytes_in = s.bytes_from_client,
                        bytes_out = s.bytes_to_client,
                        statements = s.statements,
                        refused = s.refused,
                        "database session: {}",
                        s.end
                    );
                    db_log(db_entry(&s, &target));
                },
            ))),
            db_targets,
            plugins: Arc::new(crate::cred_plugin::Host::new(Box::new(
                move |s: crate::cred_plugin::Session| {
                    // Never a value: a session record holds none.
                    tracing::info!(
                        sandbox = %plugin_ws,
                        credential = %s.credential,
                        plugin = %s.plugin,
                        bytes_in = s.bytes_from_client,
                        bytes_out = s.bytes_to_client,
                        "plug-in session: {}",
                        s.end
                    );
                    plugin_log(plugin_entry(&s));
                },
            ))),
            azure: std::sync::Mutex::new(None),
            cookies: Default::default(),
            guard,
            audit,
            ws,
            owner,
            ports: std::sync::Mutex::new(ports),
            loading: tokio::sync::watch::channel(None).0,
            open: Default::default(),
        }
    }

    fn ports(&self) -> Vec<u16> {
        self.ports.lock().unwrap().clone()
    }

    /// The grants are not known yet, for `why`: calls wait for them.
    fn loading(&self, why: String) {
        self.loading.send_replace(Some(why));
    }

    fn open(&self) -> usize {
        self.open.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// What each server serves from now on: anything no longer held is cut.
    fn set(&self, g: Grants) {
        self.loading.send_replace(None);
        self.kube.set(g.kube);
        *self.db_targets.lock().unwrap() =
            g.db.iter()
                .map(|g| {
                    let u = &g.upstream;
                    (
                        g.credential.clone(),
                        format!("{}@{}:{}/{}", u.user, u.host, u.port, u.database),
                    )
                })
                .collect();
        self.db.set(g.db);
        self.aws.set(g.aws);
        self.gcp.set(g.gcp);
        for (_, c) in &g.cookies {
            let (ws, owner) = (self.ws.clone(), self.owner.clone());
            c.set_log(move |call| super::netaudit::log_call(&ws, &owner, call, "cookies"));
        }
        *self.cookies.lock().unwrap() = g.cookies;
        self.guard.set(g.guard);
        self.plugins.set(g.plugins);
        let mut azure = self.azure.lock().unwrap();
        match g.azure {
            None => {
                if let Some((_, e)) = azure.take() {
                    e.set(Vec::new());
                }
            }
            Some((grants, header)) => {
                if azure.as_ref().is_none_or(|(h, _)| *h != header) {
                    if let Some((_, old)) = azure.take() {
                        old.set(Vec::new());
                    }
                    let (file, ws, owner) =
                        (self.audit.clone(), self.ws.clone(), self.owner.clone());
                    let e = Arc::new(azure::Endpoint::new(
                        header.clone(),
                        Box::new(move |e: Entry| {
                            super::netaudit::log_service(&ws, &owner, &e);
                            if let Err(err) = append(&file, &e) {
                                tracing::warn!("the audit log of {ws}: {err}");
                            }
                        }),
                    ));
                    *azure = Some((header, e));
                }
                if let Some((_, e)) = azure.as_ref() {
                    e.set(grants);
                }
            }
        }
    }

    /// Serves one connection the guest opened on `port`. The cluster and
    /// AWS ports speak TLS (kubectl and the AWS CLI send credentials only
    /// over it); the others are plain, as their clients expect.
    async fn serve(
        &self,
        port: u16,
        io: tokio::io::DuplexStream,
        tls: &tokio_rustls::TlsAcceptor,
        guard_tls: &tokio_rustls::TlsAcceptor,
    ) {
        use dine_proto::mux::*;
        self.open.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let _open = Open(&self.open);
        let mut loading = self.loading.subscribe();
        let timed_out = tokio::time::timeout(wait(), async {
            let _ = loading.wait_for(Option::is_none).await;
        })
        .await
        .is_err();
        if timed_out {
            let why = self.loading.borrow().clone().unwrap_or_default();
            return refuse(
                port,
                io,
                tls,
                &format!("dine: {why}; try again in a moment"),
            )
            .await;
        }
        match port {
            KUBE_PORT | AWS_PORT => match tls.accept(io).await {
                Ok(io) if port == KUBE_PORT => self.kube.serve(io).await,
                Ok(io) => self.aws.serve(io).await,
                Err(e) => tracing::debug!("a sandbox's TLS to its port {port}: {e}"),
            },
            DB_PORT => self.db.serve(io).await,
            crate::api_guard::PORT => match guard_tls.accept(io).await {
                Ok(io) => self.guard.clone().serve(io).await,
                Err(e) => tracing::debug!("a sandbox's TLS to dine's API guard: {e}"),
            },
            GCP_PORT => self.gcp.serve(io).await,
            p if self.plugins.ports().contains(&p) => self.plugins.serve(p, io).await,
            AZURE_PORT => {
                let e = self.azure.lock().unwrap().as_ref().map(|(_, e)| e.clone());
                if let Some(e) = e {
                    e.serve(io).await;
                }
            }
            p => {
                let proxy = self
                    .cookies
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|(q, _)| *q == p)
                    .map(|(_, c)| c.clone());
                if let Some(c) = proxy {
                    c.serve(io).await;
                }
            }
        }
    }
}

/// How long a call waits for its sandbox's grants (`Servers::loading`).
fn wait() -> Duration {
    std::env::var("DINE_SERVICES_WAIT_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .map_or(Duration::from_secs(30), Duration::from_millis)
}

/// Answers a call on `port` that cannot be served with `message`, in the
/// port's protocol, so the client prints it.
async fn refuse(
    port: u16,
    io: tokio::io::DuplexStream,
    tls: &tokio_rustls::TlsAcceptor,
    message: &str,
) {
    use dine_proto::mux::*;
    let message = message.to_owned();
    match port {
        KUBE_PORT | AWS_PORT => {
            let Ok(io) = tls.accept(io).await else { return };
            let svc = hyper::service::service_fn(move |req| {
                let r = match port {
                    KUBE_PORT => kube_proxy::unavailable(&message),
                    _ => aws_proxy::unavailable(&req, &message),
                };
                async move { Ok::<_, std::convert::Infallible>(r) }
            });
            crate::http_conn::serve(io, svc, false).await;
        }
        DB_PORT => pg_proxy::unavailable(io, &message).await,
        // TLS under the guard's own identity: the client sees a closed call.
        crate::api_guard::PORT => {}
        // A plug-in's port speaks the plug-in's protocol: a closed call.
        p if !SERVICE_PORTS.contains(&p) => {}
        _ => {
            let body = serde_json::json!({
                "error": "service_unavailable",
                "error_description": message,
                "message": message,
            })
            .to_string();
            let svc = hyper::service::service_fn(move |_| {
                let r = hyper::Response::builder()
                    .status(503)
                    .header(hyper::header::CONTENT_TYPE, "application/json")
                    .body(http_body_util::Full::new(hyper::body::Bytes::from(
                        body.clone(),
                    )))
                    .expect("a valid response");
                async move { Ok::<_, std::convert::Infallible>(r) }
            });
            crate::http_conn::serve(io, svc, false).await;
        }
    }
}

/// One database session as the sandbox's audit log keeps it.
fn db_entry(s: &pg_proxy::Session, target: &str) -> Entry {
    let secs = s.ended_ms.saturating_sub(s.started_ms).div_ceil(1000);
    let refused = match (s.refused, s.statements) {
        (0, _) => None,
        (_, 0) if s.credential.is_empty() || s.end.starts_with("refused") => Some(s.end.clone()),
        (n, _) => Some(format!(
            "refused {n} statement{}",
            if n == 1 { "" } else { "s" }
        )),
    };
    Entry {
        at: s.started_ms / 1000,
        service: "postgres".into(),
        credential: s.credential.clone(),
        action: "session".into(),
        resource: format!(
            "{target}: {} statement{} in {secs} s, {} bytes in and {} out; {}",
            s.statements,
            if s.statements == 1 { "" } else { "s" },
            s.bytes_from_client,
            s.bytes_to_client,
            s.end
        ),
        path: String::new(),
        status: None,
        refused,
    }
}

/// One plug-in session as the sandbox's audit log keeps it.
fn plugin_entry(s: &crate::cred_plugin::Session) -> Entry {
    let secs = s.ended_ms.saturating_sub(s.started_ms).div_ceil(1000);
    let refused =
        (s.end.starts_with("refused") || s.end.starts_with("cut off")).then(|| s.end.clone());
    Entry {
        at: s.started_ms / 1000,
        service: s.protocol.clone(),
        credential: s.credential.clone(),
        action: "session".into(),
        resource: format!(
            "plug-in {}{}: {secs} s, {} bytes in and {} out; {}",
            s.plugin,
            match s.upstreams.is_empty() {
                true => String::new(),
                false => format!(" to {}", s.upstreams.join(", ")),
            },
            s.bytes_from_client,
            s.bytes_to_client,
            s.end
        ),
        path: String::new(),
        status: None,
        refused,
    }
}

/// Kills the guest process when the task holding it ends or is aborted.
struct KillOnDrop(tokio::process::Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.start_kill();
    }
}

fn audit_file(dir: &Path, id: &WorkspaceId) -> PathBuf {
    dir.join("audit")
        .join(format!("{}.jsonl", id.sandbox_name()))
}

fn append(file: &Path, e: &Entry) -> std::io::Result<()> {
    if let Some(d) = file.parent() {
        std::fs::create_dir_all(d)?;
    }
    if std::fs::metadata(file).is_ok_and(|m| m.len() > AUDIT_ROTATE) {
        std::fs::rename(file, file.with_extension("jsonl.1"))?;
    }
    let mut line = serde_json::to_vec(e).map_err(std::io::Error::other)?;
    line.push(b'\n');
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)?
        .write_all(&line)
}

/// The key placeholders are made from, made once and kept 0600. Sandboxes
/// starting together all get the one key the first of them wrote.
fn service_key(sealed: &crate::state::Sealed, dir: &Path) -> anyhow::Result<Vec<u8>> {
    let f = dir.join(KEY_FILE);
    let make = || {
        let mut k = vec![0u8; 32];
        getrandom::fill(&mut k).map_err(|e| anyhow::anyhow!("no randomness: {e}"))?;
        Ok(k)
    };
    match sealed.read_or_remake(&f, make)? {
        kept if kept.len() == 32 => Ok(kept),
        _ => {
            let k = make()?;
            sealed.write(&f, &k)?;
            Ok(k)
        }
    }
}

/// The most a stopping dined waits for sandboxes' open connections.
const SERVICES_DRAIN: Duration = Duration::from_secs(10);

/// Whether a keeper (`dine-guest services keep`) holds `ports` in sandbox
/// `name`, so they outlive this dined; one is started when none does. False
/// for a dine-guest from before keepers.
async fn keeper(msb: &Backend, name: &str, ports: &[String]) -> bool {
    let ready = || async {
        let mut argv = vec!["dine-guest", "services", "ready"];
        argv.extend(ports.iter().map(String::as_str));
        msb.exec(name, As::Agent, &argv).await.is_ok()
    };
    if ready().await {
        return true;
    }
    if ports.is_empty() {
        return false;
    }
    let mut keep: Vec<String> = ["dine-guest", "services", "keep"]
        .map(String::from)
        .to_vec();
    keep.extend(ports.iter().cloned());
    if let Err(e) = msb
        .exec_detached(name, As::Agent, "/home/dine", &keep)
        .await
    {
        tracing::debug!("starting the services keeper in {name}: {e:#}");
        return false;
    }
    for _ in 0..20 {
        if ready().await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

impl Daemon {
    /// The clusters sandbox `w` holds, as its proxy serves them.
    fn kube_grants(&self, w: &Workspace, held: &[Credential]) -> anyhow::Result<Vec<Grant>> {
        let key = service_key(&self.sealed, &self.data_dir)?;
        Ok(granted(w, held)
            .into_iter()
            .filter_map(|c| {
                let k = c.kube.as_ref()?;
                Some(Grant {
                    credential: c.name.clone(),
                    placeholder: kube_proxy::placeholder(&key, &w.id.sandbox_name(), &c.name),
                    upstream: c.kube_upstream()?,
                    limits: Limits {
                        namespaces: k.namespaces.clone(),
                        read_only: k.read_only,
                    },
                })
            })
            .collect())
    }

    /// The databases sandbox `w` holds, as its proxy serves them.
    fn db_grants(
        &self,
        w: &Workspace,
        held: &[Credential],
    ) -> anyhow::Result<Vec<pg_proxy::Grant>> {
        let key = service_key(&self.sealed, &self.data_dir)?;
        Ok(granted(w, held)
            .into_iter()
            .filter_map(|c| {
                let (upstream, guard) = c.db_upstream()?;
                Some(pg_proxy::Grant {
                    credential: c.name.clone(),
                    placeholder: pg_proxy::placeholder(&key, &w.id.sandbox_name(), &c.name),
                    upstream,
                    guard,
                })
            })
            .collect())
    }

    fn grants(&self, w: &Workspace) -> anyhow::Result<Grants> {
        let held = self.held_credentials(w)?;
        let key = service_key(&self.sealed, &self.data_dir)?;
        let sandbox = w.id.sandbox_name();
        let granted = granted(w, &held);
        Ok(Grants {
            kube: self.kube_grants(w, &held)?,
            db: self.db_grants(w, &held)?,
            aws: granted
                .iter()
                .filter_map(|c| aws_grant(&key, &sandbox, c))
                .collect(),
            gcp: granted.iter().filter_map(|c| gcp_identity(c)).collect(),
            azure: {
                let all: Vec<(azure::Grant, String)> =
                    granted.iter().filter_map(|c| azure_grant(c)).collect();
                // One endpoint, under the first account's header.
                let header = all.first().map(|(_, h)| h.clone());
                header.map(|h| (all.into_iter().map(|(g, _)| g).collect(), h))
            },
            cookies: self.cookie_proxies(w),
            guard: crate::policy::guard_swaps(&w.policy, &held)?,
            plugins: self.plugin_grants(w, &held)?,
        })
    }

    /// The credentials plug-ins serve for sandbox `w`, each with the
    /// plug-in as installed on this machine, or why it is not.
    fn plugin_grants(
        &self,
        w: &Workspace,
        held: &[Credential],
    ) -> anyhow::Result<Vec<crate::cred_plugin::Grant>> {
        let key = service_key(&self.sealed, &self.data_dir)?;
        let store = self.cred_plugin_store();
        let sandbox = w.id.sandbox_name();
        Ok(granted(w, held)
            .into_iter()
            .filter_map(|c| {
                let p = c.plugin.as_ref()?;
                let plugin = store.get(&p.plugin);
                if let Err(e) = &plugin {
                    tracing::warn!(
                        "sandbox {sandbox}: credential {} is not served: {e}",
                        c.name
                    );
                }
                Some(crate::cred_plugin::Grant {
                    credential: c.name.clone(),
                    sandbox: sandbox.clone(),
                    placeholder: crate::cred_plugin::placeholder(&key, &sandbox, &c.name),
                    plugin,
                    fields: p.fields.clone(),
                    secrets: c.plugin_secrets().unwrap_or_default(),
                })
            })
            .collect())
    }

    /// Writes the sandbox's plug-in variables into
    /// `/etc/profile.d/dine-plugins.sh`, or removes the file when no
    /// plug-in serves it: `<ENV>_<NAME>` for each credential, and `<ENV>`
    /// for the first of each variable.
    pub(super) async fn write_plugin_env(
        &self,
        msb: &Backend,
        w: &Workspace,
        held: &[Credential],
    ) -> anyhow::Result<()> {
        let grants = self.plugin_grants(w, held)?;
        let body = plugin_env(&grants);
        msb.exec_input(
            &w.id.sandbox_name(),
            As::Root,
            &[
                "sh",
                "-c",
                ENV_WRITE,
                "sh",
                "/etc/profile.d/dine-plugins.sh",
            ],
            body.as_bytes(),
        )
        .await?;
        Ok(())
    }

    /// Kills every process of plug-in `name` in every sandbox: it was
    /// removed from this machine.
    pub(super) fn stop_plugin_everywhere(&self, name: &str) {
        let servers: Vec<Arc<Servers>> = self
            .services
            .lock()
            .unwrap()
            .values()
            .map(|h| h.servers.clone())
            .collect();
        for s in servers {
            s.plugins.stop_plugin(name);
        }
    }

    /// Writes the sandbox's database variables into
    /// `/etc/profile.d/dine-databases.sh`, which every agent's login shell
    /// reads, or removes the file when it holds no database. Each database
    /// gets `DATABASE_URL_<NAME>` naming dined's proxy with the sandbox's
    /// placeholder; the first granted also gets `DATABASE_URL` and libpq's
    /// `PG*` variables.
    pub(super) async fn write_db_env(
        &self,
        msb: &Backend,
        w: &Workspace,
        held: &[Credential],
    ) -> anyhow::Result<()> {
        let grants = self.db_grants(w, held)?;
        let body = db_env(&grants);
        msb.exec_input(
            &w.id.sandbox_name(),
            As::Root,
            &[
                "sh",
                "-c",
                ENV_WRITE,
                "sh",
                "/etc/profile.d/dine-databases.sh",
            ],
            body.as_bytes(),
        )
        .await?;
        Ok(())
    }

    /// Points the hosts dine's API guard stands in for (only those the
    /// sandbox holds a token of) at the guest's loopback, and has the guest
    /// trust the guard; with none, takes both away again.
    /// A gVisor sandbox whose network is dine-net trusts dine-net's CA
    /// (its certificate only), in the system bundle every tool reads.
    pub(super) async fn trust_net_ca(&self, msb: &Backend, w: &Workspace) -> anyhow::Result<()> {
        if !msb.net_engine() {
            return Ok(());
        }
        let ca = self.net_ca()?;
        msb.exec_input(
            &w.id.sandbox_name(),
            As::Root,
            &crate::gvisor_net::TRUST_CA,
            ca.cert_pem.as_bytes(),
        )
        .await?;
        Ok(())
    }

    pub(super) async fn write_guard_files(
        &self,
        msb: &Backend,
        w: &Workspace,
        held: &[Credential],
    ) -> anyhow::Result<()> {
        let mut hosts: Vec<String> = crate::policy::guard_swaps(&w.policy, held)?
            .into_iter()
            .map(|s| s.host)
            .collect();
        hosts.sort();
        hosts.dedup();
        let ca = match hosts.is_empty() {
            true => String::new(),
            false => crate::api_guard::GuardTls::load_or_make(&self.sealed, &self.data_dir)?.ca_pem,
        };
        let mut argv = vec![
            "sh",
            "-c",
            GUARD_WRITE,
            "sh",
            "/etc/hosts",
            "/usr/local/share/ca-certificates/dine-api-guard.crt",
        ];
        argv.extend(hosts.iter().map(String::as_str));
        msb.exec_input(&w.id.sandbox_name(), As::Root, &argv, ca.as_bytes())
            .await?;
        Ok(())
    }

    /// Writes the sandbox's kubeconfig (`~/.kube/config`), or removes the
    /// one dine wrote when it holds no cluster. A kubeconfig of the
    /// agent's own is left alone; dine's then goes to `~/.kube/dine-config`.
    pub(super) async fn write_kubeconfig(
        &self,
        msb: &Backend,
        w: &Workspace,
        held: &[Credential],
    ) -> anyhow::Result<()> {
        let grants = self.kube_grants(w, held)?;
        // A person's own credential is named without its private prefix.
        let names: Vec<String> = grants
            .iter()
            .map(|g| match crate::scope::is_tagged(&g.credential) {
                true => g.credential[11..].to_owned(),
                false => g.credential.clone(),
            })
            .collect();
        let clusters: Vec<kube_proxy::GuestCluster> = grants
            .iter()
            .zip(&names)
            .map(|(g, name)| kube_proxy::GuestCluster {
                name,
                namespace: held
                    .iter()
                    .find(|c| c.name == g.credential)
                    .and_then(|c| c.kube.as_ref()?.namespace.as_deref()),
                placeholder: &g.placeholder,
            })
            .collect();
        let tls = crate::service_tls::ServiceTls::load_or_make(&self.sealed, &self.data_dir)?;
        let body = kube_proxy::guest_kubeconfig(&clusters, &tls.ca_pem);
        msb.exec_input(
            &w.id.sandbox_name(),
            As::Agent,
            &[
                "sh",
                "-c",
                GUEST_FILE_WRITE,
                "sh",
                "/home/dine/.kube/config",
            ],
            body.as_bytes(),
        )
        .await?;
        Ok(())
    }

    /// Starts serving a running sandbox's clusters, if it holds any, and
    /// makes a held proxy serve what the sandbox holds now.
    /// Writes the sandbox's AWS config and credentials files: its own
    /// dummy keys, and dined's AWS proxy on 127.0.0.1:7481 as the endpoint
    /// for every service, with the CA it is served under. The files dine
    /// wrote are removed when the sandbox holds no AWS account.
    pub(super) async fn write_aws_config(
        &self,
        msb: &Backend,
        w: &Workspace,
        held: &[Credential],
    ) -> anyhow::Result<()> {
        let key = service_key(&self.sealed, &self.data_dir)?;
        let accounts: Vec<aws_profile::Account> = granted(w, held)
            .into_iter()
            .filter_map(|c| match &c.cloud {
                Some(dine_proto::cloud::CloudSpec::Aws { regions, .. }) => {
                    let (id, secret) = aws_proxy::placeholder(&key, &w.id.sandbox_name(), &c.name);
                    Some(aws_profile::Account {
                        name: plain(&c.name),
                        key_id: id,
                        secret,
                        region: regions.first().cloned(),
                    })
                }
                _ => None,
            })
            .collect();
        let tls = crate::service_tls::ServiceTls::load_or_make(&self.sealed, &self.data_dir)?;
        let (credentials, config) = aws_profile::files(&accounts, &aws_proxy::guest_endpoint());
        let ca = match accounts.is_empty() {
            true => String::new(),
            false => format!("# dine-managed\n{}", tls.ca_pem.trim_end()),
        };
        for (path, body) in [
            ("/home/dine/.aws/credentials", credentials),
            ("/home/dine/.aws/config", config),
            ("/home/dine/.aws/dine-ca.pem", ca),
        ] {
            msb.exec_input(
                &w.id.sandbox_name(),
                As::Agent,
                &["sh", "-c", GUEST_FILE_WRITE, "sh", path],
                body.as_bytes(),
            )
            .await?;
        }
        Ok(())
    }

    /// Writes a gcloud configuration per GCP account the sandbox holds
    /// (`~/.config/gcloud/configurations/config_<name>`, naming its service
    /// account and project), and removes those dine wrote for accounts it
    /// no longer holds. `CLOUDSDK_ACTIVE_CONFIG_NAME` names the first.
    pub(super) async fn write_gcloud_configs(
        &self,
        msb: &Backend,
        w: &Workspace,
        held: &[Credential],
    ) -> anyhow::Result<()> {
        const DIR: &str = "/home/dine/.config/gcloud/configurations";
        let configs: Vec<(String, String)> = granted(w, held)
            .into_iter()
            .filter_map(|c| match &c.cloud {
                Some(dine_proto::cloud::CloudSpec::Gcp {
                    project_id,
                    client_email,
                    ..
                }) => Some((
                    plain(&c.name),
                    format!(
                        "# dine-managed: the account's tokens come from dined's metadata server.\n[core]\naccount = {client_email}\nproject = {project_id}"
                    ),
                )),
                _ => None,
            })
            .collect();
        let sandbox = w.id.sandbox_name();
        let keep: Vec<String> = configs.iter().map(|(n, _)| format!("config_{n}")).collect();
        let mut argv = vec!["sh", "-c", GCLOUD_PRUNE, "sh", DIR];
        argv.extend(keep.iter().map(String::as_str));
        msb.exec(&sandbox, As::Agent, &argv).await?;
        for (name, body) in &configs {
            let path = format!("{DIR}/config_{name}");
            msb.exec_input(
                &sandbox,
                As::Agent,
                &["sh", "-c", GUEST_FILE_WRITE, "sh", &path],
                body.as_bytes(),
            )
            .await?;
        }
        Ok(())
    }

    pub(super) fn ensure_services(self: &Arc<Self>, id: &WorkspaceId) {
        let Some(w) = self.get(id) else { return };
        let grants = match self.grants(&w) {
            Ok(g) => g,
            // Not loaded yet (a worker that just started): attach to the
            // keeper anyway, so calls wait instead of failing.
            Err(e) if !w.policy.credentials.is_empty() => {
                tracing::info!("the services of {id}: {e:#}; calls wait for them");
                let mut map = self.services.lock().unwrap();
                match map.get(id) {
                    Some(h) if !h.task.is_finished() => h.servers.loading(format!("{e:#}")),
                    _ => {
                        let servers = Arc::new(Servers::new(
                            audit_file(&self.data_dir, id),
                            id.clone(),
                            w.owner().unwrap_or("owner").to_string(),
                            Vec::new(),
                            self.aws_relay(),
                        ));
                        servers.loading(format!("{e:#}"));
                        let task =
                            tokio::spawn(self.clone().hold_services(id.clone(), servers.clone()));
                        map.insert(id.clone(), Held { task, servers });
                    }
                }
                return;
            }
            Err(e) => {
                tracing::warn!("the services of {id}: {e:#}");
                Grants::default()
            }
        };
        let ports = grants.ports();
        let mut map = self.services.lock().unwrap();
        if grants.is_empty() {
            if let Some(h) = map.remove(id) {
                h.servers.set(Grants::default());
                h.task.abort();
            }
            return;
        }
        // The same ports keep the pipe; other ports need a new one. A pipe
        // attached before the ports were known keeps the keeper's.
        if let Some(h) = map.get(id)
            && !h.task.is_finished()
            && (h.servers.ports() == ports || h.servers.ports().is_empty())
        {
            *h.servers.ports.lock().unwrap() = ports;
            h.servers.set(grants);
            return;
        }
        if let Some(h) = map.remove(id) {
            h.servers.set(Grants::default());
            h.task.abort();
        }
        let servers = Arc::new(Servers::new(
            audit_file(&self.data_dir, id),
            id.clone(),
            w.owner().unwrap_or("owner").to_string(),
            ports,
            self.aws_relay(),
        ));
        servers.set(grants);
        let task = tokio::spawn(self.clone().hold_services(id.clone(), servers.clone()));
        map.insert(id.clone(), Held { task, servers });
    }

    /// Gives a running sandbox's API guard its tokens as they are now: after
    /// a token was renewed, which msb takes live and the guard from here.
    /// Fails when the guard could not be given them; the change of the
    /// credential then reaches it with the sandbox's services
    /// (`refresh_services`).
    pub(super) fn refresh_guard(&self, id: &WorkspaceId) -> anyhow::Result<()> {
        let w = self.require(id)?;
        let held = self.held_credentials(&w)?;
        let swaps = crate::policy::guard_swaps(&w.policy, &held)?;
        let servers = self
            .services
            .lock()
            .unwrap()
            .get(id)
            .map(|h| h.servers.clone());
        match servers {
            Some(s) => s.guard.set(swaps),
            // Nothing for the guard: nothing to wait for.
            None if swaps.is_empty() => {}
            None => anyhow::bail!("its services are not up yet"),
        }
        Ok(())
    }

    /// Ends a sandbox's services: everything it held is cut off at once.
    pub(super) fn stop_services(&self, id: &WorkspaceId) {
        if let Some(h) = self.services.lock().unwrap().remove(id) {
            h.servers.set(Grants::default());
            h.task.abort();
        }
    }

    async fn hold_services(self: Arc<Self>, id: WorkspaceId, servers: Arc<Servers>) {
        while self.running(&id).is_ok() {
            if let Err(e) = self.services_once(&id, &servers).await {
                tracing::debug!("services in {id}: {e:#}");
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }

    async fn services_once(&self, id: &WorkspaceId, servers: &Arc<Servers>) -> anyhow::Result<()> {
        let w = self.running(id).map_err(anyhow::Error::msg)?;
        // dine-guest needs no secret: before a restarted worker has the
        // credentials, the pipe is made without them.
        let msb = self.msb_for(&w).unwrap_or_else(|_| self.msb.clone());
        let name = id.sandbox_name();
        let ports: Vec<String> = servers.ports().iter().map(u16::to_string).collect();
        let argv: Vec<&str> = match keeper(&msb, &name, &ports).await {
            // The ports are not known yet: only a keeper holding some will do.
            false if ports.is_empty() => anyhow::bail!("no services keeper runs yet"),
            true => vec!["dine-guest", "services", "attach"],
            // A dine-guest from before keepers: the pipe holds the ports.
            false => ["dine-guest", "services"]
                .into_iter()
                .chain(ports.iter().map(String::as_str))
                .collect(),
        };
        let mut child = KillOnDrop(msb.exec_stream(&name, As::Agent, &argv).await?);
        let stdin = child.0.stdin.take().expect("piped");
        let stdout = child.0.stdout.take().expect("piped");
        let tls =
            crate::service_tls::ServiceTls::load_or_make(&self.sealed, &self.data_dir)?.acceptor;
        let guard_tls =
            crate::api_guard::GuardTls::load_or_make(&self.sealed, &self.data_dir)?.acceptor;
        let servers = servers.clone();
        let detach = crate::http_conn::stopping();
        crate::services::serve_until(stdout, stdin, detach, move |p, io| {
            let (servers, tls, guard_tls) = (servers.clone(), tls.clone(), guard_tls.clone());
            async move { servers.serve(p, io, &tls, &guard_tls).await }
        })
        .await?;
        Ok(())
    }

    /// Stopping: each sandbox's pipe takes no new connection (they wait in
    /// the sandbox for the next dined) and those open finish, for at most
    /// `SERVICES_DRAIN`.
    pub(super) async fn drain_services(&self) {
        crate::http_conn::stop();
        let servers: Vec<Arc<Servers>> = self
            .services
            .lock()
            .unwrap()
            .values()
            .map(|h| h.servers.clone())
            .collect();
        let done = async {
            while servers.iter().any(|s| s.open() > 0) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        if tokio::time::timeout(SERVICES_DRAIN, done).await.is_err() {
            tracing::warn!("sandbox connections still open after {SERVICES_DRAIN:?}; cutting them");
        }
    }
    /// Adds a line to sandbox `id`'s audit log for something dined did
    /// for it on its own (`service` names what: "handoff").
    pub(super) fn audit_note(&self, id: &WorkspaceId, service: &str, action: &str, resource: &str) {
        let e = Entry {
            at: super::now(),
            service: service.into(),
            credential: String::new(),
            action: action.into(),
            resource: resource.into(),
            path: String::new(),
            status: None,
            refused: None,
        };
        if let Err(err) = append(&audit_file(&self.data_dir, id), &e) {
            tracing::warn!("{id}'s audit log: {err}");
        }
    }

    pub(super) fn sandbox_audit(&self, id: &WorkspaceId) -> anyhow::Result<dine_proto::Response> {
        self.require(id)?;
        let file = audit_file(&self.data_dir, id);
        let mut entries: Vec<Entry> = Vec::new();
        for f in [file.with_extension("jsonl.1"), file] {
            let text = std::fs::read_to_string(&f).unwrap_or_default();
            entries.extend(text.lines().filter_map(|l| serde_json::from_str(l).ok()));
        }
        let skip = entries.len().saturating_sub(MAX_AUDIT);
        Ok(dine_proto::Response::Audit {
            entries: entries.split_off(skip),
        })
    }
}

/// Writes stdin to `$1` in the sandbox (its kubeconfig, its AWS files), or
/// removes the one dine wrote there when stdin is empty. A file of the
/// agent's own already at `$1` is kept, and dine's goes beside it as
/// `dine-<name>`.
const GUEST_FILE_WRITE: &str = r#"f=$1; d=${f%/*}; body=$(cat)
mine() { grep -qs dine-managed "$1"; }
[ -e "$f" ] && ! mine "$f" && f=$d/dine-${f##*/}
if [ -z "$body" ]; then mine "$f" && rm -f "$f"; exit 0; fi
mkdir -p "$d" && umask 077 && printf '%s\n' "$body" > "$f""#;

/// The credentials sandbox `w` was granted, in the order granted: the
/// first of each kind is its default.
fn granted<'a>(w: &Workspace, held: &'a [Credential]) -> Vec<&'a Credential> {
    w.policy
        .credentials
        .iter()
        .filter_map(|name| held.iter().find(|c| &c.name == name))
        .collect()
}

/// A vault name as people know it: a person's private prefix left off.
fn plain(name: &str) -> String {
    crate::scope::untagged(name).to_owned()
}

/// The sandbox's `~/.aws/credentials` and `~/.aws/config`.
mod aws_profile {
    pub(super) struct Account {
        pub name: String,
        pub key_id: String,
        pub secret: String,
        pub region: Option<String>,
    }

    /// One profile per account, named like it, and the first again as
    /// `[default]`; empty when there is none. Only dummy keys.
    pub(super) fn files(accounts: &[Account], endpoint: &str) -> (String, String) {
        let Some(first) = accounts.first() else {
            return (String::new(), String::new());
        };
        let mut creds =
            String::from("# dine-managed: placeholders; dined signs with the real credentials.");
        let mut config = String::from("# dine-managed");
        let sections = std::iter::once(("default".to_owned(), "default".to_owned(), first)).chain(
            accounts
                .iter()
                .map(|a| (a.name.clone(), format!("profile {}", a.name), a)),
        );
        for (cred_section, config_section, a) in sections {
            let region = a.region.as_deref().unwrap_or("us-east-1");
            creds.push_str(&format!(
                "\n[{cred_section}]\naws_access_key_id = {}\naws_secret_access_key = {}",
                a.key_id, a.secret
            ));
            config.push_str(&format!(
                "\n[{config_section}]\nregion = {region}\nendpoint_url = {endpoint}\nca_bundle = /home/dine/.aws/dine-ca.pem"
            ));
        }
        (creds, config)
    }
}

/// Removes the gcloud configurations dine wrote in `$1` but those named
/// after it.
const GCLOUD_PRUNE: &str = r#"d=$1; shift
for f in "$d"/config_*; do
  [ -f "$f" ] && grep -qs dine-managed "$f" || continue
  keep=; for k; do [ "${f##*/}" = "$k" ] && keep=1; done
  [ -n "$keep" ] || rm -f "$f"
done"#;

/// The profile script for a sandbox's databases; empty when it has none.
fn db_env(grants: &[pg_proxy::Grant]) -> String {
    if grants.is_empty() {
        return String::new();
    }
    let host = "127.0.0.1";
    let port = dine_proto::mux::DB_PORT;
    let mut out = String::from(
        "# dine-managed: the databases this sandbox was given, through dined's proxy.\n# The passwords here are placeholders; see the dine-connectors skill.\n",
    );
    // A person's own credential is named without its private prefix.
    let name = |g: &pg_proxy::Grant| match crate::scope::is_tagged(&g.credential) {
        true => g.credential[11..].to_owned(),
        false => g.credential.clone(),
    };
    let url = |g: &pg_proxy::Grant| {
        format!(
            "postgresql://agent:{}@{host}:{port}/{}?sslmode=disable",
            g.placeholder,
            name(g)
        )
    };
    for g in grants {
        out.push_str(&format!(
            "export {}='{}'\n",
            crate::vault::db_url_var(&name(g)),
            url(g)
        ));
    }
    // The first granted is the default, as libpq and most tools read it.
    if let Some(g) = grants.first() {
        out.push_str(&format!(
            "export DATABASE_URL='{}'\nexport PGHOST={host}\nexport PGPORT={port}\nexport PGUSER=agent\nexport PGDATABASE={}\nexport PGPASSWORD='{}'\nexport PGSSLMODE=disable\n",
            url(g),
            name(g),
            g.placeholder
        ));
    }
    out
}

/// The profile script for the credentials plug-ins serve a sandbox; empty
/// when it has none. Only grants whose plug-in is installed here name a
/// variable, and no variable is set twice.
fn plugin_env(grants: &[crate::cred_plugin::Grant]) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut set: Vec<String> = Vec::new();
    for g in crate::cred_plugin::served(grants) {
        let Ok(i) = &g.plugin else { continue };
        let (Some(env), Some(url)) = (
            &i.manifest.env,
            i.manifest
                .sandbox_url(&plain(&g.credential), &g.placeholder),
        ) else {
            continue;
        };
        let suffix: String = plain(&g.credential)
            .chars()
            .map(|c| match c.is_ascii_alphanumeric() {
                true => c.to_ascii_uppercase(),
                false => '_',
            })
            .collect();
        for var in [format!("{env}_{suffix}"), env.clone()] {
            if !set.contains(&var) {
                lines.push(format!("export {var}='{url}'"));
                set.push(var);
            }
        }
    }
    if lines.is_empty() {
        return String::new();
    }
    format!(
        "# dine-managed: credentials served by plug-ins, through dined.\n# The passwords here are placeholders; see the dine-connectors skill.\n{}\n",
        lines.join("\n")
    )
}

/// Writes stdin to `$1`, or removes it when stdin is empty.
/// `$1` the hosts file, `$2` where the guard's CA goes, then the hosts to
/// send to loopback; the CA on stdin (empty: none). Clients call those
/// hosts on port 443, which dine-guest then holds, so ports from 443 on
/// may be bound.
const GUARD_WRITE: &str = r#"hosts=$1; ca=$2; shift 2
tmp=$(mktemp) && mkdir -p "${hosts%/*}" || exit 1
grep -v ' # dine api guard$' "$hosts" > "$tmp" 2>/dev/null
for h in "$@"; do printf '127.0.0.1 %s # dine api guard\n' "$h" >> "$tmp"; done
cat "$tmp" > "$hosts" && rm -f "$tmp" || exit 1
body=$(cat)
if [ -z "$body" ]; then rm -f "$ca"; else mkdir -p "${ca%/*}" && printf '%s\n' "$body" > "$ca" || exit 1; fi
start=/proc/sys/net/ipv4/ip_unprivileged_port_start
if [ $# -gt 0 ] && [ "$(cat $start 2>/dev/null || echo 0)" -gt 443 ]; then echo 443 > $start 2>/dev/null; fi
update-ca-certificates >/dev/null 2>&1
true"#;

const ENV_WRITE: &str = r#"f=$1; body=$(cat)
if [ -z "$body" ]; then rm -f "$f"; exit 0; fi
mkdir -p "${f%/*}" && umask 022 && printf '%s\n' "$body" > "$f""#;

/// The minted token `key` of cloud account `c`, if it has one.
fn minted<'a>(c: &'a Credential, key: &str) -> Option<&'a crate::vault::Minted> {
    c.cloud_state.as_ref()?.minted.iter().find(|m| m.key == key)
}

/// An AWS account as the sandbox's AWS proxy serves it: the sandbox's
/// dummy keys, and the session credentials the control plane minted.
fn aws_grant(key: &[u8], sandbox: &str, c: &Credential) -> Option<aws_proxy::Grant> {
    let Some(dine_proto::cloud::CloudSpec::Aws {
        services,
        regions,
        actions,
        ..
    }) = &c.cloud
    else {
        return None;
    };
    let (access_key_id, secret_access_key) = aws_proxy::placeholder(key, sandbox, &c.name);
    Some(aws_proxy::Grant {
        credential: c.name.clone(),
        access_key_id,
        secret_access_key,
        real: crate::aws_sts::session(minted(c, "aws")?)?,
        limits: aws_proxy::Limits {
            services: services.clone(),
            regions: regions.clone(),
            actions: actions.clone(),
        },
        endpoint: aws_endpoint(),
        key_relay: c.cloud.as_ref().is_some_and(crate::aws_sts::is_access_key),
    })
}

/// Where AWS calls go: AWS's own endpoints, or the fake AWS tests name.
pub(super) fn aws_endpoint() -> Option<aws_proxy::Endpoint> {
    std::env::var("DINE_AWS_ENDPOINT")
        .ok()
        .map(|url| aws_proxy::Endpoint {
            url,
            ca: std::env::var("DINE_AWS_ENDPOINT_CA").ok(),
        })
}

/// A GCP account as the sandbox's metadata server shows it.
fn gcp_identity(c: &Credential) -> Option<gcp::Identity> {
    let Some(dine_proto::cloud::CloudSpec::Gcp {
        project_id,
        client_email,
        scopes,
        ..
    }) = &c.cloud
    else {
        return None;
    };
    let m = minted(c, "gcp")?;
    Some(gcp::Identity {
        credential: c.name.clone(),
        email: client_email.clone(),
        project_id: project_id.clone(),
        numeric_project_id: c.cloud_state.as_ref()?.project_number.clone(),
        scopes: match scopes.is_empty() {
            true => vec!["https://www.googleapis.com/auth/cloud-platform".into()],
            false => scopes.clone(),
        },
        placeholder: crate::policy::minted_placeholder(&c.name, "gcp"),
        expires: m.expires,
    })
}

/// An Azure account as the sandbox's identity endpoint serves it: a
/// placeholder per resource it was minted for, and the endpoint's header.
fn azure_grant(c: &Credential) -> Option<(azure::Grant, String)> {
    let Some(dine_proto::cloud::CloudSpec::Azure {
        tenant_id,
        client_id,
        ..
    }) = &c.cloud
    else {
        return None;
    };
    let tokens: Vec<azure::Token> = c
        .cloud_state
        .as_ref()?
        .minted
        .iter()
        .filter_map(|m| {
            let r = azure::RESOURCES.iter().find(|r| r.key == m.key)?;
            Some(azure::Token {
                resource: r,
                placeholder: crate::policy::minted_placeholder(&c.name, &m.key),
            })
        })
        .collect();
    let grant = azure::Grant {
        credential: c.name.clone(),
        tenant: tenant_id.clone(),
        client_id: client_id.clone(),
        tokens,
    };
    Some((grant, crate::policy::azure_identity_header(&c.name)))
}

/// Tests stand in a service of their own for the guarded hosts: its
/// address (`DINE_TEST_GUARD_UPSTREAM`) and its certificate, PEM
/// (`DINE_TEST_GUARD_ROOT`). Debug builds only.
fn guard_for_tests() -> Option<crate::api_guard::Guard> {
    use rustls::pki_types::pem::PemObject;
    if !cfg!(debug_assertions) {
        return None;
    }
    let at = std::env::var("DINE_TEST_GUARD_UPSTREAM")
        .ok()?
        .parse()
        .ok()?;
    let pem = std::fs::read(std::env::var_os("DINE_TEST_GUARD_ROOT")?).ok()?;
    let roots = rustls::pki_types::CertificateDer::pem_slice_iter(&pem)
        .filter_map(Result::ok)
        .collect();
    Some(crate::api_guard::Guard::new(Some(at), roots))
}
