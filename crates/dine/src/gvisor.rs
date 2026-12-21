//! The gVisor backend, for Linux machines without KVM. dined runs `runsc`
//! as root and builds what microsandbox gives it for free:
//!
//! - **Disk.** The base image is a stack of read-only layers. Each sandbox
//!   is an overlayfs of them plus its own writable `upper` directory, so
//!   stop, start and rebuilds keep the disk, and nothing needs a snapshot.
//! - **Network.** Each sandbox gets its own network namespace with one veth
//!   link to the host. The host forwards and masquerades its traffic to the
//!   public internet and drops everything aimed at the host itself or at a
//!   private, loopback, link-local or multicast range.
//! - **Guest.** Commands run with `runsc exec`, whose stdin and stdout are
//!   plain pipes, so terminals, tunnels and port polling work as on msb.
//!
//! What it cannot do yet is refused by `policy::gvisor_check`: mounts,
//! per-host network rules, and credentials unless `DINE_GVISOR_CREDS=1`,
//! which gives each sandbox's namespace no link to the host and dine-net
//! as its only way out (`gvisor_net`, docs/design/credential-proxy.md).

use crate::sandbox::{As, GUEST_HOME, GUEST_USER, VmState, os, run_capped};
use dine_proto::Policy;
use std::ffi::OsString;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::process::{Child, Command};

/// uid and gid of the `dine` user the base image creates.
const AGENT_IDS: &str = "1001:1001";
const PATH: &str = "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
/// The init process: it only waits, and reaps orphans while it does.
const INIT: &str = "trap 'exit 0' TERM; while :; do sleep 86400 & wait $!; done";
/// Host-side link names start with this; firewall rules match on it.
const LINK_PREFIX: &str = "dgv";
/// Every sandbox link is a /30 inside 198.18.0.0/16, a range reserved for
/// network tests (RFC 2544) that home and cloud networks do not use.
const SUBNET: &str = "198.18.0.0/16";
const LINKS: u16 = 16384;
const CHAIN: &str = "DINE-GVISOR";

/// Where a sandbox may never send packets: the host's networks and every
/// range that is not the public internet.
pub const PRIVATE: &[&str] = &[
    "0.0.0.0/8",
    "10.0.0.0/8",
    "100.64.0.0/10",
    "127.0.0.0/8",
    "169.254.0.0/16",
    "172.16.0.0/12",
    "192.0.0.0/24",
    "192.0.2.0/24",
    "192.88.99.0/24",
    "192.168.0.0/16",
    "198.18.0.0/15",
    "198.51.100.0/24",
    "203.0.113.0/24",
    "224.0.0.0/4",
    "240.0.0.0/4",
];

/// Linux capabilities of root inside the sandbox: the set container
/// engines give by default. gVisor's own kernel is the boundary.
const CAPS: &[&str] = &[
    "CAP_AUDIT_WRITE",
    "CAP_CHOWN",
    "CAP_DAC_OVERRIDE",
    "CAP_FOWNER",
    "CAP_FSETID",
    "CAP_KILL",
    "CAP_MKNOD",
    "CAP_NET_BIND_SERVICE",
    "CAP_NET_RAW",
    "CAP_SETFCAP",
    "CAP_SETGID",
    "CAP_SETPCAP",
    "CAP_SETUID",
    "CAP_SYS_CHROOT",
];

#[derive(Clone)]
pub struct Gvisor {
    runsc: PathBuf,
    /// Base layers, sandbox disks and runsc's own state.
    store: PathBuf,
    /// Choosing a link address and bringing it up happen one at a time.
    net: Arc<tokio::sync::Mutex<()>>,
    /// Where the sandbox processes `runsc run` forks live: each sandbox in
    /// its own unit (see `units`).
    units: crate::units::Units,
    /// Whether sandboxes' only network is dine-net, microsandbox's engine,
    /// so they can be granted credentials (`DINE_GVISOR_CREDS=1`,
    /// docs/design/credential-proxy.md).
    creds: bool,
    /// With `creds`: the sandbox's dine-net settings and guest variables
    /// (`with_net`); a backend without one boots no sandbox.
    net_plan: Option<Arc<crate::gvisor_net::NetPlan>>,
}

/// A sandbox's disk image, in its folder.
const DISK_IMAGE: &str = "disk.img";

/// In a sandbox's folder: its writable layer is a plain folder, not an
/// image (the base's builder, whose layer becomes part of the base).
const PLAIN: &str = "plain";

/// A new sandbox's disk, unless its policy says: `DINE_GVISOR_DISK_MIB`,
/// by default 20 GiB, as a microVM's.
fn default_disk_mib() -> u32 {
    std::env::var("DINE_GVISOR_DISK_MIB")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(20 * 1024)
}

fn disk_mib(p: &Policy) -> u32 {
    p.disk_mib.unwrap_or_else(default_disk_mib)
}

/// A sparse file of `mib` MiB holding an empty ext4 filesystem: a
/// sandbox's disk, which takes host space only as it is written and never
/// more than its size.
pub fn make_disk_image(path: &Path, mib: u32) -> anyhow::Result<()> {
    let f = std::fs::File::create(path)?;
    f.set_len(u64::from(mib) << 20)?;
    drop(f);
    // In /sbin, which a user's PATH may leave out.
    let mkfs = ["/usr/sbin/mkfs.ext4", "/sbin/mkfs.ext4"]
        .into_iter()
        .map(PathBuf::from)
        .find(|p| p.is_file())
        .unwrap_or_else(|| "mkfs.ext4".into());
    let out = std::process::Command::new(mkfs)
        .args([
            "-q",
            "-F",
            "-m",
            "0",
            "-E",
            "lazy_itable_init=1,lazy_journal_init=1",
        ])
        .arg(path)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| {
            anyhow::anyhow!("mkfs.ext4 (e2fsprogs) is needed for gVisor sandboxes: {e}")
        })?;
    anyhow::ensure!(
        out.status.success(),
        "mkfs.ext4 failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(())
}

/// Where gVisor sandboxes are kept: `DINE_GVISOR_DIR`, by default
/// `$XDG_DATA_HOME/dine-gvisor`.
pub fn store_dir() -> PathBuf {
    std::env::var_os("DINE_GVISOR_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::var_os("XDG_DATA_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| "/root".into()))
                        .join(".local/share")
                })
                .join("dine-gvisor")
        })
}

impl Gvisor {
    /// `DINE_RUNSC` names the runsc binary and `DINE_GVISOR_DIR` the store,
    /// by default `$XDG_DATA_HOME/dine-gvisor`. The store is shared by every
    /// dined on the machine, like microsandbox's.
    pub fn from_env() -> Gvisor {
        let store = store_dir();
        let runsc = std::env::var_os("DINE_RUNSC")
            .map(PathBuf::from)
            .unwrap_or_else(|| "runsc".into());
        Gvisor {
            units: crate::units::Units::from_env(),
            creds: std::env::var("DINE_GVISOR_CREDS").is_ok_and(|v| v == "1"),
            ..Gvisor::new(runsc, store)
        }
    }

    pub fn new(runsc: impl Into<PathBuf>, store: impl Into<PathBuf>) -> Gvisor {
        Gvisor {
            runsc: runsc.into(),
            store: store.into(),
            net: Arc::default(),
            units: crate::units::Units::Inline,
            creds: false,
            net_plan: None,
        }
    }

    /// The same backend, for a sandbox whose network is `plan`.
    pub fn with_net(&self, plan: Arc<crate::gvisor_net::NetPlan>) -> Gvisor {
        Gvisor {
            net_plan: Some(plan),
            ..self.clone()
        }
    }

    /// Whether its sandboxes can be granted credentials: their network is
    /// dine-net (`DINE_GVISOR_CREDS=1`).
    pub fn creds(&self) -> bool {
        self.creds
    }

    /// Where base layers and sandbox disks live.
    pub fn store(&self) -> &Path {
        &self.store
    }

    /// Where the units it boots sandboxes in are.
    pub(crate) fn units(&self) -> &crate::units::Units {
        &self.units
    }

    pub(crate) fn dir(&self, name: &str) -> PathBuf {
        self.store.join("sandboxes").join(name)
    }

    fn cmd(&self) -> Command {
        self.wrap(Command::new(&self.runsc))
    }

    /// With the name of the unit it runs in, if any.
    fn boot_cmd(&self, name: &str, memory_mib: u32) -> (Command, Option<String>) {
        let (c, unit) = self.units.command(name, memory_mib, &self.runsc);
        (self.wrap(c), unit)
    }

    fn wrap(&self, mut c: Command) -> Command {
        // `--overlay2=none`: writes go straight to the sandbox's disk, not
        // to a scratch layer gVisor throws away when the sandbox stops.
        c.arg("--root")
            .arg(self.store.join("run"))
            .args(["--network=sandbox", "--overlay2=none"]);
        // dine-net takes frames whole: with segmentation offload, gVisor's
        // leave with checksums for a device to fill in, which it drops.
        if self.creds {
            c.arg("--gso=false");
        }
        // Extra global flags for runsc (`DINE_RUNSC_ARGS`), such as a
        // platform; `--ignore-cgroups` where cgroups cannot be made.
        c.args(extra_args()).kill_on_drop(true).stdin(Stdio::null());
        c
    }

    async fn runsc(&self, args: &[OsString], timeout: Option<Duration>) -> anyhow::Result<String> {
        let mut c = self.cmd();
        c.args(args);
        run_capped(c, "runsc", args, timeout, None).await
    }

    /// Missing without a disk; Running when runsc says so; Stopped when it
    /// says otherwise or knows no such container (after a host reboot).
    /// An error when runsc does not answer within 10 s or answers what it
    /// cannot be read from: a running sandbox taken as stopped would be
    /// booted again, ending every program in it.
    pub async fn state(&self, name: &str) -> anyhow::Result<VmState> {
        if !self.has_disk(name) {
            return Ok(VmState::Missing);
        }
        #[derive(serde::Deserialize)]
        struct State {
            status: String,
        }
        let limit = Duration::from_secs(10);
        let asked = tokio::time::timeout(limit, self.runsc(&os(&["state", name]), None)).await;
        let out = match asked {
            Err(_) => anyhow::bail!("runsc state {name} did not answer within {limit:?}"),
            // It knows no such container.
            Ok(Err(_)) => return Ok(VmState::Stopped),
            Ok(Ok(out)) => out,
        };
        let state: State = serde_json::from_str(&out)
            .map_err(|e| anyhow::anyhow!("runsc state {name} said {out:?}: {e}"))?;
        Ok(match state.status == "running" {
            true => VmState::Running,
            false => VmState::Stopped,
        })
    }

    /// A new disk on the current base image, booted with `policy`.
    pub async fn create_from_base(&self, name: &str, policy: &Policy) -> anyhow::Result<()> {
        let base = self.base_dir();
        anyhow::ensure!(
            base.join("ready").exists(),
            "the gVisor base image is not built; run `dine setup`"
        );
        self.new_disk(name, &base_lowers(&base)?)?;
        make_disk_image(&self.dir(name).join(DISK_IMAGE), disk_mib(policy))?;
        self.boot(name, policy).await
    }

    /// Whether sandbox `name` has a disk: its image, or (made before
    /// images, or the base's builder) a plain writable folder.
    fn has_disk(&self, name: &str) -> bool {
        let dir = self.dir(name);
        dir.join(DISK_IMAGE).is_file() || dir.join("upper").is_dir() || dir.join(PLAIN).exists()
    }

    /// The sandbox's folder and lower layers; its writable layer is made
    /// by the caller (an image, or a plain folder for the base's builder).
    fn new_disk(&self, name: &str, lowers: &[PathBuf]) -> anyhow::Result<()> {
        let dir = self.dir(name);
        anyhow::ensure!(
            !dir.exists(),
            "a gVisor sandbox named {name} already exists"
        );
        std::fs::create_dir_all(dir.join("rootfs"))?;
        let lowers: Vec<String> = lowers.iter().map(|p| p.display().to_string()).collect();
        std::fs::write(dir.join("lower"), lowers.join(":"))?;
        Ok(())
    }

    /// Mounts sandbox `name`'s disk image and returns its writable layer
    /// and overlayfs work folder. A sandbox made before images keeps its
    /// files: they move into a new image first, once.
    async fn mount_disk(&self, name: &str) -> anyhow::Result<(PathBuf, PathBuf)> {
        let dir = self.dir(name);
        let (img, mnt) = (dir.join(DISK_IMAGE), dir.join("disk"));
        if !img.is_file() {
            self.move_into_image(name).await?;
        }
        std::fs::create_dir_all(&mnt)?;
        host(
            "mount",
            &["-o", "loop,nosuid,nodev", &path_str(&img), &path_str(&mnt)],
        )
        .await?;
        let (upper, work) = (mnt.join("upper"), mnt.join("work"));
        std::fs::create_dir_all(&upper)?;
        std::fs::create_dir_all(&work)?;
        Ok((upper, work))
    }

    /// A sandbox made before disk images: its writable folder is copied,
    /// with its whiteouts, owners and attributes, into an image big enough
    /// for it and `DINE_GVISOR_DISK_MIB` more, and removed once copied.
    async fn move_into_image(&self, name: &str) -> anyhow::Result<()> {
        let dir = self.dir(name);
        let old = dir.join("upper");
        anyhow::ensure!(old.is_dir(), "the disk of {name} is gone");
        let used = crate::disk::used_mib(&old, crate::disk::Budget::default()).unwrap_or(0);
        let mib = u32::try_from(used)
            .unwrap_or(u32::MAX)
            .saturating_add(default_disk_mib());
        // The copy takes as much again as the folder: never under the
        // disk's floor.
        if let Some((total, free)) = crate::disk::space(&dir) {
            anyhow::ensure!(
                free.saturating_sub(used) >= crate::disk::floor_mib(total),
                "{name} needs {used} MiB free to move its disk into an image, and the disk keeps {} MiB free",
                crate::disk::floor_mib(total)
            );
        }
        let (img, mnt) = (dir.join(format!("{DISK_IMAGE}.new")), dir.join("disk"));
        let _ = std::fs::remove_file(&img);
        make_disk_image(&img, mib)?;
        std::fs::create_dir_all(&mnt)?;
        host(
            "mount",
            &["-o", "loop,nosuid,nodev", &path_str(&img), &path_str(&mnt)],
        )
        .await?;
        let copied = Command::new("cp")
            .arg("-a")
            .arg(&old)
            .arg(mnt.join("upper"))
            .status()
            .await;
        let _ = host("umount", &[&path_str(&mnt)]).await;
        anyhow::ensure!(
            copied.as_ref().is_ok_and(|s| s.success()),
            "moving the disk of {name} into an image failed: {copied:?}"
        );
        std::fs::rename(&img, dir.join(DISK_IMAGE))?;
        std::fs::remove_dir_all(&old)?;
        let _ = std::fs::remove_dir_all(dir.join("work"));
        Ok(())
    }

    /// Writes the sandbox's container spec from `policy` and starts it.
    async fn boot(&self, name: &str, policy: &Policy) -> anyhow::Result<()> {
        let dir = self.dir(name);
        // With dine-net, the guest's network is a namespace of its own.
        let netns = match self.creds {
            true => crate::gvisor_net::guest_ns(name),
            false => name.to_owned(),
        };
        let s = spec(
            name,
            policy,
            &Path::new("/run/netns").join(netns),
            &dir.join("resolv.conf"),
        );
        std::fs::write(dir.join("config.json"), serde_json::to_vec_pretty(&s)?)?;
        self.start(name, policy.memory_mib).await
    }

    pub async fn rebuild_in_place(&self, name: &str, policy: &Policy) -> anyhow::Result<()> {
        anyhow::ensure!(self.has_disk(name), "the disk of {name} is gone");
        self.stop(name).await?;
        self.boot(name, policy).await
    }

    /// Mounts the disk, brings up the network and runs the container.
    pub async fn start(&self, name: &str, memory_mib: u32) -> anyhow::Result<()> {
        let dir = self.dir(name);
        anyhow::ensure!(dir.join("config.json").is_file(), "{name} has no disk");
        // Clean up what a crash or a host reboot left behind.
        self.teardown(name).await;
        let lower = std::fs::read_to_string(dir.join("lower"))?;
        // The base's builder writes to a plain folder (it becomes a layer);
        // every sandbox to its disk image, which bounds what it can take.
        let (upper, work) = match dir.join(PLAIN).exists() {
            true => {
                std::fs::create_dir_all(dir.join("upper"))?;
                std::fs::create_dir_all(dir.join("work"))?;
                (dir.join("upper"), dir.join("work"))
            }
            false => self.mount_disk(name).await?,
        };
        let opts = format!(
            "lowerdir={lower},upperdir={},workdir={}",
            upper.display(),
            work.display()
        );
        host(
            "mount",
            &[
                "-t",
                "overlay",
                "overlay",
                "-o",
                &opts,
                &path_str(&dir.join("rootfs")),
            ],
        )
        .await?;
        if self.creds {
            // Its only way out is dine-net, whose engine answers its DNS.
            let guest = self.engine_up(name).await?;
            std::fs::write(
                dir.join("resolv.conf"),
                format!("nameserver {}\n", guest.gateway),
            )?;
        } else {
            std::fs::write(dir.join("resolv.conf"), resolv_conf())?;
            self.net_up(name).await?;
        }
        // The sandbox process inherits runsc's output and keeps it open for
        // as long as it runs, so the output goes to a file, never a pipe.
        let log = dir.join("runsc.log");
        // Forked from `runsc run`, the sandbox process is born in the
        // sandbox's own unit, never in dined's.
        let (mut c, unit) = self.boot_cmd(name, memory_mib);
        c.args(["run", "--detach", "--bundle"]).arg(&dir).arg(name);
        let program = c.as_std().get_program().to_owned();
        let argv: Vec<_> = c.as_std().get_args().map(ToOwned::to_owned).collect();
        let failure = |ended: String| {
            let err = std::fs::read_to_string(&log).unwrap_or_default();
            crate::failure::CommandFailure::new(
                "runsc run".into(),
                &program,
                &argv,
                ended,
                b"",
                err.as_bytes(),
                unit.clone(),
            )
        };
        let status = c
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&log)?)
            .status()
            .await;
        match status {
            Ok(s) if s.success() => Ok(()),
            Ok(s) => Err(failure(crate::failure::ended(s)).into()),
            Err(e) => Err(failure(format!("did not start: {e}")).into()),
        }
    }

    pub async fn stop(&self, name: &str) -> anyhow::Result<()> {
        self.teardown(name).await;
        Ok(())
    }

    /// Stops the container and unmounts the disk; ignores what is not there.
    async fn teardown(&self, name: &str) {
        let short = Some(Duration::from_secs(30));
        let _ = self.runsc(&os(&["kill", name, "KILL"]), short).await;
        let _ = self.runsc(&os(&["delete", "--force", name]), short).await;
        let _ = host("umount", &[&path_str(&self.dir(name).join("rootfs"))]).await;
        let disk = self.dir(name).join("disk");
        if disk.is_dir() {
            let _ = host("umount", &[&path_str(&disk)]).await;
        }
        crate::gvisor_net::down(&self.dir(name), &Path::new("/run/netns").join(name));
        // Deleting a namespace deletes both ends of its links.
        let _ = host("ip", &["netns", "delete", name]).await;
        let _ = host(
            "ip",
            &["netns", "delete", &crate::gvisor_net::guest_ns(name)],
        )
        .await;
    }

    pub async fn remove(&self, name: &str) -> anyhow::Result<()> {
        self.teardown(name).await;
        let dir = self.dir(name);
        if dir.exists() {
            std::fs::remove_dir_all(&dir)?;
        }
        Ok(())
    }

    fn exec_args(&self, name: &str, who: As, cwd: Option<&str>, extra: &[&str]) -> Vec<OsString> {
        let mut a = os(&["exec"]);
        a.extend(os(extra));
        let (user, home) = match who {
            As::Root => ("0:0", "/root"),
            As::Agent => (AGENT_IDS, GUEST_HOME),
        };
        a.extend(os(&["--user", user, "--cwd", cwd.unwrap_or(home)]));
        let user_name = match who {
            As::Root => "root",
            As::Agent => GUEST_USER,
        };
        let net = self.net_plan.iter().flat_map(|p| p.guest_env());
        for e in [
            PATH.to_owned(),
            "LANG=C.UTF-8".into(),
            format!("HOME={home}"),
            format!("USER={user_name}"),
        ]
        .into_iter()
        .chain(net)
        {
            a.extend(["--env".into(), e.into()]);
        }
        a.push(name.into());
        a
    }

    pub async fn exec_limited(
        &self,
        name: &str,
        who: As,
        argv: &[&str],
        timeout: Option<Duration>,
    ) -> anyhow::Result<String> {
        let mut a = self.exec_args(name, who, None, &[]);
        a.extend(os(argv));
        self.runsc(&a, timeout).await
    }

    /// The job keeps running inside the sandbox after dined exits.
    pub async fn exec_detached(
        &self,
        name: &str,
        who: As,
        cwd: &str,
        argv: &[String],
    ) -> anyhow::Result<()> {
        let mut a = self.exec_args(name, who, Some(cwd), &["--detach"]);
        a.extend(argv.iter().map(OsString::from));
        // runsc leaves a process behind that waits for the job, holding
        // whatever stdout it was given: hand it nothing to hold.
        let status = self
            .cmd()
            .args(&a)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await?;
        anyhow::ensure!(
            status.success(),
            "starting {} in {name} failed",
            argv.join(" ")
        );
        Ok(())
    }

    pub fn exec_stream(&self, name: &str, who: As, argv: &[&str]) -> std::io::Result<Child> {
        let mut a = self.exec_args(name, who, None, &[]);
        a.extend(os(argv));
        self.cmd()
            .args(a)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
    }

    /// The host end of sandbox `name`'s link, if it has one up.
    pub async fn link_addr(&self, name: &str) -> Option<Ipv4Addr> {
        let out = host("ip", &["-4", "-o", "addr", "show", "dev", &link_name(name)])
            .await
            .ok()?;
        out.split_whitespace()
            .find_map(|w| w.strip_suffix("/30")?.parse::<Ipv4Addr>().ok())
    }

    /// Gives the sandbox's namespace a link to the host, then makes sure
    /// the firewall rules are in place before any packet can leave.
    async fn net_up(&self, name: &str) -> anyhow::Result<()> {
        let _turn = self.net.lock().await;
        firewall().await?;
        let index = first_free(&used_links().await?)
            .ok_or_else(|| anyhow::anyhow!("all {LINKS} sandbox network links are in use"))?;
        let (host_ip, guest_ip) = guest_net(index);
        let link = link_name(name);
        host("ip", &["netns", "add", name]).await?;
        host(
            "ip",
            &[
                "link", "add", &link, "type", "veth", "peer", "name", "eth0", "netns", name,
            ],
        )
        .await?;
        // No IPv6 on the link, so the guest cannot reach the host over it.
        let _ = std::fs::write(format!("/proc/sys/net/ipv6/conf/{link}/disable_ipv6"), "1");
        host(
            "ip",
            &["addr", "add", &format!("{host_ip}/30"), "dev", &link],
        )
        .await?;
        host("ip", &["link", "set", &link, "up"]).await?;
        let ns = |args: &[&str]| {
            let mut a = vec!["-n", name];
            a.extend_from_slice(args);
            a.into_iter().map(str::to_owned).collect::<Vec<_>>()
        };
        for args in [
            ns(&["addr", "add", &format!("{guest_ip}/30"), "dev", "eth0"]),
            ns(&["link", "set", "eth0", "up"]),
            ns(&["link", "set", "lo", "up"]),
            ns(&["route", "add", "default", "via", &host_ip.to_string()]),
        ] {
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            host("ip", &args).await?;
        }
        Ok(())
    }

    /// With `creds`: the sandbox's link to the host as without (`net_up`,
    /// behind the host's firewall), where dine-net runs, and the guest's
    /// own namespace, whose only way out is dine-net (`gvisor_net::up`).
    async fn engine_up(&self, name: &str) -> anyhow::Result<crate::gvisor_net::Guest> {
        let plan = self.net_plan.as_ref().ok_or_else(|| {
            anyhow::anyhow!("{name}: no network settings for dine-net; it cannot boot without them")
        })?;
        self.net_up(name).await?;
        crate::gvisor_net::up(
            name,
            &crate::gvisor_net::guest_ns(name),
            &self.dir(name),
            plan,
            &public_nameservers(),
            async |a: &[&str]| host("ip", a).await,
        )
        .await
    }

    fn base_dir(&self) -> PathBuf {
        self.store
            .join("base")
            .join(crate::base::BASE.replace(':', "-"))
    }

    /// Builds the base image once: the pinned image's layers, plus one layer
    /// made by running `script` as root in a sandbox on top of them.
    pub async fn ensure_base(
        &self,
        image: &str,
        script: &str,
        builder: &str,
        progress: impl Fn(&str),
    ) -> anyhow::Result<()> {
        let base = self.base_dir();
        if base.join("ready").exists() {
            return Ok(());
        }
        progress("building the base image (first run only)");
        let _ = self.remove(builder).await;
        let _ = std::fs::remove_dir_all(&base);
        let layers = base.join("layers");
        let n = crate::oci::pull(image, &layers, &progress).await?;
        let lowers: Vec<PathBuf> = (0..n).rev().map(|i| layers.join(i.to_string())).collect();
        self.new_disk(builder, &lowers)?;
        std::fs::write(self.dir(builder).join(PLAIN), "")?;
        progress("installing the agents into the base image");
        // With dine-net, the builder's network holds no credential.
        let me = match self.creds {
            true => self.with_net(Arc::new(crate::gvisor_net::NetPlan::empty())),
            false => self.clone(),
        };
        let built = async {
            me.boot(builder, &Policy::default()).await?;
            me.exec_limited(builder, As::Root, &["sh", "-c", script], None)
                .await?;
            me.stop(builder).await
        }
        .await;
        if let Err(e) = built {
            let _ = self.remove(builder).await;
            return Err(e);
        }
        // The builder's disk becomes the top layer every sandbox shares.
        std::fs::rename(self.dir(builder).join("upper"), base.join("build"))?;
        self.remove(builder).await?;
        std::fs::write(base.join("ready"), image)?;
        Ok(())
    }
}

/// The layers of a built base, top first, as overlayfs wants them.
fn base_lowers(base: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let layers = base.join("layers");
    let mut n: Vec<usize> = std::fs::read_dir(&layers)?
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse().ok())
        .collect();
    n.sort_unstable_by(|a, b| b.cmp(a));
    let mut out = vec![base.join("build")];
    out.extend(n.into_iter().map(|i| layers.join(i.to_string())));
    Ok(out)
}

/// The cgroup a sandbox runs in, as `spec` names it, under the cgroup v2 mount.
pub fn cgroup_dir(name: &str) -> PathBuf {
    Path::new("/sys/fs/cgroup/dine").join(name)
}

/// The OCI runtime spec for a sandbox: an init that only waits, cgroup
/// limits from the policy, and the sandbox's own network namespace.
pub fn spec(name: &str, policy: &Policy, netns: &Path, resolv: &Path) -> serde_json::Value {
    serde_json::json!({
        "ociVersion": "1.0.0",
        "process": {
            "user": {"uid": 0, "gid": 0},
            "args": ["/bin/sh", "-c", INIT],
            "env": [PATH, "LANG=C.UTF-8"],
            "cwd": "/",
            "capabilities": {
                "bounding": CAPS, "effective": CAPS, "inheritable": CAPS,
                "permitted": CAPS, "ambient": CAPS,
            },
            "rlimits": [{"type": "RLIMIT_NOFILE", "hard": 1_048_576, "soft": 1_048_576}],
        },
        "root": {"path": "rootfs", "readonly": false},
        "hostname": name,
        "mounts": [
            {"destination": "/proc", "type": "proc", "source": "proc"},
            {"destination": "/dev", "type": "tmpfs", "source": "tmpfs", "options": ["nosuid", "strictatime", "mode=755", "size=65536k"]},
            {"destination": "/dev/pts", "type": "devpts", "source": "devpts", "options": ["nosuid", "noexec", "newinstance", "ptmxmode=0666", "mode=0620"]},
            {"destination": "/dev/shm", "type": "tmpfs", "source": "shm", "options": ["nosuid", "noexec", "nodev", "mode=1777", "size=65536k"]},
            {"destination": "/sys", "type": "sysfs", "source": "sysfs", "options": ["nosuid", "noexec", "nodev", "ro"]},
            {"destination": "/etc/resolv.conf", "type": "bind", "source": resolv, "options": ["rbind", "ro"]},
        ],
        "linux": {
            "namespaces": [
                {"type": "pid"}, {"type": "ipc"}, {"type": "uts"}, {"type": "mount"},
                {"type": "network", "path": netns},
            ],
            "cgroupsPath": format!("/dine/{name}"),
            "resources": {
                "memory": {"limit": u64::from(policy.memory_mib) * 1024 * 1024},
                "cpu": {"quota": i64::from(policy.cpus) * 100_000, "period": 100_000},
            },
        },
    })
}

/// The host and guest addresses of link `index`: a /30 in 198.18.0.0/16.
pub fn guest_net(index: u16) -> (Ipv4Addr, Ipv4Addr) {
    let base = u32::from(Ipv4Addr::new(198, 18, 0, 0)) + u32::from(index) * 4;
    (Ipv4Addr::from(base + 1), Ipv4Addr::from(base + 2))
}

pub fn first_free(used: &[u16]) -> Option<u16> {
    (0..LINKS).find(|i| !used.contains(i))
}

/// Links already up on the host, read from their addresses.
async fn used_links() -> anyhow::Result<Vec<u16>> {
    let out = host("ip", &["-4", "-o", "addr", "show"]).await?;
    Ok(out
        .split_whitespace()
        .filter_map(|w| w.strip_suffix("/30")?.parse::<Ipv4Addr>().ok())
        .filter_map(|ip| {
            let o = ip.octets();
            (o[0] == 198 && o[1] == 18).then(|| (u16::from(o[2]) * 256 + u16::from(o[3])) / 4)
        })
        .collect())
}

/// `dgv` and the workspace id: at most 15 bytes, as Linux wants link names.
fn link_name(sandbox: &str) -> String {
    let id = sandbox.strip_prefix("dine-").unwrap_or(sandbox);
    let tail = &id[id.len().saturating_sub(12)..];
    format!("{LINK_PREFIX}{tail}")
}

/// A rule put first in another chain: (table, chain, rule).
pub type ExtraRule = (&'static str, &'static str, Vec<String>);

/// The firewall rules: those of `DINE-GVISOR` (first in FORWARD), and the
/// (table, chain, rule) put first in other chains.
///
/// With the network audit on (`audit`), nothing a sandbox sends is
/// forwarded: its TCP is redirected to the egress proxy on the host end
/// of its link (`crate::egress::TRANSPARENT_PORT`), which logs it and
/// dials for it, and its DNS to the proxy's resolver there
/// (`crate::egress::DNS_PORT`); the rest (other UDP, ping) is dropped.
/// Redirected packets reach the host, not FORWARD, so the proxy refuses
/// the private ranges itself (`crate::egress::refused_for_gvisor`).
pub fn firewall_rules(audit: bool) -> (Vec<Vec<String>>, Vec<ExtraRule>) {
    let links = format!("{LINK_PREFIX}+");
    let mut rules: Vec<Vec<String>> = vec![
        // Replies to the guest's own connections come back; nothing else does.
        s(&[
            "-o",
            &links,
            "-m",
            "conntrack",
            "--ctstate",
            "ESTABLISHED,RELATED",
            "-j",
            "ACCEPT",
        ]),
        s(&["-o", &links, "-j", "DROP"]),
    ];
    let services: Vec<String> = crate::addrs::host_services_v4()
        .iter()
        .map(|c| format!("{}/{}", c.addr, c.bits))
        .collect();
    for r in PRIVATE
        .iter()
        .copied()
        .chain(services.iter().map(String::as_str))
    {
        rules.push(s(&["-i", &links, "-d", r, "-j", "DROP"]));
    }
    rules.push(s(&[
        "-i",
        &links,
        "-j",
        if audit { "DROP" } else { "ACCEPT" },
    ]));
    // First in each chain, so later inserts come before: the list is in
    // reverse of the order the chain ends up in.
    let mut extra = vec![
        ("filter", "FORWARD", s(&["-j", CHAIN])),
        ("filter", "INPUT", s(&["-i", &links, "-j", "DROP"])),
        (
            "nat",
            "POSTROUTING",
            s(&["-s", SUBNET, "!", "-o", &links, "-j", "MASQUERADE"]),
        ),
    ];
    if audit {
        let (tcp, dns) = (
            crate::egress::TRANSPARENT_PORT.to_string(),
            crate::egress::DNS_PORT.to_string(),
        );
        for (proto, dport, to) in [
            ("tcp", None, &tcp),
            ("udp", Some("53"), &dns),
            ("tcp", Some("53"), &dns),
        ] {
            let mut r = s(&["-i", &links, "-p", proto]);
            if let Some(d) = dport {
                r.extend(s(&["--dport", d]));
            }
            r.extend(s(&["-j", "REDIRECT", "--to-ports", to]));
            extra.push(("nat", "PREROUTING", r));
            // TCP to the machine's own addresses is not redirected (the
            // proxy would dial the host itself): it stays in INPUT, where
            // the sandbox links are dropped. After the TCP redirect in this
            // list, so before it in the chain; DNS (port 53) is left to its
            // own redirects wherever this lands among them.
            if dport.is_none() {
                extra.push((
                    "nat",
                    "PREROUTING",
                    s(&[
                        "-i",
                        &links,
                        "-p",
                        "tcp",
                        "!",
                        "--dport",
                        "53",
                        "-m",
                        "addrtype",
                        "--dst-type",
                        "LOCAL",
                        "-j",
                        "RETURN",
                    ]),
                ));
            }
        }
        for (proto, port) in [("tcp", &tcp), ("udp", &dns), ("tcp", &dns)] {
            extra.push((
                "filter",
                "INPUT",
                s(&["-i", &links, "-p", proto, "--dport", port, "-j", "ACCEPT"]),
            ));
        }
    }
    (rules, extra)
}

/// The firewall every sandbox link passes through. Rules are added only
/// when one is missing, so running sandboxes never lose them.
async fn firewall() -> anyhow::Result<()> {
    std::fs::write("/proc/sys/net/ipv4/ip_forward", "1")?;
    let (rules, extra) = firewall_rules(crate::egress::enabled_on_gvisor());
    let _ = host("iptables", &["-N", CHAIN]).await;
    let mut complete = true;
    for r in &rules {
        let mut a = vec!["-C", CHAIN];
        a.extend(r.iter().map(String::as_str));
        complete &= host("iptables", &a).await.is_ok();
    }
    // A rule of the other mode left in place: start the chain again.
    let (other, _) = firewall_rules(!crate::egress::enabled_on_gvisor());
    let stale = other.last().expect("rules");
    let mut a = vec!["-C", CHAIN];
    a.extend(stale.iter().map(String::as_str));
    complete &= host("iptables", &a).await.is_err();
    if !complete {
        host("iptables", &["-F", CHAIN]).await?;
        for r in &rules {
            let mut a = vec!["-A", CHAIN];
            a.extend(r.iter().map(String::as_str));
            host("iptables", &a).await?;
        }
    }
    // The chain runs first in FORWARD; the guest reaches no host address
    // but, with the audit, the egress proxy.
    for (table, chain, rule) in extra {
        let mut check = vec!["-t", table, "-C", chain];
        check.extend(rule.iter().map(String::as_str));
        if host("iptables", &check).await.is_err() {
            let mut add = vec!["-t", table, "-I", chain, "1"];
            add.extend(rule.iter().map(String::as_str));
            host("iptables", &add).await?;
        }
    }
    Ok(())
}

/// The public IPv4 name servers in a resolv.conf, or two public ones when
/// it lists only local or private servers, which a sandbox cannot reach.
pub fn nameservers(resolv: &str) -> Vec<Ipv4Addr> {
    let found: Vec<Ipv4Addr> = resolv
        .lines()
        .filter_map(|l| l.trim().strip_prefix("nameserver"))
        .filter_map(|v| v.trim().parse::<Ipv4Addr>().ok())
        .filter(|ip| {
            !(ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || ip.is_unspecified()
                // 100.64.0.0/10, shared address space (RFC 6598).
                || (ip.octets()[0] == 100 && ip.octets()[1] & 0xc0 == 64))
        })
        .collect();
    if found.is_empty() {
        vec![Ipv4Addr::new(1, 1, 1, 1), Ipv4Addr::new(8, 8, 8, 8)]
    } else {
        found
    }
}

/// The guest's resolv.conf without dine-net: the public servers.
fn resolv_conf() -> String {
    public_nameservers()
        .iter()
        .map(|ip| format!("nameserver {ip}\n"))
        .collect()
}

/// The host's public upstream name servers (systemd-resolved keeps the
/// real ones in its own file), else two public ones.
fn public_nameservers() -> Vec<Ipv4Addr> {
    let text = ["/run/systemd/resolve/resolv.conf", "/etc/resolv.conf"]
        .iter()
        .find_map(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default();
    nameservers(&text)
}

/// Runs a host networking or mount tool and returns its stdout.
async fn host(program: &str, args: &[&str]) -> anyhow::Result<String> {
    let mut c = Command::new(program);
    c.args(args).kill_on_drop(true).stdin(Stdio::null());
    run_capped(c, program, &os(args), Some(Duration::from_secs(30)), None).await
}

/// `DINE_RUNSC_ARGS`, split on spaces: global flags runsc gets on every call.
fn extra_args() -> Vec<String> {
    std::env::var("DINE_RUNSC_ARGS")
        .map(|v| v.split_whitespace().map(str::to_owned).collect())
        .unwrap_or_default()
}

fn path_str(p: &Path) -> String {
    p.display().to_string()
}

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}
