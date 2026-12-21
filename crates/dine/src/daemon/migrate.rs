//! One-off changes to stored state, each numbered by the state version it
//! brings the data directory to (`crate::state_version`) and run once,
//! when a start finds an older version. Each is logged and told to the
//! owners. Never a check that runs at every start (docs/design/grants.md).

use crate::model::{GrantRecord, Workspace};
use crate::store::Store;
use dine_proto::WorkspaceId;
use std::collections::BTreeMap;

/// What the migrations did, to tell the owners once dined is up.
#[derive(Debug, Default)]
pub(super) struct Done {
    /// Grants stamped as made before records (2).
    pub stamped: usize,
    /// Every migration's changes were saved, so the version may move on.
    pub saved: bool,
}

/// Runs every migration past `found` on the loaded `workspaces`, saving
/// each changed one to `store`.
pub(super) fn run(
    found: u32,
    workspaces: &mut BTreeMap<WorkspaceId, Workspace>,
    store: &Store,
    now_ms: u64,
) -> Done {
    let mut done = Done {
        saved: true,
        ..Done::default()
    };
    if found < 2 {
        stamp_grants(workspaces, store, now_ms, &mut done);
    }
    done
}

/// 2: each grant carries a record of who made it. A grant from before
/// records gets one saying so, and is kept exactly as it is.
fn stamp_grants(
    workspaces: &mut BTreeMap<WorkspaceId, Workspace>,
    store: &Store,
    now_ms: u64,
    done: &mut Done,
) {
    for w in workspaces.values_mut() {
        let missing: Vec<String> = w
            .policy
            .credentials
            .iter()
            .filter(|c| !w.granted.contains_key(*c))
            .cloned()
            .collect();
        if missing.is_empty() {
            continue;
        }
        for c in &missing {
            w.granted.insert(
                c.clone(),
                GrantRecord {
                    by: None,
                    via: "made before dine recorded who grants".into(),
                    at_ms: now_ms,
                },
            );
        }
        tracing::info!(
            "state migration 2: {}: kept {} as granted, marked as made before records",
            w.id,
            missing.join(", ")
        );
        done.stamped += missing.len();
        // Not saved: the version stays, and the next start stamps it again.
        if let Err(e) = store.save(w) {
            tracing::error!("state migration 2: saving {}: {e}", w.id);
            done.saved = false;
        }
    }
}
