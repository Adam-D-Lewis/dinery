//! The key that seals secrets in the control plane's database. It never
//! sits in the data directory, so a copy of that directory (a backup, a
//! stolen disk image of it) holds no readable secret.
//!
//! - Under systemd with `LoadCredential=dine-db-key:<path>`, systemd puts it
//!   in `$CREDENTIALS_DIRECTORY/dine-db-key`; dined reads it there and never
//!   makes one.
//! - Otherwise it is a file of its own, `$DINE_DB_KEY_FILE` or
//!   `~/.config/dine/db.key`, made with mode 0600 on first start.
//!
//! The file holds 32 random bytes in base64.

use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// The systemd credential's name.
pub const CREDENTIAL: &str = "dine-db-key";

/// Where the key comes from.
#[derive(Debug, Clone)]
pub struct KeySource {
    /// `$CREDENTIALS_DIRECTORY`, when systemd set it.
    pub credentials_dir: Option<PathBuf>,
    /// The key file used when systemd gives none.
    pub file: PathBuf,
    /// dined's data directory, where the key may not be.
    pub data_dir: PathBuf,
}

impl KeySource {
    /// The mark, beside the key file and so outside the data directory,
    /// that this machine's data was bound (`Db::bind`, the push key sealed):
    /// from then on a database or push key in the older, unbound form is a
    /// rollback from a copy and refused (see `BOUND_MARKER`).
    pub fn bound_marker(&self) -> PathBuf {
        self.file.with_file_name(BOUND_MARKER)
    }

    /// From the environment: `$CREDENTIALS_DIRECTORY`, then
    /// `$DINE_DB_KEY_FILE`, then `$DINE_HOME/db.key` (tests, second
    /// instances), then `$XDG_CONFIG_HOME/dine/db.key`.
    pub fn from_env(data_dir: &Path) -> KeySource {
        let var = |k: &str| {
            std::env::var_os(k)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        let file = var("DINE_DB_KEY_FILE")
            .or_else(|| var("DINE_HOME").map(|h| h.join("db.key")))
            .unwrap_or_else(|| {
                var("XDG_CONFIG_HOME")
                    .or_else(|| var("HOME").map(|h| h.join(".config")))
                    .unwrap_or_else(|| "/".into())
                    .join("dine/db.key")
            });
        KeySource {
            credentials_dir: var("CREDENTIALS_DIRECTORY"),
            file,
            data_dir: data_dir.to_owned(),
        }
    }
}

/// The file `KeySource::bound_marker` names. A writer of the data directory
/// cannot remove it, so it cannot put back an older, unbound database or a
/// push key in the clear once this machine has bound its own.
pub const BOUND_MARKER: &str = "data-bound";

/// 32 bytes for XChaCha20-Poly1305.
#[derive(Clone)]
pub struct Key(pub(super) [u8; 32]);

impl std::fmt::Debug for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Key(..)")
    }
}

impl Key {
    /// `plain` sealed with this key (XChaCha20-Poly1305, a random nonce),
    /// bound to `aad`: what it is and where it is kept.
    pub fn seal(&self, plain: &[u8], aad: &str) -> Vec<u8> {
        use chacha20poly1305::aead::{Aead, KeyInit, Payload};
        use chacha20poly1305::{XChaCha20Poly1305, XNonce};
        let mut nonce = [0u8; 24];
        getrandom::fill(&mut nonce).expect("the OS random source works");
        let ct = XChaCha20Poly1305::new(&self.0.into())
            .encrypt(
                &XNonce::from(nonce),
                Payload {
                    msg: plain,
                    aad: aad.as_bytes(),
                },
            )
            .expect("sealing never fails");
        let mut out = vec![1u8];
        out.extend_from_slice(&nonce);
        out.extend(ct);
        out
    }

    /// What [`Key::seal`] sealed for `aad`; `None` for anything else.
    pub fn open(&self, sealed: &[u8], aad: &str) -> Option<Vec<u8>> {
        use chacha20poly1305::aead::{Aead, KeyInit, Payload};
        use chacha20poly1305::{XChaCha20Poly1305, XNonce};
        if sealed.len() < 25 || sealed[0] != 1 {
            return None;
        }
        let nonce: [u8; 24] = sealed[1..25].try_into().ok()?;
        XChaCha20Poly1305::new(&self.0.into())
            .decrypt(
                &XNonce::from(nonce),
                Payload {
                    msg: &sealed[25..],
                    aad: aad.as_bytes(),
                },
            )
            .ok()
    }

    pub fn load(src: &KeySource) -> anyhow::Result<Key> {
        if let Some(dir) = &src.credentials_dir {
            let path = dir.join(CREDENTIAL);
            let text = std::fs::read_to_string(&path).map_err(|e| {
                anyhow::anyhow!(
                    "systemd gave dined credentials but no {CREDENTIAL} ({e}): add \
                     LoadCredential={CREDENTIAL}:<key file> to dined's unit"
                )
            })?;
            return parse(&text, &path);
        }
        let path = &src.file;
        if inside(path, &src.data_dir) {
            anyhow::bail!(
                "the database key {} is inside the data directory {}; keep it elsewhere \
                 (set DINE_DB_KEY_FILE)",
                path.display(),
                src.data_dir.display()
            );
        }
        match std::fs::metadata(path) {
            Ok(m) => {
                if m.permissions().mode() & 0o077 != 0 {
                    anyhow::bail!(
                        "the database key {} may be read by others; make it 0600",
                        path.display()
                    );
                }
                parse(&std::fs::read_to_string(path)?, path)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => create(path),
            Err(e) => Err(anyhow::anyhow!("reading {}: {e}", path.display())),
        }
    }
}

fn parse(text: &str, path: &Path) -> anyhow::Result<Key> {
    let bytes = data_encoding::BASE64
        .decode(text.trim().as_bytes())
        .ok()
        .and_then(|b| <[u8; 32]>::try_from(b).ok())
        .ok_or_else(|| {
            anyhow::anyhow!(
                "the database key {} is not 32 bytes in base64",
                path.display()
            )
        })?;
    Ok(Key(bytes))
}

fn create(path: &Path) -> anyhow::Result<Key> {
    if let Some(dir) = path.parent() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
    }
    let mut k = [0u8; 32];
    getrandom::fill(&mut k).map_err(|e| anyhow::anyhow!("no randomness: {e}"))?;
    // Written whole under a temporary name, then linked into place: of two
    // processes making it at once, one wins and the other reads its key.
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    let mut f = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(|e| anyhow::anyhow!("making the database key {}: {e}", path.display()))?;
    f.write_all(format!("{}\n", data_encoding::BASE64.encode(&k)).as_bytes())?;
    f.sync_all()?;
    let linked = std::fs::hard_link(&tmp, path);
    let _ = std::fs::remove_file(&tmp);
    match linked {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            return parse(&std::fs::read_to_string(path)?, path);
        }
        Err(e) => anyhow::bail!("making the database key {}: {e}", path.display()),
    }
    tracing::info!("made the database key {}; back it up", path.display());
    Ok(Key(k))
}

/// Whether `path` is `dir` or under it, comparing what exists of both.
fn inside(path: &Path, dir: &Path) -> bool {
    let canon = |p: &Path| {
        // The file may not exist yet: compare its parent.
        match (p.parent(), p.file_name()) {
            (Some(parent), Some(name)) => std::fs::canonicalize(parent)
                .map(|c| c.join(name))
                .unwrap_or_else(|_| p.to_owned()),
            _ => p.to_owned(),
        }
    };
    let dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_owned());
    canon(path).starts_with(dir)
}
