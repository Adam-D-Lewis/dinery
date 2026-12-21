//! The private keys a machine keeps in its data directory (its identity,
//! the LAN gateway's key, the placeholder key, the TLS keys of its
//! sandboxes' services), sealed under the key that is never in the data
//! directory (`key`). A copy of the data directory alone opens none of
//! them; with the key file (or systemd's credential) beside it, a restore
//! starts as the same machine.
//!
//! A sealed file starts with `MAGIC`, then `Key::seal` output bound to the
//! file's path under the data directory. A file without it is refused:
//! every dine since the first release seals these files, so one in the
//! clear was put there by something else (a planted identity would let
//! whoever chose it act as this machine).

use super::{Key, KeySource};
use iroh::SecretKey;
use std::path::{Path, PathBuf};

/// What every sealed file starts with.
pub const MAGIC: &[u8] = b"dine-sealed/1\n";

/// Opens and writes the data directory's sealed files.
#[derive(Clone)]
pub struct Sealed {
    key: Key,
    data_dir: PathBuf,
    /// Where the key came from, for errors.
    from: String,
}

impl Sealed {
    pub fn new(src: &KeySource) -> anyhow::Result<Sealed> {
        let from = match &src.credentials_dir {
            Some(d) => format!(
                "systemd's credential {}",
                d.join(super::CREDENTIAL).display()
            ),
            None => src.file.display().to_string(),
        };
        Ok(Sealed {
            key: Key::load(src)?,
            data_dir: src.data_dir.clone(),
            from,
        })
    }

    /// With the key in `key_file` (made if missing), for `data_dir`.
    pub fn with_key_file(key_file: &Path, data_dir: &Path) -> anyhow::Result<Sealed> {
        Sealed::new(&KeySource {
            credentials_dir: None,
            file: key_file.to_owned(),
            data_dir: data_dir.to_owned(),
        })
    }

    /// For `data_dir`, with the key the environment names.
    pub fn for_data(data_dir: &Path) -> anyhow::Result<Sealed> {
        Sealed::new(&KeySource::from_env(data_dir))
    }

    pub fn is_sealed(bytes: &[u8]) -> bool {
        bytes.starts_with(MAGIC)
    }

    /// What a file is bound to: its path under the data directory.
    fn aad(&self, path: &Path) -> String {
        let rel = path.strip_prefix(&self.data_dir).unwrap_or(path);
        format!("data-file:{}", rel.display())
    }

    fn seal(&self, path: &Path, plain: &[u8]) -> Vec<u8> {
        let mut out = MAGIC.to_vec();
        out.extend(self.key.seal(plain, &self.aad(path)));
        out
    }

    /// The contents of `path`, `None` when there is no such file. A file in
    /// the clear is sealed in place. One sealed under another key is an
    /// error that says so.
    pub fn read(&self, path: &Path) -> anyhow::Result<Option<Vec<u8>>> {
        let raw = match std::fs::read(path) {
            Ok(r) => r,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => anyhow::bail!("reading {}: {e}", path.display()),
        };
        match raw.strip_prefix(MAGIC) {
            Some(sealed) => self
                .key
                .open(sealed, &self.aad(path))
                .map(Some)
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "{} is sealed with another key than {}",
                        path.display(),
                        self.from
                    )
                }),
            None => Err(anyhow::anyhow!(
                "{} is not sealed: dine keeps it only sealed with {}, so a file in the clear \
                 was put there by something other than dine and is not used",
                path.display(),
                self.from
            )),
        }
    }

    /// The private key files a machine keeps in `data_dir`.
    pub fn private_files(data_dir: &Path) -> Vec<PathBuf> {
        PRIVATE_FILES.iter().map(|f| data_dir.join(f)).collect()
    }

    /// Writes `plain` to `path`, sealed, mode 0600.
    pub fn write(&self, path: &Path, plain: &[u8]) -> anyhow::Result<()> {
        crate::fsutil::write_private(path, &self.seal(path, plain))
            .map_err(|e| anyhow::anyhow!("writing {}: {e}", path.display()))
    }

    /// The contents of `path`, made with `make` and kept if there is none.
    /// Of several callers at once, all get what the first one wrote.
    pub fn read_or_make(
        &self,
        path: &Path,
        make: impl FnOnce() -> anyhow::Result<Vec<u8>>,
    ) -> anyhow::Result<Vec<u8>> {
        if let Some(v) = self.read(path)? {
            return Ok(v);
        }
        let made = make()?;
        let kept = crate::fsutil::create_once(path, &self.seal(path, &made))
            .map_err(|e| anyhow::anyhow!("writing {}: {e}", path.display()))?;
        match kept.strip_prefix(MAGIC) {
            Some(_) => self
                .read(path)?
                .ok_or_else(|| anyhow::anyhow!("{} vanished", path.display())),
            None => Ok(kept),
        }
    }

    /// The iroh key at `path`, made the first time.
    pub fn secret_key(&self, path: &Path) -> anyhow::Result<SecretKey> {
        let hex = self.read_or_make(path, || {
            let key = SecretKey::generate();
            Ok(data_encoding::HEXLOWER.encode(&key.to_bytes()).into_bytes())
        })?;
        Ok(String::from_utf8(hex)?.trim().parse()?)
    }

    /// The machine's identity, `<data>/identity`, made the first time.
    pub fn identity(&self) -> anyhow::Result<SecretKey> {
        let path = self.data_dir.join(IDENTITY);
        self.secret_key(&path).map_err(|e| {
            anyhow::anyhow!(
                "the machine's identity cannot be opened: {e:#}. Restore the key file this \
                 machine was set up with beside its data directory (docs/deploy.md, \
                 \"Backing up and restoring a machine\"); or, to start it as a new machine, move \
                 {} aside and add it to the fleet again with dine join",
                path.display()
            )
        })
    }

    /// A key at `path` that may be made again when it cannot be opened
    /// (another key sealed it): the old file is moved aside, and the reason
    /// logged. For keys whose loss costs only a new one.
    pub fn read_or_remake(
        &self,
        path: &Path,
        make: impl Fn() -> anyhow::Result<Vec<u8>>,
    ) -> anyhow::Result<Vec<u8>> {
        match self.read_or_make(path, &make) {
            Ok(v) => Ok(v),
            Err(e) if path.exists() => {
                let aside = path.with_extension(format!("unopened-{}", crate::daemon::now()));
                std::fs::rename(path, &aside)?;
                tracing::warn!(
                    "{e:#}; made a new one and kept the old as {}",
                    aside.display()
                );
                self.read_or_make(path, make)
            }
            Err(e) => Err(e),
        }
    }
}

/// The machine's identity, in the data directory.
pub const IDENTITY: &str = "identity";

/// Every private key file a machine keeps, under its data directory.
pub const PRIVATE_FILES: &[&str] = &[
    IDENTITY,
    "lan-gateway",
    "service-key",
    "chrome-proxy-key",
    "service-tls/key.der",
    "guard-tls/key.der",
    "connect-callback/key.der",
];

/// How long a new build runs before binding the control plane's rows an
/// older one wrote (`Db::bind`): past an update's health check, so a
/// put-back build still reads them. `DINE_SEAL_AFTER_MS` overrides it.
pub fn seal_after() -> std::time::Duration {
    std::env::var("DINE_SEAL_AFTER_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .map_or(
            std::time::Duration::from_secs(15 * 60),
            std::time::Duration::from_millis,
        )
}
