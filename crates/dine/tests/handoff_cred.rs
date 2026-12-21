//! `dine handoff --cred NAME` on a worker, its CLI signed in as a device
//! (`dine device key`), gives the new sandbox a credential the control
//! plane holds, the fleet owner's own included, as the app does: the
//! device acts for the fleet's one owner. Before, the worker judged the
//! CLI as the machine itself, which sees no person's credential, and
//! answered "no credential named u-...-claude-work" though the control
//! plane would have handed it.

use crate::common;
use common::Dine;
use common::fleet::fleet_with;
use sha2::Digest;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

const VALUE: &str = "sk-ant-oat01-cp-held-value-3f9a";
const ALICE: &str = "alice@example.com";

fn run(d: &Dine, dir: &Path, args: &[&str], stdin: &str) -> Output {
    let mut c = Command::new(common::BIN)
        .args(args)
        .current_dir(dir)
        .env("DINE_HOME", &d.home)
        .env("HOME", dir.join("home"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    c.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
    c.wait_with_output().unwrap()
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "alice")
        .env("GIT_AUTHOR_EMAIL", "alice@example.com")
        .env("GIT_COMMITTER_NAME", "alice")
        .env("GIT_COMMITTER_EMAIL", "alice@example.com")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
}

#[tokio::test]
async fn a_handoff_on_a_worker_gets_a_credential_the_control_plane_holds() {
    let f = fleet_with(|_| {}, |_| {});
    let root = f.worker.d.home.join("laptop");
    let clone = root.join("shop");
    std::fs::create_dir_all(clone.join("../home")).unwrap();
    std::fs::create_dir_all(&clone).unwrap();
    git(&clone, &["init", "-q", "-b", "main"]);
    std::fs::write(clone.join("README.md"), "# shop\n").unwrap();
    git(&clone, &["add", "README.md"]);
    git(&clone, &["commit", "-q", "-m", "first"]);
    let r =
        f.cp.d
            .request(dine_proto::Request::ProfileUpdate {
                change: dine_proto::profile::ProfileChange::SetUser {
                    email: ALICE.into(),
                    role: dine_proto::profile::Role::Owner,
                },
            })
            .await;
    assert!(!matches!(r, dine_proto::Response::Error { .. }), "{r:?}");
    let own = format!("{}claude-work", dine::scope::tag(ALICE));
    let gateway = common::device::add_gateway(&f).await;
    let body = serde_json::to_vec(&dine_proto::Request::CredAdd {
        name: "claude-work".into(),
        env: "CLAUDE_CODE_OAUTH_TOKEN".into(),
        hosts: vec!["api.anthropic.com".into()],
        value: Some(VALUE.into()),
        headers: vec![],
    })
    .unwrap();
    let mut raw = (body.len() as u32).to_be_bytes().to_vec();
    raw.extend(body);
    let p = dine::authz::Principal::User {
        email: ALICE.into(),
        role: dine_proto::profile::Role::Owner,
    };
    let to = f.keys[0];
    let out = dine::gateway::vouch(raw, &p, &gateway, &to.to_string(), None).unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out[4..]).unwrap();
    let r = common::device::send(&gateway, &f.cp.d, to, &v).await;
    assert!(!matches!(r, dine_proto::Response::Error { .. }), "{r:?}");
    // The worker's CLI signs in as a device, which the control plane admits.
    let key = run(&f.worker.d, &root, &["device", "key"], "");
    let key = String::from_utf8_lossy(&key.stdout).trim().to_owned();
    let added = run(
        &f.cp.d,
        &root,
        &["device", "add", &key, "--name", "CLI on worker"],
        "",
    );
    assert!(added.status.success(), "{added:?}");

    let until = Instant::now() + Duration::from_secs(30);
    let out = loop {
        let o = run(
            &f.worker.d,
            &clone,
            &[
                "handoff",
                "--no-attach",
                "--no-session",
                "--yes",
                "--cred",
                &own,
                "carry on",
            ],
            "",
        );
        if o.status.success() || Instant::now() >= until {
            break o;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    assert!(
        out.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&out.stderr),
        f.worker.d.log()
    );
    let id: dine_proto::AgentId = String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .find_map(|t| t.parse().ok())
        .unwrap();
    let (w, _) = f.worker.d.agent(&id).await;
    assert_eq!(w.policy.credentials, [own]);
    // The control plane handed its value to the worker's msb.
    let sha = data_encoding::HEXLOWER.encode(&sha2::Sha256::digest(VALUE.as_bytes()));
    let until = Instant::now() + Duration::from_secs(60);
    loop {
        let events = std::fs::read_to_string(f.worker.msb.join("events")).unwrap_or_default();
        if events
            .lines()
            .any(|l| l.starts_with("secret-value ") && l.ends_with(&sha[..16]))
        {
            break;
        }
        assert!(
            Instant::now() < until,
            "the value never reached the sandbox: {events}\n{}\n{}",
            f.worker.d.log(),
            f.cp.d.log()
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}
