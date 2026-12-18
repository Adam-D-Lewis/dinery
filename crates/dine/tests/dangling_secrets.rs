//! A sandbox must never become unstartable. msb keeps each sandbox's
//! secret rules in its config and, whenever it boots the VM, reads every
//! one's value from the variable dined gives it. A rule dined no longer
//! makes (a credential revoked, renamed, re-connected under another
//! variable, or one an older dined named differently) has no variable,
//! and msb refused every boot of that sandbox: "invalid config: secret
//! DINE_SECRET_...: host environment variable ... is not set".
//!
//! Now dined brings every stopped sandbox's rules up to date when it
//! starts, and never boots a VM without a value for each rule its config
//! names. Against the stand-in `msb` of `common::fake`, which refuses a
//! boot exactly as msb does.

use crate::common;
use common::fake::{PROMPT, WIDGET, World};
use common::fleet::fleet_with;
use dine_proto::{AgentId, Request, Response, SandboxState};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// The rule one fleet machine's sandbox held: the plain Google Workspace variable's
/// secret, which dine no longer makes (each connected account has a
/// variable of its own now).
const STALE: &str = "DINE_SECRET_04935a53893d3be6";

fn vm(w: &World, id: &AgentId) -> PathBuf {
    w.msb.join("vms").join(id.workspace.sandbox_name())
}

fn saved(w: &World, id: &AgentId) -> String {
    std::fs::read_to_string(vm(w, id).join("saved")).unwrap_or_default()
}

/// Leaves the stopped VM's saved rules holding `STALE`, as an older dined
/// did, with a placeholder variable pointing at it.
fn add_stale_rule(w: &World, id: &AgentId) {
    let f = vm(w, id).join("saved");
    let mut s = std::fs::read_to_string(&f).unwrap();
    s.push_str(&format!("S\t{STALE}\t\twww.googleapis.com\n"));
    s.push_str(&format!("E\tGOOGLE_WORKSPACE_CLI_TOKEN\t$MSB_{STALE}\n"));
    std::fs::write(f, s).unwrap();
}

async fn until_state(w: &World, id: &AgentId, want: SandboxState) {
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        let (ws, _) = w.d.agent(id).await;
        if ws.state == want {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "never {want:?}: {ws:?}\n{}",
            w.d.log()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn stopped(w: &World) -> AgentId {
    w.add_credential();
    let id =
        w.d.new_agent(&[WIDGET, PROMPT, "--agent", "claude", "--cred", "anthropic"]);
    w.wait_running(&id).await;
    let r =
        w.d.request(Request::Stop {
            workspace: id.workspace.clone(),
        })
        .await;
    assert_eq!(r, Response::Ok, "{}", w.d.log());
    until_state(w, &id, SandboxState::Stopped).await;
    id
}

/// The exact case: a stopped sandbox whose config names a secret dined no
/// longer gives. A dined restart repairs its config before anyone starts
/// it (every sandbox, through the same path a start takes), and it starts.
#[tokio::test]
async fn a_stopped_sandbox_naming_a_secret_dined_no_longer_gives_is_repaired_and_starts() {
    let mut w = World::start();
    let id = stopped(&w).await;
    add_stale_rule(&w, &id);
    w.d.crash_and_restart();

    // Repaired at dined's start, while still stopped.
    let deadline = Instant::now() + Duration::from_secs(20);
    while saved(&w, &id).contains(STALE) {
        assert!(
            Instant::now() < deadline,
            "never repaired:\n{}\n{}",
            saved(&w, &id),
            w.d.log()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        !saved(&w, &id).contains("GOOGLE_WORKSPACE_CLI_TOKEN"),
        "its placeholder variable stayed:\n{}",
        saved(&w, &id)
    );
    let (ws, _) = w.d.agent(&id).await;
    assert_eq!(ws.state, SandboxState::Stopped, "the repair started it");

    let r =
        w.d.request(Request::Start {
            workspace: id.workspace.clone(),
        })
        .await;
    assert_eq!(r, Response::Ok, "{}", w.d.log());
    until_state(&w, &id, SandboxState::Running).await;
}

/// msb's own boot, whoever asks for it: a VM whose saved config names a
/// rule dined has no value for still boots, with no credential for that
/// rule, as `msb start` and a restarting `msb modify` both check every
/// saved rule. Through dine's msb client, against the stand-in msb.
#[tokio::test]
async fn msb_is_never_asked_to_boot_without_a_value_for_every_saved_rule() {
    use dine::sandbox::{Modify, MsbCli};
    let dir = std::env::temp_dir().join(format!("dine-gone-secrets-{}", std::process::id()));
    let vm = dir.join("vms/dine-gone");
    std::fs::create_dir_all(vm.join("fs")).unwrap();
    std::fs::write(vm.join("status"), "stopped\n").unwrap();
    std::fs::write(
        vm.join("saved"),
        format!("S\t{STALE}\t\twww.googleapis.com\n"),
    )
    .unwrap();
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake-msb.sh");
    // The stand-in finds its state through FAKE_MSB, in msb's environment.
    let msb = MsbCli::with_bin(script).with_secrets(
        vec![("FAKE_MSB".into(), dir.display().to_string())],
        Vec::new(),
    );
    msb.start("dine-gone", 512)
        .await
        .expect("msb start refused a saved rule dine has no value for");
    assert_eq!(
        std::fs::read_to_string(vm.join("status")).unwrap().trim(),
        "running"
    );
    // The rule booted with a value that is no credential.
    let values = std::fs::read_to_string(vm.join("values")).unwrap();
    assert!(
        values.contains(&format!("{STALE}\t{}", dine::sandbox::GONE_SECRET)),
        "{values}"
    );
    msb.modify(
        "dine-gone",
        &Modify {
            restart: Some(512),
            ..Modify::default()
        },
    )
    .await
    .expect("a restarting msb modify refused a saved rule dine has no value for");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The exact sequence, across machines: a worker's sandbox is granted a
/// credential and stopped; the control plane removes the credential (it
/// refuses only while its own sandboxes hold one); the worker's dined
/// restarts; the sandbox is started. It starts, without the credential,
/// and its policy no longer names it. Before, the start failed asking for
/// a credential that no longer existed, and every later start did too.
#[tokio::test]
async fn a_sandbox_whose_credential_was_removed_while_it_was_stopped_starts_without_it() {
    let mut f = fleet_with(|_| {}, |_| {});
    let add = f.cp.d.run(
        &["cred", "add", "anthropic", "--preset", "anthropic"],
        "placeholder-test-value\n",
    );
    assert!(
        add.status.success(),
        "{}",
        String::from_utf8_lossy(&add.stderr)
    );
    let id = common::device::new_on_worker(
        &f,
        &[WIDGET, PROMPT, "--agent", "claude", "--cred", "anthropic"],
    )
    .await;
    f.worker.wait_running(&id).await;
    let r = f
        .worker
        .d
        .request(Request::Stop {
            workspace: id.workspace.clone(),
        })
        .await;
    assert_eq!(r, Response::Ok, "{}", f.worker.d.log());
    until_state(&f.worker, &id, SandboxState::Stopped).await;

    let rm = f.cp.d.run(&["cred", "rm", "anthropic"], "");
    assert!(
        rm.status.success(),
        "{}",
        String::from_utf8_lossy(&rm.stderr)
    );
    f.worker.d.crash_and_restart();
    f.write_peers();

    let r = f
        .worker
        .d
        .request(Request::Start {
            workspace: id.workspace.clone(),
        })
        .await;
    assert_eq!(r, Response::Ok, "{}", f.worker.d.log());
    until_state(&f.worker, &id, SandboxState::Running).await;
    let (ws, _) = f.worker.d.agent(&id).await;
    assert!(
        !ws.policy.credentials.iter().any(|c| c == "anthropic"),
        "{:?}",
        ws.policy.credentials
    );
    assert!(
        !saved(&f.worker, &id).contains("ANTHROPIC_API_KEY"),
        "{}",
        saved(&f.worker, &id)
    );
}

/// What failed on a machine short of memory: the app asks a stopped
/// sandbox for its changes while its agent's page is open. dined ran
/// `msb exec` on it, and msb boots a stopped sandbox to exec: unadmitted,
/// outside its unit, and failing on any rule left in its config ("every
/// exec/start fails"). Now dined never runs a command in a sandbox it
/// does not have running: it says so, and the VM stays stopped.
#[tokio::test]
async fn a_stopped_sandbox_is_never_booted_by_a_command_run_in_it() {
    let w = World::start();
    let id = stopped(&w).await;
    add_stale_rule(&w, &id);
    let before = w.events().len();
    for r in [
        Request::Changes {
            workspace: id.workspace.clone(),
        },
        Request::Changes {
            workspace: id.workspace.clone(),
        },
    ] {
        let _ = w.d.request(r).await;
    }
    let boots: Vec<String> = w.events()[before..]
        .iter()
        .filter(|e| e.starts_with("exec-boot") || e.starts_with("start "))
        .cloned()
        .collect();
    assert!(boots.is_empty(), "booted by a command: {boots:?}");
    assert_eq!(
        std::fs::read_to_string(vm(&w, &id).join("status"))
            .unwrap()
            .trim(),
        "stopped"
    );
    let (ws, _) = w.d.agent(&id).await;
    assert_eq!(ws.state, SandboxState::Stopped);
}
