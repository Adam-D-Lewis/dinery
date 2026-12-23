//! Actions agents ask their owner to approve (`dine mail send`): only the
//! sandbox's owner answers, once, before it expires.

use dine::approvals::{Requester, Store};
use dine::authz::Principal;
use dine_proto::approvals::{APPROVAL_WAIT_MS, Action, Mail, State};
use dine_proto::profile::Role;

const NOON: u64 = 20_000 * 86_400_000 + 43_200_000;

fn store() -> Store {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    Store::new(std::env::temp_dir().join(format!("dine-approvals-{}-{n}", std::process::id())))
}

fn bobs_sandbox() -> Requester {
    Requester {
        workspace: "bob00001".parse().unwrap(),
        born: None,
        machine: None,
        agent: None,
        agent_title: "Inbox".into(),
        owner: Some("bob@example.com".into()),
    }
}

fn email() -> Action {
    Action::MailSend(Mail {
        to: vec!["carol@example.com".into()],
        cc: vec![],
        subject: "Hello".into(),
        body: "Hi Carol".into(),
    })
}

fn users() -> dine::artifacts::Users {
    [
        ("alice@example.com", Role::Member),
        ("bob@example.com", Role::Member),
    ]
    .into_iter()
    .map(|(e, r)| (e.to_owned(), r))
    .collect()
}

fn user(email: &str) -> Principal {
    Principal::User {
        email: email.into(),
        role: Role::Member,
    }
}

#[test]
fn only_the_sandboxs_owner_sees_and_answers_it() {
    let s = store();
    let a = s
        .ask(
            &bobs_sandbox(),
            email(),
            "google-bob-send",
            "bob@example.com",
            NOON,
        )
        .unwrap();
    let alice = user("alice@example.com");
    assert!(s.list(&alice, &users()).is_empty());
    assert!(s.decide(&alice, &users(), &a.id, true, NOON).is_err());
    let machine = Principal::Machine(iroh::SecretKey::generate().public());
    assert!(s.decide(&machine, &users(), &a.id, true, NOON).is_err());
    let bob = user("bob@example.com");
    let ok = s.decide(&bob, &users(), &a.id, true, NOON + 1).unwrap();
    assert_eq!(ok.state, State::Approved);
    assert_eq!(ok.decided_by.as_deref(), Some("bob@example.com"));
    assert!(s.decide(&bob, &users(), &a.id, false, NOON + 2).is_err());
}

#[test]
fn an_unanswered_action_expires_and_cannot_be_approved_late() {
    let s = store();
    let a = s
        .ask(
            &bobs_sandbox(),
            email(),
            "google-bob-send",
            "bob@example.com",
            NOON,
        )
        .unwrap();
    let bob = user("bob@example.com");
    let late = NOON + APPROVAL_WAIT_MS + 1;
    assert!(s.decide(&bob, &users(), &a.id, true, late).is_err());
    assert_eq!(s.get(&bob, &users(), &a.id).unwrap().state, State::Expired);
}

#[test]
fn a_sandbox_cannot_flood_its_owner() {
    let s = store();
    for _ in 0..dine::approvals::MAX_WAITING {
        s.ask(
            &bobs_sandbox(),
            email(),
            "google-bob-send",
            "bob@example.com",
            NOON,
        )
        .unwrap();
    }
    assert!(
        s.ask(
            &bobs_sandbox(),
            email(),
            "google-bob-send",
            "bob@example.com",
            NOON
        )
        .is_err()
    );
}

#[test]
fn finished_actions_are_forgotten_after_a_week_and_the_list_stays_small() {
    use dine_proto::approvals::{KEEP_MS, MAX_LISTED};
    let s = store();
    let bob = user("bob@example.com");
    let old = s
        .ask(
            &bobs_sandbox(),
            email(),
            "google-bob-send",
            "bob@example.com",
            NOON,
        )
        .unwrap();
    s.decide(&bob, &users(), &old.id, false, NOON + 1).unwrap();
    let recent = s
        .ask(
            &bobs_sandbox(),
            email(),
            "google-bob-send",
            "bob@example.com",
            NOON + KEEP_MS,
        )
        .unwrap();
    let later = NOON + KEEP_MS + 10;
    s.expire(later);
    let ids: Vec<String> = s.list(&bob, &users()).into_iter().map(|a| a.id).collect();
    assert!(!ids.contains(&old.id), "a week-old declined action is kept");
    assert!(ids.contains(&recent.id));
    // However many there are, the list holds the newest few.
    for i in 0..(MAX_LISTED as u64 + 5) {
        let a = s
            .ask(
                &bobs_sandbox(),
                email(),
                "google-bob-send",
                "bob@example.com",
                later + i,
            )
            .unwrap();
        s.decide(&bob, &users(), &a.id, false, later + i).unwrap();
    }
    assert_eq!(s.list(&bob, &users()).len(), MAX_LISTED);
}

#[test]
fn one_worker_cannot_flood_its_owner_through_many_sandboxes() {
    use dine::approvals::MAX_WAITING_PER_MACHINE;
    let s = store();
    let on_worker = |i: usize| Requester {
        workspace: format!("w{i:07}").parse().unwrap(),
        born: None,
        agent: None,
        agent_title: "Inbox".into(),
        owner: Some("bob@example.com".into()),
        machine: Some("worker-key".into()),
    };
    for i in 0..MAX_WAITING_PER_MACHINE {
        s.ask(
            &on_worker(i),
            email(),
            "google-bob-send",
            "bob@example.com",
            NOON,
        )
        .unwrap();
    }
    assert!(
        s.ask(
            &on_worker(999),
            email(),
            "google-bob-send",
            "bob@example.com",
            NOON
        )
        .is_err()
    );
    // Another machine's sandboxes still ask.
    s.ask(
        &bobs_sandbox(),
        email(),
        "google-bob-send",
        "bob@example.com",
        NOON,
    )
    .unwrap();
}

#[test]
fn texts_are_held_to_a_daily_number_whatever_is_approved() {
    use dine::approvals::MAX_TEXTS_PER_DAY;
    use dine_proto::approvals::Sms;
    let s = store();
    let bob = user("bob@example.com");
    let text = || {
        Action::SmsSend(Sms {
            to: "+447700900123".into(),
            text: "Late".into(),
        })
    };
    for i in 0..MAX_TEXTS_PER_DAY as u64 {
        let a = s
            .ask(
                &bobs_sandbox(),
                text(),
                "twilio-x",
                "+15005550006 (Example)",
                NOON + i,
            )
            .unwrap();
        s.decide(&bob, &users(), &a.id, true, NOON + i).unwrap();
    }
    let over = s
        .ask(
            &bobs_sandbox(),
            text(),
            "twilio-x",
            "+15005550006 (Example)",
            NOON + 100,
        )
        .unwrap();
    let e = s
        .decide(&bob, &users(), &over.id, true, NOON + 100)
        .unwrap_err();
    assert!(e.contains("texts"), "{e}");
    // Declining is always possible; emails are not texts.
    s.decide(&bob, &users(), &over.id, false, NOON + 101)
        .unwrap();
    let mail = s
        .ask(
            &bobs_sandbox(),
            email(),
            "google-bob-send",
            "bob@example.com",
            NOON + 102,
        )
        .unwrap();
    s.decide(&bob, &users(), &mail.id, true, NOON + 103)
        .unwrap();
}
