//! An agent whose hooks say when it works (`StatusMethod::Hooks`) has its
//! session launched hooks-only (`dine_proto::term::HOOKS_ONLY_ENV`), so its
//! output alone never says working from the program's first byte: a
//! program started again that draws itself, or echoes a message dined
//! types, takes no turn. Before, dined said so with a frame once its
//! watcher had attached, and what came first read as a turn. Against the
//! stand-in `msb` of `common::fake`, which keeps `<session>.hooks-only`.

use crate::common;
use common::fake::{PROMPT, WIDGET, World};
use dine_proto::{AgentId, Harness, StatusMethod};

fn launched_hooks_only(w: &World, id: &AgentId) -> bool {
    w.guest(id)
        .join(format!("run/sessions/{id}.hooks-only"))
        .exists()
}

#[tokio::test]
async fn an_agent_whose_hooks_report_is_launched_hooks_only_and_no_other() {
    // Two sandboxes fit on any host.
    let w = World::start_with(vec![("DINE_SANDBOX_MEMORY".into(), "256M".into())]);
    for (agent, harness) in [("claude", Harness::Claude), ("codex", Harness::Codex)] {
        let id =
            w.d.new_agent(&[WIDGET, PROMPT, "--agent", agent, "--no-creds"]);
        w.wait_running(&id).await;
        let hooks = dine::harness::preset(&harness)
            .unwrap()
            .is_some_and(|p| p.status == StatusMethod::Hooks);
        assert_eq!(launched_hooks_only(&w, &id), hooks, "{agent}");
    }
}
