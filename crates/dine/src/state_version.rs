//! Which layout of state a data directory holds, so state a newer dined
//! wrote is never acted on by an older one (docs/design/grants.md). An
//! older dined that finds a newer version refuses to start and changes
//! nothing. A change to stored state that older builds would misread
//! raises `CURRENT`, with a migration that runs once.

use std::path::Path;

/// The newest state layout this build reads and writes. 1: versions
/// recorded. 2: each grant records who made it (`model::GrantRecord`).
/// 3: the control plane's rows are bound to its key (`state::Db::bind`):
/// a build from before rewrites rows without their tags, which then no
/// longer open, so it must never run on such data.
pub const CURRENT: u32 = 3;

/// The layout start-up migrations reach. Binding (`BOUND`) comes later,
/// once a new build has outlived its update's health check, so the build
/// before it may still be put back until then.
pub const MIGRATED: u32 = 2;

/// The layout of data whose rows are bound (`state::KeySource::bound_marker`).
pub const BOUND: u32 = 3;

/// The file in the data directory that says the layout.
pub const FILE: &str = "state-version";

/// The layout the data directory `data` holds: 0 for one from before
/// layouts were recorded.
pub fn found(data: &Path) -> anyhow::Result<u32> {
    match std::fs::read_to_string(data.join(FILE)) {
        Ok(s) => s.trim().parse().map_err(|_| {
            anyhow::anyhow!(
                "{} says {:?}, which is no state version; dined changes nothing until it is repaired",
                data.join(FILE).display(),
                s.trim()
            )
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(anyhow::anyhow!("reading {}: {e}", data.join(FILE).display())),
    }
}

/// The layout `data` holds, or an error when it is newer than this build
/// reads: then nothing may be changed.
pub fn admit(data: &Path) -> anyhow::Result<u32> {
    let found = found(data)?;
    if found > CURRENT {
        let b = crate::update::this_build();
        anyhow::bail!(
            "{} holds state version {found}, written by a newer dine; this dine (version {}, build {}) reads up to {CURRENT}. \
             dined does not start on it and changed nothing. Install the newer build again (`dine update`), \
             or the release that wrote it.",
            data.display(),
            b.version,
            if b.commit.is_empty() {
                "local"
            } else {
                &b.commit
            }
        );
    }
    Ok(found)
}

/// Records that `data` holds `MIGRATED`, once every migration ran.
pub fn record(data: &Path) -> std::io::Result<()> {
    record_at(data, MIGRATED)
}

/// Records that `data` holds `BOUND`, once its rows are bound.
pub fn record_bound(data: &Path) -> std::io::Result<()> {
    record_at(data, BOUND)
}

/// Records `version`, never lowering what `data` holds.
fn record_at(data: &Path, version: u32) -> std::io::Result<()> {
    if found(data).is_ok_and(|held| held >= version) {
        return Ok(());
    }
    std::fs::create_dir_all(data)?;
    crate::fsutil::write_private(&data.join(FILE), format!("{version}\n").as_bytes())
}

/// The newest layout the dine binary `bin` reads, as its `dine
/// build-info` says: 0 for a build from before layouts were recorded,
/// which has no such command.
pub fn read_by(bin: &Path) -> u32 {
    BuildInfo::of(bin).map_or(0, |b| b.state_version)
}

/// Refuses running the dine binary `bin` on data directory `data` when it
/// reads only an older layout than `data` holds: it would act on state it
/// does not understand. What self-update checks before putting a previous
/// build back.
pub fn may_run(bin: &Path, data: &Path) -> Result<(), String> {
    let held = found(data).map_err(|e| format!("{e:#}"))?;
    let reads = read_by(bin);
    match reads < held {
        true => Err(format!(
            "{} reads state up to version {reads}, and {} holds version {held}, written by a newer dine",
            bin.display(),
            data.display()
        )),
        false => Ok(()),
    }
}

/// What a dine binary says of itself (`dine build-info`).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize)]
pub struct BuildInfo {
    #[serde(default)]
    pub commit: String,
    /// main's commit count; 0 for a local build.
    #[serde(default)]
    pub serial: u64,
    #[serde(default)]
    pub version: String,
    /// The newest state layout it reads; 0 before layouts were recorded.
    #[serde(default)]
    pub state_version: u32,
}

impl BuildInfo {
    /// This build.
    pub fn this() -> BuildInfo {
        let b = crate::update::this_build();
        BuildInfo {
            commit: b.commit,
            serial: b.serial,
            version: b.version,
            state_version: CURRENT,
        }
    }

    /// What the dine binary `bin` says of itself; for a build from before
    /// `build-info`, its version from `--version` only. None when it does
    /// not run.
    pub fn of(bin: &Path) -> Option<BuildInfo> {
        let run = |arg: &str| {
            std::process::Command::new(bin)
                .arg(arg)
                .stdin(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| o.stdout)
        };
        if let Some(info) = run("build-info").and_then(|o| serde_json::from_slice(&o).ok()) {
            return Some(info);
        }
        let v = String::from_utf8(run("--version")?).ok()?;
        Some(BuildInfo {
            version: v.split_whitespace().nth(1)?.to_owned(),
            ..BuildInfo::default()
        })
    }
}

/// `x.y.z` as numbers, for ordering versions; a pre-release tag is ignored.
fn semver(v: &str) -> Vec<u64> {
    v.split(['-', '+'])
        .next()
        .unwrap_or("")
        .split('.')
        .map(|p| p.parse().unwrap_or(0))
        .collect()
}

/// Whether build `new` may be installed over `installed` (None: nothing
/// installed, or a binary that does not run) on data directory `data`.
/// Refused: a build that reads only an older state layout than `data`
/// holds, always; and a build older than the installed one (an earlier
/// version, or an earlier serial of the same channel) unless
/// `allow_downgrade`, when the answer is a note saying it is one
/// (docs/design/grants.md).
pub fn may_replace(
    new: &BuildInfo,
    installed: Option<&BuildInfo>,
    data: &Path,
    allow_downgrade: bool,
) -> Result<Option<String>, String> {
    let held = found(data).map_err(|e| format!("{e:#}"))?;
    if new.state_version < held {
        return Err(format!(
            "dine {} reads state up to version {}, and {} holds version {held}, written by a newer dine: it would act on state it does not know. Install a newer build.",
            new.version,
            new.state_version,
            data.display()
        ));
    }
    let Some(old) = installed else {
        return Ok(None);
    };
    let older_version = !old.version.is_empty() && semver(&new.version) < semver(&old.version);
    let older_serial = new.serial > 0 && old.serial > 0 && new.serial < old.serial;
    if !(older_version || older_serial) {
        return Ok(None);
    }
    let what = format!(
        "dine {} (build {}) is older than the installed {} (build {}): a downgrade",
        new.version, new.serial, old.version, old.serial
    );
    match allow_downgrade {
        true => Ok(Some(what)),
        false => Err(format!(
            "{what}. Set DINE_ALLOW_DOWNGRADE=1 to install it anyway."
        )),
    }
}
