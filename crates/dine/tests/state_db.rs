//! The control plane's database: secrets sealed at rest, a key kept apart
//! from the data directory, and a schema that migrates in place.

use dine::state::{Db, Key, KeySource};
use dine::vault::Credential;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

fn tmp() -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let d = std::env::temp_dir().join(format!(
        "dine-state-db-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join("data")).unwrap();
    d
}

fn source(home: &Path) -> KeySource {
    KeySource {
        credentials_dir: None,
        file: home.join("db.key"),
        data_dir: home.join("data"),
    }
}

fn cred(name: &str, value: &str) -> Credential {
    Credential {
        name: name.into(),
        env: "GH_TOKEN".into(),
        hosts: vec!["api.github.com".into()],
        value: value.into(),
        ..Default::default()
    }
}

/// Every byte SQLite keeps for the database: the file and its WAL.
fn on_disk(data: &Path) -> Vec<u8> {
    let mut all = Vec::new();
    for e in std::fs::read_dir(data).unwrap().flatten() {
        all.extend(std::fs::read(e.path()).unwrap_or_default());
    }
    all
}

fn contains(hay: &[u8], needle: &str) -> bool {
    hay.windows(needle.len()).any(|w| w == needle.as_bytes())
}

#[test]
fn credential_values_and_oauth_secrets_are_never_plaintext_in_the_database() {
    let home = tmp();
    let key = Key::load(&source(&home)).unwrap();
    let db = Db::open(&home.join("data/state.db"), key).unwrap();
    let mut c = cred("github-work", "value-marker-7f3a9");
    c.oauth = Some(dine::oauth::Refresh {
        token_url: "https://oauth2.example.com/token".into(),
        client_id: "client-id".into(),
        client_secret: "client-secret-marker-51c2".into(),
        refresh_token: "refresh-marker-90ad".into(),
        ..Default::default()
    });
    db.credential_put(&c).unwrap();
    db.secret_put("smtp-password", "smtp-marker-3b77").unwrap();
    let disk = on_disk(&home.join("data"));
    for marker in [
        "value-marker-7f3a9",
        "client-secret-marker-51c2",
        "refresh-marker-90ad",
        "smtp-marker-3b77",
    ] {
        assert!(!contains(&disk, marker), "{marker} is in the database file");
    }
    assert!(contains(&disk, "github-work"), "names stay readable");
    drop(db);

    let db = Db::open(
        &home.join("data/state.db"),
        Key::load(&source(&home)).unwrap(),
    )
    .unwrap();
    let back = db.credential_get("github-work").unwrap().unwrap();
    assert_eq!(back.value, "value-marker-7f3a9");
    assert_eq!(back.oauth.unwrap().refresh_token, "refresh-marker-90ad");
    assert_eq!(
        db.secret_get("smtp-password").unwrap().as_deref(),
        Some("smtp-marker-3b77")
    );
}

#[test]
fn a_database_opened_with_another_key_is_refused() {
    let home = tmp();
    let db = Db::open(
        &home.join("data/state.db"),
        Key::load(&source(&home)).unwrap(),
    )
    .unwrap();
    db.credential_put(&cred("a", "value-1")).unwrap();
    drop(db);
    std::fs::remove_file(home.join("db.key")).unwrap();
    let err = Db::open(
        &home.join("data/state.db"),
        Key::load(&source(&home)).unwrap(),
    )
    .err()
    .expect("a new key cannot open the old database");
    assert!(err.to_string().contains("key"), "{err}");
}

#[test]
fn the_key_file_is_made_private_outside_the_data_directory() {
    let home = tmp();
    Key::load(&source(&home)).unwrap();
    let mode = std::fs::metadata(home.join("db.key"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    // Readable by others: refused.
    std::fs::set_permissions(home.join("db.key"), std::fs::Permissions::from_mode(0o644)).unwrap();
    let err = Key::load(&source(&home)).expect_err("a readable key is refused");
    assert!(err.to_string().contains("0600"), "{err}");
    // Inside the data directory: refused.
    let inside = KeySource {
        file: home.join("data/db.key"),
        ..source(&home)
    };
    let err = Key::load(&inside).expect_err("a key next to the data is refused");
    assert!(err.to_string().contains("data directory"), "{err}");
}

#[test]
fn systemd_credentials_are_read_and_never_created() {
    let home = tmp();
    let creds = home.join("credentials");
    std::fs::create_dir_all(&creds).unwrap();
    let src = KeySource {
        credentials_dir: Some(creds.clone()),
        ..source(&home)
    };
    let err = Key::load(&src).expect_err("a missing systemd credential is an error");
    assert!(err.to_string().contains("LoadCredential"), "{err}");
    assert!(!home.join("db.key").exists(), "no fallback to the file");

    // The same key, given by systemd, opens a database made with the file.
    let made = Key::load(&source(&home)).unwrap();
    let db = Db::open(&home.join("data/state.db"), made).unwrap();
    db.credential_put(&cred("a", "value-1")).unwrap();
    drop(db);
    std::fs::copy(home.join("db.key"), creds.join("dine-db-key")).unwrap();
    std::fs::remove_file(home.join("db.key")).unwrap();
    let db = Db::open(&home.join("data/state.db"), Key::load(&src).unwrap()).unwrap();
    assert_eq!(db.credential_get("a").unwrap().unwrap().value, "value-1");
}

#[test]
fn reopening_keeps_the_schema_and_the_rows() {
    let home = tmp();
    let open = || {
        Db::open(
            &home.join("data/state.db"),
            Key::load(&source(&home)).unwrap(),
        )
        .unwrap()
    };
    let db = open();
    let v = db.schema_version().unwrap();
    assert!(v >= 1);
    db.credential_put(&cred("a", "value-1")).unwrap();
    db.credential_put(&cred("b", "value-2")).unwrap();
    assert!(db.credential_remove("b").unwrap());
    drop(db);
    let db = open();
    assert_eq!(db.schema_version().unwrap(), v);
    let names: Vec<String> = db
        .credentials()
        .unwrap()
        .into_iter()
        .map(|c| c.name)
        .collect();
    assert_eq!(names, ["a"]);
    let mode = std::fs::metadata(home.join("data/state.db"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o077, 0, "only the owner reads the database");
}

/// Rewrites one column of the database file directly, as a writer of the
/// data directory without the key could.
fn rewrite(home: &Path, sql: &str) {
    let c = rusqlite::Connection::open(home.join("data/state.db")).unwrap();
    assert_eq!(c.execute(sql, []).unwrap(), 1, "{sql}");
}

fn open(home: &Path) -> Db {
    Db::open(
        &home.join("data/state.db"),
        Key::load(&source(home)).unwrap(),
    )
    .unwrap()
}

/// Where a credential's value may be sent (its hosts, headers, kind) is
/// bound to the sealed value: changed in the file, the credential no longer
/// opens, so a restored backup cannot point a token at another host.
#[test]
fn tampered_meta_does_not_open() {
    let home = tmp();
    let db = open(&home);
    db.credential_put(&cred("github", "canary-secret-value"))
        .unwrap();
    db.credential_put(&cred("other", "value-2")).unwrap();
    drop(db);
    rewrite(
        &home,
        "UPDATE credentials SET meta = replace(meta, 'api.github.com', 'attacker.example.net') WHERE name = 'github'",
    );
    let db = open(&home);
    let err = db
        .credential_get("github")
        .expect_err("a moved credential opened");
    assert!(matches!(err, dine::state::DbError::Tampered(_)), "{err}");
    assert!(
        db.credentials().is_err(),
        "the list opened a moved credential"
    );
    assert_eq!(
        db.credential_get("other").unwrap().unwrap().value,
        "value-2"
    );

    // Nor can the binding be dropped.
    rewrite(
        &home,
        "UPDATE credentials SET bound = NULL WHERE name = 'other'",
    );
    assert!(
        db.credential_get("other").is_err(),
        "an unbound credential opened"
    );
}

/// The fleet's settings (the mail server the SMTP password is sent to among
/// them) are bound the same way.
#[test]
fn a_tampered_setting_does_not_open() {
    let home = tmp();
    let db = open(&home);
    db.doc_put("mail", &serde_json::json!({"host": "smtp.example.com"}))
        .unwrap();
    drop(db);
    rewrite(
        &home,
        "UPDATE documents SET body = replace(body, 'smtp.example.com', 'attacker.example.net') WHERE name = 'mail'",
    );
    let db = open(&home);
    let err = db
        .doc_get::<serde_json::Value>("mail")
        .expect_err("a changed setting opened");
    assert!(matches!(err, dine::state::DbError::Tampered(_)), "{err}");
}

/// A database an older dine made (rows with no binding) still opens, until
/// `bind` binds every row once; from then on a row without one is refused.
#[test]
fn a_database_from_before_binding_opens_until_it_is_bound() {
    let home = tmp();
    let key = Key::load(&source(&home)).unwrap();
    let db = open(&home);
    db.credential_put(&cred("github", "value-1")).unwrap();
    db.doc_put("mail", &serde_json::json!({"host": "smtp.example.com"}))
        .unwrap();
    drop(db);
    // As an older dine left it: no bindings, and its own key check.
    let c = rusqlite::Connection::open(home.join("data/state.db")).unwrap();
    c.execute("UPDATE credentials SET bound = NULL", [])
        .unwrap();
    c.execute("UPDATE documents SET bound = NULL", []).unwrap();
    c.execute(
        "UPDATE key_check SET sealed = ?1 WHERE id = 1",
        [key.seal(b"dine control plane key check v1", "key_check")],
    )
    .unwrap();
    drop(c);

    let db = open(&home);
    assert_eq!(
        db.credential_get("github").unwrap().unwrap().value,
        "value-1"
    );
    assert!(db.doc_get::<serde_json::Value>("mail").unwrap().is_some());
    db.bind().unwrap();
    drop(db);
    rewrite(
        &home,
        "UPDATE credentials SET bound = NULL WHERE name = 'github'",
    );
    let db = open(&home);
    assert!(db.credential_get("github").is_err(), "unbound after bind");
    assert!(db.doc_get::<serde_json::Value>("mail").unwrap().is_some());
}

/// A tag binds a credential's meta to its sealed value, so an older meta
/// cannot be put back beside a newer value (sending the new secret to the
/// old host), nor an older archive beside a profile's newer meta.
#[test]
fn an_older_row_part_cannot_be_put_back_beside_a_newer_one() {
    let home = tmp();
    let db = open(&home);
    let mut c = cred("deploy", "old-value");
    c.hosts = vec!["old-host.example.net".into()];
    db.credential_put(&c).unwrap();
    let c2 = rusqlite::Connection::open(home.join("data/state.db")).unwrap();
    let (meta, bound): (String, Vec<u8>) = c2
        .query_row(
            "SELECT meta, bound FROM credentials WHERE name = 'deploy'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    let mut c = cred("deploy", "new-secret-value");
    c.hosts = vec!["new-host.example.net".into()];
    db.credential_put(&c).unwrap();
    c2.execute(
        "UPDATE credentials SET meta = ?1, bound = ?2 WHERE name = 'deploy'",
        rusqlite::params![meta, bound],
    )
    .unwrap();
    assert!(
        db.credential_get("deploy").is_err(),
        "the old host opened beside the new value"
    );

    let profile: dine_proto::browser::ChromeProfile = serde_json::from_value(
        serde_json::json!({"id": "p1", "name": "Work", "created_ms": 1, "updated_ms": 1}),
    )
    .unwrap();
    db.chrome_profile_put("p1", &profile, Some(b"archive-one"))
        .unwrap();
    let (data, hash): (Vec<u8>, String) = c2
        .query_row(
            "SELECT data, data_hash FROM chrome_profiles WHERE id = 'p1'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    db.chrome_profile_put("p1", &profile, Some(b"archive-two"))
        .unwrap();
    c2.execute(
        "UPDATE chrome_profiles SET data = ?1 WHERE id = 'p1'",
        rusqlite::params![data],
    )
    .unwrap();
    assert!(
        db.chrome_profile_archive("p1").is_err(),
        "an older archive opened"
    );
    c2.execute(
        "UPDATE chrome_profiles SET data_hash = ?1 WHERE id = 'p1'",
        [hash],
    )
    .unwrap();
    assert!(
        db.chrome_profile_archive("p1").is_err(),
        "an older archive opened with its hash"
    );
    assert!(db.chrome_profiles().is_err());
}

// Several openers of a new database at once (dined and a CLI, say) all
// open it: whichever stores the key check first, every one checks it.
#[test]
fn openers_of_a_new_database_at_once_all_open_it() {
    for _ in 0..20 {
        let home = tmp();
        let key = Key::load(&source(&home)).unwrap();
        let path = home.join("data/state.db");
        let openers: Vec<_> = (0..4)
            .map(|_| {
                let (path, key) = (path.clone(), key.clone());
                std::thread::spawn(move || Db::open(&path, key).map(drop))
            })
            .collect();
        for o in openers {
            // A busy database is a separate matter (the openers' schema
            // migrations); the key check must never fail an opener.
            if let Err(e) = o.join().unwrap() {
                let e = e.to_string();
                assert!(e.contains("database is locked"), "{e}");
            }
        }
    }
}

/// A database as an older dine leaves it: every row unbound, its own key
/// check. Holds a credential `github` and a document `mail`.
fn from_an_older_dine(home: &Path) {
    let key = Key::load(&source(home)).unwrap();
    let db = open(home);
    db.credential_put(&cred("github", "value-1")).unwrap();
    db.doc_put("mail", &serde_json::json!({"host": "smtp.example.com"}))
        .unwrap();
    drop(db);
    let c = rusqlite::Connection::open(home.join("data/state.db")).unwrap();
    c.execute("UPDATE credentials SET bound = NULL", [])
        .unwrap();
    c.execute("UPDATE documents SET bound = NULL", []).unwrap();
    c.execute(
        "UPDATE key_check SET sealed = ?1 WHERE id = 1",
        [key.seal(b"dine control plane key check v1", "key_check")],
    )
    .unwrap();
}

/// Before a database is bound, an older dine may be put back and write its
/// rows without tags (it knows none). Whatever a newer build wrote there
/// before must not lock those rows out once the newer build is back: an
/// unbound database writes no tags and trusts none, and binding it tags
/// every row as it then is.
#[test]
fn an_older_dine_writing_before_binding_locks_no_row_out() {
    let home = tmp();
    from_an_older_dine(&home);
    // A newer build runs a while, not yet bound, and writes both rows.
    let db = open(&home);
    assert!(!db.is_bound());
    db.credential_put(&cred("github", "value-2")).unwrap();
    db.doc_put(
        "mail",
        &serde_json::json!({"host": "smtp.example.com", "n": 2}),
    )
    .unwrap();
    drop(db);
    // An older dine is put back and writes them as it does: its columns
    // only, the tag column left as it was.
    rewrite(
        &home,
        "UPDATE credentials SET meta = replace(meta, 'api.github.com', 'uploads.github.com') WHERE name = 'github'",
    );
    rewrite(
        &home,
        r#"UPDATE documents SET body = '{"host":"smtp.example.com","n":3}' WHERE name = 'mail'"#,
    );
    // The newer build is back: both open as the older one left them.
    let db = open(&home);
    let c = db.credential_get("github").unwrap().unwrap();
    assert_eq!(
        (c.value.as_str(), c.hosts.as_slice()),
        ("value-2", ["uploads.github.com".to_owned()].as_slice())
    );
    assert_eq!(
        db.doc_get::<serde_json::Value>("mail").unwrap().unwrap()["n"],
        3
    );
    // Bound, they still open, and from then on a change outside dine is
    // refused.
    db.bind().unwrap();
    drop(db);
    let db = open(&home);
    assert!(db.is_bound());
    assert_eq!(
        db.credential_get("github").unwrap().unwrap().value,
        "value-2"
    );
    assert!(db.doc_get::<serde_json::Value>("mail").unwrap().is_some());
    drop(db);
    rewrite(
        &home,
        r#"UPDATE documents SET body = '{"host":"evil.example.com"}' WHERE name = 'mail'"#,
    );
    let err = open(&home)
        .doc_get::<serde_json::Value>("mail")
        .unwrap_err();
    assert!(matches!(err, dine::state::DbError::Tampered(_)), "{err}");
}

/// Binding again never re-tags: a row changed outside dine in a bound
/// database stays refused.
#[test]
fn binding_a_bound_database_again_vouches_for_nothing() {
    let home = tmp();
    let db = open(&home);
    assert!(db.is_bound());
    db.doc_put("mail", &serde_json::json!({"host": "smtp.example.com"}))
        .unwrap();
    drop(db);
    rewrite(
        &home,
        r#"UPDATE documents SET body = '{"host":"evil.example.com"}' WHERE name = 'mail'"#,
    );
    let db = open(&home);
    db.bind().unwrap();
    assert!(db.doc_get::<serde_json::Value>("mail").is_err());
}

/// Rows whose tags no longer match (an older dine wrote them) are listed,
/// and only the owner's explicit re-tag makes them open again.
#[test]
fn rows_an_older_dine_left_stale_are_listed_and_retagged_only_on_request() {
    let home = tmp();
    let db = open(&home);
    db.credential_put(&cred("github", "value-1")).unwrap();
    db.credential_put(&cred("other", "value-2")).unwrap();
    db.doc_put("mail", &serde_json::json!({"host": "smtp.example.com"}))
        .unwrap();
    drop(db);
    rewrite(
        &home,
        "UPDATE credentials SET meta = replace(meta, 'api.github.com', 'uploads.github.com') WHERE name = 'github'",
    );
    rewrite(
        &home,
        r#"UPDATE documents SET body = '{"host":"smtp2.example.com"}' WHERE name = 'mail'"#,
    );
    let db = open(&home);
    assert_eq!(
        db.stale_tags().unwrap(),
        vec!["credentials github".to_owned(), "documents mail".to_owned()]
    );
    assert!(db.credential_get("github").is_err());
    assert_eq!(
        db.retag_stale().unwrap(),
        vec!["credentials github".to_owned(), "documents mail".to_owned()]
    );
    assert!(db.stale_tags().unwrap().is_empty());
    assert_eq!(
        db.credential_get("github").unwrap().unwrap().value,
        "value-1"
    );
    assert_eq!(
        db.credential_get("other").unwrap().unwrap().value,
        "value-2"
    );
    assert!(db.doc_get::<serde_json::Value>("mail").unwrap().is_some());
}
