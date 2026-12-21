//! A Chrome profile's sign-ins as dine keeps them: the files of Chrome's
//! user-data directory that hold cookies and local storage, as one tar.
//!
//! Every archive is read here before it is kept or unpacked into a
//! sandbox, and written again from what was read: only regular files under
//! `KEPT`, with plain relative names, so unpacking it cannot reach outside
//! the profile's directory.
//!
//! Chrome in a sandbox runs with `--password-store=basic`, which seals each
//! cookie value with one fixed key (Chromium's `os_crypt` on Linux without a
//! keyring: "v10", AES-128-CBC). A cookie from a computer whose Chrome used
//! its keychain does not open with that key; `Summary` counts those apart,
//! so the person is told which sites will not be signed in.

use crate::cookie_jar::{Cookie, SameSite};
use aes_gcm::aes::Aes128;
use aes_gcm::aes::cipher::{BlockDecrypt, KeyInit, generic_array::GenericArray};
use sha2::{Digest, Sha256};

/// The most a profile may hold. It travels in one message, base64 in JSON.
pub const MAX_SIZE: usize = 2 << 20;

/// The Cookies database, relative to the user-data directory.
pub const COOKIES: &str = "Default/Cookies";
/// Local storage: every file under it.
const LOCAL_STORAGE: &str = "Default/Local Storage/";
/// Chrome's lock and log files there are its own, not session state.
const SKIPPED: &[&str] = &["LOCK", "LOG", "LOG.old"];

/// What a guest archives of a user-data directory, for `tar -c`.
pub const GUEST_PATHS: &[&str] = &["Default/Cookies", "Default/Local Storage"];

/// PBKDF2-HMAC-SHA1("peanuts", "saltysalt", 1 iteration, 16 bytes): the key
/// Chromium on Linux seals "v10" cookies with when it has no keyring.
const BASIC_KEY: [u8; 16] = [
    0xfd, 0x62, 0x1f, 0xe5, 0xa2, 0xb4, 0x02, 0x53, 0x9d, 0xfa, 0x14, 0x7c, 0xa9, 0x27, 0x27, 0x78,
];

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ArchiveError {
    #[error("this is not a tar archive of a Chrome profile")]
    NotTar,
    #[error("the archive holds {0}, which is not a plain file inside the profile")]
    Unsafe(String),
    #[error(
        "the archive has no {COOKIES}: pick the profile's own folder, the one that holds Default"
    )]
    NoCookies,
    #[error("{COOKIES} is not a Chrome cookie database")]
    BadCookies,
    #[error(
        "the profile's cookies and local storage come to {0} bytes, more than the {MAX_SIZE} a profile holds"
    )]
    TooBig(usize),
    #[error("{0}")]
    Read(String),
}

/// A checked profile: its files by path, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Archive {
    files: Vec<(String, Vec<u8>)>,
}

/// What a profile holds, readable without its secrets.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Summary {
    pub sites: Vec<String>,
    pub cookies: u32,
    pub locked_cookies: u32,
}

fn kept(path: &str) -> bool {
    if path == COOKIES {
        return true;
    }
    path.strip_prefix(LOCAL_STORAGE).is_some_and(|rest| {
        let base = rest.rsplit('/').next().unwrap_or(rest);
        !rest.is_empty() && !SKIPPED.contains(&base)
    })
}

/// A relative path of plain parts: no `..`, `.`, empty parts or leading `/`.
fn plain(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && path
            .split('/')
            .all(|p| !p.is_empty() && p != "." && p != "..")
        && !path.chars().any(char::is_control)
}

fn octal(field: &[u8]) -> Option<u64> {
    let s = std::str::from_utf8(field).ok()?;
    let s = s.trim_matches(|c: char| c == '\0' || c == ' ');
    if s.is_empty() {
        return Some(0);
    }
    u64::from_str_radix(s, 8).ok()
}

fn cstr(field: &[u8]) -> Option<&str> {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    std::str::from_utf8(&field[..end]).ok()
}

impl Archive {
    /// Reads a tar (ustar or GNU) of a user-data directory. Files outside
    /// `KEPT` are left out; links, devices and names that climb out are
    /// refused. A leading `./` on names is dropped.
    pub fn parse(tar: &[u8]) -> Result<Archive, ArchiveError> {
        let mut files = Vec::new();
        let mut total = 0usize;
        let mut at = 0usize;
        loop {
            let h = tar.get(at..at + 512).ok_or(ArchiveError::NotTar)?;
            if h.iter().all(|&b| b == 0) {
                break;
            }
            let sum = octal(&h[148..156]).ok_or(ArchiveError::NotTar)?;
            let mine: u64 = h
                .iter()
                .enumerate()
                .map(|(i, &b)| {
                    if (148..156).contains(&i) {
                        32
                    } else {
                        b as u64
                    }
                })
                .sum();
            if sum != mine || &h[257..262] != b"ustar" {
                return Err(ArchiveError::NotTar);
            }
            let name = cstr(&h[0..100]).ok_or(ArchiveError::NotTar)?;
            let prefix = cstr(&h[345..500]).unwrap_or("");
            let full = match prefix.is_empty() || &h[257..263] != b"ustar\0" {
                true => name.to_owned(),
                false => format!("{prefix}/{name}"),
            };
            let path = full.strip_prefix("./").unwrap_or(&full);
            let path = path.trim_end_matches('/');
            let size = octal(&h[124..136]).ok_or(ArchiveError::NotTar)? as usize;
            let body = at + 512;
            let next = body
                .checked_add(size.div_ceil(512) * 512)
                .ok_or(ArchiveError::NotTar)?;
            let data = tar.get(body..body + size).ok_or(ArchiveError::NotTar)?;
            match h[156] {
                b'5' if path.is_empty() || plain(path) => {}
                b'0' | 0 if plain(path) => {
                    if kept(path) {
                        total += size;
                        if total > MAX_SIZE {
                            return Err(ArchiveError::TooBig(total));
                        }
                        files.push((path.to_owned(), data.to_vec()));
                    }
                }
                _ => return Err(ArchiveError::Unsafe(full.clone())),
            }
            at = next;
        }
        let a = Archive { files };
        if a.file(COOKIES).is_none() {
            return Err(ArchiveError::NoCookies);
        }
        a.summary()?;
        Ok(a)
    }

    /// A Chrome profile folder: Chrome's user-data directory (the one
    /// holding `Default`) or its `Default` folder itself. Only the files an
    /// archive keeps are read; links are not followed.
    pub fn from_dir(dir: &std::path::Path) -> Result<Archive, ArchiveError> {
        let root = match dir.join("Cookies").is_file() {
            true => dir.to_path_buf(),
            false => dir.join("Default"),
        };
        let read = |e: std::io::Error, p: &std::path::Path| {
            ArchiveError::Read(format!("reading {}: {e}", p.display()))
        };
        let mut files = Vec::new();
        let cookies = root.join("Cookies");
        if !cookies.is_file() {
            return Err(ArchiveError::NoCookies);
        }
        files.push((
            COOKIES.to_owned(),
            std::fs::read(&cookies).map_err(|e| read(e, &cookies))?,
        ));
        let mut todo = vec![(
            root.join("Local Storage"),
            LOCAL_STORAGE.trim_end_matches('/').to_owned(),
        )];
        while let Some((d, rel)) = todo.pop() {
            let Ok(entries) = std::fs::read_dir(&d) else {
                continue;
            };
            let mut entries: Vec<_> = entries.flatten().collect();
            entries.sort_by_key(|e| e.file_name());
            for e in entries {
                let name = e.file_name().to_string_lossy().into_owned();
                let path = format!("{rel}/{name}");
                let t = e.file_type().map_err(|er| read(er, &e.path()))?;
                if t.is_dir() {
                    todo.push((e.path(), path));
                } else if t.is_file() && kept(&path) {
                    files.push((
                        path,
                        std::fs::read(e.path()).map_err(|er| read(er, &e.path()))?,
                    ));
                }
            }
        }
        // Checked as any archive is.
        Archive::parse(&Archive { files }.to_tar())
    }

    fn file(&self, path: &str) -> Option<&[u8]> {
        self.files
            .iter()
            .find(|(p, _)| p == path)
            .map(|(_, d)| d.as_slice())
    }

    pub fn size(&self) -> u64 {
        self.files.iter().map(|(_, d)| d.len() as u64).sum()
    }

    /// The archive written again as a plain ustar of its checked files.
    pub fn to_tar(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for (path, data) in &self.files {
            let mut h = [0u8; 512];
            let (prefix, name) = match path.len() {
                0..=100 => ("", path.as_str()),
                _ => path.rsplit_once('/').unwrap_or(("", path)),
            };
            h[..name.len().min(100)].copy_from_slice(&name.as_bytes()[..name.len().min(100)]);
            h[100..107].copy_from_slice(b"0000600");
            h[108..115].copy_from_slice(b"0000000");
            h[116..123].copy_from_slice(b"0000000");
            h[124..135].copy_from_slice(format!("{:011o}", data.len()).as_bytes());
            h[136..147].copy_from_slice(b"00000000000");
            h[156] = b'0';
            h[257..263].copy_from_slice(b"ustar\0");
            h[263..265].copy_from_slice(b"00");
            h[345..345 + prefix.len().min(155)]
                .copy_from_slice(&prefix.as_bytes()[..prefix.len().min(155)]);
            h[148..156].copy_from_slice(b"        ");
            let sum: u32 = h.iter().map(|&b| b as u32).sum();
            h[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
            out.extend_from_slice(&h);
            out.extend_from_slice(data);
            out.resize(out.len().div_ceil(512) * 512, 0);
        }
        out.resize(out.len() + 1024, 0);
        out
    }

    /// The sites its usable cookies are for, and how many cookies it has.
    pub fn summary(&self) -> Result<Summary, ArchiveError> {
        let db = self.file(COOKIES).ok_or(ArchiveError::NoCookies)?;
        let rows = cookie_rows(db).map_err(|_| ArchiveError::BadCookies)?;
        let mut s = Summary::default();
        for (host, value, enc) in rows.cookies {
            s.cookies += 1;
            if value.is_empty() && !opens(&enc, &host, rows.hashed) {
                s.locked_cookies += 1;
                continue;
            }
            let site = host.trim_start_matches('.').to_ascii_lowercase();
            if !site.is_empty() && !s.sites.contains(&site) {
                s.sites.push(site);
            }
        }
        s.sites.sort();
        Ok(s)
    }
}

struct Rows {
    cookies: Vec<(String, String, Vec<u8>)>,
    /// Version 24 on: each value starts with the SHA-256 of its host.
    hashed: bool,
}

fn cookie_rows(db: &[u8]) -> rusqlite::Result<Rows> {
    let c = open_db(db)?;
    let hashed = hashed_values(&c);
    let mut bytes = Budget::default();
    let mut st = c.prepare("SELECT host_key, value, encrypted_value FROM cookies")?;
    let cookies = st
        .query_map([], |r| {
            let row: (String, String, Vec<u8>) = (r.get(0)?, r.get(1)?, r.get(2)?);
            bytes.take(row.0.len() + row.1.len() + row.2.len())?;
            Ok(row)
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(Rows { cookies, hashed })
}

/// Whether a sandbox's Chrome can open this sealed cookie value.
fn opens(enc: &[u8], host: &str, hashed: bool) -> bool {
    open_basic(enc, host, hashed).is_some()
}

/// The value of a cookie sealed with the basic key, if it opens.
fn open_basic(enc: &[u8], host: &str, hashed: bool) -> Option<Vec<u8>> {
    let ct = enc.strip_prefix(b"v10")?;
    if ct.is_empty() || ct.len() % 16 != 0 {
        return None;
    }
    let cipher = Aes128::new(GenericArray::from_slice(&BASIC_KEY));
    let mut prev = [b' '; 16];
    let mut plain = Vec::with_capacity(ct.len());
    for block in ct.chunks(16) {
        let mut b = GenericArray::clone_from_slice(block);
        cipher.decrypt_block(&mut b);
        plain.extend(b.iter().zip(prev).map(|(x, p)| x ^ p));
        prev.copy_from_slice(block);
    }
    let pad = *plain.last().unwrap() as usize;
    if pad == 0
        || pad > 16
        || !plain[plain.len() - pad..]
            .iter()
            .all(|&b| b as usize == pad)
    {
        return None;
    }
    plain.truncate(plain.len() - pad);
    if !hashed {
        return Some(plain);
    }
    let hash = Sha256::digest(host.as_bytes());
    plain
        .starts_with(&hash)
        .then(|| plain[hash.len()..].to_vec())
}

/// Chrome keeps times as microseconds since 1601.
const CHROME_EPOCH: i64 = 11_644_473_600;

fn chrome_time(unix: i64) -> i64 {
    (unix + CHROME_EPOCH) * 1_000_000
}

fn unix_time(chrome: i64) -> i64 {
    chrome / 1_000_000 - CHROME_EPOCH
}

fn same_site_code(s: SameSite) -> i64 {
    match s {
        SameSite::Unspecified => -1,
        SameSite::None => 0,
        SameSite::Lax => 1,
        SameSite::Strict => 2,
    }
}

/// The most cookies a database may hold: Chrome itself keeps 3,300.
const MAX_COOKIES: i64 = 10_000;
/// The most bytes one value may have: a cookie's name and value come to
/// 4 KiB at most, a whole row of Chrome's to a few KiB more.
const MAX_VALUE: i32 = 64 << 10;
/// The most bytes of cookies read out of one database.
const MAX_READ: usize = 2 * MAX_SIZE;
/// SQLite's virtual machine steps one database may take, all its
/// statements together, counted in thousands: a full database as Chrome
/// writes it takes a small part of this.
const MAX_STEPS: u32 = 50_000;

/// Bytes read so far, refused past `MAX_READ`.
#[derive(Default)]
struct Budget(usize);

impl Budget {
    fn take(&mut self, n: usize) -> rusqlite::Result<()> {
        self.0 += n;
        match self.0 > MAX_READ {
            true => Err(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_TOOBIG),
                Some("the cookie database holds too much".into()),
            )),
            false => Ok(()),
        }
    }
}

/// A cookie database to read, made safe to query first. A guest writes
/// its Chrome's database and the host reads it, so nothing in it may run
/// or allocate without bound: SQLite is told not to trust its schema, to
/// refuse values past `MAX_VALUE` and to stop past `MAX_STEPS`, and the
/// database must hold only Chrome's two tables, `cookies` and `meta`, with
/// their indexes: no view, no trigger, no other table, no column computed
/// when read, at most `MAX_COOKIES` cookies. Each value read is then one
/// stored in the database, whose size an archive caps.
///
/// Some of SQLite's work is one step the progress handler never sees (a
/// count walks the whole b-tree inside one, and a guest can chain its
/// pages so that walk never ends), so the connection also has a deadline:
/// past `DB_DEADLINE` from opening, whatever runs on it is interrupted.
fn open_db(db: &[u8]) -> rusqlite::Result<Guarded> {
    let c = rusqlite::Connection::open_in_memory()?;
    let mut g = Guarded::new(c);
    configure(&mut g.conn, db)?;
    Ok(g)
}

/// The most reading a guest's cookie database may take.
const DB_DEADLINE: std::time::Duration = std::time::Duration::from_secs(10);

/// A connection interrupted once `DB_DEADLINE` has passed, until dropped.
struct Guarded {
    conn: rusqlite::Connection,
    done: std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
}

impl Guarded {
    fn new(conn: rusqlite::Connection) -> Guarded {
        let done = std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let (handle, d) = (conn.get_interrupt_handle(), done.clone());
        std::thread::spawn(move || {
            let (lock, cv) = &*d;
            let finished = cv
                .wait_timeout_while(lock.lock().unwrap(), DB_DEADLINE, |f| !*f)
                .map(|(f, _)| *f)
                .unwrap_or(true);
            if !finished {
                handle.interrupt();
            }
        });
        Guarded { conn, done }
    }
}

impl std::ops::Deref for Guarded {
    type Target = rusqlite::Connection;
    fn deref(&self) -> &rusqlite::Connection {
        &self.conn
    }
}

impl std::ops::DerefMut for Guarded {
    fn deref_mut(&mut self) -> &mut rusqlite::Connection {
        &mut self.conn
    }
}

impl Drop for Guarded {
    fn drop(&mut self) {
        let (lock, cv) = &*self.done;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }
}

fn configure(c: &mut rusqlite::Connection, db: &[u8]) -> rusqlite::Result<()> {
    use rusqlite::config::DbConfig;
    use rusqlite::limits::Limit;
    for (flag, on) in [
        (DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true),
        (DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false),
        (DbConfig::SQLITE_DBCONFIG_ENABLE_TRIGGER, false),
        (DbConfig::SQLITE_DBCONFIG_ENABLE_VIEW, false),
    ] {
        c.set_db_config(flag, on)?;
    }
    for (limit, n) in [
        (Limit::SQLITE_LIMIT_LENGTH, MAX_VALUE),
        (Limit::SQLITE_LIMIT_SQL_LENGTH, 4096),
        (Limit::SQLITE_LIMIT_COLUMN, 100),
        (Limit::SQLITE_LIMIT_EXPR_DEPTH, 20),
        (Limit::SQLITE_LIMIT_COMPOUND_SELECT, 2),
        (Limit::SQLITE_LIMIT_VDBE_OP, 10_000),
        (Limit::SQLITE_LIMIT_FUNCTION_ARG, 8),
        (Limit::SQLITE_LIMIT_ATTACHED, 0),
        (Limit::SQLITE_LIMIT_LIKE_PATTERN_LENGTH, 100),
        (Limit::SQLITE_LIMIT_VARIABLE_NUMBER, 100),
        (Limit::SQLITE_LIMIT_TRIGGER_DEPTH, 1),
    ] {
        c.set_limit(limit, n)?;
    }
    let mut steps = 0u32;
    c.progress_handler(
        1000,
        Some(move || {
            steps += 1;
            steps > MAX_STEPS
        }),
    )?;
    c.deserialize_read_exact(rusqlite::MAIN_DB, db, db.len(), false)?;
    let refused = || rusqlite::Error::InvalidQuery;
    let schema: Vec<(String, String, String, Option<String>)> = c
        .prepare("SELECT type, name, tbl_name, sql FROM sqlite_schema")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let ours = |t: &str| t == "cookies" || t == "meta";
    for (kind, name, table, sql) in &schema {
        let plain_table = sql.as_deref().is_some_and(|s| {
            s.get(..13)
                .is_some_and(|h| h.eq_ignore_ascii_case("CREATE TABLE "))
        });
        let fine = match kind.as_str() {
            "table" => ours(name) && plain_table,
            "index" => ours(table),
            _ => false,
        };
        if !fine {
            return Err(refused());
        }
    }
    for (table, needed) in [
        ("cookies", &["host_key", "encrypted_value"][..]),
        ("meta", &["key", "value"][..]),
    ] {
        // `hidden` is 0 for a stored column, 2 or 3 for a computed one.
        let cols: Vec<(String, i64)> = c
            .prepare(&format!("PRAGMA table_xinfo({table})"))?
            .query_map([], |r| Ok((r.get(1)?, r.get(6)?)))?
            .collect::<rusqlite::Result<_>>()?;
        if cols.iter().any(|(_, hidden)| *hidden != 0)
            || !needed.iter().all(|n| cols.iter().any(|(c, _)| c == n))
        {
            return Err(refused());
        }
    }
    // Counted row by row (a bare count is one step the progress handler
    // cannot stop), and never past one more than allowed.
    let n: i64 = c.query_row(
        &format!(
            "SELECT count(*) FROM (SELECT 1 FROM cookies LIMIT {})",
            MAX_COOKIES + 1
        ),
        [],
        |r| r.get(0),
    )?;
    if n > MAX_COOKIES {
        return Err(refused());
    }
    Ok(())
}

fn hashed_values(c: &rusqlite::Connection) -> bool {
    c.query_row("SELECT value FROM meta WHERE key = 'version'", [], |r| {
        r.get::<_, String>(0)
    })
    .ok()
    .and_then(|v| v.parse::<i64>().ok())
    .is_some_and(|v| v >= 24)
}

impl Archive {
    /// The cookies a sandbox's Chrome could use, with their values: the
    /// ones sealed by another computer's keychain are left out.
    pub fn cookies(&self) -> Result<Vec<Cookie>, ArchiveError> {
        let db = self.file(COOKIES).ok_or(ArchiveError::NoCookies)?;
        let read = || -> rusqlite::Result<Vec<Cookie>> {
            let c = open_db(db)?;
            let hashed = hashed_values(&c);
            // Older Chromes lack some columns: those read as their default.
            let have: Vec<String> = c
                .prepare("PRAGMA table_info(cookies)")?
                .query_map([], |r| r.get::<_, String>(1))?
                .collect::<rusqlite::Result<_>>()?;
            let col = |name: &str, default: &str| match have.iter().any(|h| h == name) {
                true => name.to_owned(),
                false => default.to_owned(),
            };
            let sql = format!(
                "SELECT host_key, {}, {}, encrypted_value, {}, {}, {}, {}, {}, {} FROM cookies ORDER BY {}",
                col("name", "''"),
                col("value", "''"),
                col("path", "'/'"),
                col("expires_utc", "0"),
                col("is_secure", "0"),
                col("is_httponly", "0"),
                col("samesite", "-1"),
                col("has_expires", "expires_utc != 0"),
                col("creation_utc", "rowid"),
            );
            let mut bytes = Budget::default();
            let mut st = c.prepare(&sql)?;
            let rows = st.query_map([], |r| {
                let host: String = r.get(0)?;
                let plain: String = r.get(2)?;
                let enc: Vec<u8> = r.get(3)?;
                let name: String = r.get(1).unwrap_or_default();
                let path: String = r.get(4).unwrap_or_else(|_| "/".into());
                bytes.take(host.len() + plain.len() + enc.len() + name.len() + path.len())?;
                let value = match plain.is_empty() {
                    false => Some(plain),
                    true => open_basic(&enc, &host, hashed).and_then(|v| String::from_utf8(v).ok()),
                };
                Ok(value.map(|value| Cookie {
                    host,
                    name,
                    value,
                    path,
                    expires: match r.get::<_, i64>(9).unwrap_or(0) {
                        0 => None,
                        _ => Some(unix_time(r.get(5).unwrap_or(0))),
                    },
                    secure: r.get::<_, i64>(6).unwrap_or(0) != 0,
                    http_only: r.get::<_, i64>(7).unwrap_or(0) != 0,
                    same_site: match r.get::<_, i64>(8).unwrap_or(-1) {
                        0 => SameSite::None,
                        1 => SameSite::Lax,
                        2 => SameSite::Strict,
                        _ => SameSite::Unspecified,
                    },
                }))
            })?;
            Ok(rows
                .collect::<rusqlite::Result<Vec<_>>>()?
                .into_iter()
                .flatten()
                .collect())
        };
        read().map_err(|_| ArchiveError::BadCookies)
    }

    /// What a sandbox's Chrome is given: the cookie database with no
    /// cookie in it, and no local storage, which may hold sign-in tokens.
    /// dine's cookie proxy holds the cookies on the host instead.
    pub fn for_guest(&self) -> Result<Archive, ArchiveError> {
        let mut a = self.with_cookies(&[])?;
        a.files.retain(|(p, _)| p == COOKIES);
        Ok(a)
    }

    /// This archive with exactly `cookies` in its cookie database, sealed
    /// as a sandbox's Chrome seals them. Its local storage is kept.
    pub fn with_cookies(&self, cookies: &[Cookie]) -> Result<Archive, ArchiveError> {
        let db = self.file(COOKIES).ok_or(ArchiveError::NoCookies)?;
        let write = || -> rusqlite::Result<Vec<u8>> {
            let mut c = open_db(db)?;
            let hashed = hashed_values(&c);
            c.execute("DELETE FROM cookies", [])?;
            // Columns other Chrome versions add, filled as Chrome would
            // when it makes a cookie: empty or zero.
            let mut st = c.prepare("PRAGMA table_info(cookies)")?;
            let cols: Vec<(String, String, bool, bool)> = st
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?.to_ascii_uppercase(),
                        r.get::<_, i64>(3)? != 0,
                        r.get::<_, Option<String>>(4)?.is_some(),
                    ))
                })?
                .collect::<rusqlite::Result<_>>()?;
            drop(st);
            let now = chrome_time(jiff::Timestamp::now().as_second());
            for (i, k) in cookies.iter().enumerate() {
                let sealed = match hashed {
                    true => seal_basic(k.value.as_bytes(), &k.host),
                    false => seal_unhashed(k.value.as_bytes()),
                };
                let mut names = Vec::new();
                let mut values: Vec<rusqlite::types::Value> = Vec::new();
                for (name, ty, not_null, has_default) in &cols {
                    use rusqlite::types::Value as V;
                    let v = match name.as_str() {
                        "creation_utc" => V::Integer(now + i as i64),
                        "last_access_utc" | "last_update_utc" => V::Integer(now),
                        "host_key" => V::Text(k.host.clone()),
                        "name" => V::Text(k.name.clone()),
                        "value" => V::Text(String::new()),
                        "encrypted_value" => V::Blob(sealed.clone()),
                        "path" => V::Text(k.path.clone()),
                        "expires_utc" => V::Integer(k.expires.map_or(0, chrome_time)),
                        "has_expires" | "is_persistent" => V::Integer(k.expires.is_some() as i64),
                        "is_secure" => V::Integer(k.secure as i64),
                        "is_httponly" => V::Integer(k.http_only as i64),
                        "samesite" => V::Integer(same_site_code(k.same_site)),
                        "priority" => V::Integer(1),
                        "source_scheme" => V::Integer(if k.secure { 2 } else { 0 }),
                        "source_port" => V::Integer(if k.secure { 443 } else { 80 }),
                        _ if *has_default || !*not_null => continue,
                        _ if ty.contains("INT") => V::Integer(0),
                        _ if ty.contains("BLOB") => V::Blob(Vec::new()),
                        _ => V::Text(String::new()),
                    };
                    names.push(name.clone());
                    values.push(v);
                }
                let marks = vec!["?"; names.len()].join(",");
                c.execute(
                    &format!(
                        "INSERT OR REPLACE INTO cookies ({}) VALUES ({marks})",
                        names.join(",")
                    ),
                    rusqlite::params_from_iter(values),
                )?;
            }
            Ok(c.serialize(rusqlite::MAIN_DB)?.to_vec())
        };
        let bytes = write().map_err(|_| ArchiveError::BadCookies)?;
        let mut files = self.files.clone();
        for f in files.iter_mut().filter(|(p, _)| p == COOKIES) {
            f.1 = bytes.clone();
        }
        Ok(Archive { files })
    }
}

/// Seals `value` as a sandbox's Chrome does, for tests and imports that
/// make cookies.
pub fn seal_basic(value: &[u8], host: &str) -> Vec<u8> {
    let mut plain = Sha256::digest(host.as_bytes()).to_vec();
    plain.extend_from_slice(value);
    seal_plain(plain)
}

/// As a Chrome before cookie database version 24 seals: no host hash.
fn seal_unhashed(value: &[u8]) -> Vec<u8> {
    seal_plain(value.to_vec())
}

fn seal_plain(mut plain: Vec<u8>) -> Vec<u8> {
    use aes_gcm::aes::cipher::BlockEncrypt;
    let pad = 16 - plain.len() % 16;
    plain.extend(std::iter::repeat_n(pad as u8, pad));
    let cipher = Aes128::new(GenericArray::from_slice(&BASIC_KEY));
    let mut out = b"v10".to_vec();
    let mut prev = [b' '; 16];
    for block in plain.chunks(16) {
        let mut b = GenericArray::clone_from_slice(block);
        b.iter_mut().zip(prev).for_each(|(x, p)| *x ^= p);
        cipher.encrypt_block(&mut b);
        prev.copy_from_slice(&b);
        out.extend_from_slice(&b);
    }
    out
}
