//! Self-update (docs/deploy.md). dined checks its channel's newest build
//! on GitHub, verifies its signature (`sign`), waits its turn in the fleet
//! (`coord`), unpacks it, and starts `dine update-apply` in a unit of its
//! own, which moves the link, restarts dined and puts the old build back
//! when the new dined does not come up (`apply`).

pub mod apply;
pub mod coord;
pub mod gate;
pub mod pace;
pub mod sign;

use crate::paths::Paths;
use dine_proto::update::{Build, Claim, UpdateEvent, UpdateRecord, UpdateSettings};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const SETTINGS_FILE: &str = "update.json";
pub const STATE_FILE: &str = "update-state.json";
/// Release keys this machine trusts beyond the built-in ones, in the
/// directory of the database key (`keys_file`).
pub const KEYS_FILE: &str = "update-keys.pem";

/// Where this machine's extra release keys are: beside the database key
/// (`~/.config/dine/update-keys.pem` by default), outside the data
/// directory `data`, so a copy of the data directory restored or synced
/// from elsewhere cannot add a key whose builds this machine installs.
pub fn keys_file(data: &Path) -> PathBuf {
    crate::state::KeySource::from_env(data)
        .file
        .with_file_name(KEYS_FILE)
}
/// The signed description of a build, one asset of each release.
pub const RELEASE_ASSET: &str = "dine-update.json";
/// The unit dined runs in, as install.sh writes it.
pub const SERVICE: &str = "dined.service";
const HISTORY: usize = 20;
/// The largest build tarball dined downloads.
const MAX_TARBALL: u64 = 512 << 20;

/// The build this binary was made from: CI sets DINE_BUILD_COMMIT and
/// DINE_BUILD_SERIAL (main's commit count). Local builds have neither.
pub fn this_build() -> Build {
    Build {
        commit: option_env!("DINE_BUILD_COMMIT").unwrap_or("").to_owned(),
        serial: option_env!("DINE_BUILD_SERIAL")
            .and_then(|s| s.parse().ok())
            .unwrap_or(0),
        version: env!("CARGO_PKG_VERSION").to_owned(),
    }
}

pub fn load_settings(data: &Path) -> UpdateSettings {
    std::fs::read(data.join(SETTINGS_FILE))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn save_settings(data: &Path, s: &UpdateSettings) -> std::io::Result<()> {
    crate::fsutil::write_private(&data.join(SETTINGS_FILE), &serde_json::to_vec_pretty(s)?)
}

/// Whether a device may change `now` into `new`: only turning updates on
/// and resuming them, which install nothing but signed builds. Turning them
/// off, pausing them, the channel, the timings (each would stop or delay
/// fixes, and a stolen device's change would outlive its revocation), and
/// the credential, repository and API builds are read with stay the
/// owner's at the machine.
pub fn device_may_set(now: &UpdateSettings, new: &UpdateSettings) -> Result<(), String> {
    let allowed = UpdateSettings {
        enabled: now.enabled || new.enabled,
        paused: now.paused && new.paused,
        ..now.clone()
    };
    if *new == allowed {
        Ok(())
    } else {
        Err("a device may only turn updates on or resume them; turning them off, pausing them and the other update settings are set at the machine".into())
    }
}

/// Settings as kept, or why they cannot work.
pub fn check_settings(s: UpdateSettings) -> Result<UpdateSettings, String> {
    if s.interval_secs < 60 {
        return Err("check at most once a minute".into());
    }
    if s.min_gap_secs < 60 {
        return Err("allow at most one install a minute".into());
    }
    if s.max_wait_secs < 60 {
        return Err("wait at least a minute for typing to pause".into());
    }
    // A batch window of hours would leave fixes undeployed for hours.
    if s.min_gap_secs > 3600 || s.max_wait_secs > 3600 {
        return Err("keep the install gap and the typing wait to an hour at most".into());
    }
    let part = |p: &str| {
        !p.is_empty()
            && p.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    };
    if !matches!(s.repo.split_once('/'), Some((o, r)) if part(o) && part(r)) {
        return Err(format!(
            "{:?} is not a GitHub repository (owner/name)",
            s.repo
        ));
    }
    let loopback = s.api.starts_with("http://127.0.0.1:") || s.api.starts_with("http://[::1]:");
    if !s.api.starts_with("https://") && !loopback {
        return Err("the GitHub API address must be https://".into());
    }
    Ok(s)
}

/// What this machine's updates have done: written by dined when it claims
/// an update, and by `update-apply` when the update ends.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct State {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim: Option<Claim>,
    /// The build `update-apply` last installed here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed: Option<Build>,
    /// Newest first.
    #[serde(default)]
    pub history: Vec<UpdateEvent>,
    /// Commits that failed their health check here.
    #[serde(default)]
    pub bad: Vec<String>,
    /// When this changed, so the fleet keeps the newest.
    #[serde(default)]
    pub at: u64,
}

impl State {
    pub fn load(data: &Path) -> State {
        std::fs::read(data.join(STATE_FILE))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&mut self, data: &Path, now: u64) -> std::io::Result<()> {
        self.at = now.max(self.at + 1);
        crate::fsutil::write_private(&data.join(STATE_FILE), &serde_json::to_vec_pretty(self)?)
    }

    /// Ends the update in progress with `event`.
    pub fn finish(&mut self, event: UpdateEvent) {
        self.claim = None;
        if event.ok {
            self.installed = Some(event.build.clone());
        } else if !self.bad.contains(&event.build.commit) {
            self.bad.push(event.build.commit.clone());
            let extra = self.bad.len().saturating_sub(HISTORY);
            self.bad.drain(..extra);
        }
        self.history.insert(0, event);
        self.history.truncate(HISTORY);
    }
}

impl State {
    /// Ends an update that stopped before it installed anything, for a
    /// reason that is not the build's: it is not marked bad.
    pub fn abandon(&mut self, build: Build, detail: &str, now: u64) {
        self.claim = None;
        self.history.insert(
            0,
            UpdateEvent {
                at: now,
                build,
                ok: false,
                detail: detail.into(),
            },
        );
        self.history.truncate(HISTORY);
    }

    /// Ends an update that `update-apply` never finished (it was killed,
    /// or the machine went down), recording what runs now. The build is
    /// not marked bad: nothing showed it failed.
    pub fn cut_short(&mut self, claim: Claim, running_it: bool, now: u64) {
        let (ok, detail) = match running_it {
            true => (
                true,
                "installed; its update was cut short, and dined came up on it",
            ),
            false => (
                false,
                "the update was cut short before it finished; the previous build runs",
            ),
        };
        self.claim = None;
        if ok {
            self.installed = Some(claim.build.clone());
        }
        self.history.insert(
            0,
            UpdateEvent {
                at: now,
                build: claim.build,
                ok,
                detail: detail.into(),
            },
        );
        self.history.truncate(HISTORY);
    }
}

/// Whether self-update may install `new` over `running`: a later serial
/// of another commit. A running build with no serial (built from source
/// without one) cannot be ordered against a release, so it is never
/// replaced on its own: the newest release may be older code than it.
pub fn is_later(new: &Build, running: &Build) -> bool {
    running.serial > 0 && new.serial > running.serial && new.commit != running.commit
}

/// What a check that found nothing later than `running` says: up to date
/// with `newest`, the channel's newest build, unless a machine of `fleet`
/// (this one's own record included) runs a later build than it, on edge.
/// Then the channel stopped getting builds (CI built them but published none), and
/// no machine behind will ever move: that is said instead.
pub fn not_later_note(
    running: &Build,
    newest: &Build,
    channel: &str,
    fleet: &[UpdateRecord],
) -> String {
    // Records do not say their machine's channel, and stable is meant to
    // lag edge: only edge, which every push to main publishes, is behind.
    let ahead = fleet
        .iter()
        .filter(|r| channel == "edge" && r.running.serial > newest.serial)
        .max_by_key(|r| r.running.serial);
    match ahead {
        None => format!(
            "up to date: {} is the newest {channel} build",
            running.short()
        ),
        Some(r) => format!(
            "the {channel} release is behind: {} runs {} (serial {}), but the {channel} release holds {} (serial {}). Builds since are not published (see the release-guard job of CI, docs/deploy.md), so no machine behind updates; this one runs {} (serial {})",
            r.name,
            r.running.short(),
            r.running.serial,
            newest.short(),
            newest.serial,
            running.short(),
            running.serial
        ),
    }
}

/// Whether `exe` is the binary in build `b`'s directory, `dine-<commit>`.
pub fn is_build(exe: &Path, b: &Build) -> bool {
    exe.parent().and_then(|d| d.file_name()) == Some(format!("dine-{}", b.commit).as_ref())
}

/// The build this process runs: the one `update-apply` installed when the
/// process runs from its directory, otherwise what it was built as.
pub fn running(state: &State) -> Build {
    let built = this_build();
    let exe = std::env::current_exe().unwrap_or_default();
    match &state.installed {
        Some(b) if is_build(&exe, b) => Build {
            serial: b.serial.max(built.serial),
            ..b.clone()
        },
        _ => built,
    }
}

/// Where install.sh put dine: `~/.local/bin/dine`, a link to the running
/// binary in `~/.local/lib/dine-<release>/`.
#[derive(Debug, Clone)]
pub struct Layout {
    pub link: PathBuf,
    pub lib: PathBuf,
    pub exe: PathBuf,
}

impl Layout {
    /// This process's layout, or why it cannot update itself.
    pub fn find() -> Result<Layout, String> {
        // Releases carry a Linux build only, and the restart goes through
        // systemd: a Mac updates by running install.sh again.
        if cfg!(target_os = "macos") {
            return Err(
                "self-update is not built for macOS yet: run install.sh again to update".into(),
            );
        }
        let home = std::env::var_os("HOME").ok_or("HOME is not set")?;
        let link = PathBuf::from(home).join(".local/bin/dine");
        let exe = std::env::current_exe()
            .and_then(std::fs::canonicalize)
            .map_err(|e| format!("cannot tell which binary runs: {e}"))?;
        let is_link = std::fs::symlink_metadata(&link).is_ok_and(|m| m.file_type().is_symlink());
        let points_here = std::fs::canonicalize(&link).is_ok_and(|t| t == exe);
        if !is_link || !points_here {
            return Err(format!(
                "{} is not a link to the running dine ({}), as install.sh makes it; install with install.sh to update itself",
                link.display(),
                exe.display()
            ));
        }
        let lib = exe
            .parent()
            .and_then(Path::parent)
            .ok_or("the running dine is not in a build directory")?
            .to_path_buf();
        Ok(Layout { link, lib, exe })
    }
}

/// Reads releases through GitHub's API, with dine's one GitHub client: a
/// release's assets, then each asset's bytes (GitHub redirects those to its
/// file host; the token is sent to the API only).
pub struct Github {
    gh: crate::github_api::Client,
    repo: String,
    /// The stored credential's name and value; none for a public repository.
    token: Option<(String, String)>,
}

#[derive(Deserialize)]
struct Release {
    assets: Vec<ReleaseAsset>,
}

#[derive(Deserialize)]
struct ReleaseAsset {
    name: String,
    url: String,
}

/// The last verified manifest, for a release GitHub says is unchanged.
pub type Remembered = std::sync::Mutex<Option<Vec<u8>>>;

impl Github {
    pub fn new(
        s: &UpdateSettings,
        token: Option<(String, String)>,
        gh: &crate::github_api::Client,
    ) -> anyhow::Result<Github> {
        let http = reqwest::Client::builder()
            .tls_backend_preconfigured(crate::push::tls_config()?)
            .redirect(reqwest::redirect::Policy::limited(5))
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(600))
            .build()?;
        Ok(Github {
            gh: gh.with_http(http, &s.api),
            repo: s.repo.clone(),
            token,
        })
    }

    fn cred(&self) -> (&str, Option<&str>) {
        match &self.token {
            Some((name, value)) => (name, Some(value)),
            None => ("anonymous", None),
        }
    }

    fn refused(&self, status: u16, what: &str) -> String {
        match status {
            401 | 403 | 404 if self.token.is_none() => format!(
                "GitHub answered {status} for {}: for a private repository, name a stored GitHub token with `dine update --cred NAME`",
                self.repo
            ),
            401 | 403 => format!(
                "GitHub refused the token ({status}); it needs read access to {}'s contents",
                self.repo
            ),
            429 => "GitHub's hourly limit for the token is used up; checking again after it resets"
                .into(),
            _ => format!("GitHub answered {status} for {what}"),
        }
    }

    /// The assets (name, API url) of the channel's release: `edge`, or the
    /// newest stable release; and whether GitHub said it is unchanged since
    /// the last ask (asked with its ETag, which then costs nothing).
    pub async fn assets(
        &self,
        channel: dine_proto::update::Channel,
    ) -> Result<(Vec<(String, String)>, bool), String> {
        let which = match channel {
            dine_proto::update::Channel::Edge => "tags/edge",
            dine_proto::update::Channel::Stable => "latest",
        };
        let path = format!("/repos/{}/releases/{which}", self.repo);
        let (cred, token) = self.cred();
        let r = self
            .gh
            .get_cached(
                crate::github_api::Source::Update,
                cred,
                token,
                &path,
                Duration::ZERO,
            )
            .await
            .map_err(|e| format!("GitHub: {e}"))?;
        if r.status != 200 {
            return Err(self.refused(r.status, &path));
        }
        let rel: Release =
            serde_json::from_str(&r.body).map_err(|e| format!("GitHub's release list: {e}"))?;
        Ok((
            rel.assets.into_iter().map(|a| (a.name, a.url)).collect(),
            r.local,
        ))
    }

    /// One asset, refused past `max` bytes.
    pub async fn download(&self, url: &str, max: u64) -> Result<Vec<u8>, String> {
        let path = self
            .gh
            .path_in(url)
            .ok_or_else(|| format!("{url} is not on GitHub's API"))?;
        let (cred, token) = self.cred();
        let max = usize::try_from(max).unwrap_or(usize::MAX);
        let (status, bytes) = self
            .gh
            .download(crate::github_api::Source::Update, cred, token, &path, max)
            .await
            .map_err(|e| format!("download: {e}"))?;
        match status {
            200 => Ok(bytes),
            s => Err(self.refused(s, url)),
        }
    }
}

/// The verified manifest of the channel's newest build, and the API url
/// of each asset. A release GitHub says is unchanged keeps the manifest in
/// `memo`, so a check that finds nothing new downloads nothing.
pub async fn newest(
    gh: &Github,
    s: &UpdateSettings,
    keys: &sign::Keys,
    memo: &Remembered,
) -> Result<(sign::Manifest, Vec<(String, String)>), String> {
    let (assets, unchanged) = gh.assets(s.channel).await?;
    let kept = memo.lock().unwrap().clone().filter(|_| unchanged);
    let json = match kept {
        Some(json) => json,
        None => {
            let url = &assets
                .iter()
                .find(|(n, _)| n == RELEASE_ASSET)
                .ok_or_else(|| {
                    format!("the {} release has no {RELEASE_ASSET}", s.channel.as_str())
                })?
                .1;
            gh.download(url, 64 << 10).await?
        }
    };
    let m = sign::verify(&json, keys)?;
    if m.channel != s.channel.as_str() {
        return Err(format!(
            "the {} release holds a build signed for {}",
            s.channel.as_str(),
            m.channel
        ));
    }
    *memo.lock().unwrap() = Some(json);
    Ok((m, assets))
}

/// Downloads and checks the build's dine tarball, and unpacks it into its
/// own directory beside the running build's.
pub async fn fetch_and_stage(
    gh: &Github,
    m: &sign::Manifest,
    assets: &[(String, String)],
    layout: &Layout,
    data: &Path,
) -> Result<PathBuf, String> {
    if m.dine.size > MAX_TARBALL {
        return Err(format!("{} is too large", m.dine.name));
    }
    let url = &assets
        .iter()
        .find(|(n, _)| *n == m.dine.name)
        .ok_or_else(|| format!("the release has no {}", m.dine.name))?
        .1;
    let bytes = gh.download(url, m.dine.size).await?;
    m.dine.check(&bytes)?;
    let dir = data.join("updates");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let tarball = dir.join(&m.dine.name);
    std::fs::write(&tarball, &bytes).map_err(|e| e.to_string())?;
    let (lib, commit) = (layout.lib.clone(), m.commit.clone());
    let staged = tokio::task::spawn_blocking(move || apply::stage(&lib, &commit, &tarball))
        .await
        .map_err(|e| e.to_string())?;
    let _ = std::fs::remove_dir_all(&dir);
    staged
}

fn systemctl() -> PathBuf {
    crate::units::program("DINE_SYSTEMCTL", "systemctl")
}

fn systemd_run() -> PathBuf {
    crate::units::program("DINE_SYSTEMD_RUN", "systemd-run")
}

/// The unit `update-apply` runs in for this build; its journal is the
/// update's log.
pub fn helper_unit(b: &Build) -> String {
    format!("dine-update-{}", b.short())
}

/// Starts `update-apply` in a transient unit of its own, outside dined's,
/// so restarting dined does not stop it. Runs from the current build,
/// which is known to work.
pub fn spawn_helper(layout: &Layout, staged: &Path, b: &Build) -> Result<(), String> {
    let mut c = tokio::process::Command::new(systemd_run());
    c.args(["--user", "--collect", "--quiet"])
        .arg(format!("--unit={}", helper_unit(b)));
    for var in [
        "DINE_HOME",
        "XDG_DATA_HOME",
        "XDG_RUNTIME_DIR",
        "DINE_SYSTEMCTL",
    ] {
        if let Some(v) = std::env::var_os(var) {
            let mut kv = std::ffi::OsString::from(format!("--setenv={var}="));
            kv.push(v);
            c.arg(kv);
        }
    }
    c.arg("--")
        .arg(&layout.exe)
        .arg("update-apply")
        .arg("--dir")
        .arg(staged)
        .args(["--commit", &b.commit, "--serial", &b.serial.to_string()])
        .args(["--version", &b.version])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let mut child = c
        .spawn()
        .map_err(|e| format!("could not start {}: {e}", systemd_run().display()))?;
    tokio::spawn(async move {
        let _ = child.wait().await;
    });
    Ok(())
}

/// How long the new dined has to answer after its restart
/// (`DINE_UPDATE_COME_UP_MS` in tests).
const COME_UP: Duration = Duration::from_secs(60);
/// How long it must keep answering.
const STAY_UP: Duration = Duration::from_secs(5);

/// `dine update-apply`: installs the staged build `dir` and restarts
/// dined on it, keeping it only when the new dined answers from it and
/// disturbed no sandbox or agent (`gate`), and records how it went. Prints
/// each step for the unit's journal.
pub async fn run_helper(paths: &Paths, dir: &Path, build: Build) -> Outcome {
    println!("update: noting every sandbox and agent before the restart");
    let before = match gate::take(&paths.socket, gate::PID_WAIT).await {
        Ok(b) => b,
        Err(e) => {
            let detail = format!(
                "could not see the sandboxes and agents before the restart ({e}); nothing installed"
            );
            println!("update: {detail}");
            let mut state = State::load(&paths.data);
            let now = crate::daemon::now();
            state.abandon(build, &detail, now);
            if let Err(e) = state.save(&paths.data, now) {
                println!("update: could not record the outcome: {e}");
            }
            return Outcome { ok: false, detail };
        }
    };
    // The app open now must come back through the sign-in proxy after.
    let app_before = gate::lan_stats(&paths.socket).await;
    if let Some(l) = app_before {
        println!(
            "update: the app has {} connection(s) open through the sign-in proxy; it must come back",
            l.open
        );
    }
    let out = match Layout::find() {
        Err(e) => apply::Outcome {
            ok: false,
            detail: e,
        },
        Ok(layout) => {
            let target = dir.join("dine");
            let previous = std::fs::read_link(&layout.link).ok();
            println!(
                "update: installing {} from {}",
                build.short(),
                dir.display()
            );
            let socket = paths.socket.clone();
            let link = layout.link.clone();
            let data = paths.data.clone();
            let out = tokio::task::spawn_blocking(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("runtime");
                apply::apply(
                    &link,
                    &target,
                    &data,
                    &mut || {
                        println!("update: restarting {SERVICE}");
                        restart()
                    },
                    &mut || {
                        let want = std::fs::read_link(&link).unwrap_or_default();
                        let mut r = rt.block_on(healthy(&socket, &want));
                        // Only the new build must keep what ran; the previous
                        // one comes back whatever it finds.
                        if r.is_ok() && want == target {
                            r = rt
                                .block_on(gate::compare(&socket, &before, gate::PID_WAIT))
                                .map_err(|d| {
                                    format!("the restart disturbed {}", d.replace('\n', "; "))
                                });
                        }
                        if r.is_ok() && want == target {
                            r = rt.block_on(gate::app_back(&socket, app_before));
                        }
                        // And it can still make a sandbox: a build that breaks
                        // `dine new` leaves every running agent as it was.
                        if r.is_ok() && want == target && smoke_on() {
                            r = match rt.block_on(gate::fresh_sandbox(&socket)) {
                                Ok(note) => {
                                    if let Some(n) = note {
                                        println!("update: {n}");
                                    }
                                    Ok(())
                                }
                                Err(e) => Err(e),
                            };
                        }
                        match &r {
                            Ok(()) => println!("update: dined is up from {}", want.display()),
                            Err(e) => println!("update: health check failed: {e}"),
                        }
                        r
                    },
                )
            })
            .await
            .unwrap_or_else(|e| apply::Outcome {
                ok: false,
                detail: e.to_string(),
            });
            if out.ok {
                let keep: Vec<PathBuf> = [
                    Some(dir.to_path_buf()),
                    previous.and_then(|p| p.parent().map(Path::to_path_buf)),
                ]
                .into_iter()
                .flatten()
                .collect();
                apply::prune(&layout.lib, &keep, 3);
            }
            out
        }
    };
    println!("update: {}", out.detail);
    let mut state = State::load(&paths.data);
    let now = crate::daemon::now();
    state.finish(UpdateEvent {
        at: now,
        build,
        ok: out.ok,
        detail: out.detail.clone(),
    });
    if let Err(e) = state.save(&paths.data, now) {
        println!("update: could not record the outcome: {e}");
    }
    out
}

pub use apply::Outcome;

/// Whether the health check makes a fresh sandbox: yes on a real machine;
/// not under a stand-in msb (`DINE_MSB`, tests) or `DINE_DEPLOY_SMOKE=0`.
fn smoke_on() -> bool {
    std::env::var("DINE_DEPLOY_SMOKE").map_or(std::env::var_os("DINE_MSB").is_none(), |v| v != "0")
}

fn restart() -> Result<(), String> {
    // A build that crash-looped may have hit systemd's start limit, which
    // refuses the restart that puts the previous build back.
    let _ = std::process::Command::new(systemctl())
        .args(["--user", "reset-failed", SERVICE])
        .status();
    let s = std::process::Command::new(systemctl())
        .args(["--user", "restart", SERVICE])
        .status()
        .map_err(|e| format!("could not run systemctl: {e}"))?;
    s.success()
        .then_some(())
        .ok_or_else(|| format!("systemctl restart {SERVICE} failed ({s})"))
}

/// Whether the dined on `socket` runs from `want`'s binary, and keeps
/// answering for a few seconds.
async fn healthy(socket: &Path, want: &Path) -> Result<(), String> {
    let want = std::fs::canonicalize(want).map_err(|e| format!("{}: {e}", want.display()))?;
    let answer = || async {
        let c = crate::client::Client::local(socket)
            .await
            .map_err(|_| "dined is not answering on its socket".to_owned())?;
        match c.request(&dine_proto::Request::UpdateStatus).await {
            Ok(dine_proto::Response::Update { status }) => Ok(PathBuf::from(&status.exe)),
            Ok(other) => Err(format!("dined answered {other:?}")),
            Err(e) => Err(e.to_string()),
        }
    };
    let come_up = crate::daemon::ms_env("DINE_UPDATE_COME_UP_MS").unwrap_or(COME_UP);
    let deadline = tokio::time::Instant::now() + come_up;
    loop {
        let last = match answer().await {
            Ok(exe) if exe == want => break,
            Ok(exe) => format!("dined runs {}, not the new build", exe.display()),
            Err(e) => e,
        };
        if tokio::time::Instant::now() > deadline {
            return Err(format!(
                "dined did not come up within {} s: {last}",
                come_up.as_secs()
            ));
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    tokio::time::sleep(STAY_UP).await;
    match answer().await {
        Ok(exe) if exe == want => Ok(()),
        Ok(exe) => Err(format!("dined runs {} after a restart", exe.display())),
        Err(e) => Err(format!("dined stopped answering: {e}")),
    }
}

/// The binary that replaces `started` once an update is installed and
/// kept: the one `~/.local/bin/dine` (under `home`) links to, when that is
/// the build `data`'s state says was installed.
pub fn installed_since(home: &Path, data: &Path, started: &Path) -> Option<PathBuf> {
    let state = State::load(data);
    let (Some(b), None) = (&state.installed, &state.claim) else {
        return None;
    };
    let now = std::fs::canonicalize(home.join(".local/bin/dine")).ok()?;
    (is_build(&now, b) && now != started).then_some(now)
}

/// For `dine app`, which serves the web app from its own binary: once an
/// update is installed and kept, runs the new binary in this process's
/// place with the same arguments, so the app it serves is the new one.
pub async fn follow_installs(data: PathBuf) {
    let (Ok(started), Some(home)) = (
        std::env::current_exe().and_then(std::fs::canonicalize),
        std::env::var_os("HOME").map(PathBuf::from),
    ) else {
        return;
    };
    loop {
        tokio::time::sleep(Duration::from_secs(30)).await;
        if let Some(next) = installed_since(&home, &data, &started) {
            use std::os::unix::process::CommandExt;
            tracing::info!("a new dine was installed; serving it");
            let e = std::process::Command::new(&next)
                .args(std::env::args_os().skip(1))
                .exec();
            tracing::error!("could not run {}: {e}", next.display());
            return;
        }
    }
}
