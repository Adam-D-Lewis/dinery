//! A stolen copy of a machine's data directory leads to nothing: every
//! private key in it is sealed under the key kept outside it, and opens
//! again only with that key.

use crate::common;
use common::fake::{PROMPT, WIDGET, World};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The private keys a machine keeps in its data directory, those it has.
fn secret_files(data: &Path) -> Vec<PathBuf> {
    [
        "identity",
        "lan-gateway",
        "service-key",
        "chrome-proxy-key",
        "service-tls/key.der",
        "guard-tls/key.der",
        "connect-callback/key.der",
    ]
    .iter()
    .map(|f| data.join(f))
    .filter(|p| p.exists())
    .collect()
}

/// dined told to seal what is in the clear at once, not after an update's
/// health check could put an older build back.
fn seal_now() -> Vec<(String, String)> {
    vec![("DINE_SEAL_AFTER_MS".into(), "0".into())]
}

/// Until every private key file of `d` is sealed.
async fn wait_sealed(d: &common::Dine) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while secret_files(&d.home.join("data"))
        .iter()
        .any(|f| !dine::state::Sealed::is_sealed(&std::fs::read(f).unwrap_or_default()))
    {
        assert!(Instant::now() < deadline, "never sealed\n{}", d.log());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The stand-in dine-guest.
fn guest() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake-msb.sh")
}

fn source(home: &Path) -> dine::state::KeySource {
    dine::state::KeySource {
        credentials_dir: None,
        file: home.join("db.key"),
        data_dir: home.join("data"),
    }
}

/// Every private key file is sealed: its bytes are not the key, the key
/// outside the data directory opens it, and the machine's identity in it
/// is the one dined runs as.
#[tokio::test]
async fn every_private_key_in_the_data_directory_is_sealed_and_opens_only_with_the_key() {
    let mut w = World::start_activated_with(seal_now());
    w.add_credential();
    let id =
        w.d.new_agent(&[WIDGET, PROMPT, "--agent", "claude", "--cred", "anthropic"]);
    w.wait_running(&id).await;
    let me = w.d.machine().await.id;
    wait_sealed(&w.d).await;
    w.d.crash();
    let data = w.d.home.join("data");
    let files = secret_files(&data);
    for f in ["identity", "lan-gateway", "service-key"] {
        assert!(
            files.contains(&data.join(f)),
            "no {f}: {files:?}\n{}",
            w.d.log()
        );
    }
    let sealed = dine::state::Sealed::new(&source(&w.d.home)).unwrap();
    for f in &files {
        let raw = std::fs::read(f).unwrap();
        assert!(
            dine::state::Sealed::is_sealed(&raw),
            "{} is in the clear",
            f.display()
        );
        let plain = sealed.read(f).unwrap().unwrap();
        assert!(
            !raw.windows(plain.len().min(16))
                .any(|w| plain.starts_with(w))
        );
    }
    let identity = sealed.identity().unwrap();
    assert_eq!(identity.public().to_string(), me);

    // With another key, nothing opens.
    let other = std::env::temp_dir().join(format!("dine-otherkey-{}", common::unique()));
    std::fs::create_dir_all(&other).unwrap();
    let wrong = dine::state::Sealed::new(&dine::state::KeySource {
        credentials_dir: None,
        file: other.join("db.key"),
        data_dir: data.clone(),
    })
    .unwrap();
    for f in &files {
        assert!(
            wrong.read(f).is_err(),
            "{} opened with another key",
            f.display()
        );
    }
    let _ = std::fs::remove_dir_all(other);
}

/// A copy of the data directory alone does not start as the machine: dined
/// refuses, saying why and what to do. With the key restored beside it,
/// it starts as the same machine.
#[tokio::test]
async fn a_copied_data_directory_starts_as_the_machine_only_with_its_key() {
    let mut w = World::start_activated_with(seal_now());
    let me = w.d.machine().await.id;
    wait_sealed(&w.d).await;
    w.d.crash();
    let stolen = std::env::temp_dir().join(format!("dine-stolen-{}", common::unique()));
    std::fs::create_dir_all(&stolen).unwrap();
    let copied = std::process::Command::new("cp")
        .arg("-a")
        .arg(w.d.home.join("data"))
        .arg(&stolen)
        .status()
        .unwrap();
    assert!(copied.success());
    let start = |home: &Path| {
        std::process::Command::new(env!("CARGO_BIN_EXE_dine"))
            .arg("daemon")
            .env("DINE_HOME", home)
            .env("DINE_BACKEND", "msb")
            .env("DINE_GUEST", guest())
            .env("DINE_MSB", "/bin/false")
            .env("DINE_RELAY", "https://relay.example.invalid.")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    };
    let out = start(&stolen).wait_with_output().unwrap();
    assert!(!out.status.success(), "dined started from a stolen copy");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("identity") && err.contains("key"), "{err}");

    // The restore: the data directory and the key file, together.
    let _ = std::fs::remove_file(stolen.join("db.key"));
    std::fs::copy(w.d.home.join("db.key"), stolen.join("db.key")).unwrap();
    let mut child = start(&stolen);
    let deadline = Instant::now() + Duration::from_secs(20);
    let id = loop {
        if let Ok(id) = dine::state::Sealed::new(&source(&stolen)).and_then(|s| s.identity())
            && stolen.join("dined.sock").exists()
        {
            break id;
        }
        assert!(Instant::now() < deadline, "the restored copy did not start");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let _ = child.kill();
    let _ = child.wait();
    assert_eq!(id.public().to_string(), me);
    let _ = std::fs::remove_dir_all(stolen);
}

/// A private key file in the clear is never taken: not the identity (whoever
/// chose it could act as this machine), and not a key dine can make again,
/// which is made anew.
#[test]
fn a_key_file_in_the_clear_is_refused() {
    let dir = common::TempDir::new("sealed-clear");
    let data = dir.0.join("data");
    std::fs::create_dir_all(&data).unwrap();
    let chosen = iroh::SecretKey::generate();
    let hex: String = chosen
        .to_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    std::fs::write(data.join("identity"), &hex).unwrap();
    std::fs::write(data.join("service-key"), "chosen-service-key").unwrap();
    let sealed = dine::state::Sealed::with_key_file(&dir.0.join("db.key"), &data).unwrap();
    let err = sealed.identity().expect_err("a planted identity was taken");
    assert!(err.to_string().contains("not sealed"), "{err:#}");
    assert_eq!(
        std::fs::read_to_string(data.join("identity")).unwrap(),
        hex,
        "left as found"
    );
    let remade = sealed
        .read_or_remake(&data.join("service-key"), || Ok(b"made-by-dine".to_vec()))
        .unwrap();
    assert_eq!(remade, b"made-by-dine");
}

/// dined does not start as an identity planted in the clear.
#[tokio::test]
async fn dined_never_runs_as_an_identity_planted_in_the_clear() {
    let chosen = iroh::SecretKey::generate();
    let hex: String = chosen
        .to_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let env = vec![
        ("DINE_GUEST".to_owned(), guest().display().to_string()),
        ("DINE_BACKEND".to_owned(), "msb".to_owned()),
        ("DINE_MSB".to_owned(), "/bin/false".to_owned()),
        ("DINE_SEAL_AFTER_MS".to_owned(), "0".to_owned()),
    ];
    let home = common::TempDir::new("sealed-planted");
    let data = home.0.join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("identity"), &hex).unwrap();
    let log = home.0.join("dined.log");
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_dine"))
        .arg("daemon")
        .env("DINE_HOME", &home.0)
        .envs(env)
        .stdout(std::fs::File::create(&log).unwrap())
        .stderr(std::fs::File::create(home.0.join("dined.err")).unwrap())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("dined kept running with a planted identity");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert!(!status.success(), "dined started");
    let err = std::fs::read_to_string(home.0.join("dined.err")).unwrap()
        + &std::fs::read_to_string(&log).unwrap();
    assert!(err.contains("not sealed"), "{err}");
    assert_eq!(std::fs::read_to_string(data.join("identity")).unwrap(), hex);
}

/// Every file under `dir`, its bytes.
fn every_file(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    let mut todo = vec![dir.to_owned()];
    while let Some(d) = todo.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            match e.file_type() {
                Ok(t) if t.is_dir() => todo.push(p),
                Ok(t) if t.is_file() => {
                    out.push((p.clone(), std::fs::read(&p).unwrap_or_default()))
                }
                _ => {}
            }
        }
    }
    out
}

/// The Web Push signing key and the browsers' subscriptions (whose auth
/// secrets let anyone send to them) are sealed like the private keys: a
/// copy of the data directory cannot send the owner a fake "approve this
/// device". One an older dine kept in the clear is taken over, then removed.
#[tokio::test]
async fn the_push_signing_key_and_subscriptions_are_sealed() {
    let old = dine::push::VapidKey::generate().to_b64();
    let planted = serde_json::json!({"vapid": old, "subs": [], "subjects": {}});
    let mut d = common::Dine::start_with(
        vec![
            ("DINE_GUEST".to_owned(), guest().display().to_string()),
            ("DINE_BACKEND".to_owned(), "msb".to_owned()),
            ("DINE_MSB".to_owned(), "/bin/false".to_owned()),
            ("DINE_SEAL_AFTER_MS".to_owned(), "0".to_owned()),
        ],
        |home| {
            common::fake::offline_fleet(home);
            std::fs::write(home.join("data/push.json"), planted.to_string()).unwrap();
        },
    );
    d.machine().await;
    let data = d.home.join("data");
    let deadline = Instant::now() + Duration::from_secs(10);
    while data.join("push.json").exists() {
        assert!(
            Instant::now() < deadline,
            "push.json was never removed\n{}",
            d.log()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    d.crash();
    let raw = std::fs::read(data.join("push.sealed")).unwrap();
    assert!(
        dine::state::Sealed::is_sealed(&raw),
        "push.sealed is in the clear"
    );
    let opened = common::sealed(&d.home)
        .read(&data.join("push.sealed"))
        .unwrap()
        .unwrap();
    let kept: serde_json::Value = serde_json::from_slice(&opened).unwrap();
    assert_eq!(
        kept["vapid"], old,
        "the key an older dine kept was not taken over"
    );
    for (f, bytes) in every_file(&data) {
        assert!(
            !bytes.windows(old.len()).any(|w| w == old.as_bytes()),
            "{} holds the push signing key in the clear",
            f.display()
        );
    }
}

/// The CLI's own device key (`dine device key`) is sealed like the
/// machine's keys, and a key planted in the clear is never admitted as a
/// device by the next `dine device key`.
#[tokio::test]
async fn the_cli_device_key_is_sealed_and_a_planted_one_is_never_admitted() {
    let mut w = World::start_activated_with(seal_now());
    let at = w.d.home.join("data/cli-device.key");
    let o = w.d.cli(&["device", "key"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let first = String::from_utf8_lossy(&o.stdout).trim().to_owned();
    let raw = std::fs::read(&at).unwrap();
    assert!(
        dine::state::Sealed::is_sealed(&raw),
        "cli-device.key is in the clear"
    );
    // The same key again: it opens.
    let o = w.d.cli(&["device", "key"]);
    assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), first);

    let chosen = iroh::SecretKey::generate();
    let hex: String = chosen
        .to_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    std::fs::remove_file(&at).unwrap();
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&at)
            .unwrap();
        f.write_all(hex.as_bytes()).unwrap();
    }
    let o = std::process::Command::new(common::BIN)
        .args(["device", "key"])
        .env("DINE_HOME", &w.d.home)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(!o.status.success(), "a planted key was used");
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("in the clear"),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    let fleet = std::fs::read_to_string(w.d.home.join("data/fleet.json")).unwrap();
    let fleet = dine::fleet::Fleet::from_json(&fleet).unwrap();
    assert!(
        !fleet.is_client(&chosen.public()),
        "the planted key was admitted"
    );
    w.d.crash();
}

/// Once a machine bound its data (the mark beside its database key), an
/// older copy put back into the data directory is refused: an unbound
/// database, and the push key in the clear without its sealed file.
#[tokio::test]
async fn an_older_unbound_copy_is_refused_once_the_data_is_bound() {
    let mut w = World::start_activated_with(seal_now());
    w.add_credential();
    let marker = w.d.home.join("data-bound");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !marker.exists() {
        assert!(
            Instant::now() < deadline,
            "never marked bound\n{}",
            w.d.log()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let data = w.d.home.join("data");
    let old_push = dine::push::VapidKey::generate().to_b64();

    // The push key: push.sealed gone, push.json planted in the clear.
    let planted = serde_json::json!({"vapid": old_push, "subs": [], "subjects": {}}).to_string();
    w.d.crash_and_restart_after(|data| {
        std::fs::remove_file(data.join("push.sealed")).unwrap();
        std::fs::write(data.join("push.json"), planted).unwrap();
    });
    w.d.machine().await;
    w.d.crash();
    let opened = common::sealed(&w.d.home)
        .read(&data.join("push.sealed"))
        .unwrap()
        .unwrap();
    let kept: serde_json::Value = serde_json::from_slice(&opened).unwrap();
    assert_ne!(kept["vapid"], old_push, "a planted push key was taken");

    // The database: its key check as an older dine wrote it, a row untagged.
    let key = dine::state::Key::load(&source(&w.d.home)).unwrap();
    let c = rusqlite::Connection::open(data.join("state.db")).unwrap();
    c.execute(
        "UPDATE key_check SET sealed = ?1 WHERE id = 1",
        [key.seal(b"dine control plane key check v1", "key_check")],
    )
    .unwrap();
    c.execute("UPDATE credentials SET bound = NULL", [])
        .unwrap();
    drop(c);
    let out = std::process::Command::new("timeout")
        .args(["30", common::BIN, "daemon"])
        .env("DINE_HOME", &w.d.home)
        .env("DINE_GUEST", guest())
        .env("DINE_BACKEND", "msb")
        .env("DINE_MSB", "/bin/false")
        .envs(seal_now())
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(!out.status.success(), "dined started on an unbound copy");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("older copy"), "{err}");
}
