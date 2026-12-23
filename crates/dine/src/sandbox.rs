//! Sandbox backends: microsandbox microVMs where KVM is usable, gVisor
//! elsewhere (see `gvisor`). dined drives the `msb` and `runsc` CLIs and
//! never builds a shell string: every argument is its own argv entry.

pub use crate::gvisor::Gvisor;
use crate::policy::{NetAudit, PolicyError, Reach, SecretRule, SecretRules, restore_args};
pub use crate::units::Units;
use dine_proto::{Policy, Resize};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};

/// The unprivileged user agents run as inside every sandbox.
pub const GUEST_USER: &str = "dine";
pub const GUEST_HOME: &str = "/home/dine";
pub const GUEST_BIN: &str = "/usr/local/bin/dine-guest";

/// Output dined keeps from one msb command. Guest programs and git servers
/// can write without end, so everything past this is dropped and the
/// command is killed.
const OUTPUT_CAP: usize = 256 * 1024;

/// The two ways dined runs sandboxes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// microsandbox microVMs, on machines with KVM.
    Msb,
    /// gVisor (`runsc`), on Linux machines without KVM.
    Gvisor,
    /// A Fly.io Sprite (docs/design/sprites.md).
    Sprite,
}

/// What the machine offers for running sandboxes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Host {
    /// Linux, with `/dev/kvm` usable or not.
    Linux { kvm: bool },
    /// macOS: msb runs VMs through Hypervisor.framework; gVisor does not
    /// exist there.
    MacOs,
}

impl Host {
    /// This machine.
    pub fn here() -> Host {
        if cfg!(target_os = "macos") {
            return Host::MacOs;
        }
        let kvm = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/kvm")
            .is_ok();
        Host::Linux { kvm }
    }

    /// The most guest memory a VM may reach here, boot size and hotplug
    /// room together. On macOS, msb's libkrun keeps Hypervisor.framework's
    /// default 36-bit guest address space (64 GiB): guest RAM starts at
    /// 2 GiB and the hotplug window at the next whole GiB above it, so a
    /// VM's top address is up to its maximum plus 3 GiB, and anything past
    /// 61 GiB fails to map at boot. Linux (KVM) has no such limit here.
    pub fn guest_memory_max_mib(self) -> Option<u32> {
        match self {
            Host::MacOs => Some(61 * 1024),
            Host::Linux { .. } => None,
        }
    }
}

/// A processor family. A sandbox runs Linux for its host's own processor:
/// msb does not emulate another one, so everything put into a guest needs
/// a build for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arch {
    X86_64,
    Aarch64,
}

impl Arch {
    /// This machine's, and so its sandboxes'.
    pub fn here() -> Arch {
        match std::env::consts::ARCH {
            "aarch64" => Arch::Aarch64,
            _ => Arch::X86_64,
        }
    }
}

/// microVMs when KVM is usable or on a Mac, gVisor on Linux without KVM.
/// `DINE_BACKEND` overrides it where the choice exists.
pub fn choose_backend(env: Option<&str>, host: Host) -> Result<Kind, String> {
    match (env, host) {
        (Some("gvisor"), Host::MacOs) => {
            Err("DINE_BACKEND=gvisor: gVisor runs on Linux only, not on macOS".into())
        }
        (Some("msb"), _) => Ok(Kind::Msb),
        (Some("gvisor"), _) => Ok(Kind::Gvisor),
        (Some(other), _) => Err(format!("DINE_BACKEND={other}: use msb or gvisor")),
        (None, Host::Linux { kvm: true } | Host::MacOs) => Ok(Kind::Msb),
        (None, Host::Linux { kvm: false }) => Ok(Kind::Gvisor),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VmState {
    Running,
    Stopped,
    Missing,
}

/// Who a command runs as inside the guest.
#[derive(Clone, Copy)]
pub enum As {
    Root,
    Agent,
}

/// The sandbox backend dined uses on this machine. Both run the same guest
/// (dine-guest, the base image, the `dine` user) and differ only in how a
/// sandbox boots, keeps its disk and reaches the network.
#[derive(Clone)]
pub enum Backend {
    Msb(MsbCli),
    Gvisor(Gvisor),
    /// A Fly.io Sprite, run by the control plane for the workspaces placed
    /// there (docs/design/sprites.md); never a machine's own backend.
    Sprite(crate::sprites::backend::SpriteBackend),
}

impl Backend {
    /// Picks the backend for this machine; see `choose_backend`.
    pub fn from_env() -> Backend {
        let kind = choose_backend(std::env::var("DINE_BACKEND").ok().as_deref(), Host::here())
            .unwrap_or_else(|e| {
                tracing::error!("{e}; using msb");
                Kind::Msb
            });
        tracing::info!("sandbox backend: {kind:?}");
        match kind {
            Kind::Msb => Backend::Msb(MsbCli::from_env()),
            Kind::Gvisor => Backend::Gvisor(Gvisor::from_env()),
            Kind::Sprite => unreachable!("choose_backend never picks Sprites"),
        }
    }

    /// The same backend, with the real secret values msb needs in its
    /// environment (`host`) and the variables every program it runs in the
    /// sandbox is given (`guest`: placeholders and plain values). gVisor
    /// sandboxes get theirs from dine-net's plan (`with_net`).
    pub fn with_secrets(
        &self,
        host: Vec<(String, String)>,
        guest: Vec<(String, String)>,
    ) -> Backend {
        match self {
            Backend::Msb(m) => Backend::Msb(m.with_secrets(host, guest)),
            other => other.clone(),
        }
    }

    /// The same backend, for a gVisor sandbox whose network is dine-net's
    /// `plan` (`DINE_GVISOR_CREDS=1`). msb and Sprites take none.
    pub fn with_net(&self, plan: std::sync::Arc<crate::gvisor_net::NetPlan>) -> Backend {
        match self {
            Backend::Gvisor(g) => Backend::Gvisor(g.with_net(plan)),
            other => other.clone(),
        }
    }

    /// Whether its sandboxes' network is dine-net (gVisor with
    /// `DINE_GVISOR_CREDS=1`).
    pub fn net_engine(&self) -> bool {
        matches!(self, Backend::Gvisor(g) if g.creds())
    }

    /// Refuses credentials of policy `p` (from `vault`) this backend cannot
    /// keep out of the sandbox; `check` refuses the rest.
    pub fn check_credentials(
        &self,
        p: &Policy,
        vault: &[crate::vault::Credential],
    ) -> Result<(), PolicyError> {
        match self.net_engine() {
            true => crate::policy::net_secrets(p, vault).map(|_| ()),
            false => Ok(()),
        }
    }

    /// The same backend, sending the sandbox's traffic through the egress
    /// proxy (`MsbCli::with_audit`).
    pub fn with_audit(&self, audit: &NetAudit) -> Backend {
        match self {
            Backend::Msb(m) => Backend::Msb(m.with_audit(Some(audit))),
            other => other.clone(),
        }
    }

    /// The host end of a gVisor sandbox's network link, where the egress
    /// proxy takes its traffic. None for msb.
    pub async fn link_addr(&self, name: &str) -> Option<std::net::Ipv4Addr> {
        match self {
            Backend::Msb(_) | Backend::Sprite(_) => None,
            Backend::Gvisor(g) => g.link_addr(name).await,
        }
    }

    /// Refuses a policy this backend cannot enforce.
    pub fn check(&self, p: &Policy) -> Result<(), PolicyError> {
        crate::policy::fleet_check(p)?;
        match self {
            Backend::Msb(_) => Ok(()),
            Backend::Gvisor(g) => crate::policy::gvisor_check(p, g.creds()),
            Backend::Sprite(_) => crate::policy::sprite_check(p),
        }
    }

    /// What a new sandbox gets when its creator does not choose.
    pub fn default_credentials(
        &self,
        vault: &[crate::vault::Credential],
        sign_ins: &[&str],
    ) -> crate::policy::DefaultCredentials {
        match self {
            Backend::Msb(_) => crate::policy::default_credentials(vault, sign_ins),
            // dine-net: those it can serve.
            Backend::Gvisor(g) if g.creds() => {
                let served: Vec<crate::vault::Credential> = vault
                    .iter()
                    .filter(|c| crate::policy::net_serves(c))
                    .cloned()
                    .collect();
                crate::policy::default_credentials(&served, sign_ins)
            }
            Backend::Gvisor(_) | Backend::Sprite(_) => crate::policy::DefaultCredentials {
                granted: Vec::new(),
                notes: Vec::new(),
            },
        }
    }

    pub async fn state(&self, name: &str) -> anyhow::Result<VmState> {
        match self {
            Backend::Msb(m) => m.state(name).await,
            Backend::Gvisor(g) => g.state(name).await,
            Backend::Sprite(s) => s.state(name).await,
        }
    }

    /// Boots a new sandbox from the base image with `policy`, on msb from
    /// `own` instead when given: the machine's own image, the base with its
    /// owner's setup script run in it (`crate::own_image`).
    /// `credential_hosts`: see `policy::credential_hosts`; `lan_hosts`: the
    /// machine's (see `MachineSettings`), reachable on TCP 443; `audit`:
    /// where its traffic is logged, when the network audit is on.
    pub async fn create_from_base(
        &self,
        name: &str,
        own: Option<&str>,
        policy: &Policy,
        credential_hosts: Vec<String>,
        lan_hosts: &[String],
        audit: Option<NetAudit>,
    ) -> anyhow::Result<()> {
        match self {
            Backend::Msb(m) => {
                let m = &m.with_audit(audit.as_ref());
                let reach = reach(policy, credential_hosts, lan_hosts, audit).await;
                m.restore(
                    own.unwrap_or(crate::base::BASE),
                    name,
                    policy.memory_mib,
                    &restore_args(policy, &reach),
                )
                .await
            }
            Backend::Gvisor(g) => g.create_from_base(name, policy).await,
            Backend::Sprite(s) => {
                let (image, recipe) = crate::base::for_sprite();
                s.create_from_base(name, policy.memory_mib, image, &recipe)
                    .await
            }
        }
    }

    /// Boots a stopped sandbox again from its own disk with `policy`, when
    /// the backend can. msb cannot: its VMs fix their flags at creation, so
    /// it answers false and the caller rebuilds through a snapshot.
    pub async fn rebuild_in_place(&self, name: &str, policy: &Policy) -> anyhow::Result<bool> {
        match self {
            Backend::Msb(_) => Ok(false),
            Backend::Gvisor(g) => g.rebuild_in_place(name, policy).await.map(|()| true),
            Backend::Sprite(_) => {
                anyhow::bail!("a Sprite cannot be rebuilt with a new policy yet")
            }
        }
    }

    /// Boots a new sandbox from a snapshot of another one's disk (msb only).
    pub async fn restore(
        &self,
        snapshot: &str,
        name: &str,
        policy: &Policy,
        credential_hosts: Vec<String>,
        lan_hosts: &[String],
        audit: Option<NetAudit>,
    ) -> anyhow::Result<()> {
        let m = &self.msb_only()?.with_audit(audit.as_ref());
        let reach = reach(policy, credential_hosts, lan_hosts, audit).await;
        m.restore(
            snapshot,
            name,
            policy.memory_mib,
            &restore_args(policy, &reach),
        )
        .await
    }

    /// What a VM fresh from a restore needs first: its secrets, the whole
    /// machine as its boot maxima so later CPU and memory changes apply
    /// live, and for a new sandbox a disk grown to `grow_disk` MiB. One
    /// restart sets them all; the VM it boots gets a unit sized for
    /// `memory_mib`. gVisor needs none of them.
    pub async fn after_restore(
        &self,
        name: &str,
        memory_mib: u32,
        secrets: &[String],
        boot_max: (u32, u32),
        grow_disk: Option<u32>,
    ) -> anyhow::Result<()> {
        match self {
            Backend::Msb(m) => {
                m.modify(
                    name,
                    &Modify {
                        resize: Resize {
                            disk_mib: grow_disk,
                            ..Resize::default()
                        },
                        boot_max: Some(boot_max),
                        secrets,
                        restart: Some(memory_mib),
                    },
                )
                .await
            }
            Backend::Gvisor(_) | Backend::Sprite(_) => Ok(()),
        }
    }

    /// The secret rules msb holds for the sandbox. gVisor sandboxes get no
    /// credentials (`policy::gvisor_check`), so there is nothing: `None`.
    pub async fn secret_rules(&self, name: &str) -> anyhow::Result<Option<HeldRules>> {
        match self {
            Backend::Msb(m) => m.secret_rules(name).await.map(Some),
            Backend::Gvisor(_) | Backend::Sprite(_) => Ok(None),
        }
    }

    /// Applies sizes with `msb modify` (msb only; gVisor takes them on a rebuild).
    pub async fn modify(&self, name: &str, m: &Modify<'_>) -> anyhow::Result<()> {
        self.msb_only()?.modify(name, m).await
    }

    /// The CPUs and MiB a running sandbox can reach without a restart.
    /// gVisor applies limits only when it restarts.
    pub async fn boot_max(&self, name: &str) -> anyhow::Result<Option<(u32, u32)>> {
        match self {
            Backend::Msb(m) => m.boot_max(name).await,
            Backend::Gvisor(_) | Backend::Sprite(_) => Ok(None),
        }
    }

    pub fn kind(&self) -> Kind {
        match self {
            Backend::Msb(_) => Kind::Msb,
            Backend::Gvisor(_) => Kind::Gvisor,
            Backend::Sprite(_) => Kind::Sprite,
        }
    }

    /// Where the backend keeps sandbox `name`: its disk, logs and snapshots.
    pub fn sandbox_dir(&self, name: &str) -> PathBuf {
        self.disk_dir().join("sandboxes").join(name)
    }

    /// Where microsandbox keeps its VMs: `MSB_HOME`, by default
    /// `~/.microsandbox`.
    pub fn msb_home() -> PathBuf {
        std::env::var_os("MSB_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| "/".into()))
                    .join(".microsandbox")
            })
    }

    /// Where sandbox disks live, for the free space a disk can grow into.
    pub fn disk_dir(&self) -> PathBuf {
        match self {
            Backend::Msb(_) => Backend::msb_home(),
            Backend::Gvisor(g) => g.store().to_path_buf(),
            // Nothing of a Sprite is on this machine.
            Backend::Sprite(_) => PathBuf::from("/nonexistent/dine-sprites"),
        }
    }

    /// What a failure log holds besides the error: the journal of `unit`
    /// (the one the failed command ran in) and the end of sandbox `name`'s
    /// own logs, read even when the VM never booted.
    pub async fn failure_context(&self, name: &str, unit: Option<&str>) -> crate::failure::Context {
        let (units, logs) = match self {
            Backend::Msb(m) => {
                let dir = self.disk_dir().join("sandboxes").join(name).join("logs");
                (
                    &m.units,
                    vec![dir.join("runtime.log"), dir.join("kernel.log")],
                )
            }
            Backend::Gvisor(g) => (g.units(), vec![g.dir(name).join("runsc.log")]),
            Backend::Sprite(_) => {
                return crate::failure::Context {
                    sections: Vec::new(),
                };
            }
        };
        let mut sections = Vec::new();
        if let Some(u) = unit {
            sections.push((format!("journal of {u}"), units.journal(u).await));
        }
        sections.extend(logs.iter().map(|p| crate::failure::tail_section(p)));
        crate::failure::Context { sections }
    }

    pub async fn snapshot(&self, sandbox: &str, group: &str, member: &str) -> anyhow::Result<()> {
        self.msb_only()?.snapshot(sandbox, group, member).await
    }

    pub async fn snapshot_exists(&self, reference: &str) -> anyhow::Result<bool> {
        self.msb_only()?.snapshot_exists(reference).await
    }

    pub async fn remove_snapshot(&self, reference: &str) -> anyhow::Result<()> {
        self.msb_only()?.remove_snapshot(reference).await
    }

    fn msb_only(&self) -> anyhow::Result<&MsbCli> {
        match self {
            Backend::Msb(m) => Ok(m),
            Backend::Gvisor(_) => {
                anyhow::bail!("gVisor sandboxes keep their disk and use no snapshots")
            }
            Backend::Sprite(_) => anyhow::bail!("Sprites use no msb snapshots"),
        }
    }

    /// Boots a stopped sandbox of `memory_mib` again, in its own unit.
    pub async fn start(&self, name: &str, memory_mib: u32) -> anyhow::Result<()> {
        match self {
            Backend::Msb(m) => m.start(name, memory_mib).await,
            Backend::Gvisor(g) => g.start(name, memory_mib).await,
            Backend::Sprite(s) => s.start(name).await,
        }
    }

    /// See `Units::protect_host_services`.
    pub async fn protect_host_services(&self) {
        match self {
            Backend::Msb(m) => m.units.protect_host_services().await,
            Backend::Gvisor(g) => g.units().protect_host_services().await,
            Backend::Sprite(_) => {}
        }
    }

    /// Moves a running VM that is not in a unit of its own (booted by an
    /// older dined) into one, without restarting it. gVisor sandboxes are
    /// left where they are until their next boot.
    pub async fn adopt(&self, name: &str, memory_mib: u32) -> anyhow::Result<bool> {
        match self {
            Backend::Msb(m) => m.units.adopt(name, memory_mib).await,
            Backend::Gvisor(_) | Backend::Sprite(_) => Ok(false),
        }
    }

    /// Sets a running sandbox's unit for `memory_mib` of guest memory, for
    /// a size that changes live. gVisor applies sizes only when it boots.
    pub async fn set_unit_memory(&self, name: &str, memory_mib: u32) -> anyhow::Result<()> {
        match self {
            Backend::Msb(m) => m.units.set_memory(name, memory_mib).await,
            Backend::Gvisor(_) | Backend::Sprite(_) => Ok(()),
        }
    }

    pub async fn stop(&self, name: &str) -> anyhow::Result<()> {
        match self {
            Backend::Msb(m) => m.stop(name).await,
            Backend::Gvisor(g) => g.stop(name).await,
            Backend::Sprite(s) => s.stop(name).await,
        }
    }

    pub async fn remove(&self, name: &str) -> anyhow::Result<()> {
        match self {
            Backend::Msb(m) => m.remove(name).await,
            Backend::Gvisor(g) => g.remove(name).await,
            Backend::Sprite(s) => s.remove(name).await,
        }
    }

    pub async fn copy_in(&self, host: &Path, name: &str, guest: &str) -> anyhow::Result<()> {
        match self {
            Backend::Msb(m) => m.copy_in(host, name, guest).await,
            Backend::Sprite(s) => s.copy_in(host, name, guest).await,
            Backend::Gvisor(_) => {
                // Written next to the target and renamed over it, so a running
                // copy of the old binary never sees a half-written file.
                let bytes = tokio::fs::read(host).await?;
                self.exec_input(
                    name,
                    As::Root,
                    &[
                        "sh",
                        "-c",
                        "cat > \"$1.new\" && mv -f \"$1.new\" \"$1\"",
                        "sh",
                        guest,
                    ],
                    &bytes,
                )
                .await
            }
        }
    }

    /// Runs a command to completion and returns its stdout. Never waits
    /// past `GUEST_EXEC_DEADLINE`: what runs in a guest is the guest's, and
    /// a guest that never answers must not hold dined up for good.
    pub async fn exec(&self, name: &str, who: As, argv: &[&str]) -> anyhow::Result<String> {
        self.exec_limited(name, who, argv, Some(GUEST_EXEC_DEADLINE))
            .await
    }

    pub async fn exec_limited(
        &self,
        name: &str,
        who: As,
        argv: &[&str],
        timeout: Option<Duration>,
    ) -> anyhow::Result<String> {
        match self {
            Backend::Msb(m) => m.exec_limited(name, who, argv, timeout).await,
            Backend::Gvisor(g) => g.exec_limited(name, who, argv, timeout).await,
            Backend::Sprite(s) => s.exec_limited(name, who, argv, timeout).await,
        }
    }

    /// Starts a job in the guest that outlives dined.
    pub async fn exec_detached(
        &self,
        name: &str,
        who: As,
        cwd: &str,
        argv: &[String],
    ) -> anyhow::Result<String> {
        match self {
            Backend::Msb(m) => m.exec_detached(name, who, cwd, argv).await,
            Backend::Gvisor(g) => g
                .exec_detached(name, who, cwd, argv)
                .await
                .map(|()| String::new()),
            Backend::Sprite(s) => s.exec_detached(name, who, cwd, argv).await,
        }
    }

    /// Runs a command with `input` on its stdin and waits for it to succeed.
    pub async fn exec_input(
        &self,
        name: &str,
        who: As,
        argv: &[&str],
        input: &[u8],
    ) -> anyhow::Result<()> {
        match self {
            // The command holds the VM's gate (`MsbCli::up`) until it ends.
            Backend::Msb(m) => m.exec_input(name, who, argv, input).await,
            _ => feed(self.exec_stream(name, who, argv).await?, name, argv, input).await,
        }
    }

    /// A byte-faithful pipe to a command in the guest, for attach and tunnels.
    pub async fn exec_stream(&self, name: &str, who: As, argv: &[&str]) -> std::io::Result<Child> {
        match self {
            Backend::Msb(m) => m.exec_stream(name, who, argv).await,
            Backend::Gvisor(g) => g.exec_stream(name, who, argv),
            Backend::Sprite(s) => s.exec_stream(name, who, argv).await,
        }
    }
}

/// One `msb modify`: new sizes, boot maxima, secrets, and whether msb may
/// restart the VM to apply them.
#[derive(Debug, Default)]
pub struct Modify<'a> {
    pub resize: Resize,
    /// The most CPUs and MiB later changes can reach live. Only a boot sets
    /// them, so they take effect with `restart` or on the next start.
    pub boot_max: Option<(u32, u32)>,
    /// `--secret` and `--env` flags from `policy::secret_args`.
    pub secrets: &'a [String],
    /// `Some(guest MiB)`: msb may restart the VM to apply the change. The
    /// new VM boots in a unit of its own sized for that memory.
    pub restart: Option<u32>,
}

/// The longest dined waits to learn whether a VM runs before a command in
/// it (`MsbCli::up`).
const UP_WAIT: Duration = Duration::from_secs(20);

/// What msb is given for a saved secret rule dined no longer makes, so a
/// boot never fails on it (`MsbCli::gone_secrets`). Not a credential: it
/// grants nothing wherever msb puts it.
pub const GONE_SECRET: &str = "dine-no-longer-granted";

/// Given to every program dined runs in a sandbox. msb swaps a secret's
/// value in only on a connection to an address its own DNS answer bound to
/// the secret's host, until that answer's TTL runs out, and decides once
/// when the connection opens (microsandbox v0.7.15, `secret_host_allowed`).
/// Bun, which Claude Code is built on, keeps a lookup 30 seconds whatever
/// its TTL, so a connection it opened after the TTL ran out sent the bare
/// placeholder for as long as it stayed open ("401 Invalid bearer token").
/// 0: Bun looks each address up again, so msb binds it again.
pub const BUN_DNS_TTL: &str = "BUN_CONFIG_DNS_TIME_TO_LIVE_SECONDS=0";

/// What msb holds for a sandbox's secrets (see `MsbCli::secret_rules`).
#[derive(Debug, Default)]
pub struct HeldRules {
    /// Saved: what the next start boots with.
    pub saved: SecretRules,
    /// What the running VM booted with; `None` when it does not run.
    pub active: Option<SecretRules>,
}

#[derive(serde::Deserialize)]
struct InspectRules {
    status: String,
    #[serde(default)]
    config: Option<RulesConfig>,
    #[serde(default)]
    active_config: Option<RulesConfig>,
}

#[derive(serde::Deserialize)]
struct RulesConfig {
    #[serde(default)]
    env: Vec<RulesEnv>,
    #[serde(default)]
    network: Option<RulesNetwork>,
}

#[derive(serde::Deserialize)]
struct RulesEnv {
    key: String,
    value: String,
}

#[derive(serde::Deserialize)]
struct RulesNetwork {
    #[serde(default)]
    secrets: Option<RulesSecrets>,
}

#[derive(serde::Deserialize)]
struct RulesSecrets {
    #[serde(default)]
    secrets: Vec<RulesSecret>,
}

/// One secret entry, without its value, source or placeholder.
#[derive(serde::Deserialize)]
struct RulesSecret {
    env_var: String,
    #[serde(default)]
    allowed_hosts: Vec<RulesHost>,
    #[serde(default)]
    substitution: Option<RulesSubstitution>,
    #[serde(default)]
    passthrough_hosts: Vec<RulesHost>,
}

/// msb's host pattern: `{"exact": h}`, `{"wildcard": "*.h"}` or `"any"`.
#[derive(serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
enum RulesHost {
    #[serde(alias = "Exact")]
    Exact(String),
    #[serde(alias = "Wildcard")]
    Wildcard(String),
    #[serde(alias = "Any")]
    Any,
}

impl RulesHost {
    fn text(self) -> String {
        match self {
            RulesHost::Exact(h) | RulesHost::Wildcard(h) => h,
            RulesHost::Any => "*".into(),
        }
    }
}

#[derive(serde::Deserialize)]
struct RulesSubstitution {
    #[serde(default = "yes")]
    headers: bool,
    #[serde(default)]
    header_fields: Vec<String>,
    #[serde(default)]
    query: bool,
    #[serde(default)]
    body: bool,
}

fn yes() -> bool {
    true
}

impl RulesConfig {
    fn rules(self) -> SecretRules {
        let secrets: Vec<SecretRule> = self
            .network
            .and_then(|n| n.secrets)
            .map(|s| s.secrets)
            .unwrap_or_default()
            .into_iter()
            .map(|s| {
                let sub = s.substitution.unwrap_or(RulesSubstitution {
                    headers: true,
                    header_fields: vec![],
                    query: false,
                    body: false,
                });
                SecretRule {
                    name: s.env_var,
                    hosts: s.allowed_hosts.into_iter().map(RulesHost::text).collect(),
                    headers: sub.header_fields,
                    passthrough: s
                        .passthrough_hosts
                        .into_iter()
                        .map(RulesHost::text)
                        .collect(),
                    other: !sub.headers || sub.query || sub.body,
                }
            })
            .collect();
        // Every variable: `SecretRules::holds` tells dine's from msb's own.
        let env = self.env.into_iter().map(|e| (e.key, e.value)).collect();
        SecretRules { secrets, env }
    }
}

/// Sandbox `name`'s gate, one per sandbox for every `MsbCli` of this
/// process: a command run in it holds it shared (`MsbCli::up`), a stop,
/// boot or removal of its VM alone (`MsbCli::alone`).
fn gate(name: &str) -> std::sync::Arc<tokio::sync::RwLock<()>> {
    type Gates = std::sync::Mutex<
        std::collections::HashMap<String, std::sync::Arc<tokio::sync::RwLock<()>>>,
    >;
    static GATES: std::sync::OnceLock<Gates> = std::sync::OnceLock::new();
    GATES
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .entry(name.to_owned())
        .or_default()
        .clone()
}

#[derive(Clone)]
pub struct MsbCli {
    bin: PathBuf,
    /// Where the VMs it boots live: each in its own unit (see `units`).
    units: Units,
    /// Real credential values for the sandbox's `--secret` entries. msb reads
    /// them from its own environment whenever it may boot the sandbox.
    env: Vec<(String, String)>,
    /// The variables the sandbox was granted (each holding its placeholder,
    /// or a plain value), given with `-e` to every program run in it. msb's
    /// saved `--env` reached the first agent but not those launched later
    /// in the same sandbox, which then had no sign-in.
    guest_env: Vec<(String, String)>,
}

impl MsbCli {
    pub fn from_env() -> MsbCli {
        MsbCli {
            bin: std::env::var_os("DINE_MSB")
                .map(PathBuf::from)
                .unwrap_or_else(|| "msb".into()),
            units: Units::from_env(),
            env: Vec::new(),
            guest_env: Vec::new(),
        }
    }

    /// Whether sandbox `name`'s VM runs, before anything is run in it.
    /// msb boots a stopped (or crashed) sandbox to `exec` or `cp` into it:
    /// outside its unit, past admission, and failing on any secret rule it
    /// has no value for. A boot is dined's own to make (`start`, `restore`,
    /// `modify`), so a command in a VM that does not run is refused here
    /// instead, and the watchdog or a start brings the VM back.
    /// Asked each time: a VM that crashed a moment ago must not be booted
    /// by the next command.
    ///
    /// The returned guard holds the sandbox's gate (`gate`) shared: the
    /// caller keeps it until msb has run the command, so no stop or boot
    /// of dined's comes between this check and msb's own. Before, a stop
    /// that came between them was followed by the command booting the VM
    /// again.
    async fn up(
        &self,
        name: &str,
        timeout: Option<Duration>,
    ) -> std::io::Result<tokio::sync::OwnedRwLockReadGuard<()>> {
        let timeout = timeout.unwrap_or(UP_WAIT).min(UP_WAIT);
        let Ok(held) = tokio::time::timeout(timeout, gate(name).read_owned()).await else {
            return Err(std::io::Error::other(format!(
                "{name} is being started or stopped: try again in a moment"
            )));
        };
        match self.state_within(name, Some(timeout)).await {
            Ok(VmState::Running) => Ok(held),
            Ok(_) => Err(std::io::Error::other(format!(
                "{name} is not running: start it first"
            ))),
            Err(e) => Err(std::io::Error::other(format!("{name}: {e:#}"))),
        }
    }

    /// Holds sandbox `name`'s gate alone, for a stop, boot or removal of
    /// its VM: it waits for every command run in it to end (`up`).
    async fn alone(&self, name: &str) -> tokio::sync::OwnedRwLockWriteGuard<()> {
        gate(name).write_owned().await
    }

    /// A backend that runs another program as `msb`, for tests.
    pub fn with_bin(bin: impl Into<PathBuf>) -> MsbCli {
        MsbCli {
            bin: bin.into(),
            units: Units::Inline,
            env: Vec::new(),
            guest_env: Vec::new(),
        }
    }

    /// The same backend, placing the VMs it boots with `units`.
    pub fn with_units(&self, units: Units) -> MsbCli {
        MsbCli {
            units,
            ..self.clone()
        }
    }

    /// The same backend, with the secrets a sandbox's policy grants: their
    /// real values for msb (`host`) and the variables its programs get
    /// (`guest`).
    pub fn with_secrets(
        &self,
        host: Vec<(String, String)>,
        guest: Vec<(String, String)>,
    ) -> MsbCli {
        MsbCli {
            env: host,
            guest_env: guest,
            ..self.clone()
        }
    }

    /// The same backend, with what msb needs to send a sandbox's traffic
    /// through the egress proxy (`policy::NetAudit::env`), if it does.
    pub fn with_audit(&self, audit: Option<&NetAudit>) -> MsbCli {
        let mut m = self.clone();
        // A VM made without the audit gets none of it, whatever its
        // record held before.
        m.env
            .retain(|(k, _)| !crate::policy::NetAudit::VARS.contains(&k.as_str()));
        if let Some(a) = audit {
            m.env.extend(a.env());
        }
        m
    }

    fn cmd(&self) -> Command {
        let mut c = Command::new(&self.bin);
        c.kill_on_drop(true)
            .stdin(Stdio::null())
            .envs(self.env.iter().map(|(k, v)| (k, v)));
        c
    }

    /// A command that may boot sandbox `name`'s VM: it runs in a new unit
    /// of that sandbox's, sized for `memory_mib`, so the VM never lands in
    /// dined's.
    /// With the name of the unit it runs in, if any.
    fn boot_cmd(&self, name: &str, memory_mib: u32) -> (Command, Option<String>) {
        let (mut c, unit) = self.units.command(name, memory_mib, &self.bin);
        c.kill_on_drop(true)
            .stdin(Stdio::null())
            .envs(self.env.iter().map(|(k, v)| (k, v)));
        (c, unit)
    }

    async fn run_boot(
        &self,
        name: &str,
        memory_mib: u32,
        args: &[OsString],
    ) -> anyhow::Result<String> {
        let (mut c, unit) = self.boot_cmd(name, memory_mib);
        c.args(args);
        run_capped(c, "msb", args, None, unit).await
    }

    async fn run(&self, args: &[OsString]) -> anyhow::Result<String> {
        self.run_limited(args, None).await
    }

    /// `run_limited` for a command run in a VM (`exec`, `cp`), which ends
    /// with dined (`tied`): one that was starting when dined died never
    /// boots a VM that went down meanwhile.
    async fn run_in(&self, args: &[OsString], timeout: Option<Duration>) -> anyhow::Result<String> {
        let mut c = self.cmd();
        c.args(args);
        crate::tied::tie(&mut c);
        run_capped(c, "msb", args, timeout, None).await
    }

    async fn run_limited(
        &self,
        args: &[OsString],
        timeout: Option<Duration>,
    ) -> anyhow::Result<String> {
        let mut c = self.cmd();
        c.args(args);
        run_capped(c, "msb", args, timeout, None).await
    }

    pub async fn state(&self, name: &str) -> anyhow::Result<VmState> {
        self.state_within(name, None).await
    }

    async fn state_within(&self, name: &str, timeout: Option<Duration>) -> anyhow::Result<VmState> {
        #[derive(serde::Deserialize)]
        struct Row {
            name: String,
            status: String,
        }
        let rows: Vec<Row> = serde_json::from_str(
            &self
                .run_limited(&os(&["ls", "--format", "json"]), timeout)
                .await?,
        )?;
        Ok(match rows.into_iter().find(|r| r.name == name) {
            None => VmState::Missing,
            Some(r) if r.status.eq_ignore_ascii_case("running") => VmState::Running,
            Some(_) => VmState::Stopped,
        })
    }

    pub async fn snapshot_exists(&self, reference: &str) -> anyhow::Result<bool> {
        Ok(self
            .run(&os(&["snapshot", "inspect", reference]))
            .await
            .is_ok())
    }

    pub async fn create(
        &self,
        name: &str,
        image: &str,
        memory: &str,
        cpus: u32,
        disk_mib: u32,
    ) -> anyhow::Result<()> {
        let mib = memory
            .strip_suffix('G')
            .and_then(|g| g.parse::<u32>().ok())
            .map_or(1024, |g| g * 1024);
        let _alone = self.alone(name).await;
        self.run_boot(
            name,
            mib,
            &os(&[
                "create",
                "-q",
                "--name",
                name,
                "-m",
                memory,
                "-c",
                &cpus.to_string(),
                "--root-disk",
                &format!("{disk_mib}M"),
                image,
            ]),
        )
        .await
        .map(drop)
    }

    /// Boots a new sandbox of `memory_mib` from a snapshot. `flags` come
    /// from `policy::restore_args`.
    ///
    /// A snapshot of a VM's disk records the guest path of each folder the
    /// VM had mounted, and msb refuses to restore it unless each one is
    /// mounted again. The sandbox's policy is the whole list of its mounts:
    /// one the snapshot recorded that the policy no longer has was taken
    /// out (`dine unmount`), so `--allow-missing-resources` lets msb boot
    /// without it. For a disk snapshot, the only kind dine makes, that
    /// waives only this check: msb inherits nothing from the old VM and
    /// applies each `-v` as given (microsandbox v0.7.15,
    /// `require_recorded_mounts`). Each host folder is checked by dine
    /// before (`check_mounts`). A full snapshot (`--full`, with memory)
    /// would also drop a `-v` whose folder is missing: never restore one
    /// with this flag.
    pub async fn restore(
        &self,
        snapshot: &str,
        name: &str,
        memory_mib: u32,
        flags: &[String],
    ) -> anyhow::Result<()> {
        let mut a = os(&["restore", "-q", "--allow-missing-resources", "--name", name]);
        a.extend(flags.iter().map(OsString::from));
        a.push(snapshot.into());
        let _alone = self.alone(name).await;
        self.run_boot(name, memory_mib, &a).await.map(drop)
    }

    /// Changes a sandbox with `msb modify`. msb answers in JSON and may apply
    /// nothing while exiting 0 (a change that needs a restart it may not
    /// do), so anything short of `applied` is an error with msb's reasons.
    pub async fn modify(&self, name: &str, m: &Modify<'_>) -> anyhow::Result<()> {
        let mut a = os(&["modify", name, "--format", "json"]);
        let r = &m.resize;
        if let Some(c) = r.cpus {
            a.extend(os(&["-c", &c.to_string()]));
        }
        if let Some(mib) = r.memory_mib {
            a.extend(os(&["-m", &format!("{mib}M")]));
        }
        if let Some(mib) = r.disk_mib {
            a.extend(os(&["--root-disk", &format!("{mib}M")]));
        }
        if let Some((cpus, mib)) = m.boot_max {
            a.extend(os(&[
                "--max-cpus",
                &cpus.to_string(),
                "--max-memory",
                &format!("{mib}M"),
            ]));
        }
        a.extend(m.secrets.iter().map(OsString::from));
        if m.restart.is_some() {
            a.push("--restart".into());
        }
        let (mut c, unit) = match m.restart {
            Some(mib) => {
                let gone = self.gone_secrets(name).await;
                let (mut c, unit) = self.boot_cmd(name, mib);
                c.envs(gone);
                (c, unit)
            }
            None => (self.cmd(), None),
        };
        c.args(&a);
        // A restart stops the VM and boots it again.
        let _alone = match m.restart {
            Some(_) => Some(self.alone(name).await),
            None => None,
        };
        let ran = run_raw(c, "msb", &a, None, unit).await;
        #[derive(serde::Deserialize)]
        struct Change {
            #[serde(default)]
            reason: Option<String>,
        }
        #[derive(serde::Deserialize)]
        struct Conflict {
            message: String,
        }
        #[derive(serde::Deserialize)]
        struct Plan {
            applied: bool,
            #[serde(default)]
            conflicts: Vec<Conflict>,
            #[serde(default)]
            changes: Vec<Change>,
        }
        let plan: Plan = serde_json::from_slice(&ran.output.out).map_err(|_| {
            ran.failure(match &ran.ended {
                Ok(status) => format!("{}, without a plan", crate::failure::ended(*status)),
                Err(why) => why.clone(),
            })
        })?;
        if plan.applied {
            return Ok(());
        }
        let why: Vec<String> = plan
            .conflicts
            .into_iter()
            .map(|c| c.message)
            .chain(plan.changes.into_iter().filter_map(|c| c.reason))
            .collect();
        anyhow::bail!("msb did not apply the change: {}", why.join("; "))
    }

    /// The CPUs and MiB a running VM can reach without a restart, from the
    /// maxima it booted with. `None` when it is not running.
    pub async fn boot_max(&self, name: &str) -> anyhow::Result<Option<(u32, u32)>> {
        #[derive(serde::Deserialize)]
        struct Res {
            max_cpus: u32,
            max_memory_mib: u32,
        }
        #[derive(serde::Deserialize)]
        struct Config {
            resources: Res,
        }
        #[derive(serde::Deserialize)]
        struct Inspect {
            status: String,
            active_config: Option<Config>,
        }
        let i: Inspect = serde_json::from_str(
            &self
                .run(&os(&["inspect", name, "--format", "json"]))
                .await?,
        )?;
        Ok(match i.active_config {
            Some(c) if i.status.eq_ignore_ascii_case("running") => {
                Some((c.resources.max_cpus, c.resources.max_memory_mib))
            }
            _ => None,
        })
    }

    /// The secret rules msb holds for a sandbox: saved for its next start,
    /// and those its VM booted with while it runs. Only names, hosts and
    /// substitution are read; no value or source ever is.
    pub async fn secret_rules(&self, name: &str) -> anyhow::Result<HeldRules> {
        let out = self
            .run(&os(&["inspect", name, "--format", "json"]))
            .await?;
        // serde's message can quote the answer, which holds placeholders.
        let i: InspectRules = serde_json::from_str(&out).map_err(|e| {
            anyhow::anyhow!(
                "msb inspect {name}: unexpected answer ({:?} at line {}, column {})",
                e.classify(),
                e.line(),
                e.column()
            )
        })?;
        let running = i.status.eq_ignore_ascii_case("running");
        Ok(HeldRules {
            saved: i.config.map(RulesConfig::rules).unwrap_or_default(),
            active: i.active_config.filter(|_| running).map(RulesConfig::rules),
        })
    }

    pub async fn snapshot(&self, sandbox: &str, group: &str, member: &str) -> anyhow::Result<()> {
        self.run(&os(&[
            "snapshot",
            "create",
            "-q",
            member,
            "--sandbox",
            sandbox,
            "--group",
            group,
        ]))
        .await
        .map(drop)
    }

    pub async fn remove_snapshot(&self, reference: &str) -> anyhow::Result<()> {
        // No `-q`: msb 0.7.15's `snapshot rm`, `start` and `rm` print no
        // error under it, so a failure would say nothing.
        self.run(&os(&["snapshot", "rm", reference]))
            .await
            .map(drop)
    }

    /// Boots a stopped sandbox of `memory_mib` again.
    pub async fn start(&self, name: &str, memory_mib: u32) -> anyhow::Result<()> {
        let gone = self.gone_secrets(name).await;
        let _alone = self.alone(name).await;
        let (mut c, unit) = self.boot_cmd(name, memory_mib);
        let a = os(&["start", name]);
        c.envs(gone).args(&a);
        run_capped(c, "msb", &a, None, unit).await.map(drop)
    }

    /// A value for each rule sandbox `name`'s saved config names that this
    /// backend has none for: a rule dined no longer makes (its credential
    /// revoked, renamed, re-connected under another variable, or named so
    /// by an older dined). msb reads every saved rule's value from its
    /// environment before it boots a VM and refuses the boot when one is
    /// missing, which left a sandbox unstartable. The value is
    /// [`GONE_SECRET`], no credential: dined drops the rule itself before a
    /// start (`rules_to_save`); this keeps any boot from failing on one
    /// left behind.
    async fn gone_secrets(&self, name: &str) -> Vec<(String, String)> {
        let Ok(held) = self.secret_rules(name).await else {
            return Vec::new();
        };
        held.saved
            .secrets
            .iter()
            .filter(|s| !self.env.iter().any(|(k, _)| *k == s.name))
            .map(|s| {
                tracing::warn!(
                    "{name}: its config names secret {} that dine no longer gives; it boots with no value for it",
                    s.name
                );
                (s.name.clone(), GONE_SECRET.to_owned())
            })
            .collect()
    }

    pub async fn stop(&self, name: &str) -> anyhow::Result<()> {
        let _alone = self.alone(name).await;
        self.run(&os(&["stop", "-q", name])).await.map(drop)
    }

    pub async fn remove(&self, name: &str) -> anyhow::Result<()> {
        let _alone = self.alone(name).await;
        self.run(&os(&["rm", "--force", name])).await.map(drop)
    }

    pub async fn copy_in(&self, host: &Path, name: &str, guest: &str) -> anyhow::Result<()> {
        let _up = Box::pin(self.up(name, None)).await?;
        let args = vec![
            "cp".into(),
            "-q".into(),
            host.as_os_str().to_owned(),
            format!("{name}:{guest}").into(),
        ];
        self.run_in(&args, None).await.map(drop)
    }

    fn exec_args(&self, name: &str, who: As, cwd: Option<&str>, extra: &[&str]) -> Vec<OsString> {
        let mut a = os(&["exec", "-q"]);
        a.extend(os(extra));
        if let As::Agent = who {
            a.extend(os(&[
                "-u",
                GUEST_USER,
                "-e",
                &format!("HOME={GUEST_HOME}"),
                "-e",
                &format!("USER={GUEST_USER}"),
            ]));
        }
        a.extend(os(&["-e", "LANG=C.UTF-8", "-e", BUN_DNS_TTL]));
        for (k, v) in &self.guest_env {
            a.extend(["-e".into(), format!("{k}={v}").into()]);
        }
        if let Some(cwd) = cwd {
            a.extend(os(&["-w", cwd]));
        }
        a.push(name.into());
        a.push("--".into());
        a
    }

    /// Runs a command to completion and returns its stdout. Never waits
    /// past `GUEST_EXEC_DEADLINE`: what runs in a guest is the guest's, and
    /// a guest that never answers must not hold dined up for good.
    pub async fn exec(&self, name: &str, who: As, argv: &[&str]) -> anyhow::Result<String> {
        self.exec_limited(name, who, argv, Some(GUEST_EXEC_DEADLINE))
            .await
    }

    pub async fn exec_limited(
        &self,
        name: &str,
        who: As,
        argv: &[&str],
        timeout: Option<Duration>,
    ) -> anyhow::Result<String> {
        let _up = Box::pin(self.up(name, timeout)).await?;
        let mut a = self.exec_args(name, who, None, &["--no-tty"]);
        a.extend(os(argv));
        self.run_in(&a, timeout).await
    }

    /// Starts a runtime-owned job that outlives dined.
    pub async fn exec_detached(
        &self,
        name: &str,
        who: As,
        cwd: &str,
        argv: &[String],
    ) -> anyhow::Result<String> {
        let _up = Box::pin(self.up(name, None)).await?;
        let mut a = self.exec_args(name, who, Some(cwd), &["-d"]);
        a.extend(argv.iter().map(OsString::from));
        Ok(self.run_in(&a, None).await?.trim().to_owned())
    }

    /// `msb metrics --follow`: one JSON line per running sandbox every
    /// `every`, read from msb's shared-memory metrics (`usage::msb_metric`).
    pub fn metrics_follow(&self, every: std::time::Duration) -> std::io::Result<Child> {
        self.cmd()
            .args(["metrics", "--follow", "--interval"])
            .arg(format!("{}ms", every.as_millis()))
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
    }

    /// A byte-faithful pipe to a command in the guest, for attach and tunnels.
    /// The gate (`up`) is held until msb has started: a stream may last
    /// for hours, and a stop must not wait for it.
    pub async fn exec_stream(&self, name: &str, who: As, argv: &[&str]) -> std::io::Result<Child> {
        let _up = Box::pin(self.up(name, None)).await?;
        self.stream(name, who, argv).await
    }

    /// Runs a command with `input` on its stdin, holding the gate (`up`)
    /// until it ends: a file written into the VM, which a stop or removal
    /// waits for. Before, the gate went at the start, and a removal could
    /// come while the file was being written.
    pub async fn exec_input(
        &self,
        name: &str,
        who: As,
        argv: &[&str],
        input: &[u8],
    ) -> anyhow::Result<()> {
        let _up = Box::pin(self.up(name, None)).await?;
        feed(self.stream(name, who, argv).await?, name, argv, input).await
    }

    async fn stream(&self, name: &str, who: As, argv: &[&str]) -> std::io::Result<Child> {
        let mut a = self.exec_args(name, who, None, &["--stream"]);
        a.extend(os(argv));
        let mut c = self.cmd();
        c.args(a)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        crate::tied::tie(&mut c);
        crate::tied::spawn(c).await
    }
}

/// Writes `input` to `child`'s stdin and waits for it to succeed.
async fn feed(mut child: Child, name: &str, argv: &[&str], input: &[u8]) -> anyhow::Result<()> {
    use tokio::io::AsyncWriteExt;
    let mut stdin = child.stdin.take().expect("piped");
    stdin.write_all(input).await?;
    drop(stdin);
    let status = child.wait().await?;
    anyhow::ensure!(status.success(), "{} failed in {name}", argv.join(" "));
    Ok(())
}

/// Runs a backend command to completion and returns its stdout. `program`
/// and the first of `args` name it in errors. Output past `OUTPUT_CAP` or a
/// passed `timeout` kills it. Any failure is a `failure::CommandFailure`
/// with the exact command and all it printed; `unit` is the systemd unit
/// it runs in, when it boots a VM in one.
pub(crate) async fn run_capped(
    cmd: Command,
    program: &str,
    args: &[OsString],
    timeout: Option<Duration>,
    unit: Option<String>,
) -> anyhow::Result<String> {
    let ran = run_raw(cmd, program, args, timeout, unit).await;
    match ran.ended {
        Ok(status) if status.success() => Ok(String::from_utf8_lossy(&ran.output.out).into_owned()),
        Ok(status) => Err(ran.failure(crate::failure::ended(status)).into()),
        Err(ref why) => Err(ran.failure(why.clone()).into()),
    }
}

/// A command that ran: how it ended (or why it never did) and what it printed.
pub(crate) struct Ran {
    what: String,
    program: OsString,
    argv: Vec<OsString>,
    unit: Option<String>,
    ended: Result<std::process::ExitStatus, String>,
    output: Output,
}

impl Ran {
    fn failure(&self, ended: String) -> crate::failure::CommandFailure {
        crate::failure::CommandFailure::new(
            self.what.clone(),
            &self.program,
            &self.argv,
            ended,
            &self.output.out,
            &self.output.err,
            self.unit.clone(),
        )
    }
}

/// Runs `cmd` to completion, keeping all it prints up to `OUTPUT_CAP`.
async fn run_raw(
    mut cmd: Command,
    program: &str,
    args: &[OsString],
    timeout: Option<Duration>,
    unit: Option<String>,
) -> Ran {
    let mut ran = Ran {
        what: match args.first() {
            Some(a) => format!("{program} {}", a.to_string_lossy()),
            None => program.to_owned(),
        },
        program: cmd.as_std().get_program().to_owned(),
        argv: cmd.as_std().get_args().map(ToOwned::to_owned).collect(),
        unit,
        ended: Err(String::new()),
        output: Output::default(),
    };
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = match crate::tied::spawn(cmd).await {
        Ok(c) => c,
        Err(e) => {
            ran.ended = Err(format!("did not start: {e}"));
            return ran;
        }
    };
    let work = collect(&mut child, &mut ran.output);
    let result = match timeout {
        Some(t) => tokio::time::timeout(t, work)
            .await
            .unwrap_or_else(|_| Err(anyhow::anyhow!("timed out after {t:?}"))),
        None => work.await,
    };
    ran.ended = match result {
        Ok(status) => Ok(status),
        Err(e) => {
            let _ = child.kill().await;
            Err(e.to_string())
        }
    };
    ran
}

/// What a command printed so far.
#[derive(Default)]
struct Output {
    out: Vec<u8>,
    err: Vec<u8>,
}

/// Reads stdout and stderr together into `o` until the child exits, and
/// returns how it ended. Fails as soon as either passes `OUTPUT_CAP`, so
/// the caller can kill the child; `o` keeps what came before.
async fn collect(child: &mut Child, o: &mut Output) -> anyhow::Result<std::process::ExitStatus> {
    let mut out = child.stdout.take().expect("piped");
    let mut err = child.stderr.take().expect("piped");
    let (mut ob, mut eb) = ([0u8; 8192], [0u8; 8192]);
    let (mut o_done, mut e_done) = (false, false);
    while !(o_done && e_done) {
        tokio::select! {
            r = out.read(&mut ob), if !o_done => match r? {
                0 => o_done = true,
                n => o.out.extend_from_slice(&ob[..n]),
            },
            r = err.read(&mut eb), if !e_done => match r? {
                0 => e_done = true,
                n => o.err.extend_from_slice(&eb[..n]),
            },
        }
        if o.out.len() > OUTPUT_CAP || o.err.len() > OUTPUT_CAP {
            anyhow::bail!("wrote more than {OUTPUT_CAP} bytes and was stopped");
        }
    }
    Ok(child.wait().await?)
}

/// The longest any command dined runs in a guest may take, unless its
/// caller gives a shorter limit.
pub const GUEST_EXEC_DEADLINE: Duration = Duration::from_secs(30 * 60);

pub(crate) fn os(v: &[&str]) -> Vec<OsString> {
    v.iter().map(OsString::from).collect()
}

/// What a sandbox with `policy` may reach beyond its own rules: the
/// machine's LAN hosts, and with an allowlist only those it names or needs
/// (`needed`: its credentials' hosts and model servers).
async fn reach(
    policy: &Policy,
    needed: Vec<String>,
    lan_hosts: &[String],
    audit: Option<NetAudit>,
) -> Reach {
    let mut lan = Vec::new();
    let mut listed_lan = Vec::new();
    let withheld = crate::policy::withheld_hosts(lan_hosts, &needed);
    // Denied by name, as withheld hosts are; never on a LAN.
    let minting = crate::policy::minting_hosts(&needed);
    for host in lan_hosts.iter().filter(|h| !withheld.contains(h)) {
        let found = resolve_lan_hosts(std::slice::from_ref(host)).await;
        let named = |h: &String| h.eq_ignore_ascii_case(host);
        if policy.network.allow.iter().any(named) || needed.iter().any(named) {
            listed_lan.extend(found.iter().copied());
        }
        lan.extend(found);
    }
    Reach {
        lan: crate::policy::lan_addrs(lan),
        listed_lan: crate::policy::lan_addrs(listed_lan),
        credential_hosts: needed,
        withheld: withheld.into_iter().chain(minting).collect(),
        audit,
        own: crate::addrs::own(),
    }
}

/// The private addresses `hosts` resolve to on this machine. A host that
/// does not resolve in a few seconds is left out, so a sandbox never waits
/// on the local network to boot.
async fn resolve_lan_hosts(hosts: &[String]) -> Vec<std::net::IpAddr> {
    let mut found = Vec::new();
    for host in hosts {
        let lookup = tokio::net::lookup_host((host.as_str(), 443));
        match tokio::time::timeout(std::time::Duration::from_secs(3), lookup).await {
            Ok(Ok(addrs)) => found.extend(addrs.map(|a| a.ip())),
            Ok(Err(e)) => tracing::warn!(host, "LAN host did not resolve: {e}"),
            Err(_) => tracing::warn!(host, "LAN host did not resolve in 3 s"),
        }
    }
    crate::policy::lan_addrs(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// msb boots a stopped VM to run a command in it. A command dined
    /// checked while the VM ran (`MsbCli::up`) and msb ran only after a
    /// stop must not boot it again: the stop waits for the command. Here
    /// the stand-in msb holds the command between dined's check and its
    /// own until the stop had its chance. Before, the stop went ahead and
    /// the command booted the VM it had just stopped: a stopped sandbox
    /// ran again on its own (stopped_start, chaos, chrome_profiles).
    #[tokio::test]
    async fn a_command_checked_before_a_stop_never_boots_the_vm_after_it() {
        let dir = std::env::temp_dir().join(format!("dine-msb-gate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("msb");
        std::fs::write(
            &bin,
            r#"#!/bin/sh
d=$(dirname "$0")
case "$1" in
ls) printf '[{"name":"sb","status":"%s"}]' "$(cat "$d/state")" ;;
exec)
	touch "$d/exec-started"
	while [ ! -e "$d/go" ]; do sleep 0.01; done
	[ "$(cat "$d/state")" = running ] || { touch "$d/booted"; echo running >"$d/state"; } ;;
stop) echo stopped >"$d/state" ;;
esac
"#,
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(dir.join("state"), "running").unwrap();
        let msb = MsbCli::with_bin(&bin);
        let exec = tokio::spawn({
            let msb = msb.clone();
            async move { msb.exec("sb", As::Root, &["true"]).await }
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !dir.join("exec-started").exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "the command never ran"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let mut stop = tokio::spawn({
            let msb = msb.clone();
            async move { msb.stop("sb").await }
        });
        // The stop's chance: it ends now, or it waits for the command.
        let early = tokio::time::timeout(Duration::from_secs(1), &mut stop).await;
        std::fs::write(dir.join("go"), "").unwrap();
        exec.await.unwrap().unwrap();
        match early {
            Ok(r) => r,
            Err(_) => stop.await,
        }
        .unwrap()
        .unwrap();
        assert!(!dir.join("booted").exists(), "the command booted the VM");
        assert_eq!(
            std::fs::read_to_string(dir.join("state")).unwrap().trim(),
            "stopped"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
