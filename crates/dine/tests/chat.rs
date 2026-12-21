//! The orchestrator chat's record: messages, proposals the owner approves
//! once, and what a long poll returns.

use dine::chat::Log;
use dine_proto::chat::{Decision, MAX_PENDING, MAX_TEXT, PROPOSAL_TTL_MS, Proposal, Speaker};
use dine_proto::{Harness, ProjectSource, WorkspaceId};

fn ws(s: &str) -> WorkspaceId {
    s.parse().unwrap()
}

const ME: &str = "orch0001";

fn remove(s: &str) -> Proposal {
    Proposal::Remove { workspace: ws(s) }
}

#[test]
fn a_poll_returns_only_what_changed_after_the_revision_it_names() {
    let mut log = Log::default();
    log.post(Speaker::Owner, "status?", 1).unwrap();
    let seen = log.rev();
    log.post(Speaker::Orchestrator, "Two agents work.", 2)
        .unwrap();
    let new = log.since(seen);
    assert_eq!(new.len(), 1);
    assert_eq!(new[0].text, "Two agents work.");
    assert_eq!(new[0].from, Speaker::Orchestrator);
    assert!(log.since(log.rev()).is_empty());
    assert_eq!(log.since(0).len(), 2);
}

#[test]
fn empty_and_oversized_messages_are_refused_and_control_bytes_dropped() {
    let mut log = Log::default();
    assert!(log.post(Speaker::Owner, "  \n ", 1).is_err());
    assert!(
        log.post(Speaker::Owner, &"x".repeat(MAX_TEXT + 1), 1)
            .is_err()
    );
    log.post(Speaker::Orchestrator, "a\x1b[31mb\x07\nc\td", 1)
        .unwrap();
    assert_eq!(log.since(0)[0].text, "a[31mb\nc\td");
}

#[test]
fn an_approved_proposal_is_handed_out_once_and_its_outcome_recorded() {
    let mut log = Log::default();
    let id = log
        .propose(remove("k3x9ab2q"), "finished a week ago", &ws(ME), 10)
        .unwrap();
    let item = &log.since(0)[0];
    assert_eq!(item.decision, Some(Decision::Pending));
    let seen = log.rev();
    assert_eq!(log.decide(id, true, 20).unwrap(), Some(remove("k3x9ab2q")));
    // A second tab, or a replay, gets nothing to send.
    assert!(log.decide(id, true, 21).is_err());
    assert!(log.decide(id, false, 21).is_err());
    // The change shows to a poll that saw the proposal already.
    assert_eq!(
        log.since(seen)[0].decision,
        Some(Decision::Approved { at_ms: 20 })
    );
    log.outcome(id, true, "deleted", 30).unwrap();
    assert!(log.outcome(id, true, "again", 31).is_err());
    assert_eq!(
        log.since(0)[0].decision,
        Some(Decision::Done {
            at_ms: 30,
            ok: true,
            text: "deleted".into()
        })
    );
}

#[test]
fn a_declined_proposal_hands_out_nothing_and_takes_no_outcome() {
    let mut log = Log::default();
    let id = log.propose(remove("k3x9ab2q"), "", &ws(ME), 10).unwrap();
    assert_eq!(log.decide(id, false, 20).unwrap(), None);
    assert!(log.decide(id, true, 21).is_err());
    assert!(log.outcome(id, true, "deleted", 22).is_err());
}

#[test]
fn a_message_is_no_proposal_and_cannot_be_approved() {
    let mut log = Log::default();
    let id = log.post(Speaker::Orchestrator, "approve me", 1).unwrap();
    assert!(log.decide(id, true, 2).is_err());
    assert!(log.decide(999, true, 2).is_err());
}

#[test]
fn a_proposal_left_unanswered_expires() {
    let mut log = Log::default();
    let id = log.propose(remove("k3x9ab2q"), "", &ws(ME), 10).unwrap();
    assert!(log.decide(id, true, 10 + PROPOSAL_TTL_MS + 1).is_err());
    assert_eq!(log.since(0)[0].decision, Some(Decision::Expired));
}

#[test]
fn only_so_many_proposals_wait_at_once() {
    let mut log = Log::default();
    for _ in 0..MAX_PENDING {
        log.propose(remove("k3x9ab2q"), "", &ws(ME), 1).unwrap();
    }
    assert!(log.propose(remove("k3x9ab2q"), "", &ws(ME), 1).is_err());
    let first = log.since(0)[0].id;
    log.decide(first, false, 2).unwrap();
    log.propose(remove("k3x9ab2q"), "", &ws(ME), 3).unwrap();
}

#[test]
fn the_orchestrator_cannot_propose_anything_about_its_own_sandbox() {
    let mut log = Log::default();
    for p in [
        remove(ME),
        Proposal::Grant {
            workspace: ws(ME),
            credential: "github".into(),
        },
        Proposal::Answer {
            agent: format!("{ME}.1").parse().unwrap(),
            text: "1".into(),
            screen: String::new(),
        },
    ] {
        assert!(log.propose(p, "", &ws(ME), 1).is_err());
    }
}

#[test]
fn proposals_with_bad_fields_are_refused() {
    let mut log = Log::default();
    let new = |url: &str, creds: &[&str]| Proposal::New {
        projects: vec![ProjectSource::Git {
            url: url.into(),
            branch: None,
        }],
        harness: Harness::Claude,
        prompt: "fix the test".into(),
        credentials: creds.iter().map(|c| c.to_string()).collect(),
        machine: None,
        model: None,
    };
    assert!(
        log.propose(
            new("https://github.com/example/app", &["github"]),
            "",
            &ws(ME),
            1
        )
        .is_ok()
    );
    for bad in [
        new("http://github.com/example/app", &[]),
        new("file:///etc", &[]),
        new("https://github.com/example/app", &["bad name"]),
        new("https://github.com/example/app", &[""]),
        // Reads as GitHub, goes elsewhere.
        new("https://github.com@evil.example/x/y", &[]),
        // A model is one name, never words that read as more of the card.
        match new("https://github.com/example/app", &[]) {
            Proposal::New {
                projects,
                harness,
                prompt,
                credentials,
                machine,
                ..
            } => Proposal::New {
                projects,
                harness,
                prompt,
                credentials,
                machine,
                model: Some("fireworks/x with credentials none".into()),
            },
            other => other,
        },
        Proposal::Grant {
            workspace: ws("k3x9ab2q"),
            credential: "a/b".into(),
        },
        Proposal::Answer {
            agent: "k3x9ab2q".parse().unwrap(),
            text: "".into(),
            screen: String::new(),
        },
    ] {
        assert!(log.propose(bad.clone(), "", &ws(ME), 1).is_err(), "{bad:?}");
    }
    assert!(
        log.propose(remove("k3x9ab2q"), &"x".repeat(5000), &ws(ME), 1)
            .is_err()
    );
}

#[test]
fn an_answer_is_due_until_the_orchestrator_speaks_after_the_owner() {
    let mut log = Log::default();
    assert!(!log.answer_due());
    log.post(Speaker::Owner, "status?", 1).unwrap();
    assert!(log.answer_due());
    log.post(Speaker::Dine, "started", 2).unwrap();
    assert!(log.answer_due());
    log.post(Speaker::Orchestrator, "All quiet.", 3).unwrap();
    assert!(!log.answer_due());
}

#[test]
fn old_messages_go_but_waiting_proposals_stay() {
    let mut log = Log::default();
    let id = log.propose(remove("k3x9ab2q"), "", &ws(ME), 1).unwrap();
    for i in 0..dine::chat::MAX_ITEMS + 10 {
        log.post(Speaker::Owner, &format!("m{i}"), 2).unwrap();
    }
    let all = log.since(0);
    assert!(all.len() <= dine::chat::MAX_ITEMS + 1);
    assert!(all.iter().any(|i| i.id == id));
    assert_eq!(
        all.last().unwrap().text,
        format!("m{}", dine::chat::MAX_ITEMS + 9)
    );
}

#[test]
fn the_log_survives_a_save_and_load() {
    let dir = crate::common::TempDir::new("chat");
    let path = dir.join("chat.json");
    let mut log = Log::default();
    log.post(Speaker::Owner, "hi", 1).unwrap();
    log.save(&path).unwrap();
    let back = Log::load(&path).unwrap();
    assert_eq!(back.since(0), log.since(0));
    assert_eq!(back.rev(), log.rev());
    // A new message gets a new id after loading.
    let mut back = back;
    let id = back.post(Speaker::Owner, "again", 2).unwrap();
    assert!(back.since(0).iter().filter(|i| i.id == id).count() == 1);
    assert!(
        Log::load(&dir.join("none.json"))
            .unwrap()
            .since(0)
            .is_empty()
    );
}
