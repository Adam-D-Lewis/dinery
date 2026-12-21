//! `dine relay enable`, `disable`, `check` and `allow-ports`: dine sets up
//! the fleet's own relay on a host by itself. systemctl and loginctl are
//! stand-ins that log what they are asked; the relay binary is a stand-in
//! too (DINE_RELAY_BIN), so nothing is downloaded.
use crate::common;
use common::fake::World;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Host {
    dir: PathBuf,
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Host {
    fn new() -> Host {
        let dir = std::env::temp_dir().join(format!(
            "dine-relay-host-{}-{}",
            std::process::id(),
            common::unique()
        ));
        std::fs::create_dir_all(dir.join("home")).unwrap();
        let rec = dir.join("rec.sh");
        std::fs::write(
            &rec,
            format!(
                "#!/bin/sh\necho \"$(basename \"$0\") $*\" >>{}\ncase \"$*\" in *is-active*) echo active ;; *Linger*) echo yes ;; esac\nexit 0\n",
                dir.join("calls").display()
            ),
        )
        .unwrap();
        // systemd-run --user ... -- CMD: logs its options, then runs CMD in
        // place, or, with a `firewall` file, fails as CMD would when a host
        // firewall drops what the relay's service sends.
        let run = dir.join("systemd-run");
        std::fs::write(
            &run,
            format!(
                "#!/bin/sh\nopts=\nwhile [ $# -gt 0 ] && [ \"$1\" != -- ]; do opts=\"$opts $1\"; shift; done\nshift\necho \"systemd-run$opts -- $*\" >>{calls}\nif [ -e {fw} ]; then echo 'connecting to 127.0.0.1: Operation not permitted (os error 1)' >&2; exit 1; fi\nexec \"$@\"\n",
                calls = dir.join("calls").display(),
                fw = dir.join("firewall").display(),
            ),
        )
        .unwrap();
        // sudo -n: refuses, as with no passwordless sudo, unless a test
        // writes `sudo-grants`; then it logs and lets any user bind 80 and
        // 443, standing in for the capability root would give.
        let sudo = dir.join("sudo");
        std::fs::write(
            &sudo,
            format!(
                "#!/bin/sh\necho \"sudo $*\" >>{calls}\n[ -e {grants} ] || exit 1\necho 0 >{ports}\n",
                calls = dir.join("calls").display(),
                grants = dir.join("sudo-grants").display(),
                ports = dir.join("unprivileged_port_start").display(),
            ),
        )
        .unwrap();
        let relay = dir.join("fake-iroh-relay");
        std::fs::write(&relay, "#!/bin/sh\necho iroh-relay 1.4.1\n").unwrap();
        for p in [&rec, &relay, &run, &sudo] {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        Host { dir }
    }

    fn dine(&self, home: &Path, args: &[&str]) -> Output {
        Command::new(common::BIN)
            .args(args)
            .env("DINE_HOME", home)
            .env("XDG_CONFIG_HOME", self.dir.join("config"))
            .env("DINE_RELAY_BIN", self.dir.join("fake-iroh-relay"))
            .env("DINE_SYSTEMCTL", self.dir.join("rec.sh"))
            .env("DINE_LOGINCTL", self.dir.join("rec.sh"))
            .env("DINE_SYSTEMD_RUN", self.dir.join("systemd-run"))
            .env("DINE_UNPRIVILEGED_PORT_START", self.ports_file())
            .env("DINE_SUDO", self.dir.join("sudo"))
            .output()
            .unwrap()
    }

    fn ok(&self, home: &Path, args: &[&str]) -> String {
        let out = self.dine(home, args);
        assert!(
            out.status.success(),
            "{args:?}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    /// Stands in for /proc/sys/net/ipv4/ip_unprivileged_port_start: 0, so
    /// any user may bind 80 and 443, until a test says otherwise.
    fn ports_file(&self) -> PathBuf {
        let f = self.dir.join("unprivileged_port_start");
        if !f.exists() {
            std::fs::write(&f, "0\n").unwrap();
        }
        f
    }

    fn relay_restarts(&self) -> usize {
        self.calls().matches("restart dine-relay.service").count()
    }

    fn calls(&self) -> String {
        std::fs::read_to_string(self.dir.join("calls")).unwrap_or_default()
    }

    fn unit(&self, name: &str) -> PathBuf {
        self.dir.join("config/systemd/user").join(name)
    }

    fn read(&self, p: &Path) -> String {
        std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
    }
}

const ENABLE: &[&str] = &[
    "relay",
    "enable",
    "--host",
    "relay.example.com",
    "--contact",
    "admin@example.com",
];

#[test]
fn enable_installs_the_relay_as_a_user_service_beside_dined() {
    let h = Host::new();
    let home = h.dir.join("home");
    let said = h.ok(&home, ENABLE);
    let relay_dir = home.join("data/relay");

    let unit = h.read(&h.unit("dine-relay.service"));
    let bin = relay_dir.join("iroh-relay");
    let config = relay_dir.join("iroh-relay.toml");
    assert!(
        unit.contains(&format!(
            "ExecStart={} --config-path {}",
            bin.display(),
            config.display()
        )),
        "{unit}"
    );
    assert!(unit.contains("Restart=always"), "{unit}");
    assert_eq!(
        h.read(&bin),
        "#!/bin/sh\necho iroh-relay 1.4.1\n",
        "the binary is installed"
    );

    let toml = h.read(&config);
    for want in [
        "hostname = \"relay.example.com\"",
        "contact = \"admin@example.com\"",
        "cert_mode = \"LetsEncrypt\"",
        "https_bind_addr = \"[::]:443\"",
        "enable_quic_addr_discovery = true",
        "\n[access.http]\nurl = \"http://127.0.0.1:7436/relay-access\"\n",
        "[limits.client.rx]",
        "enable_metrics = true",
        &format!("cert_dir = \"{}\"", relay_dir.join("certs").display()),
    ] {
        assert!(toml.contains(want), "{want} missing:\n{toml}");
    }
    // The relay's counters answer on this host only, never on a public interface.
    assert!(
        toml.contains("metrics_bind_addr = \"127.0.0.1:9090\""),
        "metrics must be bound to loopback:\n{toml}"
    );

    let dropin = h.read(&h.unit("dined.service.d/relay-access.conf"));
    assert!(
        dropin.contains("Environment=DINE_RELAY_ACCESS=127.0.0.1:7436"),
        "{dropin}"
    );
    // systemd holds the access check's port, so no other local user can
    // take it while dined restarts, and passes it to dined by name.
    let socket = h.read(&h.unit("dine-relay-access.socket"));
    for want in [
        "ListenStream=127.0.0.1:7436",
        "FileDescriptorName=relay-access",
        "Service=dined.service",
    ] {
        assert!(socket.contains(want), "{want} missing:\n{socket}");
    }
    for want in [
        "Sockets=dine-relay-access.socket",
        "Requires=dine-relay-access.socket",
        "After=dine-relay-access.socket",
    ] {
        assert!(dropin.contains(want), "{want} missing:\n{dropin}");
    }
    assert!(
        unit.contains("Requires=dine-relay-access.socket"),
        "the relay never asks a port nobody holds:\n{unit}"
    );

    let calls = h.calls();
    for want in [
        "--user daemon-reload",
        "--user enable dine-relay-access.socket",
        "--user enable --now dine-relay.service",
        "--user restart dined.service",
        "enable-linger",
    ] {
        assert!(calls.contains(want), "{want} missing:\n{calls}");
    }
    // dined restarts onto the socket (an older dined may hold the port
    // itself until then) before the relay, which requires it, starts.
    let at = |c: &str| calls.find(c).unwrap();
    assert!(at("--user restart dined.service") < at("--user enable --now dine-relay.service"));
    assert!(said.contains("dine relay check"), "{said}");
    assert!(
        said.contains("dine relay set https://relay.example.com"),
        "{said}"
    );

    // Again: the same files, nothing doubled.
    h.ok(&home, ENABLE);
    assert_eq!(h.read(&config), toml);
    assert_eq!(h.read(&h.unit("dined.service.d/relay-access.conf")), dropin);
}

#[test]
fn enable_refuses_a_host_or_contact_that_could_break_the_config() {
    let h = Host::new();
    let home = h.dir.join("home");
    for (host, contact) in [
        (
            "relay.example.com\"\naccess = \"everyone",
            "admin@example.com",
        ),
        ("relay example.com", "admin@example.com"),
        ("", "admin@example.com"),
        ("relay.example.com", "admin\"@example.com"),
        ("relay.example.com", "not-an-email"),
    ] {
        let out = h.dine(
            &home,
            &["relay", "enable", "--host", host, "--contact", contact],
        );
        assert!(!out.status.success(), "{host:?} {contact:?} was accepted");
    }
    assert!(!h.unit("dine-relay.service").exists());
    assert!(!home.join("data/relay/iroh-relay.toml").exists());
}

#[test]
fn disable_stops_the_relay_and_dined_stops_answering_for_it() {
    let h = Host::new();
    let home = h.dir.join("home");
    h.ok(&home, ENABLE);
    h.ok(&home, &["relay", "disable"]);
    let calls = h.calls();
    assert!(
        calls.contains("--user disable --now dine-relay.service"),
        "{calls}"
    );
    assert!(!h.unit("dine-relay.service").exists());
    assert!(!h.unit("dine-relay-access.socket").exists());
    assert!(!h.unit("dined.service.d/relay-access.conf").exists());
    assert!(
        calls.ends_with("rec.sh --user restart dined.service\n"),
        "{calls}"
    );
}

#[tokio::test]
async fn check_reports_what_works_and_the_dine_command_for_what_is_missing() {
    let h = Host::new();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let w = World::start_with(vec![(
        "DINE_RELAY_ACCESS".into(),
        format!("127.0.0.1:{port}"),
    )]);
    let home = w.d.home.clone();

    // Before enable: nothing is there, and check says how to set it up.
    let out = h.dine(&home, &["relay", "check"]);
    assert!(!out.status.success());
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(said.contains("dine relay enable"), "{said}");

    h.ok(
        &home,
        &[
            "relay",
            "enable",
            "--host",
            "relay.example.invalid",
            "--contact",
            "admin@example.com",
            "--access-port",
            &port.to_string(),
        ],
    );
    let out = h.dine(&home, &["relay", "check"]);
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    // A check's line, with the fix line under it when there is one.
    let line = |what: &str| {
        let lines: Vec<&str> = said.lines().collect();
        let i = lines
            .iter()
            .position(|l| l.contains(what))
            .unwrap_or_else(|| panic!("no {what} line:\n{said}"));
        match lines.get(i + 1) {
            Some(fix) if fix.trim_start().starts_with("fix:") => format!("{}\n{fix}", lines[i]),
            _ => lines[i].to_owned(),
        }
    };
    assert!(line("relay binary").starts_with("ok"), "{said}");
    assert!(line("dine-relay.service").starts_with("ok"), "{said}");
    assert!(
        line("access check").starts_with("ok"),
        "{said}\n{}",
        w.d.log()
    );
    assert!(line("ports 80 and 443").starts_with("ok"), "{said}");
    assert!(line("relay on port 443").starts_with("ok"), "{said}");
    assert!(
        line("dine-connect-callback.service").starts_with("ok"),
        "{said}"
    );
    assert!(line("DNS").starts_with("MISSING"), "{said}");
    let fleet = line("fleet relay");
    assert!(fleet.starts_with("MISSING"), "{said}");
    assert!(
        fleet.contains("dine relay set https://relay.example.invalid"),
        "{said}"
    );
    assert!(!out.status.success(), "something is missing: {said}");

    // The access check ran as the relay's service does: a probe of the
    // user's systemd, in the relay's slice.
    let calls = h.calls();
    let probe = calls
        .lines()
        .find(|l| l.starts_with("systemd-run"))
        .unwrap_or_else(|| panic!("no probe: {calls}"));
    assert!(
        probe.contains("--user") && probe.contains("--wait"),
        "{probe}"
    );
    assert!(probe.contains("relay probe-access"), "{probe}");

    // dined's own reach of the relay's public address is checked by dined.
    let reach = line("dined reaches the relay");
    assert!(reach.starts_with("MISSING"), "{said}");
    assert!(reach.contains("https://relay.example.invalid"), "{reach}");

    // A host firewall that drops what the relay's service sends: the check
    // made from this shell still works, but the relay's does not.
    std::fs::write(h.dir.join("firewall"), "").unwrap();
    let out = h.dine(&home, &["relay", "check"]);
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    let access = said
        .lines()
        .skip_while(|l| !l.contains("access check"))
        .take(2)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(access.starts_with("MISSING"), "{said}");
    assert!(access.contains("Operation not permitted"), "{access}");
    assert!(access.contains("firewall"), "{access}");
}

#[test]
fn allow_ports_needs_root() {
    if rustix::process::geteuid().is_root() {
        return;
    }
    let h = Host::new();
    let home = h.dir.join("home");
    h.ok(&home, ENABLE);
    let out = h.dine(&home, &["relay", "allow-ports"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("sudo"));
}

/// Port 443 is iroh-relay's, always. Connect AWS's callback, when asked
/// for, is a process of its own on port 7843, installed from a copy of this dine,
/// so neither a dined upgrade nor a dined restart touches it. A front an
/// earlier dine put on 443 is taken away and the relay given 443 back.
#[test]
fn enable_keeps_443_for_the_relay_and_runs_the_callback_on_its_own() {
    let h = Host::new();
    let home = h.dir.join("home");
    let data = home.join("data");
    // What an earlier `enable` left: a front on 443, the relay behind it.
    std::fs::create_dir_all(data.join("relay")).unwrap();
    std::fs::create_dir_all(h.unit("")).unwrap();
    std::fs::write(h.unit("dine-relay-front.service"), "[Service]\n").unwrap();
    std::fs::write(data.join("relay/dine-relay-front"), "old front").unwrap();
    std::fs::write(
        data.join("relay/iroh-relay.toml"),
        "[tls]\nhttps_bind_addr = \"127.0.0.1:7444\"\n",
    )
    .unwrap();

    h.ok(&home, ENABLE);
    let toml = h.read(&data.join("relay/iroh-relay.toml"));
    assert!(toml.contains("https_bind_addr = \"[::]:443\""), "{toml}");
    assert!(!toml.contains("7444"), "{toml}");
    assert!(!h.unit("dine-relay-front.service").exists());
    assert!(!data.join("relay/dine-relay-front").exists());
    let calls = h.calls();
    let stop_front = calls
        .find("disable --now dine-relay-front.service")
        .unwrap_or_else(|| panic!("{calls}"));
    let relay_back = calls
        .find("restart dine-relay.service")
        .unwrap_or_else(|| panic!("{calls}"));
    assert!(
        stop_front < relay_back,
        "443 is let go before the relay takes it\n{calls}"
    );

    // Connect AWS's callback answers the internet on 7843, so it is the
    // owner's choice (`--aws-callback`), never the default; a default
    // enable takes away one an earlier enable left.
    assert!(!h.unit("dine-connect-callback.service").exists());
    assert!(!data.join("relay/dine-connect-callback").exists());
    let with_aws: Vec<&str> = ENABLE.iter().copied().chain(["--aws-callback"]).collect();
    h.ok(&home, &with_aws);
    let cb = data.join("relay/dine-connect-callback");
    assert_eq!(
        std::fs::read(&cb).unwrap(),
        std::fs::read(common::BIN).unwrap(),
        "a copy of dine of its own"
    );
    let unit = h.read(&h.unit("dine-connect-callback.service"));
    assert!(
        unit.contains(&format!(
            "ExecStart={} relay callback --listen [::]:7843 --dir {} --host relay.example.com",
            cb.display(),
            data.join("connect-callback").display()
        )),
        "{unit}"
    );
    assert!(unit.contains("Restart=always"), "{unit}");
    assert!(
        h.calls()
            .contains("--user enable --now dine-connect-callback.service"),
        "{}",
        h.calls()
    );

    // Enable again without it: the callback goes.
    h.ok(&home, ENABLE);
    assert!(!h.unit("dine-connect-callback.service").exists());
    assert!(!cb.exists());
    assert!(
        h.calls()
            .contains("--user disable --now dine-connect-callback.service"),
        "{}",
        h.calls()
    );
    h.ok(&home, &with_aws);
    h.ok(&home, &["relay", "disable"]);
    assert!(!h.unit("dine-connect-callback.service").exists());
}

/// `enable` run again with nothing new keeps the relay running: no
/// restart, and the same binary file, so a capability given to it stays.
#[test]
fn enable_again_with_nothing_new_leaves_the_running_relay_alone() {
    let h = Host::new();
    let home = h.dir.join("home");
    h.ok(&home, ENABLE);
    let bin = home.join("data/relay/iroh-relay");
    use std::os::unix::fs::MetadataExt;
    let ino = std::fs::metadata(&bin).unwrap().ino();
    let restarts = h.relay_restarts();
    h.ok(&home, ENABLE);
    assert_eq!(h.relay_restarts(), restarts, "{}", h.calls());
    assert_eq!(std::fs::metadata(&bin).unwrap().ino(), ino, "the same file");
}

/// A relay binary that could not bind ports 80 and 443 is never put in
/// place nor started: `enable` says how to let it, loudly, and leaves the
/// running relay, its binary and its config as they were.
#[test]
fn enable_never_leaves_the_relay_unable_to_bind_its_ports() {
    if rustix::process::geteuid().is_root() {
        return;
    }
    let h = Host::new();
    let home = h.dir.join("home");
    h.ok(&home, ENABLE);
    let relay = home.join("data/relay");
    let (bin, config) = (relay.join("iroh-relay"), relay.join("iroh-relay.toml"));
    let (old_bin, old_config) = (std::fs::read(&bin).unwrap(), h.read(&config));
    let restarts = h.relay_restarts();

    // A new relay build, on a host where only privileged users bind 443.
    std::fs::write(h.ports_file(), "1024\n").unwrap();
    std::fs::write(
        h.dir.join("fake-iroh-relay"),
        "#!/bin/sh\n# a newer build\necho iroh-relay 1.4.1\n",
    )
    .unwrap();
    let out = h.dine(
        &home,
        &[
            "relay",
            "enable",
            "--host",
            "other.example.com",
            "--contact",
            "admin@example.com",
        ],
    );
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains(&format!(
            "relay allow-ports {}",
            relay.join("iroh-relay.new").display()
        )),
        "{err}"
    );
    assert!(err.contains("sudo"), "{err}");
    assert_eq!(
        std::fs::read(&bin).unwrap(),
        old_bin,
        "the running binary stays"
    );
    assert_eq!(h.read(&config), old_config, "the config stays");
    assert_eq!(h.relay_restarts(), restarts, "{}", h.calls());

    // On a fresh host: nothing is written or started at all.
    let fresh = h.dir.join("fresh");
    std::fs::create_dir_all(&fresh).unwrap();
    let systemd = || {
        h.calls()
            .lines()
            .filter(|l| l.starts_with("rec.sh"))
            .count()
    };
    let before = systemd();
    assert!(!h.dine(&fresh, ENABLE).status.success());
    assert!(!fresh.join("data/relay/iroh-relay.toml").exists());
    assert_eq!(systemd(), before, "{}", h.calls());
}

/// dined never restarts, stops or rewrites the relay, whatever it finds,
/// so the relay stays reachable through every dined restart.
#[tokio::test]
async fn a_dined_restart_never_touches_the_relay() {
    let h = Host::new();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut w = World::start_with(vec![
        ("DINE_RELAY_ACCESS".into(), format!("127.0.0.1:{port}")),
        (
            "DINE_SYSTEMCTL".into(),
            h.dir.join("rec.sh").display().to_string(),
        ),
        (
            "XDG_CONFIG_HOME".into(),
            h.dir.join("config").display().to_string(),
        ),
    ]);
    let home = w.d.home.clone();
    h.ok(&home, ENABLE);
    let config = home.join("data/relay/iroh-relay.toml");
    let (calls, toml) = (h.calls(), h.read(&config));
    for _ in 0..2 {
        w.d.restart();
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    }
    let after = h.calls();
    assert!(
        !after[calls.len()..].contains("dine-relay"),
        "{}",
        &after[calls.len()..]
    );
    assert_eq!(h.read(&config), toml);
}

/// `enable` asks for the port permission itself, with `sudo -n` (no
/// prompt): granted, it carries on; refused, it stops loudly as above.
#[test]
fn enable_asks_sudo_for_the_port_permission_itself() {
    if rustix::process::geteuid().is_root() {
        return;
    }
    let h = Host::new();
    let home = h.dir.join("home");
    std::fs::write(h.ports_file(), "1024\n").unwrap();
    let pending = home.join("data/relay/iroh-relay.new");
    let asked = format!(
        "sudo -n {} relay allow-ports {}",
        common::BIN,
        pending.display()
    );

    let out = h.dine(&home, ENABLE);
    assert!(!out.status.success());
    assert!(h.calls().contains(&asked), "{}", h.calls());
    assert!(!home.join("data/relay/iroh-relay.toml").exists());

    std::fs::write(h.dir.join("sudo-grants"), "").unwrap();
    h.ok(&home, ENABLE);
    assert!(home.join("data/relay/iroh-relay").exists());
    assert!(
        h.calls().contains("restart dine-relay.service"),
        "{}",
        h.calls()
    );
}

/// The config `dine relay enable` writes, run by the real iroh-relay dine
/// pins, on a host whose public address is 203.0.113.1, looked at from
/// 198.51.100.7 on the internet: TCP 443 is the only port that answers
/// (no plain HTTP on 80, no counters on 9090), UDP 7842 is its only other
/// socket (QUIC address discovery), only TLS 1.2 and newer is spoken,
/// and over HTTPS no counters or debug pages are served. The only change
/// made to the config is the certificate: one made here instead of Let's
/// Encrypt's, which needs the internet.
#[test]
fn the_relay_answers_the_internet_only_on_443_and_quic() {
    const HERE: &str = "203.0.113.1";
    const STRANGER: &str = "198.51.100.7";
    // Fetched out here: the network namespace has no way out.
    let relay_bin = common::relay::relay_bin();
    if !common::netns::enter(
        "relay_host::the_relay_answers_the_internet_only_on_443_and_quic",
        &[HERE, STRANGER],
    ) {
        return;
    }
    let h = Host::new();
    let home = h.dir.join("home");
    h.ok(&home, ENABLE);
    let dir = home.join("data/relay");
    let config = h
        .read(&dir.join("iroh-relay.toml"))
        .replace("cert_mode = \"LetsEncrypt\"", "cert_mode = \"Manual\"");
    std::fs::write(dir.join("iroh-relay.toml"), &config).unwrap();
    let certs = dir.join("certs");
    let made = Command::new("openssl")
        .args([
            "req",
            "-x509",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:P-256",
            "-nodes",
            "-days",
            "1",
        ])
        .args([
            "-subj",
            "/CN=relay.example.com",
            "-addext",
            "subjectAltName=DNS:relay.example.com",
        ])
        .arg("-keyout")
        .arg(certs.join("default.key"))
        .arg("-out")
        .arg(certs.join("default.crt"))
        .output()
        .unwrap();
    assert!(
        made.status.success(),
        "{}",
        String::from_utf8_lossy(&made.stderr)
    );
    let mut relay = Command::new(relay_bin)
        .arg("--config-path")
        .arg(dir.join("iroh-relay.toml"))
        .stdout(std::process::Stdio::null())
        .stderr(std::fs::File::create(h.dir.join("relay.log")).unwrap())
        .spawn()
        .unwrap();
    struct Kill<'a>(&'a mut std::process::Child);
    impl Drop for Kill<'_> {
        fn drop(&mut self) {
            let _ = self.0.kill();
        }
    }
    let pid = relay.id();
    let _kill = Kill(&mut relay);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let connects = |port: u16| {
        rt.block_on(async {
            let s = tokio::net::TcpSocket::new_v4().unwrap();
            s.bind(std::net::SocketAddr::new(STRANGER.parse().unwrap(), 0))
                .unwrap();
            let to = std::net::SocketAddr::new(HERE.parse().unwrap(), port);
            matches!(
                tokio::time::timeout(std::time::Duration::from_secs(2), s.connect(to)).await,
                Ok(Ok(_))
            )
        })
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !connects(443) {
        assert!(
            std::time::Instant::now() < deadline,
            "the relay did not start:\n{}",
            std::fs::read_to_string(h.dir.join("relay.log")).unwrap_or_default()
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let open: Vec<u16> = (1..=u16::MAX).filter(|p| connects(*p)).collect();
    assert_eq!(open, [443], "TCP ports open to the internet");

    // Its UDP sockets: QUIC address discovery on 7842 only.
    let udp = common::udp_ports(pid);
    assert_eq!(udp, [7842], "UDP ports");

    let curl = |args: &[&str]| -> String {
        let out = Command::new("curl")
            .args(["-sk", "--max-time", "5", "--interface", STRANGER])
            .args(["--resolve", &format!("relay.example.com:443:{HERE}")])
            .args(args)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    for (path, want) in [
        ("/healthz", "200"),
        ("/metrics", "404"),
        ("/debug", "404"),
        ("/debug/pprof", "404"),
    ] {
        let got = curl(&[
            "-o",
            "/dev/null",
            "-w",
            "%{http_code}",
            &format!("https://relay.example.com{path}"),
        ]);
        assert_eq!(got, want, "{path}");
    }
    let tls = |v: &str| {
        Command::new("openssl")
            .args([
                "s_client",
                v,
                "-connect",
                &format!("{HERE}:443"),
                "-servername",
                "relay.example.com",
            ])
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap()
            .status
            .success()
    };
    assert!(tls("-tls1_3"), "TLS 1.3");
    assert!(!tls("-tls1_1"), "TLS 1.1 was spoken");
    assert!(!tls("-tls1"), "TLS 1.0 was spoken");
}
