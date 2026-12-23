//! The control plane's SQLite database: everything a person sets up for the
//! fleet. WAL mode, foreign keys on, every write in a transaction, and the
//! schema migrated in place by `PRAGMA user_version`.
//!
//! Secret values (credential values, OAuth client secrets and refresh
//! tokens, the SMTP password, connector client secrets) are sealed one by
//! one with XChaCha20-Poly1305 under a key kept outside the data directory
//! (`key`). Each sealed value is bound to its row, so a value copied into
//! another row does not open. Names, hosts and settings stay readable, but
//! what decides where a secret goes is bound under the same key: each
//! credential's meta (its kind, hosts, headers), each document (the fleet's
//! settings, the mail server among them) and each Chrome profile's meta
//! carry a tag (`bound`) over their exact text, so a writer of the data
//! directory without the key cannot point a stored token at another host.
//!
//! The connection sits behind a std mutex. Every method takes it for one
//! short, synchronous piece of work and never across an `.await`.

use super::key::Key;
use crate::vault::Credential;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use dine_proto::ScheduleSync;
use dine_proto::browser::{ChromeProfile, ProfileUse};
use dine_proto::profile::FileRef;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::Mutex;

/// Each entry moves the schema one version on; never edit a released one.
const MIGRATIONS: &[&str] = &[
    // 1: the first schema.
    "CREATE TABLE key_check (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        sealed BLOB NOT NULL
    ) STRICT;
    CREATE TABLE credentials (
        name TEXT PRIMARY KEY,
        meta TEXT NOT NULL,
        secret BLOB NOT NULL
    ) STRICT;
    CREATE TABLE secrets (
        name TEXT PRIMARY KEY,
        secret BLOB NOT NULL
    ) STRICT;
    CREATE TABLE documents (
        name TEXT PRIMARY KEY,
        body TEXT NOT NULL,
        updated_ms INTEGER NOT NULL
    ) STRICT;
    CREATE TABLE blobs (
        sha256 TEXT PRIMARY KEY,
        data BLOB NOT NULL,
        added_ms INTEGER NOT NULL
    ) STRICT;
    CREATE TABLE schedules (
        id TEXT PRIMARY KEY,
        body TEXT NOT NULL
    ) STRICT;
    CREATE TABLE runs (
        id TEXT PRIMARY KEY,
        schedule TEXT NOT NULL,
        created_ms INTEGER NOT NULL,
        body TEXT NOT NULL
    ) STRICT;
    CREATE INDEX runs_by_schedule ON runs (schedule, created_ms);
    CREATE TABLE agent_defs (
        id TEXT PRIMARY KEY,
        body TEXT NOT NULL
    ) STRICT;
    CREATE TABLE imports (
        machine TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        at_ms INTEGER NOT NULL,
        summary TEXT NOT NULL,
        dropped INTEGER NOT NULL DEFAULT 0
    ) STRICT;
    CREATE TABLE conflicts (
        id INTEGER PRIMARY KEY,
        machine TEXT NOT NULL REFERENCES imports (machine),
        kind TEXT NOT NULL,
        name TEXT NOT NULL,
        kept_as TEXT NOT NULL,
        detail TEXT NOT NULL,
        at_ms INTEGER NOT NULL
    ) STRICT;",
    // 2: Chrome profiles, their sealed sign-ins, and when sandboxes used them.
    "CREATE TABLE chrome_profiles (
        id TEXT PRIMARY KEY,
        meta TEXT NOT NULL,
        data BLOB NOT NULL
    ) STRICT;
    CREATE TABLE chrome_profile_uses (
        id INTEGER PRIMARY KEY,
        profile TEXT NOT NULL,
        workspace TEXT NOT NULL,
        body TEXT NOT NULL
    ) STRICT;
    CREATE INDEX chrome_profile_uses_by_workspace ON chrome_profile_uses (workspace);",
    // 3: transcripts of workspaces (docs/design/transcripts.md). A log's
    // pieces are kept by generation: a new copy is written beside the kept
    // one and swapped in when whole.
    "CREATE TABLE transcripts (
        workspace TEXT PRIMARY KEY,
        owner TEXT,
        machine TEXT NOT NULL,
        created_ms INTEGER NOT NULL,
        updated_ms INTEGER NOT NULL,
        deleted_ms INTEGER,
        meta BLOB NOT NULL
    ) STRICT;
    CREATE TABLE transcript_logs (
        workspace TEXT NOT NULL REFERENCES transcripts (workspace) ON DELETE CASCADE,
        name TEXT NOT NULL,
        generation INTEGER NOT NULL,
        size INTEGER NOT NULL,
        PRIMARY KEY (workspace, name)
    ) STRICT;
    CREATE TABLE transcript_pieces (
        workspace TEXT NOT NULL REFERENCES transcripts (workspace) ON DELETE CASCADE,
        name TEXT NOT NULL,
        generation INTEGER NOT NULL,
        at INTEGER NOT NULL,
        len INTEGER NOT NULL,
        data BLOB NOT NULL,
        PRIMARY KEY (workspace, name, generation, at)
    ) STRICT;",
    // 4: a transcript its owner deleted is kept as a mark with nothing in
    // it, so its sandbox's later captures do not bring it back.
    "ALTER TABLE transcripts ADD COLUMN erased INTEGER NOT NULL DEFAULT 0;",
    // 5: the tag binding each row's readable part to the key (`Db::tag`).
    // An older dine ignores it; rows it wrote have none until `Db::bind`.
    "ALTER TABLE credentials ADD COLUMN bound BLOB;
    ALTER TABLE documents ADD COLUMN bound BLOB;
    ALTER TABLE chrome_profiles ADD COLUMN bound BLOB;
    ALTER TABLE chrome_profiles ADD COLUMN data_hash TEXT;",
];

mod transcripts;
pub use transcripts::{TranscriptRow, TranscriptWrite};

const KEY_CHECK: &[u8] = b"dine control plane key check v1";
/// The key check of a database whose every row is bound (`Db::bind`): from
/// then on a row without its tag is refused. Changing it back needs a
/// sealed copy of the old check, so only an older copy of the same database
/// could undo it.
const KEY_CHECK_BOUND: &[u8] = b"dine control plane key check v1, rows bound";

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error(transparent)]
    Sql(#[from] rusqlite::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(
        "the database key does not open this database: it was sealed with another key. \
         Restore the key it was made with"
    )]
    WrongKey,
    #[error("a sealed value in {0} does not open: the database was changed outside dine")]
    Tampered(String),
    /// What an import read back was not what it wrote.
    #[error("{0}")]
    Invalid(String),
}

pub type Result<T> = std::result::Result<T, DbError>;

pub struct Db {
    conn: Mutex<Connection>,
    cipher: XChaCha20Poly1305,
    /// Every row carries its tag (`KEY_CHECK_BOUND`).
    bound: std::sync::atomic::AtomicBool,
}

/// A conflict found while importing another machine's state: both versions
/// were kept, the other one under `kept_as`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Conflict {
    pub id: i64,
    pub machine: String,
    pub kind: String,
    pub name: String,
    pub kept_as: String,
    pub detail: String,
    pub at_ms: u64,
}

/// What is sealed of a credential: its value and OAuth refresh secrets.
#[derive(Serialize, Deserialize)]
struct CredentialSecret {
    value: String,
    #[serde(default)]
    oauth: Option<crate::oauth::Refresh>,
}

impl Db {
    pub fn open(path: &Path, key: Key) -> Result<Db> {
        // SQLite gives the WAL and shared-memory files the database's mode.
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(path)?;
        let mut conn = Connection::open(path)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        // Into WAL (kept in the file) by one opener at a time: SQLite fails
        // the switch at once, past the busy timeout, while another
        // connection makes it ("database is locked": dined, starting while
        // a CLI opened the same new database, exited). SQLite's own locks
        // are fcntl locks, which this one does not touch.
        rustix::fs::flock(&file, rustix::fs::FlockOperation::LockExclusive)
            .map_err(std::io::Error::from)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        drop(file);
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        // Deleted rows (old secrets among them) are zeroed, not left in free pages.
        conn.pragma_update(None, "secure_delete", "ON")?;
        migrate(&mut conn)?;
        let db = Db {
            conn: Mutex::new(conn),
            cipher: XChaCha20Poly1305::new(&key.0.into()),
            bound: std::sync::atomic::AtomicBool::new(false),
        };
        db.check_key()?;
        Ok(db)
    }

    pub fn schema_version(&self) -> Result<u32> {
        let c = self.conn.lock().unwrap();
        Ok(c.pragma_query_value(None, "user_version", |r| r.get(0))?)
    }

    fn check_key(&self) -> Result<()> {
        let c = self.conn.lock().unwrap();
        // A new database is bound from its first row, kept by whichever
        // opener comes first (two at once must not both insert it), then
        // checked by every one.
        // Read first: an existing database takes no write lock here.
        let had: Option<Vec<u8>> = c
            .query_row("SELECT sealed FROM key_check WHERE id = 1", [], |r| {
                r.get(0)
            })
            .optional()?;
        if had.is_none() {
            let first = self.seal(KEY_CHECK_BOUND, "key_check");
            c.execute(
                "INSERT OR IGNORE INTO key_check (id, sealed) VALUES (1, ?1)",
                [first],
            )?;
        }
        let have: Vec<u8> = c.query_row("SELECT sealed FROM key_check WHERE id = 1", [], |r| {
            r.get(0)
        })?;
        let bound = match self.open_sealed(&have, "key_check") {
            Ok(v) if v == KEY_CHECK => false,
            Ok(v) if v == KEY_CHECK_BOUND => true,
            _ => return Err(DbError::WrongKey),
        };
        self.bound.store(bound, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }

    /// Every row carries its tag (`bind` ran, or the database was made
    /// bound).
    pub fn is_bound(&self) -> bool {
        self.bound.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The tag binding `text`, the readable part of row `key` of `table`,
    /// to this database's key.
    fn tag(&self, table: &str, key: &str, text: &str) -> Vec<u8> {
        self.seal(b"", &tag_aad(table, key, text))
    }

    /// The tag a write stores: none while the database is not bound, since
    /// an older dine put back until then rewrites rows without touching
    /// their tags, and a tag left behind would lock its row out.
    fn write_tag(&self, table: &str, key: &str, text: &str) -> Option<Vec<u8>> {
        self.is_bound().then(|| self.tag(table, key, text))
    }

    /// Whether `tag` binds `text`.
    fn tag_holds(&self, table: &str, key: &str, text: &str, tag: Option<&[u8]>) -> bool {
        tag.is_some_and(|t| {
            self.open_sealed(t, &tag_aad(table, key, text))
                .is_ok_and(|v| v.is_empty())
        })
    }

    /// Refuses `text` unless `tag` binds it, once the database is bound.
    /// Before, no tag is trusted (see `write_tag`), so none is checked.
    fn check_tag(&self, table: &str, key: &str, text: &str, tag: Option<&[u8]>) -> Result<()> {
        match !self.is_bound() || self.tag_holds(table, key, text, tag) {
            true => Ok(()),
            false => Err(DbError::Tampered(format!("{table} {key}"))),
        }
    }

    /// Tags every row as it is, then marks the database bound, so a row
    /// whose tag does not bind it is refused from then on. Run once a new
    /// build has outlived an update's health check (`state::seal_after`):
    /// an older build put back reads and writes the rows until then. A
    /// bound database is left as it is: binding again vouches for nothing.
    pub fn bind(&self) -> Result<()> {
        if self.is_bound() {
            return Ok(());
        }
        let mut conn = self.conn.lock().unwrap();
        let tx = write_tx(&mut conn)?;
        // Each row's readable part, with what it is bound to: a credential
        // to its sealed value, a Chrome profile to its sealed archive.
        let rows: Vec<(String, String, Vec<u8>)> = {
            let mut st = tx.prepare("SELECT name, meta, secret FROM credentials")?;
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<std::result::Result<_, _>>()?
        };
        for (name, meta, secret) in rows {
            tx.execute(
                "UPDATE credentials SET bound = ?2 WHERE name = ?1",
                params![
                    name,
                    self.tag("credentials", &name, &with_hash(&meta, &secret))
                ],
            )?;
        }
        let rows: Vec<(String, String)> = {
            let mut st = tx.prepare("SELECT name, body FROM documents")?;
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<std::result::Result<_, _>>()?
        };
        for (name, body) in rows {
            tx.execute(
                "UPDATE documents SET bound = ?2 WHERE name = ?1",
                params![name, self.tag("documents", &name, &body)],
            )?;
        }
        let rows: Vec<(String, String, Vec<u8>)> = {
            let mut st = tx.prepare("SELECT id, meta, data FROM chrome_profiles")?;
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<std::result::Result<_, _>>()?
        };
        for (id, meta, data) in rows {
            let hash = sha256_hex(&data);
            tx.execute(
                "UPDATE chrome_profiles SET data_hash = ?2, bound = ?3 WHERE id = ?1",
                params![
                    id,
                    hash,
                    self.tag("chrome_profiles", &id, &format!("{meta}\n{hash}"))
                ],
            )?;
        }
        tx.execute(
            "UPDATE key_check SET sealed = ?1 WHERE id = 1",
            [self.seal(KEY_CHECK_BOUND, "key_check")],
        )?;
        tx.commit()?;
        self.bound.store(true, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }

    /// Every row of a bound database whose tag does not bind it, as
    /// "table key": rows an older dine rewrote (it knows no tags), or rows
    /// changed outside dine. Each one is refused until `retag_stale`.
    pub fn stale_tags(&self) -> Result<Vec<String>> {
        Ok(self.tag_texts()?.into_iter().map(|r| r.what).collect())
    }

    /// Tags again every row `stale_tags` lists, so each opens as it now is:
    /// only for the owner, on the control plane, who knows an older dine
    /// wrote them (`dine state retag`). A credential whose sealed value
    /// does not open is left as it is. Returns the rows re-tagged.
    pub fn retag_stale(&self) -> Result<Vec<String>> {
        let stale = self.tag_texts()?;
        let conn = self.conn.lock().unwrap();
        let mut done = Vec::new();
        for r in stale {
            if r.table == "credentials"
                && self
                    .open_sealed(&r.sealed, &format!("credential:{}", r.key))
                    .is_err()
            {
                continue;
            }
            let tag = self.tag(r.table, &r.key, &r.text);
            match r.table {
                "credentials" => conn.execute(
                    "UPDATE credentials SET bound = ?2 WHERE name = ?1",
                    params![r.key, tag],
                )?,
                "documents" => conn.execute(
                    "UPDATE documents SET bound = ?2 WHERE name = ?1",
                    params![r.key, tag],
                )?,
                // The hash its tag binds, of the archive it now holds.
                _ => conn.execute(
                    "UPDATE chrome_profiles SET data_hash = ?2, bound = ?3 WHERE id = ?1",
                    params![r.key, r.text.rsplit('\n').next().unwrap_or_default(), tag],
                )?,
            };
            done.push(r.what);
        }
        Ok(done)
    }

    /// The rows whose tag does not bind them, with the text a tag binds;
    /// none while the database is not bound.
    fn tag_texts(&self) -> Result<Vec<Stale>> {
        if !self.is_bound() {
            return Ok(Vec::new());
        }
        let conn = self.conn.lock().unwrap();
        let mut rows: Vec<Stale> = Vec::new();
        type Cred = (String, String, Vec<u8>, Option<Vec<u8>>);
        let creds: Vec<Cred> = conn
            .prepare("SELECT name, meta, secret, bound FROM credentials ORDER BY name")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<std::result::Result<_, _>>()?;
        for (name, meta, secret, tag) in creds {
            let text = with_hash(&meta, &secret);
            if !self.tag_holds("credentials", &name, &text, tag.as_deref()) {
                rows.push(Stale::new("credentials", name, text, secret));
            }
        }
        type Doc = (String, String, Option<Vec<u8>>);
        let docs: Vec<Doc> = conn
            .prepare("SELECT name, body, bound FROM documents ORDER BY name")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<std::result::Result<_, _>>()?;
        for (name, body, tag) in docs {
            if !self.tag_holds("documents", &name, &body, tag.as_deref()) {
                rows.push(Stale::new("documents", name, body, Vec::new()));
            }
        }
        type Chrome = (String, String, Vec<u8>, Option<Vec<u8>>);
        let profiles: Vec<Chrome> = conn
            .prepare("SELECT id, meta, data, bound FROM chrome_profiles ORDER BY id")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<std::result::Result<_, _>>()?;
        for (id, meta, data, tag) in profiles {
            let text = format!("{meta}\n{}", sha256_hex(&data));
            if !self.tag_holds("chrome_profiles", &id, &text, tag.as_deref()) {
                rows.push(Stale::new("chrome_profiles", id, text, Vec::new()));
            }
        }
        Ok(rows)
    }

    /// `aad` binds the sealed bytes to where they are kept.
    fn seal(&self, plain: &[u8], aad: &str) -> Vec<u8> {
        let mut nonce = [0u8; 24];
        getrandom::fill(&mut nonce).expect("the OS random source works");
        let ct = self
            .cipher
            .encrypt(
                &XNonce::from(nonce),
                Payload {
                    msg: plain,
                    aad: aad.as_bytes(),
                },
            )
            .expect("sealing never fails");
        let mut out = Vec::with_capacity(1 + 24 + ct.len());
        out.push(1);
        out.extend_from_slice(&nonce);
        out.extend(ct);
        out
    }

    fn open_sealed(&self, sealed: &[u8], aad: &str) -> Result<Vec<u8>> {
        let bad = || DbError::Tampered(aad.to_owned());
        if sealed.len() < 25 || sealed[0] != 1 {
            return Err(bad());
        }
        let nonce: [u8; 24] = sealed[1..25].try_into().map_err(|_| bad())?;
        self.cipher
            .decrypt(
                &XNonce::from(nonce),
                Payload {
                    msg: &sealed[25..],
                    aad: aad.as_bytes(),
                },
            )
            .map_err(|_| bad())
    }

    // Credentials.

    pub fn credential_put(&self, c: &Credential) -> Result<()> {
        self.put_credential(&self.conn.lock().unwrap(), c)
    }

    fn put_credential(&self, conn: &Connection, c: &Credential) -> Result<()> {
        let secret = serde_json::to_vec(&CredentialSecret {
            value: c.value.clone(),
            oauth: c.oauth.clone(),
        })?;
        let meta = Credential {
            value: String::new(),
            oauth: None,
            ..c.clone()
        };
        let meta = serde_json::to_string(&meta)?;
        let sealed = self.seal(&secret, &format!("credential:{}", c.name));
        conn.execute(
            "INSERT INTO credentials (name, meta, secret, bound) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (name) DO UPDATE SET meta = excluded.meta, secret = excluded.secret,
             bound = excluded.bound",
            params![
                c.name,
                meta,
                sealed,
                self.write_tag("credentials", &c.name, &with_hash(&meta, &sealed))
            ],
        )?;
        Ok(())
    }

    fn join(
        &self,
        name: &str,
        meta: &str,
        secret: &[u8],
        tag: Option<&[u8]>,
    ) -> Result<Credential> {
        self.check_tag("credentials", name, &with_hash(meta, secret), tag)?;
        let mut c: Credential = serde_json::from_str(meta)?;
        let s: CredentialSecret =
            serde_json::from_slice(&self.open_sealed(secret, &format!("credential:{name}"))?)?;
        c.name = name.to_owned();
        c.value = s.value;
        c.oauth = s.oauth;
        Ok(c)
    }

    pub fn credential_get(&self, name: &str) -> Result<Option<Credential>> {
        self.get_credential(&self.conn.lock().unwrap(), name)
    }

    fn get_credential(&self, conn: &Connection, name: &str) -> Result<Option<Credential>> {
        let row: Option<(String, Vec<u8>, Option<Vec<u8>>)> = conn
            .query_row(
                "SELECT meta, secret, bound FROM credentials WHERE name = ?1",
                [name],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        row.map(|(m, s, t)| self.join(name, &m, &s, t.as_deref()))
            .transpose()
    }

    /// Every credential, by name.
    pub fn credentials(&self) -> Result<Vec<Credential>> {
        type Row = (String, String, Vec<u8>, Option<Vec<u8>>);
        let rows: Vec<Row> = {
            let conn = self.conn.lock().unwrap();
            let mut st =
                conn.prepare("SELECT name, meta, secret, bound FROM credentials ORDER BY name")?;
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                .collect::<std::result::Result<_, _>>()?
        };
        rows.iter()
            .map(|(n, m, s, t)| self.join(n, m, s, t.as_deref()))
            .collect()
    }

    pub fn credential_remove(&self, name: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        Ok(conn.execute("DELETE FROM credentials WHERE name = ?1", [name])? > 0)
    }

    // Other secrets, by name: the SMTP password, connector clients.

    pub fn secret_put(&self, name: &str, value: &str) -> Result<()> {
        self.put_secret(&self.conn.lock().unwrap(), name, value)
    }

    fn put_secret(&self, conn: &Connection, name: &str, value: &str) -> Result<()> {
        let sealed = self.seal(value.as_bytes(), &format!("secret:{name}"));
        conn.execute(
            "INSERT INTO secrets (name, secret) VALUES (?1, ?2)
             ON CONFLICT (name) DO UPDATE SET secret = excluded.secret",
            params![name, sealed],
        )?;
        Ok(())
    }

    pub fn secret_get(&self, name: &str) -> Result<Option<String>> {
        self.get_secret(&self.conn.lock().unwrap(), name)
    }

    fn get_secret(&self, conn: &Connection, name: &str) -> Result<Option<String>> {
        let sealed: Option<Vec<u8>> = conn
            .query_row("SELECT secret FROM secrets WHERE name = ?1", [name], |r| {
                r.get(0)
            })
            .optional()?;
        sealed
            .map(|s| {
                let plain = self.open_sealed(&s, &format!("secret:{name}"))?;
                String::from_utf8(plain).map_err(|_| DbError::Tampered(name.to_owned()))
            })
            .transpose()
    }

    pub fn secret_remove(&self, name: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM secrets WHERE name = ?1", [name])?;
        Ok(())
    }

    // Chrome profiles: what anyone sees of one readable, its archive sealed.

    /// Every Chrome profile, by id, without its archive.
    pub fn chrome_profiles(&self) -> Result<Vec<(String, ChromeProfile)>> {
        let conn = self.conn.lock().unwrap();
        let mut st =
            conn.prepare("SELECT id, meta, data_hash, bound FROM chrome_profiles ORDER BY id")?;
        type Row = (String, String, Option<String>, Option<Vec<u8>>);
        let rows: Vec<Row> = st
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<std::result::Result<_, _>>()?;
        rows.into_iter()
            .map(|(id, m, h, t)| {
                self.check_chrome(&id, &m, h.as_deref(), t.as_deref())?;
                Ok((id, serde_json::from_str(&m)?))
            })
            .collect()
    }

    /// Profile `id`'s archive, opened.
    pub fn chrome_profile_archive(&self, id: &str) -> Result<Option<Vec<u8>>> {
        self.get_chrome_archive(&self.conn.lock().unwrap(), id)
    }

    /// Refuses profile `id`'s meta unless its tag binds it to the archive
    /// whose hash is `hash`.
    fn check_chrome(
        &self,
        id: &str,
        meta: &str,
        hash: Option<&str>,
        tag: Option<&[u8]>,
    ) -> Result<()> {
        self.check_tag(
            "chrome_profiles",
            id,
            &format!("{meta}\n{}", hash.unwrap_or_default()),
            tag,
        )
    }

    fn get_chrome_archive(&self, conn: &Connection, id: &str) -> Result<Option<Vec<u8>>> {
        type Row = (String, Vec<u8>, Option<String>, Option<Vec<u8>>);
        let row: Option<Row> = conn
            .query_row(
                "SELECT meta, data, data_hash, bound FROM chrome_profiles WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((meta, data, hash, tag)) = row else {
            return Ok(None);
        };
        self.check_chrome(id, &meta, hash.as_deref(), tag.as_deref())?;
        if hash.as_deref().is_some_and(|h| h != sha256_hex(&data)) {
            return Err(DbError::Tampered(format!("chrome_profiles {id}")));
        }
        self.open_sealed(&data, &format!("chrome-profile:{id}"))
            .map(Some)
    }

    /// Sets profile `id`; `archive` `None` keeps the one it has.
    pub fn chrome_profile_put(
        &self,
        id: &str,
        meta: &ChromeProfile,
        archive: Option<&[u8]>,
    ) -> Result<()> {
        self.put_chrome(&self.conn.lock().unwrap(), id, meta, archive)
    }

    fn put_chrome(
        &self,
        conn: &Connection,
        id: &str,
        meta: &ChromeProfile,
        archive: Option<&[u8]>,
    ) -> Result<()> {
        let meta = serde_json::to_string(meta)?;
        match archive {
            Some(a) => {
                let sealed = self.seal(a, &format!("chrome-profile:{id}"));
                let hash = sha256_hex(&sealed);
                let tag = self.write_tag("chrome_profiles", id, &format!("{meta}\n{hash}"));
                conn.execute(
                    "INSERT INTO chrome_profiles (id, meta, data, data_hash, bound)
                     VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT (id) DO UPDATE SET meta = excluded.meta, data = excluded.data,
                     data_hash = excluded.data_hash, bound = excluded.bound",
                    params![id, meta, sealed, hash, tag],
                )?;
            }
            None => {
                // The archive it has, checked, so the new tag binds it again.
                let data: Option<Vec<u8>> = conn
                    .query_row(
                        "SELECT data FROM chrome_profiles WHERE id = ?1",
                        [id],
                        |r| r.get(0),
                    )
                    .optional()?;
                let Some(data) = data else { return Ok(()) };
                self.get_chrome_archive(conn, id)?;
                let hash = sha256_hex(&data);
                let tag = self.write_tag("chrome_profiles", id, &format!("{meta}\n{hash}"));
                conn.execute(
                    "UPDATE chrome_profiles SET meta = ?2, data_hash = ?3, bound = ?4 WHERE id = ?1",
                    params![id, meta, hash, tag],
                )?;
            }
        }
        Ok(())
    }

    pub fn chrome_profile_remove(&self, id: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        Ok(conn.execute("DELETE FROM chrome_profiles WHERE id = ?1", [id])? > 0)
    }

    /// Records that a sandbox's Chrome started with profile `profile` (an id).
    pub fn chrome_use_start(&self, profile: &str, u: &ProfileUse) -> Result<()> {
        put_chrome_use(&self.conn.lock().unwrap(), profile, u)
    }

    /// Ends `workspace`'s open use of profile `profile` (an id), if it has one.
    pub fn chrome_use_end(
        &self,
        profile: &str,
        workspace: &str,
        at_ms: u64,
        saved: bool,
    ) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let open: Vec<(i64, String)> = {
            let mut st = conn.prepare(
                "SELECT id, body FROM chrome_profile_uses WHERE workspace = ?1 AND profile = ?2",
            )?;
            st.query_map([workspace, profile], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<std::result::Result<_, _>>()?
        };
        for (id, body) in open {
            let mut u: ProfileUse = serde_json::from_str(&body)?;
            if u.ended_ms.is_none() {
                u.ended_ms = Some(at_ms);
                u.saved = saved;
                conn.execute(
                    "UPDATE chrome_profile_uses SET body = ?2 WHERE id = ?1",
                    params![id, serde_json::to_string(&u)?],
                )?;
            }
        }
        Ok(())
    }

    /// The uses of profile `profile` (an id), newest first.
    pub fn chrome_uses(&self, profile: &str) -> Result<Vec<ProfileUse>> {
        let conn = self.conn.lock().unwrap();
        let mut st = conn.prepare(
            "SELECT body FROM chrome_profile_uses WHERE profile = ?1 ORDER BY id DESC LIMIT 200",
        )?;
        let rows: Vec<String> = st
            .query_map([profile], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?;
        rows.iter().map(|b| Ok(serde_json::from_str(b)?)).collect()
    }

    // Documents: the profile and the fleet's settings, one JSON each.

    pub fn doc_get<T: DeserializeOwned>(&self, name: &str) -> Result<Option<T>> {
        self.get_doc(&self.conn.lock().unwrap(), name)
    }

    pub fn doc_put<T: Serialize>(&self, name: &str, v: &T) -> Result<()> {
        self.put_doc(&self.conn.lock().unwrap(), name, v)
    }

    // Blobs: the profile's file contents, by SHA-256.

    pub fn blob_put(&self, bytes: &[u8]) -> Result<FileRef> {
        put_blob(&self.conn.lock().unwrap(), bytes)
    }

    pub fn blob_get(&self, sha256: &str) -> Result<Option<Vec<u8>>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row("SELECT data FROM blobs WHERE sha256 = ?1", [sha256], |r| {
                r.get(0)
            })
            .optional()?)
    }

    pub fn blob_has(&self, sha256: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row(
                "SELECT 1 FROM blobs WHERE sha256 = ?1",
                [sha256],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Drops blobs not in `keep` that were added more than `age_ms` ago.
    pub fn blob_prune(&self, keep: &std::collections::BTreeSet<String>, age_ms: u64) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = write_tx(&mut conn)?;
        let old: Vec<String> = {
            let mut st = tx.prepare("SELECT sha256 FROM blobs WHERE added_ms < ?1")?;
            st.query_map([now_ms().saturating_sub(age_ms) as i64], |r| r.get(0))?
                .collect::<std::result::Result<_, _>>()?
        };
        for sha in old.iter().filter(|s| !keep.contains(*s)) {
            tx.execute("DELETE FROM blobs WHERE sha256 = ?1", [sha])?;
        }
        tx.commit()?;
        Ok(())
    }

    // Schedules, their runs and custom agent definitions.

    pub fn schedules_load(&self) -> Result<ScheduleSync> {
        load_schedules(&self.conn.lock().unwrap())
    }

    /// Replaces every schedule, run and definition with `g`'s, in one
    /// transaction.
    pub fn schedules_save(&self, g: &ScheduleSync) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = write_tx(&mut conn)?;
        save_schedules(&tx, g)?;
        tx.commit()?;
        Ok(())
    }

    /// The name of every secret.
    pub fn secret_names(&self) -> Result<Vec<String>> {
        names(
            &self.conn.lock().unwrap(),
            "SELECT name FROM secrets ORDER BY name",
        )
    }

    /// The name of every document.
    pub fn doc_names(&self) -> Result<Vec<String>> {
        names(
            &self.conn.lock().unwrap(),
            "SELECT name FROM documents ORDER BY name",
        )
    }

    /// Writes a copy of the whole database to the new file `path` (mode
    /// 0600), consistent as of one moment. Its secrets stay sealed.
    pub fn backup_into(&self, path: &Path) -> Result<()> {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        let conn = self.conn.lock().unwrap();
        conn.execute("VACUUM INTO ?1", [path.to_string_lossy()])?;
        Ok(())
    }

    // Imports of other machines' old state, and what conflicted.

    /// Whether `machine`'s state was imported already.
    pub fn imported(&self, machine: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row(
                "SELECT 1 FROM imports WHERE machine = ?1",
                [machine],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Runs `f` in one transaction with an `Import` handle, and records the
    /// import of `machine` (named `name`) with `summary` when `f` succeeds.
    pub fn import<T>(
        &self,
        machine: &str,
        name: &str,
        f: impl FnOnce(&mut Import<'_>) -> Result<(T, String)>,
    ) -> Result<T> {
        let mut conn = self.conn.lock().unwrap();
        let tx = write_tx(&mut conn)?;
        tx.execute(
            "INSERT INTO imports (machine, name, at_ms, summary) VALUES (?1, ?2, ?3, '')",
            params![machine, name, now_ms() as i64],
        )?;
        let mut im = Import {
            db: self,
            tx: &tx,
            machine,
        };
        let (out, summary) = f(&mut im)?;
        tx.execute(
            "UPDATE imports SET summary = ?2 WHERE machine = ?1",
            params![machine, summary],
        )?;
        tx.commit()?;
        Ok(out)
    }

    /// Machines whose state was imported but who were not yet told to
    /// delete their copy.
    pub fn imports_not_dropped(&self) -> Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        let mut st = conn.prepare("SELECT machine FROM imports WHERE dropped = 0")?;
        Ok(st
            .query_map([], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?)
    }

    pub fn mark_dropped(&self, machine: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE imports SET dropped = 1 WHERE machine = ?1",
            [machine],
        )?;
        Ok(())
    }

    pub fn conflicts(&self) -> Result<Vec<Conflict>> {
        let conn = self.conn.lock().unwrap();
        let mut st = conn.prepare(
            "SELECT id, machine, kind, name, kept_as, detail, at_ms FROM conflicts ORDER BY id",
        )?;
        let out = st
            .query_map([], |r| {
                Ok(Conflict {
                    id: r.get(0)?,
                    machine: r.get(1)?,
                    kind: r.get(2)?,
                    name: r.get(3)?,
                    kept_as: r.get(4)?,
                    detail: r.get(5)?,
                    at_ms: r.get::<_, i64>(6)? as u64,
                })
            })?
            .collect::<std::result::Result<_, _>>()?;
        Ok(out)
    }

    /// Forgets conflict `id`, once the person has looked at it.
    pub fn conflict_dismiss(&self, id: i64) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        Ok(conn.execute("DELETE FROM conflicts WHERE id = ?1", [id])? > 0)
    }
}

/// Writes of one import, inside its transaction.
pub struct Import<'a> {
    db: &'a Db,
    tx: &'a rusqlite::Transaction<'a>,
    machine: &'a str,
}

impl Import<'_> {
    pub fn credential_get(&self, name: &str) -> Result<Option<Credential>> {
        self.db.get_credential(self.tx, name)
    }

    pub fn credential_put(&self, c: &Credential) -> Result<()> {
        self.db.put_credential(self.tx, c)
    }

    pub fn secret_get(&self, name: &str) -> Result<Option<String>> {
        self.db.get_secret(self.tx, name)
    }

    pub fn secret_put(&self, name: &str, value: &str) -> Result<()> {
        self.db.put_secret(self.tx, name, value)
    }

    pub fn doc_get<T: DeserializeOwned>(&self, name: &str) -> Result<Option<T>> {
        self.db.get_doc(self.tx, name)
    }

    pub fn doc_put<T: Serialize>(&self, name: &str, v: &T) -> Result<()> {
        self.db.put_doc(self.tx, name, v)
    }

    pub fn blob_put(&self, bytes: &[u8]) -> Result<FileRef> {
        put_blob(self.tx, bytes)
    }

    pub fn blob_has(&self, sha256: &str) -> Result<bool> {
        Ok(self
            .tx
            .query_row(
                "SELECT 1 FROM blobs WHERE sha256 = ?1",
                [sha256],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    pub fn schedules_load(&self) -> Result<ScheduleSync> {
        load_schedules(self.tx)
    }

    pub fn schedules_save(&self, g: &ScheduleSync) -> Result<()> {
        save_schedules(self.tx, g)
    }

    /// Chrome profile `id`, what anyone sees of it and its archive opened.
    pub fn chrome_get(&self, id: &str) -> Result<Option<(ChromeProfile, Vec<u8>)>> {
        let meta: Option<String> = self
            .tx
            .query_row(
                "SELECT meta FROM chrome_profiles WHERE id = ?1",
                [id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(meta) = meta else {
            return Ok(None);
        };
        // Checks the meta's tag and the archive's hash.
        let archive = self
            .db
            .get_chrome_archive(self.tx, id)?
            .ok_or_else(|| DbError::Tampered(id.to_owned()))?;
        Ok(Some((serde_json::from_str(&meta)?, archive)))
    }

    pub fn chrome_put(&self, id: &str, meta: &ChromeProfile, archive: &[u8]) -> Result<()> {
        self.db.put_chrome(self.tx, id, meta, Some(archive))
    }

    pub fn chrome_use_put(&self, profile: &str, u: &ProfileUse) -> Result<()> {
        put_chrome_use(self.tx, profile, u)
    }

    pub fn conflict(&self, kind: &str, name: &str, kept_as: &str, detail: &str) -> Result<()> {
        self.tx.execute(
            "INSERT INTO conflicts (machine, kind, name, kept_as, detail, at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![self.machine, kind, name, kept_as, detail, now_ms() as i64],
        )?;
        Ok(())
    }
}

fn put_chrome_use(conn: &Connection, profile: &str, u: &ProfileUse) -> Result<()> {
    conn.execute(
        "INSERT INTO chrome_profile_uses (profile, workspace, body) VALUES (?1, ?2, ?3)",
        params![profile, u.workspace.to_string(), serde_json::to_string(u)?],
    )?;
    Ok(())
}

fn names(conn: &Connection, sql: &str) -> Result<Vec<String>> {
    let mut st = conn.prepare(sql)?;
    Ok(st
        .query_map([], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?)
}

fn load_schedules(conn: &Connection) -> Result<ScheduleSync> {
    fn all<T: DeserializeOwned>(c: &Connection, sql: &str) -> Result<Vec<T>> {
        let mut st = c.prepare(sql)?;
        let bodies: Vec<String> = st
            .query_map([], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?;
        Ok(bodies
            .iter()
            .map(|b| serde_json::from_str(b))
            .collect::<std::result::Result<_, _>>()?)
    }
    Ok(ScheduleSync {
        schedules: all(conn, "SELECT body FROM schedules ORDER BY id")?,
        runs: all(conn, "SELECT body FROM runs ORDER BY created_ms, id")?,
        agents: all(conn, "SELECT body FROM agent_defs ORDER BY id")?,
        rooms: Default::default(),
    })
}

/// Call inside a transaction.
fn save_schedules(conn: &Connection, g: &ScheduleSync) -> Result<()> {
    conn.execute("DELETE FROM schedules", [])?;
    conn.execute("DELETE FROM runs", [])?;
    conn.execute("DELETE FROM agent_defs", [])?;
    for s in &g.schedules {
        conn.execute(
            "INSERT OR REPLACE INTO schedules (id, body) VALUES (?1, ?2)",
            params![s.id, serde_json::to_string(s)?],
        )?;
    }
    for r in &g.runs {
        conn.execute(
            "INSERT OR REPLACE INTO runs (id, schedule, created_ms, body) VALUES (?1, ?2, ?3, ?4)",
            params![
                r.id,
                r.schedule,
                r.created_ms as i64,
                serde_json::to_string(r)?
            ],
        )?;
    }
    for d in &g.agents {
        conn.execute(
            "INSERT OR REPLACE INTO agent_defs (id, body) VALUES (?1, ?2)",
            params![d.id, serde_json::to_string(d)?],
        )?;
    }
    Ok(())
}

impl Db {
    fn get_doc<T: DeserializeOwned>(&self, conn: &Connection, name: &str) -> Result<Option<T>> {
        let row: Option<(String, Option<Vec<u8>>)> = conn
            .query_row(
                "SELECT body, bound FROM documents WHERE name = ?1",
                [name],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((body, tag)) = row else {
            return Ok(None);
        };
        self.check_tag("documents", name, &body, tag.as_deref())?;
        Ok(Some(serde_json::from_str(&body)?))
    }

    fn put_doc<T: Serialize>(&self, conn: &Connection, name: &str, v: &T) -> Result<()> {
        let body = serde_json::to_string(v)?;
        conn.execute(
            "INSERT INTO documents (name, body, updated_ms, bound) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (name) DO UPDATE SET body = excluded.body,
             updated_ms = excluded.updated_ms, bound = excluded.bound",
            params![
                name,
                body,
                now_ms() as i64,
                self.write_tag("documents", name, &body)
            ],
        )?;
        Ok(())
    }
}

fn put_blob(conn: &Connection, bytes: &[u8]) -> Result<FileRef> {
    let f = FileRef::of(bytes);
    conn.execute(
        "INSERT INTO blobs (sha256, data, added_ms) VALUES (?1, ?2, ?3)
         ON CONFLICT (sha256) DO UPDATE SET added_ms = excluded.added_ms",
        params![f.sha256, bytes, now_ms() as i64],
    )?;
    Ok(f)
}

/// A transaction that writes: it takes the write lock as it begins, so
/// another process writing makes it wait (the busy timeout), never fail.
/// A deferred one that read first could not upgrade to writing while
/// another connection wrote, and failed at once with "database is locked".
pub(super) fn write_tx(conn: &mut Connection) -> rusqlite::Result<rusqlite::Transaction<'_>> {
    conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
}

fn migrate(conn: &mut Connection) -> Result<()> {
    let tx = write_tx(conn)?;
    let have: u32 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
    for (i, sql) in MIGRATIONS.iter().enumerate().skip(have as usize) {
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", (i + 1) as u32)?;
    }
    tx.commit()?;
    Ok(())
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// What a row's tag is sealed over: the table, the row's key (its length
/// first, so no key and text can be read as another's) and its text.
fn tag_aad(table: &str, key: &str, text: &str) -> String {
    format!("bound:{table}:{}:{key}\n{text}", key.len())
}

fn sha256_hex(b: &[u8]) -> String {
    use sha2::Digest;
    data_encoding::HEXLOWER.encode(&sha2::Sha256::digest(b))
}

/// A credential's meta with the hash of its sealed value: the tag binds
/// the two, so an older meta cannot be put back beside a newer value.
/// A row whose tag does not bind it (`Db::stale_tags`).
struct Stale {
    table: &'static str,
    key: String,
    /// What its tag binds.
    text: String,
    /// A credential's sealed value.
    sealed: Vec<u8>,
    what: String,
}

impl Stale {
    fn new(table: &'static str, key: String, text: String, sealed: Vec<u8>) -> Stale {
        let what = format!("{table} {key}");
        Stale {
            table,
            key,
            text,
            sealed,
            what,
        }
    }
}

fn with_hash(meta: &str, sealed: &[u8]) -> String {
    format!("{meta}\n{}", sha256_hex(sealed))
}

#[cfg(test)]
mod open_tests {
    use super::*;

    /// Several openers of one new database at once (dined starting while
    /// a CLI writes a credential) all open it, each waiting its turn.
    /// Before, the migration read the schema version and then wrote in one
    /// deferred transaction: an opener whose read came before another's
    /// write could not upgrade to writing and failed at once with
    /// "database is locked", whatever the busy timeout (dined exited at
    /// startup in handoff_http's test).
    #[test]
    fn openers_of_one_new_database_at_once_all_open_it() {
        let dir = std::env::temp_dir().join(format!("dine-db-open-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for round in 0..20 {
            let path = dir.join(format!("state-{round}.db"));
            let start = std::sync::Arc::new(std::sync::Barrier::new(8));
            let openers: Vec<_> = (0..8)
                .map(|_| {
                    let (path, start) = (path.clone(), start.clone());
                    std::thread::spawn(move || {
                        start.wait();
                        Db::open(&path, Key([7; 32])).map(drop)
                    })
                })
                .collect();
            for o in openers {
                if let Err(e) = o.join().unwrap() {
                    panic!("round {round}: {e}");
                }
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
