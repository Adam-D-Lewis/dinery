//! State written by a newer dined is never acted on by an older one
//! (docs/design/grants.md). An older dined acting on it once took the
//! owner's own credentials from their sandboxes by rules it no longer
//! shared. Now a dined that finds a newer state version refuses to start,
//! says which, and changes nothing.

use crate::common;
use common::fake::{PROMPT, WIDGET, World};
use std::collections::BTreeMap;
use std::path::Path;

/// Every file under `dir` and its contents.
fn snapshot(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            let t = e.file_type().unwrap();
            if t.is_dir() {
                todo.push(p);
            } else if t.is_file() {
                out.insert(
                    p.strip_prefix(dir).unwrap().display().to_string(),
                    std::fs::read(&p).unwrap(),
                );
            }
        }
    }
    out
}

#[tokio::test]
async fn an_older_dined_refuses_newer_state_and_changes_nothing() {
    let mut w = World::start();
    let data = w.d.home.join("data");
    let version = || std::fs::read_to_string(data.join("state-version")).unwrap();
    assert_eq!(version().trim(), dine::state_version::CURRENT.to_string());
    w.add_credential();
    let id =
        w.d.new_agent(&[WIDGET, PROMPT, "--agent", "claude", "--cred", "anthropic"]);
    w.wait_running(&id).await;
    w.d.crash();

    // A newer dined wrote this data directory.
    let newer = dine::state_version::CURRENT + 1;
    std::fs::write(data.join("state-version"), format!("{newer}\n")).unwrap();
    let before = snapshot(&data);
    let said = w.d.start_refused();
    assert!(
        said.contains(&format!("state version {newer}"))
            && said.contains(&format!("up to {}", dine::state_version::CURRENT)),
        "{said}"
    );
    assert_eq!(snapshot(&data), before, "the refused start changed state");

    // With the newer build back (here: the version it understands), it
    // starts, and the sandbox holds what it was granted.
    std::fs::write(
        data.join("state-version"),
        dine::state_version::CURRENT.to_string(),
    )
    .unwrap();
    w.d.come_back();
    let (ws, _) = w.d.agent(&id).await;
    assert_eq!(ws.policy.credentials, ["anthropic"]);
}
