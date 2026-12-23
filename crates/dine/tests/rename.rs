//! An owner names an agent and the group its sandbox is listed in: the
//! names are kept across a restart, cleared by a blank one, shown by
//! `dine ls`, and renaming never starts a stopped or paused sandbox.

use crate::common::fake::{PROMPT, WIDGET, World};
use dine_proto::{AgentId, Request, Response, SandboxState};

fn world() -> World {
    let w = World::start_with(vec![
        ("DINE_IDLE_PAUSE".into(), "off".into()),
        ("DINE_SANDBOX_MEMORY".into(), "512M".into()),
        ("DINE_MEMORY_RESERVE".into(), "0M".into()),
    ]);
    w.add_credential();
    w
}

async fn agent(w: &World) -> AgentId {
    let id =
        w.d.new_agent(&[WIDGET, PROMPT, "--agent", "claude", "--cred", "anthropic"]);
    w.d.wait_started(&id).await;
    id
}

fn boots(w: &World, id: &AgentId) -> usize {
    let vm = id.workspace.sandbox_name();
    w.events()
        .iter()
        .filter(|e| **e == format!("start {vm}") || **e == format!("restore {vm}"))
        .count()
}

#[tokio::test]
async fn an_agent_is_listed_by_the_name_it_was_given_until_it_is_cleared() {
    let mut w = world();
    let id = agent(&w).await;
    w.d.cli(&["rename", &id.to_string(), "  Billing fixes "]);
    assert_eq!(
        w.d.agent(&id).await.1.name.as_deref(),
        Some("Billing fixes")
    );
    let ls = String::from_utf8(w.d.cli(&["ls"]).stdout).unwrap();
    assert!(ls.contains("Billing fixes"), "{ls}");
    w.d.crash_and_restart();
    assert_eq!(
        w.d.agent(&id).await.1.name.as_deref(),
        Some("Billing fixes"),
        "kept across a restart"
    );
    w.d.cli(&["rename", &id.to_string(), ""]);
    assert_eq!(w.d.agent(&id).await.1.name, None);
    let ls = String::from_utf8(w.d.cli(&["ls"]).stdout).unwrap();
    assert!(!ls.contains("Billing fixes"), "{ls}");
}

#[tokio::test]
async fn a_name_that_is_too_long_or_not_one_line_is_refused_and_the_old_one_kept() {
    let w = world();
    let id = agent(&w).await;
    w.d.cli(&["rename", &id.to_string(), "Billing fixes"]);
    for bad in ["x".repeat(dine_proto::MAX_NAME + 1), "two\nlines".into()] {
        let r =
            w.d.request(Request::RenameAgent {
                agent: id.clone(),
                name: Some(bad),
            })
            .await;
        assert!(matches!(r, Response::Error { .. }), "{r:?}");
    }
    assert_eq!(
        w.d.agent(&id).await.1.name.as_deref(),
        Some("Billing fixes")
    );
}

#[tokio::test]
async fn renaming_starts_neither_a_stopped_nor_a_paused_sandbox() {
    let w = world();
    let stopped = agent(&w).await;
    let paused = agent(&w).await;
    assert_eq!(
        w.d.request(Request::Stop {
            workspace: stopped.workspace.clone()
        })
        .await,
        Response::Ok
    );
    w.d.cli(&["pause", &paused.to_string()]);
    let before = (boots(&w, &stopped), boots(&w, &paused));
    for id in [&stopped, &paused] {
        let r =
            w.d.request(Request::RenameAgent {
                agent: id.clone(),
                name: Some("Setup only".into()),
            })
            .await;
        assert_eq!(r, Response::Ok);
        let r =
            w.d.request(Request::RenameGroup {
                workspace: id.workspace.clone(),
                name: Some("Billing".into()),
            })
            .await;
        assert_eq!(r, Response::Ok);
        let (ws, a) = w.d.agent(id).await;
        assert_eq!(a.name.as_deref(), Some("Setup only"));
        assert_eq!(ws.group.as_deref(), Some("Billing"));
        assert_eq!(ws.state, SandboxState::Stopped);
    }
    assert!(w.d.agent(&paused).await.0.paused.is_some(), "still paused");
    assert_eq!((boots(&w, &stopped), boots(&w, &paused)), before);
}

#[tokio::test]
async fn a_group_name_stands_in_for_the_folder_and_a_blank_one_clears_it() {
    let mut w = world();
    let id = agent(&w).await;
    let group = |name: Option<&str>| Request::RenameGroup {
        workspace: id.workspace.clone(),
        name: name.map(str::to_owned),
    };
    w.d.cli(&["rename", "--group", &id.to_string(), " Billing "]);
    let (ws, _) = w.d.agent(&id).await;
    assert_eq!(ws.group.as_deref(), Some("Billing"));
    assert_eq!(ws.projects, ["widget"], "the folder keeps its name");
    w.d.crash_and_restart();
    assert_eq!(w.d.agent(&id).await.0.group.as_deref(), Some("Billing"));
    assert_eq!(w.d.request(group(Some("  "))).await, Response::Ok);
    assert_eq!(w.d.agent(&id).await.0.group, None);
}
