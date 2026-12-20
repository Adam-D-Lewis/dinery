//! Installing a build: unpacked into a directory of its own, then the
//! `~/.local/bin/dine` link is moved onto it in one rename, dined
//! restarts, and the link goes back to the previous build when the new
//! dined fails its health check. Sandboxes run in units of their own, so
//! a restart never touches them (docs/notes/sandbox-units.md).

use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub ok: bool,
    pub detail: String,
}

/// Points `link` at `target` in one rename, so the link always names a
/// whole build: the old one or the new one.
pub fn point(link: &Path, target: &Path) -> std::io::Result<()> {
    let name = link.file_name().and_then(|n| n.to_str()).unwrap_or("dine");
    let tmp = link.with_file_name(format!(".{name}.new"));
    let _ = std::fs::remove_file(&tmp);
    std::os::unix::fs::symlink(target, &tmp)?;
    std::fs::rename(&tmp, link)
}

/// Moves `link` to `target`, restarts, and keeps it when `healthy`;
/// otherwise puts the previous target back and restarts again, unless the
/// previous build cannot read the state in `data` (the new one may have
/// moved it on): an older dine never acts on newer state, so the new build
/// stays and the outcome says why (docs/design/grants.md).
pub fn apply(
    link: &Path,
    target: &Path,
    data: &Path,
    restart: &mut dyn FnMut() -> Result<(), String>,
    healthy: &mut dyn FnMut() -> Result<(), String>,
) -> Outcome {
    let previous = match std::fs::read_link(link) {
        Ok(p) => p,
        Err(e) => {
            return Outcome {
                ok: false,
                detail: format!("{} is not a link to a build: {e}", link.display()),
            };
        }
    };
    if let Err(e) = point(link, target) {
        return Outcome {
            ok: false,
            detail: format!("could not move {} to the new build: {e}", link.display()),
        };
    }
    let why = match restart().and_then(|()| healthy()) {
        Ok(()) => {
            return Outcome {
                ok: true,
                detail: format!("installed; dined runs {}", target.display()),
            };
        }
        Err(why) => why,
    };
    let previous_bin = match previous.is_absolute() {
        true => previous.clone(),
        false => link.parent().unwrap_or(Path::new("/")).join(&previous),
    };
    if let Err(no) = crate::state_version::may_run(&previous_bin, data) {
        let again = restart().err().map_or(String::new(), |e| {
            format!("; restarting it failed too: {e}")
        });
        return Outcome {
            ok: false,
            detail: format!(
                "{why}; did not put back {}: {no}. {} stays installed{again}",
                previous.display(),
                target.display()
            ),
        };
    }
    let back = point(link, &previous)
        .map_err(|e| format!("could not move the link back: {e}"))
        .and_then(|()| restart())
        .and_then(|()| healthy());
    let detail = match back {
        Ok(()) => format!("{why}; put back {}", previous.display()),
        Err(e) => format!(
            "{why}; put back {}, but it did not come up either: {e}",
            previous.display()
        ),
    };
    Outcome { ok: false, detail }
}

/// The gVisor sandboxes' network program, beside dine in a build.
pub const NET_BIN: &str = "dine-net";

/// Unpacks a build's tarball into `lib/dine-<commit>`, whole or not at all.
pub fn stage(lib: &Path, commit: &str, tarball: &Path) -> Result<PathBuf, String> {
    use std::os::unix::fs::PermissionsExt;
    let dest = lib.join(format!("dine-{commit}"));
    let tmp = lib.join(format!(".dine-{commit}.tmp"));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
    let out = std::process::Command::new("tar")
        .arg("-xzf")
        .arg(tarball)
        .arg("-C")
        .arg(&tmp)
        .args(["--no-same-owner", "dine", "dine-guest"])
        .output()
        .map_err(|e| format!("could not run tar: {e}"))?;
    let unpacked = out.status.success()
        && ["dine", "dine-guest"]
            .iter()
            .all(|f| std::fs::symlink_metadata(tmp.join(f)).is_ok_and(|m| m.is_file()));
    if !unpacked {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(format!(
            "the build's tarball does not hold dine and dine-guest: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    // dine-net (gVisor machines' network, docs/design/credential-proxy.md)
    // is in builds from when it existed; a build without it stages as before.
    let net = std::process::Command::new("tar")
        .arg("-xzf")
        .arg(tarball)
        .arg("-C")
        .arg(&tmp)
        .args(["--no-same-owner", NET_BIN])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
        && std::fs::symlink_metadata(tmp.join(NET_BIN)).is_ok_and(|m| m.is_file());
    if !net {
        let _ = std::fs::remove_file(tmp.join(NET_BIN));
    }
    for f in ["dine", "dine-guest"]
        .into_iter()
        .chain(net.then_some(NET_BIN))
    {
        std::fs::set_permissions(tmp.join(f), std::fs::Permissions::from_mode(0o755))
            .map_err(|e| e.to_string())?;
    }
    let _ = std::fs::remove_dir_all(&dest);
    std::fs::rename(&tmp, &dest).map_err(|e| format!("{}: {e}", dest.display()))?;
    Ok(dest)
}

/// Removes all but the newest `n` build directories in `lib`, never one
/// in `keep`.
pub fn prune(lib: &Path, keep: &[PathBuf], n: usize) {
    let Ok(entries) = std::fs::read_dir(lib) else {
        return;
    };
    let mut builds: Vec<(std::time::SystemTime, PathBuf)> = entries
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("dine-"))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    builds.sort_by_key(|b| std::cmp::Reverse(b.0));
    for (_, p) in builds.into_iter().skip(n) {
        if !keep.contains(&p) {
            let _ = std::fs::remove_dir_all(p);
        }
    }
}
