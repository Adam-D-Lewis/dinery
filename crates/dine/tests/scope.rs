//! Two people, one machine: whose credentials each may see and use.

use dine::authz::Principal;
use dine::scope::{MAX_OWN_NAME, Scope, is_tagged, tag};
use dine_proto::profile::Role;

fn person(email: &str, role: Role) -> Scope {
    Scope::of(&Principal::User {
        email: email.into(),
        role,
    })
}

#[test]
fn a_person_stores_credentials_under_their_own_prefix_and_never_sees_anothers() {
    let alice = person("alice@example.com", Role::Member);
    let bob = person("bob@example.com", Role::Member);
    let a = alice.stored_name("github").unwrap();
    let b = bob.stored_name("github").unwrap();
    assert_ne!(a, b, "the same name does not clash");
    assert!(is_tagged(&a) && is_tagged(&b));
    assert!(alice.sees(&a) && !alice.sees(&b));
    assert!(bob.sees(&b) && !bob.sees(&a));
    assert_eq!(alice.shown(&a), "github");
    // The address is compared lower case.
    assert_eq!(tag("Alice@Example.com"), tag("alice@example.com"));
}

#[test]
fn only_an_owner_person_or_a_device_sees_the_machines_older_credentials() {
    let legacy = "github";
    let alice = person("alice@example.com", Role::Owner);
    let bob = person("bob@example.com", Role::Member);
    let carol = person("carol@example.com", Role::Viewer);
    assert!(alice.sees(legacy));
    assert!(!bob.sees(legacy));
    assert!(!carol.sees(legacy));
    let bobs = bob.stored_name("github").unwrap();
    assert!(
        !alice.sees(&bobs),
        "even an owner person does not see a member's"
    );
    // A device, or the owner at the machine, is the fleet owner: the
    // machine's own, never a person's, nor may it store one under a
    // person's prefix.
    for p in [Principal::Owner, Principal::LanOpen] {
        let s = Scope::of(&p);
        assert!(s.sees(legacy), "{p:?}");
        assert!(!s.sees(&bobs), "{p:?} sees bob's");
        assert!(s.stored_name(&bobs).is_err(), "{p:?} may store as bob");
    }
}

#[test]
fn a_persons_credential_names_fit_the_vault() {
    let bob = person("bob@example.com", Role::Member);
    assert!(bob.stored_name(&"a".repeat(MAX_OWN_NAME)).is_ok());
    assert!(bob.stored_name(&"a".repeat(MAX_OWN_NAME + 1)).is_err());
    assert!(!is_tagged("github") && !is_tagged("u-ZZZZZZZZ-x"));
    // The bare prefix is a person's too: the owner cannot store it for
    // them to find among their own.
    assert!(is_tagged("u-0123abcd-"));
    assert!(
        Scope::of(&Principal::Owner)
            .stored_name("u-0123abcd-")
            .is_err()
    );
}

/// The owner's devices act for the fleet's one owner person. The machine
/// itself (its local socket, and schedules and delegated agents, which run
/// as it) never does: others can save or start those.
#[test]
fn devices_act_for_the_one_owner_person_and_the_machine_never_does() {
    let alices = person("alice@example.com", Role::Owner)
        .stored_name("google")
        .unwrap();
    let bobs = person("bob@example.com", Role::Member)
        .stored_name("google")
        .unwrap();
    let one = ["alice@example.com".to_string()];
    let device = Principal::Client(iroh::SecretKey::generate().public());
    let s = Scope::of_in(&device, &one);
    assert!(s.sees(&alices) && s.sees("github"));
    assert!(!s.sees(&bobs), "a device sees a member's");
    assert_eq!(s.shown(&alices), "google");
    assert!(
        s.stored_name(&alices).is_err(),
        "a device may store as alice"
    );
    for p in [Principal::Owner, Principal::LanOpen] {
        let s = Scope::of_in(&p, &one);
        assert!(!s.sees(&alices) && s.sees("github"), "{p:?}");
    }
    // With two owner persons, devices act for neither.
    let two = [
        "alice@example.com".to_string(),
        "bob@example.com".to_string(),
    ];
    assert!(!Scope::of_in(&device, &two).sees(&alices));
}
