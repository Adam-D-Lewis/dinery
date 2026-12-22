use dine::fleet::{Fleet, FleetError, Handover, Op, OpKind};
use iroh::SecretKey;

const RELAY: &str = "https://relay.example.com/";

struct World {
    machine: SecretKey,
    fleet: Fleet,
}

/// A fleet as dined keeps it: its first machine wrote the first handover
/// at start, so only the control plane's signature adds devices.
fn world() -> World {
    let machine = SecretKey::generate();
    let mut fleet = Fleet::genesis(&machine, "machine-a", RELAY, 1);
    assert!(fleet.migrate(&machine, true, 1).unwrap());
    World { machine, fleet }
}

#[test]
fn the_first_machine_and_the_clients_it_adds_are_members() {
    let mut w = world();
    let phone = SecretKey::generate().public();
    let stranger = SecretKey::generate().public();
    w.fleet.add_client(&w.machine, phone, "phone", 2).unwrap();

    assert!(w.fleet.is_machine(&w.machine.public()));
    assert!(w.fleet.is_client(&phone));
    assert!(!w.fleet.is_client(&stranger));
    assert!(!w.fleet.is_machine(&phone), "a client is not a machine");
}

#[test]
fn a_non_member_cannot_add_anyone() {
    let mut w = world();
    let outsider = SecretKey::generate();
    let friend = SecretKey::generate().public();
    assert!(matches!(
        w.fleet.add_client(&outsider, friend, "friend", 2),
        Err(FleetError::NotMember)
    ));
    assert!(!w.fleet.is_client(&friend));
}

#[test]
fn a_tampered_log_loses_the_tampered_op() {
    let mut w = world();
    let phone = SecretKey::generate().public();
    w.fleet.add_client(&w.machine, phone, "phone", 2).unwrap();
    let json = serde_json::to_string(&w.fleet).unwrap();
    let evil = SecretKey::generate().public();
    let tampered = json.replace(&phone.to_string(), &evil.to_string());
    let loaded: Fleet = serde_json::from_str(&tampered).unwrap();
    assert!(!loaded.is_client(&evil));
    assert!(!loaded.is_client(&phone));
    assert!(loaded.is_machine(&w.machine.public()));
}

#[test]
fn revoking_a_machine_also_drops_the_machines_it_added() {
    let mut w = world();
    let machine_b = SecretKey::generate();
    let machine_c = SecretKey::generate().public();
    let phone = SecretKey::generate().public();
    w.fleet
        .add_machine(&w.machine, machine_b.public(), "machine-b", RELAY, 2)
        .unwrap();
    w.fleet
        .add_machine(&machine_b, machine_c, "machine-c", RELAY, 3)
        .unwrap();
    w.fleet.add_client(&w.machine, phone, "phone", 4).unwrap();

    assert_eq!(
        w.fleet.would_drop(&machine_b.public()),
        vec![machine_b.public(), machine_c]
    );
    w.fleet.revoke(&w.machine, machine_b.public(), 5).unwrap();

    assert!(!w.fleet.is_machine(&machine_b.public()));
    assert!(!w.fleet.is_machine(&machine_c));
    assert!(w.fleet.is_client(&phone));
    assert!(matches!(
        w.fleet
            .add_machine(&machine_b, SecretKey::generate().public(), "x", RELAY, 6),
        Err(FleetError::NotMember)
    ));
}

#[test]
fn a_client_key_cannot_vouch_for_anyone() {
    let mut w = world();
    let laptop = SecretKey::generate();
    w.fleet
        .add_client(&w.machine, laptop.public(), "laptop", 2)
        .unwrap();
    let friend = SecretKey::generate().public();
    assert!(matches!(
        w.fleet.add_client(&laptop, friend, "friend", 3),
        Err(FleetError::NotMember)
    ));
    assert!(matches!(
        w.fleet.revoke(&laptop, w.machine.public(), 3),
        Err(FleetError::Genesis | FleetError::NotMember)
    ));
    assert!(!w.fleet.is_client(&friend));
}

#[test]
fn only_a_machine_can_move_its_own_relay() {
    let mut w = world();
    let b = SecretKey::generate();
    w.fleet
        .add_machine(
            &w.machine,
            b.public(),
            "machine-b",
            "https://relay-b.example.com/",
            2,
        )
        .unwrap();
    // Another member tries to pin b's relay somewhere else, far in the future.
    w.fleet
        .add_machine(
            &w.machine,
            b.public(),
            "machine-b",
            "https://evil.example.com/",
            u64::MAX,
        )
        .unwrap();
    assert_eq!(
        w.fleet.members().machines[&b.public()].1,
        "https://relay-b.example.com/"
    );
    w.fleet
        .add_machine(
            &b,
            b.public(),
            "machine-b",
            "https://relay-c.example.com/",
            3,
        )
        .unwrap();
    assert_eq!(
        w.fleet.members().machines[&b.public()].1,
        "https://relay-c.example.com/"
    );
}

#[test]
fn a_revoked_key_stays_revoked_even_if_added_again() {
    let mut w = world();
    let phone = SecretKey::generate().public();
    w.fleet.add_client(&w.machine, phone, "phone", 2).unwrap();
    w.fleet.revoke(&w.machine, phone, 3).unwrap();
    assert!(matches!(
        w.fleet.add_client(&w.machine, phone, "phone", 4),
        Err(FleetError::Revoked)
    ));
    assert!(!w.fleet.is_client(&phone));
}

#[test]
fn the_first_machine_cannot_be_revoked() {
    let mut w = world();
    let m = w.machine.public();
    assert!(matches!(
        w.fleet.revoke(&w.machine, m, 2),
        Err(FleetError::Genesis)
    ));
}

#[test]
fn merging_logs_in_any_order_gives_the_same_members() {
    let mut a = world();
    let mut b = Fleet::from_json(&serde_json::to_string(&a.fleet).unwrap()).unwrap();
    let second = SecretKey::generate();
    a.fleet
        .add_machine(&a.machine, second.public(), "machine-b", RELAY, 2)
        .unwrap();
    b.add_machine(&a.machine, second.public(), "machine-b", RELAY, 2)
        .unwrap();
    let phone = SecretKey::generate().public();
    let laptop = SecretKey::generate().public();
    a.fleet.add_client(&a.machine, phone, "phone", 3).unwrap();
    b.add_client(&a.machine, laptop, "laptop", 3).unwrap();
    b.revoke(&a.machine, phone, 4).unwrap();

    let mut ab = a.fleet.clone();
    ab.merge(&b).unwrap();
    let mut ba = b.clone();
    ba.merge(&a.fleet).unwrap();
    assert_eq!(ab.members(), ba.members());
    assert!(ab.is_client(&laptop));
    assert!(!ab.is_client(&phone));
    assert!(ab.is_machine(&second.public()));
}

#[test]
fn logs_from_another_fleet_do_not_merge() {
    let mut a = world();
    let b = world();
    assert!(matches!(
        a.fleet.merge(&b.fleet),
        Err(FleetError::OtherFleet)
    ));
}

#[test]
fn a_machine_can_announce_a_new_relay() {
    let mut w = world();
    let m = w.machine.public();
    w.fleet
        .add_machine(
            &w.machine,
            m,
            "machine-a",
            "https://new-relay.example.com/",
            5,
        )
        .unwrap();
    assert_eq!(
        w.fleet.members().machines[&m].1,
        "https://new-relay.example.com/"
    );
}

/// AUTH-1: a worker's signature makes no device, through its own dine or a
/// log it forged, so a worker cannot let a key of its own in.
#[test]
fn a_worker_cannot_make_a_device() {
    let mut a = world();
    let b = SecretKey::generate();
    a.fleet
        .add_machine(&a.machine, b.public(), "machine-b", RELAY, 2)
        .unwrap();
    let mut on_b = Fleet::from_json(&serde_json::to_string(&a.fleet).unwrap()).unwrap();
    let mallory = SecretKey::generate().public();
    assert!(matches!(
        on_b.add_client(&b, mallory, "mallory", 3),
        Err(FleetError::NotControlPlane)
    ));
    // A changed dine on the worker signs it anyway, and syncs it.
    on_b.append_unchecked(
        &b,
        Op {
            kind: OpKind::AddClient,
            subject: mallory,
            name: "mallory".into(),
            at: 3,
        },
    );
    a.fleet.merge(&on_b).unwrap();
    assert!(!a.fleet.is_client(&mallory));
    assert!(!a.fleet.is_member(&mallory));
    // Nor can it remove the owner's phone, or move the fleet's relay.
    let phone = SecretKey::generate().public();
    a.fleet.add_client(&a.machine, phone, "phone", 4).unwrap();
    on_b.merge(&a.fleet).unwrap();
    assert!(matches!(
        on_b.revoke(&b, phone, 5),
        Err(FleetError::NotControlPlane)
    ));
    on_b.append_unchecked(
        &b,
        Op {
            kind: OpKind::Revoke,
            subject: phone,
            name: String::new(),
            at: 5,
        },
    );
    on_b.relay_unchecked(
        &b,
        dine::fleet::RelaySetting {
            relay: Some("https://evil.example.com".into()),
            at: u64::MAX,
        },
    );
    a.fleet.merge(&on_b).unwrap();
    assert!(a.fleet.is_client(&phone));
    assert_eq!(a.fleet.relay(), None);
}

#[test]
fn the_answering_machine_is_listed_first() {
    let mut w = world();
    let others: Vec<_> = (0..4).map(|_| SecretKey::generate().public()).collect();
    for (i, k) in others.iter().enumerate() {
        w.fleet
            .add_machine(&w.machine, *k, "other", RELAY, 2 + i as u64)
            .unwrap();
    }
    for me in others.iter().chain([&w.machine.public()]) {
        let machines = w.fleet.members().machines_from(me);
        assert_eq!(machines.len(), 5);
        assert_eq!(&machines[0].0, me);
    }
}

#[test]
fn a_machine_renames_itself_and_keeps_its_relay() {
    let mut w = world();
    let b = SecretKey::generate();
    w.fleet
        .add_machine(
            &w.machine,
            b.public(),
            "machine-b",
            "https://relay-b.example.com/",
            2,
        )
        .unwrap();
    assert_eq!(w.fleet.rename(&b, "  build box ", 3).unwrap(), "build box");
    assert_eq!(
        w.fleet.members().machines[&b.public()],
        ("build box".into(), "https://relay-b.example.com/".into())
    );
    w.fleet.rename(&w.machine, "machine-b", 3).unwrap();
    assert_eq!(
        w.fleet.members().machines[&w.machine.public()].0,
        "machine-b"
    );
}

#[test]
fn the_latest_rename_wins_even_within_one_second() {
    let mut w = world();
    for name in ["zulu", "alpha", "mike"] {
        w.fleet.rename(&w.machine, name, 5).unwrap();
    }
    assert_eq!(w.fleet.members().machines[&w.machine.public()].0, "mike");
}

#[test]
fn moving_the_relay_keeps_the_name_and_a_rename_keeps_the_relay() {
    let mut w = world();
    w.fleet.rename(&w.machine, "machine-b", 5).unwrap();
    w.fleet
        .move_relay(&w.machine, "https://relay-2.example.com/", 5)
        .unwrap();
    let me = w.machine.public();
    assert_eq!(
        w.fleet.members().machines[&me],
        ("machine-b".into(), "https://relay-2.example.com/".into())
    );
    w.fleet.rename(&w.machine, "Paris", 5).unwrap();
    assert_eq!(
        w.fleet.members().machines[&me].1,
        "https://relay-2.example.com/"
    );
}

#[test]
fn a_rename_reaches_every_log_it_merges_into() {
    let mut w = world();
    let b = SecretKey::generate();
    w.fleet
        .add_machine(&w.machine, b.public(), "b", RELAY, 2)
        .unwrap();
    let mut on_b = w.fleet.clone();
    on_b.rename(&b, "studio", 3).unwrap();
    w.fleet.merge(&on_b).unwrap();
    assert_eq!(w.fleet.members().machines[&b.public()].0, "studio");
    // The rename is an add the machine signed for itself, the op every
    // version of dine already reads: nothing new on the wire.
    let json = serde_json::to_string(&on_b).unwrap();
    assert!(!json.contains("rename"), "{json}");
}

#[test]
fn names_are_short_plain_and_unique_in_the_fleet() {
    let mut w = world();
    let b = SecretKey::generate();
    w.fleet
        .add_machine(&w.machine, b.public(), "studio", RELAY, 2)
        .unwrap();
    let long = "x".repeat(33);
    for bad in [
        "",
        "   ",
        &long,
        "a/b",
        "tab\there",
        "emoji \u{1F600}",
        "<b>",
    ] {
        assert!(
            matches!(
                w.fleet.rename(&w.machine, bad, 3),
                Err(FleetError::BadName(_))
            ),
            "{bad:?}"
        );
    }
    assert!(matches!(
        w.fleet.rename(&w.machine, "Studio", 3),
        Err(FleetError::NameTaken(_))
    ));
    assert_eq!(
        w.fleet.members().machines[&w.machine.public()].0,
        "machine-a"
    );
    for good in ["Lab", "mac-mini_2", "eu.west 1", "Zürich"] {
        assert_eq!(w.fleet.rename(&w.machine, good, 3).unwrap(), good);
    }
    assert!(matches!(
        w.fleet.rename(&SecretKey::generate(), "x", 3),
        Err(FleetError::NotMember)
    ));
}

const OWN_RELAY: &str = "https://relay.example.com";

#[test]
fn a_fleet_relay_set_on_one_machine_reaches_every_log_it_merges_into() {
    let mut w = world();
    let b = SecretKey::generate();
    w.fleet
        .add_machine(&w.machine, b.public(), "machine-b", RELAY, 2)
        .unwrap();
    let mut on_b = w.fleet.clone();
    assert_eq!(w.fleet.relay(), None, "no fleet relay until one is set");

    w.fleet.set_relay(&w.machine, Some(OWN_RELAY), 3).unwrap();
    assert_eq!(w.fleet.relay().as_deref(), Some(OWN_RELAY));

    on_b.merge(&w.fleet).unwrap();
    assert_eq!(on_b.relay().as_deref(), Some(OWN_RELAY));
    let reloaded = Fleet::from_json(&serde_json::to_string(&on_b).unwrap()).unwrap();
    assert_eq!(reloaded.relay().as_deref(), Some(OWN_RELAY), "kept on disk");
}

#[test]
fn the_latest_fleet_relay_wins_and_a_reset_clears_it() {
    let mut w = world();
    w.fleet.set_relay(&w.machine, Some(OWN_RELAY), 5).unwrap();
    // Set again within the same second: still the newer one.
    w.fleet
        .set_relay(&w.machine, Some("https://relay2.example.com"), 5)
        .unwrap();
    assert_eq!(
        w.fleet.relay().as_deref(),
        Some("https://relay2.example.com")
    );
    w.fleet.set_relay(&w.machine, None, 1).unwrap();
    assert_eq!(w.fleet.relay(), None);
}

#[test]
fn only_a_machine_of_the_fleet_sets_its_relay() {
    let mut w = world();
    let phone = SecretKey::generate();
    w.fleet
        .add_client(&w.machine, phone.public(), "phone", 2)
        .unwrap();
    for key in [phone, SecretKey::generate()] {
        assert!(matches!(
            w.fleet.set_relay(&key, Some(OWN_RELAY), 3),
            Err(FleetError::NotMember)
        ));
    }
    assert_eq!(w.fleet.relay(), None);
}

#[test]
fn only_the_control_plane_sets_the_fleet_relay() {
    let mut w = world();
    let b = SecretKey::generate();
    w.fleet
        .add_machine(&w.machine, b.public(), "machine-b", RELAY, 2)
        .unwrap();
    w.fleet.set_relay(&w.machine, Some(OWN_RELAY), 3).unwrap();
    assert!(matches!(
        w.fleet
            .set_relay(&b, Some("https://elsewhere.example.com"), 4),
        Err(FleetError::NotControlPlane)
    ));
    assert_eq!(w.fleet.relay().as_deref(), Some(OWN_RELAY));
}

#[test]
fn a_forged_fleet_relay_is_dropped_on_load() {
    let mut w = world();
    let own = "https://own-relay.example.com";
    w.fleet.set_relay(&w.machine, Some(own), 3).unwrap();
    let json = serde_json::to_string(&w.fleet)
        .unwrap()
        .replace(own, "https://evil.example.com");
    let loaded = Fleet::from_json(&json).unwrap();
    assert_eq!(loaded.relay(), None, "the signature no longer matches");
}

#[test]
fn a_log_without_a_fleet_relay_is_written_as_before() {
    let w = world();
    let json = serde_json::to_string(&w.fleet).unwrap();
    assert!(!json.contains("relays"), "{json}");
    assert!(Fleet::from_json(&json).unwrap().relay().is_none());
}

#[test]
fn members_are_the_current_machines_and_devices_only() {
    let mut w = world();
    let phone = SecretKey::generate().public();
    w.fleet.add_client(&w.machine, phone, "phone", 2).unwrap();
    assert!(w.fleet.is_member(&w.machine.public()));
    assert!(w.fleet.is_member(&phone));
    assert!(!w.fleet.is_member(&SecretKey::generate().public()));
    w.fleet.revoke(&w.machine, phone, 3).unwrap();
    assert!(!w.fleet.is_member(&phone));
}

#[test]
fn the_first_machine_is_the_control_plane_until_it_hands_it_over() {
    let mut w = world();
    assert_eq!(w.fleet.control_plane(), Some(w.machine.public()));
    let b = SecretKey::generate();
    w.fleet
        .add_machine(&w.machine, b.public(), "machine-b", RELAY, 2)
        .unwrap();
    assert_eq!(w.fleet.control_plane(), Some(w.machine.public()));
    let phone = SecretKey::generate().public();
    w.fleet.add_client(&w.machine, phone, "phone", 3).unwrap();

    w.fleet.hand_over(&w.machine, b.public(), 3).unwrap();
    assert_eq!(w.fleet.control_plane(), Some(b.public()));
    // What the old control plane signed before goes on counting.
    assert!(w.fleet.is_client(&phone));

    // Every member reads the same answer from a merged log, in any order.
    let mut other = Fleet::from_json(&serde_json::to_string(&w.fleet).unwrap()).unwrap();
    other.merge(&w.fleet).unwrap();
    assert_eq!(other.control_plane(), Some(b.public()));

    // The former control plane is a worker: it signs nothing that counts.
    let tablet = SecretKey::generate().public();
    assert!(matches!(
        w.fleet.add_client(&w.machine, tablet, "tablet", 4),
        Err(FleetError::NotControlPlane)
    ));
    w.fleet.append_unchecked(
        &w.machine,
        Op {
            kind: OpKind::AddClient,
            subject: tablet,
            name: "tablet".into(),
            at: 4,
        },
    );
    assert!(!w.fleet.is_client(&tablet));
    // Only the new one hands it back.
    assert!(matches!(
        w.fleet.hand_over(&w.machine, w.machine.public(), 5),
        Err(FleetError::NotControlPlane)
    ));
    w.fleet.hand_over(&b, w.machine.public(), 5).unwrap();
    assert_eq!(w.fleet.control_plane(), Some(w.machine.public()));
    assert!(w.fleet.is_client(&phone));
    assert!(!w.fleet.is_client(&tablet));
}

/// AUTH-2: a worker's claim, at any time it chooses, moves nothing.
#[test]
fn a_worker_cannot_claim_the_control_plane() {
    let mut w = world();
    let b = SecretKey::generate();
    w.fleet
        .add_machine(&w.machine, b.public(), "machine-b", RELAY, 2)
        .unwrap();
    assert!(matches!(
        w.fleet.hand_over(&b, b.public(), u64::MAX - 1),
        Err(FleetError::NotControlPlane)
    ));
    // Forged: a handover it signs itself, the old kind of claim, or one
    // numbered past any to come.
    for seq in [1, 2, 1000] {
        w.fleet.handover_unchecked(
            &b,
            Handover {
                seq,
                subject: b.public(),
                sealed: vec![],
                excluded: vec![],
                at: u64::MAX - 1,
            },
        );
    }
    w.fleet.claim_as_before(&b, u64::MAX - 1);
    assert_eq!(w.fleet.control_plane(), Some(w.machine.public()));
    let outsider = SecretKey::generate();
    assert!(matches!(
        w.fleet.hand_over(&outsider, outsider.public(), 5),
        Err(FleetError::NotMember)
    ));
    assert_eq!(w.fleet.control_plane(), Some(w.machine.public()));
}

/// A former control plane that signs another handover for a number it
/// already handed over (its key stolen, say) changes nothing on a machine
/// that accepted the first: each keeps the handover it accepted.
#[test]
fn a_former_control_plane_cannot_rewrite_a_handover_it_made() {
    let mut w = world();
    let b = SecretKey::generate();
    let rogue = SecretKey::generate();
    w.fleet
        .add_machine(&w.machine, b.public(), "machine-b", RELAY, 2)
        .unwrap();
    // A machine of its own, which any machine may add.
    w.fleet
        .add_machine(&w.machine, rogue.public(), "rogue", RELAY, 2)
        .unwrap();
    w.fleet.hand_over(&w.machine, b.public(), 3).unwrap();
    assert_eq!(w.fleet.control_plane(), Some(b.public()));
    let on_b_pins = w.fleet.pins();
    let mut on_b = w.fleet.clone();
    on_b.set_pins(on_b_pins);
    // Later, with the first machine's key: every number it ever signed,
    // to whichever machine wins the tie, and with a device of its own.
    let mallory = SecretKey::generate().public();
    let mut forged = w.fleet.clone();
    forged.append_unchecked(
        &w.machine,
        Op {
            kind: OpKind::AddClient,
            subject: mallory,
            name: "mallory".into(),
            at: 9,
        },
    );
    let mut ids: Vec<String> = forged.pins().into_values().collect();
    ids.clear();
    for seq in [1, 2] {
        for subject in [rogue.public(), w.machine.public()] {
            forged.handover_unchecked(
                &w.machine,
                Handover {
                    seq,
                    subject,
                    sealed: ids.clone(),
                    excluded: vec![],
                    at: 9,
                },
            );
        }
    }
    on_b.merge(&forged).unwrap();
    assert_eq!(
        on_b.control_plane(),
        Some(b.public()),
        "the past was rewritten"
    );
    assert!(!on_b.is_client(&mallory));
    assert!(
        !on_b.equivocations().is_empty(),
        "the second signature is seen"
    );
}

/// A log from before handovers keeps its devices, gateways and control
/// plane when the first machine writes the first handover; what the old
/// rules let any machine do stops counting from then.
#[test]
fn the_first_handover_keeps_what_the_old_rules_accepted() {
    let a = SecretKey::generate();
    let b = SecretKey::generate();
    let mut old = Fleet::genesis(&a, "machine-a", RELAY, 1);
    old.add_machine(&a, b.public(), "machine-b", RELAY, 2)
        .unwrap();
    assert!(!old.is_ruled());
    let laptop = SecretKey::generate().public();
    let gateway = SecretKey::generate().public();
    let add = |name: &str, subject| Op {
        kind: OpKind::AddClient,
        subject,
        name: name.into(),
        at: 3,
    };
    old.append_unchecked(&b, add("laptop", laptop));
    old.append_unchecked(&b, add("machine-b LAN gateway", gateway));
    old.claim_as_before(&b, 4);
    assert_eq!(old.control_plane(), Some(b.public()));
    assert!(old.is_client(&laptop));

    let mut new = old.clone();
    assert!(
        !new.migrate(&b, false, 5).unwrap_or(false),
        "only the first machine migrates"
    );
    assert!(new.migrate(&a, false, 5).unwrap());
    assert!(new.is_ruled());
    assert_eq!(new.control_plane(), Some(b.public()));
    // What the control plane let in stays; no name makes a gateway.
    assert!(new.is_client(&laptop) && new.is_client(&gateway));
    assert!(!new.is_gateway(&gateway) && !new.is_gateway(&laptop));
    assert!(!new.migrate(&a, false, 6).unwrap(), "once");

    // From then on the old rules' claim and adds count for nothing.
    let mallory = SecretKey::generate().public();
    new.append_unchecked(&a, add("mallory", mallory));
    new.claim_as_before(&a, u64::MAX);
    assert!(!new.is_client(&mallory));
    assert_eq!(new.control_plane(), Some(b.public()));
}

/// The first handover trusts no other machine's word from the old rules:
/// a device another machine let in must be let in again, and the first
/// machine running as the control plane keeps the role, whatever claim
/// a worker dated ahead.
#[test]
fn the_first_handover_seals_only_what_the_control_plane_signed() {
    let a = SecretKey::generate();
    let w = SecretKey::generate();
    let mut old = Fleet::genesis(&a, "machine-a", RELAY, 1);
    old.add_machine(&a, w.public(), "worker", RELAY, 2).unwrap();
    let phone = SecretKey::generate().public();
    old.add_client(&a, phone, "phone", 3).unwrap();
    let mallory = SecretKey::generate().public();
    old.append_unchecked(
        &w,
        Op {
            kind: OpKind::AddClient,
            subject: mallory,
            name: "mallory".into(),
            at: 3,
        },
    );
    old.claim_as_before(&w, u64::MAX - 1);
    assert_eq!(old.control_plane(), Some(w.public()), "the old rules");
    let mut new = old.clone();
    assert!(new.migrate(&a, true, 5).unwrap());
    assert_eq!(new.control_plane(), Some(a.public()));
    assert!(new.is_client(&phone));
    assert!(
        !new.is_client(&mallory),
        "a worker's device survived the migration"
    );
}

/// An older dine saving the log drops the handovers it does not know,
/// while the pins file stays. Started again, the first machine signed a
/// new first handover, but its pin named the lost one, so it followed
/// neither: every device was taken for a sign-in gateway, with a LAN-open
/// app's rights and none of the owner person's credentials. Only the
/// first machine's key signs a first handover, so its own pin on one the
/// log no longer holds guards nothing: it follows the rules again.
#[test]
fn the_first_machine_follows_the_rules_again_after_an_older_dine_dropped_its_handover() {
    let a = SecretKey::generate();
    let phone = SecretKey::generate().public();
    let mut fleet = Fleet::genesis(&a, "machine-a", RELAY, 1);
    fleet.add_client(&a, phone, "phone", 2).unwrap();
    // As dined starts: the pins it kept, then the first handover.
    let start = |json: &str, pins: dine::fleet::Pins, at: u64| {
        let mut f = Fleet::from_json(json).unwrap();
        f.set_pins(pins);
        f.migrate(&a, true, at).unwrap();
        f
    };
    let first = start(
        &serde_json::to_string(&fleet).unwrap(),
        Default::default(),
        3,
    );
    assert!(first.is_ruled() && !first.is_gateway(&phone));
    let pinned = first.pins();
    let dropped = |f: &Fleet| {
        let mut v = serde_json::to_value(f).unwrap();
        v.as_object_mut().unwrap().remove("handovers");
        v.to_string()
    };

    // The older dine saved the log; this one starts on it, and again on
    // what it saved, with the pin on the lost handover each time.
    let again = start(&dropped(&first), pinned.clone(), 4);
    assert!(again.is_ruled(), "the lost handover's pin blocks the rules");
    assert!(again.is_client(&phone) && !again.is_gateway(&phone));
    let pins = again.pins();
    let third = start(&serde_json::to_string(&again).unwrap(), pins, 5);
    assert!(third.is_ruled() && !third.is_gateway(&phone));
    assert_eq!(third.handovers(), 1);

    // A log saved by a dine that signed a second first handover before
    // this fix, the pin still on the lost one, is followed again too.
    let mut stuck = Fleet::from_json(&dropped(&first)).unwrap();
    stuck.migrate(&a, true, 4).unwrap();
    let healed = start(&serde_json::to_string(&stuck).unwrap(), pinned, 6);
    assert!(healed.is_ruled() && !healed.is_gateway(&phone));
}
