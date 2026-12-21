//! The CLI's own device key. The app on a laptop or phone signs every
//! request that grants credentials (`dine_proto::control::SIGNED_OPS`)
//! with its device key, and on a worker only such a signature, checked by
//! the control plane, lets a sandbox hold credentials (`crate::grants`).
//! `dine device key` gives the CLI a key of its own and admits it as a
//! device of the fleet through this machine, as `dine device add` admits
//! the app's: the CLI then signs the same requests the same way and the
//! same ledger rules apply. Revoked (or with this machine revoked, which
//! admitted it), its signature proves nothing.

use crate::client::Client;
use crate::paths::Paths;
use dine_proto::{Request, Response};
use iroh::SecretKey;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::PathBuf;

/// In dined's own directory, which no sandbox may mount
/// (`check_host_path`) and only this user reads, sealed like the machine's
/// own keys (`state::Sealed`): a copy of the data directory alone does not
/// hold a device's key.
pub fn path(paths: &Paths) -> PathBuf {
    paths.data.join("cli-device.key")
}

fn parse(hex: &[u8], at: &std::path::Path) -> anyhow::Result<SecretKey> {
    std::str::from_utf8(hex)
        .ok()
        .and_then(|h| h.trim().parse().ok())
        .ok_or_else(|| anyhow::anyhow!("{} holds no device key", at.display()))
}

/// The key, when `dine device key` made one. A link, a file of another
/// user's, or one others may read is refused, as ssh refuses such a key.
/// One an older dine kept in the clear is taken only if it is already a
/// device of this machine's fleet log (so a key planted in the data
/// directory is never admitted by `dine device key`), and sealed in place.
pub fn load(paths: &Paths) -> anyhow::Result<Option<SecretKey>> {
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let at = path(paths);
    let mut f = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(&at)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => anyhow::bail!("reading {}: {e}", at.display()),
    };
    let meta = f.metadata()?;
    let mode = meta.permissions().mode();
    if !meta.is_file() || meta.uid() != rustix::process::getuid().as_raw() || mode & 0o077 != 0 {
        anyhow::bail!(
            "{} is not a private file of this user's (mode {:o}): remove it and run dine device key",
            at.display(),
            mode & 0o777
        );
    }
    let mut bytes = Vec::new();
    f.read_to_end(&mut bytes)?;
    let sealed = crate::state::Sealed::for_data(&paths.data)?;
    if crate::state::Sealed::is_sealed(&bytes) {
        let plain = sealed.read(&at)?.unwrap_or_default();
        return parse(&plain, &at).map(Some);
    }
    let key = parse(&bytes, &at)?;
    let admitted = std::fs::read_to_string(paths.data.join("fleet.json"))
        .ok()
        .and_then(|s| crate::fleet::Fleet::from_json(&s).ok())
        .is_some_and(|f| f.is_client(&key.public()));
    if !admitted {
        anyhow::bail!(
            "{} is in the clear and is no device of this fleet: dine keeps it sealed, so it was not \
             made by dine. Remove it and run dine device key",
            at.display()
        );
    }
    sealed.write(&at, &bytes)?;
    Ok(Some(key))
}

/// The key, made the first time (0600).
pub fn load_or_make(paths: &Paths) -> anyhow::Result<SecretKey> {
    if let Some(k) = load(paths)? {
        return Ok(k);
    }
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&paths.data)?;
    let at = path(paths);
    let hex = data_encoding::HEXLOWER.encode(&SecretKey::generate().to_bytes());
    let sealed = crate::state::Sealed::for_data(&paths.data)?;
    sealed.read_or_make(&at, || Ok(hex.into_bytes()))?;
    load(paths)?.ok_or_else(|| anyhow::anyhow!("{} vanished", at.display()))
}

/// This machine's id, which a signature names (the fleet lists it first),
/// unless it is the control plane, which needs no proof.
async fn worker_id(paths: &Paths) -> anyhow::Result<Option<String>> {
    // Aimed at another machine (`dine --on`): its id and role as this
    // machine's fleet log has them, not as it says itself.
    if let Some(r) = crate::remote::get() {
        let id = &r.machine.id;
        return Ok((r.control_plane.as_ref() != Some(id)).then(|| id.clone()));
    }
    match Client::connect(&paths.socket)
        .await?
        .request(&Request::Fleet)
        .await?
    {
        Response::Fleet {
            machines,
            control_plane,
            ..
        } => {
            let me = machines
                .into_iter()
                .next()
                .map(|m| m.id)
                .ok_or_else(|| anyhow::anyhow!("dined names no machine"))?;
            Ok((control_plane.as_ref() != Some(&me)).then_some(me))
        }
        Response::Error { message } => anyhow::bail!(message),
        other => anyhow::bail!("unexpected reply {other:?}"),
    }
}

/// Sends `req` (as JSON) to the local dined, signed with the device key
/// when it grants, the CLI has a key and this machine is a worker. Every
/// other request goes as it is.
pub async fn send_value(paths: &Paths, mut req: serde_json::Value) -> anyhow::Result<Response> {
    let grants = req
        .get("op")
        .and_then(|o| o.as_str())
        .is_some_and(|o| dine_proto::control::SIGNED_OPS.contains(&o));
    if grants
        && let Some(key) = load(paths)?
        && let Some(machine) = worker_id(paths).await?
    {
        crate::grants::sign(&key, &machine, None, &mut req);
    }
    Client::connect(&paths.socket)
        .await?
        .request_value(&req)
        .await
}

/// `send_value` for a typed request.
pub async fn send(paths: &Paths, req: &Request) -> anyhow::Result<Response> {
    send_value(paths, serde_json::to_value(req)?).await
}
