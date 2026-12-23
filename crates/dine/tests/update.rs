//! Self-update (docs/deploy.md): signed builds, the atomic swap and its
//! rollback, one machine at a time across the fleet, and a real dined
//! installing a build from a stand-in GitHub and putting back a broken one.

use crate::common;
use dine::update::{apply, coord, pace, sign};
use dine_proto::update::{Build, Claim, UpdateEvent, UpdateRecord};
use std::path::{Path, PathBuf};
use std::process::Command;

fn scratch(name: &str) -> common::TempDir {
    common::TempDir::new(&format!("dine-update-{name}"))
}

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// A P-256 key pair made with openssl, as the owner makes the release key:
/// (private PEM, public PEM).
fn keypair(dir: &Path) -> (String, String) {
    let key = dir.join("key.pem");
    let ok = Command::new("openssl")
        .args([
            "genpkey",
            "-algorithm",
            "EC",
            "-pkeyopt",
            "ec_paramgen_curve:P-256",
            "-out",
        ])
        .arg(&key)
        .status()
        .unwrap()
        .success();
    assert!(ok);
    let public = Command::new("openssl")
        .args(["pkey", "-pubout", "-in"])
        .arg(&key)
        .output()
        .unwrap();
    assert!(public.status.success());
    (
        std::fs::read_to_string(&key).unwrap(),
        String::from_utf8(public.stdout).unwrap(),
    )
}

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

/// What CI publishes: scripts/release-manifest.sh signs a manifest of the
/// two tarballs with `key`.
fn release_json(
    key: &str,
    channel: &str,
    commit: &str,
    serial: u64,
    dine: &Path,
    web: &Path,
) -> Vec<u8> {
    let out = Command::new(repo().join("scripts/release-manifest.sh"))
        .args([channel, commit, &serial.to_string(), "0.1.3"])
        .arg(dine)
        .arg(web)
        .env("DINE_RELEASE_SIGNING_KEY", key)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

fn two_files(dir: &Path) -> (PathBuf, PathBuf) {
    let (a, b) = (dir.join("dine-a.tar.gz"), dir.join("dine-web-a.tar.gz"));
    std::fs::write(&a, b"binaries").unwrap();
    std::fs::write(&b, b"web app").unwrap();
    (a, b)
}

#[test]
fn a_build_signed_by_the_release_script_verifies_with_its_public_key() {
    let dir = scratch("sign");
    let (private, public) = keypair(&dir);
    let (a, b) = two_files(&dir);
    let json = release_json(&private, "edge", COMMIT, 42, &a, &b);
    let keys = sign::Keys::parse(&public).unwrap();
    let m = sign::verify(&json, &keys).unwrap();
    assert_eq!(
        (m.commit.as_str(), m.serial, m.channel.as_str()),
        (COMMIT, 42, "edge")
    );
    assert_eq!(m.dine.name, "dine-a.tar.gz");
    m.dine.check(b"binaries").unwrap();
    m.web.check(b"web app").unwrap();
}

#[test]
fn a_changed_manifest_or_another_key_is_refused() {
    let dir = scratch("tamper");
    let (private, public) = keypair(&dir);
    let (_, other) = keypair(&scratch("other"));
    let (a, b) = two_files(&dir);
    let json = String::from_utf8(release_json(&private, "edge", COMMIT, 42, &a, &b)).unwrap();
    let keys = sign::Keys::parse(&public).unwrap();
    let raised = json.replace(r#"\"serial\":42"#, r#"\"serial\":43"#);
    assert_ne!(raised, json);
    let e = sign::verify(raised.as_bytes(), &keys).unwrap_err();
    assert!(e.contains("signature"), "{e}");
    let e = sign::verify(json.as_bytes(), &sign::Keys::parse(&other).unwrap()).unwrap_err();
    assert!(e.contains("signature"), "{e}");
    // Either key of a rotation verifies.
    let both = sign::Keys::parse(&format!("{other}{public}")).unwrap();
    sign::verify(json.as_bytes(), &both).unwrap();
}

#[test]
fn a_file_that_does_not_match_the_signed_checksum_is_refused() {
    let dir = scratch("sum");
    let (private, public) = keypair(&dir);
    let (a, b) = two_files(&dir);
    let json = release_json(&private, "edge", COMMIT, 1, &a, &b);
    let m = sign::verify(&json, &sign::Keys::parse(&public).unwrap()).unwrap();
    let e = m.dine.check(b"binaries, changed").unwrap_err();
    assert!(e.contains("checksum"), "{e}");
}

/// A malformed release-key.pem would make every check panic.
#[test]
fn the_built_in_release_keys_parse() {
    let _ = sign::Keys::built_in();
}

// One machine at a time.

fn build(commit: &str, serial: u64) -> Build {
    Build {
        commit: commit.into(),
        serial,
        version: "0.1.3".into(),
    }
}

/// Self-update installs only a build with a later serial than the running
/// one. A running build with no serial (one built from source without it)
/// cannot be ordered against a release, so it is never replaced on its own:
/// "the newest release" may be older code than it.
#[test]
fn self_update_takes_only_a_later_serial() {
    use dine::update::is_later;
    assert!(is_later(&build("b", 13), &build("a", 12)));
    assert!(!is_later(&build("b", 12), &build("a", 12)));
    assert!(!is_later(&build("b", 11), &build("a", 12)));
    assert!(!is_later(&build("a", 13), &build("a", 12)));
    assert!(!is_later(&build("b", 13), &build("a", 0)));
}

/// When the channel has nothing later, a machine says it is up to date,
/// unless a machine of the fleet (itself included) runs a later build than
/// the newest the channel holds: then the channel stopped getting builds,
/// and the machine says so instead of calling a stale build the newest.
#[test]
fn a_channel_behind_a_machine_of_the_fleet_is_called_stalled_not_newest() {
    use dine::update::not_later_note;
    let mut alpha = claiming("m-1", 1);
    alpha.name = "alpha".into();
    alpha.claim = None;
    alpha.running = build(&"a".repeat(40), 403);
    let mut beta = alpha.clone();
    beta.name = "beta".into();
    beta.running = build(&"c".repeat(40), 329);
    let newest = build(&"c".repeat(40), 329);

    let s = not_later_note(&beta.running, &newest, "edge", std::slice::from_ref(&beta));
    assert_eq!(s, "up to date: cccccccccc is the newest edge build");

    let s = not_later_note(
        &beta.running,
        &newest,
        "edge",
        &[beta.clone(), alpha.clone()],
    );
    assert!(!s.contains("newest edge build"), "{s}");
    for word in [
        "alpha",
        "aaaaaaaaaa",
        "403",
        "cccccccccc",
        "329",
        "not published",
    ] {
        assert!(s.contains(word), "{word}: {s}");
    }
    // A record does not say its machine's channel, and stable is meant to
    // lag edge: on stable a later build elsewhere says nothing.
    let s = not_later_note(
        &beta.running,
        &newest,
        "stable",
        &[beta.clone(), alpha.clone()],
    );
    assert_eq!(s, "up to date: cccccccccc is the newest stable build");
    // The machine that is ahead says it of itself.
    let s = not_later_note(&alpha.running, &newest, "edge", &[beta, alpha.clone()]);
    assert!(s.contains("alpha") && s.contains("not published"), "{s}");
}

fn claiming(machine: &str, since: u64) -> UpdateRecord {
    UpdateRecord {
        machine: machine.into(),
        name: machine.into(),
        at: since,
        claim: Some(Claim {
            build: build(COMMIT, 2),
            since,
            until: since + 900,
        }),
        last: None,
        bad: Vec::new(),
        running: build("old", 1),
    }
}

#[test]
fn a_machine_waits_while_another_one_updates() {
    let now = 1000;
    let others = [claiming("b", now - 10)];
    match coord::blocker("a", &others, now) {
        Some(coord::Wait::Updating { machine, .. }) => assert_eq!(machine, "b"),
        other => panic!("{other:?}"),
    }
    // A claim that ran out (its machine died mid-update) holds no one.
    assert_eq!(coord::blocker("a", &others, now + 1000), None);
    // Its own claim does not block a machine.
    assert_eq!(coord::blocker("b", &others, now), None);
}

#[test]
fn a_machine_waits_a_little_after_another_one_updated() {
    let now = 1000;
    let mut b = claiming("b", 0);
    b.claim = None;
    b.last = Some(UpdateEvent {
        at: now - 5,
        build: build(COMMIT, 2),
        ok: true,
        detail: "installed".into(),
    });
    assert!(matches!(
        coord::blocker("a", std::slice::from_ref(&b), now),
        Some(coord::Wait::Settling { .. })
    ));
    assert_eq!(coord::blocker("a", &[b], now + coord::SETTLE), None);
}

/// Pushes to main every few minutes must not restart dined every few
/// minutes: a machine installs at most one build per `min_gap_secs`.
#[test]
fn a_machine_installs_at_most_one_build_per_gap() {
    let s = dine_proto::update::UpdateSettings::default();
    assert_eq!(s.min_gap_secs, 120, "two minutes by default");
    assert_eq!(
        s.interval_secs, 120,
        "a new build is seen within two minutes"
    );
    let last = 10_000;
    assert_eq!(
        pace::hold(&s, Some(last), last + 60, None, last + 60),
        Some(pace::Hold::Gap { until: last + 120 })
    );
    assert_eq!(
        pace::hold(&s, Some(last), last + 120, None, last + 120),
        None
    );
    assert_eq!(
        pace::hold(&s, None, 5, None, 5),
        None,
        "never updated: no gap"
    );
}

/// Someone typing into a terminal is not cut off by a restart: the update
/// waits for a minute without input, but never longer than `max_wait_secs`.
#[test]
fn an_update_waits_for_typing_to_pause_but_not_forever() {
    let s = dine_proto::update::UpdateSettings::default();
    assert_eq!(s.max_wait_secs, 120, "two minutes by default");
    let ready = 50_000;
    let typed = |at| pace::hold(&s, None, ready, Some(at), ready + 100);
    assert_eq!(
        typed(ready + 90),
        Some(pace::Hold::Typing { until: ready + 120 })
    );
    assert_eq!(
        typed(ready + 100 - pace::QUIET_INPUT),
        None,
        "a minute without input"
    );
    assert_eq!(
        pace::hold(&s, None, ready, Some(ready + 119), ready + 120),
        None,
        "it waited the longest it may"
    );
}

/// A machine's update record is taken only from that machine itself: one
/// fleet machine cannot speak for another (and stop its updates for good).
#[test]
fn forged_record_for_another_machine_is_ignored() {
    let now = 1000;
    let mut forged = claiming("x", now);
    forged.at = u64::MAX;
    forged.claim.as_mut().unwrap().until = u64::MAX;
    let own = claiming("y", now);
    let mut known = std::collections::BTreeMap::new();
    coord::merge(&mut known, "me", "y", vec![forged, own.clone()], now);
    assert_eq!(known.keys().collect::<Vec<_>>(), ["y"], "{known:?}");
    // Nor can a machine's own record be dated ahead, to outrank its next.
    let mut ahead = claiming("y", now);
    ahead.at = now + 3600;
    coord::merge(&mut known, "me", "y", vec![ahead], now);
    assert_eq!(known["y"], own);
}

/// However long a machine says its update takes, its claim holds the others
/// back for one lease at most, and a claim or update dated in the future
/// holds no one.
#[test]
fn claim_longer_than_lease_expires_at_lease() {
    let now = 10_000;
    let mut b = claiming("b", now);
    b.claim.as_mut().unwrap().until = u64::MAX;
    assert!(coord::blocker("a", std::slice::from_ref(&b), now + coord::LEASE - 1).is_some());
    assert_eq!(
        coord::blocker("a", std::slice::from_ref(&b), now + coord::LEASE),
        None
    );
    assert_eq!(
        coord::first_claim(std::slice::from_ref(&b), now + coord::LEASE),
        None
    );
    assert_eq!(
        coord::blocker("a", std::slice::from_ref(&b), now + 100 * 365 * 86_400),
        None
    );

    let mut future = claiming("b", now);
    future.claim.as_mut().unwrap().since = u64::MAX - 10;
    future.claim.as_mut().unwrap().until = u64::MAX;
    assert_eq!(
        coord::blocker("a", std::slice::from_ref(&future), now),
        None
    );
    let mut settled = claiming("b", 0);
    settled.claim = None;
    settled.last = Some(UpdateEvent {
        at: u64::MAX,
        build: build(COMMIT, 2),
        ok: true,
        detail: "installed".into(),
    });
    assert_eq!(coord::blocker("a", &[settled], now), None);
}

#[test]
fn of_two_machines_that_claimed_at_once_only_the_first_goes_ahead() {
    let records = [claiming("b", 500), claiming("a", 501)];
    assert_eq!(coord::first_claim(&records, 600), Some("b"));
    // The same second: the lower id goes first, the same on every machine.
    let records = [claiming("b", 500), claiming("a", 500)];
    assert_eq!(coord::first_claim(&records, 600), Some("a"));
    assert_eq!(coord::first_claim(&records, 5000), None);
}

#[test]
fn a_build_that_failed_on_any_machine_is_installed_on_none() {
    let mut b = claiming("b", 0);
    b.claim = None;
    b.bad = vec![COMMIT.into()];
    assert!(coord::bad_anywhere(std::slice::from_ref(&b), COMMIT));
    assert!(!coord::bad_anywhere(&[b], "another"));
}

#[test]
fn the_newest_record_of_each_machine_is_kept() {
    let mut known = std::collections::BTreeMap::new();
    coord::merge(&mut known, "me", "b", vec![claiming("b", 10)], 100);
    coord::merge(
        &mut known,
        "me",
        "b",
        vec![claiming("b", 5), claiming("me", 99)],
        100,
    );
    assert_eq!(
        known.len(),
        1,
        "a machine's own record comes from itself only"
    );
    assert_eq!(known["b"].at, 10);
}

// The swap and its rollback.

fn two_releases(dir: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let (old, new) = (dir.join("lib/dine-old"), dir.join("lib/dine-new"));
    for d in [&old, &new] {
        std::fs::create_dir_all(d).unwrap();
        std::fs::write(d.join("dine"), b"").unwrap();
    }
    let link = dir.join("bin/dine");
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(old.join("dine"), &link).unwrap();
    (link, old, new)
}

#[test]
fn a_healthy_new_build_stays() {
    let dir = scratch("swap");
    let (link, _, new) = two_releases(&dir);
    let mut restarts = 0;
    let out = apply::apply(
        &link,
        &new.join("dine"),
        &dir.join("data"),
        &mut || {
            restarts += 1;
            Ok(())
        },
        &mut || Ok(()),
    );
    assert!(out.ok, "{}", out.detail);
    assert_eq!(restarts, 1);
    assert_eq!(std::fs::read_link(&link).unwrap(), new.join("dine"));
    let names: Vec<_> = std::fs::read_dir(link.parent().unwrap())
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert_eq!(names, ["dine"], "nothing left beside the link");
}

#[test]
fn a_build_that_fails_its_health_check_is_put_back() {
    let dir = scratch("rollback");
    let (link, old, new) = two_releases(&dir);
    let mut seen = Vec::new();
    let mut restarts = 0;
    let out = apply::apply(
        &link,
        &new.join("dine"),
        &dir.join("data"),
        &mut || {
            restarts += 1;
            Ok(())
        },
        &mut || {
            let now = std::fs::read_link(&link).unwrap();
            seen.push(now.clone());
            if now == new.join("dine") {
                Err("dined did not answer".into())
            } else {
                Ok(())
            }
        },
    );
    assert!(!out.ok);
    assert!(
        out.detail.contains("dined did not answer"),
        "{}",
        out.detail
    );
    assert!(out.detail.contains("put back"), "{}", out.detail);
    assert_eq!(restarts, 2, "restarted on the new build, then on the old");
    assert_eq!(std::fs::read_link(&link).unwrap(), old.join("dine"));
    assert_eq!(seen, [new.join("dine"), old.join("dine")]);
}

/// A dine binary that says it reads state up to `version`, as
/// `dine build-info` does.
fn reads_state(bin: &Path, version: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(
        bin,
        format!("#!/bin/sh\necho '{{\"state_version\":{version}}}'\n"),
    )
    .unwrap();
    std::fs::set_permissions(bin, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// The new build moved the state on before its health check failed. The
/// previous build cannot read it (it is from before state versions), so
/// it is not put back to act on it: the new build stays and runs, and the
/// outcome says why (docs/design/grants.md).
#[test]
fn a_previous_build_that_cannot_read_the_state_is_not_put_back() {
    let dir = scratch("no-downgrade");
    let (link, old, new) = two_releases(&dir);
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    dine::state_version::record(&data).unwrap();
    let mut restarts = 0;
    let out = apply::apply(
        &link,
        &new.join("dine"),
        &data,
        &mut || {
            restarts += 1;
            Ok(())
        },
        &mut || Err("dined did not answer".into()),
    );
    assert!(!out.ok);
    assert!(
        out.detail.contains("did not put back") && out.detail.contains("stays installed"),
        "{}",
        out.detail
    );
    assert_eq!(std::fs::read_link(&link).unwrap(), new.join("dine"));
    assert_eq!(restarts, 2, "the new build is started again");

    // One that reads it is put back as before.
    reads_state(&old.join("dine"), dine::state_version::CURRENT);
    apply::point(&link, &old.join("dine")).unwrap();
    let out = apply::apply(&link, &new.join("dine"), &data, &mut || Ok(()), &mut || {
        match std::fs::read_link(&link).unwrap() == new.join("dine") {
            true => Err("dined did not answer".into()),
            false => Ok(()),
        }
    });
    assert!(out.detail.contains("put back"), "{}", out.detail);
    assert_eq!(std::fs::read_link(&link).unwrap(), old.join("dine"));
}

/// What an installer (install.sh, the deploy receiver) may put over the
/// installed dine: never a build that cannot read the state here, even
/// forced; an older build only when forced, and then said.
#[test]
fn an_install_never_downgrades_silently_nor_onto_newer_state() {
    use dine::state_version::{BuildInfo, may_replace};
    let dir = scratch("install-check");
    let data = dir.join("data");
    dine::state_version::record_bound(&data).unwrap();
    let now = dine::state_version::CURRENT;
    let build = |version: &str, serial: u64, state_version: u32| BuildInfo {
        commit: format!("c{serial}"),
        serial,
        version: version.into(),
        state_version,
    };
    let installed = build("0.2.1", 12, now);
    let newer = build("0.2.1", 13, now);
    let older = build("0.2.1", 11, now);
    assert_eq!(
        may_replace(&newer, Some(&installed), &data, false),
        Ok(None)
    );
    assert_eq!(may_replace(&newer, None, &data, false), Ok(None));
    let e = may_replace(&older, Some(&installed), &data, false).unwrap_err();
    assert!(
        e.contains("downgrade") && e.contains("DINE_ALLOW_DOWNGRADE=1"),
        "{e}"
    );
    assert!(matches!(
        may_replace(&older, Some(&installed), &data, true),
        Ok(Some(n)) if n.contains("downgrade")
    ));
    // An earlier release, by version, from before serials.
    let e = may_replace(
        &build("0.1.9", 0, now),
        Some(&build("0.2.0", 0, 0)),
        &data,
        false,
    )
    .unwrap_err();
    assert!(e.contains("downgrade"), "{e}");
    // A build that reads only older state: refused, forced or not. Bound
    // data is such state for any build from before binding: it would
    // rewrite rows without their tags, and they would no longer open.
    let blind = build("0.2.2", 14, now - 1);
    for forced in [false, true] {
        let e = may_replace(&blind, Some(&installed), &data, forced).unwrap_err();
        assert!(e.contains("would act on state it does not know"), "{e}");
    }
    // Before binding (the window an update may still be undone in), a
    // build from before binding may run on it; binding never goes back.
    let unbound = dir.join("unbound");
    dine::state_version::record(&unbound).unwrap();
    let before_binding = build("0.2.1", 11, dine::state_version::MIGRATED);
    assert_eq!(
        may_replace(&before_binding, None, &unbound, false),
        Ok(None)
    );
    dine::state_version::record_bound(&unbound).unwrap();
    dine::state_version::record(&unbound).unwrap();
    assert!(may_replace(&before_binding, None, &unbound, true).is_err());
}

#[test]
fn staging_unpacks_both_binaries_into_their_own_directory() {
    let dir = scratch("stage");
    let src = dir.join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("dine"), b"#!/bin/sh\n").unwrap();
    std::fs::write(src.join("dine-guest"), b"guest").unwrap();
    let tarball = dir.join("in.tar.gz");
    assert!(
        Command::new("tar")
            .arg("-C")
            .arg(&src)
            .args(["-czf"])
            .arg(&tarball)
            .args(["dine", "dine-guest"])
            .status()
            .unwrap()
            .success()
    );
    let lib = dir.join("lib");
    let to = apply::stage(&lib, COMMIT, &tarball).unwrap();
    assert_eq!(to, lib.join(format!("dine-{COMMIT}")));
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(to.join("dine"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o755
    );
    assert_eq!(std::fs::read(to.join("dine-guest")).unwrap(), b"guest");
    // A tarball without dine-guest is no release.
    std::fs::remove_file(src.join("dine-guest")).unwrap();
    assert!(
        Command::new("tar")
            .arg("-C")
            .arg(&src)
            .args(["-czf"])
            .arg(&tarball)
            .arg("dine")
            .status()
            .unwrap()
            .success()
    );
    assert!(apply::stage(&lib, "abc", &tarball).is_err());
}

#[test]
fn staging_also_unpacks_dine_net_when_the_build_has_it() {
    let dir = scratch("stage-net");
    let src = dir.join("src");
    std::fs::create_dir_all(&src).unwrap();
    for f in ["dine", "dine-guest", "dine-net"] {
        std::fs::write(src.join(f), f.as_bytes()).unwrap();
    }
    let tarball = dir.join("in.tar.gz");
    assert!(
        Command::new("tar")
            .arg("-C")
            .arg(&src)
            .args(["-czf"])
            .arg(&tarball)
            .args(["dine", "dine-guest", "dine-net"])
            .status()
            .unwrap()
            .success()
    );
    let to = apply::stage(&dir.join("lib"), COMMIT, &tarball).unwrap();
    use std::os::unix::fs::PermissionsExt;
    let m = std::fs::metadata(to.join("dine-net")).unwrap();
    assert_eq!(m.permissions().mode() & 0o777, 0o755);
    assert_eq!(std::fs::read(to.join("dine-net")).unwrap(), b"dine-net");
}

#[test]
fn old_releases_are_pruned_but_never_the_running_or_previous_one() {
    let dir = scratch("prune");
    let lib = dir.join("lib");
    for (i, n) in ["a", "b", "c", "d", "e"].iter().enumerate() {
        let d = lib.join(format!("dine-{n}"));
        std::fs::create_dir_all(&d).unwrap();
        let t = std::time::SystemTime::UNIX_EPOCH
            + std::time::Duration::from_secs(1_000_000 + i as u64);
        std::fs::File::open(&d).unwrap().set_modified(t).unwrap();
    }
    std::fs::create_dir_all(lib.join("microsandbox-0.7.15")).unwrap();
    apply::prune(&lib, &[lib.join("dine-a"), lib.join("dine-e")], 3);
    let mut left: Vec<String> = std::fs::read_dir(&lib)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().into_string().unwrap())
        .collect();
    left.sort();
    assert_eq!(
        left,
        [
            "dine-a",
            "dine-c",
            "dine-d",
            "dine-e",
            "microsandbox-0.7.15"
        ]
    );
}

// A real dined against a stand-in GitHub.

mod github {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    /// Serves one release (`/repos/o/r/releases/tags/edge`) and its assets,
    /// as GitHub's API does, the release with an ETag that changes with
    /// each `set`, answering 304 to a request naming the current one.
    /// Asset names and contents, and the release's version.
    type Files = Arc<Mutex<(Vec<(String, Vec<u8>)>, u64)>>;

    pub struct Github {
        pub url: String,
        files: Files,
        /// Each request: its path and the status answered.
        asked: Arc<Mutex<Vec<String>>>,
    }

    impl Github {
        pub fn start() -> Github {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}", l.local_addr().unwrap());
            let files: Files = Arc::default();
            let asked: Arc<Mutex<Vec<String>>> = Arc::default();
            let (f, base, log) = (files.clone(), url.clone(), asked.clone());
            std::thread::spawn(move || {
                for s in l.incoming().flatten() {
                    let mut r = BufReader::new(s.try_clone().unwrap());
                    let mut line = String::new();
                    r.read_line(&mut line).unwrap();
                    let mut auth = false;
                    let mut etag = None;
                    loop {
                        let mut h = String::new();
                        r.read_line(&mut h).unwrap();
                        let lower = h.to_ascii_lowercase();
                        auth |= lower.starts_with("authorization: bearer test-token");
                        if let Some(e) = lower.strip_prefix("if-none-match: ") {
                            etag = Some(e.trim().to_owned());
                        }
                        if h.trim().is_empty() {
                            break;
                        }
                    }
                    let path = line.split(' ').nth(1).unwrap_or("").to_owned();
                    let (files, version) = f.lock().unwrap().clone();
                    let current = format!("\"r{version}\"");
                    let (status, body) = if !auth {
                        ("401 Unauthorized", b"{}".to_vec())
                    } else if path == "/repos/o/r/releases/tags/edge"
                        && etag.as_deref() == Some(current.as_str())
                    {
                        ("304 Not Modified", Vec::new())
                    } else if path == "/repos/o/r/releases/tags/edge" {
                        let assets: Vec<_> = files
                            .iter()
                            .enumerate()
                            .map(|(i, (n, _))| serde_json::json!({"name": n, "url": format!("{base}/assets/{i}")}))
                            .collect();
                        (
                            "200 OK",
                            serde_json::to_vec(&serde_json::json!({ "assets": assets })).unwrap(),
                        )
                    } else if let Some(i) = path
                        .strip_prefix("/assets/")
                        .and_then(|i| i.parse::<usize>().ok())
                    {
                        ("200 OK", files[i].1.clone())
                    } else {
                        ("404 Not Found", b"{}".to_vec())
                    };
                    log.lock().unwrap().push(format!("{path} {}", &status[..3]));
                    let mut s = s;
                    let _ = write!(
                        s,
                        "HTTP/1.1 {status}\r\nETag: {current}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = s.write_all(&body);
                }
            });
            Github { url, files, asked }
        }

        pub fn set(&self, files: Vec<(String, Vec<u8>)>) {
            let mut f = self.files.lock().unwrap();
            *f = (files, f.1 + 1);
        }

        pub fn asked(&self) -> Vec<String> {
            self.asked.lock().unwrap().clone()
        }
    }
}

/// A machine laid out as install.sh leaves it: ~/.local/bin/dine links to
/// ~/.local/lib/dine-<release>/dine, and dined runs from that link under a
/// stand-in systemd that restarts it the way `systemctl --user restart` does.
struct Machine {
    home: common::TempDir,
    env: Vec<(String, String)>,
}

impl Machine {
    fn new(api: &str) -> Machine {
        Machine::with(api, Vec::new(), |_| {})
    }

    /// With `extra` in the environment of dine, dined and update-apply,
    /// and `prepare` run on its home before dined starts.
    fn with(api: &str, extra: Vec<(String, String)>, prepare: impl FnOnce(&Path)) -> Machine {
        let home = scratch("machine");
        let lib = home.join(".local/lib/dine-first");
        std::fs::create_dir_all(&lib).unwrap();
        std::fs::copy(common::BIN, lib.join("dine")).unwrap();
        std::fs::write(lib.join("dine-guest"), b"").unwrap();
        std::fs::create_dir_all(home.join(".local/bin")).unwrap();
        std::os::unix::fs::symlink(lib.join("dine"), home.join(".local/bin/dine")).unwrap();
        common::fake::offline_fleet(&home);
        prepare(&home);
        let data = home.join("data");
        let settings = serde_json::json!({
            "enabled": true, "channel": "edge", "interval_secs": 3600,
            "repo": "o/r", "cred": "gh-releases", "api": api,
        });
        std::fs::write(data.join("update.json"), settings.to_string()).unwrap();
        // It runs a release, recorded with its serial, so self-update can
        // tell a newer one (a build with none is never replaced).
        let first = serde_json::json!({
            "installed": {"commit": "first", "serial": 1, "version": "0.2.1"},
        });
        std::fs::write(data.join(dine::update::STATE_FILE), first.to_string()).unwrap();
        let tests = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
        let env = [
            ("HOME", home.display().to_string()),
            ("DINE_HOME", home.display().to_string()),
            (
                "DINE_SYSTEMCTL",
                tests.join("fake-systemctl.sh").display().to_string(),
            ),
            (
                "DINE_SYSTEMD_RUN",
                tests.join("fake-systemd-run.sh").display().to_string(),
            ),
            ("DINE_SANDBOX_UNITS", "inline".into()),
            // Sandboxes on the stand-in msb, keeping its VMs in `msb`,
            // never the host's own backend: the health check makes one.
            ("DINE_BACKEND", "msb".into()),
            ("DINE_MSB", tests.join("fake-msb.sh").display().to_string()),
            (
                "DINE_GUEST",
                tests.join("fake-msb.sh").display().to_string(),
            ),
            ("FAKE_MSB", home.join("msb").display().to_string()),
            ("MSB_HOME", home.join("msb").display().to_string()),
        ]
        .map(|(k, v)| (k.to_owned(), v))
        .to_vec();
        std::fs::create_dir_all(home.join("msb")).unwrap();
        let env = [env, extra].concat();
        let m = Machine { home, env };
        m.systemctl("restart");
        m.cli_with(
            &[
                "cred",
                "add",
                "gh-releases",
                "--env",
                "GH_TOKEN",
                "--host",
                "api.github.com",
            ],
            "test-token\n",
        );
        m
    }

    fn systemctl(&self, verb: &str) {
        let ok = Command::new(&self.env[2].1)
            .args(["--user", verb, "dined.service"])
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            .status()
            .unwrap()
            .success();
        assert!(ok);
    }

    fn cli(&self, args: &[&str]) -> String {
        self.cli_with(args, "")
    }

    fn cli_with(&self, args: &[&str], input: &str) -> String {
        use std::io::Write;
        // While an update restarts dined, there may be none to answer.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(150);
        loop {
            let mut child = Command::new(common::BIN)
                .args(args)
                .envs(self.env.iter().map(|(k, v)| (k, v)))
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(input.as_bytes())
                .unwrap();
            let out = child.wait_with_output().unwrap();
            let text = String::from_utf8_lossy(&out.stdout).into_owned()
                + &String::from_utf8_lossy(&out.stderr);
            if out.status.success() {
                return text;
            }
            assert!(
                (text.contains("cannot reach dined")
                    || text.contains("dined closed the connection"))
                    && std::time::Instant::now() < deadline,
                "dine {args:?}: {text}\n{}",
                self.log()
            );
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.home.join("dined.log")).unwrap_or_default()
    }

    fn link(&self) -> PathBuf {
        std::fs::read_link(self.home.join(".local/bin/dine")).unwrap()
    }

    /// Waits for the update in progress to end: `dine update --status`
    /// lists it in its history.
    fn wait_history(&self, n: usize) -> String {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(240);
        loop {
            let s = self.cli(&["update", "--status"]);
            let history = s.split("History:\n").nth(1).unwrap_or("");
            let events = history.lines().take_while(|l| l.starts_with("  ")).count();
            if events >= n && !s.contains("Updating to") {
                return s;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "no update ended:\n{s}\n{}",
                self.log()
            );
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        let _ = Command::new(&self.env[2].1)
            .args(["--user", "stop", "dined.service"])
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            .status();
    }
}

fn tarball(dir: &Path, name: &str, files: &[(&str, &[u8])]) -> PathBuf {
    let src = dir.join(format!("{name}.d"));
    std::fs::create_dir_all(&src).unwrap();
    for (n, b) in files {
        std::fs::write(src.join(n), b).unwrap();
    }
    let out = dir.join(name);
    let names: Vec<&str> = files.iter().map(|(n, _)| *n).collect();
    assert!(
        Command::new("tar")
            .arg("-C")
            .arg(&src)
            .arg("-czf")
            .arg(&out)
            .args(names)
            .status()
            .unwrap()
            .success()
    );
    out
}

/// Makes `commit` (with `dine` as its binary) the newest signed edge
/// build the stand-in GitHub serves.
fn publish(gh: &github::Github, dir: &Path, private: &str, commit: &str, serial: u64, dine: &[u8]) {
    let web = tarball(dir, "web.tar.gz", &[("index.html", b"<!doctype html>")]);
    let bins = tarball(
        dir,
        &format!("dine-{commit}.tar.gz"),
        &[("dine", dine), ("dine-guest", b"")],
    );
    let json = release_json(private, "edge", commit, serial, &bins, &web);
    gh.set(vec![
        (
            format!("dine-{commit}.tar.gz"),
            std::fs::read(&bins).unwrap(),
        ),
        ("web.tar.gz".into(), std::fs::read(&web).unwrap()),
        ("dine-update.json".into(), json),
    ]);
}

/// Each machine checks for a new build every two minutes. An unchanged
/// release is asked with its ETag and answers 304, which costs nothing of
/// the token's hourly limit, and its manifest is not fetched again; a new
/// build is still seen at the next check.
#[tokio::test]
async fn an_unchanged_release_is_checked_with_its_etag_and_its_manifest_is_not_fetched_again() {
    let dir = scratch("etag");
    let (private, public) = keypair(&dir);
    let gh = github::Github::start();
    publish(&gh, &dir, &private, COMMIT, 5, b"bin");
    std::fs::write(dir.join("keys.pem"), &public).unwrap();
    let keys = sign::Keys::trusted(&dir.join("keys.pem")).unwrap();
    let s = dine_proto::update::UpdateSettings {
        repo: "o/r".into(),
        api: gh.url.clone(),
        cred: Some("github".into()),
        ..Default::default()
    };
    let client = dine::github_api::Client::with_base(dine::push::http_client().unwrap(), &gh.url);
    let up = dine::update::Github::new(&s, Some(("github".into(), "test-token".into())), &client)
        .unwrap();
    let memo = dine::update::Remembered::default();
    let (first, _) = dine::update::newest(&up, &s, &keys, &memo).await.unwrap();
    assert_eq!(first.commit, COMMIT);
    let before = gh.asked().len();
    for _ in 0..3 {
        let (again, _) = dine::update::newest(&up, &s, &keys, &memo).await.unwrap();
        assert_eq!(again.commit, COMMIT);
    }
    assert_eq!(
        gh.asked()[before..],
        ["/repos/o/r/releases/tags/edge 304"; 3],
        "only the release, and it was unchanged"
    );
    let calls = client.usage();
    let update = calls.iter().find(|u| u.source == "update").unwrap();
    assert_eq!((update.calls, update.not_modified), (5, 3));

    let newer = "9999999999999999999999999999999999999999";
    publish(&gh, &dir, &private, newer, 6, b"bin");
    let (m, _) = dine::update::newest(&up, &s, &keys, &memo).await.unwrap();
    assert_eq!((m.commit.as_str(), m.serial), (newer, 6));
}

#[test]
fn dined_installs_a_newer_signed_build_and_puts_back_one_that_does_not_come_up() {
    let dir = scratch("e2e");
    let (private, public) = keypair(&dir);
    let gh = github::Github::start();
    // The broken build is given up on after 10 s, not 60. The health check
    // also makes a new sandbox, as on a real machine.
    let env = vec![
        ("DINE_UPDATE_COME_UP_MS".into(), "10000".into()),
        ("DINE_DEPLOY_SMOKE".into(), "1".into()),
    ];
    let m = Machine::with(&gh.url, env, |_| {});
    std::fs::write(m.home.join("update-keys.pem"), &public).unwrap();
    let publish = |commit: &str, serial: u64, dine: &[u8]| {
        publish(&gh, &dir, &private, commit, serial, dine);
    };

    // A good build: the same dine, from its own release directory.
    let good = "1111111111111111111111111111111111111111";
    publish(good, 10, &std::fs::read(common::BIN).unwrap());
    m.cli(&["update", "--now"]);
    let s = m.wait_history(1);
    assert!(s.contains("installed 1111111111"), "{s}");
    assert_eq!(
        m.link(),
        m.home.join(format!(".local/lib/dine-{good}/dine"))
    );
    // The dined that answers is the new one.
    assert!(
        m.cli(&["update", "--status"])
            .contains(&format!("dine-{good}"))
    );

    // A broken build: its dined exits at once, so it never answers.
    let broken = "2222222222222222222222222222222222222222";
    publish(broken, 11, b"#!/bin/sh\nexit 1\n");
    m.cli(&["update", "--now"]);
    let s = m.wait_history(2);
    assert!(s.contains("put back"), "{s}");
    assert_eq!(
        m.link(),
        m.home.join(format!(".local/lib/dine-{good}/dine"))
    );
    // It is not tried again.
    let s = m.cli(&["update", "--now"]);
    assert!(s.contains("failed its health check"), "{s}");
    assert_eq!(
        m.link(),
        m.home.join(format!(".local/lib/dine-{good}/dine"))
    );

    // An older signed build is never installed over a newer one, and the
    // channel that went back is called behind, not up to date.
    publish(
        "3333333333333333333333333333333333333333",
        9,
        &std::fs::read(common::BIN).unwrap(),
    );
    let s = m.cli(&["update", "--now"]);
    assert!(s.contains("the edge release is behind"), "{s}");
    assert_eq!(
        m.link(),
        m.home.join(format!(".local/lib/dine-{good}/dine"))
    );
}

/// A CLI device key left in the clear (written by a dine from before
/// sealing) never holds back a build: the health check's new sandbox is
/// dine's own and needs no device's signature, so the update is kept. The
/// key is still refused, and `dine doctor` tells the owner to rotate it.
#[test]
fn a_device_key_in_the_clear_does_not_hold_back_an_update_and_doctor_says_to_rotate_it() {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch("clear-key");
    let (private, public) = keypair(&dir);
    let gh = github::Github::start();
    let env = vec![("DINE_DEPLOY_SMOKE".into(), "1".into())];
    let m = Machine::with(&gh.url, env, |_| {});
    let key = m.home.join("data/cli-device.key");
    std::fs::write(&key, "11".repeat(32)).unwrap();
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::write(m.home.join("update-keys.pem"), &public).unwrap();

    let good = "5555555555555555555555555555555555555555";
    publish(
        &gh,
        &dir,
        &private,
        good,
        10,
        &std::fs::read(common::BIN).unwrap(),
    );
    m.cli(&["update", "--now"]);
    let s = m.wait_history(1);
    assert!(s.contains("installed 5555555555"), "{s}\n{}", m.log());
    assert_eq!(
        m.link(),
        m.home.join(format!(".local/lib/dine-{good}/dine"))
    );
    assert!(
        m.cli(&["update", "--status"])
            .contains(&format!("dine-{good}"))
    );

    let doctor = Command::new(common::BIN)
        .arg("doctor")
        .envs(m.env.iter().map(|(k, v)| (k, v)))
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&doctor.stdout);
    assert!(!doctor.status.success(), "{text}");
    assert!(text.contains("ok       dined answers"), "{text}");
    assert!(
        text.lines().any(|l| l.starts_with("PROBLEM")
            && l.contains("cli-device.key")
            && l.contains("rotate")),
        "{text}"
    );
}

/// Extra release keys are trusted only from beside the database key, never
/// from the data directory: a restored or synced copy of the data directory
/// cannot make a machine install a build its author signed.
#[test]
fn a_release_key_dropped_into_the_data_directory_is_not_trusted() {
    let dir = scratch("data-key");
    let (private, public) = keypair(&dir);
    let gh = github::Github::start();
    let m = Machine::with(&gh.url, Vec::new(), |_| {});
    std::fs::write(m.home.join("data/update-keys.pem"), &public).unwrap();
    publish(
        &gh,
        &dir,
        &private,
        "1111111111111111111111111111111111111111",
        10,
        b"#!/bin/sh\nexit 1\n",
    );
    let s = m.cli(&["update", "--now"]);
    assert!(s.contains("does not match any trusted release key"), "{s}");
    assert!(
        !m.home
            .join(".local/lib/dine-1111111111111111111111111111111111111111")
            .exists()
    );
}

#[test]
fn an_install_gap_or_typing_wait_under_a_minute_is_refused() {
    use dine_proto::update::UpdateSettings;
    let ok = UpdateSettings::default();
    assert!(dine::update::check_settings(ok.clone()).is_ok());
    let gap = UpdateSettings {
        min_gap_secs: 59,
        ..ok.clone()
    };
    let e = dine::update::check_settings(gap).unwrap_err();
    assert!(e.contains("one install a minute"), "{e}");
    let wait = UpdateSettings {
        max_wait_secs: 59,
        ..ok
    };
    let e = dine::update::check_settings(wait).unwrap_err();
    assert!(e.contains("at least a minute"), "{e}");
}

/// A device (`dine update --enable --on <machine>`) may turn self-update on
/// and resume it, which install only signed builds, but nothing else: not
/// off, not paused, not another channel or a longer wait (each would stop
/// or delay fixes, and a stolen phone's change would outlive its
/// revocation), and not the token, repository or API builds are read with.
#[test]
fn a_device_may_turn_updates_on_but_never_off_or_elsewhere() {
    use dine_proto::update::{Channel, UpdateSettings};
    let now = UpdateSettings {
        cred: Some("dine-releases".into()),
        enabled: false,
        paused: true,
        ..UpdateSettings::default()
    };
    let on = UpdateSettings {
        enabled: true,
        paused: false,
        ..now.clone()
    };
    assert_eq!(dine::update::device_may_set(&now, &on), Ok(()));
    assert_eq!(dine::update::device_may_set(&now, &now), Ok(()));
    for other in [
        UpdateSettings {
            enabled: false,
            ..on.clone()
        },
        UpdateSettings {
            paused: true,
            ..on.clone()
        },
        UpdateSettings {
            channel: Channel::Stable,
            ..on.clone()
        },
        UpdateSettings {
            interval_secs: 3600,
            ..on.clone()
        },
        UpdateSettings {
            min_gap_secs: 3600,
            ..on.clone()
        },
        UpdateSettings {
            max_wait_secs: 3600,
            ..on.clone()
        },
        UpdateSettings {
            cred: Some("github".into()),
            ..on.clone()
        },
        UpdateSettings {
            cred: None,
            ..on.clone()
        },
        UpdateSettings {
            repo: "mallory/dinery".into(),
            ..on.clone()
        },
        UpdateSettings {
            api: "https://api.example.com".into(),
            ..on.clone()
        },
    ] {
        let e = dine::update::device_may_set(&on, &other).unwrap_err();
        assert!(e.contains("at the machine"), "{e}");
    }
}

/// Updates batch for minutes, never hours.
#[test]
fn an_install_gap_or_typing_wait_over_an_hour_is_refused() {
    use dine_proto::update::UpdateSettings;
    let ok = UpdateSettings::default();
    for s in [
        UpdateSettings {
            min_gap_secs: 3601,
            ..ok.clone()
        },
        UpdateSettings {
            max_wait_secs: 3601,
            ..ok.clone()
        },
    ] {
        let e = dine::update::check_settings(s).unwrap_err();
        assert!(e.contains("an hour"), "{e}");
    }
}

#[test]
fn dine_update_sets_the_install_gap_and_the_typing_wait() {
    let gh = github::Github::start();
    let m = Machine::new(&gh.url);
    let s = m.cli(&["update", "--gap", "15m", "--max-wait", "45m"]);
    assert!(
        s.contains("at most one install per 15 min, waits up to 45 min for typing to pause"),
        "{s}"
    );
    let s = m.cli(&["update", "--status"]);
    assert!(s.contains("at most one install per 15 min"), "{s}");
}

/// `dine app` serves the web app from its own binary: it runs the new
/// binary in its place once an update is installed and kept, and not
/// while one is in progress or after one was put back.
#[test]
fn dine_app_moves_to_a_build_once_its_update_is_kept() {
    let home = scratch("app");
    let lib = home.join(".local/lib");
    let (old, new) = (
        lib.join("dine-old/dine"),
        lib.join(format!("dine-{COMMIT}/dine")),
    );
    for b in [&old, &new] {
        std::fs::create_dir_all(b.parent().unwrap()).unwrap();
        std::fs::write(b, b"").unwrap();
    }
    std::fs::create_dir_all(home.join(".local/bin")).unwrap();
    let link = home.join(".local/bin/dine");
    std::os::unix::fs::symlink(&old, &link).unwrap();
    let data = home.join("data");
    std::fs::create_dir_all(&data).unwrap();
    let since = |data: &Path| {
        dine::update::installed_since(&home, data, &std::fs::canonicalize(&old).unwrap())
    };
    assert_eq!(since(&data), None);
    // update-apply moved the link and is checking the new dined.
    apply::point(&link, &new).unwrap();
    let mut state = dine::update::State {
        claim: Some(Claim {
            build: build(COMMIT, 2),
            since: 1,
            until: 900,
        }),
        ..Default::default()
    };
    state.save(&data, 1).unwrap();
    assert_eq!(since(&data), None, "not while the update is in progress");
    state.finish(UpdateEvent {
        at: 2,
        build: build(COMMIT, 2),
        ok: true,
        detail: "installed".into(),
    });
    state.save(&data, 2).unwrap();
    assert_eq!(since(&data), Some(std::fs::canonicalize(&new).unwrap()));
    // Put back: the link names the old build again.
    apply::point(&link, &old).unwrap();
    assert_eq!(since(&data), None);
}

/// An update cut short (update-apply killed, the machine rebooted) is not
/// the build's fault: it is recorded as what runs now, never marked bad.
#[test]
fn an_update_cut_short_is_recorded_and_its_build_not_marked_bad() {
    let claim = Claim {
        build: build(COMMIT, 2),
        since: 1,
        until: 900,
    };
    let mut s = dine::update::State {
        claim: Some(claim.clone()),
        ..Default::default()
    };
    s.cut_short(claim.clone(), false, 1000);
    assert!(s.claim.is_none() && s.bad.is_empty() && s.installed.is_none());
    assert!(!s.history[0].ok);
    let mut s = dine::update::State {
        claim: Some(claim.clone()),
        ..Default::default()
    };
    s.cut_short(claim, true, 1000);
    assert!(s.bad.is_empty());
    assert_eq!(
        s.installed.as_ref().map(|b| b.commit.as_str()),
        Some(COMMIT)
    );
    assert!(s.history[0].ok);
}

/// The deploy gate in a self-update: a sandbox's agent whose program ended
/// while dined restarted on the new build fails the update, which is put
/// back and marked bad, and the restored dined tells the owner what it saw.
#[test]
fn an_update_under_which_an_agents_program_ended_is_put_back_and_the_owner_told() {
    let dir = scratch("gate");
    let (private, public) = keypair(&dir);
    let gh = github::Github::start();
    let m = Machine::with(
        &gh.url,
        vec![("DINE_WATCHDOG_MS".into(), "150".into())],
        |_| {},
    );
    let msb = m.home.join("msb");
    std::fs::write(m.home.join("update-keys.pem"), &public).unwrap();
    m.cli_with(
        &["cred", "add", "anthropic", "--preset", "anthropic"],
        "placeholder-test-value\n",
    );
    let out = m.cli(&[
        "new",
        "https://github.com/example/widget",
        "fix the flaky test",
        "--agent",
        "claude",
        "--cred",
        "anthropic",
        "--no-attach",
    ]);
    let id = out.lines().last().unwrap().trim().to_owned();
    let ws = id.split('.').next().unwrap();
    let sessions = msb.join(format!("vms/dine-{ws}/fs/run/sessions"));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !sessions.join(format!("{id}.pid")).exists() {
        assert!(std::time::Instant::now() < deadline, "{}", m.log());
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    std::fs::write(sessions.join(format!("{id}.out")), "the agent's screen\r\n").unwrap();

    let commit = "4444444444444444444444444444444444444444";
    publish(
        &gh,
        &dir,
        &private,
        commit,
        10,
        &std::fs::read(common::BIN).unwrap(),
    );
    let first = m.link();
    m.cli(&["update", "--now"]);
    // The agent's program ends as dined moves to the new build.
    let new = m.home.join(format!(".local/lib/dine-{commit}/dine"));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    while std::fs::read_link(m.home.join(".local/bin/dine")).ok() != Some(new.clone()) {
        assert!(std::time::Instant::now() < deadline, "{}", m.log());
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    std::fs::write(sessions.join(format!("{id}.exit")), "137").unwrap();

    let s = m.wait_history(1);
    assert!(s.contains("put back"), "{s}");
    assert!(s.contains(&format!("agent {id}")), "{s}");
    assert_eq!(m.link(), first);
    let s = m.cli(&["update", "--now"]);
    assert!(s.contains("failed its health check"), "{s}");

    // The restored dined tells the owner, once.
    let socket = m.home.join("dined.sock");
    let rt = tokio::runtime::Runtime::new().unwrap();
    let alerts = || {
        rt.block_on(async {
            let c = dine::client::Client::connect(&socket).await.unwrap();
            match c.request(&dine_proto::Request::Inbox).await.unwrap() {
                dine_proto::Response::Inbox { items } => items
                    .into_iter()
                    .filter(|i| i.notice.title.contains("4444444444"))
                    .collect::<Vec<_>>(),
                other => panic!("{other:?}"),
            }
        })
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let found = loop {
        let a = alerts();
        if !a.is_empty() {
            break a;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no alert\n{}",
            m.log()
        );
        std::thread::sleep(std::time::Duration::from_millis(200));
    };
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(
        found[0].notice.text.contains(&format!("agent {id}")),
        "{found:?}"
    );
    std::thread::sleep(std::time::Duration::from_secs(6));
    assert_eq!(alerts().len(), 1);
}

/// An update that could not note the sandboxes and agents first installs
/// nothing; that is not the build's fault, so it is not marked bad.
#[test]
fn an_update_abandoned_before_it_installed_is_recorded_and_its_build_not_marked_bad() {
    let mut s = dine::update::State {
        claim: Some(Claim {
            build: build(COMMIT, 2),
            since: 1,
            until: 900,
        }),
        ..Default::default()
    };
    s.abandon(build(COMMIT, 2), "dined did not answer", 1000);
    assert!(s.claim.is_none() && s.bad.is_empty() && s.installed.is_none());
    assert!(!s.history[0].ok);
    assert_eq!(s.history[0].detail, "dined did not answer");
}

/// A build that failed on another machine of the fleet, as that machine's
/// record says in its fleet sync, is not installed here.
#[tokio::test]
async fn a_build_marked_bad_on_another_machine_is_not_installed() {
    use iroh::{Endpoint, EndpointAddr, RelayMode, SecretKey, endpoint::presets};
    let dir = scratch("fleet-bad");
    let (private, public) = keypair(&dir);
    let gh = github::Github::start();
    let other = SecretKey::generate();
    let m = Machine::with(&gh.url, Vec::new(), |home| {
        let data = home.join("data");
        let key = crate::common::machine_key(home);
        let relay = "https://relay.example.invalid./";
        let mut fleet = dine::fleet::Fleet::genesis(&key, "test", relay, 1);
        fleet
            .add_machine(&key, other.public(), "other", relay, 2)
            .unwrap();
        std::fs::write(data.join("fleet.json"), serde_json::to_vec(&fleet).unwrap()).unwrap();
    });
    std::fs::write(m.home.join("update-keys.pem"), &public).unwrap();
    let commit = "5555555555555555555555555555555555555555";
    publish(
        &gh,
        &dir,
        &private,
        commit,
        10,
        &std::fs::read(common::BIN).unwrap(),
    );

    // The other machine tells this one the build failed there.
    let pid: u32 = std::fs::read_to_string(m.home.join("dined.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let me: iroh::PublicKey = common::machine_key(&m.home).public();
    let mut addr = EndpointAddr::new(me);
    for p in common::udp_ports(pid) {
        addr = addr.with_ip_addr(([127, 0, 0, 1], p).into());
    }
    let ep = Endpoint::builder(presets::Minimal)
        .secret_key(other.clone())
        .relay_mode(RelayMode::Disabled)
        .bind()
        .await
        .unwrap();
    let conn = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        ep.connect(addr, dine::net::FLEET_ALPN),
    )
    .await
    .expect("dialing dined")
    .unwrap();
    let record = UpdateRecord {
        machine: other.public().to_string(),
        name: "other".into(),
        at: 5,
        claim: None,
        last: None,
        bad: vec![commit.into()],
        running: Build::default(),
    };
    let answer = dine::client::Client::from_stream(dine::net::open_stream(&conn).await.unwrap())
        .request(&dine_proto::Request::SyncFleet {
            fleet: std::fs::read_to_string(m.home.join("data/fleet.json")).unwrap(),
            profile_head: None,
            schedules: None,
            updates: Some(vec![record]),
        })
        .await
        .unwrap();
    assert!(
        matches!(answer, dine_proto::Response::FleetLog { .. }),
        "{answer:?}"
    );

    let first = m.link();
    let s = m.cli(&["update", "--now"]);
    assert!(s.contains("failed its health check"), "{s}\n{}", m.log());
    assert_eq!(m.link(), first);
}
