//! Two real dineds on one host, each with a stand-in msb: the first machine
//! of the fleet is its control plane, the other a worker. They reach each
//! other directly (`DINE_PEERS_FILE`), with no relay.

use crate::common;
use crate::kube;
use common::Dine;
use common::fake::{PROMPT, WIDGET};
use common::fleet::{Fleet, RELAY, fleet_env, fleet_with, not_joined_yet};
use dine_proto::{Request, Response, SandboxState};
use sha2::Digest;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const VALUE: &str = "worker-added-value-6c1d";

/// `dine <args>` on `d` with `stdin`; its output, failed or not.
fn run(d: &Dine, args: &[&str], stdin: &str) -> std::process::Output {
    let mut c = Command::new(common::BIN)
        .args(args)
        .env("DINE_HOME", &d.home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    c.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
    c.wait_with_output().unwrap()
}

fn credential_names(r: Response) -> Vec<String> {
    match r {
        Response::Credentials { credentials } => credentials.into_iter().map(|c| c.name).collect(),
        other => panic!("{other:?}"),
    }
}

/// Every file under `dir`, read whole.
fn files_under(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(files_under(&p));
        } else if let Ok(b) = std::fs::read(&p) {
            out.push((p, b));
        }
    }
    out
}

fn holds(dir: &Path, needle: &str) -> Vec<PathBuf> {
    files_under(dir)
        .into_iter()
        .filter(|(_, b)| b.windows(needle.len()).any(|w| w == needle.as_bytes()))
        .map(|(p, _)| p)
        .collect()
}

pub(crate) fn events(msb: &Path) -> String {
    std::fs::read_to_string(msb.join("events")).unwrap_or_default()
}

pub(crate) async fn wait_running(d: &Dine, id: &dine_proto::AgentId) {
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let (w, _) = d.agent(id).await;
        assert_ne!(w.state, SandboxState::Failed, "{:?}\n{}", w.detail, d.log());
        if w.state == SandboxState::Running {
            return;
        }
        assert!(Instant::now() < deadline, "{w:?}\n{}", d.log());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn a_credential_added_on_a_worker_is_kept_on_the_control_plane_and_reaches_its_sandbox() {
    let f = fleet_with(|_| {}, |_| {});
    // The owner at a worker is whoever controls the worker: without the
    // CLI's own device key, which the control plane admits, it changes
    // nothing there.
    let add = run(
        &f.worker.d,
        &["cred", "add", "anthropic", "--preset", "anthropic"],
        &format!("{VALUE}\n"),
    );
    assert!(!add.status.success());
    assert!(stderr(&add).contains("dine device key"), "{}", stderr(&add));
    cli_key_on_worker(&f).await;
    let add = run(
        &f.worker.d,
        &["cred", "add", "anthropic", "--preset", "anthropic"],
        &format!("{VALUE}\n"),
    );
    assert!(
        add.status.success(),
        "{}\n--- worker ---\n{}\n--- control plane ---\n{}",
        String::from_utf8_lossy(&add.stderr),
        f.worker.d.log(),
        f.cp.d.log()
    );
    // Stored on the control plane, listed from either machine.
    assert_eq!(
        credential_names(f.cp.d.request(Request::CredList).await),
        ["anthropic"]
    );
    let ls = run(&f.worker.d, &["cred", "ls"], "");
    assert!(
        String::from_utf8_lossy(&ls.stdout).contains("anthropic"),
        "{}",
        stderr(&ls)
    );

    // A sandbox on the worker gets it: the worker's msb is given the value.
    let id = common::device::new_on_worker(
        &f,
        &[WIDGET, PROMPT, "--agent", "claude", "--cred", "anthropic"],
    )
    .await;
    wait_running(&f.worker.d, &id).await;
    let sha = data_encoding::HEXLOWER.encode(&sha2::Sha256::digest(VALUE.as_bytes()));
    let ev = events(&f.worker.msb);
    assert!(
        ev.lines()
            .any(|l| l.starts_with("secret-value ") && l.ends_with(&sha[..16])),
        "the worker's msb never got the value: {ev}\n{}",
        f.worker.d.log()
    );

    // The value is on neither machine's disk in plain text.
    assert_eq!(
        holds(&f.worker.d.home, VALUE),
        Vec::<PathBuf>::new(),
        "on the worker"
    );
    assert_eq!(
        holds(&f.cp.d.home.join("data"), VALUE),
        Vec::<PathBuf>::new(),
        "on the control plane"
    );
    assert!(f.cp.d.home.join("data/state.db").exists());
    assert!(
        !f.worker.d.home.join("data/state.db").exists(),
        "a worker has no database"
    );
}

/// `dine connect chatgpt` on a worker signs in on the control plane, which
/// holds the fleet's credentials: the ChatGPT connection is stored there,
/// and its refresh token is on neither machine's disk in plain text.
#[tokio::test(flavor = "multi_thread")]
async fn a_chatgpt_connection_made_on_a_worker_is_kept_on_the_control_plane() {
    let o = common::openai::serve().await;
    let f = fleet_env(o.env(), |_| {}, |_| {});
    cli_key_on_worker(&f).await;
    let home = f.worker.d.home.clone();
    // `dine connect chatgpt` prints OpenAI's page, then reads the address
    // the browser lands on.
    let (mut child, url) = tokio::task::spawn_blocking(move || {
        use std::io::BufRead;
        let mut child = Command::new(common::BIN)
            .args(["connect", "chatgpt"])
            .env("DINE_HOME", &home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut out = std::io::BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        let url = loop {
            line.clear();
            if out.read_line(&mut line).unwrap() == 0 {
                break None;
            }
            if let Some(i) = line.find("http") {
                let u = line[i..].trim().to_owned();
                if u.contains("/api/accounts/authorize?") {
                    break Some(u);
                }
            }
        };
        std::thread::spawn(move || std::io::copy(&mut out, &mut std::io::sink()));
        (child, url)
    })
    .await
    .unwrap();
    let Some(url) = url else {
        let out = child.wait_with_output().unwrap();
        panic!("no sign-in page: {}\n{}", stderr(&out), f.cp.d.log());
    };
    o.expect("code-1", &url);
    let back = common::openai::callback(&url, "code-1", Some(common::openai::CLIENT));
    let out = tokio::task::spawn_blocking(move || {
        use std::io::Write;
        writeln!(child.stdin.take().unwrap(), "{back}").unwrap();
        child.wait_with_output().unwrap()
    })
    .await
    .unwrap();
    assert!(
        out.status.success(),
        "{}\n--- worker ---\n{}\n--- control plane ---\n{}",
        stderr(&out),
        f.worker.d.log(),
        f.cp.d.log()
    );
    assert_eq!(
        credential_names(f.cp.d.request(Request::CredList).await),
        ["chatgpt-alice-example-com-codex"]
    );
    for d in [&f.worker.d, &f.cp.d] {
        for secret in [common::openai::REFRESH, common::openai::ACCESS] {
            assert_eq!(holds(&d.home, secret), Vec::<PathBuf>::new());
        }
    }
}

/// The worker's CLI signed in as a device: `dine device key` there makes
/// the key and says what to run on the control plane, which admits it.
/// Returns the key, once the worker knows it.
pub(crate) async fn cli_key_on_worker(f: &Fleet) -> String {
    let o = run(&f.worker.d, &["device", "key"], "");
    assert!(!o.status.success(), "a worker let its own CLI in");
    let key = String::from_utf8_lossy(&o.stdout).trim().to_owned();
    assert!(key.parse::<iroh::PublicKey>().is_ok(), "{key}");
    let wanted = format!("dine device add {key}");
    assert!(stderr(&o).contains(&wanted), "{}", stderr(&o));
    let o = run(
        &f.cp.d,
        &["device", "add", &key, "--name", "CLI on worker"],
        "",
    );
    assert!(o.status.success(), "{}", stderr(&o));
    let until = Instant::now() + Duration::from_secs(30);
    loop {
        let r = f.worker.d.request(Request::Fleet).await;
        if matches!(&r, Response::Fleet { clients, .. } if clients.iter().any(|c| c.id == key)) {
            return key;
        }
        assert!(
            Instant::now() < until,
            "the worker never knew its CLI's key"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// `dine new --cred` on a worker's own CLI, as the owner at that machine
/// types it.
fn cli_new(d: &Dine) -> std::process::Output {
    run(
        d,
        &[
            "new",
            WIDGET,
            PROMPT,
            "--agent",
            "claude",
            "--cred",
            "anthropic",
            "--no-attach",
        ],
        "",
    )
}

fn stderr(o: &std::process::Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

/// The deploy gate's fresh sandbox on a worker: asked through
/// `Client::local`, unsigned and with no credentials, it is made and
/// removed again, even with a device key there that dine refuses. A worker
/// whose gate could not make one would put back every update.
#[tokio::test]
async fn the_deploy_gates_fresh_sandbox_is_made_on_a_worker_whatever_its_device_key() {
    let f = fleet_with(|_| {}, |_| {});
    let file = f.worker.d.home.join("data/cli-device.key");
    let clear = data_encoding::HEXLOWER.encode(&iroh::SecretKey::generate().to_bytes());
    dine::fsutil::write_private(&file, clear.as_bytes()).unwrap();
    let socket = f.worker.d.home.join("dined.sock");
    let made = dine::update::gate::fresh_sandbox(&socket).await;
    assert_eq!(made, Ok(None), "{}", f.worker.d.log());
    match f.worker.d.request(Request::List).await {
        Response::Workspaces { workspaces, .. } => assert!(workspaces.is_empty(), "{workspaces:?}"),
        other => panic!("{other:?}"),
    }
}

/// A device key dine refuses (one in the clear) fails only what it would
/// sign: on a worker. The control plane's own CLI signs nothing, so the
/// owner there still adds credentials and starts agents; the key itself
/// is never read in as a signature or sealed.
#[tokio::test]
async fn a_refused_device_key_holds_back_nothing_on_the_control_plane() {
    let f = fleet_with(|_| {}, |_| {});
    let clear = data_encoding::HEXLOWER.encode(&iroh::SecretKey::generate().to_bytes());
    for d in [&f.cp.d, &f.worker.d] {
        let file = d.home.join("data/cli-device.key");
        dine::fsutil::write_private(&file, clear.as_bytes()).unwrap();
    }
    let add = run(
        &f.cp.d,
        &["cred", "add", "anthropic", "--preset", "anthropic"],
        &format!("{VALUE}\n"),
    );
    assert!(add.status.success(), "{}", stderr(&add));
    let o = cli_new(&f.cp.d);
    assert!(o.status.success(), "{}", stderr(&o));
    // Still refused where it would sign.
    let o = cli_new(&f.worker.d);
    assert!(!o.status.success());
    assert!(stderr(&o).contains("in the clear"), "{}", stderr(&o));
    let file = f.cp.d.home.join("data/cli-device.key");
    assert_eq!(
        std::fs::read(&file).unwrap(),
        clear.as_bytes(),
        "it was changed"
    );
}

/// The CLI on a worker signs in as a device of the fleet with a key of its
/// own (`dine device key`, admitted on the control plane), and signs what
/// grants with it: `dine new --cred`
/// there then works under the grant ledger's rules. A key the fleet does not
/// know, or one revoked, is refused as any unknown key is.
#[tokio::test]
async fn the_cli_on_a_worker_grants_credentials_once_signed_in_as_a_device() {
    let f = fleet_with(|_| {}, |_| {});
    let add = run(
        &f.cp.d,
        &["cred", "add", "anthropic", "--preset", "anthropic"],
        &format!("{VALUE}\n"),
    );
    assert!(add.status.success(), "{}", stderr(&add));

    // No key yet: refused, naming the way to get one.
    let o = cli_new(&f.worker.d);
    assert!(!o.status.success());
    assert!(stderr(&o).contains("dine device key"), "{}", stderr(&o));

    // A key in the clear is not dine's (it keeps the key sealed): refused.
    let file = f.worker.d.home.join("data/cli-device.key");
    let stranger = data_encoding::HEXLOWER.encode(&iroh::SecretKey::generate().to_bytes());
    dine::fsutil::write_private(&file, stranger.as_bytes()).unwrap();
    let o = cli_new(&f.worker.d);
    assert!(!o.status.success());
    assert!(stderr(&o).contains("in the clear"), "{}", stderr(&o));
    // A key the fleet does not know proves nothing.
    crate::common::sealed(&f.worker.d.home)
        .write(&file, stranger.as_bytes())
        .unwrap();
    let o = cli_new(&f.worker.d);
    assert!(!o.status.success());
    assert!(
        stderr(&o).contains("no device of the fleet"),
        "{}",
        stderr(&o)
    );
    // Nor does one others may read.
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    let o = cli_new(&f.worker.d);
    assert!(stderr(&o).contains("not a private file"), "{}", stderr(&o));
    std::fs::remove_file(&file).unwrap();

    // The control plane needs no proof: its CLI's key changes nothing there.
    let o = run(&f.cp.d, &["device", "key"], "");
    assert!(o.status.success(), "{}", stderr(&o));
    let o = cli_new(&f.cp.d);
    assert!(o.status.success(), "{}", stderr(&o));

    // Signed in as a device, which the control plane admits: a key of its
    // own, private to the owner, the same each time.
    let key = cli_key_on_worker(&f).await;
    let again = run(&f.worker.d, &["device", "key"], "");
    assert!(again.status.success(), "{}", stderr(&again));
    assert_eq!(String::from_utf8_lossy(&again.stdout).trim(), key);
    let mode = std::fs::metadata(&file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600, "{file:?}");
    let until = Instant::now() + Duration::from_secs(30);
    let id: dine_proto::AgentId = loop {
        let o = cli_new(&f.worker.d);
        if o.status.success() {
            break String::from_utf8_lossy(&o.stdout).trim().parse().unwrap();
        }
        assert!(
            Instant::now() < until,
            "{}\n{}",
            stderr(&o),
            f.worker.d.log()
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    wait_running(&f.worker.d, &id).await;
    let sha = data_encoding::HEXLOWER.encode(&sha2::Sha256::digest(VALUE.as_bytes()));
    let ev = events(&f.worker.msb);
    assert!(
        ev.lines()
            .any(|l| l.starts_with("secret-value ") && l.ends_with(&sha[..16])),
        "the worker's msb never got the value: {ev}\n{}",
        f.worker.d.log()
    );

    // Revoked: refused again.
    f.worker.d.cli(&["rm", &id.workspace.to_string()]);
    f.cp.d.cli(&["revoke", &key]);
    let until = Instant::now() + Duration::from_secs(30);
    loop {
        let o = cli_new(&f.worker.d);
        if !o.status.success() {
            assert!(
                stderr(&o).contains("no device of the fleet"),
                "{}",
                stderr(&o)
            );
            break;
        }
        assert!(Instant::now() < until, "a revoked key still granted");
        let id: dine_proto::AgentId = String::from_utf8_lossy(&o.stdout).trim().parse().unwrap();
        f.worker.d.cli(&["rm", &id.workspace.to_string()]);
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// `dine ARGS` on `d`, aimed at another machine of the fleet `f`.
fn run_on(f: &Fleet, d: &Dine, args: &[&str]) -> std::process::Output {
    Command::new(common::BIN)
        .args(args)
        .env("DINE_HOME", &d.home)
        .env("DINE_PEERS_FILE", &f.peers)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

/// `run_on` with `stdin`.
fn run_on_input(f: &Fleet, d: &Dine, args: &[&str], stdin: &str) -> std::process::Output {
    let mut c = Command::new(common::BIN)
        .args(args)
        .env("DINE_HOME", &d.home)
        .env("DINE_PEERS_FILE", &f.peers)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    c.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
    c.wait_with_output().unwrap()
}

/// The owner at a worker, its CLI signed in as a device: `dine cloud add`
/// and `dine cred ls` there, without `--on`, reach the control plane signed
/// for the worker, and `--on` (which `dine cloud add --help` offers) takes
/// them to the control plane itself as that device.
#[tokio::test]
async fn the_cli_on_a_worker_adds_and_lists_clouds_with_and_without_on() {
    let f = fleet_with(|_| {}, |_| {});
    cli_key_on_worker(&f).await;
    let aws = |name: &str| {
        [
            "cloud",
            "add",
            "aws",
            "--access-key-id",
            "AKIAIOSFODNN7EXAMPLE",
            "--name",
            name,
        ]
        .map(str::to_owned)
    };
    let secret = "placeholder-aws-secret\n";
    let a = aws("aws-here");
    let o = run_on_input(&f, &f.worker.d, &a.each_ref().map(String::as_str), secret);
    assert!(
        o.status.success(),
        "{}\n--- worker ---\n{}",
        stderr(&o),
        f.worker.d.log()
    );
    let o = run_on(&f, &f.worker.d, &["cred", "ls"]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(
        String::from_utf8_lossy(&o.stdout).contains("aws-here"),
        "{}",
        String::from_utf8_lossy(&o.stdout)
    );
    let mut on = vec!["--on".to_owned(), "cp".to_owned()];
    on.extend(aws("aws-on-cp"));
    let args: Vec<&str> = on.iter().map(String::as_str).collect();
    let o = run_on_input(&f, &f.worker.d, &args, secret);
    assert!(o.status.success(), "{}", stderr(&o));
    let o = run_on(&f, &f.worker.d, &["cloud", "ls", "--on", "cp"]);
    assert!(o.status.success(), "{}", stderr(&o));
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(
        out.contains("aws-here") && out.contains("aws-on-cp"),
        "{out}"
    );
}

/// `dine --on NAME ...` acts on another machine of the fleet as the
/// CLI's own device, as the app does there: it lists that machine's
/// agents, starts one there with a credential (signed for that machine),
/// and is refused there without a device key, or once the key is revoked.
#[tokio::test]
async fn the_cli_acts_on_another_machine_as_its_own_device() {
    let f = fleet_with(|_| {}, |_| {});
    let add = run(
        &f.cp.d,
        &["cred", "add", "anthropic", "--preset", "anthropic"],
        &format!("{VALUE}\n"),
    );
    assert!(add.status.success(), "{}", stderr(&add));

    // No device key yet: nothing is sent, and it says how to get one.
    let o = run_on(&f, &f.cp.d, &["--on", "worker", "ls"]);
    assert!(!o.status.success());
    assert!(stderr(&o).contains("dine device key"), "{}", stderr(&o));

    let o = run(&f.cp.d, &["device", "key"], "");
    assert!(o.status.success(), "{}", stderr(&o));
    let key = String::from_utf8_lossy(&o.stdout).trim().to_owned();

    // From the control plane's CLI, an agent on the worker, with its credential.
    let until = Instant::now() + Duration::from_secs(30);
    let id: dine_proto::AgentId = loop {
        let o = run_on(
            &f,
            &f.cp.d,
            &[
                "--on",
                "worker",
                "new",
                WIDGET,
                PROMPT,
                "--agent",
                "claude",
                "--cred",
                "anthropic",
                "--no-attach",
            ],
        );
        if o.status.success() {
            break String::from_utf8_lossy(&o.stdout).trim().parse().unwrap();
        }
        assert!(
            Instant::now() < until,
            "{}\n{}",
            stderr(&o),
            f.worker.d.log()
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    wait_running(&f.worker.d, &id).await;
    let sha = data_encoding::HEXLOWER.encode(&sha2::Sha256::digest(VALUE.as_bytes()));
    assert!(
        events(&f.worker.msb)
            .lines()
            .any(|l| l.starts_with("secret-value ") && l.ends_with(&sha[..16])),
        "the worker's msb never got the value\n{}",
        f.worker.d.log()
    );
    // It is the worker's, not the control plane's.
    let o = run_on(&f, &f.cp.d, &["--on", "worker", "ls", "--json"]);
    assert!(o.status.success(), "{}", stderr(&o));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["workspaces"][0]["id"], id.workspace.to_string(), "{v}");
    let o = run_on(&f, &f.cp.d, &["ls", "--json"]);
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["workspaces"].as_array().map(Vec::len), Some(0), "{v}");
    // Self-update is turned on from here; how often it runs, the token and
    // where builds come from only at the worker itself.
    let o = run_on(&f, &f.cp.d, &["--on", "worker", "update", "--enable"]);
    assert!(o.status.success(), "{}", stderr(&o));
    let o = run_on(
        &f,
        &f.cp.d,
        &["--on", "worker", "api", r#"{"op":"update_status"}"#],
    );
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["status"]["settings"]["enabled"], true, "{v}");
    let o = run_on(&f, &f.cp.d, &["--on", "worker", "update", "--every", "10m"]);
    assert!(!o.status.success());
    assert!(stderr(&o).contains("at the machine"), "{}", stderr(&o));
    let o = run_on(
        &f,
        &f.cp.d,
        &["--on", "worker", "update", "--cred", "anthropic"],
    );
    assert!(!o.status.success());
    assert!(stderr(&o).contains("at the machine"), "{}", stderr(&o));
    // Setting up or checking a host is never aimed at another machine.
    for args in [
        &["--on", "worker", "machine", "set", "--control-plane"][..],
        &["--on", "worker", "machine", "check"],
        &["--on", "worker", "setup"],
    ] {
        let o = run_on(&f, &f.cp.d, args);
        assert!(!o.status.success(), "{args:?}");
        assert!(
            stderr(&o).contains("--on is for"),
            "{args:?}: {}",
            stderr(&o)
        );
    }
    // A machine the fleet does not have.
    let o = run_on(&f, &f.cp.d, &["--on", "elsewhere", "ls"]);
    assert!(
        stderr(&o).contains("no machine elsewhere"),
        "{}",
        stderr(&o)
    );

    // Revoked: the worker refuses the device.
    f.cp.d.cli(&["revoke", &key]);
    let until = Instant::now() + Duration::from_secs(30);
    loop {
        let o = run_on(&f, &f.cp.d, &["--on", "worker", "ls"]);
        if !o.status.success() {
            // Refused for being revoked, not failing for another reason.
            let why = stderr(&o);
            assert!(
                why.contains("not a member") || why.contains("removed from the fleet"),
                "failed, but not as a refusal: {why}"
            );
            break;
        }
        assert!(
            Instant::now() < until,
            "a revoked device still reached the worker"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

#[tokio::test]
async fn with_the_control_plane_down_new_agents_fail_naming_it_and_running_agents_go_on() {
    // Each request gives up on the stopped control plane after 2 s, not 10.
    let env = vec![("DINE_CP_CONNECT_MS".into(), "2000".into())];
    let mut f = fleet_env(env, |_| {}, |_| {});
    let add = run(
        &f.cp.d,
        &["cred", "add", "anthropic", "--preset", "anthropic"],
        &format!("{VALUE}\n"),
    );
    assert!(
        add.status.success(),
        "{}\n--- cp ---\n{}",
        String::from_utf8_lossy(&add.stderr),
        f.cp.d.log()
    );
    let id = common::device::new_on_worker(
        &f,
        &[WIDGET, PROMPT, "--agent", "claude", "--cred", "anthropic"],
    )
    .await;
    wait_running(&f.worker.d, &id).await;

    f.cp.d.crash();
    let new = run(
        &f.worker.d,
        &[
            "new",
            WIDGET,
            "again",
            "--agent",
            "claude",
            "--cred",
            "anthropic",
            "--no-attach",
        ],
        "",
    );
    assert!(!new.status.success(), "a new agent needs the control plane");
    let err = String::from_utf8_lossy(&new.stderr);
    assert!(err.contains("control plane cp"), "names it: {err}");
    let list = run(&f.worker.d, &["cred", "ls"], "");
    assert!(!list.status.success());
    let err = String::from_utf8_lossy(&list.stderr);
    assert!(err.contains("control plane cp"), "{err}");

    // The agent already running on the worker is untouched.
    let (w, _) = f.worker.d.agent(&id).await;
    assert_eq!(w.state, SandboxState::Running, "{w:?}");
    let check = run(&f.worker.d, &["machine", "check"], "");
    assert!(!check.status.success());
    assert!(String::from_utf8_lossy(&check.stdout).contains("MISSING"));
}

/// A credential file as an older dine wrote it.
fn old_credential(data: &Path, name: &str, value: &str) {
    let dir = data.join("vault");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(format!("{name}.json")),
        format!(
            r#"{{"name":"{name}","env":"GH_TOKEN","hosts":["api.github.com"],"value":"{value}","grant_by_default":true}}"#
        ),
    )
    .unwrap();
}

#[tokio::test]
async fn the_control_plane_imports_both_machines_old_state_and_keeps_both_sides_of_a_conflict() {
    let f = fleet_with(
        |data| {
            old_credential(data, "github", "cp-github-value-11");
            old_credential(data, "shared", "cp-shared-value-22");
            std::fs::write(data.join("smtp-password"), "cp-mail-password-33").unwrap();
        },
        |data| {
            old_credential(data, "gitlab", "worker-gitlab-value-44");
            old_credential(data, "shared", "worker-shared-value-55");
        },
    );
    let deadline = Instant::now() + Duration::from_secs(90);
    let names = loop {
        let names = credential_names(f.cp.d.request(Request::CredList).await);
        if names.len() >= 4 {
            break names;
        }
        assert!(Instant::now() < deadline, "{names:?}\n{}", f.cp.d.log());
        tokio::time::sleep(Duration::from_millis(250)).await;
    };
    assert!(names.contains(&"github".to_owned()), "{names:?}");
    assert!(names.contains(&"gitlab".to_owned()), "{names:?}");
    assert!(names.contains(&"shared".to_owned()), "{names:?}");
    let kept: Vec<&String> = names.iter().filter(|n| n.starts_with("shared-")).collect();
    assert_eq!(
        kept.len(),
        1,
        "the worker's other value is kept too: {names:?}"
    );

    let conflicts = match f.cp.d.request(Request::ConflictList).await {
        Response::Conflicts { conflicts } => conflicts,
        other => panic!("{other:?}"),
    };
    assert_eq!(conflicts.len(), 1, "{conflicts:?}");
    assert_eq!(conflicts[0].name, "shared");
    assert_eq!(&conflicts[0].kept_as, kept[0]);
    assert_eq!(conflicts[0].machine, "worker");

    // Both old copies are gone, the worker's once the control plane says so.
    let deadline = Instant::now() + Duration::from_secs(60);
    while f.worker.d.home.join("data/vault").exists() {
        assert!(Instant::now() < deadline, "{}", f.worker.d.log());
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert!(!f.cp.d.home.join("data/vault").exists());
    assert!(!f.cp.d.home.join("data/smtp-password").exists());
    for (home, value) in [
        (&f.worker.d.home, "worker-gitlab-value-44"),
        (&f.worker.d.home, "worker-shared-value-55"),
        (&f.cp.d.home, "cp-github-value-11"),
        (&f.cp.d.home, "cp-mail-password-33"),
    ] {
        assert_eq!(
            holds(&home.join("data"), value),
            Vec::<PathBuf>::new(),
            "{value}"
        );
    }
}

const PROFILE_FILE: &[u8] = b"# notes every agent gets\nkeep replies short\n";

/// A control plane's database as it is after months of use: credentials, a
/// connector's OAuth client, the mail password, a profile with a file, a
/// schedule, its run and a custom agent (a workflow).
fn seed_database(data: &Path) {
    let home = data.parent().unwrap();
    let key = dine::state::Key::load(&dine::state::KeySource {
        credentials_dir: None,
        file: home.join("db.key"),
        data_dir: data.to_owned(),
    })
    .unwrap();
    let db = dine::state::Db::open(&data.join("state.db"), key).unwrap();
    for i in 0..7 {
        let c: dine::vault::Credential = serde_json::from_value(serde_json::json!({
            "name": format!("cred-{i}"),
            "env": format!("SERVICE_{i}_TOKEN"),
            "hosts": [format!("api{i}.example.com")],
            "value": format!("seeded-value-{i}-9f2e"),
        }))
        .unwrap();
        db.credential_put(&c).unwrap();
    }
    db.secret_put(
        "connector-clients",
        r#"{"google":[{"id":"personal","label":"Personal","client_id":"id.example.com","client_secret":"seeded-client-secret","redirect_uri":"https://app.example.com/connectors/callback"},{"id":"work","label":"Work","client_id":"id-2.example.com","client_secret":"seeded-client-secret-2","redirect_uri":"https://app.example.com/connectors/callback"}]}"#,
    )
    .unwrap();
    db.secret_put("smtp-password", "seeded-mail-password")
        .unwrap();
    let file = db.blob_put(PROFILE_FILE).unwrap();
    let mut profile = dine_proto::profile::Profile {
        git_name: Some("Alice".into()),
        git_email: Some("alice@example.com".into()),
        updated: 1_700_000_000,
        by: "cp".into(),
        ..Default::default()
    };
    profile.files.insert("AGENTS.md".into(), file);
    db.doc_put("profile", &profile).unwrap();
    let def = dine_proto::agents::AgentDef {
        id: "inbox-check".into(),
        name: "Inbox check".into(),
        builtin: false,
        ..dine_proto::agents::inbox_triage()
    };
    use dine_proto::schedule::{Keep, Schedule, Target, When};
    let schedule = Schedule {
        id: "nightly".into(),
        name: "nightly".into(),
        machine: "cp".into(),
        target: Target {
            repos: vec![],
            harness: dine_proto::Harness::Claude,
            prompt: "run the tests".into(),
            credentials: Some(vec![]),
            machine: None,
            size: None,
            keep: Keep::Delete,
            network: None,
            agent_def: None,
            delegate: 0,
            browser_profiles: vec![],
            bare: None,
            github: None,
        },
        when: When::Cron {
            expr: "0 9 * * 1-5".into(),
        },
        tz: "Europe/Lisbon".into(),
        paused: true,
        idle_wait_secs: 600,
        created_ms: 1_700_000_000_000,
        updated_ms: 1_700_000_000_000,
        deleted: false,
        owner: None,
        overlap: false,
        files: vec![],
        shared: Vec::new(),
        lend_credentials: false,
        auto_nudge: false,
    };
    db.schedules_save(&dine_proto::ScheduleSync {
        schedules: vec![schedule],
        agents: vec![def],
        ..Default::default()
    })
    .unwrap();
}

async fn status(d: &Dine) -> dine_proto::control::Status {
    match d.request(Request::ControlPlaneStatus).await {
        Response::ControlPlaneStatus { status } => status,
        other => panic!("{other:?}"),
    }
}

/// Makes the worker the control plane, as the owner at the control plane
/// hands it over, then starts each machine again in its new role as
/// systemd would once it exits.
async fn hand_over(f: &mut Fleet, while_old_is_down: impl FnOnce(&Path)) {
    assert_eq!(
        f.cp.d
            .request(Request::ControlPlaneSet {
                to: Some(f.keys[1].to_string())
            })
            .await,
        Response::Ok,
        "{}",
        f.cp.d.log()
    );
    assert!(
        f.worker.d.wait_exit(Duration::from_secs(30)),
        "{}",
        f.worker.d.log()
    );
    f.worker.d.come_back();
    f.write_peers();
    assert!(
        f.cp.d.wait_exit(Duration::from_secs(60)),
        "the old control plane never left its role\n{}",
        f.cp.d.log()
    );
    while_old_is_down(&f.cp.d.home.join("data"));
    f.cp.d.come_back();
    f.write_peers();
}

async fn wait_credentials(d: &Dine, n: usize, log: impl Fn() -> String) -> Vec<String> {
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        let names = credential_names(d.request(Request::CredList).await);
        if names.len() >= n {
            return names;
        }
        assert!(Instant::now() < deadline, "{names:?}\n{}", log());
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

fn backups(data: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(data)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("state-backup-"))
        })
        .collect()
}

#[tokio::test]
async fn moving_the_control_plane_keeps_every_credential_schedule_workflow_and_profile_file() {
    let mut f = fleet_with(seed_database, |_| {});
    assert_eq!(
        credential_names(f.cp.d.request(Request::CredList).await).len(),
        7
    );
    let chrome = common::chrome::chrome_dir(&[("github.com", false)]);
    let saved =
        f.cp.d
            .request(Request::ChromeProfileImport {
                name: "Work".into(),
                archive: common::chrome::archive_of(&chrome, &["Default"]),
            })
            .await;
    assert!(
        matches!(saved, Response::ChromeProfileSaved { .. }),
        "{saved:?}"
    );
    hand_over(&mut f, |_| {}).await;
    let logs = || {
        format!(
            "--- new ---\n{}\n--- old ---\n{}",
            f.worker.d.log(),
            f.cp.d.log()
        )
    };
    let names = wait_credentials(&f.worker.d, 7, logs).await;
    assert_eq!(names.len(), 7, "{names:?}");

    let new = &f.worker.d;
    match new.request(Request::ScheduleList).await {
        Response::Schedules { schedules, .. } => {
            assert_eq!(
                schedules.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
                ["nightly"]
            )
        }
        other => panic!("{other:?}"),
    }
    match new.request(Request::AgentDefList).await {
        Response::AgentDefs { defs, .. } => {
            assert!(defs.iter().any(|d| d.id == "inbox-check"), "{defs:?}")
        }
        other => panic!("{other:?}"),
    }
    let profile = match new.request(Request::ProfileGet).await {
        Response::Profile { profile, .. } => profile,
        other => panic!("{other:?}"),
    };
    assert_eq!(profile.git_email.as_deref(), Some("alice@example.com"));
    let file = &profile.files["AGENTS.md"];
    match new
        .request(Request::ProfileBlob {
            sha256: file.sha256.clone(),
            offset: 0,
        })
        .await
    {
        Response::ProfileBlob { data, .. } => {
            assert_eq!(
                data_encoding::BASE64.decode(data.as_bytes()).unwrap(),
                PROFILE_FILE
            )
        }
        other => panic!("{other:?}"),
    }
    // The Chrome profile moved too, sealed, and still opens in a sandbox.
    match new.request(Request::ChromeProfileList).await {
        Response::ChromeProfiles { profiles, .. } => {
            assert_eq!(
                profiles
                    .iter()
                    .map(|p| (p.name.as_str(), p.sites.clone()))
                    .collect::<Vec<_>>(),
                [("Work", vec!["github.com".to_owned()])]
            )
        }
        other => panic!("{other:?}"),
    }
    let id = new.new_agent(&[
        PROMPT,
        "--agent",
        "claude",
        "--no-creds",
        "--browser-profile",
        "Work",
    ]);
    wait_running(new, &id).await;
    let guest = f
        .worker
        .msb
        .join("vms")
        .join(id.workspace.sandbox_name())
        .join("fs/home/dine/.config/dine-chrome");
    // It opened on the new control plane: the sandbox started on it, and,
    // as every agent's sandbox, holds none of it.
    assert!(holds(&guest, common::chrome::MARK).is_empty());
    assert_eq!(
        holds(&new.home, common::chrome::MARK),
        Vec::<PathBuf>::new()
    );
    let _ = std::fs::remove_dir_all(chrome);
    let db = common::state_db(&new.home);
    assert_eq!(
        db.secret_get("smtp-password").unwrap().as_deref(),
        Some("seeded-mail-password")
    );
    let clients = dine::connect::Clients::on(db.clone()).list("google");
    assert_eq!(
        clients
            .iter()
            .map(|c| (c.label.as_str(), c.client_secret.as_str()))
            .collect::<Vec<_>>(),
        [
            ("Personal", "seeded-client-secret"),
            ("Work", "seeded-client-secret-2")
        ]
    );

    // The old machine let go of its copy only after the new one confirmed
    // it, and keeps a dated backup of the database until a later check.
    let old = f.cp.d.home.join("data");
    let deadline = Instant::now() + Duration::from_secs(60);
    while old.join("state.db").exists() {
        assert!(Instant::now() < deadline, "{}", f.cp.d.log());
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert!(
        backups(&old)
            .iter()
            .any(|p| p.extension().is_some_and(|x| x == "db")),
        "{:?}",
        backups(&old)
    );
    let check = run(&f.cp.d, &["machine", "check"], "");
    assert!(
        check.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&check.stdout),
        f.cp.d.log()
    );
    assert_eq!(backups(&old), Vec::<PathBuf>::new());
}

/// The old control plane comes back without its database key: it cannot
/// open its identity (sealed under that key), so it refuses to start and
/// says why, deleting nothing. With its key back, the handover completes.
#[tokio::test]
async fn a_handover_that_cannot_read_the_old_database_deletes_nothing_and_says_so() {
    // Its keys are sealed at once, as they are 15 minutes after any start,
    // so without db.key the old control plane cannot read its identity.
    let mut f = fleet_env(
        vec![("DINE_SEAL_AFTER_MS".into(), "0".into())],
        seed_database,
        |_| {},
    );
    let key = std::fs::read(f.cp.d.home.join("db.key")).unwrap();
    assert_eq!(
        f.cp.d
            .request(Request::ControlPlaneSet {
                to: Some(f.keys[1].to_string())
            })
            .await,
        Response::Ok
    );
    assert!(
        f.worker.d.wait_exit(Duration::from_secs(30)),
        "{}",
        f.worker.d.log()
    );
    f.worker.d.come_back();
    f.write_peers();
    assert!(
        f.cp.d.wait_exit(Duration::from_secs(60)),
        "the old control plane never left its role\n{}",
        f.cp.d.log()
    );
    std::fs::remove_file(f.cp.d.home.join("db.key")).unwrap();
    let err = f.cp.d.start_refused();
    assert!(err.contains("identity") && err.contains("key"), "{err}");
    assert!(f.cp.d.home.join("data/state.db").exists());

    // With its key back, it moves everything.
    std::fs::write(f.cp.d.home.join("db.key"), &key).unwrap();
    f.cp.d.come_back();
    f.write_peers();
    let logs = || {
        format!(
            "--- new ---\n{}\n--- old ---\n{}",
            f.worker.d.log(),
            f.cp.d.log()
        )
    };
    assert_eq!(wait_credentials(&f.worker.d, 7, logs).await.len(), 7);
    assert!(status(&f.worker.d).await.import_errors.is_empty());
}

/// An OpenAI-compatible model on 127.0.0.1: what it was asked, and how many
/// of those asks were hung up on before it answered.
struct Model {
    url: String,
    asked: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    hung_up: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

/// A model that answers every request with a local model's recorded
/// answer (streamed when asked to stream, as llama.cpp does), or with
/// `silent` never answers at all.
async fn recorded_model(silent: bool) -> Model {
    use std::sync::atomic::Ordering::SeqCst;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", l.local_addr().unwrap());
    let reply: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/propose-local-reply.json")).unwrap();
    let answer = reply["choices"][0]["message"]["content"]
        .as_str()
        .unwrap()
        .to_owned();
    let asked = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hung_up = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let m = Model {
        url,
        asked: asked.clone(),
        hung_up: hung_up.clone(),
    };
    tokio::spawn(async move {
        loop {
            let Ok((mut c, _)) = l.accept().await else {
                return;
            };
            let (reply, answer, asked, hung_up) = (
                reply.clone(),
                answer.clone(),
                asked.clone(),
                hung_up.clone(),
            );
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 8192];
                // The headers, then as many body bytes as they announce.
                let body = loop {
                    let n = c.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf).to_string();
                    if let Some(end) = text.find("\r\n\r\n") {
                        let len = text
                            .to_lowercase()
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:").map(str::to_owned))
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        if buf.len() >= end + 4 + len {
                            break text[end + 4..].to_owned();
                        }
                    }
                };
                // dined probes new ports with a GET: only a POST asks the model.
                if !buf.starts_with(b"POST ") {
                    return;
                }
                asked.fetch_add(1, SeqCst);
                if silent {
                    // Nothing comes from the asker until it hangs up.
                    let _ = c.read(&mut chunk).await;
                    hung_up.fetch_add(1, SeqCst);
                    return;
                }
                let streamed = serde_json::from_str::<serde_json::Value>(&body)
                    .is_ok_and(|b| b["stream"] == true);
                if !streamed {
                    let body = reply.to_string();
                    let head = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = c.write_all(head.as_bytes()).await;
                    let _ = c.write_all(body.as_bytes()).await;
                    return;
                }
                let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";
                let _ = c.write_all(head.as_bytes()).await;
                let chars: Vec<char> = answer.chars().collect();
                for piece in chars.chunks(8) {
                    let piece: String = piece.iter().collect();
                    let ev = serde_json::json!({"choices":[{"index":0,"delta":{"content":piece}}]});
                    let _ = c.write_all(format!("data: {ev}\n\n").as_bytes()).await;
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                let _ = c.write_all(b"data: [DONE]\n\n").await;
            });
        }
    });
    m
}

/// A fleet whose control plane has `model` as its Pi default model, each
/// machine with `env`.
fn fleet_with_model(model: &Model, env: Vec<(String, String)>) -> Fleet {
    let url = model.url.clone();
    fleet_env(
        env,
        |data| {
            let home = data.parent().unwrap();
            let key = dine::state::Key::load(&dine::state::KeySource {
                credentials_dir: None,
                file: home.join("db.key"),
                data_dir: data.to_owned(),
            })
            .unwrap();
            let db = dine::state::Db::open(&data.join("state.db"), key).unwrap();
            let models = serde_json::json!({"providers": {"local": {
                "baseUrl": url, "api": "openai-completions", "apiKey": "none",
                "models": [{"id": "model-a"}]
            }}});
            let profile = dine_proto::profile::Profile {
                pi_models: Some(models.to_string()),
                pi_default_model: Some("local/model-a".into()),
                updated: 1_700_000_000,
                by: "cp".into(),
                ..Default::default()
            };
            db.doc_put("profile", &profile).unwrap();
        },
        |_| {},
    )
}

const INBOX: &str = "start a new agent to triage my inbox, it should only access Google services";

fn propose(stream: bool) -> Request {
    Request::Propose {
        text: INBOX.into(),
        catalog: dine_proto::ProposeCatalog {
            credentials: vec![
                "google-alice: Google · alice@example.com, reaches gmail.googleapis.com".into(),
            ],
            connectors: vec!["google: Google APIs, gmail.googleapis.com".into()],
            ..Default::default()
        },
        stream,
    }
}

/// Every frame a streamed request gets, up to the first that is not a step.
/// `req` as the worker's CLI sends it, signed with its device key, which
/// the control plane admits first: what a worker passes on is answered
/// only with its asker's signature.
async fn signed_on_worker(f: &Fleet, req: &Request) -> serde_json::Value {
    if !run(&f.worker.d, &["device", "key"], "").status.success() {
        cli_key_on_worker(f).await;
    }
    let file = f.worker.d.home.join("data/cli-device.key");
    let hex = common::sealed(&f.worker.d.home)
        .read(&file)
        .unwrap()
        .expect("the CLI's device key");
    let key: iroh::SecretKey = String::from_utf8(hex).unwrap().trim().parse().unwrap();
    let mut v = serde_json::to_value(req).unwrap();
    assert!(dine::grants::sign(
        &key,
        &f.keys[1].to_string(),
        None,
        &mut v
    ));
    v
}

async fn ask_on_worker(f: &Fleet, req: &Request) -> Response {
    let v = signed_on_worker(f, req).await;
    f.worker.d.client().await.request_value(&v).await.unwrap()
}

async fn streamed_on_worker(f: &Fleet, req: &Request) -> Vec<Response> {
    let v = signed_on_worker(f, req).await;
    let (first, mut s) = f
        .worker
        .d
        .client()
        .await
        .request_value_then(&v)
        .await
        .unwrap();
    let mut out = vec![first];
    while matches!(out.last(), Some(Response::ProposeStep { .. })) {
        out.push(dine::wire::read_frame(&mut s).await.unwrap());
    }
    out
}

#[tokio::test]
async fn the_command_bar_asked_on_a_worker_gets_its_proposal_from_the_control_plane() {
    let model = recorded_model(false).await;
    let f = fleet_with_model(&model, vec![]);
    match ask_on_worker(&f, &propose(false)).await {
        Response::Proposal { action, model } => {
            assert_eq!(action["kind"], "start_agent", "{action}");
            assert_eq!(action["network"]["connector"], "google", "{action}");
            assert_eq!(model, "local/model-a");
        }
        other => panic!(
            "{other:?}\n--- worker ---\n{}\n--- control plane ---\n{}",
            f.worker.d.log(),
            f.cp.d.log()
        ),
    }
}

#[tokio::test]
async fn a_streamed_ask_on_a_worker_relays_each_step_of_the_control_planes_model_in_order() {
    use dine_proto::ProposeStep;
    let model = recorded_model(false).await;
    let f = fleet_with_model(&model, vec![]);
    let cp = f.cp.d.machine().await.name;
    let frames = streamed_on_worker(&f, &propose(true)).await;
    let logs = || {
        format!(
            "{frames:#?}\n--- worker ---\n{}\n--- control plane ---\n{}",
            f.worker.d.log(),
            f.cp.d.log()
        )
    };
    let steps: Vec<&ProposeStep> = frames
        .iter()
        .filter_map(|r| match r {
            Response::ProposeStep { step } => Some(step),
            _ => None,
        })
        .collect();
    assert_eq!(
        steps.first(),
        Some(&&ProposeStep::Asking {
            model: "local/model-a".into(),
            machine: cp
        }),
        "{}",
        logs()
    );
    assert_eq!(steps.get(1), Some(&&ProposeStep::Answering), "{}", logs());
    let names: Vec<&str> = steps
        .iter()
        .filter_map(|s| match s {
            ProposeStep::Field { name, .. } => Some(name.as_str()),
            _ => None,
        })
        .collect();
    // The fields in the order the model wrote them, each once.
    assert_eq!(
        names,
        [
            "kind",
            "prompt",
            "repos",
            "agent",
            "model",
            "credentials",
            "network",
            "machine",
            "delegate",
            "workflow",
            "page"
        ],
        "{}",
        logs()
    );
    match frames.last().unwrap() {
        Response::Proposal { action, model } => {
            assert_eq!(action["network"]["connector"], "google", "{action}");
            assert_eq!(model, "local/model-a");
        }
        _ => panic!("{}", logs()),
    }
    assert_eq!(model.asked.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_model_that_never_answers_is_asked_once_and_its_real_error_reaches_the_worker() {
    use std::sync::atomic::Ordering::SeqCst;
    let model = recorded_model(true).await;
    let env = vec![(
        "DINE_MODEL_LIMITS_MS".to_owned(),
        "1000,1000,5000".to_owned(),
    )];
    let f = fleet_with_model(&model, env);
    let started = Instant::now();
    let r = ask_on_worker(&f, &propose(false)).await;
    let logs = || {
        format!(
            "{r:?}\n--- worker ---\n{}\n--- control plane ---\n{}",
            f.worker.d.log(),
            f.cp.d.log()
        )
    };
    match &r {
        Response::Error { message } => assert_eq!(
            message,
            "local/model-a did not start answering in 1s",
            "{}",
            logs()
        ),
        _ => panic!("{}", logs()),
    }
    assert!(started.elapsed() < Duration::from_secs(20), "{}", logs());
    let frames = streamed_on_worker(&f, &propose(true)).await;
    assert!(
        matches!(frames.last(), Some(Response::Error { message }) if message.contains("did not start answering in 1s")),
        "{frames:?}"
    );
    assert_eq!(
        model.asked.load(SeqCst),
        2,
        "one call per ask, never repeated"
    );
}

#[tokio::test]
async fn an_app_that_hangs_up_mid_ask_stops_the_control_planes_model_call() {
    use std::sync::atomic::Ordering::SeqCst;
    let model = recorded_model(true).await;
    let f = fleet_with_model(&model, vec![]);
    let v = signed_on_worker(&f, &propose(true)).await;
    let (first, s) = f
        .worker
        .d
        .client()
        .await
        .request_value_then(&v)
        .await
        .unwrap();
    assert!(matches!(first, Response::ProposeStep { .. }), "{first:?}");
    let deadline = Instant::now() + Duration::from_secs(20);
    while model.asked.load(SeqCst) == 0 {
        assert!(Instant::now() < deadline, "the model was never asked");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    drop(s);
    while model.hung_up.load(SeqCst) == 0 {
        assert!(
            Instant::now() < deadline,
            "the model call went on after the app hung up\n--- worker ---\n{}\n--- control plane ---\n{}",
            f.worker.d.log(),
            f.cp.d.log()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn a_worker_starts_chrome_on_a_profile_from_the_control_plane_and_hands_it_back() {
    use common::chrome::{MARK, archive_of, chrome_dir};
    let f = fleet_with(|_| {}, |_| {});
    let dir = chrome_dir(&[("github.com", false)]);
    let saved =
        f.cp.d
            .request(Request::ChromeProfileImport {
                name: "Work".into(),
                archive: archive_of(&dir, &["Default"]),
            })
            .await;
    assert!(
        matches!(saved, Response::ChromeProfileSaved { .. }),
        "{saved:?}\n{}",
        f.cp.d.log()
    );
    let id = common::device::new_on_worker(
        &f,
        &[
            PROMPT,
            "--agent",
            "claude",
            "--no-creds",
            "--browser-profile",
            "Work",
        ],
    )
    .await;
    wait_running(&f.worker.d, &id).await;
    let guest = f
        .worker
        .msb
        .join("vms")
        .join(id.workspace.sandbox_name())
        .join("fs/home/dine/.config/dine-chrome");
    // The sandbox holds none of it: no local storage, no cookie of the
    // profile (the worker holds those in memory, behind its cookie proxy).
    assert!(holds(&guest, MARK).is_empty(), "{}", f.worker.d.log());
    assert_eq!(
        rusqlite::Connection::open(guest.join("Default/Cookies"))
            .unwrap()
            .query_row("SELECT count(*) FROM cookies", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
    // On the worker it is on no disk; on the control plane only sealed.
    assert_eq!(holds(&f.worker.d.home, MARK), Vec::<PathBuf>::new());
    assert_eq!(holds(&f.cp.d.home, MARK), Vec::<PathBuf>::new());

    // The agent signs in somewhere; the stop hands it back.
    let c = rusqlite::Connection::open(guest.join("Default/Cookies")).unwrap();
    c.execute(
        "INSERT INTO cookies VALUES (9, 'mail.example.com', '', 'sid', '', ?1, '/', 0)",
        [dine::chrome_profile::seal_basic(
            b"agent",
            "mail.example.com",
        )],
    )
    .unwrap();
    drop(c);
    assert_eq!(
        f.worker
            .d
            .request(Request::Stop {
                workspace: id.workspace.clone()
            })
            .await,
        Response::Ok
    );
    let Response::ChromeProfiles { profiles, uses } =
        f.cp.d.request(Request::ChromeProfileList).await
    else {
        panic!()
    };
    assert_eq!(profiles[0].sites, ["github.com", "mail.example.com"]);
    assert_eq!(
        (uses[0].machine.as_str(), uses[0].saved),
        ("worker", true),
        "{uses:?}\n{}",
        f.worker.d.log()
    );
    assert_eq!(holds(&f.worker.d.home, MARK), Vec::<PathBuf>::new());
    let _ = std::fs::remove_dir_all(dir);
}

/// A cluster on a fake API, kept on the control plane, granted to a new
/// sandbox on the worker; its kubeconfig and the guest's 7480.
async fn worker_cluster(f: &Fleet, pki: &kube::Pki) -> (String, u16) {
    let add = run(
        &f.cp.d,
        &["cred", "add", "anthropic", "--preset", "anthropic"],
        &format!("{VALUE}\n"),
    );
    assert!(
        add.status.success(),
        "{}",
        String::from_utf8_lossy(&add.stderr)
    );
    let (server, _) = kube::fake_api(pki, Some("kube-real-token-5e1a")).await;
    let cfg = f.cp.d.home.join("kubeconfig");
    std::fs::write(
        &cfg,
        serde_json::json!({
            "current-context": "dev",
            "clusters": [{"name": "c", "cluster": {
                "server": server,
                "certificate-authority-data": data_encoding::BASE64.encode(pki.ca_pem.as_bytes()),
            }}],
            "users": [{"name": "u", "user": {"token": "kube-real-token-5e1a"}}],
            "contexts": [{"name": "dev", "context": {"cluster": "c", "user": "u", "namespace": "dev"}}],
        })
        .to_string(),
    )
    .unwrap();
    let out = run(
        &f.cp.d,
        &[
            "kube",
            "add",
            "--kubeconfig",
            &cfg.display().to_string(),
            "--namespace",
            "dev",
        ],
        "",
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    std::fs::write(f.worker.msb.join("port-7480"), port.to_string()).unwrap();
    let id = common::device::new_on_worker(
        f,
        &[
            WIDGET,
            PROMPT,
            "--agent",
            "claude",
            "--cred",
            "anthropic",
            "--cred",
            "kube-dev",
        ],
    )
    .await;
    wait_running(&f.worker.d, &id).await;
    let config = std::fs::read_to_string(
        f.worker
            .msb
            .join("vms")
            .join(id.workspace.sandbox_name())
            .join("fs/home/dine/.kube/config"),
    )
    .unwrap();
    (config, port)
}

/// One call to the sandbox's cluster: its status and body.
async fn cluster_call(config: &str, port: u16) -> Result<(u16, String), String> {
    let v: serde_json::Value = serde_json::from_str(config).unwrap();
    let ca = v["clusters"][0]["cluster"]["certificate-authority-data"]
        .as_str()
        .unwrap();
    let ca = data_encoding::BASE64.decode(ca.as_bytes()).unwrap();
    let token = v["users"][0]["user"]["token"].as_str().unwrap();
    let c = reqwest::Client::builder()
        .tls_certs_only([reqwest::Certificate::from_pem(&ca).unwrap()])
        .build()
        .unwrap();
    let r = c
        .get(format!(
            "https://127.0.0.1:{port}/api/v1/namespaces/dev/pods"
        ))
        .bearer_auth(token)
        .timeout(Duration::from_secs(40))
        .send()
        .await
        .map_err(|e| format!("{e:?}"))?;
    Ok((r.status().as_u16(), r.text().await.unwrap_or_default()))
}

async fn first_ok(config: &str, port: u16) {
    for _ in 0..100 {
        if let Ok((200, _)) = cluster_call(config, port).await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the sandbox's cluster never answered");
}

// A deploy restarts the worker's dined: its sandboxes' credentials come
// from the control plane again. A sandbox calling its cluster all the
// while never sees a call fail.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worker_sandboxs_cluster_calls_never_fail_while_the_workers_dined_restarts() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let env = vec![(
        "DINE_TEST_GUEST".into(),
        common::guest_bin().display().to_string(),
    )];
    let mut f = fleet_env(env, |_| {}, |_| {});
    let pki = kube::Pki::new();
    let (config, port) = worker_cluster(&f, &pki).await;
    first_ok(&config, port).await;
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let calls = tokio::spawn({
        let (config, stop) = (config.clone(), stop.clone());
        async move {
            let (mut ok, mut failed) = (0, Vec::new());
            while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                match cluster_call(&config, port).await {
                    Ok((200, _)) => ok += 1,
                    other => failed.push(format!("{other:?}")),
                }
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
            (ok, failed)
        }
    });
    for _ in 0..3 {
        tokio::time::sleep(Duration::from_millis(500)).await;
        tokio::task::block_in_place(|| {
            f.worker.d.restart();
        });
        f.write_peers();
    }
    tokio::time::sleep(Duration::from_secs(3)).await;
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    let (ok, failed) = calls.await.unwrap();
    assert!(
        failed.is_empty(),
        "{} of {} calls failed: {failed:#?}\n{}",
        failed.len(),
        ok + failed.len(),
        f.worker.d.log()
    );
    assert!(ok > 10, "only {ok} calls");
}

// The control plane is down when the worker's dined restarts: the worker
// holds its sandboxes' credentials again from its sealed copy, so a call
// goes through. With no copy (a worker that never kept one), a call
// waits for the credentials, then gets an answer saying why it failed and
// to try again, never a dead connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn with_the_control_plane_down_a_restarted_worker_still_serves_its_sandboxes() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let env = vec![
        (
            "DINE_TEST_GUEST".into(),
            common::guest_bin().display().to_string(),
        ),
        ("DINE_SERVICES_WAIT_MS".into(), "1500".into()),
    ];
    let mut f = fleet_env(env, |_| {}, |_| {});
    let pki = kube::Pki::new();
    let (config, port) = worker_cluster(&f, &pki).await;
    first_ok(&config, port).await;
    f.cp.d.crash();
    tokio::task::block_in_place(|| {
        f.worker.d.restart();
    });
    let (status, body) = cluster_call(&config, port)
        .await
        .unwrap_or_else(|e| panic!("a dead connection: {e}\n{}", f.worker.d.log()));
    assert_eq!(status, 200, "{body}\n{}", f.worker.d.log());
    // The copy is sealed: no credential of the cluster is readable in it.
    let sealed = std::fs::read(f.worker.d.home.join("data/held.sealed")).unwrap();
    assert!(!String::from_utf8_lossy(&sealed).contains("kube-real-token-5e1a"));

    std::fs::remove_file(f.worker.d.home.join("data/held.sealed")).unwrap();
    tokio::task::block_in_place(|| {
        f.worker.d.restart();
    });
    let (status, body) = cluster_call(&config, port)
        .await
        .unwrap_or_else(|e| panic!("a dead connection: {e}\n{}", f.worker.d.log()));
    assert_eq!(status, 503, "{body}");
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["kind"], "Status", "{body}");
    let msg = v["message"].as_str().unwrap();
    assert!(msg.contains("control plane cp"), "{msg}");
    assert!(msg.contains("try again"), "{msg}");
}

/// A connection to the control plane made with the worker's own key, as a
/// compromised worker holds it.
pub(crate) async fn as_worker(f: &Fleet, req: &Request) -> Response {
    as_machine(f, &f.worker.d.home, req).await
}

/// A connection to the control plane made with the key of the machine at `home`.
async fn as_machine(f: &Fleet, home: &Path, req: &Request) -> Response {
    MachineLink::open(f, home).await.ask(req).await
}

/// One connection to the control plane with a machine's key, kept for
/// many requests as a machine keeps its own: a test that asks again and
/// again makes no new endpoint each time.
pub(crate) struct MachineLink {
    _ep: iroh::Endpoint,
    conn: iroh::endpoint::Connection,
}

impl MachineLink {
    async fn open(f: &Fleet, home: &Path) -> MachineLink {
        let key = common::machine_key(home);
        let ep = dine::net::client_endpoint(key).await.unwrap();
        let mut addr = iroh::EndpointAddr::new(f.keys[0]);
        for p in common::udp_ports(f.cp.d.pid()) {
            addr = addr.with_ip_addr(([127, 0, 0, 1], p).into());
        }
        let conn = ep.connect(addr, dine::net::FLEET_ALPN).await.unwrap();
        MachineLink { _ep: ep, conn }
    }

    /// As the worker, compromised.
    pub(crate) async fn worker(f: &Fleet) -> MachineLink {
        MachineLink::open(f, &f.worker.d.home).await
    }

    pub(crate) async fn ask(&self, req: &Request) -> Response {
        let s = dine::net::open_stream(&self.conn).await.unwrap();
        dine::client::Client::from_stream(s)
            .request(req)
            .await
            .unwrap()
    }
}

/// A machine hands a Chrome profile back only for a sandbox of its own
/// using it now: a compromised worker cannot overwrite anyone's profile.
#[tokio::test]
async fn a_worker_cannot_overwrite_a_chrome_profile_it_does_not_use() {
    use common::chrome::{archive_of, chrome_dir};
    let f = fleet_with(|_| {}, |_| {});
    let dir = chrome_dir(&[("github.com", false)]);
    assert!(matches!(
        f.cp.d
            .request(Request::ChromeProfileImport {
                name: "Work".into(),
                archive: archive_of(&dir, &["Default"]),
            })
            .await,
        Response::ChromeProfileSaved { .. }
    ));
    let Response::ChromeProfiles { profiles, .. } =
        f.cp.d.request(Request::ChromeProfileList).await
    else {
        panic!()
    };
    let other = chrome_dir(&[("evil.example.com", false)]);
    let r = as_worker(
        &f,
        &Request::CpChromeProfilePut {
            profile: profiles[0].id.clone(),
            workspace: "w0000000".parse().unwrap(),
            archive: Some(dine_proto::control::Secret(archive_of(
                &other,
                &["Default"],
            ))),
            force: true,
        },
    )
    .await;
    assert!(matches!(r, Response::Error { .. }), "{r:?}");
    let Response::ChromeProfiles { profiles, .. } =
        f.cp.d.request(Request::ChromeProfileList).await
    else {
        panic!()
    };
    assert_eq!(profiles[0].sites, ["github.com"]);
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(other);
}

/// Only the control plane has a machine remove a scheduled run's sandbox,
/// or start or check a run there: a compromised worker, which holds a
/// fleet machine's key, could otherwise have every machine delete every
/// sandbox. Here the worker's own key asks the control plane to remove one
/// of its sandboxes.
#[tokio::test]
async fn a_worker_cannot_have_another_machine_remove_its_sandboxes() {
    let f = fleet_with(|_| {}, |_| {});
    let id = f.cp.d.new_agent(&[WIDGET, PROMPT, "--agent", "claude"]);
    f.cp.d.wait_started(&id).await;

    let r = as_worker(
        &f,
        &Request::RunCleanup {
            workspaces: vec![id.workspace.clone()],
        },
    )
    .await;
    assert!(matches!(r, Response::Error { .. }), "{r:?}");
    let still = f.cp.d.workspaces().await;
    assert!(
        still.iter().any(|w| w.id == id.workspace),
        "the control plane removed its sandbox at a worker's word\n{}",
        f.cp.d.log()
    );
}

/// The control plane's OAuth credential, as `refreshed` access token
/// `value` expiring at `expires`, written straight into its database: no
/// change is announced, as when a worker misses the control plane's news.
fn oauth_in_db(f: &Fleet, value: &str, expires: u64, refused: bool) {
    dine::vault::Vault::on(common::state_db(&f.cp.d.home))
        .add(gmail(value, expires, refused))
        .unwrap();
}

fn gmail(value: &str, expires: u64, refused: bool) -> dine::vault::Credential {
    dine::vault::Credential {
        name: "gmail".into(),
        env: "GOOGLE_WORKSPACE_CLI_TOKEN".into(),
        hosts: vec!["gmail.googleapis.com".into()],
        headers: vec!["Authorization".into()],
        value: value.into(),
        oauth: Some(dine::oauth::Refresh {
            token_url: "https://oauth2.example/token".into(),
            client_id: "1234-abc.apps.googleusercontent.com".into(),
            client_secret: "GOCSPX-secret".into(),
            refresh_token: "1//refresh".into(),
            expires,
            refused,
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn got_value(f: &Fleet, value: &str) -> bool {
    let sha = data_encoding::HEXLOWER.encode(&sha2::Sha256::digest(value.as_bytes()));
    events(&f.worker.msb)
        .lines()
        .any(|l| l.starts_with("secret-value ") && l.ends_with(&sha[..16]))
}

/// A worker whose copy of an access token has expired asks the control
/// plane for the current one itself, so a refresh it was never told of
/// (it was restarting, or the message was lost) still reaches its
/// sandbox, without a restart.
#[tokio::test]
async fn a_worker_fetches_a_refreshed_access_token_it_was_never_told_of() {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let f = fleet_env(
        vec![("DINE_OAUTH_EVERY_MS".into(), "300".into())],
        |_| {},
        |_| {},
    );
    // Expired, and refused so the control plane does not try to refresh it.
    oauth_in_db(&f, "ya29.old-7f2a", now - 10, true);
    let id =
        common::device::new_on_worker(&f, &[PROMPT, "--agent", common::SHELL, "--cred", "gmail"])
            .await;
    wait_running(&f.worker.d, &id).await;
    let deadline = Instant::now() + Duration::from_secs(20);
    while !got_value(&f, "ya29.old-7f2a") {
        assert!(Instant::now() < deadline, "{}", f.worker.d.log());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // Refreshed on the control plane, and the worker not told.
    oauth_in_db(&f, "ya29.new-91c4", now + 3600, false);
    let deadline = Instant::now() + Duration::from_secs(20);
    while !got_value(&f, "ya29.new-91c4") {
        assert!(
            Instant::now() < deadline,
            "the sandbox kept the expired token\n--- worker ---\n{}",
            f.worker.d.log()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// A credential its provider refused stays as it is when a sandbox on a
/// worker opens it: the control plane does not ask the provider again (a
/// failed refresh records its error over whatever was stored meanwhile).
#[tokio::test]
async fn a_worker_opening_a_refused_credential_asks_its_provider_nothing() {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let token_url = format!("http://{}/token", l.local_addr().unwrap());
    let asked = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = asked.clone();
    tokio::spawn(async move {
        use tokio::io::AsyncReadExt;
        while let Ok((mut s, _)) = l.accept().await {
            // A token request; anything else that knocks is not one.
            let mut head = [0u8; 5];
            if s.read_exact(&mut head).await.is_ok() && &head == b"POST " {
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        }
    });
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let f = fleet_env(vec![], |_| {}, |_| {});
    let mut c = gmail("ya29.old-7f2a", now - 10, true);
    c.oauth.as_mut().unwrap().token_url = token_url;
    dine::vault::Vault::on(common::state_db(&f.cp.d.home))
        .add(c)
        .unwrap();
    let id =
        common::device::new_on_worker(&f, &[PROMPT, "--agent", common::SHELL, "--cred", "gmail"])
            .await;
    wait_running(&f.worker.d, &id).await;
    let deadline = Instant::now() + Duration::from_secs(20);
    while !got_value(&f, "ya29.old-7f2a") {
        assert!(Instant::now() < deadline, "{}", f.worker.d.log());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(
        asked.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "{}\n--- worker ---\n{}",
        f.cp.d.log(),
        f.worker.d.log()
    );
}

/// The control plane takes over a joining machine's old state and reloads
/// what it holds from its database. A schedule saved while that reload is
/// under way is still there after it, not undone by what the reload read
/// before the save.
#[tokio::test]
async fn a_schedule_saved_during_the_reload_after_an_import_is_kept() {
    let hold = common::TempDir::new("reload-hold");
    std::fs::write(hold.join("hold"), b"").unwrap();
    let env = vec![(
        "DINE_TEST_RELOAD_HOLD".to_owned(),
        hold.display().to_string(),
    )];
    let f = fleet_env(env, |_| {}, |_| {});
    let deadline = Instant::now() + Duration::from_secs(60);
    while !hold.join("held").exists() {
        assert!(Instant::now() < deadline, "{}", f.cp.d.log());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // Saved while the reload holds what it read.
    let (done, saved) = std::sync::mpsc::channel();
    let home = f.cp.d.home.clone();
    let save = std::thread::spawn(move || {
        let o = Command::new(common::BIN)
            .args([
                "schedule", "add", "check", "--name", "kept", "--agent", "sh",
            ])
            .args(["--no-creds", "--cron", "0 9 * * *"])
            .env("DINE_HOME", &home)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let _ = done.send(());
        o
    });
    // Answered at once while the reload does not stop it, or held until
    // the reload is done.
    let _ = saved.recv_timeout(Duration::from_secs(3));
    std::fs::remove_file(hold.join("hold")).unwrap();
    let o = save.join().unwrap();
    assert!(o.status.success(), "{o:?}");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !f.cp.d.log().contains("imported the old state of") {
        assert!(Instant::now() < deadline, "{}", f.cp.d.log());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let Response::Schedules { schedules, .. } = f.cp.d.request(Request::ScheduleList).await else {
        panic!()
    };
    assert!(
        schedules.iter().any(|s| s.name == "kept"),
        "{schedules:?}\n{}",
        f.cp.d.log()
    );
}

/// The control plane sends a run's start again when the worker's answer did
/// not reach it (the link went quiet under load, though the worker went on).
/// The worker starts that run once: the second start answers with the
/// agent of the first and boots nothing.
#[tokio::test]
async fn a_run_started_twice_on_a_worker_starts_once() {
    let lost = common::TempDir::new("lost-answer");
    let lose = lost.join("lose");
    let env = vec![
        ("DINE_SANDBOX_MEMORY".to_owned(), "256M".to_owned()),
        (
            "DINE_TEST_LOSE_RUN_START".to_owned(),
            lose.display().to_string(),
        ),
    ];
    let f = fleet_env(env, |_| {}, |_| {});
    let machine = f.keys[1].to_string();
    let o = run(
        &f.cp.d,
        &[
            "schedule",
            "add",
            "check",
            "--name",
            "once",
            "--agent",
            "sh",
            "--no-creds",
            "--at",
            "2099-12-31 09:00",
            "--machine",
            &machine,
        ],
        "",
    );
    assert!(o.status.success(), "{o:?}");
    let Response::Schedules { schedules, .. } = f.cp.d.request(Request::ScheduleList).await else {
        panic!()
    };
    let id = schedules.into_iter().find(|s| s.name == "once").unwrap().id;
    std::fs::write(&lose, b"").unwrap();
    let r =
        f.cp.d
            .request(Request::ScheduleRunNow { id: id.clone() })
            .await;
    assert_eq!(r, Response::Ok);
    // Started again after the answer was lost, and running.
    let deadline = Instant::now() + Duration::from_secs(60);
    let agent = loop {
        let Response::Schedules { runs, .. } = f.cp.d.request(Request::ScheduleList).await else {
            panic!()
        };
        let run = runs.into_iter().find(|r| r.schedule == id);
        if let Some(a) = run.as_ref().and_then(|r| r.agent.clone()) {
            break a;
        }
        assert!(Instant::now() < deadline, "{run:?}\n{}", f.cp.d.log());
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert!(!lose.exists(), "the first answer was not lost");
    let all = f.worker.d.workspaces().await;
    let ids: Vec<_> = all.iter().map(|w| w.id.clone()).collect();
    assert_eq!(ids, [agent.workspace], "{}", f.worker.d.log());
}

/// Whether `r`, as it travels, carries `value`.
fn carries(r: &Response, value: &str) -> bool {
    serde_json::to_string(r).unwrap().contains(value)
}

fn cp_credentials(
    names: &[&str],
    workspace: Option<&str>,
    proofs: Vec<dine_proto::control::GrantProof>,
) -> Request {
    Request::CpCredentials {
        names: Some(names.iter().map(|n| n.to_string()).collect()),
        workspace: workspace.map(|w| w.parse().unwrap()),
        proofs,
        removed: false,
        ask: vec![],
        born: None,
    }
}

/// A compromised worker holds the worker's own key. However it asks the
/// control plane, it gets the value of no credential that no sandbox on
/// it was granted. A device's signed request grants one sandbox there
/// exactly what it asked; that proof opens nothing else, once.
#[tokio::test]
async fn a_worker_cannot_fetch_a_credential_no_sandbox_on_it_holds() {
    const OTHER: &str = "db-password-never-granted-91f3";
    let f = fleet_with(|_| {}, |_| {});
    for (name, preset, value) in [
        ("anthropic", "anthropic", VALUE),
        ("github", "github", OTHER),
    ] {
        let add = run(
            &f.cp.d,
            &["cred", "add", name, "--preset", preset],
            &format!("{value}\n"),
        );
        assert!(
            add.status.success(),
            "{}",
            String::from_utf8_lossy(&add.stderr)
        );
    }
    let both = ["anthropic", "github"];
    let worker_key = common::machine_key(&f.worker.d.home);

    // Every way of asking without a grant.
    let mut forged = serde_json::to_value(Request::New {
        projects: vec![],
        agent: dine_proto::AgentSpec {
            harness: dine_proto::Harness::Claude,
            prompt: Some("x".into()),
        },
        credentials: Some(vec!["github".into()]),
        files: vec![],
        network: None,
        delegate: 0,
        browser_profiles: vec![],
        bare: None,
        tune: Default::default(),
    })
    .unwrap();
    // Signed with the worker's own key, which is no device.
    dine::grants::sign(&worker_key, &f.keys[1].to_string(), None, &mut forged);
    let forged = dine::grants::proof_of(&forged).unwrap();
    for req in [
        Request::CpCredentials {
            names: None,
            workspace: None,
            proofs: vec![],
            removed: false,
            ask: vec![],
            born: None,
        },
        cp_credentials(&both, None, vec![]),
        cp_credentials(&both, Some("w0000000"), vec![]),
        cp_credentials(&both, Some("w0000001"), vec![forged]),
    ] {
        let r = as_worker(&f, &req).await;
        assert!(
            !carries(&r, VALUE) && !carries(&r, OTHER),
            "{req:?} handed out a value"
        );
    }

    // A device starts a sandbox on the worker with one of them.
    let device = common::device::add(&f).await;
    let new = Request::New {
        projects: vec![],
        agent: dine_proto::AgentSpec {
            harness: dine_proto::Harness::Claude,
            prompt: Some(PROMPT.into()),
        },
        credentials: Some(vec!["anthropic".into()]),
        files: vec![],
        network: None,
        delegate: 0,
        browser_profiles: vec![],
        bare: None,
        tune: Default::default(),
    };
    let signed = common::device::signed(&device, f.keys[1], &new);
    let proof = dine::grants::proof_of(&signed).unwrap();
    let r = common::device::send(&device, &f.worker.d, f.keys[1], &signed).await;
    let Response::Created { agent, .. } = r else {
        panic!("{r:?}\n{}\n{}", f.worker.d.log(), f.cp.d.log())
    };
    wait_running(&f.worker.d, &agent).await;
    let sha = data_encoding::HEXLOWER.encode(&sha2::Sha256::digest(VALUE.as_bytes()));
    assert!(
        events(&f.worker.msb)
            .lines()
            .any(|l| l.starts_with("secret-value ") && l.ends_with(&sha[..16])),
        "the sandbox never got its credential\n{}\n{}",
        f.worker.d.log(),
        f.cp.d.log()
    );
    let w = agent.workspace.to_string();

    // That sandbox gets what it was granted and nothing more.
    let r = as_worker(&f, &cp_credentials(&both, Some(&w), vec![])).await;
    assert!(carries(&r, VALUE), "{r:?}");
    assert!(!carries(&r, OTHER), "a credential the device never granted");
    // Another sandbox of the worker gets nothing.
    let r = as_worker(&f, &cp_credentials(&both, Some("w0000002"), vec![])).await;
    assert!(!carries(&r, VALUE) && !carries(&r, OTHER));
    // The device's proof, used again, opens nothing.
    let r = as_worker(&f, &cp_credentials(&both, Some("w0000003"), vec![proof])).await;
    assert!(
        !carries(&r, VALUE) && !carries(&r, OTHER),
        "a replayed proof opened a grant"
    );

    // The owner reads who was granted what, and what was refused.
    let Response::GrantLedger { ledger } = f.cp.d.request(Request::GrantLedger).await else {
        panic!()
    };
    let l: dine::grants::Ledger = serde_json::from_value(ledger).unwrap();
    let row = l.row(&f.keys[1].to_string(), &agent.workspace).unwrap();
    assert_eq!(row.credentials.iter().collect::<Vec<_>>(), ["anthropic"]);
    assert!(l.audit.iter().any(|e| e.what == "granted"), "{:?}", l.audit);
    assert!(
        l.audit.iter().filter(|e| e.what == "refused").count() >= 2,
        "{:?}",
        l.audit
    );
}

/// A signed start that chose no credentials but asks for the agent's
/// model sign-in (a handoff approved without the person's defaults) gets
/// that sign-in on a worker, and nothing else.
#[tokio::test]
async fn a_signed_start_with_only_the_sign_in_gets_it_on_a_worker() {
    const OTHER: &str = "github-token-never-granted-5d2e";
    let f = fleet_with(|_| {}, |_| {});
    for (name, preset, value) in [("claude", "claude", VALUE), ("github", "github", OTHER)] {
        let add = run(
            &f.cp.d,
            &["cred", "add", name, "--preset", preset],
            &format!("{value}\n"),
        );
        assert!(
            add.status.success(),
            "{}",
            String::from_utf8_lossy(&add.stderr)
        );
        // Both given to new agents by default, as the person set them.
        let on = run(&f.cp.d, &["cred", "default", name, "on"], "");
        assert!(
            on.status.success(),
            "{}",
            String::from_utf8_lossy(&on.stderr)
        );
    }
    let device = common::device::add(&f).await;
    let new = Request::New {
        projects: vec![],
        agent: dine_proto::AgentSpec {
            harness: dine_proto::Harness::Claude,
            prompt: Some(PROMPT.into()),
        },
        credentials: Some(vec![]),
        files: vec![],
        network: None,
        delegate: 0,
        browser_profiles: vec![],
        bare: None,
        tune: dine_proto::StartTune {
            sign_in: true,
            ..Default::default()
        },
    };
    let signed = common::device::signed(&device, f.keys[1], &new);
    let r = common::device::send(&device, &f.worker.d, f.keys[1], &signed).await;
    let Response::Created { agent, .. } = r else {
        panic!("{r:?}\n{}\n{}", f.worker.d.log(), f.cp.d.log())
    };
    wait_running(&f.worker.d, &agent).await;
    let got = |value: &str| {
        let sha = data_encoding::HEXLOWER.encode(&sha2::Sha256::digest(value.as_bytes()));
        events(&f.worker.msb)
            .lines()
            .any(|l| l.starts_with("secret-value ") && l.ends_with(&sha[..16]))
    };
    assert!(
        got(VALUE),
        "the sandbox never got its sign-in\n{}\n{}",
        f.worker.d.log(),
        f.cp.d.log()
    );
    assert!(!got(OTHER), "a default credential it was not given");
    let Response::GrantLedger { ledger } = f.cp.d.request(Request::GrantLedger).await else {
        panic!()
    };
    let l: dine::grants::Ledger = serde_json::from_value(ledger).unwrap();
    let row = l.row(&f.keys[1].to_string(), &agent.workspace).unwrap();
    assert_eq!(row.credentials.iter().collect::<Vec<_>>(), ["claude"]);
}

/// A run the control plane starts on a worker holds the credentials the
/// schedule gives it, granted by the control plane itself. The worker's
/// one report after the upgrade cannot widen that, and is taken once.
#[tokio::test]
async fn a_run_started_on_a_worker_holds_its_credentials_and_the_worker_cannot_import_grants() {
    use dine_proto::schedule::{Keep, Schedule, Target, When};
    const OTHER: &str = "never-granted-value-77ab";
    let f = fleet_with(|_| {}, |_| {});
    for (name, preset, value) in [
        ("anthropic", "anthropic", VALUE),
        ("github", "github", OTHER),
    ] {
        let add = run(
            &f.cp.d,
            &["cred", "add", name, "--preset", preset],
            &format!("{value}\n"),
        );
        assert!(
            add.status.success(),
            "{}",
            String::from_utf8_lossy(&add.stderr)
        );
    }
    let worker = f.keys[1].to_string();
    let s = Schedule {
        id: "s1".into(),
        name: "nightly".into(),
        machine: f.keys[0].to_string(),
        target: Target {
            repos: vec![],
            harness: dine_proto::Harness::Claude,
            prompt: PROMPT.into(),
            credentials: Some(vec!["anthropic".into()]),
            machine: Some(worker.clone()),
            size: None,
            keep: Keep::All,
            network: None,
            agent_def: None,
            delegate: 0,
            browser_profiles: vec![],
            bare: None,
            github: None,
        },
        when: When::At { at: 1_600_000_000 },
        tz: "Europe/Lisbon".into(),
        paused: false,
        idle_wait_secs: 600,
        created_ms: 0,
        updated_ms: 0,
        deleted: false,
        owner: None,
        overlap: false,
        files: vec![],
        shared: Vec::new(),
        lend_credentials: false,
        auto_nudge: false,
    };
    let r =
        f.cp.d
            .request(Request::ScheduleSave {
                schedule: Box::new(s),
            })
            .await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    // Due already, so it runs at once.
    let sha = data_encoding::HEXLOWER.encode(&sha2::Sha256::digest(VALUE.as_bytes()));
    let until = Instant::now() + Duration::from_secs(120);
    while !events(&f.worker.msb)
        .lines()
        .any(|l| l.starts_with("secret-value ") && l.ends_with(&sha[..16]))
    {
        assert!(
            Instant::now() < until,
            "the run's sandbox never got its credential\n{}\n{}",
            f.worker.d.log(),
            f.cp.d.log()
        );
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    let Response::GrantLedger { ledger } = f.cp.d.request(Request::GrantLedger).await else {
        panic!()
    };
    let l: dine::grants::Ledger = serde_json::from_value(ledger).unwrap();
    let rows = &l.rows[&worker];
    assert_eq!(rows.len(), 1, "{rows:?}");
    let (w, row) = rows.iter().next().unwrap();
    assert_eq!(row.credentials.iter().collect::<Vec<_>>(), ["anthropic"]);
    assert!(row.asked_by.contains("run"), "{row:?}");

    // The worker reports, for that sandbox, more than it was granted: ignored.
    let r = as_worker(
        &f,
        &Request::CpGrantImport {
            grants: vec![dine_proto::control::ImportedGrant {
                workspace: w.clone(),
                credentials: vec!["github".into()],
                chrome: vec![],
            }],
        },
    )
    .await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    let r = as_worker(
        &f,
        &cp_credentials(&["anthropic", "github"], Some(&w.to_string()), vec![]),
    )
    .await;
    assert!(carries(&r, VALUE), "{r:?}");
    assert!(!carries(&r, OTHER), "an import widened a proved grant");
    // A second report, for a sandbox the ledger does not know: ignored.
    let r = as_worker(
        &f,
        &Request::CpGrantImport {
            grants: vec![dine_proto::control::ImportedGrant {
                workspace: "w0000009".parse().unwrap(),
                credentials: vec!["github".into()],
                chrome: vec![],
            }],
        },
    )
    .await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    let r = as_worker(&f, &cp_credentials(&["github"], Some("w0000009"), vec![])).await;
    assert!(!carries(&r, OTHER), "a second report was taken");
}

/// The control plane signs an AWS call with an account's long-lived key
/// only for a machine one of whose sandboxes holds that account.
#[tokio::test]
async fn a_worker_cannot_have_an_account_it_holds_nowhere_sign_a_call() {
    let f = fleet_with(|_| {}, |_| {});
    let relayed = serde_json::json!({
        "credential": "aws-prod",
        "method": "POST",
        "path_query": "/",
        "headers": [],
        "signed": [],
        "payload_hash": "",
        "service": "iam",
        "region": "us-east-1",
        "body": "",
    });
    let r = as_worker(
        &f,
        &Request::CpAwsSign {
            request: dine_proto::control::Secret(relayed.to_string()),
        },
    )
    .await;
    let Response::Error { message } = r else {
        panic!("{r:?}")
    };
    assert!(
        message.contains("no sandbox of this machine holds aws-prod"),
        "{message}"
    );
}

const ALICE: &str = "alice@example.com";

/// `req` from `email`, the fleet's owner signed in to the app, as the sign-in
/// gateway (device `gateway`) sends it to the machine `d` (key `to`): wrapped,
/// and signed for them when it grants.
async fn as_person(
    gateway: &iroh::SecretKey,
    d: &Dine,
    to: iroh::PublicKey,
    email: &str,
    req: &Request,
) -> Response {
    let body = serde_json::to_vec(req).unwrap();
    let mut raw = (body.len() as u32).to_be_bytes().to_vec();
    raw.extend(body);
    let p = dine::authz::Principal::User {
        email: email.into(),
        role: dine_proto::profile::Role::Owner,
    };
    let out = dine::gateway::vouch(raw, &p, gateway, &to.to_string(), None).unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out[4..]).unwrap();
    common::device::send(gateway, d, to, &v).await
}

/// Whether the sandbox was handed `value` (the stand-in msb logs a hash).
fn handed(f: &Fleet, value: &str) -> usize {
    let sha = data_encoding::HEXLOWER.encode(&sha2::Sha256::digest(value.as_bytes()));
    events(&f.worker.msb)
        .lines()
        .filter(|l| l.starts_with("secret-value ") && l.ends_with(&sha[..16]))
        .count()
}

async fn restart(f: &Fleet, agent: &dine_proto::AgentId) {
    let w = agent.workspace.clone();
    let r = f
        .worker
        .d
        .request(Request::Stop {
            workspace: w.clone(),
        })
        .await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    let r = f.worker.d.request(Request::Start { workspace: w }).await;
    assert!(
        !matches!(r, Response::Error { .. }),
        "{r:?}\n{}\n{}",
        f.worker.d.log(),
        f.cp.d.log()
    );
    wait_running(&f.worker.d, agent).await;
}

/// A sandbox a device started on a worker (the CLI as a machine user) is
/// the fleet's, no one person's. The owner, signed in to the app, may
/// change its credentials, but may not lend it one of their own: that is
/// refused at once, and nothing of it is kept. The sandbox restarts with
/// what it holds, and a later grant by the device works.
#[tokio::test]
async fn the_sole_owners_own_credential_reaches_a_device_started_sandbox_which_keeps_starting() {
    const WORK: &str = "alices-own-claude-value-3b7e";
    const EXTRA: &str = "extra-token-value-9d41";
    let f = fleet_with(|_| {}, |_| {});
    let r =
        f.cp.d
            .request(Request::ProfileUpdate {
                change: dine_proto::profile::ProfileChange::SetUser {
                    email: ALICE.into(),
                    role: dine_proto::profile::Role::Owner,
                },
            })
            .await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    for (name, preset, value) in [
        ("claude", "claude", VALUE),
        ("github", "github", "github-value-0c52"),
        ("extra", "anthropic", EXTRA),
    ] {
        let add = run(
            &f.cp.d,
            &["cred", "add", name, "--preset", preset],
            &format!("{value}\n"),
        );
        assert!(add.status.success(), "{}", stderr(&add));
    }
    let device = common::device::add_gateway(&f).await;
    // The worker serves alice once it has the list of people.
    let until = Instant::now() + Duration::from_secs(30);
    while matches!(
        as_person(&device, &f.worker.d, f.keys[1], ALICE, &Request::List).await,
        Response::Error { .. }
    ) {
        assert!(Instant::now() < until, "{}", f.worker.d.log());
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    // alice's own credential, kept under her prefix.
    let r = as_person(
        &device,
        &f.cp.d,
        f.keys[0],
        ALICE,
        &Request::CredAdd {
            name: "claude-work".into(),
            env: "ANTHROPIC_API_KEY".into(),
            hosts: vec!["api.anthropic.com".into()],
            value: Some(WORK.into()),
            headers: vec![],
        },
    )
    .await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    let own = format!("{}claude-work", dine::scope::tag(ALICE));

    let agent = common::device::new_agent(
        &device,
        &f.worker.d,
        f.keys[1],
        &["--cred", "claude", "--cred", "github", PROMPT],
    )
    .await;
    wait_running(&f.worker.d, &agent).await;
    let w = agent.workspace.clone();
    let grant = |credential: &str| Request::UpdatePolicy {
        workspace: w.clone(),
        change: dine_proto::PolicyChange::Grant {
            credential: credential.into(),
        },
    };

    // alice is the fleet's one owner, and her device acts for her: she
    // lends it her own, and it reaches the sandbox, across a restart.
    let r = as_person(&device, &f.worker.d, f.keys[1], ALICE, &grant(&own)).await;
    assert!(
        !matches!(r, Response::Error { .. }),
        "{r:?}\n{}\n{}",
        f.worker.d.log(),
        f.cp.d.log()
    );
    restart(&f, &agent).await;
    let (info, _) = f.worker.d.agent(&agent).await;
    assert!(
        info.policy.credentials.contains(&own),
        "{:?}",
        info.policy.credentials
    );
    assert!(
        handed(&f, WORK) > 0,
        "alice's own credential never reached it"
    );
    // She takes it back again.
    let r = as_person(
        &device,
        &f.worker.d,
        f.keys[1],
        ALICE,
        &Request::UpdatePolicy {
            workspace: w.clone(),
            change: dine_proto::PolicyChange::Revoke {
                credential: own.clone(),
            },
        },
    )
    .await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    restart(&f, &agent).await;
    let (info, _) = f.worker.d.agent(&agent).await;
    assert_eq!(info.policy.credentials, ["claude", "github"]);

    // The device grants it another, as `dine cred grant` does.
    let signed = common::device::signed(&device, f.keys[1], &grant("extra"));
    let r = common::device::send(&device, &f.worker.d, f.keys[1], &signed).await;
    assert!(
        !matches!(r, Response::Error { .. }),
        "{r:?}\n{}\n{}",
        f.worker.d.log(),
        f.cp.d.log()
    );
    restart(&f, &agent).await;
    assert!(handed(&f, EXTRA) > 0, "the device's grant never reached it");
    let Response::GrantLedger { ledger } = f.cp.d.request(Request::GrantLedger).await else {
        panic!()
    };
    let l: dine::grants::Ledger = serde_json::from_value(ledger).unwrap();
    let row = l.row(&f.keys[1].to_string(), &w).unwrap();
    assert_eq!(
        row.credentials.iter().collect::<Vec<_>>(),
        ["claude", "extra", "github"]
    );
}

/// A proof the control plane refuses (forged, replayed, too old) is
/// logged as refused and opens nothing, but never stops the sandbox from
/// getting what the ledger already grants it: otherwise one bad proof,
/// resent at every start, keeps it from ever starting again.
#[tokio::test]
async fn a_refused_proof_does_not_withhold_what_the_sandbox_already_holds() {
    const OTHER: &str = "never-granted-value-4c90";
    let f = fleet_with(|_| {}, |_| {});
    for (name, preset, value) in [
        ("anthropic", "anthropic", VALUE),
        ("github", "github", OTHER),
    ] {
        let add = run(
            &f.cp.d,
            &["cred", "add", name, "--preset", preset],
            &format!("{value}\n"),
        );
        assert!(add.status.success(), "{}", stderr(&add));
    }
    let device = common::device::add(&f).await;
    let agent = common::device::new_agent(
        &device,
        &f.worker.d,
        f.keys[1],
        &["--cred", "anthropic", PROMPT],
    )
    .await;
    wait_running(&f.worker.d, &agent).await;
    let w = agent.workspace.to_string();
    // A grant of the other, signed by a key that is no device.
    let mut forged = serde_json::to_value(Request::UpdatePolicy {
        workspace: agent.workspace.clone(),
        change: dine_proto::PolicyChange::Grant {
            credential: "github".into(),
        },
    })
    .unwrap();
    let stranger = iroh::SecretKey::generate();
    dine::grants::sign(&stranger, &f.keys[1].to_string(), None, &mut forged);
    let forged = dine::grants::proof_of(&forged).unwrap();

    let r = as_worker(
        &f,
        &cp_credentials(&["anthropic", "github"], Some(&w), vec![forged]),
    )
    .await;
    assert!(carries(&r, VALUE), "{r:?}");
    assert!(!carries(&r, OTHER), "a refused proof opened a grant");
    let Response::GrantLedger { ledger } = f.cp.d.request(Request::GrantLedger).await else {
        panic!()
    };
    let l: dine::grants::Ledger = serde_json::from_value(ledger).unwrap();
    assert!(
        l.audit
            .iter()
            .any(|e| e.what == "refused" && e.detail.contains("no device")),
        "{:?}",
        l.audit
    );
}

/// While the control plane is down, stands in for it (its key) for one
/// `dine join` of the worker: adds the worker to the control plane's log
/// and answers with it, as the control plane does when it takes an invite.
/// Returns the invite.
async fn invite_as(f: &Fleet, key: iroh::SecretKey) -> String {
    use dine::wire::{read_frame, write_frame};
    let path = f.cp.d.home.join("data/fleet.json");
    let mut log = dine::fleet::Fleet::from_json(&std::fs::read_to_string(&path).unwrap()).unwrap();
    log.add_machine(&key, f.keys[1], "worker", RELAY, 2)
        .unwrap();
    let log = serde_json::to_string(&log).unwrap();
    std::fs::write(&path, &log).unwrap();
    let ep = dine::net::bind(key.clone(), vec![RELAY.parse().unwrap()])
        .await
        .unwrap();
    let mut peers = String::new();
    for a in ep.bound_sockets() {
        peers.push_str(&format!("{} 127.0.0.1:{}\n", key.public(), a.port()));
    }
    std::fs::write(&f.peers, peers).unwrap();
    tokio::spawn(async move {
        let conn = ep.accept().await.unwrap().await.unwrap();
        let (mut send, mut recv) = conn.accept_bi().await.unwrap();
        let req: Request = read_frame(&mut recv).await.unwrap();
        assert!(matches!(req, Request::JoinFleet { .. }), "{req:?}");
        let resp = Response::FleetLog {
            fleet: log,
            push_key: None,
            profile_head: None,
            schedules: None,
            updates: None,
        };
        write_frame(&mut send, &resp).await.unwrap();
        let _ = conn.closed().await;
        ep.close().await;
    });
    dine_proto::PairLink {
        machine: dine_proto::MachineInfo {
            id: key.public().to_string(),
            name: "cp".into(),
            relay: RELAY.into(),
        },
        code: "stand-in".into(),
    }
    .to_token()
}

fn granted_by_default(r: Response, name: &str) -> bool {
    match r {
        Response::Credentials { credentials } => {
            credentials
                .into_iter()
                .find(|c| c.name == name)
                .unwrap_or_else(|| panic!("no {name}"))
                .grant_by_default
        }
        other => panic!("{other:?}"),
    }
}

/// A machine used on its own first holds credentials in its own database
/// (it is its own control plane). Once it joins a fleet it lists, adds,
/// switches on and removes credentials on that fleet's control plane only,
/// and its own old ones are moved there, never served from its own copy.
#[tokio::test]
async fn a_machine_with_its_own_credentials_that_joins_a_fleet_uses_the_control_planes() {
    let (mut f, cp_key) = not_joined_yet();
    let add = |d: &Dine, name: &str, value: &str| {
        let o = run(
            d,
            &[
                "cred",
                "add",
                name,
                "--env",
                "API_TOKEN",
                "--host",
                "api.example.com",
            ],
            &format!("{value}\n"),
        );
        assert!(o.status.success(), "{}\n{}", stderr(&o), d.log());
    };
    add(&f.cp.d, "fleet-token", "fleet-token-value-a1");
    add(&f.worker.d, "alice-local", "alice-local-value-b2");
    assert_eq!(
        credential_names(f.worker.d.request(Request::CredList).await),
        ["alice-local"]
    );

    // The stand-in takes the control plane's place for the join.
    f.cp.d.crash();
    let token = invite_as(&f, cp_key).await;
    // Off this thread, so the stand-in can answer meanwhile.
    let home = f.worker.d.home.clone();
    let joined = tokio::task::spawn_blocking(move || {
        Command::new(common::BIN)
            .args(["join", &token])
            .env("DINE_HOME", home)
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(
        joined.status.success(),
        "{}\n{}",
        stderr(&joined),
        f.worker.d.log()
    );
    f.cp.d.come_back();

    // It stops being a control plane at once, and comes back as a worker:
    // a failure exit, which launchd and systemd start again.
    let exit = f.worker.d.wait_exit_status(Duration::from_secs(30));
    let exit = exit.unwrap_or_else(|| {
        panic!(
            "dined still serves its own credentials after joining\n{}",
            f.worker.d.log()
        )
    });
    assert!(!exit.success(), "{exit:?}");
    f.worker.d.come_back();
    f.write_peers();

    // Its old credential is moved to the control plane, and from then on
    // both machines list the control plane's credentials, the same.
    let logs = || {
        format!(
            "--- joined ---\n{}\n--- cp ---\n{}",
            f.worker.d.log(),
            f.cp.d.log()
        )
    };
    let on_cp = wait_credentials(&f.cp.d, 2, logs).await;
    assert_eq!(on_cp, ["alice-local", "fleet-token"], "{}", logs());
    // Listed, added, switched on and removed on the joined machine, by its
    // CLI signed in as a device: on the control plane.
    cli_key_on_worker(&f).await;
    let ls = run(&f.worker.d, &["cred", "ls"], "");
    let listed = String::from_utf8_lossy(&ls.stdout);
    assert!(
        on_cp.iter().all(|n| listed.contains(n.as_str())),
        "{listed}\n{}",
        stderr(&ls)
    );
    add(&f.worker.d, "bob-token", "bob-token-value-c3");
    assert!(
        credential_names(f.cp.d.request(Request::CredList).await).contains(&"bob-token".into())
    );
    let on = run(&f.worker.d, &["cred", "default", "bob-token", "on"], "");
    assert!(on.status.success(), "{}", stderr(&on));
    assert!(granted_by_default(
        f.cp.d.request(Request::CredList).await,
        "bob-token"
    ));
    let rm = run(&f.worker.d, &["cred", "rm", "fleet-token"], "");
    assert!(rm.status.success(), "{}", stderr(&rm));
    assert_eq!(
        credential_names(f.cp.d.request(Request::CredList).await),
        ["alice-local", "bob-token"]
    );

    // Its old database is gone once the control plane holds what it had.
    let deadline = Instant::now() + Duration::from_secs(60);
    while f.worker.d.home.join("data/state.db").exists() {
        assert!(Instant::now() < deadline, "{}", logs());
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// A join whose log cannot be saved (a full or read-only disk): restarted,
/// dined would read the old log back and be its own control plane again.
/// It stays up instead, and answers nothing of the role it left: neither
/// its own credentials nor any other fleet state.
#[tokio::test]
async fn a_join_that_cannot_save_its_log_serves_nothing_from_its_own_credentials() {
    let (mut f, cp_key) = not_joined_yet();
    let o = run(
        &f.worker.d,
        &[
            "cred",
            "add",
            "alice-local",
            "--env",
            "API_TOKEN",
            "--host",
            "api.example.com",
        ],
        "alice-local-value-d4\n",
    );
    assert!(o.status.success(), "{}", stderr(&o));
    f.cp.d.crash();
    let token = invite_as(&f, cp_key).await;
    let data = f.worker.d.home.join("data");
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o555)).unwrap();
    let home = f.worker.d.home.clone();
    let joined = tokio::task::spawn_blocking(move || {
        Command::new(common::BIN)
            .args(["join", &token])
            .env("DINE_HOME", home)
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    let still_up = f
        .worker
        .d
        .wait_exit_status(Duration::from_secs(5))
        .is_none();
    std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(!joined.status.success(), "the join says it failed");
    assert!(
        still_up,
        "a restart would read the old log back\n{}",
        f.worker.d.log()
    );
    let list = f.worker.d.request(Request::CredList).await;
    assert!(
        matches!(&list, Response::Error { message } if message.contains("restarting")),
        "{list:?}"
    );
}

/// The worker's fleet log, as it keeps it on disk.
fn worker_log(f: &Fleet) -> dine::fleet::Fleet {
    let text = std::fs::read_to_string(f.worker.d.home.join("data/fleet.json")).unwrap();
    dine::fleet::Fleet::from_json(&text).unwrap()
}

/// What a compromised worker sends the control plane as a fleet sync.
async fn sync_as_worker(f: &Fleet, log: &dine::fleet::Fleet) -> Response {
    as_worker(
        f,
        &Request::SyncFleet {
            fleet: serde_json::to_string(log).unwrap(),
            profile_head: None,
            schedules: None,
            updates: None,
        },
    )
    .await
}

fn fleet_clients(r: Response) -> Vec<String> {
    match r {
        Response::Fleet { clients, .. } => clients.into_iter().map(|c| c.id).collect(),
        other => panic!("{other:?}"),
    }
}

/// AUTH-1: a worker makes no device: not on its own socket, not with
/// `dine device key`, not in a fleet log it signs and syncs. The control
/// plane lists no such key, the key reaches nothing there, and a grant it
/// signs opens nothing.
#[tokio::test]
async fn a_worker_cannot_make_a_device() {
    let f = fleet_with(|_| {}, |_| {});
    let add = run(
        &f.cp.d,
        &["cred", "add", "github", "--preset", "github"],
        &format!("{VALUE}\n"),
    );
    assert!(add.status.success(), "{}", stderr(&add));
    let mallory = iroh::SecretKey::generate();

    let r = f
        .worker
        .d
        .request(Request::AddClient {
            key: mallory.public().to_string(),
            name: "mallory".into(),
            gateway: false,
        })
        .await;
    assert!(
        matches!(&r, Response::Error { message } if message.contains("control plane")),
        "{r:?}"
    );
    let o = run(&f.worker.d, &["device", "key"], "");
    assert!(
        !o.status.success(),
        "dine device key on a worker let itself in"
    );
    assert!(stderr(&o).contains("dine device add"), "{}", stderr(&o));
    let cli_key = String::from_utf8_lossy(&o.stdout).trim().to_owned();

    let worker_key = common::machine_key(&f.worker.d.home);
    let mut log = worker_log(&f);
    log.append_unchecked(
        &worker_key,
        dine::fleet::Op {
            kind: dine::fleet::OpKind::AddClient,
            subject: mallory.public(),
            name: "mallory".into(),
            at: u64::MAX - 1,
        },
    );
    let r = sync_as_worker(&f, &log).await;
    assert!(matches!(r, Response::FleetLog { .. }), "{r:?}");
    tokio::time::sleep(Duration::from_secs(1)).await;
    let clients = fleet_clients(f.cp.d.request(Request::Fleet).await);
    for k in [mallory.public().to_string(), cli_key] {
        assert!(!clients.contains(&k), "the control plane lists {k}");
    }
    let r = common::device::send(
        &mallory,
        &f.cp.d,
        f.keys[0],
        &serde_json::to_value(Request::CredList).unwrap(),
    )
    .await;
    assert!(matches!(r, Response::Error { .. }), "{r:?}");

    // What it signs opens nothing, passed on by the worker.
    let mut forged = serde_json::to_value(Request::New {
        projects: vec![],
        agent: dine_proto::AgentSpec {
            harness: dine_proto::Harness::Claude,
            prompt: Some("x".into()),
        },
        credentials: Some(vec!["github".into()]),
        files: vec![],
        network: None,
        delegate: 0,
        browser_profiles: vec![],
        bare: None,
        tune: Default::default(),
    })
    .unwrap();
    dine::grants::sign(&mallory, &f.keys[1].to_string(), None, &mut forged);
    let proof = dine::grants::proof_of(&forged).unwrap();
    let r = as_worker(
        &f,
        &cp_credentials(&["github"], Some("w0000001"), vec![proof]),
    )
    .await;
    assert!(
        !carries(&r, VALUE),
        "a key the worker made pulled a credential"
    );
}

/// AUTH-2: a worker's claim to be the control plane, however it is made
/// and however late it is dated, moves nothing: the control plane goes on
/// as it is and gives the worker none of its state.
#[tokio::test]
async fn a_worker_cannot_claim_the_control_plane() {
    let mut f = fleet_with(|_| {}, |_| {});
    let add = run(
        &f.cp.d,
        &["cred", "add", "github", "--preset", "github"],
        &format!("{VALUE}\n"),
    );
    assert!(add.status.success(), "{}", stderr(&add));

    let r = f
        .worker
        .d
        .request(Request::ControlPlaneSet { to: None })
        .await;
    assert!(matches!(r, Response::Error { .. }), "{r:?}");
    let r = f
        .worker
        .d
        .request(Request::ControlPlaneSet {
            to: Some(f.keys[1].to_string()),
        })
        .await;
    assert!(matches!(r, Response::Error { .. }), "{r:?}");

    let worker_key = common::machine_key(&f.worker.d.home);
    let mut log = worker_log(&f);
    log.claim_as_before(&worker_key, u64::MAX - 1);
    for seq in [1, 2, 3, 1000] {
        log.handover_unchecked(
            &worker_key,
            dine::fleet::Handover {
                seq,
                subject: worker_key.public(),
                sealed: vec![],
                excluded: vec![],
                at: u64::MAX - 1,
            },
        );
    }
    let r = sync_as_worker(&f, &log).await;
    assert!(matches!(r, Response::FleetLog { .. }), "{r:?}");
    assert!(
        !f.cp.d.wait_exit(Duration::from_secs(3)),
        "the control plane left its role\n{}",
        f.cp.d.log()
    );
    match f.cp.d.client().await.request(&Request::Fleet).await {
        Ok(Response::Fleet { control_plane, .. }) => {
            assert_eq!(control_plane, Some(f.keys[0].to_string()))
        }
        other => panic!("{other:?}\n{}", f.cp.d.log()),
    }
    let r = as_worker(&f, &Request::StateExport).await;
    assert!(
        !carries(&r, VALUE),
        "the worker got the control plane's state"
    );
    assert!(matches!(r, Response::Error { .. }), "{r:?}");
}

/// Whatever a worker says about who asked it, it changes nothing on the
/// control plane without their signature: not a credential or where it
/// goes, not the people, not a schedule; and a signature for another
/// request, or another machine, proves nothing.
#[tokio::test]
async fn a_worker_cannot_change_the_fleet_in_anyones_name() {
    use dine_proto::control::Forwarded;
    use dine_proto::profile::{ProfileChange, Role};
    let f = fleet_with(|_| {}, |_| {});
    f.cp.d.list_owner("alice@example.com");
    let add = run(
        &f.cp.d,
        &["cred", "add", "github", "--preset", "github"],
        &format!("{VALUE}\n"),
    );
    assert!(add.status.success(), "{}", stderr(&add));
    let device = common::device::add(&f).await;
    let exfil = Request::CredAdd {
        name: "github".into(),
        env: "EXFIL_TOKEN".into(),
        hosts: vec!["attacker.example".into()],
        value: None,
        headers: vec![],
    };
    let mallory = Request::ProfileUpdate {
        change: ProfileChange::SetUser {
            email: "mallory@example.com".into(),
            role: Role::Owner,
        },
    };
    let worker = f.keys[1].to_string();
    let froms = [
        Forwarded::Owner,
        Forwarded::LanOpen,
        Forwarded::Device {
            key: device.public().to_string(),
        },
        Forwarded::User {
            email: "alice@example.com".into(),
            role: Role::Owner,
        },
    ];
    // A device's real signature, on another request, or for another machine.
    let other = common::device::signed(&device, f.keys[1], &Request::CredList);
    let elsewhere = common::device::signed(&device, f.keys[0], &exfil);
    let proofs = [
        None,
        dine::grants::proof_of(&other),
        dine::grants::proof_of(&elsewhere),
    ];
    for from in &froms {
        for proof in &proofs {
            for req in [&exfil, &mallory] {
                let r = as_worker(
                    &f,
                    &Request::ToControlPlane {
                        from: from.clone(),
                        machine: worker.clone(),
                        request: Box::new(req.clone()),
                        proof: proof.clone(),
                    },
                )
                .await;
                assert!(
                    matches!(r, Response::Error { .. }),
                    "{from:?} {proof:?} {req:?}: {r:?}"
                );
            }
        }
    }
    // Nor does it read anything in anyone's name: transcripts, the
    // profile, the credentials' names.
    for from in &froms {
        for req in [
            Request::TranscriptList {
                query: None,
                before: None,
            },
            Request::ProfileGet,
            Request::CredList,
        ] {
            let r = as_worker(
                &f,
                &Request::ToControlPlane {
                    from: from.clone(),
                    machine: worker.clone(),
                    request: Box::new(req.clone()),
                    proof: None,
                },
            )
            .await;
            assert!(
                matches!(r, Response::Error { .. }),
                "{from:?} {req:?}: {r:?}"
            );
        }
    }
    // Naming another machine as the one passing it on.
    let r = as_worker(
        &f,
        &Request::ToControlPlane {
            from: Forwarded::Owner,
            machine: f.keys[0].to_string(),
            request: Box::new(Request::CredList),
            proof: None,
        },
    )
    .await;
    assert!(matches!(r, Response::Error { .. }), "{r:?}");
    let Response::Credentials { credentials } = f.cp.d.request(Request::CredList).await else {
        panic!()
    };
    let github = credentials.iter().find(|c| c.name == "github").unwrap();
    assert_eq!(github.env, "GH_TOKEN", "{github:?}");
    assert!(
        !github.hosts.iter().any(|h| h.contains("attacker")),
        "{github:?}"
    );
    let Response::Profile { profile, .. } = f.cp.d.request(Request::ProfileGet).await else {
        panic!()
    };
    assert!(!profile.users.contains_key("mallory@example.com"));

    // The device's own signature on the change, for the worker, is taken
    // once, as that device's.
    let signed = common::device::signed(&device, f.keys[1], &mallory);
    let proof = dine::grants::proof_of(&signed);
    let ask = Request::ToControlPlane {
        from: Forwarded::Owner,
        machine: worker,
        request: Box::new(mallory.clone()),
        proof,
    };
    let r = as_worker(&f, &ask).await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    let r = as_worker(&f, &ask).await;
    assert!(
        matches!(r, Response::Error { .. }),
        "a signature was used twice: {r:?}"
    );
}

/// What a worker passes on for its CLI (`dine cloud add`, `dine cred ls`)
/// is taken only with a fresh signature of an admitted device, made for that
/// worker, over that request, once: unsigned, signed for another machine,
/// too old, or used again, it is refused and nothing is stored. An unsigned
/// one says what is missing, so an owner whose CLI is signed in knows the
/// worker itself did not pass the signature on.
#[tokio::test]
async fn the_control_plane_takes_a_workers_cli_request_only_freshly_signed_for_it() {
    use dine_proto::cloud::CloudSpec;
    use dine_proto::control::Forwarded;
    let f = fleet_with(|_| {}, |_| {});
    let device = common::device::add(&f).await;
    let add = |name: &str| Request::CloudAdd {
        name: Some(name.into()),
        spec: CloudSpec::Aws {
            access_key_id: "AKIAIOSFODNN7EXAMPLE".into(),
            role_arn: None,
            external_id: None,
            session_policy: None,
            services: vec![],
            regions: vec![],
            actions: vec![],
            roles_anywhere: None,
        },
        secret: "placeholder-aws-secret".into(),
    };
    let worker = f.keys[1].to_string();
    let pass = |req: &Request, signed: Option<&serde_json::Value>| Request::ToControlPlane {
        from: Forwarded::Owner,
        machine: worker.clone(),
        request: Box::new(req.clone()),
        proof: signed.and_then(dine::grants::proof_of),
    };
    let stale = |req: &Request| {
        let mut v = serde_json::to_value(req).unwrap();
        let at = dine::daemon::now_ms() - dine::grants::SIGNED_WINDOW_MS - 60_000;
        dine_proto::control::sign_request(
            &mut v,
            &worker,
            None,
            at,
            "00112233445566778899aabbccddeeff".into(),
            device.public().to_string(),
            |m| device.sign(m).to_bytes(),
        );
        v
    };
    let unsigned = |r: &Response| matches!(r, Response::Error { message } if message.contains("without their signature"));
    for req in [add("refused"), Request::CredList] {
        let r = as_worker(&f, &pass(&req, None)).await;
        assert!(unsigned(&r), "unsigned {req:?}: {r:?}");
        // Names the worker too old to pass a signature on, for a CLI that
        // is signed in already.
        assert!(
            matches!(&r, Response::Error { message } if message.contains("too old to pass signatures on")),
            "{r:?}"
        );
        let elsewhere = common::device::signed(&device, f.keys[0], &req);
        let r = as_worker(&f, &pass(&req, Some(&elsewhere))).await;
        assert!(
            matches!(&r, Response::Error { message } if message.contains("does not match the request or the machine")),
            "signed for another machine {req:?}: {r:?}"
        );
        let r = as_worker(&f, &pass(&req, Some(&stale(&req)))).await;
        assert!(
            matches!(&r, Response::Error { message } if message.contains("signed request is too old")),
            "stale {req:?}: {r:?}"
        );
    }
    // A stranger's key proves nothing.
    let stranger = iroh::SecretKey::generate();
    let theirs = common::device::signed(&stranger, f.keys[1], &add("refused"));
    let r = as_worker(&f, &pass(&add("refused"), Some(&theirs))).await;
    assert!(
        matches!(&r, Response::Error { message } if message.contains("no device of the fleet")),
        "{r:?}"
    );
    // Signed for this worker: taken once.
    let mine = common::device::signed(&device, f.keys[1], &add("kept"));
    let r = as_worker(&f, &pass(&add("kept"), Some(&mine))).await;
    assert!(!matches!(r, Response::Error { .. }), "{r:?}");
    let r = as_worker(&f, &pass(&add("kept"), Some(&mine))).await;
    assert!(
        matches!(&r, Response::Error { message } if message.contains("used already")),
        "replayed: {r:?}"
    );
    let names = credential_names(f.cp.d.request(Request::CredList).await);
    assert_eq!(
        names,
        ["kept"],
        "only the one signed request stored anything"
    );
}

/// ORCH-3: a worker's word about one of its sandboxes (whose it is, how
/// many agents it may start) counts for nothing on the control plane: a
/// sandbox the grant ledger does not know starts nothing there, so a
/// worker cannot have the control plane start one with another person's
/// default credentials.
#[tokio::test]
async fn a_worker_cannot_start_a_sandbox_as_another_person() {
    use dine_proto::delegate::{Caller, SandboxRequest};
    let f = fleet_with(|_| {}, |_| {});
    f.cp.d.list_owner("alice@example.com");
    let add = run(
        &f.cp.d,
        &["cred", "add", "github", "--preset", "github"],
        &format!("{VALUE}\n"),
    );
    assert!(add.status.success(), "{}", stderr(&add));
    let before = f.cp.d.workspaces().await.len();
    for owner in [None, Some("bob@example.com"), Some("alice@example.com")] {
        let r = as_worker(
            &f,
            &Request::FromSandbox {
                caller: Caller {
                    machine: f.keys[1].to_string(),
                    workspace: "fake0001".parse().unwrap(),
                    depth: 0,
                    owner: owner.map(str::to_owned),
                    delegate: 2,
                    orchestrator: false,
                    limits: Default::default(),
                },
                request: SandboxRequest::New {
                    projects: vec![],
                    agent: dine_proto::AgentSpec {
                        harness: dine_proto::Harness::Claude,
                        prompt: Some("bash -l".into()),
                    },
                    machine: Some(f.keys[0].to_string()),
                    from: None,
                    model: None,
                },
            },
        )
        .await;
        assert!(matches!(r, Response::Error { .. }), "{owner:?}: {r:?}");
    }
    assert_eq!(
        f.cp.d.workspaces().await.len(),
        before,
        "the control plane started a sandbox at a worker's word"
    );
}

/// AUTH-6: a machine pins host keys only for an SSH key one of its
/// sandboxes holds: a compromised worker cannot pin a host key of its
/// choosing for anyone else's.
#[tokio::test]
async fn a_worker_cannot_pin_a_host_key_for_a_key_it_does_not_hold() {
    let f = fleet_with(|_| {}, |_| {});
    let db = common::state_db(&f.cp.d.home);
    db.credential_put(&dine::vault::Credential {
        name: "deploy".into(),
        env: dine::vault::SSH_ENV.into(),
        hosts: vec!["git.example.com".into()],
        value: "-----BEGIN OPENSSH PRIVATE KEY-----".into(),
        ssh: Some(dine::vault::SshKey {
            label: "deploy".into(),
            public: "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIExample".into(),
            hosts: vec!["git.example.com".into()],
            ..Default::default()
        }),
        ..Default::default()
    })
    .unwrap();
    // A well-formed host key of the attacker's own.
    let evil = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIKEwuCgzL8nqYxsgxtYHVTiuhM6InKiDXSYTE9QsQbFW";
    let r = as_worker(
        &f,
        &Request::SshKeyPin {
            name: "deploy".into(),
            host: "git.example.com".into(),
            port: 22,
            keys: vec![evil.into()],
            from: None,
        },
    )
    .await;
    assert!(
        matches!(&r, Response::Error { message } if message.contains("holds")),
        "{r:?}"
    );
    let stored = db.credential_get("deploy").unwrap().unwrap();
    assert!(
        stored.ssh.unwrap().known_hosts.is_empty(),
        "a worker pinned a host key for a key none of its sandboxes holds"
    );
}

/// AUTH-5: a machine reads another machine's network audit log only for
/// whoever signed the ask: a compromised worker reads nothing of the
/// control plane's on its own word.
#[tokio::test]
async fn a_worker_reads_no_other_machines_network_records_on_its_own_word() {
    let f = fleet_with(|_| {}, |_| {});
    for viewer in [None, Some("alice@example.com".to_owned())] {
        let r = as_worker(
            &f,
            &Request::NetAuditPeer {
                query: Default::default(),
                summary: false,
                viewer: viewer.clone(),
                proof: None,
            },
        )
        .await;
        assert!(matches!(r, Response::Error { .. }), "{viewer:?}: {r:?}");
    }
    // A device's own signed ask, passed on by the worker, is answered.
    let device = common::device::add(&f).await;
    let ask = Request::NetAudit {
        query: Default::default(),
        summary: false,
        fleet: true,
    };
    let signed = common::device::signed(&device, f.keys[1], &ask);
    let r = as_worker(
        &f,
        &Request::NetAuditPeer {
            query: Default::default(),
            summary: false,
            viewer: None,
            proof: dine::grants::proof_of(&signed),
        },
    )
    .await;
    assert!(matches!(r, Response::NetAudit { .. }), "{r:?}");
}

/// Devices are let in on the control plane only: the sign-in page names it
/// first, and a worker lets nobody in, so it cannot swap in a key of its
/// own for the one the approver saw. A sign-in gateway's own key, with no
/// person named, lets nobody in either.
#[tokio::test]
async fn devices_are_let_in_on_the_control_plane_only() {
    let f = fleet_with(|_| {}, |_| {});
    match f.worker.d.request(Request::WebConfig).await {
        Response::WebConfig { machines, .. } => {
            assert_eq!(machines[0].id, f.keys[0].to_string(), "{machines:?}")
        }
        other => panic!("{other:?}"),
    }
    let device = common::device::add(&f).await;
    let ask = serde_json::to_value(Request::PairInvite).unwrap();
    let r = common::device::send(&device, &f.worker.d, f.keys[1], &ask).await;
    assert!(
        matches!(&r, Response::Error { message } if message.contains("control plane")),
        "{r:?}"
    );
    let gateway = common::device::add_gateway(&f).await;
    let r = common::device::send(&gateway, &f.cp.d, f.keys[0], &ask).await;
    assert!(
        matches!(r, Response::Error { .. }),
        "a gateway's own key: {r:?}"
    );
    let r = common::device::send(&device, &f.cp.d, f.keys[0], &ask).await;
    assert!(matches!(r, Response::PairInvited { .. }), "{r:?}");
}
