//! Taking a host folder out of a sandbox restarts it without the folder and
//! its agents resume, as adding one does. Against the stand-in `msb`, which
//! keeps msb 0.7.15's rule: a snapshot of a VM's disk records each mount's
//! guest path, and a restore from it refuses one that is not mounted again
//! unless it is told the missing ones are meant (tests/fake-msb.sh).

use crate::common;
use common::TempDir;
use common::fake::{PROMPT, WIDGET, World};
use dine_proto::{AgentId, AgentStatus, SandboxState};
use std::time::{Duration, Instant};

/// `dine args...`, which must succeed.
fn dine(w: &World, args: &[&str]) -> String {
    let out = w.d.run(args, "");
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.status.success(),
        "dine {args:?} failed: {said}\n{}",
        w.d.log()
    );
    said
}

fn ws(id: &AgentId) -> String {
    id.workspace.to_string()
}

fn folder(prefix: &str) -> (TempDir, String) {
    let d = TempDir::new(prefix);
    let real = std::fs::canonicalize(&*d)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    (d, real)
}

/// `/mnt/share` writable, as the agent's user (1001) owns it in the sandbox.
const SHARE: &str = "/mnt/share:uid=1001,gid=1001";

/// The folders the sandbox's VM runs with, as their `-v` guest side.
fn mounts(w: &World, id: &AgentId) -> Vec<String> {
    let f = w.guest(id).parent().unwrap().join("mounts");
    std::fs::read_to_string(f)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// Agent launches that resumed a conversation.
fn resumes(w: &World) -> usize {
    w.launches()
        .iter()
        .filter(|l| l.contains("--resume"))
        .count()
}

/// A machine that lets sandboxes write to host folders, as the issue's did.
fn world() -> World {
    World::start_with(vec![("DINE_WRITABLE_MOUNTS".into(), "1".into())])
}

async fn up(w: &World) -> AgentId {
    w.add_credential();
    let id =
        w.d.new_agent(&[WIDGET, PROMPT, "--agent", "claude", "--cred", "anthropic"]);
    w.wait_running(&id).await;
    id
}

/// After a restart: running, its agent resumed once more, its disk kept.
async fn resumed_after(w: &World, id: &AgentId, before: usize) {
    w.wait_running(id).await;
    assert_eq!(resumes(w), before + 1, "{:?}", w.events());
    assert!(
        w.guest(id).join("workspace/kept").exists(),
        "the disk survives"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn unmount_restarts_without_the_folder_and_the_agent_resumes() {
    let w = world();
    let id = up(&w).await;
    std::fs::write(w.guest(&id).join("workspace/kept"), "").unwrap();
    let (_share, share) = folder("dine-share");
    let (_docs, docs) = folder("dine-docs");
    dine(&w, &["mount", &ws(&id), &share, "/mnt/share"]);
    dine(&w, &["mount", &ws(&id), &docs, "/mnt/docs", "--ro"]);
    assert_eq!(mounts(&w, &id), [SHARE, "/mnt/docs:ro,uid=1001,gid=1001"]);

    // Its agent is in the middle of a turn when the folder goes.
    let status = w.guest(&id).join(format!("run/sessions/{id}.status"));
    std::fs::write(&status, "working").unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while w.d.agent(&id).await.1.status != AgentStatus::Working {
        assert!(Instant::now() < deadline, "never working\n{}", w.d.log());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let before = resumes(&w);
    let said = dine(&w, &["unmount", &ws(&id), "/mnt/share"]);
    assert!(said.contains("agents resumed"), "{said}");
    assert_eq!(mounts(&w, &id), ["/mnt/docs:ro,uid=1001,gid=1001"]);
    resumed_after(&w, &id, before).await;

    // The last folder, a read-only one.
    let before = resumes(&w);
    dine(&w, &["unmount", &ws(&id), "/mnt/docs/"]);
    assert_eq!(mounts(&w, &id), Vec::<String>::new());
    resumed_after(&w, &id, before).await;
}

/// The other changes that restart a sandbox through a snapshot of its disk
/// (network, credentials) keep its folder; one taken out while it is
/// stopped is gone when it starts.
#[tokio::test(flavor = "multi_thread")]
async fn a_folder_stays_through_other_restarts_and_goes_when_unmounted_while_stopped() {
    let w = world();
    let id = up(&w).await;
    std::fs::write(w.guest(&id).join("workspace/kept"), "").unwrap();
    let (_share, share) = folder("dine-share");
    dine(&w, &["mount", &ws(&id), &share, "/mnt/share"]);
    for change in [
        &["net", "deny", &ws(&id), "example.com"][..],
        &["cred", "revoke", &ws(&id), "anthropic"],
        &["cred", "grant", &ws(&id), "anthropic"],
    ] {
        let before = resumes(&w);
        dine(&w, change);
        assert_eq!(mounts(&w, &id), [SHARE], "after {change:?}");
        resumed_after(&w, &id, before).await;
    }

    dine(&w, &["stop", &ws(&id)]);
    let said = dine(&w, &["unmount", &ws(&id), "/mnt/share"]);
    assert!(said.contains("picks it up when it starts"), "{said}");
    let before = resumes(&w);
    dine(&w, &["start", &ws(&id)]);
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let (s, _) = w.d.agent(&id).await;
        assert_ne!(
            s.state,
            SandboxState::Failed,
            "{:?}\n{}",
            s.detail,
            w.d.log()
        );
        if s.state == SandboxState::Running && resumes(&w) > before {
            break;
        }
        assert!(Instant::now() < deadline, "{s:?}\n{}", w.d.log());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(mounts(&w, &id), Vec::<String>::new());
    assert!(w.guest(&id).join("workspace/kept").exists());
}
