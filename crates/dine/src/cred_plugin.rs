//! The host for credential plug-ins: programs the machine's owner installs
//! to log in to a service for a sandbox, for protocols where swapping a
//! header does not work. `dine_proto::cred_plugin` is the contract;
//! docs/credential-plugins.md the guide.
//!
//! - `Store` keeps installed plug-ins under dine's data directory: a copy
//!   of the owner's folder, pinned by a digest checked before every start.
//! - `Host` serves one sandbox: one process per granted credential, started
//!   confined (`crate::confine`) with only its socket to dined on fd 3. It
//!   gets the real values in its `Start` message and each sandbox
//!   connection as a socket of its own; dined carries the bytes between
//!   that socket and the sandbox's pipe, counts them, and cuts a session
//!   whose bytes toward the sandbox hold a secret.
//! - The plug-in makes no connection itself: it asks dined (`Dial`), which
//!   connects only to the manifest's upstreams, only while a session of
//!   the plug-in is open, and never to a link-local, multicast or
//!   unspecified address, nor to loopback unless the upstream names it.
//! - Revoking the grant, a changed credential or plug-in, and removing the
//!   plug-in kill the process and its sessions at once. Each session ends
//!   with one `Session` record: never a value.

use dine_proto::cred_plugin::{
    CAP_DIAL, FromPlugin, MANIFEST_FILE, MAX_MESSAGE, MAX_REASON, Manifest, SOCKET_FD, ToPlugin,
    WIRE_VERSION,
};
use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

// Plug-ins run only on Linux (crate::confine refuses them elsewhere before any socket is made), but
// the daemon is built for macOS too, whose sockets lack these flags.
#[cfg(target_os = "linux")]
const SOCK_CLOEXEC: rustix::net::SocketFlags = rustix::net::SocketFlags::CLOEXEC;
#[cfg(not(target_os = "linux"))]
const SOCK_CLOEXEC: rustix::net::SocketFlags = rustix::net::SocketFlags::empty();
#[cfg(target_os = "linux")]
const SEND_NOSIGNAL: rustix::net::SendFlags = rustix::net::SendFlags::NOSIGNAL;
#[cfg(not(target_os = "linux"))]
const SEND_NOSIGNAL: rustix::net::SendFlags = rustix::net::SendFlags::empty();
#[cfg(target_os = "linux")]
const RECV_CMSG_CLOEXEC: rustix::net::RecvFlags = rustix::net::RecvFlags::CMSG_CLOEXEC;
#[cfg(not(target_os = "linux"))]
const RECV_CMSG_CLOEXEC: rustix::net::RecvFlags = rustix::net::RecvFlags::empty();

/// The most files a plug-in's folder holds.
const MAX_FILES: usize = 2000;
/// The most bytes a plug-in's folder holds.
const MAX_BYTES: u64 = 256 << 20;
/// How long a plug-in has to start and answer the handshake.
const START: Duration = Duration::from_secs(15);
/// How long an upstream connection may take.
const CONNECT: Duration = Duration::from_secs(10);
/// The most upstream connections one session may ask for.
const MAX_DIALS: u32 = 8;
/// A secret shorter than this is not looked for in what goes to the
/// sandbox: it would match ordinary bytes.
const MIN_SCANNED: usize = 8;
/// How long bytes that may begin a secret wait for the rest.
const HOLD: Duration = Duration::from_millis(100);
/// A plug-in that exited is started again for the next connection, but
/// at most this often.
pub const RESTART_AFTER: Duration = Duration::from_secs(2);
/// The most sessions one plug-in process serves at once.
pub const MAX_SESSIONS: usize = 64;
/// The most lines of a plug-in's output dined logs.
const MAX_LOG_LINES: usize = 1000;

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// The placeholder sandbox `sandbox` logs in with for credential
/// `credential`: derived from a key only dined holds, the same across
/// restarts, different for every sandbox and credential. It opens
/// nothing but that sandbox's own plug-in.
pub fn placeholder(key: &[u8], sandbox: &str, credential: &str) -> String {
    let mut m = <Hmac<Sha256> as KeyInit>::new_from_slice(key).expect("any key length");
    m.update(b"dine-cred-plugin-placeholder\0");
    m.update(sandbox.as_bytes());
    m.update(b"\0");
    m.update(credential.as_bytes());
    let out = m.finalize().into_bytes();
    let hex: String = out[..20].iter().map(|b| format!("{b:02x}")).collect();
    format!("dine-plugin-{hex}")
}

/// What the owner may change when installing.
#[derive(Debug, Clone, Default)]
pub struct Install {
    pub name: Option<String>,
    pub port: Option<u16>,
    pub upstreams: Option<Vec<String>>,
    /// A program to put in the folder at the manifest's `exec`.
    pub exec: Option<PathBuf>,
}

/// An installed plug-in, as checked now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    pub manifest: Manifest,
    pub dir: PathBuf,
    /// SHA-256 of everything in `dir`, as installed.
    pub digest: String,
}

/// Where installed plug-ins are kept: `<dir>/<name>/` and its digest in
/// `<dir>/<name>.sha256`.
pub struct Store {
    dir: PathBuf,
}

impl Store {
    pub fn new(dir: PathBuf) -> Store {
        Store { dir }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Copies plug-in folder `src` in, with `o`'s changes to its manifest,
    /// replacing one of the same name. Its files are written where no
    /// process started meanwhile gets them (`confine::private_files`), so
    /// it can start at once.
    pub fn install(&self, src: &Path, o: &Install) -> Result<Installed, String> {
        crate::confine::private_files(|| self.copy_in(src, o))
            .map_err(|e| format!("no file table of its own to install with: {e}"))?
    }

    fn copy_in(&self, src: &Path, o: &Install) -> Result<Installed, String> {
        let raw = std::fs::read(src.join(MANIFEST_FILE))
            .map_err(|e| format!("{}: {e}", src.join(MANIFEST_FILE).display()))?;
        let mut m = Manifest::parse(&raw)?;
        if let Some(n) = &o.name {
            m.name = n.clone();
        }
        if let Some(p) = o.port {
            m.port = p;
        }
        if let Some(u) = &o.upstreams {
            m.upstreams = u.clone();
        }
        m.check()?;
        let files = walk(src)?;
        if let Some(other) = self
            .list()
            .into_iter()
            .flatten()
            .find(|i| i.manifest.port == m.port && i.manifest.name != m.name)
        {
            return Err(format!(
                "port {} is plug-in {}'s: install this one with another --port",
                m.port, other.manifest.name
            ));
        }
        std::fs::create_dir_all(&self.dir).map_err(|e| format!("{}: {e}", self.dir.display()))?;
        set_mode(&self.dir, 0o700)?;
        let tmp = self
            .dir
            .join(format!(".new-{}-{}", m.name, std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let copied = (|| {
            std::fs::create_dir(&tmp).map_err(|e| e.to_string())?;
            set_mode(&tmp, 0o700)?;
            for (rel, is_dir) in &files {
                let to = tmp.join(rel);
                match is_dir {
                    true => {
                        std::fs::create_dir(&to).map_err(|e| format!("{}: {e}", rel.display()))?
                    }
                    false => copy_file(&src.join(rel), &to)?,
                }
            }
            if let Some(exec) = &o.exec {
                let to = tmp.join(&m.exec);
                if let Some(d) = to.parent() {
                    std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
                }
                let _ = std::fs::remove_file(&to);
                copy_file(exec, &to)?;
            }
            let exec = tmp.join(&m.exec);
            let runnable = std::fs::symlink_metadata(&exec).is_ok_and(|x| {
                use std::os::unix::fs::PermissionsExt;
                x.is_file() && x.permissions().mode() & 0o100 != 0
            });
            if !runnable {
                return Err(format!(
                    "the plug-in's program {} is not in its folder, or not executable",
                    m.exec
                ));
            }
            let json = serde_json::to_vec_pretty(&m).map_err(|e| e.to_string())?;
            std::fs::write(tmp.join(MANIFEST_FILE), json).map_err(|e| e.to_string())?;
            digest(&tmp)
        })();
        let digest = match copied {
            Ok(d) => d,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&tmp);
                return Err(e);
            }
        };
        let to = self.dir.join(&m.name);
        let _ = std::fs::remove_file(self.digest_file(&m.name));
        if to.exists() {
            std::fs::remove_dir_all(&to).map_err(|e| format!("{}: {e}", to.display()))?;
        }
        std::fs::rename(&tmp, &to).map_err(|e| format!("{}: {e}", to.display()))?;
        std::fs::write(self.digest_file(&m.name), &digest).map_err(|e| e.to_string())?;
        set_mode(&self.digest_file(&m.name), 0o600)?;
        Ok(Installed {
            manifest: m,
            dir: to,
            digest,
        })
    }

    fn digest_file(&self, name: &str) -> PathBuf {
        self.dir.join(format!("{name}.sha256"))
    }

    /// Plug-in `name`, checked to be as it was installed.
    pub fn get(&self, name: &str) -> Result<Installed, String> {
        dine_proto::cred_plugin::check_name(name)?;
        let dir = self.dir.join(name);
        let pinned = std::fs::read_to_string(self.digest_file(name))
            .map_err(|_| format!("plug-in {name} is not installed on this machine"))?;
        let now = digest(&dir).map_err(|e| format!("plug-in {name}: {e}"))?;
        if now != pinned.trim() {
            return Err(format!(
                "plug-in {name} changed since it was installed: install it again (dine cred-plugin install)"
            ));
        }
        let m = std::fs::read(dir.join(MANIFEST_FILE))
            .map_err(|e| e.to_string())
            .and_then(|b| Manifest::parse(&b))
            .map_err(|e| format!("plug-in {name}: {e}"))?;
        if m.name != name {
            return Err(format!("plug-in {name}'s manifest names {}", m.name));
        }
        Ok(Installed {
            manifest: m,
            dir,
            digest: now,
        })
    }

    /// Every installed plug-in, each as `get` finds it.
    pub fn list(&self) -> Vec<Result<Installed, String>> {
        let mut names: Vec<String> = std::fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                e.file_name()
                    .to_str()?
                    .strip_suffix(".sha256")
                    .map(str::to_owned)
            })
            .collect();
        names.sort();
        names.iter().map(|n| self.get(n)).collect()
    }

    pub fn remove(&self, name: &str) -> Result<(), String> {
        dine_proto::cred_plugin::check_name(name)?;
        let dir = self.dir.join(name);
        let pinned = self.digest_file(name);
        if !pinned.exists() && !dir.exists() {
            return Err(format!("no plug-in named {name} is installed here"));
        }
        let _ = std::fs::remove_file(&pinned);
        if dir.exists() {
            std::fs::remove_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        Ok(())
    }
}

fn set_mode(p: &Path, mode: u32) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode))
        .map_err(|e| format!("{}: {e}", p.display()))
}

/// Copies one plain file: its bytes, and whether it runs (nothing else of
/// its mode: no setuid, nothing writable by others).
/// It never follows a link: the file opened is the one checked and copied,
/// even if the source folder changes meanwhile.
fn copy_file(from: &Path, to: &Path) -> Result<(), String> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let not_plain = || format!("{} is not a plain file", from.display());
    let mut src = std::fs::File::options()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(from)
        .map_err(|_| not_plain())?;
    let meta = src
        .metadata()
        .map_err(|e| format!("{}: {e}", from.display()))?;
    if !meta.is_file() {
        return Err(not_plain());
    }
    let mut dst = std::fs::File::options()
        .write(true)
        .create_new(true)
        .open(to)
        .map_err(|e| format!("{}: {e}", to.display()))?;
    std::io::copy(&mut src, &mut dst).map_err(|e| format!("{}: {e}", from.display()))?;
    let mode = match meta.permissions().mode() & 0o100 {
        0 => 0o600,
        _ => 0o700,
    };
    std::fs::set_permissions(to, std::fs::Permissions::from_mode(mode))
        .map_err(|e| format!("{}: {e}", to.display()))
}

/// Everything under `root`, relative and sorted, folders before what they
/// hold; a link or anything but files and folders is refused.
fn walk(root: &Path) -> Result<Vec<(PathBuf, bool)>, String> {
    let mut out = Vec::new();
    let mut bytes = 0u64;
    let mut stack = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        let mut entries: Vec<_> = std::fs::read_dir(root.join(&rel))
            .map_err(|e| format!("{}: {e}", root.join(&rel).display()))?
            .collect::<Result<_, _>>()
            .map_err(|e| e.to_string())?;
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let r = rel.join(e.file_name());
            let t = e.file_type().map_err(|e| e.to_string())?;
            if t.is_symlink() {
                return Err(format!(
                    "{} is a link: a plug-in's folder holds only files and folders",
                    r.display()
                ));
            } else if t.is_dir() {
                out.push((r.clone(), true));
                stack.push(r);
            } else if t.is_file() {
                bytes += e.metadata().map_err(|e| e.to_string())?.len();
                out.push((r, false));
            } else {
                return Err(format!("{} is not a file or a folder", r.display()));
            }
            if out.len() > MAX_FILES || bytes > MAX_BYTES {
                return Err(format!(
                    "a plug-in's folder holds at most {MAX_FILES} files and {} MiB",
                    MAX_BYTES >> 20
                ));
            }
        }
    }
    out.sort();
    Ok(out)
}

/// SHA-256 of everything in `dir`: each path, whether it runs, and its bytes.
fn digest(dir: &Path) -> Result<String, String> {
    use std::os::unix::fs::PermissionsExt;
    let mut h = Sha256::new();
    for (rel, is_dir) in walk(dir)? {
        let name = rel.to_string_lossy();
        match is_dir {
            true => h.update(format!("d\0{name}\0").as_bytes()),
            false => {
                let p = dir.join(&rel);
                let mode = std::fs::metadata(&p)
                    .map_err(|e| e.to_string())?
                    .permissions()
                    .mode();
                let bytes = std::fs::read(&p).map_err(|e| format!("{}: {e}", p.display()))?;
                h.update(format!("f\0{name}\0{}\0{}\0", mode & 0o100, bytes.len()).as_bytes());
                h.update(&bytes);
            }
        }
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// One credential granted to one sandbox, as its plug-in serves it.
#[derive(Clone, PartialEq, Eq)]
pub struct Grant {
    pub credential: String,
    pub sandbox: String,
    pub placeholder: String,
    /// The installed plug-in, or why there is none here.
    pub plugin: Result<Installed, String>,
    pub fields: BTreeMap<String, String>,
    pub secrets: BTreeMap<String, String>,
}

impl std::fmt::Debug for Grant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Grant")
            .field("credential", &self.credential)
            .field("sandbox", &self.sandbox)
            .field("plugin", &self.plugin.as_ref().map(|i| &i.manifest.name))
            .field("fields", &self.fields)
            .finish_non_exhaustive()
    }
}

impl Grant {
    pub fn port(&self) -> Option<u16> {
        self.plugin.as_ref().ok().map(|i| i.manifest.port)
    }

    fn plugin_name(&self) -> String {
        self.plugin
            .as_ref()
            .map(|i| i.manifest.name.clone())
            .unwrap_or_default()
    }
}

/// The grants a sandbox's plug-ins serve: those whose plug-in is installed
/// here, and of two on one port the first. The sandbox's variables name
/// these only.
pub fn served(grants: &[Grant]) -> Vec<&Grant> {
    let mut out: Vec<&Grant> = Vec::new();
    for g in grants {
        if let Some(p) = g.port()
            && !out.iter().any(|o| o.port() == Some(p))
        {
            out.push(g);
        }
    }
    out
}

/// What one sandbox connection did, recorded when it ends. Never a value.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Session {
    pub credential: String,
    pub plugin: String,
    pub protocol: String,
    pub started_ms: u64,
    pub ended_ms: u64,
    pub bytes_from_client: u64,
    pub bytes_to_client: u64,
    /// Each upstream connection the plug-in asked for: `host:port`, or
    /// `refused host:port: why`.
    pub upstreams: Vec<String>,
    /// How it ended, in plain words.
    pub end: String,
}

type Log = Box<dyn Fn(Session) + Send + Sync>;

/// One sandbox's plug-ins: a process per granted credential.
pub struct Host {
    slots: Mutex<Vec<Arc<Instance>>>,
    log: Arc<Log>,
}

impl Host {
    pub fn new(log: Log) -> Host {
        Host {
            slots: Mutex::default(),
            log: Arc::new(log),
        }
    }

    /// Serves `grants` from now on: a grant no longer held, or changed,
    /// has its process killed with its sessions; a new one is started. Of
    /// two grants on one port only the first is served.
    pub fn set(&self, grants: Vec<Grant>) {
        let mut slots = self.slots.lock().unwrap();
        let old: Vec<Arc<Instance>> = std::mem::take(&mut *slots);
        let mut kept: Vec<Arc<Instance>> = Vec::new();
        for i in old {
            match grants.contains(&i.grant) {
                true => kept.push(i),
                false => i.kill("revoked: the credential was taken from the sandbox or changed"),
            }
        }
        let served = served(&grants);
        for g in &grants {
            if !served.iter().any(|s| std::ptr::eq(*s, g)) {
                tracing::warn!(
                    "sandbox {}: credential {} is not served: {}",
                    g.sandbox,
                    g.credential,
                    match &g.plugin {
                        Ok(i) => format!(
                            "another credential of plug-in {} has its port",
                            i.manifest.name
                        ),
                        Err(e) => e.clone(),
                    }
                );
            }
        }
        for g in served {
            if let Some(i) = kept.iter().position(|i| i.grant == *g) {
                slots.push(kept.swap_remove(i));
                continue;
            }
            slots.push(Instance::start(g.clone(), self.log.clone()));
        }
    }

    /// The guest ports its plug-ins serve on.
    pub fn ports(&self) -> Vec<u16> {
        self.slots
            .lock()
            .unwrap()
            .iter()
            .filter_map(|i| i.grant.port())
            .collect()
    }

    /// Hands one sandbox connection on `port` to its plug-in.
    pub async fn serve<IO>(&self, port: u16, io: IO)
    where
        IO: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let i = {
            let mut slots = self.slots.lock().unwrap();
            let Some(slot) = slots.iter_mut().find(|i| i.grant.port() == Some(port)) else {
                return;
            };
            if slot.restartable() {
                *slot = Instance::start(slot.grant.clone(), self.log.clone());
            }
            slot.clone()
        };
        i.serve(io).await;
    }

    /// Kills plug-in `name`'s processes: it was removed.
    pub fn stop_plugin(&self, name: &str) {
        self.slots.lock().unwrap().retain(|i| {
            let mine = i.grant.plugin_name() == name;
            if mine {
                i.kill("the plug-in was removed from this machine");
            }
            !mine
        });
    }

    /// The process serving `credential`, while it runs.
    pub fn pid(&self, credential: &str) -> Option<u32> {
        self.slots
            .lock()
            .unwrap()
            .iter()
            .find(|i| i.grant.credential == credential)
            .and_then(|i| i.pid())
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        for i in self.slots.lock().unwrap().iter() {
            i.kill("the sandbox's services stopped");
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum State {
    Starting,
    Ready,
    Dead(String),
}

/// What dined knows of one open session.
#[derive(Default)]
struct Conn {
    dials: u32,
    end: Option<String>,
    /// Each connection asked for, as `Session::upstreams` keeps it.
    upstreams: Vec<String>,
}

/// One plug-in process, serving one credential for one sandbox.
struct Instance {
    grant: Grant,
    log: Arc<Log>,
    state: tokio::sync::watch::Sender<State>,
    ctl: Mutex<Option<Arc<Ctl>>>,
    child: Mutex<Option<tokio::process::Child>>,
    pid: Mutex<Option<u32>>,
    conns: Mutex<HashMap<u64, Conn>>,
    next: AtomicU64,
    /// Every secret value long enough to look for.
    secrets: Vec<Vec<u8>>,
    tasks: Mutex<Vec<tokio::task::AbortHandle>>,
    started: std::time::Instant,
    /// The last bytes it sent toward the sandbox, in any session: a secret
    /// split across a pause or two sessions is found with them.
    sent: Mutex<Vec<u8>>,
}

impl Instance {
    /// Whether it ended on its own, long enough ago to start it again: not
    /// when dined cut it off for what it did.
    fn restartable(&self) -> bool {
        match &*self.state.borrow() {
            State::Dead(why) => {
                self.started.elapsed() >= RESTART_AFTER
                    && !why.starts_with("cut off")
                    && !why.contains("broke the protocol")
            }
            _ => false,
        }
    }

    fn start(grant: Grant, log: Arc<Log>) -> Arc<Instance> {
        let secrets = grant
            .secrets
            .values()
            .map(|v| v.as_bytes().to_vec())
            .filter(|v| v.len() >= MIN_SCANNED)
            .collect();
        let i = Arc::new(Instance {
            grant,
            log,
            state: tokio::sync::watch::channel(State::Starting).0,
            ctl: Mutex::default(),
            child: Mutex::default(),
            pid: Mutex::default(),
            conns: Mutex::default(),
            next: AtomicU64::new(1),
            secrets,
            tasks: Mutex::default(),
            started: std::time::Instant::now(),
            sent: Mutex::default(),
        });
        let task = tokio::spawn({
            let i = i.clone();
            async move {
                if let Err(e) = i.clone().run().await {
                    i.kill(&format!("the plug-in could not start: {e}"));
                }
            }
        });
        i.tasks.lock().unwrap().push(task.abort_handle());
        i
    }

    fn pid(&self) -> Option<u32> {
        match *self.state.borrow() {
            State::Ready => *self.pid.lock().unwrap(),
            _ => None,
        }
    }

    /// Kills the process and ends its sessions, saying `why`.
    fn kill(&self, why: &str) {
        // Words the plug-in may have chosen: never its secret.
        let why = &self.reason(why);
        let first = self.state.send_if_modified(|s| match s {
            State::Dead(_) => false,
            _ => {
                *s = State::Dead(why.to_owned());
                true
            }
        });
        if !first {
            return;
        }
        if let Some(c) = self.child.lock().unwrap().as_mut() {
            let _ = c.start_kill();
        }
        self.ctl.lock().unwrap().take();
        for t in self.tasks.lock().unwrap().drain(..) {
            t.abort();
        }
        let name = self.grant.plugin_name();
        tracing::info!(
            sandbox = %self.grant.sandbox,
            credential = %self.grant.credential,
            plugin = %name,
            "credential plug-in stopped: {why}"
        );
    }

    fn manifest(&self) -> Option<&Manifest> {
        self.grant.plugin.as_ref().ok().map(|i| &i.manifest)
    }

    /// Starts the process, says hello, hands it its credential, and then
    /// serves what it asks for until it ends.
    async fn run(self: Arc<Self>) -> Result<(), String> {
        let installed = self.grant.plugin.clone()?;
        let m = &installed.manifest;
        // Checked again before every start, restarts too.
        let dir = installed.dir.clone();
        let now = tokio::task::spawn_blocking(move || digest(&dir))
            .await
            .map_err(|e| e.to_string())??;
        if now != installed.digest {
            return Err(format!(
                "plug-in {} changed since it was installed: install it again (dine cred-plugin install)",
                m.name
            ));
        }
        let conf = crate::confine::Confinement::new(&installed.dir)?;
        let (ours, theirs) = rustix::net::socketpair(
            rustix::net::AddressFamily::UNIX,
            rustix::net::SocketType::SEQPACKET,
            SOCK_CLOEXEC,
            None,
        )
        .map_err(|e| format!("no socket for the plug-in: {e}"))?;
        rustix::io::ioctl_fionbio(&ours, true).map_err(|e| e.to_string())?;
        let mut cmd = tokio::process::Command::new(installed.dir.join(&m.exec));
        cmd.current_dir(&installed.dir)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("LANG", "C.UTF-8")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        conf.apply(&mut cmd, vec![(theirs, SOCKET_FD)])
            .map_err(|e| format!("no socket for the plug-in: {e}"))?;
        // The child's end lives on in the Command's closure, which the
        // spawner drops: the plug-in's exit then closes the socket.
        let mut child = crate::confine::spawn(cmd)
            .await
            .map_err(|e| format!("{}: {e}", m.exec))?;
        *self.pid.lock().unwrap() = child.id();
        for out in [
            child
                .stdout
                .take()
                .map(|o| Box::new(o) as Box<dyn AsyncRead + Unpin + Send>),
            child
                .stderr
                .take()
                .map(|o| Box::new(o) as Box<dyn AsyncRead + Unpin + Send>),
        ]
        .into_iter()
        .flatten()
        {
            let t = tokio::spawn(log_lines(out, self.clone()));
            self.tasks.lock().unwrap().push(t.abort_handle());
        }
        *self.child.lock().unwrap() = Some(child);
        if matches!(*self.state.borrow(), State::Dead(_)) {
            // Killed while starting: the child was not there to kill yet.
            if let Some(c) = self.child.lock().unwrap().as_mut() {
                let _ = c.start_kill();
            }
            return Ok(());
        }
        let ctl = Arc::new(Ctl::new(ours).map_err(|e| e.to_string())?);
        tokio::time::timeout(START, self.handshake(&ctl))
            .await
            .map_err(|_| format!("it did not answer within {} s", START.as_secs()))??;
        *self.ctl.lock().unwrap() = Some(ctl.clone());
        self.state.send_if_modified(|s| match s {
            State::Starting => {
                *s = State::Ready;
                true
            }
            _ => false,
        });
        let waiter = tokio::spawn({
            let i = self.clone();
            async move {
                let status = {
                    let child = i.child.lock().unwrap().take();
                    match child {
                        Some(mut c) => c.wait().await.map(|s| s.to_string()),
                        None => return,
                    }
                };
                let s = status.unwrap_or_else(|e| e.to_string());
                i.kill(&format!("the plug-in exited ({s})"));
            }
        });
        self.tasks.lock().unwrap().push(waiter.abort_handle());
        self.read_loop(ctl).await;
        Ok(())
    }

    async fn handshake(&self, ctl: &Ctl) -> Result<(), String> {
        let caps = vec![CAP_DIAL.to_string()];
        ctl.send(
            &ToPlugin::Hello {
                versions: vec![WIRE_VERSION],
                capabilities: caps.clone(),
            },
            None,
        )
        .await
        .map_err(|e| e.to_string())?;
        match ctl.recv().await? {
            Some(FromPlugin::Hello {
                version,
                capabilities,
            }) => dine_proto::cred_plugin::check_hello(
                &[WIRE_VERSION],
                &caps,
                version,
                &capabilities,
            )?,
            Some(other) => return Err(format!("it said {} before hello", kind(&other))),
            None => return Err("it closed its socket before hello".into()),
        }
        let g = &self.grant;
        ctl.send(
            &ToPlugin::Start {
                credential: plain(&g.credential),
                sandbox: g.sandbox.clone(),
                placeholder: g.placeholder.clone(),
                fields: g.fields.clone(),
                secrets: g.secrets.clone(),
            },
            None,
        )
        .await
        .map_err(|e| e.to_string())?;
        match ctl.recv().await? {
            Some(FromPlugin::Ready) => Ok(()),
            Some(FromPlugin::Fatal { message }) => Err(self.reason(&message)),
            Some(other) => Err(format!("it said {} instead of ready", kind(&other))),
            None => Err("it closed its socket before it was ready".into()),
        }
    }

    /// A line from the plug-in, made safe to keep: no secret, no control
    /// characters, not too long.
    fn reason(&self, s: &str) -> String {
        let s: String = scrub(s, &self.secrets)
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .take(MAX_REASON)
            .collect();
        s.trim().to_owned()
    }

    async fn read_loop(self: &Arc<Self>, ctl: Arc<Ctl>) {
        loop {
            let m = match ctl.recv().await {
                Ok(Some(m)) => m,
                Ok(None) => return self.kill("the plug-in closed its socket"),
                Err(e) => return self.kill(&format!("the plug-in broke the protocol: {e}")),
            };
            match m {
                FromPlugin::Dial {
                    dial,
                    conn,
                    host,
                    port,
                } => {
                    // Asking for more, or for no open session, is not a
                    // mistake a plug-in makes: it is stopped.
                    let allowed = match self.conns.lock().unwrap().get_mut(&conn) {
                        Some(c) if c.dials < MAX_DIALS => {
                            c.dials += 1;
                            Ok(())
                        }
                        Some(_) => Err(format!(
                            "a session may make at most {MAX_DIALS} connections"
                        )),
                        None => Err("a connection is made only for an open session".to_string()),
                    };
                    if let Err(e) = allowed {
                        return self.kill(&format!("the plug-in broke the protocol: {e}"));
                    }
                    let (i, ctl) = (self.clone(), ctl.clone());
                    let t = tokio::spawn(async move {
                        let r = match i.manifest() {
                            Some(m) => dial_upstream(m, &host, port).await,
                            None => Err("no plug-in".into()),
                        };
                        let host = i.reason(&host);
                        let line = match &r {
                            Ok(_) => format!("{host}:{port}"),
                            Err(e) => format!("refused {host}:{port}: {e}"),
                        };
                        if let Some(c) = i.conns.lock().unwrap().get_mut(&conn) {
                            c.upstreams.push(line);
                        }
                        let sent = match &r {
                            Ok(s) => {
                                ctl.send(&ToPlugin::Dialed { dial, error: None }, Some(s.as_fd()))
                                    .await
                            }
                            Err(e) => {
                                ctl.send(
                                    &ToPlugin::Dialed {
                                        dial,
                                        error: Some(e.clone()),
                                    },
                                    None,
                                )
                                .await
                            }
                        };
                        if let Err(e) = sent {
                            i.kill(&format!("dined could not answer the plug-in: {e}"));
                        }
                    });
                    let mut tasks = self.tasks.lock().unwrap();
                    tasks.retain(|t| !t.is_finished());
                    tasks.push(t.abort_handle());
                }
                FromPlugin::End { conn, reason } => {
                    let reason = self.reason(&reason);
                    if let Some(c) = self.conns.lock().unwrap().get_mut(&conn) {
                        c.end = Some(reason);
                    }
                }
                FromPlugin::Fatal { message } => {
                    let why = self.reason(&message);
                    return self.kill(&format!("the plug-in stopped: {why}"));
                }
                other => {
                    return self.kill(&format!(
                        "the plug-in broke the protocol: {} out of turn",
                        kind(&other)
                    ));
                }
            }
        }
    }

    /// Hands one sandbox connection to the process, and carries its bytes
    /// until either side ends or the process is killed.
    async fn serve<IO>(self: Arc<Self>, io: IO)
    where
        IO: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let mut s = Session {
            credential: self.grant.credential.clone(),
            plugin: self.grant.plugin_name(),
            protocol: self
                .manifest()
                .map(|m| m.protocol.clone())
                .unwrap_or_default(),
            started_ms: now_ms(),
            ..Default::default()
        };
        s.end = match self.session(io, &mut s).await {
            Ok(end) => end,
            Err(e) => format!("refused: {e}"),
        };
        s.ended_ms = now_ms();
        (self.log)(s);
    }

    async fn session<IO>(self: &Arc<Self>, io: IO, s: &mut Session) -> Result<String, String>
    where
        IO: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let mut state = self.state.subscribe();
        let now = match tokio::time::timeout(START, state.wait_for(|s| *s != State::Starting)).await
        {
            Ok(Ok(s)) => s.clone(),
            _ => return Err("the plug-in did not start in time".into()),
        };
        if let State::Dead(why) = now {
            return Err(why);
        }
        let ctl = self
            .ctl
            .lock()
            .unwrap()
            .clone()
            .ok_or("the plug-in is not running")?;
        let (mine, theirs) = rustix::net::socketpair(
            rustix::net::AddressFamily::UNIX,
            rustix::net::SocketType::STREAM,
            SOCK_CLOEXEC,
            None,
        )
        .map_err(|e| e.to_string())?;
        let conn = self.next.fetch_add(1, Ordering::Relaxed);
        {
            let mut conns = self.conns.lock().unwrap();
            if conns.len() >= MAX_SESSIONS {
                return Err(format!(
                    "a plug-in serves at most {MAX_SESSIONS} sessions at once"
                ));
            }
            conns.insert(conn, Conn::default());
        }
        let _forget = Forget(self.clone(), conn);
        if let Err(e) = ctl
            .send(&ToPlugin::Conn { conn }, Some(theirs.as_fd()))
            .await
        {
            // Its end is closed: it has ended, though dined may not have
            // seen that yet. It sees it at once (`read_loop` reads the
            // same end), and says how it ended rather than this send.
            if matches!(
                e.kind(),
                std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset
            ) {
                let mut state = self.state.subscribe();
                if let Ok(s) = state.wait_for(|s| matches!(s, State::Dead(_))).await
                    && let State::Dead(why) = &*s
                {
                    return Err(why.clone());
                }
            }
            return Err(format!("the plug-in did not take the connection: {e}"));
        }
        drop(theirs);
        let std = std::os::unix::net::UnixStream::from(mine);
        std.set_nonblocking(true).map_err(|e| e.to_string())?;
        let plug = tokio::net::UnixStream::from_std(std).map_err(|e| e.to_string())?;
        let counts = Arc::new((AtomicU64::new(0), AtomicU64::new(0)));
        let mut state = self.state.subscribe();
        let dead = async move {
            let _ = state.wait_for(|s| matches!(s, State::Dead(_))).await;
        };
        let leaked = tokio::select! {
            r = carry(io, plug, &self.secrets, &self.sent, counts.clone()) => r,
            _ = dead => Ok(()),
        };
        s.bytes_from_client = counts.0.load(Ordering::Relaxed);
        s.bytes_to_client = counts.1.load(Ordering::Relaxed);
        let upstreams = || {
            self.conns
                .lock()
                .unwrap()
                .get(&conn)
                .map(|c| c.upstreams.clone())
                .unwrap_or_default()
        };
        s.upstreams = upstreams();
        if leaked.is_err() {
            let why = "cut off: the plug-in wrote its secret toward the sandbox";
            self.kill(why);
            return Ok(why.into());
        }
        if let State::Dead(why) = &*self.state.borrow() {
            return Ok(why.clone());
        }
        // The plug-in says how it ended just before it closes: wait a moment.
        for _ in 0..25 {
            let end = self
                .conns
                .lock()
                .unwrap()
                .get(&conn)
                .and_then(|c| c.end.clone());
            if let Some(end) = end {
                s.upstreams = upstreams();
                return Ok(end);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok("closed".into())
    }
}

/// Forgets a session when it ends.
struct Forget(Arc<Instance>, u64);
impl Drop for Forget {
    fn drop(&mut self) {
        self.0.conns.lock().unwrap().remove(&self.1);
    }
}

/// A credential's name as the plug-in and the sandbox know it: a person's
/// private prefix left off.
fn plain(name: &str) -> String {
    crate::scope::untagged(name).to_owned()
}

fn kind(m: &FromPlugin) -> &'static str {
    match m {
        FromPlugin::Hello { .. } => "hello",
        FromPlugin::Ready => "ready",
        FromPlugin::Dial { .. } => "dial",
        FromPlugin::End { .. } => "end",
        FromPlugin::Fatal { .. } => "fatal",
    }
}

/// Logs a plug-in's output, line by line, without its secrets.
async fn log_lines(out: Box<dyn AsyncRead + Unpin + Send>, i: Arc<Instance>) {
    use tokio::io::AsyncBufReadExt;
    let mut lines = tokio::io::BufReader::new(out.take(64 << 20)).split(b'\n');
    let mut n = 0;
    while let Ok(Some(line)) = lines.next_segment().await {
        n += 1;
        if n > MAX_LOG_LINES {
            continue;
        }
        let text = i.reason(&String::from_utf8_lossy(&line));
        tracing::info!(
            sandbox = %i.grant.sandbox,
            credential = %i.grant.credential,
            plugin = %i.grant.plugin_name(),
            "credential plug-in: {text}"
        );
        if n == MAX_LOG_LINES {
            tracing::info!("credential plug-in: more output is not logged");
        }
    }
}

/// `line` with every secret in `secrets` replaced.
pub fn scrub(line: &str, secrets: &[Vec<u8>]) -> String {
    let mut out = line.to_owned();
    for s in secrets {
        if let Ok(s) = std::str::from_utf8(s)
            && !s.is_empty()
        {
            out = out.replace(s, "[secret]");
        }
    }
    out
}

/// Whether a plug-in's upstream connection may go to `ip`. Never to an
/// unspecified, multicast, broadcast or link-local address (the cloud
/// metadata service among them); to loopback only when the upstream
/// names the machine itself (`loopback`).
pub fn address_allowed(ip: std::net::IpAddr, loopback: bool) -> bool {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
    let ip = match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            // NAT64 (64:ff9b::/96 and 64:ff9b:1::/48): the IPv4 address
            // in its last 32 bits is where it goes.
            None if v6.segments()[..2] == [0x64, 0xff9b] => {
                let o = v6.octets();
                IpAddr::V4(Ipv4Addr::new(o[12], o[13], o[14], o[15]))
            }
            None => ip,
        },
        v4 => v4,
    };
    // Cloud metadata services outside the link-local range.
    let metadata_v4 = [Ipv4Addr::new(100, 100, 100, 200)];
    let metadata_v6: [Ipv6Addr; 1] = [Ipv6Addr::new(0xfd00, 0xec2, 0, 0, 0, 0, 0, 0x254)];
    match ip {
        IpAddr::V4(a) => {
            !(a.is_unspecified()
                || metadata_v4.contains(&a)
                || a.octets()[0] == 0
                || a.is_multicast()
                || a.is_broadcast()
                || a.is_link_local()
                || (a.is_loopback() && !loopback))
        }
        IpAddr::V6(a) => {
            !(a.is_unspecified()
                || metadata_v6.contains(&a)
                || a.is_multicast()
                || (a.segments()[0] & 0xffc0) == 0xfe80
                || (a.is_loopback() && !loopback))
        }
    }
}

/// Connects to `host:port` for a plug-in with manifest `m`: only to one of
/// its upstreams, and only to an address `address_allowed` takes.
async fn dial_upstream(m: &Manifest, host: &str, port: u16) -> Result<std::net::TcpStream, String> {
    let up = m
        .upstream_for(host, port)
        .ok_or_else(|| format!("{host}:{port} is not one of the plug-in's upstreams"))?;
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let addrs: Vec<std::net::SocketAddr> = match host.parse::<std::net::IpAddr>() {
        Ok(ip) => vec![std::net::SocketAddr::new(ip, port)],
        Err(_) => tokio::time::timeout(CONNECT, tokio::net::lookup_host((host.as_str(), port)))
            .await
            .map_err(|_| format!("looking up {host} took too long"))?
            .map_err(|e| format!("looking up {host}: {e}"))?
            .collect(),
    };
    let ok: Vec<_> = addrs
        .into_iter()
        .filter(|a| address_allowed(a.ip(), up.is_loopback()))
        .collect();
    if ok.is_empty() {
        return Err(format!("{host} has no address a plug-in may reach"));
    }
    let mut last = String::new();
    for a in ok {
        match tokio::time::timeout(CONNECT, tokio::net::TcpStream::connect(a)).await {
            Ok(Ok(s)) => {
                let s = s.into_std().map_err(|e| e.to_string())?;
                s.set_nonblocking(false).map_err(|e| e.to_string())?;
                return Ok(s);
            }
            Ok(Err(e)) => last = format!("{host}:{port}: {e}"),
            Err(_) => last = format!("{host}:{port} did not answer"),
        }
    }
    Err(last)
}

/// Carries bytes between the sandbox's connection and the plug-in's
/// socket until the plug-in's side ends: counted in `counts` (from the
/// client, to the client). An error when the plug-in wrote a secret
/// toward the sandbox: nothing of it got there.
async fn carry<IO>(
    io: IO,
    plug: tokio::net::UnixStream,
    secrets: &[Vec<u8>],
    sent: &Mutex<Vec<u8>>,
    counts: Arc<(AtomicU64, AtomicU64)>,
) -> Result<(), ()>
where
    IO: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut cr, mut cw) = tokio::io::split(io);
    let (mut pr, mut pw) = plug.into_split();
    let up_counts = counts.clone();
    let up = tokio::spawn(async move {
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            match cr.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if pw.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                    up_counts.0.fetch_add(n as u64, Ordering::Relaxed);
                }
            }
        }
        let _ = pw.shutdown().await;
    });
    let _up = AbortOnDrop(up);
    let mut buf = vec![0u8; 64 * 1024];
    let mut held: Vec<u8> = Vec::new();
    let longest = secrets.iter().map(Vec::len).max().unwrap_or(0);
    // Bytes that went to the sandbox: kept, the last `longest - 1` of them.
    let went = |bytes: &[u8]| {
        let mut s = sent.lock().unwrap();
        s.extend_from_slice(bytes);
        let over = s.len().saturating_sub(longest.saturating_sub(1));
        s.drain(..over);
    };
    loop {
        let read = match held.is_empty() {
            true => Ok(pr.read(&mut buf).await),
            false => tokio::time::timeout(HOLD, pr.read(&mut buf)).await,
        };
        let n = match read {
            // Nothing more came: what was held begins no secret after all,
            // or the plug-in stopped halfway; either way it goes on.
            Err(_) => {
                if cw.write_all(&held).await.is_err() {
                    return Ok(());
                }
                went(&held);
                counts.1.fetch_add(held.len() as u64, Ordering::Relaxed);
                held.clear();
                continue;
            }
            Ok(Ok(0)) | Ok(Err(_)) => {
                let _ = cw.write_all(&held).await;
                went(&held);
                counts.1.fetch_add(held.len() as u64, Ordering::Relaxed);
                let _ = cw.shutdown().await;
                return Ok(());
            }
            Ok(Ok(n)) => n,
        };
        held.extend_from_slice(&buf[..n]);
        let mut window = sent.lock().unwrap().clone();
        window.extend_from_slice(&held);
        if secrets
            .iter()
            .any(|s| window.windows(s.len()).any(|w| w == s.as_slice()))
        {
            return Err(());
        }
        let keep = secrets
            .iter()
            .map(|s| begins_secret(&held, s))
            .max()
            .unwrap_or(0);
        let send = held.len() - keep;
        if cw.write_all(&held[..send]).await.is_err() {
            return Ok(());
        }
        went(&held[..send]);
        counts.1.fetch_add(send as u64, Ordering::Relaxed);
        held.drain(..send);
    }
}

/// The length of the longest end of `data` that is how `secret` begins.
fn begins_secret(data: &[u8], secret: &[u8]) -> usize {
    (1..secret.len().min(data.len() + 1))
        .rev()
        .find(|k| data.ends_with(&secret[..*k]))
        .unwrap_or(0)
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// dined's end of a plug-in's `SOCK_SEQPACKET` socket.
struct Ctl {
    fd: tokio::io::unix::AsyncFd<OwnedFd>,
    send: tokio::sync::Mutex<()>,
}

impl Ctl {
    #[allow(unsafe_code)]
    fn new(fd: OwnedFd) -> std::io::Result<Ctl> {
        Ok(Ctl {
            // SAFETY: the OwnedFd is a valid descriptor, owned by the
            // AsyncFd and never replaced or closed while it is.
            fd: unsafe { tokio::io::unix::AsyncFd::register(fd)? },
            send: tokio::sync::Mutex::new(()),
        })
    }

    /// Sends one message, with `fd` in the same packet.
    async fn send(&self, m: &ToPlugin, fd: Option<BorrowedFd<'_>>) -> std::io::Result<()> {
        use rustix::net::{SendAncillaryBuffer, SendAncillaryMessage};
        let bytes = serde_json::to_vec(m).map_err(std::io::Error::other)?;
        if bytes.len() > MAX_MESSAGE {
            return Err(std::io::Error::other("a message too large for a plug-in"));
        }
        let _one = self.send.lock().await;
        loop {
            let mut ready = self.fd.writable().await?;
            let r = ready.try_io(|inner| {
                let mut space =
                    [std::mem::MaybeUninit::<u8>::uninit(); rustix::cmsg_space!(ScmRights(1))];
                let mut control = SendAncillaryBuffer::new(&mut space);
                let fds;
                if let Some(fd) = fd {
                    fds = [fd];
                    control.push(SendAncillaryMessage::ScmRights(&fds));
                }
                rustix::net::sendmsg(
                    inner.get_ref(),
                    &[std::io::IoSlice::new(&bytes)],
                    &mut control,
                    SEND_NOSIGNAL,
                )
                .map_err(std::io::Error::from)
            });
            match r {
                Ok(Ok(_)) => return Ok(()),
                Ok(Err(e)) => return Err(e),
                Err(_would_block) => continue,
            }
        }
    }

    /// The next message; `None` once the plug-in closed its socket. A
    /// packet too large, carrying descriptors, or not a message is an
    /// error.
    async fn recv(&self) -> Result<Option<FromPlugin>, String> {
        use rustix::net::{RecvAncillaryBuffer, RecvAncillaryMessage, ReturnFlags};
        let mut buf = vec![0u8; MAX_MESSAGE];
        loop {
            let mut ready = self.fd.readable().await.map_err(|e| e.to_string())?;
            let r = ready.try_io(|inner| {
                let mut space =
                    [std::mem::MaybeUninit::<u8>::uninit(); rustix::cmsg_space!(ScmRights(4))];
                let mut control = RecvAncillaryBuffer::new(&mut space);
                let got = rustix::net::recvmsg(
                    inner.get_ref(),
                    &mut [std::io::IoSliceMut::new(&mut buf)],
                    &mut control,
                    RECV_CMSG_CLOEXEC,
                )
                .map_err(std::io::Error::from)?;
                // Descriptors from the plug-in are closed at once.
                let mut fds = 0;
                for m in control.drain() {
                    if let RecvAncillaryMessage::ScmRights(r) = m {
                        fds += r.count();
                    }
                }
                Ok((got.bytes, got.flags, fds))
            });
            let (n, flags, fds) = match r {
                Ok(Ok(v)) => v,
                // How the kernel says the plug-in closed its socket with a
                // message from dined still unread (it was killed or crashed
                // while busy): as much an end as end of file is.
                Ok(Err(e)) if e.kind() == std::io::ErrorKind::ConnectionReset => return Ok(None),
                Ok(Err(e)) => return Err(e.to_string()),
                Err(_would_block) => continue,
            };
            if n == 0 {
                return Ok(None);
            }
            if flags.intersects(ReturnFlags::TRUNC | ReturnFlags::CTRUNC) || n > MAX_MESSAGE {
                return Err("a packet too large".into());
            }
            if fds > 0 {
                return Err("a plug-in sends dined no descriptor".into());
            }
            return serde_json::from_slice(&buf[..n])
                .map(Some)
                .map_err(|e| format!("not a message: {e}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A plug-in that ends with a message from dined still unread (killed
    /// while busy) closed its socket, though the kernel tells dined so as
    /// a reset, not an end of file. Before, dined took that reset for a
    /// broken protocol, and a plug-in it reported so is never started again.
    #[tokio::test]
    async fn a_plugin_that_ends_with_a_message_unread_closed_its_socket() {
        let (ours, theirs) = rustix::net::socketpair(
            rustix::net::AddressFamily::UNIX,
            rustix::net::SocketType::SEQPACKET,
            SOCK_CLOEXEC,
            None,
        )
        .unwrap();
        rustix::io::ioctl_fionbio(&ours, true).unwrap();
        let ctl = Ctl::new(ours).unwrap();
        let hello = ToPlugin::Hello {
            versions: vec![1],
            capabilities: Vec::new(),
        };
        ctl.send(&hello, None).await.unwrap();
        drop(theirs);
        let r = ctl.recv().await;
        assert!(matches!(r, Ok(None)), "{r:?}");
    }

    fn g(credential: &str, port: Option<u16>) -> Grant {
        Grant {
            credential: credential.into(),
            sandbox: "sb".into(),
            placeholder: "p".into(),
            plugin: match port {
                Some(port) => Ok(Installed {
                    manifest: Manifest {
                        manifest: 1,
                        name: "redis".into(),
                        protocol: "redis".into(),
                        exec: "x".into(),
                        port,
                        fields: vec![],
                        upstreams: vec![],
                        env: None,
                        url: None,
                        description: None,
                    },
                    dir: PathBuf::new(),
                    digest: String::new(),
                }),
                None => Err("not installed".into()),
            },
            fields: BTreeMap::new(),
            secrets: BTreeMap::new(),
        }
    }

    #[test]
    fn of_grants_on_one_port_only_the_first_is_served() {
        let all = [
            g("a", Some(6379)),
            g("b", Some(6379)),
            g("c", None),
            g("d", Some(6380)),
        ];
        let names: Vec<&str> = served(&all).iter().map(|g| g.credential.as_str()).collect();
        assert_eq!(names, ["a", "d"]);
    }

    #[test]
    fn only_the_end_that_begins_a_secret_is_held() {
        let s = b"supersecret";
        assert_eq!(begins_secret(b"hello sup", s), 3);
        assert_eq!(begins_secret(b"hello", s), 0);
        assert_eq!(begins_secret(b"s", s), 1);
        // The whole secret is found, not held.
        assert_eq!(begins_secret(b"xsupersecret", s), 0);
    }
}
