//! `Backend::Sprite`: a sandbox that is a Fly.io Sprite, driven through
//! the Sprites API (docs/design/sprites.md). The guest is the same as on
//! msb and gVisor: the pinned base image, the base recipe run in it once,
//! the `dine` user and dine-guest.

use super::{Size, Sprites, State};
use crate::sandbox::{As, GUEST_HOME, GUEST_USER, VmState};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::process::{Child, Command};

#[derive(Clone)]
pub struct SpriteBackend {
    api: Arc<Sprites>,
    /// The `dine` binary, run as `dine sprite-pipe` for byte pipes.
    exe: PathBuf,
}

/// The CPUs every Sprite gets (docs/design/sprites.md, Cost limits).
pub const CPUS: u32 = 4;
/// Commands with no time limit of their own still end: an hour.
const LONGEST: Duration = Duration::from_secs(3600);

/// What every command run as the agent gets, as on msb.
fn agent_env() -> Vec<(&'static str, &'static str)> {
    vec![
        ("HOME", GUEST_HOME),
        ("USER", GUEST_USER),
        ("LANG", "C.UTF-8"),
        ("BUN_CONFIG_DNS_TIME_TO_LIVE_SECONDS", "0"),
    ]
}

/// `argv` as `who`: root, or the agent with its home, as on msb.
fn command(who: As, argv: &[&str]) -> super::Command {
    let (user, env) = match who {
        As::Root => ("root", vec![("LANG", "C.UTF-8")]),
        As::Agent => (GUEST_USER, agent_env()),
    };
    super::Command {
        user: Some(user.into()),
        argv: argv.iter().map(|a| a.to_string()).collect(),
        env: env.into_iter().map(|(k, v)| (k.into(), v.into())).collect(),
    }
}

impl SpriteBackend {
    pub fn new(api: Arc<Sprites>, exe: PathBuf) -> SpriteBackend {
        SpriteBackend { api, exe }
    }

    pub fn api(&self) -> &Sprites {
        &self.api
    }

    /// A Sprite asleep (warm, suspended or cold) counts as running: it
    /// wakes on the next command. One in error is stopped.
    pub async fn state(&self, name: &str) -> anyhow::Result<VmState> {
        Ok(match self.api.state(name).await? {
            State::Running | State::Asleep => VmState::Running,
            State::Broken => VmState::Stopped,
            State::Gone => VmState::Missing,
        })
    }

    /// Creates the Sprite from the pinned base image and runs the base
    /// recipe in it, as root.
    pub async fn create_from_base(
        &self,
        name: &str,
        memory_mib: u32,
        image: &str,
        recipe: &str,
    ) -> anyhow::Result<()> {
        let size = Size {
            cpus: CPUS,
            memory_mib,
        };
        self.api.create(name, size, Some(image)).await?;
        self.reached_by_dine_alone(name).await?;
        self.exec_limited(name, As::Root, &["sh", "-c", recipe], Some(LONGEST))
            .await
            .map(drop)
    }

    /// Starts it, then checks that nothing outside dine reaches it
    /// (`check_reach`): if anything does, stops it again and says what.
    pub async fn start(&self, name: &str) -> anyhow::Result<()> {
        self.api.start(name).await?;
        self.reached_by_dine_alone(name).await
    }

    /// `check_reach`, stopping the Sprite when it fails.
    async fn reached_by_dine_alone(&self, name: &str) -> anyhow::Result<()> {
        if let Err(e) = self.check_reach(name).await {
            if let Err(stop) = self.api.stop(name).await {
                tracing::error!("{name}: stopping it after its reach check: {stop:#}");
            }
            return Err(e);
        }
        Ok(())
    }

    /// Fly.io can give a Sprite access dine never granted, by its name or
    /// labels: connectors (credentials Fly holds, called at
    /// `sprite.internal`) and service grants (calls to and from other
    /// Sprites). Refuses a Sprite any of them reaches, or whose reach
    /// cannot be read (docs/design/sprites.md).
    pub async fn check_reach(&self, name: &str) -> anyhow::Result<()> {
        let grants = self.api.grants(name).await?;
        anyhow::ensure!(
            grants.is_empty(),
            "the Fly.io organization gives Sprite {name} a service grant ({}), which dine did not grant; remove it or narrow it so it reaches no dine- Sprite",
            grants.join(", ")
        );
        let listed = self
            .exec_limited(
                name,
                As::Root,
                &[
                    "curl",
                    "-sS",
                    "-m",
                    "10",
                    "http://sprite.internal/v1/gateway/list",
                ],
                Some(Duration::from_secs(30)),
            )
            .await?;
        let v: serde_json::Value = serde_json::from_str(&listed).map_err(|e| {
            anyhow::anyhow!("reading which Fly.io connectors Sprite {name} may use: {e}")
        })?;
        let usable: Vec<String> = v["connections"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("Sprite {name}'s connector list has no connections"))?
            .iter()
            .map(|c| {
                c["name"]
                    .as_str()
                    .or(c["provider"].as_str())
                    .or(c["id"].as_str())
                    .unwrap_or("unnamed")
                    .to_owned()
            })
            .collect();
        anyhow::ensure!(
            usable.is_empty(),
            "Sprite {name} may use the Fly.io connector {}, which holds a credential dine did not grant; change its access policy so it reaches no dine- Sprite",
            usable.join(", ")
        );
        Ok(())
    }

    pub async fn stop(&self, name: &str) -> anyhow::Result<()> {
        self.api.stop(name).await
    }

    pub async fn remove(&self, name: &str) -> anyhow::Result<()> {
        self.api.delete(name).await
    }

    /// Runs a command to the end and returns its stdout; a failure says
    /// the end of its stderr.
    pub async fn exec_limited(
        &self,
        name: &str,
        who: As,
        argv: &[&str],
        timeout: Option<Duration>,
    ) -> anyhow::Result<String> {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let command = command(who, argv);
        let run = self
            .api
            .pipe(name, &command, tokio::io::empty(), &mut out, &mut err);
        let status = tokio::time::timeout(timeout.unwrap_or(LONGEST), run)
            .await
            .map_err(|_| anyhow::anyhow!("{} in {name} took too long", argv.join(" ")))??;
        if status != 0 {
            let err = String::from_utf8_lossy(&err);
            let tail: String = err
                .lines()
                .rev()
                .take(20)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>()
                .join("\n");
            anyhow::bail!(
                "{} in {name} exited {status}: {tail}",
                argv.first().unwrap_or(&"")
            );
        }
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    /// Starts a job that outlives every socket: a Sprites service, named
    /// after the job, run once.
    pub async fn exec_detached(
        &self,
        name: &str,
        who: As,
        cwd: &str,
        argv: &[String],
    ) -> anyhow::Result<String> {
        let mut run: Vec<String> = Vec::new();
        if let As::Agent = who {
            run.extend(["runuser", "-u", GUEST_USER, "--"].map(String::from));
        }
        run.extend(argv.iter().cloned());
        let service = service_name(argv);
        self.api
            .run_service(name, &service, &run, cwd, &command(who, &[]).env)
            .await?;
        Ok(service)
    }

    /// A byte pipe to `argv`: a `dine sprite-pipe` child, told what to run
    /// (and the token) on the first line of its stdin.
    pub async fn exec_stream(&self, name: &str, who: As, argv: &[&str]) -> std::io::Result<Child> {
        let orders = self
            .api
            .orders(name, command(who, argv))
            .map_err(std::io::Error::other)?;
        let mut line = serde_json::to_vec(&orders)?;
        line.push(b'\n');
        let mut child = Command::new(&self.exe)
            .arg("sprite-pipe")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        child
            .stdin
            .as_mut()
            .expect("piped")
            .write_all(&line)
            .await?;
        Ok(child)
    }

    /// Writes the file next to `guest`, then renames it over, so a running
    /// copy of the old one never sees half a file.
    pub async fn copy_in(&self, host: &Path, name: &str, guest: &str) -> anyhow::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let bytes = tokio::fs::read(host).await?;
        let mode = tokio::fs::metadata(host).await?.permissions().mode() & 0o7777;
        let new = format!("{guest}.new");
        self.api.write_file(name, &new, mode, &bytes).await?;
        self.exec_limited(
            name,
            As::Root,
            &["mv", "-f", &new, guest],
            Some(Duration::from_secs(60)),
        )
        .await
        .map(drop)
    }
}

/// A service name for a detached job: `job-` and a digest of its command,
/// so the same job started again replaces itself.
fn service_name(argv: &[String]) -> String {
    use sha2::Digest;
    let digest = sha2::Sha256::digest(argv.join("\0").as_bytes());
    format!("job-{}", data_encoding::HEXLOWER.encode(&digest[..6]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sprites::fake::{Fake, TOKEN};

    async fn backend() -> (Fake, SpriteBackend) {
        let f = Fake::start(Box::new(|_| (0, String::new()))).await;
        f.add("dine-x", "running");
        let api = Arc::new(Sprites::new(&f.base, TOKEN.into()).unwrap());
        (
            f,
            SpriteBackend::new(api, PathBuf::from("/nonexistent/dine")),
        )
    }

    fn ws_requests(f: &Fake) -> Vec<String> {
        f.requests()
            .into_iter()
            .filter(|r| r.starts_with("WS "))
            .map(|r| {
                form_urlencoded::parse(r.split_once('?').map_or("", |(_, q)| q).as_bytes())
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect()
    }

    #[tokio::test]
    async fn commands_run_as_the_agent_with_its_home_or_as_root() {
        let (f, b) = backend().await;
        let out = b
            .exec_limited("dine-x", As::Agent, &["echo", "hi"], None)
            .await
            .unwrap();
        assert_eq!(out, "hi\n");
        b.exec_limited("dine-x", As::Root, &["true"], None)
            .await
            .unwrap();
        let ws = ws_requests(&f);
        assert!(
            ws[0].contains("user=dine") && ws[0].contains("env=HOME=/home/dine"),
            "{ws:?}"
        );
        assert!(
            ws[1].contains("user=root") && !ws[1].contains("HOME"),
            "{ws:?}"
        );
    }

    #[tokio::test]
    async fn a_failed_command_is_an_error_that_quotes_its_stderr() {
        let (_f, b) = backend().await;
        let e = b
            .exec_limited("dine-x", As::Root, &["fail"], None)
            .await
            .unwrap_err();
        assert!(
            e.to_string().contains("exited 1") && e.to_string().contains("boom"),
            "{e}"
        );
    }

    #[tokio::test]
    async fn a_detached_job_is_a_service_run_once_as_the_agent() {
        let (f, b) = backend().await;
        let argv: Vec<String> = ["/.dine/bin/dine-guest", "session", "run", "a1"]
            .map(String::from)
            .into();
        let service = b
            .exec_detached("dine-x", As::Agent, "/workspace/p", &argv)
            .await
            .unwrap();
        let log = f.state.lock().unwrap().log.clone();
        let (_, body) = log
            .iter()
            .find(|(r, _)| *r == format!("PUT /v1/sprites/dine-x/services/{service}"))
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(body).unwrap();
        assert_eq!(v["restart"], "never");
        assert_eq!(v["process"]["cwd"], "/workspace/p");
        assert_eq!(v["process"]["argv"][0], "runuser");
        assert_eq!(v["process"]["argv"][4], "/.dine/bin/dine-guest");
        assert_eq!(v["process"]["env"]["HOME"], "/home/dine");
        // The same job again replaces itself.
        assert_eq!(
            b.exec_detached("dine-x", As::Agent, "/", &argv)
                .await
                .unwrap(),
            service
        );
    }

    #[tokio::test]
    async fn copy_in_writes_beside_the_target_then_renames_it_over() {
        let (f, b) = backend().await;
        let dir = std::env::temp_dir().join(format!("dine-sprite-copy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let host = dir.join("dine-guest");
        std::fs::write(&host, b"\x7fELF...").unwrap();
        std::fs::set_permissions(&host, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        b.copy_in(&host, "dine-x", "/.dine/bin/dine-guest")
            .await
            .unwrap();
        let (mode, bytes) = f.state.lock().unwrap().files
            [&("dine-x".to_owned(), "/.dine/bin/dine-guest.new".to_owned())]
            .clone();
        assert_eq!(
            (mode.as_str(), bytes.as_slice()),
            ("755", &b"\x7fELF..."[..])
        );
        let ws = ws_requests(&f);
        assert!(
            ws.iter().any(|w| w
                .contains("cmd=mv cmd=-f cmd=/.dine/bin/dine-guest.new cmd=/.dine/bin/dine-guest")),
            "{ws:?}"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn an_asleep_sprite_counts_as_running_and_a_deleted_one_as_missing() {
        let (f, b) = backend().await;
        f.add("dine-s", "suspended");
        f.add("dine-e", "error");
        assert_eq!(b.state("dine-s").await.unwrap(), VmState::Running);
        assert_eq!(b.state("dine-e").await.unwrap(), VmState::Stopped);
        assert_eq!(b.state("dine-gone").await.unwrap(), VmState::Missing);
    }

    #[tokio::test]
    async fn a_sprite_nothing_else_reaches_starts_and_one_reached_from_outside_dine_is_stopped() {
        let (f, b) = backend().await;
        f.add("dine-x", "warm");
        b.start("dine-x").await.unwrap();
        assert_eq!(f.state.lock().unwrap().sprites["dine-x"], "running");

        // A connector the organization's policy lets dine- Sprites use.
        f.state.lock().unwrap().gateway =
            Some(r#"{"connections":[{"name":"github"}],"restricted":[],"available":[]}"#.into());
        let e = b.start("dine-x").await.unwrap_err().to_string();
        assert!(e.contains("connector") && e.contains("github"), "{e}");
        assert_eq!(
            f.state.lock().unwrap().sprites["dine-x"],
            "warm",
            "stopped again"
        );

        // A service grant that lets it call (or be called by) other Sprites.
        f.state.lock().unwrap().gateway = None;
        f.state.lock().unwrap().grants =
            vec![serde_json::json!({"id": "g-1", "service_name": "db"})];
        let e = b.start("dine-x").await.unwrap_err().to_string();
        assert!(e.contains("service grant") && e.contains("g-1"), "{e}");
    }

    #[tokio::test]
    async fn a_sprite_whose_reach_cannot_be_read_is_not_started() {
        let (f, b) = backend().await;
        f.state.lock().unwrap().gateway = Some("not json".into());
        assert!(b.start("dine-x").await.is_err());
        assert_eq!(f.state.lock().unwrap().sprites["dine-x"], "warm");
    }
}
