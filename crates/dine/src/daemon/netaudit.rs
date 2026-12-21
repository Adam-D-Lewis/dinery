//! The network audit on dined's side (docs/notes/net-audit.md): each sandbox's
//! address at the egress proxy, the registry the proxy follows, and the
//! proxy's process, kept running.

use super::Daemon;
use crate::egress::{self, Entry, Registry};
use crate::model::Workspace;
use crate::policy::NetAudit;
use crate::sandbox::Kind;
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;

/// Set once DNS through the egress proxy failed in a new sandbox here.
static AUDIT_BROKEN: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// What a sandbox whose traffic is logged must resolve at boot, and how
/// many times it is asked.
const DNS_CHECK_NAME: &str = "github.com";
const DNS_CHECKS: u32 = 10;

/// How often dined checks the proxy runs and the registry is current.
const EVERY: Duration = Duration::from_secs(5);

impl Daemon {
    /// Whether sandboxes here boot with their traffic logged.
    pub(super) fn net_audit_on(&self) -> bool {
        egress::enabled() && self.msb.kind() == Kind::Msb && !self.net_audit_broken()
    }

    /// Whether a sandbox's DNS through the egress proxy failed on this
    /// machine since dined started: then new sandboxes are made without
    /// the audit, so `dine new` keeps working, and dined's log says why.
    pub(super) fn net_audit_broken(&self) -> bool {
        AUDIT_BROKEN.lock().unwrap().is_some()
    }

    /// On a gVisor machine with the audit on: the egress proxy listens on
    /// the host end of sandbox `w`'s link, which the firewall redirects
    /// its TCP and DNS to (`gvisor::firewall_rules`). The link is made at
    /// each boot, so this runs at each boot.
    pub(super) async fn gvisor_net_audit(
        &self,
        msb: &crate::sandbox::Backend,
        w: &Workspace,
    ) -> anyhow::Result<()> {
        if !egress::enabled_on_gvisor() || self.msb.kind() != Kind::Gvisor {
            return Ok(());
        }
        let Some(ip) = msb.link_addr(&w.id.sandbox_name()).await else {
            anyhow::bail!("{}: no network link to log its traffic on", w.id);
        };
        if w.net_addr != Some(ip) {
            // Another sandbox that had this link is no longer listed.
            let ids: Vec<dine_proto::WorkspaceId> = self
                .workspaces
                .lock()
                .unwrap()
                .values()
                .filter(|o| o.id != w.id && o.net_addr == Some(ip))
                .map(|o| o.id.clone())
                .collect();
            for id in ids {
                self.update(&id, |o| o.net_addr = None);
            }
            self.update(&w.id, |w| w.net_addr = Some(ip));
        }
        self.net_registry_sync()?;
        egress::process::ensure(&self.data_dir, self.net_material().ok().as_ref())?;
        Ok(())
    }

    /// Where sandbox `w` boots its traffic to, when the audit is on: its
    /// address (given now if it has none), listed for the proxy, and the
    /// proxy running. Called before every boot that sets msb's flags.
    pub(super) fn net_audit(&self, w: &Workspace) -> anyhow::Result<Option<NetAudit>> {
        // A Sprite's traffic leaves from Fly.io, never through this machine.
        if !self.net_audit_on() || !w.place.is_here() {
            // A VM made now has no proxy: its record says so, so no later
            // boot sends its DNS to a proxy it does not have.
            if w.net_addr.is_some() {
                self.update(&w.id, |w| w.net_addr = None);
                self.net_registry_sync()?;
            }
            return Ok(None);
        }
        let addr = self.assign_net_addr(&w.id)?;
        self.net_registry_sync()?;
        egress::process::ensure(&self.data_dir, self.net_material().ok().as_ref())?;
        self.audit_for(&w.id, addr).map(Some)
    }

    /// The egress proxy's CA and tag key: made once, kept sealed.
    pub(super) fn net_material(&self) -> anyhow::Result<egress::mitm::Material> {
        let path = egress::dir(&self.data_dir).join("keys");
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(egress::dir(&self.data_dir))?;
        }
        let bytes = self.sealed.read_or_make(&path, || {
            Ok(serde_json::to_vec(&egress::mitm::Material::make()?)?)
        })?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    /// The roots msb trusts for its own HTTPS to hosts: the host's and the
    /// egress proxy's CA (`netaudit/roots.pem`), or none when the host's
    /// cannot be found, and then the proxy reads no HTTPS.
    fn net_roots(&self) -> Option<std::path::PathBuf> {
        let ca = self.net_material().ok()?.ca_pem().ok()?;
        let host = egress::host_roots()?;
        let path = egress::dir(&self.data_dir).join("roots.pem");
        let text = format!("{host}\n{ca}");
        if std::fs::read_to_string(&path).ok().as_deref() != Some(text.as_str()) {
            crate::fsutil::write_private(&path, text.as_bytes()).ok()?;
        }
        Some(path)
    }

    /// Sandbox `w`'s place at the egress proxy, if it booted with one.
    pub(super) fn net_audit_of(&self, w: &Workspace) -> anyhow::Result<Option<NetAudit>> {
        w.net_addr.map(|a| self.audit_for(&w.id, a)).transpose()
    }

    fn audit_for(&self, id: &dine_proto::WorkspaceId, addr: Ipv4Addr) -> anyhow::Result<NetAudit> {
        let base = egress::msb_base_config();
        Ok(NetAudit {
            addr,
            msb_config: egress::msb_config(&self.data_dir, base.as_deref(), id.as_str(), addr)?,
            roots: self.net_roots(),
        })
    }

    /// Inside a sandbox whose traffic is logged: its resolver, asking
    /// through the egress proxy (`dine-guest dns`). At every boot, since
    /// msb writes the guest's resolv.conf when it boots.
    pub(super) async fn guest_dns(
        &self,
        msb: &crate::sandbox::Backend,
        w: &Workspace,
    ) -> anyhow::Result<()> {
        if w.net_addr.is_none() {
            return Ok(());
        }
        let name = w.id.sandbox_name();
        msb.exec(
            &name,
            crate::sandbox::As::Root,
            &[
                "sh",
                "-c",
                "rm -f /etc/resolv.conf && printf '%s' \"$1\" > /etc/resolv.conf",
                "sh",
                dine_proto::netaudit::GUEST_RESOLV_CONF,
            ],
        )
        .await?;
        msb.exec_detached(
            &name,
            crate::sandbox::As::Root,
            "/",
            &["dine-guest".into(), "dns".into()],
        )
        .await?;
        // A name resolves through it, or nothing in the sandbox would work.
        let mut last = String::new();
        for _ in 0..DNS_CHECKS {
            match msb
                .exec_limited(
                    &name,
                    crate::sandbox::As::Root,
                    &["getent", "hosts", DNS_CHECK_NAME],
                    Some(Duration::from_secs(5)),
                )
                .await
            {
                Ok(_) => return Ok(()),
                Err(e) => last = format!("{e:#}"),
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        let why = format!(
            "{name} could not resolve {DNS_CHECK_NAME} through the egress proxy ({last});              new sandboxes here are made without the network audit until dined restarts"
        );
        tracing::error!("{why}");
        *AUDIT_BROKEN.lock().unwrap() = Some(why.clone());
        anyhow::bail!(why)
    }

    /// The first address no workspace here has.
    /// Sandbox `id`'s address: the one it has, else the first no
    /// workspace here has, chosen and saved under one lock so two sandboxes
    /// made at once never share one.
    fn assign_net_addr(&self, id: &dine_proto::WorkspaceId) -> anyhow::Result<Ipv4Addr> {
        let mut map = self.workspaces.lock().unwrap();
        if let Some(a) = map.get(id).and_then(|w| w.net_addr) {
            return Ok(a);
        }
        let used: std::collections::HashSet<Ipv4Addr> =
            map.values().filter_map(|w| w.net_addr).collect();
        let a = egress::free_addr(&used).ok_or_else(|| anyhow::anyhow!("no address left"))?;
        let w = map
            .get_mut(id)
            .ok_or_else(|| anyhow::anyhow!("no workspace {id}"))?;
        w.net_addr = Some(a);
        self.persist(w, self.saves.number())?;
        drop(map);
        self.changed();
        Ok(a)
    }

    /// The registry as the workspaces say, written when it changed.
    pub(super) fn net_registry_sync(&self) -> anyhow::Result<()> {
        // One writer at a time: boots and the loop sync at once.
        static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _one = ONE.lock().unwrap();
        let listed: Vec<Workspace> = self
            .workspaces
            .lock()
            .unwrap()
            .values()
            .filter(|w| w.net_addr.is_some())
            .cloned()
            .collect();
        // HTTPS is read only where msb trusts the proxy's CA.
        let keys = self.net_roots().and(self.net_material().ok());
        let lan_hosts = self.machine_settings().lan_hosts;
        let mut sandboxes: Vec<Entry> = listed
            .iter()
            .filter_map(|w| {
                let (mitm, creds) = match &keys {
                    Some(k) => self.swapped_tags(w, k),
                    None => (Vec::new(), Vec::new()),
                };
                let (allow, deny) = self.net_names(w, &lan_hosts);
                Some(Entry {
                    sandbox: w.id.to_string(),
                    owner: w.owner().unwrap_or("owner").to_string(),
                    addr: w.net_addr?,
                    mitm,
                    creds,
                    allow,
                    deny,
                    transparent: self.msb.kind() == Kind::Gvisor,
                })
            })
            .collect();
        sandboxes.sort_by_key(|e| e.addr);
        let want = Registry { sandboxes };
        if Registry::load(&self.data_dir).as_ref() != Some(&want) {
            want.save(&self.data_dir)?;
        }
        Ok(())
    }

    /// The names sandbox `w` may reach (with an allowlist: its own and its
    /// credentials' hosts; else any) and may not (its denies, and the LAN
    /// and credential-minting hosts it is not given), as msb's rules have
    /// them (`policy::restore_args`, `sandbox::reach`), for the proxy to
    /// keep to.
    fn net_names(&self, w: &Workspace, lan_hosts: &[String]) -> (Option<Vec<String>>, Vec<String>) {
        let n = &w.policy.network;
        // Unreadable credentials: none of their hosts, so less is reachable, not more.
        let needed = self.credential_hosts(w).unwrap_or_default();
        let allow = n.allowlist.then(|| {
            let mut a = n.allow.clone();
            a.extend(needed.iter().cloned());
            a.sort();
            a.dedup();
            a
        });
        let mut deny = n.deny.clone();
        deny.extend(crate::policy::withheld_hosts(lan_hosts, &needed));
        deny.extend(crate::policy::minting_hosts(&needed));
        deny.sort();
        deny.dedup();
        (allow, deny)
    }

    /// The hosts msb swaps credentials in for in sandbox `w`, and each
    /// swapped credential's name and value tag.
    fn swapped_tags(
        &self,
        w: &Workspace,
        keys: &egress::mitm::Material,
    ) -> (Vec<String>, Vec<egress::CredTag>) {
        let Ok(held) = self.held_credentials(w) else {
            return (Vec::new(), Vec::new());
        };
        let Ok(swapped) = crate::policy::swapped(&w.policy, &held) else {
            return (Vec::new(), Vec::new());
        };
        let Ok(tag_key) = keys.tag_key() else {
            return (Vec::new(), Vec::new());
        };
        let mut hosts: Vec<String> = Vec::new();
        let mut creds: Vec<egress::CredTag> = Vec::new();
        for s in swapped {
            for h in s.hosts {
                if !hosts.contains(&h) {
                    hosts.push(h);
                }
            }
            let tag = egress::mitm::tag(&tag_key, s.value.as_bytes());
            if !creds.iter().any(|c| c.tag == tag) {
                creds.push(egress::CredTag {
                    name: s.credential,
                    tag,
                });
            }
        }
        (hosts, creds)
    }

    /// Keeps the registry current and the proxy running while any sandbox
    /// here has an address at it.
    pub(super) async fn net_audit_loop(self: Arc<Self>) {
        loop {
            let any = self
                .workspaces
                .lock()
                .unwrap()
                .values()
                .any(|w| w.net_addr.is_some());
            if any {
                if let Err(e) = self.net_registry_sync() {
                    tracing::warn!("network audit registry: {e:#}");
                }
                self.net_msb_refusals();
                if let Err(e) =
                    egress::process::ensure(&self.data_dir, self.net_material().ok().as_ref())
                {
                    tracing::error!("the egress proxy does not run: {e:#}");
                }
            }
            tokio::time::sleep(EVERY).await;
        }
    }
}

/// Who reads the log: someone who sees every sandbox, or one person.
#[derive(Debug, Clone)]
enum Viewer {
    All,
    Person(String),
}

impl Daemon {
    /// Answers `NetAudit`: this machine's part, and with `fleet` every
    /// other machine's, each asked for what `p` may see.
    pub(super) async fn net_audit_request(
        &self,
        p: &crate::authz::Principal,
        query: dine_proto::netaudit::NetQuery,
        summary: bool,
        fleet: bool,
    ) -> dine_proto::Response {
        use dine_proto::{Request, Response};
        // A signed-in person sees their own sandboxes' records, whatever
        // their role (`dine_proto::profile::owns`); the owner at a machine
        // and the fleet's devices see every sandbox's.
        let viewer = match p {
            crate::authz::Principal::User { email, .. } => Viewer::Person(email.clone()),
            _ => Viewer::All,
        };
        let mut parts = vec![blocking(|| self.net_audit_part(&query, summary, &viewer))];
        if fleet {
            // The other machines answer only for whoever signed the ask.
            let asked = Request::NetAudit {
                query: query.clone(),
                summary,
                fleet,
            };
            let ask = Request::NetAuditPeer {
                query: query.clone(),
                summary,
                viewer: match &viewer {
                    Viewer::All => None,
                    Viewer::Person(e) => Some(e.clone()),
                },
                proof: self.proof_for(&asked, p),
            };
            let peers = self.other_machines();
            let answers = futures_join_all(peers.iter().map(|m| self.ask_peer_ok(m, &ask))).await;
            for (m, a) in peers.iter().zip(answers) {
                match a {
                    Ok(Response::NetAudit { parts: theirs }) => parts.extend(theirs),
                    Ok(other) => {
                        parts.push(failed_part(&m.name, format!("unexpected answer {other:?}")))
                    }
                    Err(e) => parts.push(failed_part(&m.name, format!("{e:#}"))),
                }
            }
        }
        Response::NetAudit { parts }
    }

    /// `NetAuditPeer`: what another machine (`p`) asks for a viewer. The
    /// control plane is taken at its word; any other machine only with the
    /// signature of whoever asked it (`proof`): a device of the fleet sees
    /// every sandbox's records, a person (signed for by a sign-in gateway)
    /// their own. So a compromised worker reads no other machine's log.
    pub(super) fn net_audit_peer(
        &self,
        query: &dine_proto::netaudit::NetQuery,
        summary: bool,
        viewer: Option<String>,
        proof: Option<&dine_proto::control::GrantProof>,
        p: &crate::authz::Principal,
    ) -> dine_proto::Response {
        let viewer = match self.peer_viewer(viewer, query, proof, p) {
            Ok(v) => v,
            Err(message) => return dine_proto::Response::Error { message },
        };
        dine_proto::Response::NetAudit {
            parts: vec![blocking(|| self.net_audit_part(query, summary, &viewer))],
        }
    }

    fn peer_viewer(
        &self,
        viewer: Option<String>,
        query: &dine_proto::netaudit::NetQuery,
        proof: Option<&dine_proto::control::GrantProof>,
        p: &crate::authz::Principal,
    ) -> Result<Viewer, String> {
        let crate::authz::Principal::Machine(asker) = p else {
            return Err("not allowed".into());
        };
        let from_cp = self
            .fleet
            .lock()
            .unwrap()
            .control_plane()
            .is_some_and(|cp| cp == *asker);
        if from_cp {
            return Ok(match viewer {
                None => Viewer::All,
                Some(e) => Viewer::Person(e),
            });
        }
        let Some(dine_proto::control::GrantProof::Signed { signature, request }) = proof else {
            return Err(
                "another machine's network audit log is read only with the asker's signature"
                    .into(),
            );
        };
        let v = crate::grants::verify(signature, request, &asker.to_string(), super::now_ms())?;
        if !self.is_client(&v.key) {
            return Err("signed by a key that is no device of the fleet".into());
        }
        let dine_proto::Request::NetAudit {
            query: q,
            fleet: true,
            ..
        } = &v.request
        else {
            return Err("the signature is for another request".into());
        };
        if q != query {
            return Err("the signature is for another query".into());
        }
        match self.signed_principal(&v.key, v.as_user.as_deref())? {
            crate::authz::Principal::User { email, .. } => Ok(Viewer::Person(email)),
            _ => Ok(Viewer::All),
        }
    }

    fn net_audit_part(
        &self,
        query: &dine_proto::netaudit::NetQuery,
        summary: bool,
        viewer: &Viewer,
    ) -> dine_proto::netaudit::Part {
        use dine_proto::netaudit::{Event, Part};
        let dir = self.data_dir.join(crate::netlog::DIR);
        let users = self.profile().users;
        let sees = |r: &dine_proto::netaudit::Record| match viewer {
            Viewer::All => true,
            Viewer::Person(email) => {
                !r.is_meta() && dine_proto::profile::owns(&users, email, owner_of(r))
            }
        };
        let mut part = Part {
            machine: super::machine_name(),
            ..Part::default()
        };
        if summary {
            // Summaries count every record in range, not only the newest.
            let mut sum = dine_proto::netaudit::Summarizer::default();
            crate::netlog::for_each(&dir, query.since_ms, query.until_ms, |r| {
                if let Event::Loss { dropped } = r.ev {
                    part.lost += dropped;
                }
                if query.matches(&r) && sees(&r) {
                    sum.add(&r);
                }
            });
            part.rows = sum.rows();
        } else {
            let found = crate::netlog::read(&dir, query, sees);
            part.records = found.records;
            part.more = found.more;
            part.lost = found.lost;
        }
        part
    }

    pub(super) fn net_verify(&self) -> dine_proto::Response {
        dine_proto::Response::NetVerified {
            report: blocking(|| {
                let key = self.net_material().ok().and_then(|m| m.log_key().ok());
                crate::netlog::verify(&self.data_dir.join(crate::netlog::DIR), key.as_ref())
            }),
        }
    }
}

/// Runs `f`, which reads files, off the runtime's async workers when the
/// runtime has others to give them to.
fn blocking<T>(f: impl FnOnce() -> T) -> T {
    match tokio::runtime::Handle::try_current().map(|h| h.runtime_flavor()) {
        Ok(tokio::runtime::RuntimeFlavor::MultiThread) => tokio::task::block_in_place(f),
        _ => f(),
    }
}

/// The person a record belongs to: `None` for the fleet owner's.
fn owner_of(r: &dine_proto::netaudit::Record) -> Option<&str> {
    match r.owner.as_str() {
        "" | "owner" => None,
        e => Some(e),
    }
}

fn failed_part(machine: &str, error: String) -> dine_proto::netaudit::Part {
    dine_proto::netaudit::Part {
        machine: machine.to_string(),
        error: Some(error),
        ..Default::default()
    }
}

/// Awaits every future at once.
async fn futures_join_all<F: std::future::Future>(fs: impl Iterator<Item = F>) -> Vec<F::Output> {
    let handles: Vec<_> = fs.collect();
    let mut out = Vec::with_capacity(handles.len());
    // Few machines: polled together through a join set of boxed futures.
    let mut pinned: Vec<std::pin::Pin<Box<F>>> = handles.into_iter().map(Box::pin).collect();
    let mut done: Vec<Option<F::Output>> = (0..pinned.len()).map(|_| None).collect();
    std::future::poll_fn(|cx| {
        let mut all = true;
        for (i, f) in pinned.iter_mut().enumerate() {
            if done[i].is_none() {
                match f.as_mut().poll(cx) {
                    std::task::Poll::Ready(v) => done[i] = Some(v),
                    std::task::Poll::Pending => all = false,
                }
            }
        }
        if all {
            std::task::Poll::Ready(())
        } else {
            std::task::Poll::Pending
        }
    })
    .await;
    out.extend(done.into_iter().map(|d| d.expect("every future finished")));
    out
}

/// A call one of dined's own proxies made for sandbox `ws` (a cluster,
/// a cloud account, a database), in the network audit log as well.
pub(super) fn log_service(ws: &dine_proto::WorkspaceId, owner: &str, e: &dine_proto::audit::Entry) {
    if let Some(w) = crate::netlog::dined() {
        w.log(service_record(ws, owner, e));
    }
}

pub(super) fn service_record(
    ws: &dine_proto::WorkspaceId,
    owner: &str,
    e: &dine_proto::audit::Entry,
) -> dine_proto::netaudit::Record {
    use dine_proto::netaudit::{Event, Record, redact_path};
    let path = redact_path(&e.path);
    let ev = match &e.refused {
        Some(why) => Event::Blocked {
            host: Some(e.service.clone()),
            dst_ip: None,
            dst_port: None,
            method: Some(e.action.clone()),
            path: Some(path),
            credential: Some(e.credential.clone()),
            reason: why.clone(),
            by: e.service.clone(),
        },
        None => Event::Http {
            conn: 0,
            host: e.service.clone(),
            dst_ip: String::new(),
            dst_port: 0,
            method: e.action.clone(),
            path,
            status: e.status,
            up: 0,
            down: 0,
            dur_ms: 0,
            credential: Some(e.credential.clone()),
            via: e.service.clone(),
        },
    };
    Record {
        at_ms: e.at * 1000,
        sandbox: ws.to_string(),
        owner: owner.to_string(),
        ev,
    }
}

/// An SSH login dined made for sandbox `ws` with one of its keys: the
/// connection, and each signature the key was refused for.
pub(super) fn log_ssh(
    ws: &dine_proto::WorkspaceId,
    owner: &str,
    host: &str,
    port: u16,
    key: &str,
    dur_ms: u64,
    uses: &[crate::ssh_agent::Use],
) {
    use dine_proto::netaudit::{Event, Record};
    let Some(w) = crate::netlog::dined() else {
        return;
    };
    let rec = |ev| Record {
        at_ms: crate::netlog::now_ms(),
        sandbox: ws.to_string(),
        owner: owner.to_string(),
        ev,
    };
    w.log(rec(Event::Http {
        conn: 0,
        host: host.to_string(),
        dst_ip: String::new(),
        dst_port: port,
        method: "SSH".into(),
        path: String::new(),
        status: None,
        up: 0,
        down: 0,
        dur_ms,
        credential: Some(key.to_string()),
        via: "ssh".into(),
    }));
    for u in uses {
        if let Some(why) = &u.refused {
            w.log(rec(Event::Blocked {
                host: u.host.clone().or_else(|| Some(host.to_string())),
                dst_ip: None,
                dst_port: u.port,
                method: Some("SSH".into()),
                path: None,
                credential: Some(u.credential.clone()),
                reason: why.clone(),
                by: "ssh".into(),
            }));
        }
    }
}

/// A call through one of dined's HTTPS proxies: the API guard (Azure,
/// Graph, Cloudflare) or a Chrome profile's cookie proxy.
pub(super) fn log_call(
    ws: &dine_proto::WorkspaceId,
    owner: &str,
    c: crate::api_guard::Call,
    via: &str,
) {
    use dine_proto::netaudit::{Event, Record};
    let Some(w) = crate::netlog::dined() else {
        return;
    };
    let ev = match c.refused {
        Some(reason) => Event::Blocked {
            host: Some(c.host),
            dst_ip: None,
            dst_port: Some(443),
            method: Some(c.method),
            path: Some(c.path),
            credential: c.credential,
            reason,
            by: via.into(),
        },
        None => Event::Http {
            conn: 0,
            host: c.host,
            dst_ip: String::new(),
            dst_port: 443,
            method: c.method,
            path: c.path,
            status: Some(c.status),
            up: 0,
            down: 0,
            dur_ms: c.dur_ms,
            credential: c.credential,
            via: via.into(),
        },
    };
    w.log(Record {
        at_ms: crate::netlog::now_ms(),
        sandbox: ws.to_string(),
        owner: owner.to_string(),
        ev,
    });
}

#[cfg(test)]
mod tests {
    use dine_proto::audit::Entry;
    use dine_proto::netaudit::Event;

    #[test]
    fn a_service_call_keeps_no_query_value_and_a_refusal_its_reason() {
        let ws: dine_proto::WorkspaceId = "abcd1234".parse().unwrap();
        let e = Entry {
            at: 10,
            service: "aws".into(),
            credential: "prod".into(),
            action: "s3:GetObject".into(),
            resource: "bucket".into(),
            path: "/b/k?X-Amz-Signature=deadbeef".into(),
            status: Some(200),
            refused: None,
        };
        let r = super::service_record(&ws, "alice@example.com", &e);
        assert_eq!((r.at_ms, r.owner.as_str()), (10_000, "alice@example.com"));
        let Event::Http {
            path,
            credential,
            via,
            ..
        } = &r.ev
        else {
            panic!()
        };
        assert_eq!(path, "/b/k?X-Amz-Signature=…");
        assert_eq!((credential.as_deref(), via.as_str()), (Some("prod"), "aws"));
        let refused = Entry {
            refused: Some("mints a credential".into()),
            ..e
        };
        let r = super::service_record(&ws, "owner", &refused);
        assert!(
            matches!(&r.ev, Event::Blocked { reason, by, .. } if reason == "mints a credential" && by == "aws")
        );
    }
}

/// What msb refused, from a line of a sandbox's `runtime.log`: msb writes
/// a warning for each request carrying a credential placeholder where it
/// is not swapped (its secret policy). The placeholder and the variable
/// are left out; the path keeps no query value.
pub(super) fn msb_refusal(line: &str) -> Option<dine_proto::netaudit::Event> {
    const VIOLATION: &str = "secret violation: ";
    let at = line.find(VIOLATION)?;
    if !line[..at].contains("WARN") && !line[..at].contains("ERROR") {
        return None;
    }
    let rest = &line[at + VIOLATION.len()..];
    let field = |k: &str| {
        rest.split_whitespace()
            .find_map(|w| w.strip_prefix(&format!("{k}=")))
            .map(|v| v.trim_matches('"').to_string())
            .filter(|v| !v.is_empty())
    };
    let host = field("host").or_else(|| field("sni"));
    let (ip, port) = field("guest_dst")
        .and_then(|d| d.parse::<std::net::SocketAddr>().ok())
        .map(|a| (Some(a.ip().to_string()), Some(a.port())))
        .unwrap_or((None, None));
    Some(dine_proto::netaudit::Event::Blocked {
        host,
        dst_ip: ip,
        dst_port: port,
        method: field("method"),
        path: field("path").map(|p| dine_proto::netaudit::redact_path(&p)),
        credential: None,
        reason: "a credential placeholder sent where it is not swapped in (msb's secret policy)"
            .into(),
        by: "msb".into(),
    })
}

impl Daemon {
    /// Reads what each logged sandbox's msb wrote since last time and
    /// writes its refusals to the network audit log. Where each file was
    /// read to is kept, so a restart reads nothing twice.
    pub(super) fn net_msb_refusals(&self) {
        use std::io::{BufRead, Seek};
        let Some(log) = crate::netlog::dined() else {
            return;
        };
        let at_path = egress::dir(&self.data_dir).join("msb-read.json");
        let mut at: std::collections::BTreeMap<String, u64> = std::fs::read(&at_path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let before = at.clone();
        let listed: Vec<Workspace> = self
            .workspaces
            .lock()
            .unwrap()
            .values()
            .filter(|w| w.net_addr.is_some())
            .cloned()
            .collect();
        for w in &listed {
            let file = self
                .msb
                .sandbox_dir(&w.id.sandbox_name())
                .join("logs/runtime.log");
            let Ok(mut f) = std::fs::File::open(&file) else {
                continue;
            };
            let len = f.metadata().map(|m| m.len()).unwrap_or(0);
            let from = at.get(w.id.as_str()).copied().unwrap_or(0);
            // Smaller than where it was read to: msb started it again.
            let from = if from > len { 0 } else { from };
            if f.seek(std::io::SeekFrom::Start(from)).is_err() {
                continue;
            }
            let mut read = from;
            let mut r = std::io::BufReader::new(f);
            let mut line = String::new();
            while let Ok(n) = r.read_line(&mut line) {
                if n == 0 || !line.ends_with('\n') {
                    break;
                }
                read += n as u64;
                if let Some(ev) = msb_refusal(&line) {
                    log.log(dine_proto::netaudit::Record {
                        at_ms: crate::netlog::now_ms(),
                        sandbox: w.id.to_string(),
                        owner: w.owner().unwrap_or("owner").to_string(),
                        ev,
                    });
                }
                line.clear();
            }
            at.insert(w.id.to_string(), read);
        }
        at.retain(|k, _| listed.iter().any(|w| w.id.as_str() == k));
        if at != before {
            let _ =
                crate::fsutil::write_private(&at_path, &serde_json::to_vec(&at).expect("plain"));
        }
    }
}

#[cfg(test)]
mod msb_tests {
    use dine_proto::netaudit::Event;

    #[test]
    fn a_secret_violation_line_becomes_a_refusal_without_the_placeholder() {
        let line = "2026-11-29T20:00:00.123456Z  WARN microsandbox_network::secrets::handler: secret violation: placeholder detected where substitution or passthrough is not permitted action=block secret_env_var=DINE_SECRET_00ff placeholder=$MSB_DINE_SECRET_00ff protocol=https sni=evil.example host=evil.example method=POST path=/up?k=$MSB_DINE_SECRET_00ff location=header match_form=raw guest_dst=192.0.2.9:443 http2_stream_id=0\n";
        let Some(Event::Blocked {
            host,
            method,
            path,
            dst_ip,
            dst_port,
            by,
            credential,
            ..
        }) = super::msb_refusal(line)
        else {
            panic!("not read")
        };
        assert_eq!(host.as_deref(), Some("evil.example"));
        assert_eq!(method.as_deref(), Some("POST"));
        assert_eq!(path.as_deref(), Some("/up?k=…"));
        assert_eq!(
            (dst_ip.as_deref(), dst_port),
            (Some("192.0.2.9"), Some(443))
        );
        assert_eq!((by.as_str(), credential), ("msb", None));
        assert!(super::msb_refusal("2026 INFO x: booted\n").is_none());
        assert!(super::msb_refusal("DEBUG secret violation: in a debug line\n").is_none());
    }
}
