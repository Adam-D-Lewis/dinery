//! Running the fleet's own relay on a host, with dine alone:
//! `dine relay enable` installs n0's iroh-relay release build at the
//! version dine's iroh uses (checked against a pinned SHA-256), writes its
//! config and a systemd user unit, and turns on dined's access check;
//! `dine relay check` says what works and which dine command fixes the
//! rest. The relay is a process of its own that owns port 443, so a stuck
//! or restarting dined cannot take it down, and `enable` never installs a
//! relay binary that could not bind its ports. See docs/relay.md.

use crate::paths::Paths;
use crate::units::program;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// The iroh-relay version: the same as the iroh crate's (Cargo.lock).
pub const VERSION: &str = "1.4.1";

/// SHA-256 of n0's release tarballs, as GitHub records them.
const SHA256: &[(&str, &str)] = &[
    (
        "x86_64",
        "75254641e3fad7fcbac6dee4d485556fbe06ef708340a9d8810469270ba626b8",
    ),
    (
        "aarch64",
        "3fc0c2d67c1cd66250bf82f3e2f17a985b7081a3d272186bad9d63e3f2347b38",
    ),
];

/// Where dined answers the relay's access checks by default.
pub const ACCESS_PORT: u16 = 7436;

const TEMPLATE: &str = include_str!("relay_host/iroh-relay.toml");
const UNIT: &str = "dine-relay.service";
/// Connect AWS's callback, a process of its own (`connect_callback::run`).
const CALLBACK_UNIT: &str = "dine-connect-callback.service";
/// The front an earlier dine put on port 443, taken away by `enable`.
const OLD_FRONT_UNIT: &str = "dine-relay-front.service";
const DROPIN: &str = "dined.service.d/relay-access.conf";
/// systemd holds the access check's port and passes it to dined, so the
/// port is never free for another local user while dined restarts.
const ACCESS_SOCKET: &str = "dine-relay-access.socket";
/// CAP_NET_BIND_SERVICE.
const BIND_CAP: u32 = 10;

/// The files the relay is made of on this host.
pub struct Layout {
    dir: PathBuf,
    units: PathBuf,
}

impl Layout {
    pub fn from(paths: &Paths) -> Layout {
        Layout::at(&paths.data)
    }
    /// The relay's files for dined's data directory `data`.
    fn at(data: &Path) -> Layout {
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| "/".into()))
                    .join(".config")
            });
        Layout {
            dir: data.join("relay"),
            units: config.join("systemd/user"),
        }
    }
    pub fn bin(&self) -> PathBuf {
        self.dir.join("iroh-relay")
    }
    /// A relay binary `enable` fetched that may not bind ports 80 and 443
    /// yet: it waits here, the running relay untouched, until it may.
    fn pending_bin(&self) -> PathBuf {
        self.dir.join("iroh-relay.new")
    }
    /// Connect AWS's callback: a copy of dine of its own.
    fn callback_bin(&self) -> PathBuf {
        self.dir.join("dine-connect-callback")
    }
    fn callback_unit(&self) -> PathBuf {
        self.units.join(CALLBACK_UNIT)
    }
    fn old_front_unit(&self) -> PathBuf {
        self.units.join(OLD_FRONT_UNIT)
    }
    fn config(&self) -> PathBuf {
        self.dir.join("iroh-relay.toml")
    }
    fn certs(&self) -> PathBuf {
        self.dir.join("certs")
    }
    fn unit(&self) -> PathBuf {
        self.units.join(UNIT)
    }
    fn dropin(&self) -> PathBuf {
        self.units.join(DROPIN)
    }
    fn access_socket(&self) -> PathBuf {
        self.units.join(ACCESS_SOCKET)
    }
}

/// A DNS name: letters, digits, dashes and dots, with a dot in it.
pub fn check_host(host: &str) -> anyhow::Result<()> {
    let ok = host.len() <= 253
        && host.contains('.')
        && host.split('.').all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        });
    if !ok {
        anyhow::bail!("{host:?} is not a DNS name such as relay.example.com");
    }
    Ok(())
}

fn check_contact(contact: &str) -> anyhow::Result<()> {
    let ok = contact.split_once('@').is_some_and(|(user, domain)| {
        !user.is_empty()
            && check_host(domain).is_ok()
            && user
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
    });
    if !ok {
        anyhow::bail!("{contact:?} is not an email address for Let's Encrypt");
    }
    Ok(())
}

fn render_config(host: &str, contact: &str, port: u16, certs: &Path) -> String {
    TEMPLATE
        .replace("@HOST@", host)
        .replace("@CONTACT@", contact)
        .replace("@PORT@", &port.to_string())
        .replace("@CERTS@", &certs.display().to_string())
}

fn render_unit(bin: &Path, config: &Path) -> String {
    format!(
        "# dine's relay, a process of its own so a stuck dined cannot take it\n\
         # down. Written by `dine relay enable`. See docs/relay.md.\n\
         [Unit]\n\
         Description=dine relay (iroh-relay {VERSION}, fleet members only)\n\
         After=network-online.target {ACCESS_SOCKET}\n\
         Requires={ACCESS_SOCKET}\n\n\
         [Service]\n\
         ExecStart={} --config-path {}\n\
         Environment=RUST_LOG=info\n\
         LimitNOFILE=65536\n\
         Restart=always\n\
         RestartSec=2\n\n\
         [Install]\n\
         WantedBy=default.target\n",
        bin.display(),
        config.display()
    )
}

fn render_callback_unit(bin: &Path, dir: &Path, host: &str) -> String {
    format!(
        "# Connect AWS's public callback on TCP {port}: leaves each stack's report\n\
         # for dined. A process of its own, so a dined restart or upgrade never\n\
         # stops it. Written by `dine relay enable`. See docs/relay.md.\n\
         [Unit]\n\
         Description=dine connect callback (TCP {port})\n\
         After=network-online.target\n\n\
         [Service]\n\
         ExecStart={} relay callback --listen [::]:{port} --dir {} --host {host}\n\
         LimitNOFILE=65536\n\
         Restart=always\n\
         RestartSec=1\n\n\
         [Install]\n\
         WantedBy=default.target\n",
        bin.display(),
        dir.display(),
        port = crate::connect_callback::PORT,
    )
}

/// Copies this dine to `dest` for the callback, a file of its own that an
/// upgrade of dine neither replaces nor restarts. Whether it changed.
fn install_callback_bin(dest: &Path) -> anyhow::Result<bool> {
    let me = std::fs::read(std::env::current_exe()?)?;
    if std::fs::read(dest).is_ok_and(|b| b == me) {
        return Ok(false);
    }
    let staged = dest.with_extension("new");
    std::fs::write(&staged, &me)?;
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755))?;
    std::fs::rename(&staged, dest)?;
    Ok(true)
}

fn render_dropin(port: u16) -> String {
    format!(
        "# Written by `dine relay enable`: dined answers the relay's access checks,\n\
         # on the port {ACCESS_SOCKET} holds.\n\
         [Unit]\n\
         Requires={ACCESS_SOCKET}\n\
         After={ACCESS_SOCKET}\n\n\
         [Service]\n\
         Sockets={ACCESS_SOCKET}\n\
         Environment=DINE_RELAY_ACCESS=127.0.0.1:{port}\n"
    )
}

fn render_access_socket(port: u16) -> String {
    format!(
        "# Written by `dine relay enable`: the relay's access check, on a port\n\
         # systemd holds while dined restarts, so nobody else can answer it.\n\
         [Unit]\n\
         Description=dine: the relay's access check (127.0.0.1:{port})\n\n\
         [Socket]\n\
         ListenStream=127.0.0.1:{port}\n\
         FileDescriptorName=relay-access\n\
         Service=dined.service\n\n\
         [Install]\n\
         WantedBy=sockets.target\n"
    )
}

fn systemctl(args: &[&str]) -> anyhow::Result<String> {
    let out = Command::new(program("DINE_SYSTEMCTL", "systemctl"))
        .arg("--user")
        .args(args)
        .output()
        .map_err(|e| anyhow::anyhow!("could not run systemctl: {e}"))?;
    if !out.status.success() && args[0] != "is-active" {
        anyhow::bail!(
            "systemctl --user {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// Restarts the relay, which drops every connection on it; each key that
/// reconnects is asked about again (`relay_access::drop_departed`).
pub fn restart_relay() -> anyhow::Result<()> {
    systemctl(&["restart", UNIT]).map(|_| ())
}

fn loginctl(args: &[&str]) -> Option<String> {
    let out = Command::new(program("DINE_LOGINCTL", "loginctl"))
        .args(args)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn write(path: &Path, text: &str) -> anyhow::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    crate::fsutil::write_private(path, text.as_bytes())?;
    Ok(())
}

/// The pinned iroh-relay for this machine, its SHA-256 checked.
/// `DINE_RELAY_TARBALL` names a copy of the release tarball to use instead
/// of downloading it, and `DINE_RELAY_BIN` a binary to take unchecked
/// (tests only). `dir` holds the unpacking.
async fn relay_binary(dir: &Path) -> anyhow::Result<Vec<u8>> {
    std::fs::create_dir_all(dir)?;
    if let Some(given) = std::env::var_os("DINE_RELAY_BIN") {
        return Ok(std::fs::read(given)?);
    }
    let arch = std::env::consts::ARCH;
    let Some((_, sum)) = SHA256.iter().find(|(a, _)| *a == arch) else {
        anyhow::bail!("no pinned iroh-relay build for {arch}");
    };
    let name = format!("iroh-relay-v{VERSION}-{arch}-unknown-linux-musl.tar.gz");
    let url = format!("https://github.com/n0-computer/iroh/releases/download/v{VERSION}/{name}");
    // A copy fetched by other means, for hosts that cannot reach GitHub:
    // it is checked against the same pinned SHA-256.
    let bytes = match std::env::var_os("DINE_RELAY_TARBALL") {
        Some(f) => std::fs::read(f)?,
        None => download(&url).await?,
    };
    let got: String = Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if got != *sum {
        anyhow::bail!("{name} has SHA-256 {got}, not the pinned {sum}; nothing installed");
    }
    let tarball = dir.join(".iroh-relay.tar.gz");
    std::fs::write(&tarball, &bytes)?;
    let unpack = dir.join(".unpack");
    let _ = std::fs::remove_dir_all(&unpack);
    std::fs::create_dir_all(&unpack)?;
    let ok = Command::new("tar")
        .arg("xzf")
        .arg(&tarball)
        .arg("-C")
        .arg(&unpack)
        .arg("./iroh-relay")
        .status()?
        .success();
    let _ = std::fs::remove_file(&tarball);
    if !ok {
        anyhow::bail!("could not unpack {name}");
    }
    let bin = std::fs::read(unpack.join("iroh-relay"));
    let _ = std::fs::remove_dir_all(&unpack);
    Ok(bin?)
}

/// Writes `bytes` to `dest` as an executable, by renaming into place.
fn put_executable(dest: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let staged = dest.with_extension("staged");
    std::fs::write(&staged, bytes)?;
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755))?;
    std::fs::rename(&staged, dest)?;
    Ok(())
}

/// Downloads and checks the pinned iroh-relay into `dir` and returns the
/// binary's path (`dine relay fetch`, tests/common/relay.rs).
pub async fn fetch(dir: &Path) -> anyhow::Result<PathBuf> {
    let dest = dir.join("iroh-relay");
    put_executable(&dest, &relay_binary(dir).await?)?;
    Ok(dest)
}

/// Puts the pinned relay binary where the relay runs it, only if it may
/// bind ports 80 and 443 there; true when the file changed. The same build
/// already in place is kept as it is, file capability included. A new one
/// that may not bind them waits in `pending_bin` and `enable` stops,
/// before anything is written or restarted, with the command that lets it.
async fn install_relay_bin(l: &Layout) -> anyhow::Result<bool> {
    let want = relay_binary(&l.dir).await?;
    let (bin, pending) = (l.bin(), l.pending_bin());
    if std::fs::read(&bin).is_ok_and(|b| b == want) {
        let _ = std::fs::remove_file(&pending);
        refuse_unless_it_may_bind(&bin)?;
        return Ok(false);
    }
    // A pending copy of this build keeps whatever capability root gave it.
    if !std::fs::read(&pending).is_ok_and(|b| b == want) {
        put_executable(&pending, &want)?;
    }
    refuse_unless_it_may_bind(&pending)?;
    // A rename keeps the file, and so its capability.
    std::fs::rename(&pending, &bin)?;
    Ok(true)
}

/// Lets `bin` bind ports 80 and 443 if it may not yet: as root by giving
/// it the capability, else by asking `sudo -n` (never a prompt) to run
/// `dine relay allow-ports` on it. Refuses, loudly and with the command,
/// when neither works, so no relay is ever left unable to start.
fn refuse_unless_it_may_bind(bin: &Path) -> anyhow::Result<()> {
    if may_bind_ports(bin) {
        return Ok(());
    }
    let exe = std::env::current_exe()?;
    let granted = Command::new(program("DINE_SUDO", "sudo"))
        .arg("-n")
        .arg(&exe)
        .args(["relay", "allow-ports"])
        .arg(bin)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if granted && may_bind_ports(bin) {
        println!(
            "{} may bind ports 80 and 443 (granted with sudo)",
            bin.display()
        );
        return Ok(());
    }
    anyhow::bail!(
        "the relay binary {b} may not bind ports 80 and 443 as this user, so the relay \
         could not start; nothing was changed and the running relay is untouched. Let it, \
         once, then run dine relay enable again:\n  sudo {e} relay allow-ports {b}",
        b = bin.display(),
        e = std::env::current_exe()?.display(),
    )
}

/// Whether the relay, run from `bin` as this user, may bind ports 80 and 443.
fn may_bind_ports(bin: &Path) -> bool {
    rustix::process::geteuid().is_root() || ports_open_to_all() || may_bind(bin)
}

/// Whether this host lets any user bind ports 80 and up.
/// `DINE_UNPRIVILEGED_PORT_START` names a file to read instead (tests).
fn ports_open_to_all() -> bool {
    let f = std::env::var_os("DINE_UNPRIVILEGED_PORT_START")
        .unwrap_or_else(|| "/proc/sys/net/ipv4/ip_unprivileged_port_start".into());
    std::fs::read_to_string(f)
        .ok()
        .and_then(|s| s.trim().parse::<u16>().ok())
        .is_some_and(|p| p <= 80)
}

async fn download(url: &str) -> anyhow::Result<Vec<u8>> {
    let client = reqwest::Client::builder()
        .tls_backend_preconfigured(crate::push::tls_config()?)
        .redirect(reqwest::redirect::Policy::custom(|a| {
            match a.url().scheme() == "https" && a.previous().len() < 5 {
                true => a.follow(),
                false => a.stop(),
            }
        }))
        .timeout(Duration::from_secs(120))
        .build()?;
    let resp = client.get(url).send().await?.error_for_status()?;
    Ok(resp.bytes().await?.to_vec())
}

/// Writes `text` to `path`; whether it changed.
fn write_if_new(path: &Path, text: &str) -> anyhow::Result<bool> {
    if std::fs::read_to_string(path).is_ok_and(|t| t == text) {
        return Ok(false);
    }
    write(path, text)?;
    Ok(true)
}

/// Sets the relay up on this host and starts it. Port 443 stays the
/// relay's: a relay binary that could not bind it is never put in place,
/// and the relay is restarted only when its binary or config changed.
/// `aws_callback` also serves Connect AWS's callback on TCP 7843 of every
/// address: the one dine listener that answers the internet on purpose, so
/// only when the owner asks; without it, one an earlier enable left goes.
pub async fn enable(
    paths: &Paths,
    host: &str,
    contact: &str,
    port: u16,
    aws_callback: bool,
) -> anyhow::Result<()> {
    check_host(host)?;
    check_contact(contact)?;
    let l = Layout::from(paths);
    // First, before anything is written: a binary the relay could not run.
    let mut relay_changed = install_relay_bin(&l).await?;
    std::fs::create_dir_all(l.certs())?;
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(l.certs(), std::fs::Permissions::from_mode(0o700))?;
    relay_changed |= write_if_new(&l.config(), &render_config(host, contact, port, &l.certs()))?;
    relay_changed |= write_if_new(&l.unit(), &render_unit(&l.bin(), &l.config()))?;
    let callback_dir = paths.data.join("connect-callback");
    let mut callback_changed = false;
    if aws_callback {
        callback_changed |= install_callback_bin(&l.callback_bin())?;
        callback_changed |= write_if_new(
            &l.callback_unit(),
            &render_callback_unit(&l.callback_bin(), &callback_dir, host),
        )?;
    } else if l.callback_unit().exists() {
        let _ = systemctl(&["disable", "--now", CALLBACK_UNIT]);
        std::fs::remove_file(l.callback_unit())?;
        let _ = std::fs::remove_file(l.callback_bin());
    }
    write(&l.dropin(), &render_dropin(port))?;
    write(&l.access_socket(), &render_access_socket(port))?;
    systemctl(&["daemon-reload"])?;
    // Started by dined's restart below, which requires it: an older dined
    // may still hold the port itself until then.
    systemctl(&["enable", ACCESS_SOCKET])?;
    // A front an earlier dine put on 443 lets go of it first.
    if l.old_front_unit().exists() {
        let _ = systemctl(&["disable", "--now", OLD_FRONT_UNIT]);
        std::fs::remove_file(l.old_front_unit())?;
        let _ = std::fs::remove_file(l.dir.join("dine-relay-front"));
        systemctl(&["daemon-reload"])?;
        relay_changed = true;
    }
    // dined first, onto the port systemd now holds; then the relay, which
    // asks it.
    systemctl(&["restart", "dined.service"])?;
    systemctl(&["enable", "--now", UNIT])?;
    if relay_changed {
        systemctl(&["restart", UNIT])?;
    }
    if aws_callback {
        systemctl(&["enable", "--now", CALLBACK_UNIT])?;
        if callback_changed {
            systemctl(&["restart", CALLBACK_UNIT])?;
        }
    }
    // User services keep running after logout and start at boot.
    if loginctl(&["enable-linger"]).is_none() {
        println!("Could not turn on lingering; `dine relay check` says what to do.");
    }
    println!("dine relay: iroh-relay {VERSION} on https://{host}, fleet members only.");
    if aws_callback {
        println!(
            "Open TCP {} too: Connect AWS's callback. Add it to the fleet's outside check (.github/exposure.toml).",
            crate::connect_callback::PORT
        );
    }
    println!("Next: `dine relay check` until all is ok, then `dine relay set https://{host}`.");
    Ok(())
}

/// Stops the relay and dined's access check.
pub fn disable(paths: &Paths) -> anyhow::Result<()> {
    let l = Layout::from(paths);
    let _ = systemctl(&["disable", "--now", CALLBACK_UNIT]);
    let _ = systemctl(&["disable", "--now", OLD_FRONT_UNIT]);
    let _ = systemctl(&["disable", "--now", UNIT]);
    let _ = systemctl(&["disable", "--now", ACCESS_SOCKET]);
    for f in [
        l.callback_unit(),
        l.old_front_unit(),
        l.unit(),
        l.dropin(),
        l.access_socket(),
    ] {
        match std::fs::remove_file(&f) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    systemctl(&["daemon-reload"])?;
    systemctl(&["restart", "dined.service"])?;
    println!("dine relay: stopped. Move the fleet first if it still uses it: dine relay reset");
    Ok(())
}

/// Lets the installed relay binary bind ports 80 and 443 as this user, by
/// giving that one file CAP_NET_BIND_SERVICE. Root only.
pub fn allow_ports(bin: &Path) -> anyhow::Result<()> {
    if !rustix::process::geteuid().is_root() {
        anyhow::bail!(
            "binding ports 80 and 443 needs root once: sudo {} relay allow-ports {}",
            std::env::current_exe()?.display(),
            bin.display()
        );
    }
    if !matches!(
        bin.file_name().and_then(|n| n.to_str()),
        Some("iroh-relay" | "iroh-relay.new")
    ) {
        anyhow::bail!("{} is not dine's iroh-relay", bin.display());
    }
    // VFS_CAP_REVISION_2 with the effective bit, CAP_NET_BIND_SERVICE
    // permitted, nothing inheritable.
    let mut cap = Vec::with_capacity(20);
    cap.extend((0x0200_0000u32 | 1).to_le_bytes());
    cap.extend((1u32 << BIND_CAP).to_le_bytes());
    cap.extend(0u32.to_le_bytes());
    cap.extend(0u32.to_le_bytes());
    cap.extend(0u32.to_le_bytes());
    rustix::fs::setxattr(
        bin,
        "security.capability",
        &cap,
        rustix::fs::XattrFlags::empty(),
    )?;
    println!("{} may bind ports 80 and 443", bin.display());
    Ok(())
}

/// Whether `bin` holds CAP_NET_BIND_SERVICE as a file capability.
fn may_bind(bin: &Path) -> bool {
    let mut buf = [0u8; 24];
    let Ok(n) = rustix::fs::getxattr(bin, "security.capability", &mut buf) else {
        return false;
    };
    n >= 12 && {
        let permitted = u32::from_le_bytes(buf[4..8].try_into().unwrap());
        permitted & (1 << BIND_CAP) != 0 && buf[0] & 1 == 1
    }
}

/// One line of `dine relay check`.
struct Report {
    all_ok: bool,
}

impl Report {
    fn line(&mut self, ok: bool, what: &str, detail: &str, fix: &str) {
        self.all_ok &= ok;
        match ok {
            true => println!("ok       {what}: {detail}"),
            false => println!("MISSING  {what}: {detail}\n         fix: {fix}"),
        }
    }
}

const HTTPS_PUBLIC: &str = "https_bind_addr = \"[::]:443\"";

/// `value` of `key = "value"` in the relay's config.
/// The relay's host name as `dine relay enable` set it on this host, with
/// dined's data directory `data`.
pub fn configured_host(data: &Path) -> Option<String> {
    let text = std::fs::read_to_string(data.join("relay").join("iroh-relay.toml")).ok()?;
    config_value(&text, "hostname").filter(|h| check_host(h).is_ok())
}

fn config_value(text: &str, key: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let (k, v) = l.split_once('=')?;
        (k.trim() == key).then(|| v.trim().trim_matches('"').to_owned())
    })
}

/// Prints what works and what is missing; true when nothing is.
pub async fn check(paths: &Paths) -> anyhow::Result<bool> {
    let l = Layout::from(paths);
    let mut r = Report { all_ok: true };
    let enable = "dine relay enable --host relay.example.com --contact you@example.com";
    let config = std::fs::read_to_string(l.config()).ok();
    let (host, port) = match &config {
        Some(c) => (
            config_value(c, "hostname").unwrap_or_default(),
            config_value(c, "url")
                .and_then(|u| u.split(':').nth(2)?.split('/').next()?.parse::<u16>().ok())
                .unwrap_or(ACCESS_PORT),
        ),
        None => {
            r.line(false, "relay config", "not set up on this host", enable);
            return Ok(false);
        }
    };
    let enable = format!("dine relay enable --host {host} --contact <email>");

    let version = Command::new(l.bin())
        .arg("--version")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_default();
    r.line(
        version.ends_with(VERSION),
        "relay binary",
        &format!(
            "{} ({})",
            l.bin().display(),
            if version.is_empty() {
                "missing"
            } else {
                &version
            }
        ),
        &enable,
    );
    r.line(true, "relay config", &l.config().display().to_string(), "");

    let active = systemctl(&["is-active", UNIT]).unwrap_or_default();
    r.line(
        active == "active",
        UNIT,
        &active,
        &format!("{enable}; its log: journalctl --user -u {UNIT}"),
    );

    r.line(
        config
            .as_deref()
            .is_some_and(|c| c.lines().any(|l| l.trim() == HTTPS_PUBLIC)),
        "relay on port 443",
        "iroh-relay's own HTTPS listens on [::]:443",
        &enable,
    );

    let sock = systemctl(&["is-active", ACCESS_SOCKET]).unwrap_or_default();
    r.line(
        sock == "active",
        ACCESS_SOCKET,
        &format!("{sock} (systemd holds the port dined answers the relay on, so nobody else can)"),
        &enable,
    );

    if l.callback_unit().exists() {
        let cb = systemctl(&["is-active", CALLBACK_UNIT]).unwrap_or_default();
        r.line(
            cb == "active",
            CALLBACK_UNIT,
            &format!(
                "{cb} (TCP {}, Connect AWS's callback)",
                crate::connect_callback::PORT
            ),
            &format!("{enable} --aws-callback; its log: journalctl --user -u {CALLBACK_UNIT}"),
        );
    } else {
        r.line(
            true,
            CALLBACK_UNIT,
            &format!(
                "off: nothing of dine answers on TCP {} (dine relay enable --aws-callback serves Connect AWS's callback)",
                crate::connect_callback::PORT
            ),
            "",
        );
    }

    let uid = rustix::process::geteuid().as_raw().to_string();
    let linger = loginctl(&["show-user", &uid, "-p", "Linger", "--value"]).unwrap_or_default();
    r.line(
        linger == "yes",
        "lingering",
        "user services run at boot and after logout",
        &format!("{enable} (or, if your system refuses it: sudo loginctl enable-linger {uid})"),
    );

    let root = rustix::process::geteuid().is_root();
    let (ports_ok, how) = match (root, may_bind(&l.bin()), ports_open_to_all()) {
        (true, _, _) => (true, "running as root"),
        (_, true, _) => (true, "the relay binary may bind them"),
        (_, _, true) => (true, "this host lets any user bind them"),
        _ => (false, "the relay cannot bind them as this user"),
    };
    r.line(ports_ok, "ports 80 and 443", how, &{
        let exe = std::env::current_exe()?;
        format!(
            "sudo {} relay allow-ports {}, then dine relay enable",
            exe.display(),
            l.bin().display(),
        )
    });

    let access = access_check(paths, port).await;
    r.line(
        access.is_ok(),
        "access check",
        &match &access {
            Ok(()) => format!(
                "dined answers on 127.0.0.1:{port} and admits this machine, asked from the \
                 relay's service"
            ),
            Err(e) => format!("{e:#}"),
        },
        &match &access {
            Err(AccessError::Blocked(_)) => format!(
                "let {UNIT} (this user, its systemd slice) connect to 127.0.0.1:{port}: a host \
                 firewall that limits a user's or service's connections drops it"
            ),
            _ => format!("{enable} (it restarts dined with DINE_RELAY_ACCESS=127.0.0.1:{port})"),
        },
    );

    let addrs: Vec<String> = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::net::lookup_host((host.as_str(), 443)),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .map(|a| a.map(|a| a.ip().to_string()).collect())
    .unwrap_or_default();
    r.line(
        !addrs.is_empty(),
        "DNS",
        &match addrs.is_empty() {
            true => format!("{host} does not resolve"),
            false => format!("{host} is {}", addrs.join(", ")),
        },
        &format!("at your DNS provider, add an A (and AAAA) record for {host} with this host's public address"),
    );
    if !addrs.is_empty() {
        let https = https_answers(&host).await;
        r.line(
            https.is_ok(),
            "HTTPS",
            &match &https {
                Ok(()) => format!("https://{host} answers with a valid certificate"),
                Err(e) => format!("{e:#}"),
            },
            &format!(
                "open TCP 443 to this host (Let's Encrypt checks 443); its log: journalctl --user -u {UNIT}"
            ),
        );
    }
    println!(
        "note     UDP 7842 (QUIC address discovery) is not checked from here: open it to this host{}",
        match l.callback_unit().exists() {
            true => format!(
                ", and TCP {} for Connect AWS's callback",
                crate::connect_callback::PORT
            ),
            false => String::new(),
        }
    );

    let reach = dined(
        paths,
        dine_proto::Request::RelayReach { host: host.clone() },
    )
    .await;
    let reach = match reach {
        Ok(dine_proto::Response::Ok) => Ok(()),
        Ok(dine_proto::Response::Error { message }) => Err(message),
        Ok(other) => Err(format!("unexpected reply {other:?}")),
        Err(e) => Err(format!("dined is not running ({e:#})")),
    };
    r.line(
        reach.is_ok(),
        "dined reaches the relay",
        &match &reach {
            Ok(()) => format!("dined's own service reaches https://{host}/"),
            Err(e) => format!("dined's own service cannot reach https://{host}/: {e}"),
        },
        &format!(
            "make https://{host} answer (see DNS and HTTPS above); if it does, a host firewall \
             that limits a user's or service's outgoing connections drops dined's: allow \
             dined.service to reach {host} on TCP 443"
        ),
    );

    let fleet = fleet_relay(paths).await;
    let want = format!("https://{host}/");
    r.line(
        fleet.as_deref() == Some(want.as_str()),
        "fleet relay",
        &format!(
            "the fleet uses {}",
            fleet.as_deref().unwrap_or("n0's public relays")
        ),
        &format!("dine relay set https://{host}"),
    );
    Ok(r.all_ok)
}

async fn dined(paths: &Paths, req: dine_proto::Request) -> anyhow::Result<dine_proto::Response> {
    crate::client::Client::connect(&paths.socket)
        .await?
        .request(&req)
        .await
}

async fn fleet_relay(paths: &Paths) -> Option<String> {
    match dined(paths, dine_proto::Request::Fleet).await {
        Ok(dine_proto::Response::Fleet { relay, .. }) => relay,
        _ => None,
    }
}

/// Why the access check failed.
#[derive(Debug)]
enum AccessError {
    /// The probe ran in the relay's service but could not get an answer.
    Blocked(String),
    Other(anyhow::Error),
}

impl std::fmt::Display for AccessError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AccessError::Blocked(why) => write!(f, "{why}"),
            AccessError::Other(e) => write!(f, "{e:#}"),
        }
    }
}

/// Asks dined's access check about this machine as the relay does: from a
/// probe the user's systemd runs in the relay service's slice, so a host
/// firewall that matches the relay's user or cgroup drops it too.
async fn access_check(paths: &Paths, port: u16) -> Result<(), AccessError> {
    let id = match dined(paths, dine_proto::Request::Fleet).await {
        Ok(dine_proto::Response::Fleet { machines, .. }) if !machines.is_empty() => {
            machines[0].id.clone()
        }
        _ => return Err(AccessError::Other(anyhow::anyhow!("dined is not running"))),
    };
    let slice = systemctl(&["show", "-p", "Slice", "--value", UNIT]).unwrap_or_default();
    let exe = std::env::current_exe().map_err(|e| AccessError::Other(e.into()))?;
    let mut cmd = tokio::process::Command::new(program("DINE_SYSTEMD_RUN", "systemd-run"));
    cmd.args(["--user", "--wait", "--pipe", "--quiet", "--collect"]);
    if !slice.is_empty() {
        cmd.arg(format!("--slice={slice}"));
    }
    cmd.arg("--")
        .arg(exe)
        .args([
            "relay",
            "probe-access",
            "--port",
            &port.to_string(),
            "--id",
            &id,
        ])
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(30), cmd.output())
        .await
        .map_err(|_| {
            AccessError::Blocked("the probe in the relay's service did not answer in 30s".into())
        })?
        .map_err(|e| {
            AccessError::Other(anyhow::anyhow!("could not run systemd-run --user: {e}"))
        })?;
    let why = String::from_utf8_lossy(&out.stderr).trim().to_owned();
    match out.status.code() {
        Some(0) => return Ok(()),
        Some(c) if c == i32::from(PROBE_REFUSED) => {
            return Err(AccessError::Other(anyhow::anyhow!(why)));
        }
        _ => {}
    }
    Err(AccessError::Blocked(format!(
        "the relay's service cannot get an answer from dined's access check on \
         127.0.0.1:{port}: {}",
        if why.is_empty() {
            "no reason given".into()
        } else {
            why
        }
    )))
}

/// How `dine relay probe-access` exits when dined answered and refused.
pub const PROBE_REFUSED: u8 = 3;

/// `dine relay probe-access`: what the access check says of machine `id`,
/// asked on 127.0.0.1:`port` from this process. Run inside the relay's
/// service by `access_check`. Ok(false): dined answered and refused it.
pub async fn probe_access(port: u16, id: &str) -> anyhow::Result<bool> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut c = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .map_err(|e| anyhow::anyhow!("nothing answers on 127.0.0.1:{port}: {e}"))?;
    let head = format!(
        "POST {} HTTP/1.1\r\nhost: 127.0.0.1:{port}\r\nx-iroh-endpoint-id: {id}\r\ncontent-length: 0\r\n\r\n",
        crate::relay_access::PATH
    );
    c.write_all(head.as_bytes()).await?;
    let mut out = String::new();
    tokio::time::timeout(Duration::from_secs(5), c.read_to_string(&mut out)).await??;
    if !(out.starts_with("HTTP/1.1 200") && out.ends_with("\r\n\r\ntrue")) {
        eprintln!(
            "dined refused this machine: {}",
            out.lines().next().unwrap_or("")
        );
        return Ok(false);
    }
    Ok(true)
}

/// Whether `https://host/` answers with a valid certificate.
pub async fn https_answers(host: &str) -> anyhow::Result<()> {
    let client = reqwest::Client::builder()
        .tls_backend_preconfigured(crate::push::tls_config()?)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()?;
    client.get(format!("https://{host}/")).send().await?;
    Ok(())
}
