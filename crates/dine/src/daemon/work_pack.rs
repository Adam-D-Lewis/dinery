//! `WorkPack`: a project's work and its Claude Code sessions, packed for
//! another computer (`crate::work_pack`).

use super::Daemon;
use super::recover::exec_to_file_max;
use crate::sandbox::GUEST_HOME;
use crate::sandbox::{As, Backend};
use crate::wire::write_frame;
use crate::work_pack::{self, Pack};
use data_encoding::BASE64;
use dine_proto::files::UPLOAD_DIR;
use dine_proto::{Harness, Response, SandboxState, WorkspaceId};
use tokio::io::AsyncWriteExt;

/// Download pieces, as `FilesArchive`'s.
const CHUNK: u64 = 512 * 1024;
/// The most a project's bundle may take on the host.
const MAX_BUNDLE: u64 = 4 << 30;
/// The most its session files may take, all together: they are read and
/// scrubbed in memory.
const MAX_SESSIONS: u64 = 256 << 20;

/// `sh -c SESSION_FILES sh <dir> <id>...`: each file of these sessions in
/// the session folder `dir`, as `<size> <path>\n` and then its bytes.
const SESSION_FILES: &str = r#"cd "$1" 2>/dev/null || exit 0
shift
for id in "$@"; do
  { if [ -f "$id.jsonl" ]; then echo "$id.jsonl"; fi
    if [ -d "$id" ]; then find "$id" -type f; fi; } | while IFS= read -r f; do
    n=$(wc -c <"$f" | tr -d ' ')
    printf '%s %s\n' "$n" "$f"
    head -c "$n" "$f"
  done
done
"#;

impl Daemon {
    pub(super) async fn work_pack(
        &self,
        id: &WorkspaceId,
        project: Option<&str>,
        offset: u64,
        haves: &work_pack::Haves,
    ) -> anyhow::Result<Response> {
        // One pack of a sandbox at a time, as one checkpoint at a time.
        let turn = self
            .checkpointing
            .lock()
            .unwrap()
            .entry(id.clone())
            .or_default()
            .clone();
        let _turn = turn.lock().await;
        let out = self.checkpoints.pack(id);
        if offset == 0 {
            self.build_pack(id, project, haves, true, &out).await?;
        }
        let size = std::fs::metadata(&out)
            .map_err(|_| {
                anyhow::anyhow!("no pack of {id} is being handed out: start again from offset 0")
            })?
            .len();
        anyhow::ensure!(offset <= size, "past the end");
        use std::io::{Read, Seek};
        let mut f = std::fs::File::open(&out)?;
        f.seek(std::io::SeekFrom::Start(offset))?;
        let mut data = Vec::new();
        f.take(CHUNK).read_to_end(&mut data)?;
        // Its conversation, even scrubbed, does not stay on the host.
        if offset + data.len() as u64 >= size {
            let _ = std::fs::remove_file(&out);
        }
        Ok(Response::ProfileBlob {
            data: BASE64.encode(&data),
            size,
        })
    }

    /// `WorkPackStream`: the pack, built and then sent in one go after a
    /// `PackStream` frame giving its size. Nothing of it stays on the host.
    /// Without `with_sessions`, its Claude Code sessions are not read.
    pub(crate) async fn work_pack_stream(
        &self,
        mut s: impl crate::client::Stream,
        who: &str,
        id: &WorkspaceId,
        project: Option<&str>,
        haves: Vec<String>,
        with_sessions: bool,
    ) -> anyhow::Result<()> {
        let haves = match haves.is_empty() {
            true => work_pack::Haves::Remotes,
            false => work_pack::Haves::Commits(haves),
        };
        let turn = self
            .checkpointing
            .lock()
            .unwrap()
            .entry(id.clone())
            .or_default()
            .clone();
        let built = async {
            let _turn = turn.lock().await;
            let out = Scratch(self.checkpoints.scratch(id, "pack-stream")?);
            self.build_pack(id, project, &haves, with_sessions, &out.0)
                .await?;
            anyhow::Ok(out)
        }
        .await;
        let out = match built {
            Ok(out) => out,
            Err(e) => {
                let message = format!("{e:#}");
                return write_frame(&mut s, &Response::Error { message }).await;
            }
        };
        let mut f = tokio::fs::File::open(&out.0).await?;
        let size = f.metadata().await?.len();
        write_frame(&mut s, &Response::PackStream { size }).await?;
        let sent = tokio::io::copy(&mut f, &mut s).await?;
        s.flush().await?;
        self.audit_note(
            id,
            "handoff",
            "work pack sent",
            &format!(
                "{} to {who}, {sent} of {size} bytes",
                project.unwrap_or("the project")
            ),
        );
        Ok(())
    }

    /// The pack of `project`, with its Claude Code sessions when
    /// `with_sessions`.
    async fn build_pack(
        &self,
        id: &WorkspaceId,
        project: Option<&str>,
        haves: &work_pack::Haves,
        with_sessions: bool,
        out: &std::path::Path,
    ) -> anyhow::Result<()> {
        self.accepting()?;
        let w = self.require(id)?;
        anyhow::ensure!(w.state == SandboxState::Running, "start the sandbox first");
        let p = match project {
            Some(name) => w
                .projects
                .iter()
                .find(|p| p.name == name)
                .ok_or_else(|| anyhow::anyhow!("{id} has no project {name}"))?,
            None => match w.projects.as_slice() {
                [one] => one,
                [] => anyhow::bail!("{id} has no project"),
                _ => anyhow::bail!("{id} has several projects: name one"),
            },
        };
        let msb = self.msb_for(&w)?;
        let name = id.sandbox_name();
        let dir = format!("/workspace/{}", p.name);
        let bundle = Scratch(self.checkpoints.scratch(id, "pack-bundle")?);
        let mut argv = vec!["sh", "-c", work_pack::SNAPSHOT, "sh", &dir, "all"];
        let haves = haves.args();
        argv.extend(haves.iter().map(String::as_str));
        exec_to_file_max(&msb, &name, &argv, &bundle.0, MAX_BUNDLE).await?;

        // The sessions of its Claude Code agents that work in it.
        let ids: Vec<String> = w
            .agents
            .iter()
            .filter(|a| with_sessions && a.harness == Harness::Claude && a.cwd == dir)
            .map(|a| a.session_id.clone())
            .filter(|s| work_pack::session_id(s))
            .collect();
        let mut sessions = Vec::new();
        if !ids.is_empty() {
            let folder = format!(
                "{GUEST_HOME}/.claude/projects/{}",
                work_pack::claude_project_dir(&dir)?
            );
            let listed = Scratch(self.checkpoints.scratch(id, "pack-sessions")?);
            let mut argv = vec!["sh", "-c", SESSION_FILES, "sh", &folder];
            argv.extend(ids.iter().map(String::as_str));
            exec_to_file_max(&msb, &name, &argv, &listed.0, MAX_SESSIONS).await?;
            let bytes = std::fs::read(&listed.0)?;
            drop(listed);
            let known: Vec<Vec<u8>> = self
                .held_credentials(&w)?
                .into_iter()
                .map(|c| c.value.into_bytes())
                .collect();
            let dir2 = dir.clone();
            sessions = tokio::task::spawn_blocking(move || {
                anyhow::Ok(
                    work_pack::parse_files(&bytes)?
                        .into_iter()
                        .map(|(path, body)| {
                            let mut body = work_pack::session_file(&path, &body, &dir2, &known);
                            // The conversation itself, not a subagent's.
                            if !path.contains('/') {
                                body = work_pack::with_notice(&body);
                            }
                            (path, body)
                        })
                        .collect(),
                )
            })
            .await??;
        }
        let origin = match &p.source {
            dine_proto::ProjectSource::Git { url, .. } => Some(url.clone()),
            dine_proto::ProjectSource::Empty { .. } => None,
        };
        let pack = Pack {
            label: id.to_string(),
            project: p.name.clone(),
            origin,
            bundle: bundle.0.clone(),
            sessions,
        };
        let out = out.to_owned();
        tokio::task::spawn_blocking(move || pack.write(&out)).await?
    }
}

/// A file of one transfer, removed when it goes out of scope.
struct Scratch(std::path::PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

impl Daemon {
    /// Puts work from another computer (`Resume`) into the new sandbox's
    /// project, before its agent starts: the pack runs there as it runs on
    /// a person's computer, its session in the agent's home. Then the
    /// agent starts by resuming that session. Done once; a run a restart
    /// cut short is set aside (`--stash`) and the pack runs again.
    pub(super) async fn apply_resume(&self, msb: &Backend, id: &WorkspaceId) -> anyhow::Result<()> {
        let w = self.require(id)?;
        let Some(r) = w.unresumed.clone() else {
            return Ok(());
        };
        self.accepting()?;
        self.set_detail(id, Some("bringing in the work".into()));
        let name = id.sandbox_name();
        let project = w
            .projects
            .first()
            .ok_or_else(|| anyhow::anyhow!("{id} has no project"))?;
        let file = format!("resume-{}.sh", &r.pack.sha256[..16]);
        let path = format!("{UPLOAD_DIR}/{file}");
        msb.exec(&name, As::Agent, &["rm", "-f", "--", &path])
            .await?;
        self.write_files(
            msb,
            &name,
            std::slice::from_ref(&r.pack),
            std::slice::from_ref(&path),
        )
        .await?;
        let dir = format!("/workspace/{}", project.name);
        // The sandbox is the agent's own: files that run commands are its.
        let ran = msb
            .exec(
                &name,
                As::Agent,
                &[
                    "sh",
                    "-c",
                    r#"HOME=$1; export HOME; shift; exec sh "$@""#,
                    "sh",
                    GUEST_HOME,
                    &path,
                    "--into",
                    &dir,
                    "--stash",
                    "--trust-config",
                ],
            )
            .await;
        msb.exec(&name, As::Agent, &["rm", "-f", "--", &path])
            .await?;
        ran.map_err(|e| anyhow::anyhow!("bringing in the work: {e:#}"))?;
        self.audit_note(
            id,
            "handoff",
            "work brought in",
            &format!(
                "{} from {} ({} bytes{}), started by {}",
                project.name,
                r.from.as_deref().unwrap_or("a computer"),
                r.pack.size,
                r.session
                    .as_deref()
                    .map(|s| format!(", Claude Code session {s}"))
                    .unwrap_or_default(),
                w.owner().unwrap_or("the owner")
            ),
        );
        self.update(id, |w| {
            w.unresumed = None;
            if r.session.is_some() {
                for a in &mut w.agents {
                    a.launched = true;
                }
            }
        });
        Ok(())
    }
}
